pub mod esci;
#[cfg(feature = "epson-interpreter")]
pub mod epson_interpreter;
pub mod virtual_bed;
#[cfg(target_os = "windows")]
pub mod windows_usbscan;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ScanError;
use crate::image_buf::{BitDepth, ScanImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    EpsonInterpreter,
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
/// virtual/file-backed flatbeds, and future SANE / eSCL / ImageCapture backends.
pub trait FlatbedScanner: Send {
    fn capabilities(&self) -> ScannerCapabilities;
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

/// Discover all available scanners across enabled backends.
pub fn discover_scanners() -> Vec<ScannerDescriptor> {
    let mut out = Vec::new();

    #[cfg(feature = "epson-interpreter")]
    {
        out.extend(epson_interpreter::discover_epson_scanners());
    }

    out.extend(virtual_bed::virtual_scanner_descriptors());
    out
}

/// Open a scanner by descriptor ID (e.g. `virtual:dark-mixed`, `virtual:white-lid`, `epson:ES00A1`).
pub fn open_scanner(id: &str) -> Result<Box<dyn FlatbedScanner>, ScanError> {
    match id {
        "virtual:dark-mixed" => Ok(Box::new(virtual_bed::VirtualFlatbedScanner::from_preset(
            virtual_bed::VirtualBedPreset::DarkMixed,
        ))),
        "virtual:white-lid" => Ok(Box::new(virtual_bed::VirtualFlatbedScanner::from_preset(
            virtual_bed::VirtualBedPreset::WhiteLid,
        ))),
        #[cfg(all(feature = "usb", feature = "epson-interpreter"))]
        other if other.starts_with("epson:") => {
            let model_id = other.trim_start_matches("epson:");
            let scanner = epson_interpreter::EpsonInterpreterScanner::open_model(model_id)?;
            Ok(Box::new(scanner))
        }
        other => Err(ScanError::NoScanner(format!("unknown scanner id: {other}"))),
    }
}
