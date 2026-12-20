//! Frame detection and chin-based upright orientation for Polaroid / Instax prints.

use serde::{Deserialize, Serialize};

use crate::formats::{match_inner_candidates_mm, match_outer_mm, FormatSpec, InstantFormat};
use crate::image_buf::ScanImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundMode {
    Auto,
    DarkBacking,
    WhiteLid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectedBackground {
    DarkBacking,
    WhiteLid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectOptions {
    pub background_mode: BackgroundMode,
    pub min_area_mm2: f64,
    pub size_tolerance: f64,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            background_mode: BackgroundMode::Auto,
            min_area_mm2: 1500.0,
            size_tolerance: 0.11,
        }
    }
}

/// Detected instant print frame in flatbed millimeter coordinates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedFrame {
    pub id: String,
    pub label: String,
    pub format: InstantFormat,
    pub center_x_mm: f64,
    pub center_y_mm: f64,
    /// Upright frame width (horizontal when chin is at bottom), in mm.
    pub width_mm: f64,
    /// Upright frame height (vertical when chin is at bottom), in mm.
    pub height_mm: f64,
    /// Clockwise angle (degrees in `(-180, 180]`) of the print on the flatbed relative to upright.
    /// Rotating the print by `-rotation_deg` makes it upright with the thick chin at the bottom.
    pub rotation_deg: f64,
    /// Post-rectification cardinal output rotation in degrees (`0`, `90`, `-90`, or `180`).
    /// Applied losslessly after cropping & leveling so the flatbed crop box stays canonical.
    #[serde(default)]
    pub output_rotation_deg: i16,
    /// Optional trim offset in mm (positive trims inward, negative adds bleed).
    pub trim_mm: f64,
    pub enabled: bool,
    pub confidence: f32,
    pub chin_confidence: f32,
}

impl DetectedFrame {
    /// Four outer corners `[TL, TR, BR, BL]` in flatbed millimeter coordinates.
    pub fn corners_mm(&self) -> [(f64, f64); 4] {
        let hw = self.width_mm * 0.5;
        let hh = self.height_mm * 0.5;
        let rad = self.rotation_deg.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        let local = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
        local.map(|(lx, ly)| {
            (
                self.center_x_mm + lx * cos_a - ly * sin_a,
                self.center_y_mm + lx * sin_a + ly * cos_a,
            )
        })
    }

    /// Transform a print-local point `(lx, ly)` (mm) into flatbed coordinates `(bx, by)`.
    pub fn local_to_bed_mm(&self, lx: f64, ly: f64) -> (f64, f64) {
        let rad = self.rotation_deg.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        (
            self.center_x_mm + lx * cos_a - ly * sin_a,
            self.center_y_mm + lx * sin_a + ly * cos_a,
        )
    }

    /// Axis-aligned bounding box `(x0, y0, x1, y1)` in flatbed millimeters.
    pub fn aabb_mm(&self) -> (f64, f64, f64, f64) {
        let corners = self.corners_mm();
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (x, y) in corners {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        (x0, y0, x1, y1)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectionResult {
    pub background: DetectedBackground,
    pub background_rgb: [f32; 3],
    pub frames: Vec<DetectedFrame>,
}

/// Normalize an angle in degrees to `(-180.0, 180.0]`.
pub fn normalize_angle_deg(mut deg: f64) -> f64 {
    while deg <= -180.0 {
        deg += 360.0;
    }
    while deg > 180.0 {
        deg -= 360.0;
    }
    if deg == -0.0 {
        0.0
    } else {
        deg
    }
}

/// Detect all Polaroid / Instax prints on a prescan image and orient them upright.
pub fn detect_frames(prescan: &ScanImage, opts: &DetectOptions) -> DetectionResult {
    let w = prescan.width as usize;
    let h = prescan.height as usize;
    let (bg_rgb, mad) = estimate_background(prescan);
    let bg_luma = 0.2126 * bg_rgb[0] + 0.7152 * bg_rgb[1] + 0.0722 * bg_rgb[2];

    let background = match opts.background_mode {
        BackgroundMode::DarkBacking => DetectedBackground::DarkBacking,
        BackgroundMode::WhiteLid => DetectedBackground::WhiteLid,
        BackgroundMode::Auto => {
            if bg_luma < 130.0 {
                DetectedBackground::DarkBacking
            } else {
                DetectedBackground::WhiteLid
            }
        }
    };

    let base_thresh = match background {
        DetectedBackground::DarkBacking => (24.0f32).max(5.0 * mad),
        DetectedBackground::WhiteLid => (18.0f32).max(4.5 * mad),
    };

    let mut dist_map = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let p = prescan.pixel_rgb_f32(x as i32, y as i32);
            let dr = p[0] - bg_rgb[0];
            let dg = p[1] - bg_rgb[1];
            let db = p[2] - bg_rgb[2];
            dist_map[row + x] = (dr * dr + dg * dg + db * db).sqrt();
        }
    }

    // Thick instant prints lift a scanner's white foam lid slightly, casting a soft halo
    // (RGB ~231-240, dist ~20-37) that can merge adjacent prints at a single low threshold.
    // Sweep a small threshold ladder so halo-bridged prints separate cleanly at higher levels
    // while keeping low-contrast white-on-white frames detectable at the base level.
    let mut thresholds = vec![base_thresh];
    let extra_levels: &[f32] = match background {
        DetectedBackground::WhiteLid => &[40.0, 58.0, 78.0, 100.0],
        DetectedBackground::DarkBacking => &[48.0],
    };
    for &lvl in extra_levels {
        if lvl > *thresholds.last().unwrap() + 6.0 {
            thresholds.push(lvl);
        }
    }

    let ppm = prescan.px_per_mm();
    // On dark backing close slightly wider to bridge dark photo interiors touching the border edge.
    let close_r = ((1.4 * ppm).round() as i32).clamp(1, 8);
    let open_r = ((0.8 * ppm).round() as i32).clamp(1, 5);
    let px_area_mm2 = 1.0 / (ppm * ppm);

    let mut candidates = Vec::new();
    let bed_w_mm = prescan.width_mm();
    let bed_h_mm = prescan.height_mm();

    for thresh in thresholds {
        let mask: Vec<bool> = dist_map.iter().map(|&d| d > thresh).collect();
        let mask = morph_close(&mask, w, h, close_r);
        let mask = morph_open(&mask, w, h, open_r);
        let components = connected_components(&mask, w, h);

        for comp in components {
            let area_mm2 = comp.count as f64 * px_area_mm2;
            if area_mm2 < opts.min_area_mm2 || area_mm2 > 22000.0 {
                continue;
            }
            if comp.boundary_pts.len() < 8 {
                continue;
            }
            let pts_mm: Vec<(f64, f64)> = comp
                .boundary_pts
                .iter()
                .map(|&(px, py)| prescan.px_to_mm(px as f64 + 0.5, py as f64 + 0.5))
                .collect();
            let hull = convex_hull(&pts_mm);
            if hull.len() < 4 {
                continue;
            }
            let obb = min_area_rect(&hull);
            if obb.width_mm < 25.0 || obb.height_mm < 25.0 {
                continue;
            }
            let rect_area = obb.width_mm * obb.height_mm;
            let fill_ratio = (area_mm2 / rect_area).clamp(0.0, 1.0);

            // First try matching outer frame dimensions directly.
            if let Some(m) = match_outer_mm(obb.width_mm, obb.height_mm, opts.size_tolerance) {
                let base_angle = if m.axes_swapped {
                    obb.angle_deg + 90.0
                } else {
                    obb.angle_deg
                };
                let (best_angle, chin_conf) = orient_by_chin(
                    prescan,
                    obb.center_x_mm,
                    obb.center_y_mm,
                    base_angle,
                    &m.spec,
                );
                let conf = ((1.0 - m.rel_error / (opts.size_tolerance * 1.5))
                    * (0.85 + 0.15 * fill_ratio))
                    .clamp(0.30, 1.0) as f32;
                candidates.push(DetectedFrame {
                    id: String::new(),
                    label: String::new(),
                    format: m.spec.format,
                    center_x_mm: obb.center_x_mm,
                    center_y_mm: obb.center_y_mm,
                    width_mm: m.spec.outer_w_mm,
                    height_mm: m.spec.outer_h_mm,
                    rotation_deg: normalize_angle_deg(best_angle),
                    output_rotation_deg: 0,
                    trim_mm: 0.0,
                    enabled: true,
                    confidence: conf,
                    chin_confidence: chin_conf,
                });
                continue;
            }

            // On WhiteLid (or fallback), the segmented blob may be the inner glossy photo window
            // of a white-bordered instant print. Expand to the outer frame by scoring the 4 directions.
            let inner_matches =
                match_inner_candidates_mm(obb.width_mm, obb.height_mm, opts.size_tolerance);
            if !inner_matches.is_empty() {
                if let Some(expanded) = expand_inner_window_to_frame(
                    prescan,
                    &obb,
                    &inner_matches,
                    bed_w_mm,
                    bed_h_mm,
                    background,
                ) {
                    candidates.push(expanded);
                    continue;
                }
            }

            // Fallback: keep large rectangular blobs as Custom only if strongly rectangular.
            if area_mm2 >= 2600.0 && area_mm2 <= 16000.0 && fill_ratio >= 0.72 {
                candidates.push(DetectedFrame {
                    id: String::new(),
                    label: String::new(),
                    format: InstantFormat::Custom,
                    center_x_mm: obb.center_x_mm,
                    center_y_mm: obb.center_y_mm,
                    width_mm: obb.width_mm,
                    height_mm: obb.height_mm,
                    rotation_deg: normalize_angle_deg(obb.angle_deg),
                    output_rotation_deg: 0,
                    trim_mm: 0.0,
                    enabled: true,
                    confidence: 0.35,
                    chin_confidence: 0.0,
                });
            }
        }
    }

    // Deduplicate overlapping detections (keep higher confidence).
    candidates.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<DetectedFrame> = Vec::new();
    for cand in candidates {
        let overlaps = kept.iter().any(|k| aabb_iou(k.aabb_mm(), cand.aabb_mm()) > 0.40);
        if !overlaps {
            kept.push(cand);
        }
    }

    // Sort in natural reading order (top-to-bottom rows, left-to-right).
    kept.sort_by(|a, b| {
        let row_a = (a.center_y_mm / 60.0).floor() as i32;
        let row_b = (b.center_y_mm / 60.0).floor() as i32;
        row_a.cmp(&row_b).then_with(|| {
            a.center_x_mm
                .partial_cmp(&b.center_x_mm)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });

    for (i, frame) in kept.iter_mut().enumerate() {
        frame.id = format!("frame_{:02}", i + 1);
        frame.label = format!("{} #{}", short_format_label(frame.format), i + 1);
        if frame.format != InstantFormat::Custom {
            crate::rectify::align_frame_to_inner_window(prescan, frame, 4.5, 4.0);
        }
    }

    DetectionResult {
        background,
        background_rgb: bg_rgb,
        frames: kept,
    }
}

fn short_format_label(fmt: InstantFormat) -> &'static str {
    match fmt {
        InstantFormat::Polaroid600 => "Polaroid 600",
        InstantFormat::PolaroidGo => "Polaroid Go",
        InstantFormat::InstaxMini => "Instax Mini",
        InstantFormat::InstaxSquare => "Instax Square",
        InstantFormat::InstaxWide => "Instax Wide",
        InstantFormat::Custom => "Custom",
    }
}

/// Choose between `base_angle_deg` and `base_angle_deg + 180.0` so that the thicker bottom chin
/// sits at `+y` in local coordinates (bottom of upright image).
fn orient_by_chin(
    img: &ScanImage,
    cx: f64,
    cy: f64,
    base_angle_deg: f64,
    spec: &FormatSpec,
) -> (f64, f32) {
    let score_a = chin_orientation_score(img, cx, cy, base_angle_deg, spec);
    let score_b = chin_orientation_score(img, cx, cy, base_angle_deg + 180.0, spec);
    let diff = (score_a - score_b).abs();
    let conf = (diff / 25.0).clamp(0.0, 1.0) as f32;
    if score_b > score_a {
        (base_angle_deg + 180.0, conf)
    } else {
        (base_angle_deg, conf)
    }
}

/// Higher score means `angle_deg` correctly places the thick uniform border chin at `+y` (bottom).
fn chin_orientation_score(
    img: &ScanImage,
    cx: f64,
    cy: f64,
    angle_deg: f64,
    spec: &FormatSpec,
) -> f64 {
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let to_bed = |lx: f64, ly: f64| -> (f64, f64) {
        (cx + lx * cos_a - ly * sin_a, cy + lx * sin_a + ly * cos_a)
    };

    let hw = spec.outer_w_mm * 0.5;
    let hh = spec.outer_h_mm * 0.5;
    let x_min = -hw + spec.border_side_mm + 2.0;
    let x_max = hw - spec.border_side_mm - 2.0;

    // Reference border color sampled along left & right side margins (middle region).
    let side_ref = sample_side_border_median(img, &to_bed, hw, hh, spec.border_side_mm);

    // Strip inside the candidate bottom chin (between border_top+3 and border_bottom-2 from bottom).
    let chin_y0 = hh - spec.border_bottom_mm + 2.0;
    let chin_y1 = hh - spec.border_top_mm - 1.5;
    let chin_stats = sample_strip_stats(img, &to_bed, x_min, x_max, chin_y0, chin_y1);

    // Symmetric strip at the TOP of the print (should be inside the photograph if upright!).
    let top_y0 = -hh + spec.border_top_mm + 1.5;
    let top_y1 = -hh + spec.border_bottom_mm - 2.0;
    let top_stats = sample_strip_stats(img, &to_bed, x_min, x_max, top_y0, top_y1);

    let chin_dist = rgb_dist(chin_stats.mean, side_ref);
    let top_dist = rgb_dist(top_stats.mean, side_ref);

    // Also reward the chin band having lower variance than the top photo band.
    (top_dist - chin_dist) + 0.65 * (top_stats.std - chin_stats.std)
}

fn sample_side_border_median(
    img: &ScanImage,
    to_bed: &dyn Fn(f64, f64) -> (f64, f64),
    hw: f64,
    hh: f64,
    border_side_mm: f64,
) -> [f32; 3] {
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let offset = (border_side_mm * 0.5).max(1.2);
    for side in [-1.0, 1.0] {
        let lx = side * (hw - offset);
        for i in 0..12 {
            let t = i as f64 / 11.0;
            let ly = (-hh * 0.55) + t * (hh * 1.1);
            let (bx, by) = to_bed(lx, ly);
            let (px, py) = img.mm_to_px(bx, by);
            if let Some(rgb) = img.sample_rgb_f32_bilinear(px, py) {
                rs.push(rgb[0]);
                gs.push(rgb[1]);
                bs.push(rgb[2]);
            }
        }
    }
    if rs.is_empty() {
        return [240.0, 240.0, 240.0];
    }
    [median_f32(&mut rs), median_f32(&mut gs), median_f32(&mut bs)]
}

struct StripStats {
    mean: [f32; 3],
    std: f64,
}

fn sample_strip_stats(
    img: &ScanImage,
    to_bed: &dyn Fn(f64, f64) -> (f64, f64),
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
) -> StripStats {
    let mut samples = Vec::new();
    let nx = 14;
    let ny = 4;
    for iy in 0..ny {
        let ty = if ny > 1 { iy as f64 / (ny - 1) as f64 } else { 0.5 };
        let ly = y0 + ty * (y1 - y0);
        for ix in 0..nx {
            let tx = if nx > 1 { ix as f64 / (nx - 1) as f64 } else { 0.5 };
            let lx = x0 + tx * (x1 - x0);
            let (bx, by) = to_bed(lx, ly);
            let (px, py) = img.mm_to_px(bx, by);
            if let Some(rgb) = img.sample_rgb_f32_bilinear(px, py) {
                samples.push(rgb);
            }
        }
    }
    if samples.is_empty() {
        return StripStats {
            mean: [128.0, 128.0, 128.0],
            std: 0.0,
        };
    }
    let n = samples.len() as f64;
    let mut sum = [0.0f64; 3];
    for s in &samples {
        sum[0] += s[0] as f64;
        sum[1] += s[1] as f64;
        sum[2] += s[2] as f64;
    }
    let mean = [
        (sum[0] / n) as f32,
        (sum[1] / n) as f32,
        (sum[2] / n) as f32,
    ];
    let mut var = 0.0f64;
    for s in &samples {
        let dr = (s[0] - mean[0]) as f64;
        let dg = (s[1] - mean[1]) as f64;
        let db = (s[2] - mean[2]) as f64;
        var += dr * dr + dg * dg + db * db;
    }
    StripStats {
        mean,
        std: (var / n).sqrt(),
    }
}

/// Expand a detected inner photograph window (common on white flatbed lids with white-bordered
/// prints) to the full outer instant print frame by scoring the 4 candidate chin directions.
fn expand_inner_window_to_frame(
    img: &ScanImage,
    obb: &MinAreaRect,
    inner_matches: &[crate::formats::FormatMatch],
    bed_w_mm: f64,
    bed_h_mm: f64,
    background: DetectedBackground,
) -> Option<DetectedFrame> {
    let mut best: Option<(f64, DetectedFrame)> = None;

    for m in inner_matches {
        let spec = m.spec;
        let base_angle = if m.axes_swapped {
            obb.angle_deg + 90.0
        } else {
            obb.angle_deg
        };

        // For square inner windows, all 4 directions are valid; for rectangular inner windows,
        // only the 2 opposite directions along the canonical axis are valid.
        let offsets: &[f64] = if (spec.inner_w_mm - spec.inner_h_mm).abs() < 2.0 {
            &[0.0, 90.0, 180.0, 270.0]
        } else {
            &[0.0, 180.0]
        };

        for &delta in offsets {
            let angle = base_angle + delta;
            let rad = angle.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();

            // Offset from inner photo center to outer frame center (in local coords).
            // Since bottom border > top border, the outer frame center shifts DOWN (+y) by (bottom - top) / 2.
            let shift_y = (spec.border_bottom_mm - spec.border_top_mm) * 0.5;
            let cx = obb.center_x_mm - shift_y * sin_a;
            let cy = obb.center_y_mm + shift_y * cos_a;

            let frame = DetectedFrame {
                id: String::new(),
                label: String::new(),
                format: spec.format,
                center_x_mm: cx,
                center_y_mm: cy,
                width_mm: spec.outer_w_mm,
                height_mm: spec.outer_h_mm,
                rotation_deg: normalize_angle_deg(angle),
                output_rotation_deg: 0,
                trim_mm: 0.0,
                enabled: true,
                confidence: 0.8,
                chin_confidence: 0.5,
            };

            let (x0, y0, x1, y1) = frame.aabb_mm();
            if x0 < -1.5 || y0 < -1.5 || x1 > bed_w_mm + 1.5 || y1 > bed_h_mm + 1.5 {
                continue;
            }

            // Score how strongly the outer frame edges exhibit a paper-edge bevel/shadow,
            // and how uniformly the chin region matches the top/side paper margins.
            let edge_score = outer_edge_contrast_score(img, &frame);
            let chin_uniformity = chin_border_consistency_score(img, &frame, &spec);
            let inner_fit_bonus = (1.0 - (m.rel_error / 0.12)).clamp(0.0, 1.0) * 18.0;
            let bg_weight = match background {
                DetectedBackground::WhiteLid => 2.0,
                DetectedBackground::DarkBacking => 1.0,
            };
            let total = bg_weight * edge_score + 0.8 * chin_uniformity + inner_fit_bonus;

            if best.as_ref().map_or(true, |(s, _)| total > *s) {
                let mut f = frame;
                f.confidence = ((0.65 + (total / 120.0)).clamp(0.40, 0.90)) as f32;
                f.chin_confidence = ((chin_uniformity + edge_score) / 40.0).clamp(0.2, 1.0) as f32;
                best = Some((total, f));
            }
        }
    }

    best.map(|(_, f)| f)
}

fn outer_edge_contrast_score(img: &ScanImage, frame: &DetectedFrame) -> f64 {
    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;
    let mut sum = 0.0f64;
    let mut count = 0u32;
    let step_mm = 0.9;

    // Sample across all 4 outer edges: compare pixel 0.4 mm inside edge vs 1.4 mm outside edge.
    let sides = [
        // (start_local, end_local, outward_normal)
        ((-hw + 4.0, -hh), (hw - 4.0, -hh), (0.0, -1.0)),
        ((hw, -hh + 4.0), (hw, hh - 4.0), (1.0, 0.0)),
        ((hw - 4.0, hh), (-hw + 4.0, hh), (0.0, 1.0)),
        ((-hw, hh - 4.0), (-hw, -hh + 4.0), (-1.0, 0.0)),
    ];

    for (s0, s1, n) in sides {
        for i in 0..16 {
            let t = i as f64 / 15.0;
            let lx = s0.0 + t * (s1.0 - s0.0);
            let ly = s0.1 + t * (s1.1 - s0.1);
            let (ix, iy) = frame.local_to_bed_mm(lx - n.0 * step_mm, ly - n.1 * step_mm);
            let (ox, oy) = frame.local_to_bed_mm(lx + n.0 * (step_mm * 1.1), ly + n.1 * (step_mm * 1.1));
            let (ipx, ipy) = img.mm_to_px(ix, iy);
            let (opx, opy) = img.mm_to_px(ox, oy);
            if let (Some(a), Some(b)) = (
                img.sample_rgb_f32_bilinear(ipx, ipy),
                img.sample_rgb_f32_bilinear(opx, opy),
            ) {
                sum += rgb_dist(a, b);
                count += 1;
            }
        }
    }
    if count > 0 {
        sum / count as f64
    } else {
        0.0
    }
}

fn chin_border_consistency_score(img: &ScanImage, frame: &DetectedFrame, spec: &FormatSpec) -> f64 {
    let hw = frame.width_mm * 0.5;
    let hh = frame.height_mm * 0.5;
    let rad = frame.rotation_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let to_bed = |lx: f64, ly: f64| -> (f64, f64) {
        (
            frame.center_x_mm + lx * cos_a - ly * sin_a,
            frame.center_y_mm + lx * sin_a + ly * cos_a,
        )
    };
    let side_ref = sample_side_border_median(img, &to_bed, hw, hh, spec.border_side_mm);
    let chin = sample_strip_stats(
        img,
        &to_bed,
        -hw + spec.border_side_mm + 2.0,
        hw - spec.border_side_mm - 2.0,
        hh - spec.border_bottom_mm + 2.0,
        hh - 2.0,
    );
    // Low distance to side border and low std dev inside the chin.
    (40.0 - rgb_dist(chin.mean, side_ref)).clamp(-40.0, 40.0) - chin.std * 0.9
}

/// Estimate background median RGB and mean absolute deviation (MAD) from outer border strips.
fn estimate_background(img: &ScanImage) -> ([f32; 3], f32) {
    let w = img.width as i32;
    let h = img.height as i32;
    let margin_x = (w / 40).clamp(3, 24);
    let margin_y = (h / 40).clamp(3, 24);
    let step = ((w.min(h)) / 120).max(1);

    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

    for y in (0..h).step_by(step as usize) {
        for x in (0..w).step_by(step as usize) {
            if x < margin_x || x >= w - margin_x || y < margin_y || y >= h - margin_y {
                let p = img.pixel_rgb_f32(x, y);
                rs.push(p[0]);
                gs.push(p[1]);
                bs.push(p[2]);
            }
        }
    }
    if rs.is_empty() {
        return ([24.0, 24.0, 24.0], 4.0);
    }
    let mut rc = rs.clone();
    let mut gc = gs.clone();
    let mut bc = bs.clone();
    let med = [median_f32(&mut rc), median_f32(&mut gc), median_f32(&mut bc)];

    let mut dists: Vec<f32> = rs
        .iter()
        .zip(gs.iter())
        .zip(bs.iter())
        .map(|((&r, &g), &b)| {
            let dr = r - med[0];
            let dg = g - med[1];
            let db = b - med[2];
            (dr * dr + dg * dg + db * db).sqrt()
        })
        .collect();
    let mad = median_f32(&mut dists).max(1.5);
    (med, mad)
}

fn median_f32(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let mid = vals.len() / 2;
    let (_, &mut m, _) =
        vals.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    m
}

fn rgb_dist(a: [f32; 3], b: [f32; 3]) -> f64 {
    let dr = (a[0] - b[0]) as f64;
    let dg = (a[1] - b[1]) as f64;
    let db = (a[2] - b[2]) as f64;
    (dr * dr + dg * dg + db * db).sqrt()
}

fn aabb_iou(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let ix0 = a.0.max(b.0);
    let iy0 = a.1.max(b.1);
    let ix1 = a.2.min(b.2);
    let iy1 = a.3.min(b.3);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let inter = (ix1 - ix0) * (iy1 - iy0);
    let area_a = (a.2 - a.0).max(0.0) * (a.3 - a.1).max(0.0);
    let area_b = (b.2 - b.0).max(0.0) * (b.3 - b.1).max(0.0);
    let union = area_a + area_b - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Fast separable box dilation/erosion morphological helpers.
fn morph_dilate(src: &[bool], w: usize, h: usize, r: i32) -> Vec<bool> {
    let mut tmp = vec![false; w * h];
    for y in 0..h {
        let row = y * w;
        let mut count = 0i32;
        for x in 0..=r.min(w as i32 - 1) {
            if src[row + x as usize] {
                count += 1;
            }
        }
        for x in 0..w as i32 {
            tmp[row + x as usize] = count > 0;
            let rem = x - r;
            if rem >= 0 && src[row + rem as usize] {
                count -= 1;
            }
            let add = x + r + 1;
            if add < w as i32 && src[row + add as usize] {
                count += 1;
            }
        }
    }
    let mut dst = vec![false; w * h];
    for x in 0..w {
        let mut count = 0i32;
        for y in 0..=r.min(h as i32 - 1) {
            if tmp[y as usize * w + x] {
                count += 1;
            }
        }
        for y in 0..h as i32 {
            dst[y as usize * w + x] = count > 0;
            let rem = y - r;
            if rem >= 0 && tmp[rem as usize * w + x] {
                count -= 1;
            }
            let add = y + r + 1;
            if add < h as i32 && tmp[add as usize * w + x] {
                count += 1;
            }
        }
    }
    dst
}

fn morph_erode(src: &[bool], w: usize, h: usize, r: i32) -> Vec<bool> {
    let inv: Vec<bool> = src.iter().map(|&v| !v).collect();
    morph_dilate(&inv, w, h, r).into_iter().map(|v| !v).collect()
}

fn morph_close(src: &[bool], w: usize, h: usize, r: i32) -> Vec<bool> {
    let d = morph_dilate(src, w, h, r);
    morph_erode(&d, w, h, r)
}

fn morph_open(src: &[bool], w: usize, h: usize, r: i32) -> Vec<bool> {
    let e = morph_erode(src, w, h, r);
    morph_dilate(&e, w, h, r)
}

struct Component {
    count: usize,
    boundary_pts: Vec<(usize, usize)>,
}

/// 4-connected BFS component labeling collecting boundary pixels for convex hull fitting.
fn connected_components(mask: &[bool], w: usize, h: usize) -> Vec<Component> {
    let mut visited = vec![false; w * h];
    let mut comps = Vec::new();
    let mut stack = Vec::new();

    for sy in 0..h {
        for sx in 0..w {
            let start = sy * w + sx;
            if !mask[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            stack.push((sx, sy));
            let mut count = 0usize;
            let mut boundary_pts = Vec::new();

            while let Some((x, y)) = stack.pop() {
                count += 1;
                let mut is_boundary = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
                let neighbors = [
                    (x.wrapping_sub(1), y, x > 0),
                    (x + 1, y, x + 1 < w),
                    (x, y.wrapping_sub(1), y > 0),
                    (x, y + 1, y + 1 < h),
                ];
                for (nx, ny, valid) in neighbors {
                    if valid {
                        let nidx = ny * w + nx;
                        if !mask[nidx] {
                            is_boundary = true;
                        } else if !visited[nidx] {
                            visited[nidx] = true;
                            stack.push((nx, ny));
                        }
                    }
                }
                if is_boundary {
                    boundary_pts.push((x, y));
                }
            }
            comps.push(Component {
                count,
                boundary_pts,
            });
        }
    }
    comps
}

/// Monotone chain convex hull (CCW).
fn convex_hull(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut pts = points.to_vec();
    pts.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }

    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };

    let mut lower = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

struct MinAreaRect {
    center_x_mm: f64,
    center_y_mm: f64,
    width_mm: f64,
    height_mm: f64,
    angle_deg: f64,
}

/// Minimum-area bounding rectangle by testing every edge orientation of the convex hull.
fn min_area_rect(hull: &[(f64, f64)]) -> MinAreaRect {
    let mut best_area = f64::INFINITY;
    let mut best = MinAreaRect {
        center_x_mm: 0.0,
        center_y_mm: 0.0,
        width_mm: 0.0,
        height_mm: 0.0,
        angle_deg: 0.0,
    };

    let n = hull.len();
    for i in 0..n {
        let p0 = hull[i];
        let p1 = hull[(i + 1) % n];
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-6 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        let vx = -uy;
        let vy = ux;

        let mut min_u = f64::INFINITY;
        let mut max_u = f64::NEG_INFINITY;
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for &(x, y) in hull {
            let u = x * ux + y * uy;
            let v = x * vx + y * vy;
            min_u = min_u.min(u);
            max_u = max_u.max(u);
            min_v = min_v.min(v);
            max_v = max_v.max(v);
        }
        let rw = max_u - min_u;
        let rh = max_v - min_v;
        let area = rw * rh;
        if area < best_area {
            best_area = area;
            let cu = 0.5 * (min_u + max_u);
            let cv = 0.5 * (min_v + max_v);
            best = MinAreaRect {
                center_x_mm: cu * ux + cv * vx,
                center_y_mm: cu * uy + cv * vy,
                width_mm: rw,
                height_mm: rh,
                angle_deg: uy.atan2(ux).to_degrees(),
            };
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_buf::MM_PER_INCH;

    #[test]
    fn detects_two_polaroids_bridged_by_white_lid_shadow_halo() {
        let dpi = 50.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (215.9 * ppm).round() as u32;
        let h = (297.2 * ppm).round() as u32;
        let mut data = vec![0u8; (w * h * 3) as usize];

        // Fill white foam lid (252, 253, 253).
        for px in data.chunks_exact_mut(3) {
            px[0] = 252;
            px[1] = 253;
            px[2] = 253;
        }

        let draw_print = |buf: &mut [u8], cx_mm: f64, cy_mm: f64, angle_deg: f64| {
            let spec = InstantFormat::Polaroid600.spec().unwrap();
            let hw = spec.outer_w_mm * 0.5;
            let hh = spec.outer_h_mm * 0.5;
            let inner_y0 = -hh + spec.border_top_mm;
            let inner_y1 = hh - spec.border_bottom_mm;
            let inner_hw = spec.inner_w_mm * 0.5;
            let rad = angle_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();

            for y in 0..h {
                for x in 0..w {
                    let bx = (x as f64 + 0.5) / ppm;
                    let by = (y as f64 + 0.5) / ppm;
                    let dx = bx - cx_mm;
                    let dy = by - cy_mm;
                    let lx = dx * cos_a + dy * sin_a;
                    let ly = -dx * sin_a + dy * cos_a;
                    let idx = (y * w + x) as usize * 3;
                    if lx.abs() <= hw && ly.abs() <= hh {
                        if lx.abs() <= inner_hw && ly >= inner_y0 && ly <= inner_y1 {
                            buf[idx] = 60;
                            buf[idx + 1] = 30;
                            buf[idx + 2] = 35;
                        } else {
                            buf[idx] = 182;
                            buf[idx + 1] = 193;
                            buf[idx + 2] = 186;
                        }
                    } else if lx.abs() <= hw + 14.0 && ly.abs() <= hh + 14.0 {
                        // Soft lid-lift shadow halo bridging adjacent prints.
                        buf[idx] = 235;
                        buf[idx + 1] = 235;
                        buf[idx + 2] = 235;
                    }
                }
            }
        };

        // Two upside-down Polaroid 600 prints whose shadow halos overlap in the middle.
        draw_print(&mut data, 55.0, 62.0, 180.0);
        draw_print(&mut data, 138.0, 165.0, 155.0);

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), data);
        let res = detect_frames(&img, &DetectOptions::default());
        assert_eq!(res.background, DetectedBackground::WhiteLid);
        assert_eq!(res.frames.len(), 2, "frames: {:?}", res.frames);
        for f in &res.frames {
            assert_eq!(f.format, InstantFormat::Polaroid600);
        }
        assert!(
            (normalize_angle_deg(res.frames[0].rotation_deg - 180.0)).abs() < 4.0,
            "frame 0 rotation={}",
            res.frames[0].rotation_deg
        );
        assert!(
            (normalize_angle_deg(res.frames[1].rotation_deg - 155.0)).abs() < 4.0,
            "frame 1 rotation={}",
            res.frames[1].rotation_deg
        );
    }
}
