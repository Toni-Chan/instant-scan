use std::path::PathBuf;
use std::sync::Mutex;

use instant_scan_core::scanner::virtual_bed::VirtualFlatbedScanner;
use instant_scan_core::{
    apply_color_adjustments, detect_frames, discover_scanners, open_scanner, plan_fine_scans,
    preview_frame_upright_adjusted, rectify_frame, save_scan_image, BackgroundMode, BitDepth,
    ColorAdjustments, DetectOptions, DetectedBackground, DetectedFrame, ExportFormat,
    ExportOptions, FlatbedScanner, RectifyOptions, ScanImage, ScanRequest, ScannerCapabilities,
    ScannerDescriptor,
};
use serde::Serialize;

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

#[tauri::command]
fn list_scanners() -> Vec<ScannerDescriptor> {
    discover_scanners()
}

#[tauri::command]
fn get_default_output_dir(state: tauri::State<'_, Mutex<AppState>>) -> String {
    state
        .lock()
        .map(|s| s.output_dir.display().to_string())
        .unwrap_or_else(|_| "./instant-scans".to_string())
}

#[tauri::command]
fn connect_scanner(
    id: String,
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<ScannerCapabilities, String> {
    let mut guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
    if let Some(mut old) = guard.scanner.take() {
        let _ = old.close();
    }
    let scanner = open_scanner(&id).map_err(|e| e.to_string())?;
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
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<Option<ScannerCapabilities>, String> {
    let path = rfd::FileDialog::new()
        .add_filter("Images", &["png", "jpg", "jpeg", "tif", "tiff"])
        .set_title("Open flatbed scan image")
        .pick_file();
    let Some(path) = path else {
        return Ok(None);
    };
    let scanner = VirtualFlatbedScanner::from_image_file(&path, dpi).map_err(|e| e.to_string())?;
    let caps = scanner.capabilities();

    let mut guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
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
fn run_prescan(
    dpi: u32,
    background_mode: String,
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<PrescanResponse, String> {
    let mut guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
    let scanner = guard
        .scanner
        .as_mut()
        .ok_or_else(|| "no scanner connected".to_string())?;
    let caps = scanner.capabilities();
    let prescan = scanner.prescan(dpi).map_err(|e| e.to_string())?;
    let det = detect_frames(
        &prescan,
        &DetectOptions {
            background_mode: parse_bg_mode(&background_mode),
            ..Default::default()
        },
    );
    let data_url = prescan.encode_png_data_url(1600).map_err(|e| e.to_string())?;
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
    guard.prescan = Some(prescan);
    guard.frames = det.frames;
    Ok(resp)
}

#[tauri::command]
fn redetect_frames(
    background_mode: String,
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<Vec<DetectedFrame>, String> {
    let mut guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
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
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<String, String> {
    let guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
    let prescan = guard
        .prescan
        .as_ref()
        .ok_or_else(|| "no prescan available".to_string())?;
    preview_frame_upright_adjusted(prescan, &frame, 420, adjustments.unwrap_or_default())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn pick_output_dir(state: tauri::State<'_, Mutex<AppState>>) -> Result<Option<String>, String> {
    let chosen = rfd::FileDialog::new()
        .set_title("Choose folder for saved instant scans")
        .pick_folder();
    if let Some(dir) = chosen {
        let s = dir.display().to_string();
        if let Ok(mut guard) = state.lock() {
            guard.output_dir = dir;
        }
        Ok(Some(s))
    } else {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn fine_scan_and_save(
    frames: Vec<DetectedFrame>,
    fine_dpi: u32,
    bit_depth: u8,
    format: String,
    output_dir: String,
    prefix: String,
    merge_strips: bool,
    adjustments: Option<ColorAdjustments>,
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<FineScanResponse, String> {
    let depth = BitDepth::from_bits(bit_depth).map_err(|e| e.to_string())?;
    let export_fmt = ExportFormat::from_name(&format).map_err(|e| e.to_string())?;
    let out_dir = PathBuf::from(output_dir);
    let adj = adjustments.unwrap_or_default().clamped();

    let mut guard = state.lock().map_err(|_| "state lock poisoned".to_string())?;
    guard.output_dir = out_dir.clone();
    guard.frames = frames.clone();

    let scanner = guard
        .scanner
        .as_mut()
        .ok_or_else(|| "no scanner connected".to_string())?;
    let caps = scanner.capabilities();

    let strips = plan_fine_scans(&frames, caps.bed_width_mm, caps.bed_height_mm, 3.0, merge_strips);
    if strips.is_empty() {
        return Err("no enabled frames to scan".to_string());
    }

    let export_opts = ExportOptions {
        output_dir: out_dir,
        prefix,
        format: export_fmt,
    };
    let rectify_opts = RectifyOptions::default();

    let mut saved = Vec::new();
    let mut seq = 1u32;

    for strip in &strips {
        let region = scanner
            .scan_region(&ScanRequest {
                rect_mm: strip.rect_mm,
                dpi: fine_dpi,
                bit_depth: depth,
                preview: false,
            })
            .map_err(|e| e.to_string())?;

        for &fi in &strip.frame_indices {
            let frame = &frames[fi];
            let mut rectified =
                rectify_frame(&region, frame, &rectify_opts).map_err(|e| e.to_string())?;
            apply_color_adjustments(&mut rectified, adj);
            let path = save_scan_image(&rectified, frame.format, &export_opts, seq)
                .map_err(|e| e.to_string())?;
            seq += 1;
            let thumb = rectified
                .encode_png_data_url(280)
                .map_err(|e| e.to_string())?;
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
    }

    Ok(FineScanResponse {
        strips_scanned: strips.len(),
        saved,
    })
}

pub fn run() {
    tauri::Builder::default()
        .manage(Mutex::new(AppState::default()))
        .invoke_handler(tauri::generate_handler![
            list_scanners,
            get_default_output_dir,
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
