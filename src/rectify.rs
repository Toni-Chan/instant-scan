//! High-resolution edge refinement and rigid bicubic rectification.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::adjust::{apply_color_adjustments, ColorAdjustments};
use crate::detect::DetectedFrame;
use crate::error::ScanError;
use crate::image_buf::{BitDepth, ImagePixels, ScanImage, MM_PER_INCH};

fn default_inner_inset_mm() -> f64 {
    0.6
}

fn default_border_rgb() -> [u8; 3] {
    [248, 247, 244]
}

fn default_true() -> bool {
    true
}

/// Global options for stripping scanned borders and reframing into a print-perfect instant frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ReframeOptions {
    pub enabled: bool,
    #[serde(default = "default_inner_inset_mm")]
    pub inner_inset_mm: f64,
    #[serde(default = "default_border_rgb")]
    pub border_rgb: [u8; 3],
    #[serde(default = "default_true")]
    pub export_inner: bool,
}

impl Default for ReframeOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            inner_inset_mm: default_inner_inset_mm(),
            border_rgb: default_border_rgb(),
            export_inner: true,
        }
    }
}

impl ReframeOptions {
    pub fn clamped(&self) -> Self {
        Self {
            enabled: self.enabled,
            inner_inset_mm: if self.inner_inset_mm.is_finite() {
                self.inner_inset_mm.clamp(0.0, 4.0)
            } else {
                default_inner_inset_mm()
            },
            border_rgb: self.border_rgb,
            export_inner: self.export_inner,
        }
    }
}

/// Output produced by `process_rectified_frame`.
pub struct ProcessedFrameOutput {
    pub primary: ScanImage,
    pub inner_content: Option<ScanImage>,
}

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

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16);
    let total_px = out_w as usize * out_h as usize;
    let row_stride = out_w as usize * 3;
    let cx_mm = refined.center_x_mm;
    let cy_mm = refined.center_y_mm;
    let (aabb_x0, aabb_y0, aabb_x1, aabb_y1) = refined.aabb_mm();
    let img_x0 = fine_scan.origin_mm.0;
    let img_y0 = fine_scan.origin_mm.1;
    let img_x1 = img_x0 + fine_scan.width_mm();
    let img_y1 = img_y0 + fine_scan.height_mm();
    let oob_border_rgb_255: Option<[f64; 3]> =
        if aabb_x0 < img_x0 || aabb_y0 < img_y0 || aabb_x1 > img_x1 || aabb_y1 > img_y1 {
            let (b_side, b_top, b_bot) = refined
                .format
                .spec()
                .map(|s| (s.border_side_mm, s.border_top_mm, s.border_bottom_mm))
                .unwrap_or((4.5, 5.0, 15.0));
            let m = sample_frame_border_median(
                fine_scan,
                &refined,
                refined.width_mm * 0.5,
                refined.height_mm * 0.5,
                b_side,
                b_top,
                b_bot,
            );
            Some([m[0] as f64, m[1] as f64, m[2] as f64])
        } else {
            None
        };
    let src_w_f = fine_scan.width as f64;
    let src_h_f = fine_scan.height as f64;

    let mut out_img = match fine_scan.bit_depth {
        BitDepth::Bits8 => {
            let mut dst = vec![0u8; total_px * 3];
            let rows_per_band = if threads > 1 && total_px >= 65_536 {
                (out_h as usize).div_ceil(threads).max(16)
            } else {
                out_h as usize
            };
            let cancelled = AtomicBool::new(false);
            std::thread::scope(|s| {
                for (band_idx, band) in dst.chunks_mut(rows_per_band * row_stride).enumerate() {
                    let y_start = band_idx * rows_per_band;
                    let cancelled_ref = &cancelled;
                    s.spawn(move || {
                        let band_rows = band.len() / row_stride;
                        for local_y in 0..band_rows {
                            let oy = (y_start + local_y) as u32;
                            if local_y % 32 == 0 && cancel.load(Ordering::Acquire) {
                                cancelled_ref.store(true, Ordering::Release);
                                return;
                            }
                            let ly = -half_h_mm + (oy as f64 + 0.5) / ppm;
                            let row = local_y * row_stride;
                            for ox in 0..out_w {
                                let lx = -half_w_mm + (ox as f64 + 0.5) / ppm;
                                let bx = cx_mm + lx * cos_a - ly * sin_a;
                                let by = cy_mm + lx * sin_a + ly * cos_a;
                                let (sx, sy) = fine_scan.mm_to_px(bx, by);
                                let rgb = if let Some(fill) = oob_border_rgb_255 {
                                    if sx < 0.0 || sy < 0.0 || sx > src_w_f || sy > src_h_f {
                                        fill
                                    } else {
                                        sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5)
                                    }
                                } else {
                                    sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5)
                                };
                                let idx = row + ox as usize * 3;
                                band[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
                                band[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
                                band[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
                            }
                        }
                    });
                }
            });
            if cancelled.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                return Err(ScanError::Cancelled);
            }
            ScanImage::new_rgb8(out_w, out_h, fine_scan.dpi, (0.0, 0.0), dst)
        }
        BitDepth::Bits16 => {
            let oob_border_rgb_16 =
                oob_border_rgb_255.map(|f| [f[0] * 257.0, f[1] * 257.0, f[2] * 257.0]);
            let mut dst = vec![0u16; total_px * 3];
            let rows_per_band = if threads > 1 && total_px >= 65_536 {
                (out_h as usize).div_ceil(threads).max(16)
            } else {
                out_h as usize
            };
            let cancelled = AtomicBool::new(false);
            std::thread::scope(|s| {
                for (band_idx, band) in dst.chunks_mut(rows_per_band * row_stride).enumerate() {
                    let y_start = band_idx * rows_per_band;
                    let cancelled_ref = &cancelled;
                    s.spawn(move || {
                        let band_rows = band.len() / row_stride;
                        for local_y in 0..band_rows {
                            let oy = (y_start + local_y) as u32;
                            if local_y % 32 == 0 && cancel.load(Ordering::Acquire) {
                                cancelled_ref.store(true, Ordering::Release);
                                return;
                            }
                            let ly = -half_h_mm + (oy as f64 + 0.5) / ppm;
                            let row = local_y * row_stride;
                            for ox in 0..out_w {
                                let lx = -half_w_mm + (ox as f64 + 0.5) / ppm;
                                let bx = cx_mm + lx * cos_a - ly * sin_a;
                                let by = cy_mm + lx * sin_a + ly * cos_a;
                                let (sx, sy) = fine_scan.mm_to_px(bx, by);
                                let rgb = if let Some(fill) = oob_border_rgb_16 {
                                    if sx < 0.0 || sy < 0.0 || sx > src_w_f || sy > src_h_f {
                                        fill
                                    } else {
                                        sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5)
                                    }
                                } else {
                                    sample_catmull_rom(fine_scan, sx - 0.5, sy - 0.5)
                                };
                                let idx = row + ox as usize * 3;
                                band[idx] = rgb[0].round().clamp(0.0, 65535.0) as u16;
                                band[idx + 1] = rgb[1].round().clamp(0.0, 65535.0) as u16;
                                band[idx + 2] = rgb[2].round().clamp(0.0, 65535.0) as u16;
                            }
                        }
                    });
                }
            });
            if cancelled.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                return Err(ScanError::Cancelled);
            }
            ScanImage::new_rgb16(out_w, out_h, fine_scan.dpi, (0.0, 0.0), dst)
        }
    };

    out_img.icc_profile = fine_scan.icc_profile.clone();
    if opts.refine_edges && refined.trim_mm >= 0.0 && refined.format.spec().is_some() {
        out_img = trim_outer_background_slivers(out_img, &refined);
    }
    if refined.output_rotation_deg != 0 {
        out_img = out_img.rotate_cw_90_deg(refined.output_rotation_deg);
    }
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
    preview_frame_upright_with_reframe(
        prescan,
        frame,
        max_dim,
        adjustments,
        &ReframeOptions::default(),
    )
}

/// Fast upright preview thumbnail with global color adjustments and optional crop & reframe.
pub fn preview_frame_upright_with_reframe(
    prescan: &ScanImage,
    frame: &DetectedFrame,
    max_dim: u32,
    adjustments: &ColorAdjustments,
    reframe: &ReframeOptions,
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
    let never = AtomicBool::new(false);
    let mut preview_reframe = reframe.clamped();
    preview_reframe.export_inner = false;
    let out = process_rectified_frame(
        source,
        frame,
        &RectifyOptions {
            refine_edges: false,
            edge_search_mm: 0.0,
        },
        adjustments,
        &preview_reframe,
        &never,
    )?;
    out.primary.encode_png_data_url(max_dim)
}

/// Rectify a frame, optionally strip scanned borders to produce a clean inner photo +
/// print-perfect synthetic reframed border, apply color adjustments cleanly to the photo,
/// and apply lossless cardinal output rotation (`output_rotation_deg`) to all outputs.
pub fn process_rectified_frame(
    source: &ScanImage,
    frame: &DetectedFrame,
    rectify_opts: &RectifyOptions,
    adjustments: &ColorAdjustments,
    reframe: &ReframeOptions,
    cancel: &AtomicBool,
) -> Result<ProcessedFrameOutput, ScanError> {
    let rf = reframe.clamped();
    let spec = frame.format.spec();

    if !rf.enabled || spec.is_none() {
        let mut img = rectify_frame_cancellable(source, frame, rectify_opts, cancel)?;
        apply_color_adjustments(&mut img, adjustments);
        return Ok(ProcessedFrameOutput {
            primary: img,
            inner_content: None,
        });
    }

    let spec = spec.unwrap();
    // Step 1: rectify canonically (no trim, no output rotation yet).
    // When full edge refinement is enabled, re-anchor at nominal dimensions centered strictly
    // on the inner photo window so outer-card trimming cannot skew inner border offsets.
    let mut canonical_frame = frame.clone();
    canonical_frame.output_rotation_deg = 0;
    canonical_frame.trim_mm = 0.0;
    let canonical = if rectify_opts.refine_edges {
        canonical_frame.width_mm = spec.outer_w_mm;
        canonical_frame.height_mm = spec.outer_h_mm;
        align_frame_to_inner_window(
            source,
            &mut canonical_frame,
            rectify_opts.edge_search_mm.max(2.5),
            2.5,
        );
        rectify_frame_cancellable(
            source,
            &canonical_frame,
            &RectifyOptions {
                refine_edges: false,
                edge_search_mm: 0.0,
            },
            cancel,
        )?
    } else {
        rectify_frame_cancellable(source, &canonical_frame, rectify_opts, cancel)?
    };
    if cancel.load(Ordering::Acquire) {
        return Err(ScanError::Cancelled);
    }

    // Step 2: crop out original scanned borders using exact format window + inset.
    let ppm = canonical.px_per_mm();
    let sx = canonical_frame.width_mm / spec.outer_w_mm;
    let sy = canonical_frame.height_mm / spec.outer_h_mm;
    let inset = rf.inner_inset_mm;

    let crop_x0 = ((spec.border_side_mm * sx + inset) * ppm).round().max(0.0) as u32;
    let crop_y0 = ((spec.border_top_mm * sy + inset) * ppm).round().max(0.0) as u32;
    let crop_x1 = (canonical.width as f64 - (spec.border_side_mm * sx + inset) * ppm)
        .round()
        .max((crop_x0 + 1) as f64) as u32;
    let crop_y1 = (canonical.height as f64 - (spec.border_bottom_mm * sy + inset) * ppm)
        .round()
        .max((crop_y0 + 1) as f64) as u32;

    let mut inner = canonical.crop_rect(
        crop_x0,
        crop_y0,
        crop_x1.saturating_sub(crop_x0).max(1),
        crop_y1.saturating_sub(crop_y0).max(1),
    );

    // Step 3: apply ICC / auto-levels / tone curve / saturation strictly to the inner photo so
    // dirty scanned borders cannot skew levels and synthetic borders stay pure exact RGB.
    apply_color_adjustments(&mut inner, adjustments);

    // Step 4: reframe onto an exact print-perfect synthetic border canvas.
    let out_w = (spec.outer_w_mm * ppm).round().max(1.0) as u32;
    let out_h = (spec.outer_h_mm * ppm).round().max(1.0) as u32;
    let dst_x = (spec.border_side_mm * ppm).round().max(0.0) as u32;
    let dst_y = (spec.border_top_mm * ppm).round().max(0.0) as u32;
    let aperture_w = (spec.inner_w_mm * ppm).round().max(1.0) as u32;
    let aperture_h = (spec.inner_h_mm * ppm).round().max(1.0) as u32;

    let fitted = inner.resize_exact(aperture_w, aperture_h);
    let mut primary = fitted.composite_on_solid(out_w, out_h, dst_x, dst_y, rf.border_rgb);
    let mut inner_out = if rf.export_inner { Some(inner) } else { None };

    // Step 5: apply lossless cardinal output rotation to both primary and inner outputs.
    if frame.output_rotation_deg != 0 {
        primary = primary.rotate_cw_90_deg(frame.output_rotation_deg);
        if let Some(ref mut ic) = inner_out {
            *ic = ic.rotate_cw_90_deg(frame.output_rotation_deg);
        }
    }

    Ok(ProcessedFrameOutput {
        primary,
        inner_content: inner_out,
    })
}

#[derive(Debug, Clone, Copy)]
struct SideFit {
    offset_mm: f64,
    slope_mm: f64,
    strength: f64,
    inliers: usize,
}

#[inline]
fn rgb_dist_f32(a: [f32; 3], b: [f32; 3]) -> f64 {
    let dr = (a[0] - b[0]) as f64;
    let dg = (a[1] - b[1]) as f64;
    let db = (a[2] - b[2]) as f64;
    (dr * dr + dg * dg + db * db).sqrt()
}

fn median_f32_slice(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let mid = vals.len() / 2;
    let (_, &mut m, _) =
        vals.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    m
}

fn sample_frame_border_median(
    img: &ScanImage,
    frame: &DetectedFrame,
    hw: f64,
    hh: f64,
    b_side: f64,
    b_top: f64,
    b_bot: f64,
) -> [f32; 3] {
    sample_frame_border_stats(img, frame, hw, hh, b_side, b_top, b_bot).0
}

fn sample_frame_border_stats(
    img: &ScanImage,
    frame: &DetectedFrame,
    hw: f64,
    hh: f64,
    b_side: f64,
    b_top: f64,
    b_bot: f64,
) -> ([f32; 3], f64) {
    let mut samples: Vec<[f32; 3]> = Vec::new();
    let mut push_sample = |lx: f64, ly: f64| {
        let (bx, by) = frame.local_to_bed_mm(lx, ly);
        let (px, py) = img.mm_to_px(bx, by);
        if let Some(rgb) = img.sample_rgb_f32_bilinear(px, py) {
            samples.push(rgb);
        }
    };

    // Left and right side margins (middle region).
    for side in [-1.0, 1.0] {
        let lx = side * (hw - b_side * 0.45);
        for i in 0..10 {
            let t = i as f64 / 9.0;
            let ly = (-hh * 0.45) + t * (hh * 0.90);
            push_sample(lx, ly);
        }
    }
    // Top margin.
    let top_y = -hh + b_top * 0.45;
    for i in 0..10 {
        let t = i as f64 / 9.0;
        let lx = (-hw * 0.55) + t * (hw * 1.10);
        push_sample(lx, top_y);
    }
    // Bottom chin.
    let bot_y = hh - b_bot * 0.5;
    for i in 0..12 {
        let t = i as f64 / 11.0;
        let lx = (-hw * 0.55) + t * (hw * 1.10);
        push_sample(lx, bot_y);
    }

    if samples.is_empty() {
        return ([240.0, 240.0, 240.0], 8.0);
    }
    let mut rs: Vec<f32> = samples.iter().map(|p| p[0]).collect();
    let mut gs: Vec<f32> = samples.iter().map(|p| p[1]).collect();
    let mut bs: Vec<f32> = samples.iter().map(|p| p[2]).collect();
    let med = [
        median_f32_slice(&mut rs),
        median_f32_slice(&mut gs),
        median_f32_slice(&mut bs),
    ];
    let mut dists: Vec<f32> = samples
        .iter()
        .map(|&p| rgb_dist_f32(p, med) as f32)
        .collect();
    let mad = median_f32_slice(&mut dists) as f64;
    (med, mad)
}

fn sample_local_background_median(
    img: &ScanImage,
    frame: &DetectedFrame,
    hw: f64,
    hh: f64,
) -> [f32; 3] {
    let mut rs = Vec::with_capacity(96);
    let mut gs = Vec::with_capacity(96);
    let mut bs = Vec::with_capacity(96);
    let sides = [
        ((-hw + 6.0, -hh), (hw - 6.0, -hh), (0.0, -1.0)),
        ((hw, -hh + 6.0), (hw, hh - 6.0), (1.0, 0.0)),
        ((hw - 6.0, hh), (-hw + 6.0, hh), (0.0, 1.0)),
        ((-hw, hh - 6.0), (-hw, -hh + 6.0), (-1.0, 0.0)),
    ];
    for (s0, s1, n) in sides {
        for out_mm in [2.2, 3.6] {
            for i in 0..12 {
                let t = i as f64 / 11.0;
                let lx = s0.0 + t * (s1.0 - s0.0) + n.0 * out_mm;
                let ly = s0.1 + t * (s1.1 - s0.1) + n.1 * out_mm;
                let (bx, by) = frame.local_to_bed_mm(lx, ly);
                let (px, py) = img.mm_to_px(bx, by);
                if let Some(rgb) = img.sample_rgb_f32_bilinear(px, py) {
                    rs.push(rgb[0]);
                    gs.push(rgb[1]);
                    bs.push(rgb[2]);
                }
            }
        }
    }
    if rs.len() < 16 && img.width >= 4 && img.height >= 4 {
        let max_x = img.width as f64 - 0.5;
        let max_y = img.height as f64 - 0.5;
        for i in 0..16 {
            let tx = 0.5 + (i as f64 / 15.0) * (max_x - 0.5);
            let ty = 0.5 + (i as f64 / 15.0) * (max_y - 0.5);
            for &(px, py) in &[(tx, 0.5), (tx, max_y), (0.5, ty), (max_x, ty)] {
                if let Some(rgb) = img.sample_rgb_f32_bilinear(px, py) {
                    rs.push(rgb[0]);
                    gs.push(rgb[1]);
                    bs.push(rgb[2]);
                }
            }
        }
    }
    if rs.is_empty() {
        return [32.0, 32.0, 32.0];
    }
    [
        median_f32_slice(&mut rs),
        median_f32_slice(&mut gs),
        median_f32_slice(&mut bs),
    ]
}

#[inline]
fn rgb_luma(c: [f32; 3]) -> f64 {
    0.2126 * c[0] as f64 + 0.7152 * c[1] as f64 + 0.0722 * c[2] as f64
}

fn fit_ransac_line(pts: &[(f64, f64, f64)], span: f64, inlier_tol: f64) -> Option<SideFit> {
    if pts.len() < 10 {
        return None;
    }
    let mut best_inliers: Vec<usize> = Vec::new();
    let mut best_sse = f64::INFINITY;
    let m = pts.len();
    for i in 0..m {
        let (ti, di, _) = pts[i];
        for j in (i + 1)..m {
            let (tj, dj, _) = pts[j];
            let dt = tj - ti;
            if dt.abs() < 0.30 {
                continue;
            }
            let b = (dj - di) / dt;
            if (b / span).abs() > 0.145 {
                continue;
            }
            let a = di - b * (ti - 0.5);

            let mut inliers = Vec::with_capacity(m);
            let mut sse = 0.0f64;
            for (idx, &(tk, dk, _)) in pts.iter().enumerate() {
                let res = dk - (a + b * (tk - 0.5));
                if res.abs() <= inlier_tol {
                    inliers.push(idx);
                    sse += res * res;
                }
            }
            if inliers.len() > best_inliers.len()
                || (inliers.len() == best_inliers.len() && sse < best_sse)
            {
                best_inliers = inliers;
                best_sse = sse;
            }
        }
    }

    if best_inliers.len() < 10 {
        return None;
    }

    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut sum_xx = 0.0;
    let mut sum_xy = 0.0;
    let mut sum_grad = 0.0;
    for &idx in &best_inliers {
        let (t, d, g) = pts[idx];
        let x = t - 0.5;
        sum_x += x;
        sum_y += d;
        sum_xx += x * x;
        sum_xy += x * d;
        sum_grad += g;
    }
    let n = best_inliers.len() as f64;
    let denom = n * sum_xx - sum_x * sum_x;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let slope_mm = (n * sum_xy - sum_x * sum_y) / denom;
    let offset_mm = (sum_y - slope_mm * sum_x) / n;

    let mut sse = 0.0f64;
    for &idx in &best_inliers {
        let (t, d, _) = pts[idx];
        let res = d - (offset_mm + slope_mm * (t - 0.5));
        sse += res * res;
    }
    let rmse = (sse / n).sqrt();
    if rmse > inlier_tol * 1.1 {
        return None;
    }

    Some(SideFit {
        offset_mm,
        slope_mm,
        strength: sum_grad / n,
        inliers: best_inliers.len(),
    })
}

/// Measure one outer paper edge of a print with polarity awareness + RANSAC line fitting:
/// - High-contrast mode (`border_bg_dist >= 26`): looks strictly for `border_rgb -> bg_rgb`.
/// - White-on-white lid mode: locates the bevel/contact-shadow trough and snaps to the *inward*
///   falling edge (`border -> shadow`), never to the outward `shadow -> lid` boundary.
#[allow(clippy::too_many_arguments)]
fn measure_outer_side_clean(
    img: &ScanImage,
    frame: &DetectedFrame,
    s0: (f64, f64),
    s1: (f64, f64),
    normal: (f64, f64),
    span: f64,
    border_rgb: [f32; 3],
    bg_rgb: [f32; 3],
    max_inward_mm: f64,
    max_outward_mm: f64,
    step_mm: f64,
    inlier_tol: f64,
) -> Option<SideFit> {
    let n_pts = 36usize;
    let in_steps = (max_inward_mm / step_mm).round() as i32;
    let out_steps = (max_outward_mm / step_mm).round() as i32;
    if in_steps < 2 || out_steps < 2 {
        return None;
    }
    let sample_count = (in_steps + out_steps + 1) as usize;
    let ppm = img.px_per_mm();
    let g_half = (0.28f64).max(1.0 / ppm);
    let border_probe = (0.9f64).max(1.8 / ppm);
    let bg_probe = (0.9f64).max(1.8 / ppm);

    let border_bg_dist = rgb_dist_f32(border_rgb, bg_rgb);
    let border_luma = rgb_luma(border_rgb);
    let bg_luma = rgb_luma(bg_rgb);
    let high_contrast = border_bg_dist >= 26.0;
    if !high_contrast && bg_luma <= 160.0 {
        return None;
    }
    let u = if high_contrast {
        [
            (bg_rgb[0] - border_rgb[0]) as f64 / border_bg_dist,
            (bg_rgb[1] - border_rgb[1]) as f64 / border_bg_dist,
            (bg_rgb[2] - border_rgb[2]) as f64 / border_bg_dist,
        ]
    } else {
        [0.0, 0.0, 0.0]
    };

    let mut scores = vec![0.0f64; sample_count];
    let mut lumas = vec![f64::NAN; sample_count];
    let mut pts: Vec<(f64, f64, f64)> = Vec::with_capacity(n_pts);

    for i in 0..n_pts {
        let t = i as f64 / (n_pts - 1) as f64;
        let lx = s0.0 + t * (s1.0 - s0.0);
        let ly = s0.1 + t * (s1.1 - s0.1);

        if high_contrast {
            let mut best_score = 0.0f64;
            let mut best_step = 0.0f64;
            let mut best_border_err = f64::INFINITY;
            let mut best_k_idx = 0usize;
            let mut found = false;

            for k in -in_steps..=out_steps {
                let k_idx = (k + in_steps) as usize;
                let d = k as f64 * step_mm;

                let (ix, iy) = frame.local_to_bed_mm(lx + normal.0 * (d - g_half), ly + normal.1 * (d - g_half));
                let (ox, oy) = frame.local_to_bed_mm(lx + normal.0 * (d + g_half), ly + normal.1 * (d + g_half));
                let (bx, by) = frame.local_to_bed_mm(lx + normal.0 * (d - border_probe), ly + normal.1 * (d - border_probe));
                let (gx, gy) = frame.local_to_bed_mm(lx + normal.0 * (d + bg_probe), ly + normal.1 * (d + bg_probe));

                let (ipx, ipy) = img.mm_to_px(ix, iy);
                let (opx, opy) = img.mm_to_px(ox, oy);
                let (bpx, bpy) = img.mm_to_px(bx, by);
                let (gpx, gpy) = img.mm_to_px(gx, gy);

                if let (Some(p_in), Some(p_out), Some(p_border), Some(p_bg)) = (
                    img.sample_rgb_f32_bilinear(ipx, ipy),
                    img.sample_rgb_f32_bilinear(opx, opy),
                    img.sample_rgb_f32_bilinear(bpx, bpy),
                    img.sample_rgb_f32_bilinear(gpx, gpy),
                ) {
                    let signed_step = (p_out[0] - p_in[0]) as f64 * u[0]
                        + (p_out[1] - p_in[1]) as f64 * u[1]
                        + (p_out[2] - p_in[2]) as f64 * u[2];
                    if signed_step <= 0.0 {
                        scores[k_idx] = 0.0;
                        continue;
                    }
                    let border_err = rgb_dist_f32(p_border, border_rgb);
                    let bg_err = rgb_dist_f32(p_bg, bg_rgb);
                    let border_w = 1.0 / (1.0 + (border_err / 30.0).powi(2));
                    let bg_w = 0.30 + 0.70 / (1.0 + (bg_err / 45.0).powi(2));
                    let score = signed_step * border_w * bg_w;
                    scores[k_idx] = score;
                    if !found || score > best_score {
                        best_score = score;
                        best_step = signed_step;
                        best_border_err = border_err;
                        best_k_idx = k_idx;
                        found = true;
                    }
                } else {
                    scores[k_idx] = 0.0;
                }
            }

            if !found || best_step < 12.0 || best_border_err > 45.0 {
                continue;
            }
            let mut d = (best_k_idx as i32 - in_steps) as f64 * step_mm;
            if best_k_idx > 0 && best_k_idx + 1 < sample_count {
                let s_prev = scores[best_k_idx - 1];
                let s_curr = scores[best_k_idx];
                let s_next = scores[best_k_idx + 1];
                let denom = s_prev - 2.0 * s_curr + s_next;
                if denom < -1e-6 {
                    let delta_step = (0.5 * (s_prev - s_next) / denom).clamp(-0.5, 0.5);
                    d += delta_step * step_mm;
                }
            }
            pts.push((t, d, best_step));
        } else {
            // White-on-white lid: find the bevel/contact-shadow trough first, then pick the
            // strongest inward falling edge (border -> shadow) at or before the trough.
            let mut min_luma = f64::INFINITY;
            let mut min_idx = 0usize;
            for k in -in_steps..=out_steps {
                let k_idx = (k + in_steps) as usize;
                let d = k as f64 * step_mm;
                let (cx, cy) = frame.local_to_bed_mm(lx + normal.0 * d, ly + normal.1 * d);
                let (cpx, cpy) = img.mm_to_px(cx, cy);
                if let Some(pc) = img.sample_rgb_f32_bilinear(cpx, cpy) {
                    let l = rgb_luma(pc);
                    lumas[k_idx] = l;
                    if l < min_luma {
                        min_luma = l;
                        min_idx = k_idx;
                    }
                } else {
                    lumas[k_idx] = f64::NAN;
                }
            }
            if !min_luma.is_finite() || min_luma >= border_luma - 10.0 {
                continue;
            }
            let min_k = min_idx as i32 - in_steps;
            let mut best_score = 0.0f64;
            let mut best_drop = 0.0f64;
            let mut best_border_err = f64::INFINITY;
            let mut best_k_idx = 0usize;
            let mut found = false;

            for k in -in_steps..=min_k {
                let k_idx = (k + in_steps) as usize;
                let d = k as f64 * step_mm;
                let (ix, iy) = frame.local_to_bed_mm(lx + normal.0 * (d - g_half), ly + normal.1 * (d - g_half));
                let (ox, oy) = frame.local_to_bed_mm(lx + normal.0 * (d + g_half), ly + normal.1 * (d + g_half));
                let (bx, by) = frame.local_to_bed_mm(lx + normal.0 * (d - border_probe), ly + normal.1 * (d - border_probe));

                let (ipx, ipy) = img.mm_to_px(ix, iy);
                let (opx, opy) = img.mm_to_px(ox, oy);
                let (bpx, bpy) = img.mm_to_px(bx, by);
                if let (Some(p_in), Some(p_out), Some(p_border)) = (
                    img.sample_rgb_f32_bilinear(ipx, ipy),
                    img.sample_rgb_f32_bilinear(opx, opy),
                    img.sample_rgb_f32_bilinear(bpx, bpy),
                ) {
                    let drop = (rgb_luma(p_in) - rgb_luma(p_out)).max(0.0);
                    if drop <= 0.0 {
                        scores[k_idx] = 0.0;
                        continue;
                    }
                    let border_err = rgb_dist_f32(p_border, border_rgb);
                    let border_w = 1.0 / (1.0 + (border_err / 26.0).powi(2));
                    let score = drop * border_w;
                    scores[k_idx] = score;
                    if !found || score > best_score {
                        best_score = score;
                        best_drop = drop;
                        best_border_err = border_err;
                        best_k_idx = k_idx;
                        found = true;
                    }
                } else {
                    scores[k_idx] = 0.0;
                }
            }

            if !found || best_drop < 6.0 || best_border_err > 35.0 {
                continue;
            }
            let mut d = (best_k_idx as i32 - in_steps) as f64 * step_mm;
            if best_k_idx > 0 && best_k_idx < min_idx && best_k_idx + 1 < sample_count {
                let s_prev = scores[best_k_idx - 1];
                let s_curr = scores[best_k_idx];
                let s_next = scores[best_k_idx + 1];
                let denom = s_prev - 2.0 * s_curr + s_next;
                if denom < -1e-6 {
                    let delta_step = (0.5 * (s_prev - s_next) / denom).clamp(-0.5, 0.5);
                    d += delta_step * step_mm;
                }
            }
            pts.push((t, d, best_drop));
        }
    }

    fit_ransac_line(&pts, span, inlier_tol)
}

/// Independently fit each of the 4 outer paper edges of `frame` using polarity-aware
/// sub-pixel RANSAC against `border_rgb` and `bg_rgb`, applying a 0.25 mm inward cleanup margin
/// so zero scanner bed background or white-lid contact shadow bleeds into the cut card.
/// Keeps the existing rotation untouched (preserving inner-photo leveling).
pub fn fit_outer_card_bounds(
    img: &ScanImage,
    frame: &mut DetectedFrame,
    search_mm: f64,
) -> bool {
    let Some(spec) = frame.format.spec() else {
        return false;
    };
    if frame.trim_mm < 0.0 {
        return false;
    }

    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;
    let sx = frame.width_mm / spec.outer_w_mm;
    let sy = frame.height_mm / spec.outer_h_mm;
    let b_side = spec.border_side_mm * sx;
    let b_top = spec.border_top_mm * sy;
    let b_bot = spec.border_bottom_mm * sy;

    let (border_rgb, _) = sample_frame_border_stats(img, frame, hw, hh, b_side, b_top, b_bot);
    let bg_rgb = sample_local_background_median(img, frame, hw, hh);

    let step_mm = if img.dpi >= 220.0 { 0.12 } else { 0.20 };
    let inlier_tol = if img.dpi >= 220.0 { 0.25 } else { 0.45 };
    let mx = (frame.width_mm * 0.14).clamp(6.0, 12.0);
    let my = (frame.height_mm * 0.14).clamp(6.0, 12.0);
    let span_x = (frame.width_mm - 2.0 * mx).max(10.0);
    let span_y = (frame.height_mm - 2.0 * my).max(10.0);

    let in_lr = search_mm.min((b_side * 0.68).max(1.2));
    let in_top = search_mm.min((b_top * 0.68).max(1.2));
    let in_bot = search_mm.min((b_bot * 0.55).max(1.5));
    let out_max = search_mm.clamp(1.2, 3.0);

    let top = measure_outer_side_clean(
        img,
        frame,
        (-hw + mx, -hh),
        (hw - mx, -hh),
        (0.0, -1.0),
        span_x,
        border_rgb,
        bg_rgb,
        in_top,
        out_max,
        step_mm,
        inlier_tol,
    );
    let bot = measure_outer_side_clean(
        img,
        frame,
        (-hw + mx, hh),
        (hw - mx, hh),
        (0.0, 1.0),
        span_x,
        border_rgb,
        bg_rgb,
        in_bot,
        out_max,
        step_mm,
        inlier_tol,
    );
    let left = measure_outer_side_clean(
        img,
        frame,
        (-hw, -hh + my),
        (-hw, hh - my),
        (-1.0, 0.0),
        span_y,
        border_rgb,
        bg_rgb,
        in_lr,
        out_max,
        step_mm,
        inlier_tol,
    );
    let right = measure_outer_side_clean(
        img,
        frame,
        (hw, -hh + my),
        (hw, hh - my),
        (1.0, 0.0),
        span_y,
        border_rgb,
        bg_rgb,
        in_lr,
        out_max,
        step_mm,
        inlier_tol,
    );

    if top.is_none() && bot.is_none() && left.is_none() && right.is_none() {
        return false;
    }

    let clean_mm = 0.25;
    let max_out_eff = 2.0;
    let eff = |fit: Option<SideFit>, max_in: f64| -> f64 {
        fit.map(|f| (f.offset_mm - clean_mm).clamp(-max_in, max_out_eff))
            .unwrap_or(0.0)
    };

    let l_eff = eff(left, in_lr);
    let r_eff = eff(right, in_lr);
    let t_eff = eff(top, in_top);
    let b_eff = eff(bot, in_bot);

    let new_left = -hw - l_eff;
    let new_right = hw + r_eff;
    let new_top = -hh - t_eff;
    let new_bot = hh + b_eff;

    let min_w = spec.outer_w_mm * 0.94;
    let max_w = spec.outer_w_mm * 1.03;
    let min_h = spec.outer_h_mm * 0.94;
    let max_h = spec.outer_h_mm * 1.03;

    let raw_w = new_right - new_left;
    let raw_h = new_bot - new_top;
    let new_w = raw_w.clamp(min_w, max_w);
    let new_h = raw_h.clamp(min_h, max_h);

    let d_lx = 0.5 * (new_left + new_right);
    let d_ly = 0.5 * (new_top + new_bot);
    let rad = frame.rotation_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();

    frame.center_x_mm += d_lx * cos_a - d_ly * sin_a;
    frame.center_y_mm += d_lx * sin_a + d_ly * cos_a;
    frame.width_mm = new_w;
    frame.height_mm = new_h;
    true
}

/// Post-rectification inward-only cleanup that strips any 1–2 px residual background or shadow
/// sliver along the middle 70% of each canonical border edge before final output rotation.
fn trim_outer_background_slivers(img: ScanImage, frame: &DetectedFrame) -> ScanImage {
    let Some(spec) = frame.format.spec() else {
        return img;
    };
    let ppm = img.px_per_mm();
    if img.width < 24 || img.height < 24 || ppm <= 0.0 {
        return img;
    }

    let mut samples: Vec<[f32; 3]> = Vec::new();
    let sx = frame.width_mm / spec.outer_w_mm;
    let sy = frame.height_mm / spec.outer_h_mm;
    let b_side_px = (spec.border_side_mm * sx * ppm).round() as i32;
    let b_top_px = (spec.border_top_mm * sy * ppm).round() as i32;
    let b_bot_px = (spec.border_bottom_mm * sy * ppm).round() as i32;
    let w_i = img.width as i32;
    let h_i = img.height as i32;

    let sample_x_side_l = (b_side_px / 2).clamp(2, (w_i / 4).max(2));
    let sample_x_side_r = (w_i - 1 - b_side_px / 2).clamp((w_i * 3 / 4).min(w_i - 3), w_i - 3);
    for i in 0..12 {
        let y = (h_i as f64 * (0.20 + 0.60 * (i as f64 / 11.0))).round() as i32;
        samples.push(img.pixel_rgb_f32(sample_x_side_l, y));
        samples.push(img.pixel_rgb_f32(sample_x_side_r, y));
    }
    let sample_y_top = (b_top_px / 2).clamp(2, (h_i / 4).max(2));
    let sample_y_bot = (h_i - 1 - b_bot_px / 2).clamp((h_i * 3 / 4).min(h_i - 3), h_i - 3);
    for i in 0..12 {
        let x = (w_i as f64 * (0.20 + 0.60 * (i as f64 / 11.0))).round() as i32;
        samples.push(img.pixel_rgb_f32(x, sample_y_top));
        samples.push(img.pixel_rgb_f32(x, sample_y_bot));
    }
    if samples.is_empty() {
        return img;
    }

    let mut rs: Vec<f32> = samples.iter().map(|p| p[0]).collect();
    let mut gs: Vec<f32> = samples.iter().map(|p| p[1]).collect();
    let mut bs: Vec<f32> = samples.iter().map(|p| p[2]).collect();
    let border_rgb = [
        median_f32_slice(&mut rs),
        median_f32_slice(&mut gs),
        median_f32_slice(&mut bs),
    ];
    let mut dists: Vec<f32> = samples
        .iter()
        .map(|&p| rgb_dist_f32(p, border_rgb) as f32)
        .collect();
    let border_mad = median_f32_slice(&mut dists) as f64;
    if border_mad > 18.0 {
        return img;
    }
    let sliver_thresh = (20.0f64).max(4.5 * border_mad);

    let max_by_ppm = (1.8 * ppm).round() as u32;
    let max_top = max_by_ppm.min((b_top_px.max(0) as u32) / 3);
    let max_bot = max_by_ppm.min((b_bot_px.max(0) as u32) / 3);
    let max_left = max_by_ppm.min((b_side_px.max(0) as u32) / 3);
    let max_right = max_by_ppm.min((b_side_px.max(0) as u32) / 3);

    let x_lo = ((img.width as f64) * 0.15).round() as u32;
    let x_hi = ((img.width as f64) * 0.85).round().max((x_lo + 1) as f64) as u32;
    let y_lo = ((img.height as f64) * 0.15).round() as u32;
    let y_hi = ((img.height as f64) * 0.85).round().max((y_lo + 1) as f64) as u32;

    let count_trim = |max_steps: u32, is_bad: &dyn Fn(u32) -> bool| -> u32 {
        let mut t = 0u32;
        while t < max_steps && is_bad(t) {
            t += 1;
        }
        if t > 0 && t < max_steps {
            t += 1;
        }
        t
    };

    let row_is_bad = |y: u32| -> bool {
        let span = (x_hi - x_lo).max(1);
        let mut bad = 0u32;
        for x in x_lo..x_hi {
            let p = img.pixel_rgb_f32(x as i32, y as i32);
            if rgb_dist_f32(p, border_rgb) > sliver_thresh {
                bad += 1;
            }
        }
        (bad as f64 / span as f64) >= 0.40
    };

    let col_is_bad = |x: u32| -> bool {
        let span = (y_hi - y_lo).max(1);
        let mut bad = 0u32;
        for y in y_lo..y_hi {
            let p = img.pixel_rgb_f32(x as i32, y as i32);
            if rgb_dist_f32(p, border_rgb) > sliver_thresh {
                bad += 1;
            }
        }
        (bad as f64 / span as f64) >= 0.40
    };

    let trim_top = count_trim(max_top, &|t| row_is_bad(t));
    let trim_bot = count_trim(max_bot, &|t| row_is_bad(img.height - 1 - t));
    let trim_left = count_trim(max_left, &|t| col_is_bad(t));
    let trim_right = count_trim(max_right, &|t| col_is_bad(img.width - 1 - t));

    if trim_top == 0 && trim_bot == 0 && trim_left == 0 && trim_right == 0 {
        return img;
    }
    let new_w = img.width.saturating_sub(trim_left + trim_right);
    let new_h = img.height.saturating_sub(trim_top + trim_bot);
    if new_w < 16 || new_h < 16 {
        return img;
    }
    img.crop_rect(trim_left, trim_top, new_w, new_h)
}

/// Align `frame` directly to the 4 edges of the developed inner photograph window.
/// Returns `true` if at least one iteration found valid inner picture edges and updated `frame`.
pub fn align_frame_to_inner_window(
    img: &ScanImage,
    frame: &mut DetectedFrame,
    search_mm: f64,
    max_angle_deg: f64,
) -> bool {
    let Some(spec) = frame.format.spec() else {
        return false;
    };
    let sx = frame.width_mm / spec.outer_w_mm;
    let sy = frame.height_mm / spec.outer_h_mm;
    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;
    let b_side = spec.border_side_mm * sx;
    let b_top = spec.border_top_mm * sy;
    let b_bot = spec.border_bottom_mm * sy;

    let x_left = -hw + b_side;
    let x_right = hw - b_side;
    let y_top = -hh + b_top;
    let y_bot = hh - b_bot;
    let inner_w = x_right - x_left;
    let inner_h = y_bot - y_top;
    if inner_w < 15.0 || inner_h < 15.0 {
        return false;
    }

    let orig_angle = frame.rotation_deg;
    let orig_cx = frame.center_x_mm;
    let orig_cy = frame.center_y_mm;
    let mut cum_angle = 0.0f64;
    let mut cum_lx = 0.0f64;
    let mut cum_ly = 0.0f64;
    let max_shift = (search_mm * 0.75).max(0.5);
    let mut updated = false;

    let mx = (inner_w * 0.14).clamp(4.0, 9.0);
    let my = (inner_h * 0.14).clamp(4.0, 9.0);
    let span_x = (inner_w - 2.0 * mx).max(10.0);
    let span_y = (inner_h - 2.0 * my).max(10.0);

    for iter in 0..2 {
        let iter_search = if iter == 0 {
            search_mm
        } else {
            (search_mm * 0.45).max(1.2)
        };
        let step_mm = if img.dpi >= 220.0 { 0.12 } else { 0.22 };
        let inlier_tol = if img.dpi >= 220.0 { 0.25 } else { 0.45 };
        let border_rgb = sample_frame_border_median(img, frame, hw, hh, b_side, b_top, b_bot);

        let search_lr = iter_search.min((b_side * 0.72).max(1.2));
        let search_top = iter_search.min((b_top * 0.72).max(1.2));
        let search_bot = iter_search.min((b_bot * 0.60).max(1.5));

        let top = measure_inner_side(
            img,
            frame,
            (x_left + mx, y_top),
            (x_right - mx, y_top),
            (0.0, -1.0),
            span_x,
            border_rgb,
            search_top,
            step_mm,
            inlier_tol,
        );
        let bot = measure_inner_side(
            img,
            frame,
            (x_left + mx, y_bot),
            (x_right - mx, y_bot),
            (0.0, 1.0),
            span_x,
            border_rgb,
            search_bot,
            step_mm,
            inlier_tol,
        );
        let left = measure_inner_side(
            img,
            frame,
            (x_left, y_top + my),
            (x_left, y_bot - my),
            (-1.0, 0.0),
            span_y,
            border_rgb,
            search_lr,
            step_mm,
            inlier_tol,
        );
        let right = measure_inner_side(
            img,
            frame,
            (x_right, y_top + my),
            (x_right, y_bot - my),
            (1.0, 0.0),
            span_y,
            border_rgb,
            search_lr,
            step_mm,
            inlier_tol,
        );

        let mut angle_entries: Vec<(f64, f64)> = Vec::with_capacity(4);
        if let Some(f) = top {
            angle_entries.push(((-f.slope_mm / span_x).atan().to_degrees(), f.inliers as f64 * f.strength));
        }
        if let Some(f) = bot {
            angle_entries.push(((f.slope_mm / span_x).atan().to_degrees(), f.inliers as f64 * f.strength));
        }
        if let Some(f) = left {
            angle_entries.push(((f.slope_mm / span_y).atan().to_degrees(), f.inliers as f64 * f.strength));
        }
        if let Some(f) = right {
            angle_entries.push(((-f.slope_mm / span_y).atan().to_degrees(), f.inliers as f64 * f.strength));
        }

        let mut d_lx = 0.0f64;
        let mut d_ly = 0.0f64;
        if let (Some(t), Some(b)) = (top, bot) {
            d_ly = (b.offset_mm - t.offset_mm) * 0.5;
        }
        if let (Some(l), Some(r)) = (left, right) {
            d_lx = (r.offset_mm - l.offset_mm) * 0.5;
        }

        let has_opposite_pair =
            (top.is_some() && bot.is_some()) || (left.is_some() && right.is_some());
        if !has_opposite_pair {
            break;
        }

        let iter_limit = (iter_search * 0.65).max(0.4);
        d_lx = d_lx.clamp(-iter_limit, iter_limit);
        d_ly = d_ly.clamp(-iter_limit, iter_limit);
        let new_cum_lx = (cum_lx + d_lx).clamp(-max_shift, max_shift);
        let new_cum_ly = (cum_ly + d_ly).clamp(-max_shift, max_shift);
        cum_lx = new_cum_lx;
        cum_ly = new_cum_ly;

        let delta_deg = if angle_entries.len() >= 3 {
            let mut vals: Vec<f64> = angle_entries.iter().map(|(a, _)| *a).collect();
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            if vals.len() == 4 {
                0.5 * (vals[1] + vals[2])
            } else {
                vals[1]
            }
        } else if !angle_entries.is_empty() {
            let wsum: f64 = angle_entries.iter().map(|(_, w)| *w).sum();
            if wsum > 1e-9 {
                angle_entries.iter().map(|(a, w)| a * w).sum::<f64>() / wsum
            } else {
                0.0
            }
        } else {
            0.0
        };

        cum_angle = (cum_angle + delta_deg).clamp(-max_angle_deg, max_angle_deg);

        let orig_rad = orig_angle.to_radians();
        let (sin_o, cos_o) = orig_rad.sin_cos();
        frame.center_x_mm = orig_cx + cum_lx * cos_o - cum_ly * sin_o;
        frame.center_y_mm = orig_cy + cum_lx * sin_o + cum_ly * cos_o;
        frame.rotation_deg = crate::detect::normalize_angle_deg(orig_angle + cum_angle);
        updated = true;
    }

    updated
}

#[allow(clippy::too_many_arguments)]
fn measure_inner_side(
    img: &ScanImage,
    frame: &DetectedFrame,
    s0: (f64, f64),
    s1: (f64, f64),
    normal: (f64, f64),
    span: f64,
    border_rgb: [f32; 3],
    search_mm: f64,
    step_mm: f64,
    inlier_tol: f64,
) -> Option<SideFit> {
    let n_pts = 36usize;
    let half_steps = (search_mm / step_mm).round() as i32;
    if half_steps < 2 {
        return None;
    }
    let ppm = img.px_per_mm();
    let g_half = (0.35f64).max(1.1 / ppm);
    let border_probe = (1.1f64).max(2.0 / ppm);
    let photo_probe = (1.0f64).max(1.8 / ppm);

    let sample_count = (half_steps * 2 + 1) as usize;
    let mut scores = vec![0.0f64; sample_count];
    let mut pts: Vec<(f64, f64, f64)> = Vec::with_capacity(n_pts);

    for i in 0..n_pts {
        let t = i as f64 / (n_pts - 1) as f64;
        let lx = s0.0 + t * (s1.0 - s0.0);
        let ly = s0.1 + t * (s1.1 - s0.1);

        let mut best_score = 0.0f64;
        let mut best_grad = 0.0f64;
        let mut best_border_err = f64::INFINITY;
        let mut best_k_idx = 0usize;
        let mut found = false;

        for k in -half_steps..=half_steps {
            let k_idx = (k + half_steps) as usize;
            let d = k as f64 * step_mm;

            let (ix, iy) = frame.local_to_bed_mm(lx + normal.0 * (d - g_half), ly + normal.1 * (d - g_half));
            let (ox, oy) = frame.local_to_bed_mm(lx + normal.0 * (d + g_half), ly + normal.1 * (d + g_half));
            let (bx, by) = frame.local_to_bed_mm(lx + normal.0 * (d + border_probe), ly + normal.1 * (d + border_probe));
            let (px, py) = frame.local_to_bed_mm(lx + normal.0 * (d - photo_probe), ly + normal.1 * (d - photo_probe));

            let (ipx, ipy) = img.mm_to_px(ix, iy);
            let (opx, opy) = img.mm_to_px(ox, oy);
            let (bpx, bpy) = img.mm_to_px(bx, by);
            let (ppx, ppy) = img.mm_to_px(px, py);

            if let (Some(p_in), Some(p_out), Some(p_border), Some(p_photo)) = (
                img.sample_rgb_f32_bilinear(ipx, ipy),
                img.sample_rgb_f32_bilinear(opx, opy),
                img.sample_rgb_f32_bilinear(bpx, bpy),
                img.sample_rgb_f32_bilinear(ppx, ppy),
            ) {
                let grad = rgb_dist_f32(p_in, p_out);
                let border_err = rgb_dist_f32(p_border, border_rgb);
                let photo_diff = rgb_dist_f32(p_photo, border_rgb);
                let border_w = 1.0 / (1.0 + (border_err / 28.0).powi(2));
                let score = (grad + 0.35 * photo_diff) * border_w;
                scores[k_idx] = score;
                if !found || score > best_score {
                    best_score = score;
                    best_grad = grad;
                    best_border_err = border_err;
                    best_k_idx = k_idx;
                    found = true;
                }
            } else {
                scores[k_idx] = 0.0;
            }
        }

        if !found || best_grad < 12.0 || best_border_err > 55.0 {
            continue;
        }

        let mut d = (best_k_idx as i32 - half_steps) as f64 * step_mm;
        if best_k_idx > 0 && best_k_idx + 1 < sample_count {
            let s_prev = scores[best_k_idx - 1];
            let s_curr = scores[best_k_idx];
            let s_next = scores[best_k_idx + 1];
            let denom = s_prev - 2.0 * s_curr + s_next;
            if denom < -1e-6 {
                let delta_step = (0.5 * (s_prev - s_next) / denom).clamp(-0.5, 0.5);
                d += delta_step * step_mm;
            }
        }
        pts.push((t, d, best_grad));
    }

    if pts.len() < 10 {
        return None;
    }

    // Deterministic 2D line RANSAC: d(t) = a + b * (t - 0.5)
    let mut best_inliers: Vec<usize> = Vec::new();
    let mut best_sse = f64::INFINITY;
    let m = pts.len();
    for i in 0..m {
        let (ti, di, _) = pts[i];
        for j in (i + 1)..m {
            let (tj, dj, _) = pts[j];
            let dt = tj - ti;
            if dt.abs() < 0.30 {
                continue;
            }
            let b = (dj - di) / dt;
            if (b / span).abs() > 0.145 {
                continue;
            }
            let a = di - b * (ti - 0.5);

            let mut inliers = Vec::with_capacity(m);
            let mut sse = 0.0f64;
            for (idx, &(tk, dk, _)) in pts.iter().enumerate() {
                let res = dk - (a + b * (tk - 0.5));
                if res.abs() <= inlier_tol {
                    inliers.push(idx);
                    sse += res * res;
                }
            }
            if inliers.len() > best_inliers.len()
                || (inliers.len() == best_inliers.len() && sse < best_sse)
            {
                best_inliers = inliers;
                best_sse = sse;
            }
        }
    }

    if best_inliers.len() < 10 {
        return None;
    }

    // Re-fit OLS on inliers.
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut sum_xx = 0.0;
    let mut sum_xy = 0.0;
    let mut sum_grad = 0.0;
    for &idx in &best_inliers {
        let (t, d, g) = pts[idx];
        let x = t - 0.5;
        sum_x += x;
        sum_y += d;
        sum_xx += x * x;
        sum_xy += x * d;
        sum_grad += g;
    }
    let n = best_inliers.len() as f64;
    let denom = n * sum_xx - sum_x * sum_x;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let slope_mm = (n * sum_xy - sum_x * sum_y) / denom;
    let offset_mm = (sum_y - slope_mm * sum_x) / n;

    let mut sse = 0.0f64;
    for &idx in &best_inliers {
        let (t, d, _) = pts[idx];
        let res = d - (offset_mm + slope_mm * (t - 0.5));
        sse += res * res;
    }
    let rmse = (sse / n).sqrt();
    if rmse > inlier_tol * 1.1 {
        return None;
    }

    Some(SideFit {
        offset_mm,
        slope_mm,
        strength: sum_grad / n,
        inliers: best_inliers.len(),
    })
}

/// Sub-pixel edge refinement preferring the developed inner photograph window for leveling
/// rotation, then independently fitting the 4 outer paper edges cleanly to eliminate any
/// residual background or white-lid contact-shadow slivers.
fn refine_frame_edges(img: &ScanImage, frame: &mut DetectedFrame, search_mm: f64) {
    if !align_frame_to_inner_window(img, frame, search_mm.max(2.5), 2.5) {
        refine_outer_edges(img, frame, search_mm);
    }
    fit_outer_card_bounds(img, frame, search_mm.max(2.2));
}

/// Multi-iteration outer-card edge alignment fallback (used for round-frame prints whose circular
/// inner photo window has no straight edges, as well as custom/low-contrast frames).
pub fn align_frame_to_outer_edges(
    img: &ScanImage,
    frame: &mut DetectedFrame,
    search_mm: f64,
    max_angle_deg: f64,
) {
    let orig_angle = frame.rotation_deg;
    let orig_cx = frame.center_x_mm;
    let orig_cy = frame.center_y_mm;
    let mut cum_angle = 0.0f64;
    let mut cum_lx = 0.0f64;
    let mut cum_ly = 0.0f64;
    let max_shift = (search_mm * 0.85).max(1.0);

    for iter in 0..2 {
        let iter_search = if iter == 0 {
            search_mm
        } else {
            (search_mm * 0.5).max(1.4)
        };
        let (d_lx, d_ly, d_deg) = compute_outer_edge_delta(img, frame, iter_search);
        if d_lx == 0.0 && d_ly == 0.0 && d_deg == 0.0 {
            break;
        }
        let step_lim = (iter_search * 0.7).max(0.8);
        cum_lx = (cum_lx + d_lx.clamp(-step_lim, step_lim)).clamp(-max_shift, max_shift);
        cum_ly = (cum_ly + d_ly.clamp(-step_lim, step_lim)).clamp(-max_shift, max_shift);
        cum_angle = (cum_angle + d_deg.clamp(-max_angle_deg, max_angle_deg))
            .clamp(-max_angle_deg, max_angle_deg);

        let orig_rad = orig_angle.to_radians();
        let (sin_o, cos_o) = orig_rad.sin_cos();
        frame.center_x_mm = orig_cx + cum_lx * cos_o - cum_ly * sin_o;
        frame.center_y_mm = orig_cy + cum_lx * sin_o + cum_ly * cos_o;
        frame.rotation_deg = crate::detect::normalize_angle_deg(orig_angle + cum_angle);
    }
}

/// Outer-edge fallback refinement along the 4 sides of the projected frame within `±search_mm`.
/// Adjusts center and angle cautiously (clamped to `±1.5 mm` and `±1.5°`).
fn refine_outer_edges(img: &ScanImage, frame: &mut DetectedFrame, search_mm: f64) {
    let (d_lx, d_ly, mean_deg) = compute_outer_edge_delta(img, frame, search_mm);
    let d_lx = d_lx.clamp(-1.5, 1.5);
    let d_ly = d_ly.clamp(-1.5, 1.5);
    let rad = frame.rotation_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    frame.center_x_mm += d_lx * cos_a - d_ly * sin_a;
    frame.center_y_mm += d_lx * sin_a + d_ly * cos_a;
    frame.rotation_deg =
        crate::detect::normalize_angle_deg(frame.rotation_deg + mean_deg.clamp(-1.5, 1.5));
}

fn compute_outer_edge_delta(
    img: &ScanImage,
    frame: &DetectedFrame,
    search_mm: f64,
) -> (f64, f64, f64) {
    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;

    let top = measure_side_offset(img, frame, (-hw + 6.0, -hh), (hw - 6.0, -hh), (0.0, -1.0), search_mm);
    let bot = measure_side_offset(img, frame, (-hw + 6.0, hh), (hw - 6.0, hh), (0.0, 1.0), search_mm);
    let left = measure_side_offset(img, frame, (-hw, -hh + 6.0), (-hw, hh - 6.0), (-1.0, 0.0), search_mm);
    let right = measure_side_offset(img, frame, (hw, -hh + 6.0), (hw, hh - 6.0), (1.0, 0.0), search_mm);

    let mut d_lx = 0.0f64;
    let mut d_ly = 0.0f64;
    let mut angle_deltas = Vec::new();

    let span_w = (frame.width_mm - 12.0).max(10.0);
    let span_h = (frame.height_mm - 12.0).max(10.0);
    match (top, bot) {
        (Some((t_off, t_slope, t_str)), Some((b_off, b_slope, b_str)))
            if t_str > 14.0 && b_str > 14.0 =>
        {
            d_ly = (b_off - t_off) * 0.5;
            angle_deltas.push((-t_slope / span_w).atan().to_degrees());
            angle_deltas.push((b_slope / span_w).atan().to_degrees());
        }
        (None, Some((b_off, b_slope, b_str))) if b_str > 18.0 => {
            d_ly = b_off;
            angle_deltas.push((b_slope / span_w).atan().to_degrees());
        }
        (Some((t_off, t_slope, t_str)), None) if t_str > 18.0 => {
            d_ly = -t_off;
            angle_deltas.push((-t_slope / span_w).atan().to_degrees());
        }
        _ => {}
    }
    match (left, right) {
        (Some((l_off, l_slope, l_str)), Some((r_off, r_slope, r_str)))
            if l_str > 14.0 && r_str > 14.0 =>
        {
            d_lx = (r_off - l_off) * 0.5;
            angle_deltas.push((l_slope / span_h).atan().to_degrees());
            angle_deltas.push((-r_slope / span_h).atan().to_degrees());
        }
        (None, Some((r_off, r_slope, r_str))) if r_str > 18.0 => {
            d_lx = r_off;
            angle_deltas.push((-r_slope / span_h).atan().to_degrees());
        }
        (Some((l_off, l_slope, l_str)), None) if l_str > 18.0 => {
            d_lx = -l_off;
            angle_deltas.push((l_slope / span_h).atan().to_degrees());
        }
        _ => {}
    }

    let mean_deg = if !angle_deltas.is_empty() {
        angle_deltas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if angle_deltas.len() == 4 {
            0.5 * (angle_deltas[1] + angle_deltas[2])
        } else {
            angle_deltas[angle_deltas.len() / 2]
        }
    } else {
        0.0
    };
    (d_lx, d_ly, mean_deg)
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
        if best_g >= 8.0 {
            offsets.push((t, best_d));
            strengths.push(best_g);
        }
    }

    if offsets.len() < 8 {
        return None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::InstantFormat;
    use crate::scanner::virtual_bed::{
        preset_ground_truth, VirtualBedPreset, VirtualFlatbedScanner,
    };
    use crate::scanner::FlatbedScanner;

    #[test]
    fn inner_window_alignment_levels_tilted_and_shifted_polaroid() {
        let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::DarkMixed);
        let prescan = scanner.prescan(100).unwrap();
        let truth = preset_ground_truth(VirtualBedPreset::DarkMixed)
            .into_iter()
            .find(|p| p.format == InstantFormat::Polaroid600)
            .unwrap();
        let spec = truth.format.spec().unwrap();

        let mut frame = DetectedFrame {
            id: "f1".into(),
            label: "Polaroid".into(),
            format: truth.format,
            center_x_mm: truth.center_x_mm + 1.6,
            center_y_mm: truth.center_y_mm - 1.3,
            width_mm: spec.outer_w_mm,
            height_mm: spec.outer_h_mm,
            rotation_deg: truth.rotation_deg + 2.3,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };

        assert!(align_frame_to_inner_window(&prescan, &mut frame, 4.5, 4.0));
        let angle_err = (frame.rotation_deg - truth.rotation_deg).abs();
        let center_err = (frame.center_x_mm - truth.center_x_mm)
            .hypot(frame.center_y_mm - truth.center_y_mm);
        assert!(
            angle_err < 0.25,
            "expected angle err < 0.25°, got {angle_err:.3}° (aligned={:.3}°, truth={:.3}°)",
            frame.rotation_deg,
            truth.rotation_deg
        );
        assert!(
            center_err < 0.5,
            "expected center err < 0.5 mm, got {center_err:.3} mm"
        );
    }

    #[test]
    fn inner_window_alignment_locks_onto_inner_photo_over_skewed_outer_border() {
        let dpi = 150.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (130.0 * ppm).round() as u32;
        let h = (145.0 * ppm).round() as u32;
        let cx = 65.0;
        let cy = 72.5;
        let spec = InstantFormat::Polaroid600.spec().unwrap();
        let hw = spec.outer_w_mm * 0.5;
        let hh = spec.outer_h_mm * 0.5;
        let x_left = -hw + spec.border_side_mm;
        let x_right = hw - spec.border_side_mm;
        let y_top = -hh + spec.border_top_mm;
        let y_bot = hh - spec.border_bottom_mm;
        let outer_rad = (2.2f64).to_radians();
        let (sin_o, cos_o) = outer_rad.sin_cos();

        let mut buf = vec![28u8; w as usize * h as usize * 3];
        for py in 0..h {
            let by = (py as f64 + 0.5) / ppm;
            for px in 0..w {
                let bx = (px as f64 + 0.5) / ppm;
                let dx = bx - cx;
                let dy = by - cy;
                // Outer paper border rotated +2.2° CW.
                let ox = dx * cos_o + dy * sin_o;
                let oy = -dx * sin_o + dy * cos_o;
                let in_outer = ox.abs() <= hw && oy.abs() <= hh;
                // Inner developed photo perfectly level at 0.0°.
                let in_inner = dx >= x_left && dx <= x_right && dy >= y_top && dy <= y_bot;
                let idx = (py as usize * w as usize + px as usize) * 3;
                if in_inner {
                    buf[idx] = 35;
                    buf[idx + 1] = 65;
                    buf[idx + 2] = 120;
                } else if in_outer {
                    buf[idx] = 244;
                    buf[idx + 1] = 242;
                    buf[idx + 2] = 236;
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), buf);
        let mut frame = DetectedFrame {
            id: "skewed".into(),
            label: "Skewed Border".into(),
            format: InstantFormat::Polaroid600,
            center_x_mm: cx,
            center_y_mm: cy,
            width_mm: spec.outer_w_mm,
            height_mm: spec.outer_h_mm,
            rotation_deg: 2.2,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };

        assert!(align_frame_to_inner_window(&img, &mut frame, 4.5, 4.0));
        assert!(
            frame.rotation_deg.abs() < 0.20,
            "expected inner photo rotation near 0.0°, got {:.3}°",
            frame.rotation_deg
        );
    }

    #[test]
    fn output_rotation_90_swaps_instax_wide_to_vertical() {
        let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::DarkMixed);
        let prescan = scanner.prescan(150).unwrap();
        let truth = preset_ground_truth(VirtualBedPreset::DarkMixed)
            .into_iter()
            .find(|p| p.format == InstantFormat::InstaxWide)
            .unwrap();
        let spec = truth.format.spec().unwrap();

        let mut frame = DetectedFrame {
            id: "wide".into(),
            label: "Instax Wide".into(),
            format: truth.format,
            center_x_mm: truth.center_x_mm,
            center_y_mm: truth.center_y_mm,
            width_mm: spec.outer_w_mm,
            height_mm: spec.outer_h_mm,
            rotation_deg: truth.rotation_deg,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };

        let horiz = rectify_frame(&prescan, &frame, &RectifyOptions::default()).unwrap();
        assert!(horiz.width > horiz.height, "canonical Instax Wide should be landscape");

        frame.output_rotation_deg = 90;
        let vert = rectify_frame(&prescan, &frame, &RectifyOptions::default()).unwrap();
        assert!(vert.height > vert.width, "90° rotated Instax Wide should be vertical");
        assert_eq!(vert.width, horiz.height);
        assert_eq!(vert.height, horiz.width);

        // Verify the bottom chin of the canonical print rotated +90° CW moved to the left edge.
        let left_mid = vert.pixel_rgb_f32(10, vert.height as i32 / 2);
        let bot_mid = horiz.pixel_rgb_f32(horiz.width as i32 / 2, horiz.height as i32 - 11);
        let diff = rgb_dist_f32(left_mid, bot_mid);
        assert!(diff < 3.0, "expected chin to move to left edge after +90° CW (diff={diff:.2})");
    }

    #[test]
    fn crop_and_reframe_strips_scanned_border_and_exports_inner_and_reframed() {
        let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::DarkMixed);
        let prescan = scanner.prescan(150).unwrap();
        let gt = preset_ground_truth(VirtualBedPreset::DarkMixed);
        let never = AtomicBool::new(false);
        let adj = ColorAdjustments {
            apply_scanner_icc: false,
            auto_levels: false,
            gamma: 1.4,
            saturation: 25.0,
            ..Default::default()
        };
        let reframe = ReframeOptions {
            enabled: true,
            inner_inset_mm: 0.6,
            border_rgb: [255, 255, 255],
            export_inner: true,
        };

        // Polaroid 600 at 0°
        let p_truth = gt.iter().find(|g| g.format == InstantFormat::Polaroid600).unwrap();
        let p_spec = p_truth.format.spec().unwrap();
        let p_frame = DetectedFrame {
            id: "p1".into(),
            label: "Polaroid".into(),
            format: p_truth.format,
            center_x_mm: p_truth.center_x_mm,
            center_y_mm: p_truth.center_y_mm,
            width_mm: p_spec.outer_w_mm,
            height_mm: p_spec.outer_h_mm,
            rotation_deg: p_truth.rotation_deg,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };
        let p_out = process_rectified_frame(
            &prescan,
            &p_frame,
            &RectifyOptions::default(),
            &adj,
            &reframe,
            &never,
        )
        .unwrap();
        let corner = p_out.primary.pixel_rgb_f32(2, p_out.primary.height as i32 - 3);
        assert_eq!(corner, [255.0, 255.0, 255.0], "synthetic border must be pure white");
        let p_inner = p_out.inner_content.expect("inner_content must be exported");
        assert!(p_inner.width < p_out.primary.width && p_inner.height < p_out.primary.height);

        // Instax Wide rotated +90° CW -> both primary and inner must be vertical
        let w_truth = gt.iter().find(|g| g.format == InstantFormat::InstaxWide).unwrap();
        let w_spec = w_truth.format.spec().unwrap();
        let w_frame = DetectedFrame {
            id: "w1".into(),
            label: "Wide".into(),
            format: w_truth.format,
            center_x_mm: w_truth.center_x_mm,
            center_y_mm: w_truth.center_y_mm,
            width_mm: w_spec.outer_w_mm,
            height_mm: w_spec.outer_h_mm,
            rotation_deg: w_truth.rotation_deg,
            output_rotation_deg: 90,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };
        let w_out = process_rectified_frame(
            &prescan,
            &w_frame,
            &RectifyOptions::default(),
            &adj,
            &reframe,
            &never,
        )
        .unwrap();
        assert!(w_out.primary.height > w_out.primary.width, "reframed Wide must be vertical");
        let w_inner = w_out.inner_content.expect("Wide inner_content must be exported");
        assert!(w_inner.height > w_inner.width, "inner Wide must also be vertical");
    }

    #[test]
    fn outer_card_bounds_tighten_undersized_and_offset_polaroid_on_dark_backing() {
        let dpi = 150.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (130.0 * ppm).round() as u32;
        let h = (145.0 * ppm).round() as u32;
        let cx = 65.0;
        let cy = 72.5;
        let spec = InstantFormat::Polaroid600.spec().unwrap();
        // Real outer card is 1.6 mm narrower / 1.8 mm shorter than nominal, and inner
        // developed photo is shifted (+0.8, -0.7) mm inside the white border.
        let real_hw = (spec.outer_w_mm - 1.6) * 0.5;
        let real_hh = (spec.outer_h_mm - 1.8) * 0.5;
        let nom_hw = spec.outer_w_mm * 0.5;
        let nom_hh = spec.outer_h_mm * 0.5;
        let x_left = -nom_hw + spec.border_side_mm + 0.8;
        let x_right = nom_hw - spec.border_side_mm + 0.8;
        let y_top = -nom_hh + spec.border_top_mm - 0.7;
        let y_bot = nom_hh - spec.border_bottom_mm - 0.7;
        let rad = (1.8f64).to_radians();
        let (sin_a, cos_a) = rad.sin_cos();

        let mut buf = vec![24u8; w as usize * h as usize * 3];
        for py in 0..h {
            let by = (py as f64 + 0.5) / ppm;
            for px in 0..w {
                let bx = (px as f64 + 0.5) / ppm;
                let dx = bx - cx;
                let dy = by - cy;
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;
                let in_outer = lx.abs() <= real_hw && ly.abs() <= real_hh;
                let in_inner = lx >= x_left && lx <= x_right && ly >= y_top && ly <= y_bot;
                let idx = (py as usize * w as usize + px as usize) * 3;
                if in_inner {
                    buf[idx] = 40;
                    buf[idx + 1] = 85;
                    buf[idx + 2] = 140;
                } else if in_outer {
                    buf[idx] = 246;
                    buf[idx + 1] = 244;
                    buf[idx + 2] = 238;
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), buf);
        // Simulate frame initially aligned strictly to the shifted inner window with nominal dims.
        let mut frame = DetectedFrame {
            id: "dark_tight".into(),
            label: "Dark Tight".into(),
            format: InstantFormat::Polaroid600,
            center_x_mm: cx + 0.8 * cos_a + 0.7 * sin_a,
            center_y_mm: cy + 0.8 * sin_a - 0.7 * cos_a,
            width_mm: spec.outer_w_mm,
            height_mm: spec.outer_h_mm,
            rotation_deg: 1.8,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };

        let out = rectify_frame(&img, &frame, &RectifyOptions::default()).unwrap();
        let x0 = (out.width as f64 * 0.15) as i32;
        let x1 = (out.width as f64 * 0.85) as i32;
        let y0 = (out.height as f64 * 0.15) as i32;
        let y1 = (out.height as f64 * 0.85) as i32;
        for x in x0..x1 {
            assert!(
                rgb_luma(out.pixel_rgb_f32(x, 0)) > 215.0,
                "dark top sliver at x={x}"
            );
            assert!(
                rgb_luma(out.pixel_rgb_f32(x, out.height as i32 - 1)) > 215.0,
                "dark bottom sliver at x={x}"
            );
        }
        for y in y0..y1 {
            assert!(
                rgb_luma(out.pixel_rgb_f32(0, y)) > 215.0,
                "dark left sliver at y={y}"
            );
            assert!(
                rgb_luma(out.pixel_rgb_f32(out.width as i32 - 1, y)) > 215.0,
                "dark right sliver at y={y}"
            );
        }
        // Also verify direct fit_outer_card_bounds preserves leveled rotation.
        assert!(fit_outer_card_bounds(&img, &mut frame, 3.0));
        assert!((frame.rotation_deg - 1.8).abs() < 0.25);
        assert!(frame.width_mm < spec.outer_w_mm - 1.5);
        assert!(frame.height_mm < spec.outer_h_mm - 1.7);
    }

    #[test]
    fn outer_card_bounds_strip_contact_shadow_rim_on_white_lid() {
        let dpi = 150.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (130.0 * ppm).round() as u32;
        let h = (145.0 * ppm).round() as u32;
        let cx = 65.0;
        let cy = 72.5;
        let spec = InstantFormat::Polaroid600.spec().unwrap();
        let hw = spec.outer_w_mm * 0.5;
        let hh = spec.outer_h_mm * 0.5;
        let x_left = -hw + spec.border_side_mm;
        let x_right = hw - spec.border_side_mm;
        let y_top = -hh + spec.border_top_mm;
        let y_bot = hh - spec.border_bottom_mm;
        let rad = (-1.4f64).to_radians();
        let (sin_a, cos_a) = rad.sin_cos();

        let mut buf = vec![248u8; w as usize * h as usize * 3];
        for py in 0..h {
            let by = (py as f64 + 0.5) / ppm;
            for px in 0..w {
                let bx = (px as f64 + 0.5) / ppm;
                let dx = bx - cx;
                let dy = by - cy;
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;
                let edge_dist = (lx.abs() - hw).max(ly.abs() - hh);
                let in_inner = lx >= x_left && lx <= x_right && ly >= y_top && ly <= y_bot;
                let idx = (py as usize * w as usize + px as usize) * 3;
                if in_inner {
                    buf[idx] = 45;
                    buf[idx + 1] = 110;
                    buf[idx + 2] = 75;
                } else if edge_dist <= -0.3 {
                    buf[idx] = 245;
                    buf[idx + 1] = 243;
                    buf[idx + 2] = 239;
                } else if edge_dist <= 0.0 {
                    // Bevel along physical paper edge.
                    buf[idx] = 210;
                    buf[idx + 1] = 210;
                    buf[idx + 2] = 210;
                } else if edge_dist <= 1.1 {
                    // Contact shadow on white lid outside the card.
                    buf[idx] = 190;
                    buf[idx + 1] = 190;
                    buf[idx + 2] = 190;
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), buf);
        // Shift frame 0.9 mm off-center so nominal cropping would otherwise include the dark
        // contact-shadow rim on two edges.
        let frame = DetectedFrame {
            id: "white_tight".into(),
            label: "White Tight".into(),
            format: InstantFormat::Polaroid600,
            center_x_mm: cx + 0.9,
            center_y_mm: cy - 0.9,
            width_mm: spec.outer_w_mm,
            height_mm: spec.outer_h_mm,
            rotation_deg: -1.4,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        };

        let out = rectify_frame(&img, &frame, &RectifyOptions::default()).unwrap();
        let x0 = (out.width as f64 * 0.15) as i32;
        let x1 = (out.width as f64 * 0.85) as i32;
        let y0 = (out.height as f64 * 0.15) as i32;
        let y1 = (out.height as f64 * 0.85) as i32;
        for x in x0..x1 {
            assert!(
                rgb_luma(out.pixel_rgb_f32(x, 0)) > 230.0,
                "shadow rim at top x={x}"
            );
            assert!(
                rgb_luma(out.pixel_rgb_f32(x, out.height as i32 - 1)) > 230.0,
                "shadow rim at bottom x={x}"
            );
        }
        for y in y0..y1 {
            assert!(
                rgb_luma(out.pixel_rgb_f32(0, y)) > 230.0,
                "shadow rim at left y={y}"
            );
            assert!(
                rgb_luma(out.pixel_rgb_f32(out.width as i32 - 1, y)) > 230.0,
                "shadow rim at right y={y}"
            );
        }
    }
}
