//! Global output color adjustments (scanner ICC -> sRGB, auto/manual black & white point
//! levels, contrast, and saturation) for rectified scans.

use serde::{Deserialize, Serialize};

use crate::icc::apply_scanner_icc_to_srgb;
use crate::image_buf::{ImagePixels, ScanImage};

fn default_true() -> bool {
    true
}

fn default_white_point() -> f32 {
    255.0
}

/// Global output color adjustments applied after rectification and before export.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorAdjustments {
    /// Convert raw scanner RGB to sRGB using the attached scanner ICC profile (e.g. `PERV392R.ICC`).
    #[serde(default = "default_true")]
    pub apply_scanner_icc: bool,
    /// Automatically stretch black and white points from image percentiles (`p0.5` / `p99.5`).
    #[serde(default)]
    pub auto_levels: bool,
    /// When `auto_levels` is enabled, stretch R/G/B independently to remove tinted white borders.
    /// Off by default to preserve colored/black/pastel instant print borders.
    #[serde(default)]
    pub neutralize_white_border: bool,
    /// Manual black point in 8-bit scale `0.0..=120.0` (default `0.0`).
    #[serde(default)]
    pub black_point: f32,
    /// Manual white point in 8-bit scale `135.0..=255.0` (default `255.0`).
    #[serde(default = "default_white_point")]
    pub white_point: f32,
    /// Contrast adjustment in `-100.0..=100.0` (`0.0` = neutral, `-100` = `0.5x`, `+100` = `2.0x`).
    #[serde(default)]
    pub contrast: f32,
    /// Saturation adjustment in `-100.0..=100.0` (`-100` = grayscale, `0.0` = neutral, `+100` = `2.0x`).
    #[serde(default)]
    pub saturation: f32,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            apply_scanner_icc: true,
            auto_levels: false,
            neutralize_white_border: false,
            black_point: 0.0,
            white_point: 255.0,
            contrast: 0.0,
            saturation: 0.0,
        }
    }
}

impl ColorAdjustments {
    /// Recommended defaults for real flatbed scans (Scanner ICC -> sRGB + luminance auto-levels).
    pub fn recommended() -> Self {
        Self {
            apply_scanner_icc: true,
            auto_levels: true,
            ..Self::default()
        }
    }

    pub fn clamped(self) -> Self {
        let bp = self.black_point.clamp(0.0, 120.0);
        let wp = self.white_point.clamp(135.0, 255.0).max(bp + 15.0).min(255.0);
        Self {
            apply_scanner_icc: self.apply_scanner_icc,
            auto_levels: self.auto_levels,
            neutralize_white_border: self.neutralize_white_border,
            black_point: bp,
            white_point: wp,
            contrast: self.contrast.clamp(-100.0, 100.0),
            saturation: self.saturation.clamp(-100.0, 100.0),
        }
    }

    pub fn is_tone_identity(self) -> bool {
        !self.auto_levels
            && self.black_point.abs() < 1e-4
            && (255.0 - self.white_point).abs() < 1e-4
            && self.contrast.abs() < 1e-4
            && self.saturation.abs() < 1e-4
    }

    pub fn is_identity(self) -> bool {
        !self.apply_scanner_icc && self.is_tone_identity()
    }
}

fn percentile_from_hist(hist: &[u32; 256], total: u64, frac: f64) -> u8 {
    if total == 0 {
        return 0;
    }
    let target = ((total as f64) * frac).round() as u64;
    let mut acc = 0u64;
    for (bin, &count) in hist.iter().enumerate() {
        acc += count as u64;
        if acc >= target {
            return bin as u8;
        }
    }
    255
}

/// Compute auto-levels `[bp, wp, target_white]` per channel (normalized `0.0..=1.0`).
/// Maps the highlight percentile to `246/255` instead of `255/255` so embossed white
/// instant-print border textures stay visible rather than clipping flat.
fn compute_auto_levels(img: &ScanImage, neutralize_white_border: bool) -> [(f32, f32, f32); 3] {
    let mut hist_r = [0u32; 256];
    let mut hist_g = [0u32; 256];
    let mut hist_b = [0u32; 256];
    let mut hist_l = [0u32; 256];
    let mut total = 0u64;

    match &img.pixels {
        ImagePixels::Rgb8(buf) => {
            for px in buf.chunks_exact(3) {
                let (r, g, b) = (px[0], px[1], px[2]);
                let l = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32)
                    .round()
                    .clamp(0.0, 255.0) as usize;
                hist_r[r as usize] += 1;
                hist_g[g as usize] += 1;
                hist_b[b as usize] += 1;
                hist_l[l] += 1;
                total += 1;
            }
        }
        ImagePixels::Rgb16(buf) => {
            for px in buf.chunks_exact(3) {
                let r = (px[0] >> 8) as u8;
                let g = (px[1] >> 8) as u8;
                let b = (px[2] >> 8) as u8;
                let l = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32)
                    .round()
                    .clamp(0.0, 255.0) as usize;
                hist_r[r as usize] += 1;
                hist_g[g as usize] += 1;
                hist_b[b as usize] += 1;
                hist_l[l] += 1;
                total += 1;
            }
        }
    }

    const TARGET_WHITE: f32 = 246.0 / 255.0;
    let params_for = |hist: &[u32; 256]| -> (f32, f32, f32) {
        let p_low = percentile_from_hist(hist, total, 0.005);
        let p_high = percentile_from_hist(hist, total, 0.995);
        let bp = (p_low as f32).min(40.0) / 255.0;
        let wp = (p_high as f32).clamp(160.0, 255.0) / 255.0;
        let tw = TARGET_WHITE.max(wp);
        (bp, wp, tw)
    };

    if neutralize_white_border {
        [
            params_for(&hist_r),
            params_for(&hist_g),
            params_for(&hist_b),
        ]
    } else {
        let shared = params_for(&hist_l);
        [shared, shared, shared]
    }
}

/// Apply global color pipeline in-place:
/// 1. Scanner ICC -> sRGB (when enabled and an ICC profile is attached).
/// 2. Auto black/white point levels (`p0.5` / `p99.5` -> `0..246`).
/// 3. Manual black/white point levels.
/// 4. Contrast & saturation.
pub fn apply_color_adjustments(img: &mut ScanImage, adj: ColorAdjustments) {
    let adj = adj.clamped();

    if adj.apply_scanner_icc {
        apply_scanner_icc_to_srgb(img);
    }

    if adj.is_tone_identity() {
        return;
    }

    let auto_params = if adj.auto_levels {
        Some(compute_auto_levels(img, adj.neutralize_white_border))
    } else {
        None
    };

    let has_manual_levels = adj.black_point > 0.0 || adj.white_point < 255.0;
    let mbp = adj.black_point / 255.0;
    let mwp = adj.white_point / 255.0;
    let m_span = (mwp - mbp).max(0.05);

    let contrast_factor = 2.0_f32.powf(adj.contrast / 100.0);
    let sat_factor = (1.0 + adj.saturation / 100.0).clamp(0.0, 2.0);
    let has_cs = adj.contrast.abs() >= 1e-4 || adj.saturation.abs() >= 1e-4;

    let adjust_rgb = |mut r: f32, mut g: f32, mut b: f32| -> (f32, f32, f32) {
        if let Some([(bp0, wp0, tw0), (bp1, wp1, tw1), (bp2, wp2, tw2)]) = auto_params {
            r = ((r - bp0) / (wp0 - bp0).max(0.15) * tw0).clamp(0.0, 1.0);
            g = ((g - bp1) / (wp1 - bp1).max(0.15) * tw1).clamp(0.0, 1.0);
            b = ((b - bp2) / (wp2 - bp2).max(0.15) * tw2).clamp(0.0, 1.0);
        }

        if has_manual_levels {
            r = ((r - mbp) / m_span).clamp(0.0, 1.0);
            g = ((g - mbp) / m_span).clamp(0.0, 1.0);
            b = ((b - mbp) / m_span).clamp(0.0, 1.0);
        }

        if has_cs {
            r = ((r - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);
            g = ((g - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);
            b = ((b - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);

            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            r = (y + (r - y) * sat_factor).clamp(0.0, 1.0);
            g = (y + (g - y) * sat_factor).clamp(0.0, 1.0);
            b = (y + (b - y) * sat_factor).clamp(0.0, 1.0);
        }
        (r, g, b)
    };

    match &mut img.pixels {
        ImagePixels::Rgb8(buf) => {
            for px in buf.chunks_exact_mut(3) {
                let (r, g, b) = adjust_rgb(
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                );
                px[0] = (r * 255.0).round().clamp(0.0, 255.0) as u8;
                px[1] = (g * 255.0).round().clamp(0.0, 255.0) as u8;
                px[2] = (b * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        ImagePixels::Rgb16(buf) => {
            for px in buf.chunks_exact_mut(3) {
                let (r, g, b) = adjust_rgb(
                    px[0] as f32 / 65535.0,
                    px[1] as f32 / 65535.0,
                    px[2] as f32 / 65535.0,
                );
                px[0] = (r * 65535.0).round().clamp(0.0, 65535.0) as u16;
                px[1] = (g * 65535.0).round().clamp(0.0, 65535.0) as u16;
                px[2] = (b * 65535.0).round().clamp(0.0, 65535.0) as u16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_leaves_rgb8_and_rgb16_unchanged() {
        let orig8 = vec![12u8, 128, 240, 64, 100, 180];
        let mut img8 = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), orig8.clone());
        apply_color_adjustments(&mut img8, ColorAdjustments::default());
        match img8.pixels {
            ImagePixels::Rgb8(data) => assert_eq!(data, orig8),
            _ => panic!("expected Rgb8"),
        }

        let orig16 = vec![1024u16, 32768, 64000, 5000, 20000, 50000];
        let mut img16 = ScanImage::new_rgb16(2, 1, 300.0, (0.0, 0.0), orig16.clone());
        apply_color_adjustments(&mut img16, ColorAdjustments::default());
        match img16.pixels {
            ImagePixels::Rgb16(data) => assert_eq!(data, orig16),
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn minus_100_saturation_produces_grayscale() {
        let mut img8 = ScanImage::new_rgb8(1, 1, 300.0, (0.0, 0.0), vec![220, 90, 40]);
        apply_color_adjustments(
            &mut img8,
            ColorAdjustments {
                saturation: -100.0,
                ..ColorAdjustments::default()
            },
        );
        match img8.pixels {
            ImagePixels::Rgb8(d) => {
                assert!((d[0] as i32 - d[1] as i32).abs() <= 1);
                assert!((d[1] as i32 - d[2] as i32).abs() <= 1);
            }
            _ => panic!("expected Rgb8"),
        }

        let mut img16 = ScanImage::new_rgb16(1, 1, 300.0, (0.0, 0.0), vec![55000, 18000, 9000]);
        apply_color_adjustments(
            &mut img16,
            ColorAdjustments {
                saturation: -100.0,
                ..ColorAdjustments::default()
            },
        );
        match img16.pixels {
            ImagePixels::Rgb16(d) => {
                assert!((d[0] as i32 - d[1] as i32).abs() <= 1);
                assert!((d[1] as i32 - d[2] as i32).abs() <= 1);
            }
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn positive_saturation_boosts_chroma_and_preserves_gray() {
        let mut img = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), vec![200, 120, 100, 140, 140, 140]);
        apply_color_adjustments(
            &mut img,
            ColorAdjustments {
                saturation: 50.0,
                ..ColorAdjustments::default()
            },
        );
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert!((d[0] as i32 - d[2] as i32) > 100);
                assert_eq!(d[3], 140);
                assert_eq!(d[4], 140);
                assert_eq!(d[5], 140);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn contrast_widens_and_compresses_distance_from_midpoint() {
        let mut hi = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), vec![80, 80, 80, 180, 180, 180]);
        let mut lo = hi.clone();

        apply_color_adjustments(
            &mut hi,
            ColorAdjustments {
                contrast: 50.0,
                ..ColorAdjustments::default()
            },
        );
        apply_color_adjustments(
            &mut lo,
            ColorAdjustments {
                contrast: -50.0,
                ..ColorAdjustments::default()
            },
        );

        match (hi.pixels, lo.pixels) {
            (ImagePixels::Rgb8(h), ImagePixels::Rgb8(l)) => {
                assert!(h[0] < 80 && h[3] > 180, "positive contrast must widen spread");
                assert!(l[0] > 80 && l[3] < 180, "negative contrast must compress spread");
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn auto_levels_luminance_lifts_dark_white_point_without_clipping_255() {
        // 100 dark pixels (10,10,10) + 100 mid pixels (100,100,100) + 100 dim-white border pixels (190,200,194)
        let mut data = Vec::with_capacity(300 * 3);
        for _ in 0..100 {
            data.extend_from_slice(&[10, 10, 10]);
        }
        for _ in 0..100 {
            data.extend_from_slice(&[100, 100, 100]);
        }
        for _ in 0..100 {
            data.extend_from_slice(&[190, 200, 194]);
        }
        let mut img = ScanImage::new_rgb8(300, 1, 100.0, (0.0, 0.0), data);
        apply_color_adjustments(&mut img, ColorAdjustments::recommended());
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                // Dark point pulled to ~0
                assert!(d[0] <= 2);
                // Border lifted to near 246 without blowing out flat to 255
                let b_idx = 290 * 3;
                assert!(d[b_idx] >= 225 && d[b_idx + 1] <= 252, "border={:?}", &d[b_idx..b_idx + 3]);
                // Green tint preserved in luminance-linked mode (G > R)
                assert!(d[b_idx + 1] > d[b_idx]);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn auto_levels_neutralize_white_border_removes_green_tint() {
        let mut data = Vec::with_capacity(300 * 3);
        for _ in 0..100 {
            data.extend_from_slice(&[0, 2, 3]);
        }
        for _ in 0..100 {
            data.extend_from_slice(&[100, 105, 102]);
        }
        for _ in 0..100 {
            data.extend_from_slice(&[185, 200, 190]);
        }
        let mut img = ScanImage::new_rgb8(300, 1, 100.0, (0.0, 0.0), data);
        apply_color_adjustments(
            &mut img,
            ColorAdjustments {
                auto_levels: true,
                neutralize_white_border: true,
                ..ColorAdjustments::default()
            },
        );
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                let b_idx = 290 * 3;
                let (r, g, b) = (d[b_idx] as i32, d[b_idx + 1] as i32, d[b_idx + 2] as i32);
                assert!(
                    (r - g).abs() <= 2 && (g - b).abs() <= 2 && r >= 242 && r <= 249,
                    "expected neutralized border ~246, got ({r}, {g}, {b})"
                );
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn manual_black_and_white_points_stretch_range() {
        let mut img = ScanImage::new_rgb8(3, 1, 100.0, (0.0, 0.0), vec![20, 20, 20, 110, 110, 110, 200, 200, 200]);
        apply_color_adjustments(
            &mut img,
            ColorAdjustments {
                apply_scanner_icc: false,
                black_point: 20.0,
                white_point: 200.0,
                ..ColorAdjustments::default()
            },
        );
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert_eq!(d[0], 0);
                assert!((d[3] as i32 - 128).abs() <= 2);
                assert_eq!(d[6], 255);
            }
            _ => panic!("expected Rgb8"),
        }
    }
}
