//! Virtual & file-backed flatbed scanner for offline development and testing.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::ScanError;
use crate::formats::InstantFormat;
use crate::image_buf::{BitDepth, ImagePixels, ScanImage, MM_PER_INCH};
use crate::scanner::{
    BackendKind, FlatbedScanner, ScanRectMm, ScanRequest, ScannerCapabilities, ScannerDescriptor,
};

pub const DEFAULT_VIRTUAL_DPI: f64 = 150.0;
pub const BED_WIDTH_MM: f64 = 215.9;
pub const BED_HEIGHT_MM: f64 = 297.18;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualBedPreset {
    DarkMixed,
    WhiteLid,
}

/// Ground-truth placement for a synthetic instant print rendered onto a virtual flatbed.
#[derive(Debug, Clone, Copy)]
pub struct GroundTruthPrint {
    pub format: InstantFormat,
    pub center_x_mm: f64,
    pub center_y_mm: f64,
    /// Clockwise rotation of the print on the flatbed relative to upright (chin at bottom), degrees.
    pub rotation_deg: f64,
    pub border_rgb: [u8; 3],
    pub seed: u8,
}

pub fn preset_ground_truth(preset: VirtualBedPreset) -> Vec<GroundTruthPrint> {
    match preset {
        VirtualBedPreset::DarkMixed => vec![
            GroundTruthPrint {
                format: InstantFormat::Polaroid600,
                center_x_mm: 56.0,
                center_y_mm: 74.0,
                rotation_deg: 8.5,
                border_rgb: [244, 241, 236],
                seed: 0,
            },
            GroundTruthPrint {
                format: InstantFormat::InstaxMini,
                center_x_mm: 165.0,
                center_y_mm: 72.0,
                rotation_deg: 76.0, // rotated ~90° CW (-14° from horizontal)
                border_rgb: [246, 245, 243],
                seed: 1,
            },
            GroundTruthPrint {
                format: InstantFormat::InstaxSquare,
                center_x_mm: 46.0,
                center_y_mm: 214.0,
                rotation_deg: -173.0, // upside-down (180° + 7°)
                border_rgb: [182, 224, 210], // mint border
                seed: 2,
            },
            GroundTruthPrint {
                format: InstantFormat::InstaxWide,
                center_x_mm: 153.5,
                center_y_mm: 220.0,
                rotation_deg: -5.5,
                border_rgb: [242, 206, 188], // warm coral/cream border
                seed: 3,
            },
        ],
        VirtualBedPreset::WhiteLid => vec![
            GroundTruthPrint {
                format: InstantFormat::Polaroid600,
                center_x_mm: 66.0,
                center_y_mm: 82.0,
                rotation_deg: 8.0,
                border_rgb: [248, 246, 242],
                seed: 0,
            },
            GroundTruthPrint {
                format: InstantFormat::InstaxMini,
                center_x_mm: 164.0,
                center_y_mm: 92.0,
                rotation_deg: 168.0, // upside-down, tilted -12°
                border_rgb: [165, 205, 235], // pastel blue border
                seed: 1,
            },
            GroundTruthPrint {
                format: InstantFormat::InstaxSquare,
                center_x_mm: 102.0,
                center_y_mm: 218.0,
                rotation_deg: 5.0,
                border_rgb: [210, 190, 230], // lavender border
                seed: 2,
            },
        ],
    }
}

pub fn virtual_scanner_descriptors() -> Vec<ScannerDescriptor> {
    vec![
        ScannerDescriptor {
            id: "virtual:dark-mixed".to_string(),
            name: "Virtual Flatbed — Dark Backing (4 mixed prints)".to_string(),
            vendor: "Virtual".to_string(),
            backend: BackendKind::VirtualFlatbed,
            available: true,
            detail: "Polaroid 600, Instax Mini (90°), Square mint (180°), Wide coral".to_string(),
        },
        ScannerDescriptor {
            id: "virtual:white-lid".to_string(),
            name: "Virtual Flatbed — White Lid (3 mixed prints)".to_string(),
            vendor: "Virtual".to_string(),
            backend: BackendKind::VirtualFlatbed,
            available: true,
            detail: "White Polaroid 600 + pastel Instax Mini (180°) & Square".to_string(),
        },
    ]
}

pub struct VirtualFlatbedScanner {
    caps: ScannerCapabilities,
    bed: ScanImage,
    preset: Option<VirtualBedPreset>,
}

impl VirtualFlatbedScanner {
    pub fn from_preset(preset: VirtualBedPreset) -> Self {
        Self::from_preset_at_dpi(preset, DEFAULT_VIRTUAL_DPI)
    }

    pub fn from_preset_at_dpi(preset: VirtualBedPreset, dpi: f64) -> Self {
        let bed = render_preset_bed(preset, dpi);
        let (id, name) = match preset {
            VirtualBedPreset::DarkMixed => (
                "virtual:dark-mixed",
                "Virtual Flatbed — Dark Backing (4 mixed prints)",
            ),
            VirtualBedPreset::WhiteLid => (
                "virtual:white-lid",
                "Virtual Flatbed — White Lid (3 mixed prints)",
            ),
        };
        let caps = ScannerCapabilities {
            id: id.to_string(),
            name: name.to_string(),
            vendor: "Virtual".to_string(),
            backend: BackendKind::VirtualFlatbed,
            bed_width_mm: bed.width_mm(),
            bed_height_mm: bed.height_mm(),
            supported_dpis: vec![75, 100, 150, 300, 600],
            supports_16bit: true,
            icc_profile_path: None,
            bed_rotated_180: false,
        };
        Self {
            caps,
            bed,
            preset: Some(preset),
        }
    }

    pub fn from_image_file(path: &Path, bed_dpi: f64) -> Result<Self, ScanError> {
        let dyn_img = image::open(path)?;
        let rgb = dyn_img.to_rgb8();
        let (w, h) = rgb.dimensions();
        let dpi = bed_dpi.max(25.0);
        let bed = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), rgb.into_raw());
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("File Flatbed");
        let caps = ScannerCapabilities {
            id: format!("virtual:file:{}", path.display()),
            name: format!("File Flatbed — {name}"),
            vendor: "Virtual".to_string(),
            backend: BackendKind::VirtualFlatbed,
            bed_width_mm: bed.width_mm(),
            bed_height_mm: bed.height_mm(),
            supported_dpis: vec![75, 100, 150, 300, 600],
            supports_16bit: true,
            icc_profile_path: None,
            bed_rotated_180: false,
        };
        Ok(Self {
            caps,
            bed,
            preset: None,
        })
    }

    pub fn ground_truth(&self) -> Option<Vec<GroundTruthPrint>> {
        self.preset.map(preset_ground_truth)
    }

    pub fn full_bed(&self) -> &ScanImage {
        &self.bed
    }
}

impl FlatbedScanner for VirtualFlatbedScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        self.caps.clone()
    }

    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.prescan_cancellable(dpi, &never)
    }

    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_region_cancellable(req, &never)
    }

    fn prescan_cancellable(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let img = self.bed.resample_to_dpi(dpi as f64);
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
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
        let clamped = req
            .rect_mm
            .clamp_to_bed(self.caps.bed_width_mm, self.caps.bed_height_mm)?;

        // For synthetic presets, re-render the exact crop natively at the requested DPI so
        // fine scans are razor sharp at 300/600 DPI instead of upsampled from 150 DPI.
        let mut region = if let Some(preset) = self.preset {
            render_preset_region_cancellable(preset, clamped, req.dpi as f64, cancel)?
        } else {
            crop_scan_image(&self.bed, clamped).resample_to_dpi(req.dpi as f64)
        };

        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }

        if req.bit_depth == BitDepth::Bits16 && region.bit_depth == BitDepth::Bits8 {
            if let ImagePixels::Rgb8(src) = &region.pixels {
                let data16: Vec<u16> = src.iter().map(|&v| (v as u16) * 257).collect();
                region.pixels = ImagePixels::Rgb16(data16);
                region.bit_depth = BitDepth::Bits16;
            }
        }
        Ok(region)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        Ok(())
    }
}

fn crop_scan_image(src: &ScanImage, rect: ScanRectMm) -> ScanImage {
    let ppm = src.px_per_mm();
    let x0 = (rect.x_mm * ppm).floor().max(0.0) as u32;
    let y0 = (rect.y_mm * ppm).floor().max(0.0) as u32;
    let x1 = ((rect.x_mm + rect.width_mm) * ppm)
        .ceil()
        .min(src.width as f64) as u32;
    let y1 = ((rect.y_mm + rect.height_mm) * ppm)
        .ceil()
        .min(src.height as f64) as u32;
    let w = x1.saturating_sub(x0).max(1);
    let h = y1.saturating_sub(y0).max(1);
    let origin_mm = (x0 as f64 / ppm, y0 as f64 / ppm);

    let mut data = Vec::with_capacity(w as usize * h as usize * 3);
    match &src.pixels {
        ImagePixels::Rgb8(buf) => {
            for y in y0..(y0 + h) {
                let row = y as usize * src.width as usize * 3;
                let start = row + x0 as usize * 3;
                let end = start + w as usize * 3;
                data.extend_from_slice(&buf[start..end]);
            }
            ScanImage::new_rgb8(w, h, src.dpi, origin_mm, data)
        }
        ImagePixels::Rgb16(buf) => {
            let mut d16 = Vec::with_capacity(w as usize * h as usize * 3);
            for y in y0..(y0 + h) {
                let row = y as usize * src.width as usize * 3;
                let start = row + x0 as usize * 3;
                let end = start + w as usize * 3;
                d16.extend_from_slice(&buf[start..end]);
            }
            ScanImage::new_rgb16(w, h, src.dpi, origin_mm, d16)
        }
    }
}

pub fn render_preset_bed(preset: VirtualBedPreset, dpi: f64) -> ScanImage {
    let never = AtomicBool::new(false);
    render_preset_region_cancellable(
        preset,
        ScanRectMm::full_bed(BED_WIDTH_MM, BED_HEIGHT_MM),
        dpi,
        &never,
    )
    .expect("uncancellable preset render must succeed")
}

fn render_preset_region_cancellable(
    preset: VirtualBedPreset,
    rect: ScanRectMm,
    dpi: f64,
    cancel: &AtomicBool,
) -> Result<ScanImage, ScanError> {
    let ppm = dpi / MM_PER_INCH;
    let w = (rect.width_mm * ppm).round().max(1.0) as u32;
    let h = (rect.height_mm * ppm).round().max(1.0) as u32;
    let bg = match preset {
        VirtualBedPreset::DarkMixed => [24u8, 24, 28],
        VirtualBedPreset::WhiteLid => [240u8, 240, 238],
    };
    let prints = preset_ground_truth(preset);
    let precomputed: Vec<_> = prints
        .iter()
        .map(|p| {
            let spec = p.format.spec().expect("preset must use standard format");
            let rad = p.rotation_deg.to_radians();
            (p, spec, rad.cos(), rad.sin())
        })
        .collect();

    let mut data = vec![0u8; w as usize * h as usize * 3];

    for py in 0..h {
        if py % 32 == 0 && cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let bed_y = rect.y_mm + (py as f64 + 0.5) / ppm;
        let row_off = py as usize * w as usize * 3;
        for px in 0..w {
            let bed_x = rect.x_mm + (px as f64 + 0.5) / ppm;

            // Slight deterministic scanner grain so background isn't mathematically flat.
            let grain = hash_grain(px, py) as i16 - 1;
            let mut rgb = [
                (bg[0] as i16 + grain).clamp(0, 255) as u8,
                (bg[1] as i16 + grain).clamp(0, 255) as u8,
                (bg[2] as i16 + grain).clamp(0, 255) as u8,
            ];

            for &(p, spec, cos_a, sin_a) in &precomputed {
                let dx = bed_x - p.center_x_mm;
                let dy = bed_y - p.center_y_mm;
                // Inverse rotate by -rotation_deg into print local frame (chin at +y).
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;

                let hw = spec.outer_w_mm * 0.5;
                let hh = spec.outer_h_mm * 0.5;

                // Soft contact shadow offset (+0.8, +0.9 mm) for realism on white lid & dark backing.
                let sdx = lx - 0.7;
                let sdy = ly - 0.8;
                if sdx.abs() <= hw + 0.5 && sdy.abs() <= hh + 0.5 && (lx.abs() > hw || ly.abs() > hh) {
                    let shade = match preset {
                        VirtualBedPreset::WhiteLid => 0.86f32,
                        VirtualBedPreset::DarkMixed => 0.72f32,
                    };
                    rgb = [
                        (rgb[0] as f32 * shade) as u8,
                        (rgb[1] as f32 * shade) as u8,
                        (rgb[2] as f32 * shade) as u8,
                    ];
                }

                if lx.abs() <= hw && ly.abs() <= hh {
                    let img_left = -hw + spec.border_side_mm;
                    let img_right = hw - spec.border_side_mm;
                    let img_top = -hh + spec.border_top_mm;
                    let img_bot = hh - spec.border_bottom_mm;

                    if lx >= img_left && lx <= img_right && ly >= img_top && ly <= img_bot {
                        let u = (lx - img_left) / (img_right - img_left);
                        let v = (ly - img_top) / (img_bot - img_top);
                        rgb = sample_synthetic_photo(u, v, p.seed);
                    } else {
                        // Border paper color with subtle bevel near outer edge.
                        let edge_dist = (hw - lx.abs()).min(hh - ly.abs());
                        let bevel = if edge_dist < 0.7 { 0.90f32 } else { 1.0f32 };
                        let pgrain = (hash_grain(px.wrapping_add(17), py.wrapping_add(31)) as i16 - 1) as f32;
                        rgb = [
                            (p.border_rgb[0] as f32 * bevel + pgrain).clamp(0.0, 255.0) as u8,
                            (p.border_rgb[1] as f32 * bevel + pgrain).clamp(0.0, 255.0) as u8,
                            (p.border_rgb[2] as f32 * bevel + pgrain).clamp(0.0, 255.0) as u8,
                        ];
                        // Subtle recessed inner-window shadow line.
                        let inner_edge = (lx - img_left).abs()
                            .min((lx - img_right).abs())
                            .min((ly - img_top).abs())
                            .min((ly - img_bot).abs());
                        if inner_edge < 0.45 && lx >= img_left - 0.45 && lx <= img_right + 0.45 && ly >= img_top - 0.45 && ly <= img_bot + 0.45 {
                            rgb = [
                                (rgb[0] as f32 * 0.84) as u8,
                                (rgb[1] as f32 * 0.84) as u8,
                                (rgb[2] as f32 * 0.84) as u8,
                            ];
                        }
                    }
                }
            }

            let idx = row_off + px as usize * 3;
            data[idx] = rgb[0];
            data[idx + 1] = rgb[1];
            data[idx + 2] = rgb[2];
        }
    }

    Ok(ScanImage::new_rgb8(w, h, dpi, (rect.x_mm, rect.y_mm), data))
}

fn hash_grain(x: u32, y: u32) -> u8 {
    let mut n = x.wrapping_mul(374_761_393).wrapping_add(y.wrapping_mul(668_265_263));
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    ((n >> 24) % 3) as u8
}

/// Distinct upright synthetic landscape/portrait photographs so orientation is immediately clear.
/// `u` in `[0, 1]` left→right, `v` in `[0, 1]` top→bottom.
fn sample_synthetic_photo(u: f64, v: f64, seed: u8) -> [u8; 3] {
    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    match seed % 4 {
        0 => {
            // Golden hour mountain & sky: bright cyan/amber top, dark pine bottom.
            let ridge = 0.56 + 0.08 * (u * 12.0).sin() + 0.05 * (u * 23.0 + 1.0).cos();
            let sun_d = ((u - 0.72).powi(2) + (v - 0.28).powi(2)).sqrt();
            if sun_d < 0.10 {
                [252, 224, 148]
            } else if v < ridge {
                let t = (v / ridge) as f32;
                [
                    (46.0 + t * 185.0) as u8,
                    (118.0 + t * 72.0) as u8,
                    (198.0 - t * 68.0) as u8,
                ]
            } else {
                let t = ((v - ridge) / (1.0 - ridge)) as f32;
                [
                    (32.0 + t * 18.0) as u8,
                    (66.0 - t * 24.0) as u8,
                    (52.0 - t * 18.0) as u8,
                ]
            }
        }
        1 => {
            // Coastal sunset: deep indigo top, warm coral horizon, teal sea bottom.
            let sun_d = ((u - 0.42).powi(2) + (v - 0.46).powi(2)).sqrt();
            if v < 0.52 {
                if sun_d < 0.12 {
                    [255, 210, 120]
                } else {
                    let t = (v / 0.52) as f32;
                    [
                        (48.0 + t * 188.0) as u8,
                        (58.0 + t * 72.0) as u8,
                        (128.0 - t * 32.0) as u8,
                    ]
                }
            } else {
                let wave = ((u * 26.0 + v * 40.0).sin() * 14.0) as i16;
                let t = ((v - 0.52) / 0.48) as f32;
                [
                    ((22.0 + t * 12.0) as i16 + wave / 2).clamp(0, 255) as u8,
                    ((88.0 - t * 30.0) as i16 + wave).clamp(0, 255) as u8,
                    ((116.0 - t * 32.0) as i16 + wave).clamp(0, 255) as u8,
                ]
            }
        }
        2 => {
            // Architectural sky & terracotta wall with crisp geometric window.
            if v < 0.44 {
                let t = (v / 0.44) as f32;
                [(52.0 + t * 44.0) as u8, (132.0 + t * 48.0) as u8, 212]
            } else if u > 0.32 && u < 0.68 && v > 0.56 && v < 0.86 {
                [36, 44, 58]
            } else {
                let t = ((v - 0.44) / 0.56) as f32;
                [
                    (196.0 - t * 34.0) as u8,
                    (104.0 - t * 24.0) as u8,
                    (74.0 - t * 18.0) as u8,
                ]
            }
        }
        _ => {
            // Alpine lake panorama: pale sky, green trees, cobalt reflection.
            let horizon = 0.52 + 0.06 * (u * 9.0 + 0.6).cos();
            if v < 0.36 {
                let t = (v / 0.36) as f32;
                [(88.0 + t * 92.0) as u8, (148.0 + t * 62.0) as u8, 218]
            } else if v < horizon {
                [48, 108, 66]
            } else {
                let stripe = ((v * 48.0).sin() * 10.0) as i16;
                [
                    (34i16 + stripe / 2).clamp(0, 255) as u8,
                    (78i16 + stripe).clamp(0, 255) as u8,
                    (144i16 + stripe).clamp(0, 255) as u8,
                ]
            }
        }
    }
}
