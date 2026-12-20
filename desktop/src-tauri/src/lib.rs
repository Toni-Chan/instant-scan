use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use instant_scan_core::scanner::virtual_bed::VirtualFlatbedScanner;
use instant_scan_core::{
    apply_color_adjustments, detect_frames, discover_scanners, open_scanner, plan_fine_scans,
    preview_frame_upright_adjusted, rectify_frame_cancellable, save_scan_image, BackgroundMode,
    BitDepth, ColorAdjustments, DetectOptions, DetectedBackground, DetectedFrame, ExportFormat,
    ExportOptions, FlatbedScanner, RectifyOptions, ScanError, ScanImage, ScanRequest,
    ScannerCapabilities, ScannerDescriptor,
};
use serde::Serialize;

const CANCELLED_ERR: &str = "CANCELLED";

struct AppState {
    scanner: Option<Box<dyn FlatbedScanner>>,
    caps: Option<ScannerCapabilities>,
    prescan: Option<ScanImage>,
    frames: Vec<DetectedFrame>,
    output_dir: PathBuf,
}

impl Default for AppState {
    fn default() -> Self {
        let default_dir = std::env::var("HOME")
            .map(|h| PathBuf::from(h).join("Pictures").join("InstantScans"))
            .unwrap_or_else(|_| PathBuf::from("./instant-scans"));
        Self {
            scanner: None,
            caps: None,
            prescan: None,
            frames: Vec::new(),
            output_dir: default_dir,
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
    thumb_data_url: String,
}

#[derive(Serialize)]
struct FineScanResponse {
    strips_scanned: usize,
    saved: Vec<SavedScanRecord>,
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

#[tauri::command]
fn list_scanners() -> Vec<ScannerDescriptor> {
    discover_scanners()
}

#[tauri::command]
fn get_default_output_dir(state: tauri::State<'_, SharedAppState>) -> String {
    state
        .0
        .lock()
        .map(|s| s.output_dir.display().to_string())
        .unwrap_or_else(|_| "./instant-scans".to_string())
}

#[tauri::command]
fn cancel_operation(cancel: tauri::State<'_, CancelController>) {
    cancel.cancel_current();
}

#[tauri::command]
fn connect_scanner(
    id: String,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<ScannerCapabilities, String> {
    cancel.cancel_current();
    let mut guard = state.0.lock().map_err(|_| "state lock poisoned".to_string())?;
    if let Some(mut old) = guard.scanner.take() {
        let _ = old.close();
    }
    let scanner = open_scanner(&id).map_err(map_scan_err)?;
    let caps = scanner.capabilities();
    guard.caps = Some(caps.clone());
    guard.prescan = None;
    guard.frames.clear();
    guard.scanner = Some(scanner);
    Ok(caps)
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
    let scanner = VirtualFlatbedScanner::from_image_file(&path, dpi).map_err(map_scan_err)?;
    let caps = scanner.capabilities();

    let mut guard = state.0.lock().map_err(|_| "state lock poisoned".to_string())?;
    if let Some(mut old) = guard.scanner.take() {
        let _ = old.close();
    }
    guard.caps = Some(caps.clone());
    guard.prescan = None;
    guard.frames.clear();
    guard.scanner = Some(Box::new(scanner));
    Ok(Some(caps))
}

#[tauri::command]
async fn run_prescan(
    dpi: u32,
    background_mode: String,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<PrescanResponse, String> {
    let shared = Arc::clone(&state.0);
    let token = cancel.begin_operation();
    let bg_mode = parse_bg_mode(&background_mode);

    tauri::async_runtime::spawn_blocking(move || -> Result<PrescanResponse, String> {
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        let scanner = guard
            .scanner
            .as_mut()
            .ok_or_else(|| "no scanner connected".to_string())?;
        let caps = scanner.capabilities();
        let prescan = scanner
            .prescan_cancellable(dpi, &token)
            .map_err(map_scan_err)?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        let det = detect_frames(
            &prescan,
            &DetectOptions {
                background_mode: bg_mode,
                ..Default::default()
            },
        );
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
        Ok(resp)
    })
    .await
    .map_err(|e| format!("prescan task failed: {e}"))?
}

#[tauri::command]
fn redetect_frames(
    background_mode: String,
    state: tauri::State<'_, SharedAppState>,
) -> Result<Vec<DetectedFrame>, String> {
    let mut guard = state.0.lock().map_err(|_| "state lock poisoned".to_string())?;
    let prescan = guard
        .prescan
        .as_ref()
        .ok_or_else(|| "no prescan available — run Prescan first".to_string())?;
    let det = detect_frames(
        prescan,
        &DetectOptions {
            background_mode: parse_bg_mode(&background_mode),
            ..Default::default()
        },
    );
    guard.frames = det.frames.clone();
    Ok(det.frames)
}

#[tauri::command]
fn preview_frame(
    frame: DetectedFrame,
    adjustments: Option<ColorAdjustments>,
    state: tauri::State<'_, SharedAppState>,
) -> Result<String, String> {
    let guard = state.0.lock().map_err(|_| "state lock poisoned".to_string())?;
    let prescan = guard
        .prescan
        .as_ref()
        .ok_or_else(|| "no prescan available".to_string())?;
    let adj = adjustments.unwrap_or_default();
    preview_frame_upright_adjusted(prescan, &frame, 420, &adj)
        .map_err(map_scan_err)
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
        }
        Ok(Some(s))
    } else {
        Ok(None)
    }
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
    adjustments: Option<ColorAdjustments>,
    state: tauri::State<'_, SharedAppState>,
    cancel: tauri::State<'_, CancelController>,
) -> Result<FineScanResponse, String> {
    let depth = BitDepth::from_bits(bit_depth).map_err(map_scan_err)?;
    let export_fmt = ExportFormat::from_name(&format).map_err(map_scan_err)?;
    let out_dir = PathBuf::from(output_dir);
    let adj = adjustments.unwrap_or_default().clamped();
    let shared = Arc::clone(&state.0);
    let token = cancel.begin_operation();

    tauri::async_runtime::spawn_blocking(move || -> Result<FineScanResponse, String> {
        let mut guard = shared.lock().map_err(|_| "state lock poisoned".to_string())?;
        if token.load(Ordering::Acquire) {
            return Err(CANCELLED_ERR.to_string());
        }
        guard.output_dir = out_dir.clone();
        guard.frames = frames.clone();

        let scanner = guard
            .scanner
            .as_mut()
            .ok_or_else(|| "no scanner connected".to_string())?;
        let caps = scanner.capabilities();

        let strips =
            plan_fine_scans(&frames, caps.bed_width_mm, caps.bed_height_mm, 3.0, merge_strips);
        if strips.is_empty() {
            return Err("no enabled frames to scan".to_string());
        }

        let rectify_opts = RectifyOptions::default();

        // Stage 1: complete all scanning, rectification, and adjustments in memory first.
        let mut ready: Vec<(DetectedFrame, ScanImage)> = Vec::with_capacity(frames.len());
        for strip in &strips {
            if token.load(Ordering::Acquire) {
                return Err(CANCELLED_ERR.to_string());
            }
            let region = scanner
                .scan_region_cancellable(
                    &ScanRequest {
                        rect_mm: strip.rect_mm,
                        dpi: fine_dpi,
                        bit_depth: depth,
                        preview: false,
                    },
                    &token,
                )
                .map_err(map_scan_err)?;

            for &fi in &strip.frame_indices {
                if token.load(Ordering::Acquire) {
                    return Err(CANCELLED_ERR.to_string());
                }
                let frame = &frames[fi];
                let mut rectified = rectify_frame_cancellable(&region, frame, &rectify_opts, &token)
                    .map_err(map_scan_err)?;
                apply_color_adjustments(&mut rectified, &adj);
                ready.push((frame.clone(), rectified));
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
        let mut written_paths: Vec<PathBuf> = Vec::with_capacity(ready.len());
        let mut saved: Vec<SavedScanRecord> = Vec::with_capacity(ready.len());
        let mut seq = 1u32;

        let rollback = |paths: &[PathBuf]| {
            for p in paths {
                let _ = std::fs::remove_file(p);
            }
        };

        for (frame, rectified) in &ready {
            if token.load(Ordering::Acquire) {
                rollback(&written_paths);
                return Err(CANCELLED_ERR.to_string());
            }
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
            let thumb = match rectified.encode_png_data_url(280) {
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
                thumb_data_url: thumb,
            });
        }

        if token.load(Ordering::Acquire) {
            rollback(&written_paths);
            return Err(CANCELLED_ERR.to_string());
        }

        Ok(FineScanResponse {
            strips_scanned: strips.len(),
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
            cancel_operation,
            connect_scanner,
            load_virtual_bed_file,
            run_prescan,
            redetect_frames,
            preview_frame,
            pick_output_dir,
            fine_scan_and_save,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Instant Scan desktop application");
}
