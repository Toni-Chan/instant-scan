pub mod esci;
pub mod escl;
#[cfg(feature = "epson-interpreter")]
pub mod epson_interpreter;
pub mod virtual_bed;
#[cfg(target_os = "windows")]
pub mod windows_usbscan;
#[cfg(target_os = "windows")]
pub mod windows_wia;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ScanError;
use crate::image_buf::{BitDepth, ScanImage};
use crate::settings::AppSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    EpsonInterpreter,
    WindowsWia,
    VirtualFlatbed,
    Sane,
    Escl,
    ImageCapture,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannerCapabilities {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub backend: BackendKind,
    pub bed_width_mm: f64,
    pub bed_height_mm: f64,
    pub supported_dpis: Vec<u32>,
    pub supports_16bit: bool,
    pub icc_profile_path: Option<PathBuf>,
    #[serde(default)]
    pub bed_rotated_180: bool,
}

/// Axis-aligned scan window in flatbed millimeter coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScanRectMm {
    pub x_mm: f64,
    pub y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

impl ScanRectMm {
    pub fn clamp_to_bed(self, bed_w_mm: f64, bed_h_mm: f64) -> Result<Self, ScanError> {
        let x0 = self.x_mm.clamp(0.0, bed_w_mm);
        let y0 = self.y_mm.clamp(0.0, bed_h_mm);
        let x1 = (self.x_mm + self.width_mm).clamp(0.0, bed_w_mm);
        let y1 = (self.y_mm + self.height_mm).clamp(0.0, bed_h_mm);
        let width_mm = x1 - x0;
        let height_mm = y1 - y0;
        if width_mm <= 0.5 || height_mm <= 0.5 {
            return Err(ScanError::InvalidRect(format!(
                "clamped rectangle is too small: ({x0:.2}, {y0:.2}) {width_mm:.2}x{height_mm:.2} mm"
            )));
        }
        Ok(Self {
            x_mm: x0,
            y_mm: y0,
            width_mm,
            height_mm,
        })
    }

    pub fn full_bed(bed_w_mm: f64, bed_h_mm: f64) -> Self {
        Self {
            x_mm: 0.0,
            y_mm: 0.0,
            width_mm: bed_w_mm,
            height_mm: bed_h_mm,
        }
    }
}

/// Map a scan rectangle between user-facing bed coordinates and 180°-rotated hardware bed coordinates.
pub fn rotate_rect_180_mm(rect: ScanRectMm, bed_w: f64, bed_h: f64) -> ScanRectMm {
    ScanRectMm {
        x_mm: (bed_w - (rect.x_mm + rect.width_mm)).max(0.0),
        y_mm: (bed_h - (rect.y_mm + rect.height_mm)).max(0.0),
        width_mm: rect.width_mm,
        height_mm: rect.height_mm,
    }
}

/// Rotate a scanned image 180° in-place and mirror its `origin_mm` within `(bed_w, bed_h)`.
pub fn rotate_scan_image_180_in_bed(img: &mut ScanImage, bed_w: f64, bed_h: f64) {
    let hw_x1 = img.origin_mm.0 + img.width_mm();
    let hw_y1 = img.origin_mm.1 + img.height_mm();
    img.rotate_180_in_place();
    img.origin_mm = ((bed_w - hw_x1).max(0.0), (bed_h - hw_y1).max(0.0));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRequest {
    pub rect_mm: ScanRectMm,
    pub dpi: u32,
    pub bit_depth: BitDepth,
    pub preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannerDescriptor {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub backend: BackendKind,
    pub available: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    pub phase: String,
    pub fraction: f32,
    pub message: String,
    pub elapsed_sec: f64,
    pub eta_sec: Option<f64>,
}

/// Pluggable flatbed scanner interface implemented by Epson direct USB interpreter,
/// Windows WIA 2.0, eSCL/AirScan, virtual/file-backed flatbeds, and future SANE / ImageCapture backends.
pub trait FlatbedScanner: Send {
    fn capabilities(&self) -> ScannerCapabilities;
    fn bed_rotated_180(&self) -> bool {
        self.capabilities().bed_rotated_180
    }
    fn set_bed_rotated_180(&mut self, _rotated: bool) {}
    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError>;
    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError>;
    fn prescan_cancellable(&mut self, dpi: u32, cancel: &AtomicBool) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let img = self.prescan(dpi)?;
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        Ok(img)
    }
    fn prescan_with_progress(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        on_progress(0.0);
        let img = self.prescan_cancellable(dpi, cancel)?;
        on_progress(1.0);
        Ok(img)
    }
    fn scan_region_cancellable(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let img = self.scan_region(req)?;
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        Ok(img)
    }
    fn scan_region_with_progress(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        on_progress(0.0);
        let img = self.scan_region_cancellable(req, cancel)?;
        on_progress(1.0);
        Ok(img)
    }
    fn close(&mut self) -> Result<(), ScanError>;
}

/// Wrapper adding toggleable 180° bed orientation around any `FlatbedScanner` backend
/// (WIA, eSCL, virtual/file flatbeds, etc.) with exact bijective subregion mapping.
pub struct OrientedScanner {
    inner: Box<dyn FlatbedScanner>,
    rotate_bed_180: bool,
}

impl OrientedScanner {
    pub fn new(inner: Box<dyn FlatbedScanner>, rotate_bed_180: bool) -> Self {
        Self {
            inner,
            rotate_bed_180,
        }
    }
}

impl FlatbedScanner for OrientedScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        let mut caps = self.inner.capabilities();
        caps.bed_rotated_180 = self.rotate_bed_180;
        caps
    }

    fn bed_rotated_180(&self) -> bool {
        self.rotate_bed_180
    }

    fn set_bed_rotated_180(&mut self, rotated: bool) {
        self.rotate_bed_180 = rotated;
    }

    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.prescan_with_progress(dpi, &never, &mut |_| {})
    }

    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_region_with_progress(req, &never, &mut |_| {})
    }

    fn prescan_cancellable(&mut self, dpi: u32, cancel: &AtomicBool) -> Result<ScanImage, ScanError> {
        self.prescan_with_progress(dpi, cancel, &mut |_| {})
    }

    fn prescan_with_progress(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let caps = self.inner.capabilities();
        let mut img = self.inner.prescan_with_progress(dpi, cancel, on_progress)?;
        if self.rotate_bed_180 {
            rotate_scan_image_180_in_bed(&mut img, caps.bed_width_mm, caps.bed_height_mm);
        }
        Ok(img)
    }

    fn scan_region_cancellable(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.scan_region_with_progress(req, cancel, &mut |_| {})
    }

    fn scan_region_with_progress(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let caps = self.inner.capabilities();
        let hw_req = if self.rotate_bed_180 {
            let clamped = req.rect_mm.clamp_to_bed(caps.bed_width_mm, caps.bed_height_mm)?;
            ScanRequest {
                rect_mm: rotate_rect_180_mm(clamped, caps.bed_width_mm, caps.bed_height_mm),
                dpi: req.dpi,
                bit_depth: req.bit_depth,
                preview: req.preview,
            }
        } else {
            req.clone()
        };
        let mut img = self
            .inner
            .scan_region_with_progress(&hw_req, cancel, on_progress)?;
        if self.rotate_bed_180 {
            rotate_scan_image_180_in_bed(&mut img, caps.bed_width_mm, caps.bed_height_mm);
        }
        Ok(img)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        self.inner.close()
    }
}

/// Discover all available scanners across enabled backends (Epson direct, Windows WIA 2.0,
/// eSCL / AirScan network & IPP-USB, and virtual presets).
pub fn discover_scanners() -> Vec<ScannerDescriptor> {
    let settings = AppSettings::load_default();
    discover_scanners_with_escl_urls(&settings.custom_escl_urls)
}

/// Discover scanners across all backends using an explicit list of custom eSCL URLs.
pub fn discover_scanners_with_escl_urls(extra_escl_urls: &[String]) -> Vec<ScannerDescriptor> {
    let mut out = Vec::new();

    #[cfg(feature = "epson-interpreter")]
    {
        out.extend(epson_interpreter::discover_epson_scanners());
    }

    #[cfg(target_os = "windows")]
    {
        out.extend(windows_wia::discover_wia_scanners());
    }

    out.extend(escl::discover_escl_scanners(extra_escl_urls));
    out.extend(virtual_bed::virtual_scanner_descriptors());
    out
}

fn env_bed_rotate_override() -> Option<bool> {
    match std::env::var("INSTANT_SCAN_ROTATE_BED_180") {
        Ok(v) if v.trim() == "1" || v.trim().eq_ignore_ascii_case("true") => Some(true),
        Ok(v) if v.trim() == "0" || v.trim().eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// Open a scanner by descriptor ID (e.g. `auto`, `epson:ES00DD`, `wia:...`, `escl:http://...`,
/// `virtual:dark-mixed`, `virtual:white-lid`).
pub fn open_scanner(id: &str) -> Result<Box<dyn FlatbedScanner>, ScanError> {
    let settings = AppSettings::load_default();

    let resolved_id: String = if id.eq_ignore_ascii_case("auto") {
        let all = discover_scanners_with_escl_urls(&settings.custom_escl_urls);
        all.iter()
            .find(|s| s.available && s.backend == BackendKind::EpsonInterpreter)
            .or_else(|| all.iter().find(|s| s.available && s.backend == BackendKind::WindowsWia))
            .or_else(|| all.iter().find(|s| s.available && s.backend == BackendKind::Escl))
            .or_else(|| all.iter().find(|s| s.available))
            .map(|s| s.id.clone())
            .unwrap_or_else(|| "virtual:dark-mixed".to_string())
    } else {
        id.to_string()
    };

    let mut scanner: Box<dyn FlatbedScanner> = match resolved_id.as_str() {
        "virtual:dark-mixed" => Box::new(OrientedScanner::new(
            Box::new(virtual_bed::VirtualFlatbedScanner::from_preset(
                virtual_bed::VirtualBedPreset::DarkMixed,
            )),
            false,
        )),
        "virtual:white-lid" => Box::new(OrientedScanner::new(
            Box::new(virtual_bed::VirtualFlatbedScanner::from_preset(
                virtual_bed::VirtualBedPreset::WhiteLid,
            )),
            false,
        )),
        #[cfg(any(all(feature = "usb", target_os = "macos"), target_os = "windows"))]
        #[cfg(feature = "epson-interpreter")]
        other if other.starts_with("epson:") => {
            let model_id = other.trim_start_matches("epson:");
            Box::new(epson_interpreter::EpsonInterpreterScanner::open_model(model_id)?)
        }
        #[cfg(target_os = "windows")]
        other if other.starts_with("wia:") => {
            let dev_id = other.trim_start_matches("wia:");
            Box::new(OrientedScanner::new(
                Box::new(windows_wia::WiaFlatbedScanner::open(dev_id)?),
                false,
            ))
        }
        other if other.starts_with("escl:") || other.starts_with("http://") => {
            let url = other.trim_start_matches("escl:");
            Box::new(OrientedScanner::new(
                Box::new(escl::EsclScanner::open(url)?),
                false,
            ))
        }
        other => {
            return Err(ScanError::NoScanner(format!(
                "unknown or unsupported scanner id: {other}"
            )));
        }
    };

    let caps_id = scanner.capabilities().id;
    // Precedence: explicit env override > persisted per-scanner user setting > backend hardware default.
    if let Some(env_rot) = env_bed_rotate_override() {
        scanner.set_bed_rotated_180(env_rot);
    } else if let Some(saved_rot) = settings.bed_flip_override_for(&caps_id) {
        scanner.set_bed_rotated_180(saved_rot);
    }

    Ok(scanner)
}
