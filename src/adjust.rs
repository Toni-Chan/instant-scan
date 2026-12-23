//! Global output color adjustments (scanner ICC -> sRGB, auto/manual black & white point
//! levels, midtone gamma, monotonic PCHIP tone curves, and saturation) for rectified scans.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::icc::apply_scanner_icc_to_srgb;
use crate::image_buf::{ImagePixels, ScanImage};
use crate::lut::ColorLut;

fn default_true() -> bool {
    true
}

fn default_white_point() -> f32 {
    255.0
}

fn default_gamma() -> f32 {
    1.0
}

fn default_curve_points() -> Vec<[f32; 2]> {
    vec![[0.0, 0.0], [1.0, 1.0]]
}

fn default_lut_strength() -> f32 {
    1.0
}

/// Named tone-curve presets (control points in normalized `0.0..=1.0`).
pub fn preset_curve_points(name: &str) -> Option<Vec<[f32; 2]>> {
    match name.trim().to_ascii_lowercase().as_str() {
        "linear" | "epson_photo" | "epson-photo" => Some(vec![[0.0, 0.0], [1.0, 1.0]]),
        "polaroid" => Some(vec![
            [0.0, 0.0],
            [0.20, 0.26],
            [0.50, 0.58],
            [0.80, 0.84],
            [1.0, 1.0],
        ]),
        "s_curve" | "s-curve" => Some(vec![
            [0.0, 0.0],
            [0.25, 0.20],
            [0.50, 0.52],
            [0.75, 0.82],
            [1.0, 1.0],
        ]),
        "shadow_lift" | "shadow-lift" => Some(vec![
            [0.0, 0.0],
            [0.18, 0.27],
            [0.45, 0.53],
            [0.78, 0.82],
            [1.0, 1.0],
        ]),
        _ => None,
    }
}

/// Global output color adjustments applied after rectification and before export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Midtone gamma (`1.0` = neutral, `> 1.0` lifts midtones/shadows via `x^(1/gamma)`, range `0.40..=2.50`).
    #[serde(default = "default_gamma")]
    pub gamma: f32,
    /// Monotonic cubic Hermite (PCHIP) tone curve control points `[[x, y], ...]` in `0.0..=1.0`.
    #[serde(default = "default_curve_points")]
    pub curve_points: Vec<[f32; 2]>,
    /// Saturation adjustment in `-100.0..=100.0` (`-100` = grayscale, `0.0` = neutral, `+100` = `2.0x`).
    #[serde(default)]
    pub saturation: f32,
    /// Optional path to an sRGB `.cube` (3D/1D) or Hald CLUT `.png` color LUT applied after tone/saturation.
    #[serde(default)]
    pub lut_path: Option<String>,
    /// Blend intensity for `lut_path` in `0.0..=1.0` (default `1.0` = 100%).
    #[serde(default = "default_lut_strength")]
    pub lut_strength: f32,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            apply_scanner_icc: true,
            auto_levels: false,
            neutralize_white_border: false,
            black_point: 0.0,
            white_point: 255.0,
            gamma: 1.0,
            curve_points: default_curve_points(),
            saturation: 0.0,
            lut_path: None,
            lut_strength: default_lut_strength(),
        }
    }
}

/// Sanitize and sort curve control points to strictly increasing X in `0.0..=1.0`.
pub fn sanitize_curve_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut clean: Vec<[f32; 2]> = points
        .iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .map(|p| [p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)])
        .collect();
    clean.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));

    // Enforce strictly increasing X spacing to keep PCHIP slopes finite.
    let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(clean.len());
    for pt in clean {
        if let Some(last) = dedup.last_mut() {
            if pt[0] - last[0] < 0.005 {
                last[1] = pt[1];
                continue;
            }
        }
        dedup.push(pt);
    }

    if dedup.len() < 2 {
        return default_curve_points();
    }
    dedup
}

fn is_curve_identity(points: &[[f32; 2]]) -> bool {
    points.iter().all(|p| (p[0] - p[1]).abs() < 1e-3)
}

impl ColorAdjustments {
    /// Recommended defaults for real flatbed scans: Scanner ICC -> sRGB + luminance auto-levels
    /// + Epson Photo gamma (`2.2 / 1.8 ≈ 1.22`) midtone lift.
    pub fn recommended() -> Self {
        Self {
            apply_scanner_icc: true,
            auto_levels: true,
            gamma: 1.22,
            curve_points: default_curve_points(),
            ..Self::default()
        }
    }

    pub fn clamped(&self) -> Self {
        let bp = if self.black_point.is_finite() {
            self.black_point.clamp(0.0, 120.0)
        } else {
            0.0
        };
        let wp = if self.white_point.is_finite() {
            self.white_point.clamp(135.0, 255.0).max(bp + 15.0).min(255.0)
        } else {
            255.0
        };
        let gamma = if self.gamma.is_finite() {
            self.gamma.clamp(0.40, 2.50)
        } else {
            1.0
        };
        let saturation = if self.saturation.is_finite() {
            self.saturation.clamp(-100.0, 100.0)
        } else {
            0.0
        };
        let lut_path = self
            .lut_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let lut_strength = if self.lut_strength.is_finite() {
            self.lut_strength.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self {
            apply_scanner_icc: self.apply_scanner_icc,
            auto_levels: self.auto_levels,
            neutralize_white_border: self.neutralize_white_border,
            black_point: bp,
            white_point: wp,
            gamma,
            curve_points: sanitize_curve_points(&self.curve_points),
            saturation,
            lut_path,
            lut_strength,
        }
    }

    pub fn has_tone_lut(&self) -> bool {
        self.black_point > 1e-4
            || (255.0 - self.white_point).abs() > 1e-4
            || (self.gamma - 1.0).abs() > 1e-4
            || !is_curve_identity(&self.curve_points)
    }

    pub fn has_color_lut(&self) -> bool {
        self.lut_path
            .as_deref()
            .map(|p| !p.trim().is_empty())
            .unwrap_or(false)
            && self.lut_strength > 1e-4
    }

    pub fn is_tone_identity(&self) -> bool {
        !self.auto_levels && !self.has_tone_lut() && self.saturation.abs() < 1e-4
    }

    pub fn is_identity(&self) -> bool {
        !self.apply_scanner_icc && self.is_tone_identity() && !self.has_color_lut()
    }
}

/// Evaluate a Fritsch-Carlson monotonic cubic Hermite (PCHIP) spline at `x` in `[0.0, 1.0]`.
/// Guaranteed overshoot-free for monotone segments and always clamped to `[0.0, 1.0]`.
pub fn evaluate_pchip_curve(points: &[[f32; 2]], x: f32) -> f32 {
    let pts = sanitize_curve_points(points);
    let n = pts.len();
    let x = x.clamp(0.0, 1.0);

    if x <= pts[0][0] {
        return pts[0][1];
    }
    if x >= pts[n - 1][0] {
        return pts[n - 1][1];
    }
    if n == 2 {
        let t = (x - pts[0][0]) / (pts[1][0] - pts[0][0]).max(1e-6);
        return (pts[0][1] + (pts[1][1] - pts[0][1]) * t).clamp(0.0, 1.0);
    }

    // Secant intervals and slopes.
    let mut h = Vec::with_capacity(n - 1);
    let mut d = Vec::with_capacity(n - 1);
    for i in 0..n - 1 {
        let dx = (pts[i + 1][0] - pts[i][0]).max(1e-6);
        let dy = pts[i + 1][1] - pts[i][1];
        h.push(dx);
        d.push(dy / dx);
    }

    // Fritsch-Carlson tangent slopes.
    let mut m = vec![0.0f32; n];
    for i in 1..n - 1 {
        if d[i - 1] == 0.0 || d[i] == 0.0 || d[i - 1].signum() != d[i].signum() {
            m[i] = 0.0;
        } else {
            let w1 = 2.0 * h[i] + h[i - 1];
            let w2 = h[i] + 2.0 * h[i - 1];
            m[i] = (w1 + w2) / (w1 / d[i - 1] + w2 / d[i]);
        }
    }

    // One-sided shape-preserving endpoint slopes.
    let end_slope = |h0: f32, h1: f32, d0: f32, d1: f32| -> f32 {
        let s = ((2.0 * h0 + h1) * d0 - h0 * d1) / (h0 + h1).max(1e-6);
        if s.signum() != d0.signum() {
            0.0
        } else if d0.signum() != d1.signum() && s.abs() > (3.0 * d0).abs() {
            3.0 * d0
        } else {
            s
        }
    };
    m[0] = end_slope(h[0], h[1], d[0], d[1]);
    m[n - 1] = end_slope(h[n - 2], h[n - 3], d[n - 2], d[n - 3]);

    // Locate segment containing x.
    let mut seg = 0usize;
    for i in 0..n - 1 {
        if x <= pts[i + 1][0] {
            seg = i;
            break;
        }
    }
    let dx = h[seg];
    let t = ((x - pts[seg][0]) / dx).clamp(0.0, 1.0);
    let t2 = t * t;
    let t3 = t2 * t;

    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;

    let y = h00 * pts[seg][1] + h10 * dx * m[seg] + h01 * pts[seg + 1][1] + h11 * dx * m[seg + 1];
    y.clamp(0.0, 1.0)
}

const LUT_SIZE: usize = 1025;

struct ToneLut {
    table: Vec<f32>,
}

impl ToneLut {
    fn build(adj: &ColorAdjustments) -> Self {
        let mbp = adj.black_point / 255.0;
        let mwp = adj.white_point / 255.0;
        let m_span = (mwp - mbp).max(0.05);
        let has_manual_levels = adj.black_point > 1e-4 || (255.0 - adj.white_point).abs() > 1e-4;
        let inv_gamma = 1.0 / adj.gamma.max(0.40);
        let has_gamma = (adj.gamma - 1.0).abs() > 1e-4;
        let has_curve = !is_curve_identity(&adj.curve_points);

        let mut table = Vec::with_capacity(LUT_SIZE);
        for i in 0..LUT_SIZE {
            let mut v = i as f32 / (LUT_SIZE - 1) as f32;
            if has_manual_levels {
                v = ((v - mbp) / m_span).clamp(0.0, 1.0);
            }
            if has_gamma {
                v = v.powf(inv_gamma).clamp(0.0, 1.0);
            }
            if has_curve {
                v = evaluate_pchip_curve(&adj.curve_points, v);
            }
            table.push(v);
        }
        Self { table }
    }

    #[inline]
    fn sample(&self, x: f32) -> f32 {
        let max_idx = (LUT_SIZE - 1) as f32;
        let pos = x.clamp(0.0, 1.0) * max_idx;
        let i0 = pos as usize;
        let i1 = (i0 + 1).min(LUT_SIZE - 1);
        let f = pos - i0 as f32;
        self.table[i0] + (self.table[i1] - self.table[i0]) * f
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
/// 3. Combined 1025-entry LUT: manual black/white point -> midtone gamma -> PCHIP tone curve.
/// 4. Saturation.
/// 5. Optional sRGB creative/color LUT (`.cube` 3D/1D or Hald CLUT `.png`) with strength blend.
pub fn apply_color_adjustments(img: &mut ScanImage, adj: &ColorAdjustments) {
    let adj = adj.clamped();

    if adj.apply_scanner_icc {
        apply_scanner_icc_to_srgb(img);
    }

    if !adj.is_tone_identity() {
        let auto_params = if adj.auto_levels {
            Some(compute_auto_levels(img, adj.neutralize_white_border))
        } else {
            None
        };

        let tone_lut = if adj.has_tone_lut() {
            Some(ToneLut::build(&adj))
        } else {
            None
        };

        let sat_factor = (1.0 + adj.saturation / 100.0).clamp(0.0, 2.0);
        let has_sat = adj.saturation.abs() >= 1e-4;

        let adjust_rgb = |mut r: f32, mut g: f32, mut b: f32| -> (f32, f32, f32) {
            if let Some([(bp0, wp0, tw0), (bp1, wp1, tw1), (bp2, wp2, tw2)]) = auto_params {
                r = ((r - bp0) / (wp0 - bp0).max(0.15) * tw0).clamp(0.0, 1.0);
                g = ((g - bp1) / (wp1 - bp1).max(0.15) * tw1).clamp(0.0, 1.0);
                b = ((b - bp2) / (wp2 - bp2).max(0.15) * tw2).clamp(0.0, 1.0);
            }

            if let Some(ref lut) = tone_lut {
                r = lut.sample(r);
                g = lut.sample(g);
                b = lut.sample(b);
            }

            if has_sat {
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

    if adj.has_color_lut() {
        if let Some(ref path_str) = adj.lut_path {
            if let Ok(lut) = ColorLut::load_cached(Path::new(path_str)) {
                lut.apply_to_image(img, adj.lut_strength);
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
        apply_color_adjustments(&mut img8, &ColorAdjustments::default());
        match img8.pixels {
            ImagePixels::Rgb8(data) => assert_eq!(data, orig8),
            _ => panic!("expected Rgb8"),
        }

        let orig16 = vec![1024u16, 32768, 64000, 5000, 20000, 50000];
        let mut img16 = ScanImage::new_rgb16(2, 1, 300.0, (0.0, 0.0), orig16.clone());
        apply_color_adjustments(&mut img16, &ColorAdjustments::default());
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
            &ColorAdjustments {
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
            &ColorAdjustments {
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
            &ColorAdjustments {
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
    fn gamma_lifts_midtones_while_pinning_black_and_white() {
        let mut img = ScanImage::new_rgb8(3, 1, 300.0, (0.0, 0.0), vec![0, 0, 0, 128, 128, 128, 255, 255, 255]);
        apply_color_adjustments(
            &mut img,
            &ColorAdjustments {
                apply_scanner_icc: false,
                gamma: 1.22,
                ..ColorAdjustments::default()
            },
        );
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert_eq!(d[0], 0);
                assert!(d[3] >= 140 && d[3] <= 155, "expected lifted midtone ~145, got {}", d[3]);
                assert_eq!(d[6], 255);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn pchip_s_curve_widens_contrast_without_overshoot() {
        let pts = preset_curve_points("s_curve").unwrap();
        let mut prev = 0.0f32;
        for i in 0..=100 {
            let x = i as f32 / 100.0;
            let y = evaluate_pchip_curve(&pts, x);
            assert!(y >= prev - 1e-5, "non-monotonic S-curve at x={x}: {y} < {prev}");
            assert!((0.0..=1.0).contains(&y));
            prev = y;
        }
        assert!(evaluate_pchip_curve(&pts, 0.25) < 0.24);
        assert!(evaluate_pchip_curve(&pts, 0.75) > 0.78);
    }

    #[test]
    fn pchip_shadow_lift_brightens_shadows_and_preserves_highlights() {
        let pts = preset_curve_points("shadow_lift").unwrap();
        let s = evaluate_pchip_curve(&pts, 0.18);
        let h = evaluate_pchip_curve(&pts, 0.90);
        assert!(s > 0.25, "expected shadow lift at 0.18, got {s}");
        assert!(h > 0.89 && h <= 0.94, "expected gentle highlight hold at 0.90, got {h}");
        assert_eq!(evaluate_pchip_curve(&pts, 0.0), 0.0);
        assert_eq!(evaluate_pchip_curve(&pts, 1.0), 1.0);
    }

    #[test]
    fn auto_levels_luminance_lifts_dark_white_point_without_clipping_255() {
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
        apply_color_adjustments(&mut img, &ColorAdjustments::recommended());
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert!(d[0] <= 2);
                let b_idx = 290 * 3;
                assert!(d[b_idx] >= 225 && d[b_idx + 1] <= 252, "border={:?}", &d[b_idx..b_idx + 3]);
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
            &ColorAdjustments {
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
            &ColorAdjustments {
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

    #[test]
    fn color_lut_runs_even_when_tone_controls_are_neutral() {
        let path = std::env::temp_dir().join(format!(
            "instant_scan_adjust_lut_test_{}.cube",
            std::process::id()
        ));
        let cube = "\
TITLE \"Warm Boost\"
LUT_1D_SIZE 2
0.0 0.0 0.0
1.0 0.5 0.0
";
        std::fs::write(&path, cube).unwrap();
        let mut img = ScanImage::new_rgb8(1, 1, 300.0, (0.0, 0.0), vec![200, 200, 200]);
        apply_color_adjustments(
            &mut img,
            &ColorAdjustments {
                apply_scanner_icc: false,
                lut_path: Some(path.display().to_string()),
                lut_strength: 1.0,
                ..ColorAdjustments::default()
            },
        );
        let _ = std::fs::remove_file(&path);
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert_eq!(d[0], 200);
                assert!((d[1] as i32 - 100).abs() <= 1);
                assert_eq!(d[2], 0);
            }
            _ => panic!("expected Rgb8"),
        }
    }
}
