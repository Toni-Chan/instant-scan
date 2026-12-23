use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use instant_scan_core::scanner::escl::{EsclEndpoint, EsclScanner};
use instant_scan_core::scanner::virtual_bed::VirtualFlatbedScanner;
use instant_scan_core::{
    align_frame_to_inner_window, align_frame_to_outer_edges, companion_output_path, detect_frames,
    discover_scanners_with_escl_urls, estimate_fine_scan, normalize_angle_deg, open_scanner,
    plan_fine_scans_for_mode, preview_frame_upright_with_reframe, process_rectified_frame,
    refit_frame_for_format, rotate_scan_image_180_in_bed, save_scan_image,
    write_scan_image_to_path, AppSettings, BackendKind, BackgroundMode, BitDepth, ColorAdjustments,
    DetectOptions, DetectedBackground, DetectedFrame, ExportFormat, ExportOptions,
    FineScanEstimate, FlatbedScanner, InstantFormat, LutInfo, OrientedScanner, RectifyOptions,
    ReframeOptions, ScanError, ScanImage, ScanPassMode, ScanProgress, ScanRequest,
    ScannerCapabilities, ScannerDescriptor, ColorLut,
};
use serde::Serialize;
use tauri::{Emitter, Manager};

const CANCELLED_ERR: &str = "CANCELLED";
const PROGRESS_EVENT: &str = "scan-progress";

struct AppState {
    scanner: Option<Box<dyn FlatbedScanner>>,
    caps: Option<ScannerCapabilities>,
    prescan: Option<ScanImage>,
    frames: Vec<DetectedFrame>,
    output_dir: PathBuf,
    settings: AppSettings,
    last_sec_per_mm_300: Option<f64>,
}

impl Default for AppState {
    fn default() -> Self {
        let settings = AppSettings::load_default();
        let fallback_dir = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map(|h| PathBuf::from(h).join("Pictures").join("InstantScans"))
            .unwrap_or_else(|_| PathBuf::from("./instant-scans"));
        let output_dir = settings
            .output_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or(fallback_dir);
        Self {
            scanner: None,
            caps: None,
            prescan: None,
            frames: Vec::new(),
            output_dir,
            settings,
            last_sec_per_mm_300: None,
        }
    }
}

struct SharedAppState(Arc<Mutex<AppState>>);

struct CancelController(Mutex<Arc<AtomicBool>>);

impl Default for CancelController {
    fn default() -> Self {
        Self(Mutex::new(Arc::new(AtomicBool::new(false))))
    }
}

impl CancelController {
    fn begin_operation(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.0.lock() {
            *slot = Arc::clone(&token);
        }
        token
    }

    fn cancel_current(&self) {
        if let Ok(slot) = self.0.lock() {
            slot.store(true, Ordering::Release);
        }
    }
}

#[derive(Serialize)]
struct PrescanResponse {
    image_data_url: String,
    width: u32,
    height: u32,
    dpi: f64,
    bed_width_mm: f64,
    bed_height_mm: f64,
    detected_background: DetectedBackground,
    frames: Vec<DetectedFrame>,
}

#[derive(Serialize)]
struct SavedScanRecord {
    frame_id: String,
    label: String,
    path: String,
    width: u32,
    height: u32,
    dpi: f64,
    is_inner: bool,
    thumb_data_url: String,
}

#[derive(Serialize)]
struct FineScanResponse {
    strips_scanned: usize,
    elapsed_sec: f64,
    saved: Vec<SavedScanRecord>,
}

#[derive(Serialize)]
struct FlipBedResponse {
    bed_rotated_180: bool,
    image_data_url: Option<String>,
    frames: Vec<DetectedFrame>,
}

fn parse_bg_mode(mode: &str) -> BackgroundMode {
    match mode.trim().to_ascii_lowercase().as_str() {
        "dark" | "dark_backing" => BackgroundMode::DarkBacking,
        "white" | "white_lid" => BackgroundMode::WhiteLid,
        _ => BackgroundMode::Auto,
    }
}

fn map_scan_err(err: ScanError) -> String {
    match err {
        ScanError::Cancelled => CANCELLED_ERR.to_string(),
        other => other.to_string(),
    }
}

fn emit_progress(app: &tauri::AppHandle, p: ScanProgress) {
    let _ = app.emit(PROGRESS_EVENT, p);
}

#[tauri::command]
async fn list_scanners(
    state: tauri::State<'_, SharedAppState>,
) -> Result<Vec<ScannerDescriptor>, String> {
    let escl_urls = state
        .0
        .lock()
        .map(|s| s.settings.custom_escl_urls.clone())
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || discover_scanners_with_escl_urls(&escl_urls))
        .await
        .map_err(|e| format!("list_scanners task failed: {e}"))
}

#[tauri::command]
async fn get_default_output_dir(state: tauri::State<'_, SharedAppState>) -> Result<String, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || {
        shared
            .lock()
            .map(|s| s.output_dir.display().to_string())
            .unwrap_or_else(|_| "./instant-scans".to_string())
    })
    .await
    .map_err(|e| format!("get_default_output_dir task failed: {e}"))
}

#[tauri::command]
fn cancel_operation(cancel: tauri::State<'_, CancelController>) {
    cancel.cancel_current();
}

#[tauri::command]
async fn connect_scanner(
    id: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<ScannerCapabilities, String> {
    cancel.cancel_current();
    let shared = Arc::clone(&state.0);
    emit_progress(
        &app,
        ScanProgress {
            phase: "calibrating".into(),
            fraction: 0.0,
            message: format!("Connecting to {id} (initializing firmware)…"),
            elapsed_sec: 0.0,
            eta_sec: None,
        },
    );

    tauri::async_runtime::spawn_blocking(move || -> Result<ScannerCapabilities, String> {
        let old_scanner = {
            let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
            guard.caps = None;
            guard.prescan = None;
            guard.frames.clear();
            guard.last_sec_per_mm_300 = None;
            guard.scanner.take()
        };
        // Close previous scanner and open the new one WITHOUT holding the state mutex
        // so UI/estimate/settings commands never stall during ~14s USB firmware upload.
        if let Some(mut old) = old_scanner {
            let _ = old.close();
        }
        let mut scanner = open_scanner(&id).map_err(map_scan_err)?;
        let mut caps = scanner.capabilities();
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if std::env::var("INSTANT_SCAN_ROTATE_BED_180").is_err() {
            if let Some(saved_rot) = guard.settings.bed_flip_override_for(&caps.id) {
                scanner.set_bed_rotated_180(saved_rot);
                caps = scanner.capabilities();
            }
        }
        guard.caps = Some(caps.clone());
        guard.scanner = Some(scanner);
        Ok(caps)
    })
    .await
    .map_err(|e| format!("connect task failed: {e}"))?
}

#[tauri::command]
fn load_virtual_bed_file(
    dpi: f64,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<Option<ScannerCapabilities>, String> {
    cancel.cancel_current();
    let path = rfd::FileDialog::new()
        .add_filter("Images", &["png", "jpg", "jpeg", "tif", "tiff"])
        .set_title("Open flatbed scan image")
        .pick_file();
    let Some(path) = path else {
        return Ok(None);
    };
    let raw_scanner = VirtualFlatbedScanner::from_image_file(&path, dpi).map_err(map_scan_err)?;
    let scanner = OrientedScanner::new(Box::new(raw_scanner), false);
    let caps = scanner.capabilities();

    let mut guard = state.0.lock().map_err(|_| "state lock poisoned".to_string())?;
    if let Some(mut old) = guard.scanner.take() {
        let _ = old.close();
    }
    guard.caps = Some(caps.clone());
    guard.prescan = None;
    guard.frames.clear();
    guard.last_sec_per_mm_300 = None;
    guard.scanner = Some(Box::new(scanner));
    Ok(Some(caps))
}

#[tauri::command]
async fn set_scanner_bed_flip(
    rotated_180: bool,
    state: tauri::State<'_, SharedAppState>,
) -> Result<FlipBedResponse, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<FlipBedResponse, String> {
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let prev_rotated = guard
            .caps
            .as_ref()
            .map(|c| c.bed_rotated_180)
            .unwrap_or(false);
        let scanner = guard
            .scanner
            .as_mut()
            .ok_or_else(|| "no scanner connected".to_string())?;
        scanner.set_bed_rotated_180(rotated_180);
        let caps = scanner.capabilities();
        guard.caps = Some(caps.clone());
        guard.settings.set_bed_flip_180(&caps.id, rotated_180);
        let settings_copy = guard.settings.clone();

        let flipped_now = prev_rotated != rotated_180;
        let mut image_data_url = None;
        if flipped_now {
            if let Some(ref mut prescan) = guard.prescan {
                rotate_scan_image_180_in_bed(prescan, caps.bed_width_mm, caps.bed_height_mm);
                let mut display_prescan = prescan.clone();
                instant_scan_core::apply_scanner_icc_to_srgb(&mut display_prescan);
                image_data_url = Some(
                    display_prescan
                        .encode_png_data_url(1600)
                        .map_err(map_scan_err)?,
                );
            }
            for f in &mut guard.frames {
                f.center_x_mm = (caps.bed_width_mm - f.center_x_mm).clamp(0.0, caps.bed_width_mm);
                f.center_y_mm = (caps.bed_height_mm - f.center_y_mm).clamp(0.0, caps.bed_height_mm);
                f.rotation_deg = normalize_angle_deg(f.rotation_deg + 180.0);
            }
        }
        let frames = guard.frames.clone();
        drop(guard);
        let _ = settings_copy.save_default();

        Ok(FlipBedResponse {
            bed_rotated_180: caps.bed_rotated_180,
            image_data_url,
            frames,
        })
    })
    .await
    .map_err(|e| format!("set_scanner_bed_flip task failed: {e}"))?
}

#[tauri::command]
async fn add_escl_scanner(
    url: String,
    state: tauri::State<'_, SharedAppState>,
) -> Result<ScannerDescriptor, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<ScannerDescriptor, String> {
        let ep = EsclEndpoint::parse(&url).map_err(map_scan_err)?;
        let base_url = ep.base_url();
        let scanner = EsclScanner::open(&base_url).map_err(map_scan_err)?;
        let caps = scanner.capabilities();

        let settings_copy = {
            let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
            if !guard.settings.custom_escl_urls.iter().any(|u| u == &base_url) {
                guard.settings.custom_escl_urls.push(base_url.clone());
            }
            guard.settings.clone()
        };
        let _ = settings_copy.save_default();

        Ok(ScannerDescriptor {
            id: caps.id,
            name: caps.name,
            vendor: caps.vendor,
            backend: BackendKind::Escl,
            available: true,
            detail: format!("eSCL / AirScan · {base_url}"),
        })
    })
    .await
    .map_err(|e| format!("add_escl_scanner task failed: {e}"))?
}

#[tauri::command]
async fn estimate_fine_scan_time(
    frames: Vec<DetectedFrame>,
    fine_dpi: u32,
    pass_mode: String,
    state: tauri::State<'_, SharedAppState>,
) -> Result<FineScanEstimate, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<FineScanEstimate, String> {
        let guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let Some(caps) = guard.caps.as_ref() else {
            return Ok(FineScanEstimate {
                passes: 0,
                frame_count: 0,
                total_height_mm: 0.0,
                estimated_sec: 0.0,
            });
        };
        let mode = ScanPassMode::from_name(&pass_mode);
        let strips = plan_fine_scans_for_mode(
            &frames,
            caps.bed_width_mm,
            caps.bed_height_mm,
            3.0,
            fine_dpi,
            mode,
        );
        let is_virtual = caps.backend == BackendKind::VirtualFlatbed;
        Ok(estimate_fine_scan(
            &strips,
            fine_dpi,
            is_virtual,
            guard.last_sec_per_mm_300,
        ))
    })
    .await
    .map_err(|e| format!("estimate task failed: {e}"))?
}

#[tauri::command]
async fn run_prescan(
    dpi: u32,
    background_mode: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<PrescanResponse, String> {
    let shared = Arc::clone(&state.0);
    let token = cancel.begin_operation();
    let bg_mode = parse_bg_mode(&background_mode);

    tauri::async_runtime::spawn_blocking(move || -> Result<PrescanResponse, String> {
        let t0 = Instant::now();
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        let scanner = guard
            .scanner
            .as_mut()
            .ok_or_else(|| "no scanner connected".to_string())?;
        let caps = scanner.capabilities();
        let is_virtual = caps.backend == BackendKind::VirtualFlatbed;

        emit_progress(
            &app,
            ScanProgress {
                phase: "calibrating".into(),
                fraction: 0.0,
                message: "Calibrating scanner…".into(),
                elapsed_sec: 0.0,
                eta_sec: Some(if is_virtual { 0.5 } else { 16.0 }),
            },
        );

        let mut scan_started: Option<Instant> = None;
        let prescan = scanner
            .prescan_with_progress(dpi, &token, &mut |f| {
                if f > 0.0 && scan_started.is_none() {
                    scan_started = Some(Instant::now());
                }
                let elapsed = t0.elapsed().as_secs_f64();
                let eta_sec = if f >= 0.04 {
                    let s_el = scan_started
                        .map(|s| s.elapsed().as_secs_f64())
                        .unwrap_or(elapsed);
                    Some((s_el * ((1.0 - f) / f) as f64) + 1.0)
                } else {
                    Some(if is_virtual { 0.5 } else { 16.0 - elapsed.min(10.0) })
                };
                let pct = (f * 100.0).round() as u32;
                emit_progress(
                    &app,
                    ScanProgress {
                        phase: if f <= 0.0 {
                            "calibrating".into()
                        } else {
                            "scanning".into()
                        },
                        fraction: 0.05 + 0.85 * f.clamp(0.0, 1.0),
                        message: if f <= 0.0 {
                            "Calibrating scanner…".into()
                        } else {
                            format!("Prescanning… {pct}%")
                        },
                        elapsed_sec: elapsed,
                        eta_sec,
                    },
                );
            })
            .map_err(map_scan_err)?;

        if !is_virtual && caps.bed_height_mm > 10.0 {
            let scan_secs = scan_started
                .map(|s| s.elapsed().as_secs_f64())
                .unwrap_or_else(|| t0.elapsed().as_secs_f64());
            let measured = ((scan_secs - 5.5).max(3.0)) / caps.bed_height_mm;
            guard.last_sec_per_mm_300 = Some(measured.clamp(0.015, 0.12));
        }

        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        emit_progress(
            &app,
            ScanProgress {
                phase: "detecting".into(),
                fraction: 0.92,
                message: "Detecting instant frames…".into(),
                elapsed_sec: t0.elapsed().as_secs_f64(),
                eta_sec: Some(0.8),
            },
        );
        let mut det = detect_frames(
            &prescan,
            &DetectOptions {
                background_mode: bg_mode,
                ..Default::default()
            },
        );
        for f in &mut det.frames {
            f.output_rotation_deg = guard.settings.default_angle_for(f.format);
        }
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        let mut display_prescan = prescan.clone();
        instant_scan_core::apply_scanner_icc_to_srgb(&mut display_prescan);
        let data_url = display_prescan
            .encode_png_data_url(1600)
            .map_err(map_scan_err)?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }

        let resp = PrescanResponse {
            image_data_url: data_url,
            width: prescan.width,
            height: prescan.height,
            dpi: prescan.dpi,
            bed_width_mm: caps.bed_width_mm,
            bed_height_mm: caps.bed_height_mm,
            detected_background: det.background,
            frames: det.frames.clone(),
        };
        // Only commit state after the full prescan, detection, and encoding complete.
        guard.prescan = Some(prescan);
        guard.frames = det.frames;

        emit_progress(
            &app,
            ScanProgress {
                phase: "done".into(),
                fraction: 1.0,
                message: "Prescan complete".into(),
                elapsed_sec: t0.elapsed().as_secs_f64(),
                eta_sec: Some(0.0),
            },
        );
        Ok(resp)
    })
    .await
    .map_err(|e| format!("prescan task failed: {e}"))?
}

#[tauri::command]
async fn redetect_frames(
    background_mode: String,
    state: tauri::State<'_, SharedAppState>,
) -> Result<Vec<DetectedFrame>, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<DetectedFrame>, String> {
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let prescan = guard
            .prescan
            .as_ref()
            .ok_or_else(|| "no prescan available — run Prescan first".to_string())?;
        let mut det = detect_frames(
            prescan,
            &DetectOptions {
                background_mode: parse_bg_mode(&background_mode),
                ..Default::default()
            },
        );
        for f in &mut det.frames {
            f.output_rotation_deg = guard.settings.default_angle_for(f.format);
        }
        guard.frames = det.frames.clone();
        Ok(det.frames)
    })
    .await
    .map_err(|e| format!("redetect task failed: {e}"))?
}

#[tauri::command]
async fn preview_frame(
    frame: DetectedFrame,
    adjustments: Option<ColorAdjustments>,
    reframe: Option<ReframeOptions>,
    state: tauri::State<'_, SharedAppState>,
) -> Result<String, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let prescan = guard
            .prescan
            .as_ref()
            .ok_or_else(|| "no prescan available".to_string())?;
        let adj = adjustments.unwrap_or_default();
        let rf = reframe.unwrap_or_else(|| guard.settings.reframe.clone());
        preview_frame_upright_with_reframe(prescan, &frame, 840, &adj, &rf).map_err(map_scan_err)
    })
    .await
    .map_err(|e| format!("preview task failed: {e}"))?
}

#[tauri::command]
async fn auto_level_frame(
    mut frame: DetectedFrame,
    state: tauri::State<'_, SharedAppState>,
) -> Result<DetectedFrame, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<DetectedFrame, String> {
        let guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let prescan = guard
            .prescan
            .as_ref()
            .ok_or_else(|| "no prescan available".to_string())?;
        if !align_frame_to_inner_window(prescan, &mut frame, 5.0, 5.0) {
            align_frame_to_outer_edges(prescan, &mut frame, 4.0, 5.0);
        }
        Ok(frame)
    })
    .await
    .map_err(|e| format!("auto_level task failed: {e}"))?
}

#[tauri::command]
async fn refit_frame_format(
    mut frame: DetectedFrame,
    new_format: String,
    state: tauri::State<'_, SharedAppState>,
) -> Result<DetectedFrame, String> {
    let fmt = InstantFormat::from_id(&new_format)
        .ok_or_else(|| format!("unknown instant format: {new_format}"))?;
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<DetectedFrame, String> {
        let guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let prescan = guard
            .prescan
            .as_ref()
            .ok_or_else(|| "no prescan available".to_string())?;
        refit_frame_for_format(prescan, &mut frame, fmt);
        frame.output_rotation_deg = guard.settings.default_angle_for(fmt);
        Ok(frame)
    })
    .await
    .map_err(|e| format!("refit_frame_format task failed: {e}"))?
}

#[tauri::command]
async fn load_settings(state: tauri::State<'_, SharedAppState>) -> Result<AppSettings, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<AppSettings, String> {
        let guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        let mut s = guard.settings.clone();
        if s.output_dir.as_deref().map(|v| v.trim().is_empty()).unwrap_or(true) {
            s.output_dir = Some(guard.output_dir.display().to_string());
        }
        Ok(s)
    })
    .await
    .map_err(|e| format!("load_settings task failed: {e}"))?
}

#[tauri::command]
async fn save_settings(
    mut settings: AppSettings,
    state: tauri::State<'_, SharedAppState>,
) -> Result<(), String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        settings.normalize_all_angles();
        settings.adjustments = settings.adjustments.clamped();
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if let Some(dir) = settings.output_dir.as_deref().filter(|v| !v.trim().is_empty()) {
            guard.output_dir = PathBuf::from(dir);
        }
        guard.settings = settings.clone();
        drop(guard);
        settings.save_default().map_err(map_scan_err)?;
        Ok(())
    })
    .await
    .map_err(|e| format!("save_settings task failed: {e}"))?
}

#[tauri::command]
fn pick_output_dir(state: tauri::State<'_, SharedAppState>) -> Result<Option<String>, String> {
    let chosen = rfd::FileDialog::new()
        .set_title("Choose folder for saved instant scans")
        .pick_folder();
    if let Some(dir) = chosen {
        let s = dir.display().to_string();
        if let Ok(mut guard) = state.0.lock() {
            guard.output_dir = dir;
            guard.settings.output_dir = Some(s.clone());
            let _ = guard.settings.save_default();
        }
        Ok(Some(s))
    } else {
        Ok(None)
    }
}

#[tauri::command]
fn pick_lut_file() -> Result<Option<LutInfo>, String> {
    let chosen = rfd::FileDialog::new()
        .add_filter("Color LUT (.cube, Hald CLUT .png)", &["cube", "png"])
        .set_title("Choose sRGB Color LUT (.cube or Hald PNG)")
        .pick_file();
    let Some(path) = chosen else {
        return Ok(None);
    };
    let lut = ColorLut::load_cached(&path).map_err(map_scan_err)?;
    Ok(Some(lut.info(&path)))
}

#[tauri::command]
async fn inspect_lut_file(path: String) -> Result<LutInfo, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<LutInfo, String> {
        let p = PathBuf::from(&path);
        let lut = ColorLut::load_cached(&p).map_err(map_scan_err)?;
        Ok(lut.info(&p))
    })
    .await
    .map_err(|e| format!("inspect_lut_file task failed: {e}"))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn fine_scan_and_save(
    frames: Vec<DetectedFrame>,
    fine_dpi: u32,
    bit_depth: u8,
    format: String,
    output_dir: String,
    prefix: String,
    merge_strips: bool,
    pass_mode: Option<String>,
    adjustments: Option<ColorAdjustments>,
    reframe: Option<ReframeOptions>,
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<FineScanResponse, String> {
    let depth = BitDepth::from_bits(bit_depth).map_err(map_scan_err)?;
    let export_fmt = ExportFormat::from_name(&format).map_err(map_scan_err)?;
    let out_dir = PathBuf::from(output_dir);
    let adj = adjustments.unwrap_or_default().clamped();
    let reframe_opts = reframe.map(|r| r.clamped());
    let mode = match pass_mode.as_deref() {
        Some(m) => ScanPassMode::from_name(m),
        None => {
            if merge_strips {
                ScanPassMode::Smart
            } else {
                ScanPassMode::PerFrame
            }
        }
    };
    let shared = Arc::clone(&state.0);
    let token = cancel.begin_operation();

    tauri::async_runtime::spawn_blocking(move || -> Result<FineScanResponse, String> {
        let t0 = Instant::now();
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        guard.output_dir = out_dir.clone();
        guard.frames = frames.clone();
        let sec_per_mm_300 = guard.last_sec_per_mm_300;
        let rf = reframe_opts
            .clone()
            .unwrap_or_else(|| guard.settings.reframe.clone())
            .clamped();

        let scanner = guard
            .scanner
            .as_mut()
            .ok_or_else(|| "no scanner connected".to_string())?;
        let caps = scanner.capabilities();
        let is_virtual = caps.backend == BackendKind::VirtualFlatbed;

        let strips = plan_fine_scans_for_mode(
            &frames,
            caps.bed_width_mm,
            caps.bed_height_mm,
            3.0,
            fine_dpi,
            mode,
        );
        if strips.is_empty() {
            return Err("no enabled frames to scan".to_string());
        }
        let est = estimate_fine_scan(&strips, fine_dpi, is_virtual, sec_per_mm_300);
        let total_height_mm = est.total_height_mm.max(1.0);
        let total_frames = est.frame_count.max(1);
        let total_strips = strips.len();
        let rectify_opts = RectifyOptions::default();

        // Stage 1: complete all scanning, rectification, and adjustments in memory first.
        let mut ready: Vec<(DetectedFrame, ScanImage, Option<ScanImage>)> =
            Vec::with_capacity(total_frames);
        let mut done_height_mm = 0.0f64;
        let mut rectified_count = 0usize;

        for (s_idx, strip) in strips.iter().enumerate() {
            if token.load(Ordering::Acquire) {
                return Err(CANCELLED_ERR.to_string());
            }
            let strip_weight = strip.rect_mm.height_mm / total_height_mm;
            let base_frac = (done_height_mm / total_height_mm) * 0.84;
            let strip_est = estimate_fine_scan(
                std::slice::from_ref(strip),
                fine_dpi,
                is_virtual,
                sec_per_mm_300,
            )
            .estimated_sec;
            let remaining_strips_est = if s_idx + 1 < total_strips {
                estimate_fine_scan(&strips[s_idx + 1..], fine_dpi, is_virtual, sec_per_mm_300)
                    .estimated_sec
            } else {
                0.0
            };

            let mut strip_started: Option<Instant> = None;
            let region = scanner
                .scan_region_with_progress(
                    &ScanRequest {
                        rect_mm: strip.rect_mm,
                        dpi: fine_dpi,
                        bit_depth: depth,
                        preview: false,
                    },
                    &token,
                    &mut |f| {
                        if f > 0.0 && strip_started.is_none() {
                            strip_started = Some(Instant::now());
                        }
                        let elapsed = t0.elapsed().as_secs_f64();
                        let strip_eta = if f >= 0.04 {
                            let s_el = strip_started
                                .map(|s| s.elapsed().as_secs_f64())
                                .unwrap_or(elapsed);
                            s_el * ((1.0 - f) / f) as f64
                        } else {
                            strip_est
                        };
                        let total_eta = strip_eta + remaining_strips_est + (total_frames as f64 * 0.45);
                        let overall = (base_frac + strip_weight * 0.84 * f as f64).clamp(0.0, 0.84) as f32;
                        let pct = (f * 100.0).round() as u32;
                        emit_progress(
                            &app,
                            ScanProgress {
                                phase: if f <= 0.0 {
                                    "calibrating".into()
                                } else {
                                    "scanning".into()
                                },
                                fraction: overall,
                                message: if f <= 0.0 {
                                    format!("Calibrating pass {}/{total_strips}…", s_idx + 1)
                                } else {
                                    format!("Scanning pass {}/{total_strips}… {pct}%", s_idx + 1)
                                },
                                elapsed_sec: elapsed,
                                eta_sec: Some(total_eta.max(0.0)),
                            },
                        );
                    },
                )
                .map_err(map_scan_err)?;

            done_height_mm += strip.rect_mm.height_mm;

            for &fi in &strip.frame_indices {
                if token.load(Ordering::Acquire) {
                    return Err(CANCELLED_ERR.to_string());
                }
                rectified_count += 1;
                let frac = 0.84 + 0.12 * (rectified_count as f32 / total_frames as f32);
                emit_progress(
                    &app,
                    ScanProgress {
                        phase: "rectifying".into(),
                        fraction: frac,
                        message: format!("Rectifying & applying tone curve ({rectified_count}/{total_frames})…"),
                        elapsed_sec: t0.elapsed().as_secs_f64(),
                        eta_sec: Some(((total_frames - rectified_count) as f64 * 0.45).max(0.1)),
                    },
                );
                let frame = &frames[fi];
                let out = process_rectified_frame(
                    &region,
                    frame,
                    &rectify_opts,
                    &adj,
                    &rf,
                    &token,
                )
                .map_err(map_scan_err)?;
                ready.push((frame.clone(), out.primary, out.inner_content));
            }
        }

        // Release scanner lock before writing files so UI stays responsive.
        drop(guard);

        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }

        // Stage 2: write files atomically — roll back every written file if cancelled or errored.
        let export_opts = ExportOptions {
            output_dir: out_dir,
            prefix,
            format: export_fmt,
        };
        let mut written_paths: Vec<PathBuf> = Vec::with_capacity(ready.len() * 2);
        let mut saved: Vec<SavedScanRecord> = Vec::with_capacity(ready.len() * 2);
        let mut seq = 1u32;

        let rollback = |paths: &[PathBuf]| {
            for p in paths {
                let _ = std::fs::remove_file(p);
            }
        };

        for (i, (frame, rectified, inner_opt)) in ready.iter().enumerate() {
            if token.load(Ordering::Acquire) {
                rollback(&written_paths);
                return Err(CANCELLED_ERR.to_string());
            }
            emit_progress(
                &app,
                ScanProgress {
                    phase: "saving".into(),
                    fraction: 0.96 + 0.04 * (i as f32 / ready.len().max(1) as f32),
                    message: format!("Saving {}/{}…", i + 1, ready.len()),
                    elapsed_sec: t0.elapsed().as_secs_f64(),
                    eta_sec: Some(0.2),
                },
            );
            let path = match save_scan_image(rectified, frame.format, &export_opts, seq) {
                Ok(p) => p,
                Err(e) => {
                    rollback(&written_paths);
                    return Err(map_scan_err(e));
                }
            };
            written_paths.push(path.clone());
            seq += 1;

            if token.load(Ordering::Acquire) {
                rollback(&written_paths);
                return Err(CANCELLED_ERR.to_string());
            }
            let thumb = match rectified.encode_png_data_url(1200) {
                Ok(t) => t,
                Err(e) => {
                    rollback(&written_paths);
                    return Err(map_scan_err(e));
                }
            };
            saved.push(SavedScanRecord {
                frame_id: frame.id.clone(),
                label: frame.label.clone(),
                path: path.display().to_string(),
                width: rectified.width,
                height: rectified.height,
                dpi: rectified.dpi,
                is_inner: false,
                thumb_data_url: thumb,
            });

            if let Some(inner) = inner_opt {
                if token.load(Ordering::Acquire) {
                    rollback(&written_paths);
                    return Err(CANCELLED_ERR.to_string());
                }
                let inner_path = companion_output_path(&path, "inner");
                if let Err(e) = write_scan_image_to_path(inner, &inner_path, export_fmt) {
                    rollback(&written_paths);
                    return Err(map_scan_err(e));
                }
                written_paths.push(inner_path.clone());
                let inner_thumb = match inner.encode_png_data_url(1200) {
                    Ok(t) => t,
                    Err(e) => {
                        rollback(&written_paths);
                        return Err(map_scan_err(e));
                    }
                };
                saved.push(SavedScanRecord {
                    frame_id: frame.id.clone(),
                    label: format!("{} (Inner)", frame.label),
                    path: inner_path.display().to_string(),
                    width: inner.width,
                    height: inner.height,
                    dpi: inner.dpi,
                    is_inner: true,
                    thumb_data_url: inner_thumb,
                });
            }
        }

        if token.load(Ordering::Acquire) {
            rollback(&written_paths);
            return Err(CANCELLED_ERR.to_string());
        }

        let elapsed_sec = t0.elapsed().as_secs_f64();
        emit_progress(
            &app,
            ScanProgress {
                phase: "done".into(),
                fraction: 1.0,
                message: format!("Saved {} file(s) in {:.1}s", saved.len(), elapsed_sec),
                elapsed_sec,
                eta_sec: Some(0.0),
            },
        );

        Ok(FineScanResponse {
            strips_scanned: strips.len(),
            elapsed_sec,
            saved,
        })
    })
    .await
    .map_err(|e| format!("fine scan task failed: {e}"))?
}

pub fn run() {
    tauri::Builder::default()
        .manage(SharedAppState(Arc::new(Mutex::new(AppState::default()))))
        .manage(CancelController::default())
        .invoke_handler(tauri::generate_handler![
            list_scanners,
            get_default_output_dir,
            load_settings,
            save_settings,
            cancel_operation,
            connect_scanner,
            set_scanner_bed_flip,
            add_escl_scanner,
            load_virtual_bed_file,
            estimate_fine_scan_time,
            run_prescan,
            redetect_frames,
            preview_frame,
            auto_level_frame,
            refit_frame_format,
            pick_output_dir,
            pick_lut_file,
            inspect_lut_file,
            fine_scan_and_save,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Instant Scan desktop application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(cancel) = app_handle.try_state::<CancelController>() {
                    cancel.cancel_current();
                }
                if let Some(shared) = app_handle.try_state::<SharedAppState>() {
                    if let Ok(mut guard) = shared.0.try_lock() {
                        if let Some(mut scanner) = guard.scanner.take() {
                            let _ = scanner.close();
                        }
                    }
                }
            }
        });
}
