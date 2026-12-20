//! High-resolution edge refinement and rigid bicubic rectification.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::adjust::{apply_color_adjustments, ColorAdjustments};
use crate::detect::DetectedFrame;
use crate::error::ScanError;
use crate::image_buf::{BitDepth, ImagePixels, ScanImage, MM_PER_INCH};

#[derive(Debug, Clone, Copy)]
pub struct RectifyOptions {
    pub refine_edges: bool,
    pub edge_search_mm: f64,
}

impl Default for RectifyOptions {
    fn default() -> Self {
        Self {
            refine_edges: true,
            edge_search_mm: 2.0,
        }
    }
}

/// Rectify a rotated instant print frame out of a fine-scan strip into an upright `ScanImage`.
///
/// Uses rigid affine rotation (preserving exact aspect ratio and millimeter calibration) with
/// Catmull-Rom bicubic interpolation for both 8-bit and 16-bit RGB data.
pub fn rectify_frame(
    fine_scan: &ScanImage,
    frame: &DetectedFrame,
    opts: &RectifyOptions,
) -> Result<ScanImage, ScanError> {
    let never = AtomicBool::new(false);
    rectify_frame_cancellable(fine_scan, frame, opts, &never)
}

/// Rectify a rotated instant print frame with cooperative cancellation checked every 32 rows.
pub fn rectify_frame_cancellable(
    fine_scan: &ScanImage,
    frame: &DetectedFrame,
    opts: &RectifyOptions,
    cancel: &AtomicBool,
) -> Result<ScanImage, ScanError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ScanError::Cancelled);
    }
    let mut refined = frame.clone();
    if opts.refine_edges && opts.edge_search_mm > 0.1 {
        refine_frame_edges(fine_scan, &mut refined, opts.edge_search_mm);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ScanError::Cancelled);
    }

    let out_w_mm = (refined.width_mm - 2.0 * refined.trim_mm).max(5.0);
    let out_h_mm = (refined.height_mm - 2.0 * refined.trim_mm).max(5.0);
    let ppm = fine_scan.dpi / MM_PER_INCH;
    let out_w = (out_w_mm * ppm).round().max(1.0) as u32;
    let out_h = (out_h_mm * ppm).round().max(1.0) as u32;

    let rad = refined.rotation_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let half_w_mm = out_w_mm * 0.5;
    let half_h_mm = out_h_mm * 0.5;

    let mut out_img = match fine_scan.bit_depth {
        BitDepth::Bits8 => {
            let mut dst = vec![0u8; out_w as usize * out_h as usize * 3];
            for oy in 0..out_h {
                if oy % 32 == 0 && cancel.load(Ordering::Acquire) {
                    return Err(ScanError::Cancelled);
                }
                let ly = -half_h_mm + (oy as f64 + 0.5) / ppm;
                let row = oy as usize * out_w as usize * 3;
                for ox in 0..out_w {
                    let lx = -half_w_mm + (ox as f64 + 0.5) / ppm;
                    let bx = refined.center_x_mm + lx * cos_a - ly * sin_a;
                    let by = refined.center_y_mm + lx * sin_a + ly * cos_a;
                    let (sx, sy) = fine_scan.mm_to_px(bx, by);
                    let rgb = sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5);
                    let idx = row + ox as usize * 3;
                    dst[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
                    dst[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
                    dst[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
                }
            }
            ScanImage::new_rgb8(out_w, out_h, fine_scan.dpi, (0.0, 0.0), dst)
        }
        BitDepth::Bits16 => {
            let mut dst = vec![0u16; out_w as usize * out_h as usize * 3];
            for oy in 0..out_h {
                if oy % 32 == 0 && cancel.load(Ordering::Acquire) {
                    return Err(ScanError::Cancelled);
                }
                let ly = -half_h_mm + (oy as f64 + 0.5) / ppm;
                let row = oy as usize * out_w as usize * 3;
                for ox in 0..out_w {
                    let lx = -half_w_mm + (ox as f64 + 0.5) / ppm;
                    let bx = refined.center_x_mm + lx * cos_a - ly * sin_a;
                    let by = refined.center_y_mm + lx * sin_a + ly * cos_a;
                    let (sx, sy) = fine_scan.mm_to_px(bx, by);
                    let rgb = sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5);
                    let idx = row + ox as usize * 3;
                    dst[idx] = rgb[0].round().clamp(0.0, 65535.0) as u16;
                    dst[idx + 1] = rgb[1].round().clamp(0.0, 65535.0) as u16;
                    dst[idx + 2] = rgb[2].round().clamp(0.0, 65535.0) as u16;
                }
            }
            ScanImage::new_rgb16(out_w, out_h, fine_scan.dpi, (0.0, 0.0), dst)
        }
    };

    out_img.icc_profile = fine_scan.icc_profile.clone();
    Ok(out_img)
}

/// Fast upright preview thumbnail from the cached prescan for live inspector feedback.
pub fn preview_frame_upright(
    prescan: &ScanImage,
    frame: &DetectedFrame,
    max_dim: u32,
) -> Result<String, ScanError> {
    preview_frame_upright_adjusted(prescan, frame, max_dim, &ColorAdjustments::default())
}

/// Fast upright preview thumbnail with global output color adjustments applied.
pub fn preview_frame_upright_adjusted(
    prescan: &ScanImage,
    frame: &DetectedFrame,
    max_dim: u32,
    adjustments: &ColorAdjustments,
) -> Result<String, ScanError> {
    let out_w_mm = (frame.width_mm - 2.0 * frame.trim_mm).max(5.0);
    let out_h_mm = (frame.height_mm - 2.0 * frame.trim_mm).max(5.0);
    let max_mm = out_w_mm.max(out_h_mm);
    let max_dpi = prescan.dpi.clamp(30.0, 220.0);
    let target_dpi = ((max_dim.max(64) as f64) / (max_mm / MM_PER_INCH)).clamp(30.0, max_dpi);
    let resampled;
    let source = if prescan.dpi > target_dpi + 15.0 {
        resampled = prescan.resample_to_dpi(target_dpi);
        &resampled
    } else {
        prescan
    };
    let mut rectified = rectify_frame(
        source,
        frame,
        &RectifyOptions {
            refine_edges: false,
            edge_search_mm: 0.0,
        },
    )?;
    apply_color_adjustments(&mut rectified, adjustments);
    rectified.encode_png_data_url(max_dim)
}

/// Sub-pixel edge refinement along the 4 sides of the projected frame within `±search_mm`.
/// Adjusts center and angle cautiously (clamped to `±1.5 mm` and `±1.5°`) so low-contrast
/// white-on-white edges never diverge.
fn refine_frame_edges(img: &ScanImage, frame: &mut DetectedFrame, search_mm: f64) {
    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;

    let top = measure_side_offset(img, frame, (-hw + 6.0, -hh), (hw - 6.0, -hh), (0.0, -1.0), search_mm);
    let bot = measure_side_offset(img, frame, (-hw + 6.0, hh), (hw - 6.0, hh), (0.0, 1.0), search_mm);
    let left = measure_side_offset(img, frame, (-hw, -hh + 6.0), (-hw, hh - 6.0), (-1.0, 0.0), search_mm);
    let right = measure_side_offset(img, frame, (hw, -hh + 6.0), (hw, hh - 6.0), (1.0, 0.0), search_mm);

    let mut d_lx = 0.0f64;
    let mut d_ly = 0.0f64;
    let mut angle_deltas = Vec::new();

    if let (Some((t_off, t_slope, t_str)), Some((b_off, b_slope, b_str))) = (top, bot) {
        if t_str > 14.0 && b_str > 14.0 {
            d_ly = (b_off - t_off) * 0.5;
            let span = (frame.width_mm - 12.0).max(10.0);
            angle_deltas.push((t_slope / span).atan().to_degrees());
            angle_deltas.push((-b_slope / span).atan().to_degrees());
        }
    }
    if let (Some((l_off, l_slope, l_str)), Some((r_off, r_slope, r_str))) = (left, right) {
        if l_str > 14.0 && r_str > 14.0 {
            d_lx = (r_off - l_off) * 0.5;
            let span = (frame.height_mm - 12.0).max(10.0);
            angle_deltas.push((-l_slope / span).atan().to_degrees());
            angle_deltas.push((r_slope / span).atan().to_degrees());
        }
    }

    let d_lx = d_lx.clamp(-1.5, 1.5);
    let d_ly = d_ly.clamp(-1.5, 1.5);
    let rad = frame.rotation_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    frame.center_x_mm += d_lx * cos_a - d_ly * sin_a;
    frame.center_y_mm += d_lx * sin_a + d_ly * cos_a;

    if !angle_deltas.is_empty() {
        let mean_deg = angle_deltas.iter().sum::<f64>() / angle_deltas.len() as f64;
        frame.rotation_deg += mean_deg.clamp(-1.5, 1.5);
    }
}

/// Returns `(median_outward_offset_mm, slope_end_minus_start_mm, mean_gradient_strength)`.
fn measure_side_offset(
    img: &ScanImage,
    frame: &DetectedFrame,
    s0: (f64, f64),
    s1: (f64, f64),
    normal: (f64, f64),
    search_mm: f64,
) -> Option<(f64, f64, f64)> {
    let n_pts = 24usize;
    let step_mm = 0.2f64;
    let half_steps = (search_mm / step_mm).round() as i32;
    let mut offsets = Vec::with_capacity(n_pts);
    let mut strengths = Vec::with_capacity(n_pts);

    for i in 0..n_pts {
        let t = i as f64 / (n_pts - 1) as f64;
        let lx = s0.0 + t * (s1.0 - s0.0);
        let ly = s0.1 + t * (s1.1 - s0.1);

        let mut best_g = 0.0f64;
        let mut best_d = 0.0f64;
        for k in -half_steps..=half_steps {
            let d = k as f64 * step_mm;
            let (ix, iy) = frame.local_to_bed_mm(lx + normal.0 * (d - step_mm), ly + normal.1 * (d - step_mm));
            let (ox, oy) = frame.local_to_bed_mm(lx + normal.0 * (d + step_mm), ly + normal.1 * (d + step_mm));
            let (ipx, ipy) = img.mm_to_px(ix, iy);
            let (opx, opy) = img.mm_to_px(ox, oy);
            if let (Some(a), Some(b)) = (
                img.sample_rgb_f32_bilinear(ipx, ipy),
                img.sample_rgb_f32_bilinear(opx, opy),
            ) {
                let dr = (a[0] - b[0]) as f64;
                let dg = (a[1] - b[1]) as f64;
                let db = (a[2] - b[2]) as f64;
                let g = (dr * dr + dg * dg + db * db).sqrt();
                if g > best_g {
                    best_g = g;
                    best_d = d;
                }
            }
        }
        offsets.push((t, best_d));
        strengths.push(best_g);
    }

    let mean_str = strengths.iter().sum::<f64>() / strengths.len() as f64;
    if mean_str < 10.0 {
        return None;
    }

    let mut d_only: Vec<f64> = offsets.iter().map(|(_, d)| *d).collect();
    let mid = d_only.len() / 2;
    let (_, &mut med, _) = d_only.select_nth_unstable_by(mid, |a, b| {
        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
    });

    // Reject outliers (> 0.6 mm from median) and fit a simple line d(t) = a + b*(t - 0.5).
    let inliers: Vec<(f64, f64)> = offsets
        .into_iter()
        .filter(|(_, d)| (*d - med).abs() <= 0.6)
        .collect();
    if inliers.len() < 8 {
        return Some((med, 0.0, mean_str));
    }
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut sum_xx = 0.0;
    let mut sum_xy = 0.0;
    for (t, d) in &inliers {
        let x = *t - 0.5;
        sum_x += x;
        sum_y += *d;
        sum_xx += x * x;
        sum_xy += x * *d;
    }
    let n = inliers.len() as f64;
    let denom = n * sum_xx - sum_x * sum_x;
    let slope = if denom.abs() > 1e-9 {
        (n * sum_xy - sum_x * sum_y) / denom
    } else {
        0.0
    };

    Some((med, slope, mean_str))
}

#[inline]
fn cubic_weight(x: f64) -> f64 {
    // Catmull-Rom spline (a = -0.5).
    let ax = x.abs();
    if ax <= 1.0 {
        1.5 * ax * ax * ax - 2.5 * ax * ax + 1.0
    } else if ax < 2.0 {
        -0.5 * ax * ax * ax + 2.5 * ax * ax - 4.0 * ax + 2.0
    } else {
        0.0
    }
}

fn sample_catmull_rom(img: &ScanImage, x: f64, y: f64) -> [f64; 3] {
    let x_int = x.floor() as i32;
    let y_int = y.floor() as i32;
    let fx = x - x_int as f64;
    let fy = y - y_int as f64;

    let mut wx = [0.0f64; 4];
    let mut wy = [0.0f64; 4];
    for i in 0..4 {
        wx[i] = cubic_weight((i as i32 - 1) as f64 - fx);
        wy[i] = cubic_weight((i as i32 - 1) as f64 - fy);
    }

    let mut acc = [0.0f64; 3];
    for j in 0..4 {
        let sy = y_int + (j as i32 - 1);
        let mut row_acc = [0.0f64; 3];
        for i in 0..4 {
            let sx = x_int + (i as i32 - 1);
            let p = match &img.pixels {
                ImagePixels::Rgb8(buf) => {
                    let cx = sx.clamp(0, img.width as i32 - 1) as usize;
                    let cy = sy.clamp(0, img.height as i32 - 1) as usize;
                    let idx = (cy * img.width as usize + cx) * 3;
                    [buf[idx] as f64, buf[idx + 1] as f64, buf[idx + 2] as f64]
                }
                ImagePixels::Rgb16(buf) => {
                    let cx = sx.clamp(0, img.width as i32 - 1) as usize;
                    let cy = sy.clamp(0, img.height as i32 - 1) as usize;
                    let idx = (cy * img.width as usize + cx) * 3;
                    [buf[idx] as f64, buf[idx + 1] as f64, buf[idx + 2] as f64]
                }
            };
            let w = wx[i];
            row_acc[0] += p[0] * w;
            row_acc[1] += p[1] * w;
            row_acc[2] += p[2] * w;
        }
        let w = wy[j];
        acc[0] += row_acc[0] * w;
        acc[1] += row_acc[1] * w;
        acc[2] += row_acc[2] * w;
    }
    acc
}
