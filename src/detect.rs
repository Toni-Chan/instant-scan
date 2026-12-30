//! Frame detection and chin-based upright orientation for Polaroid / Instax prints.

use serde::{Deserialize, Serialize};

use crate::formats::{
    match_inner_candidates_mm, match_outer_candidates_mm, FormatSpec, InstantFormat,
};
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
        DetectedBackground::WhiteLid => &[28.0, 40.0, 55.0, 75.0, 98.0],
        DetectedBackground::DarkBacking => &[48.0],
    };
    for &lvl in extra_levels {
        if lvl > *thresholds.last().unwrap() + 5.0 {
            thresholds.push(lvl);
        }
    }

    let ppm = prescan.px_per_mm();
    // Keep WhiteLid close radius tighter so nearby prints don't bridge into one halo blob.
    let close_r = match background {
        DetectedBackground::WhiteLid => ((0.9 * ppm).round() as i32).clamp(1, 5),
        DetectedBackground::DarkBacking => ((1.4 * ppm).round() as i32).clamp(1, 8),
    };
    let open_r = ((0.8 * ppm).round() as i32).clamp(1, 5);
    let px_area_mm2 = 1.0 / (ppm * ppm);

    let mut candidates: Vec<(f64, DetectedFrame)> = Vec::new();
    let bed_w_mm = prescan.width_mm();
    let bed_h_mm = prescan.height_mm();

    for thresh in thresholds {
        let mask: Vec<bool> = dist_map.iter().map(|&d| d > thresh).collect();
        let mask = morph_close(&mask, w, h, close_r);
        let mask = morph_open(&mask, w, h, open_r);
        let components = connected_components(&mask, w, h);

        let mut work_queue: Vec<Component> = Vec::with_capacity(components.len());
        for comp in components {
            let area_mm2 = comp.count as f64 * px_area_mm2;
            if area_mm2 < opts.min_area_mm2 || area_mm2 > 55000.0 {
                continue;
            }
            if comp.boundary_pts.len() < 8 {
                continue;
            }
            let obb_check = {
                let pts_mm: Vec<(f64, f64)> = comp
                    .boundary_pts
                    .iter()
                    .map(|&(px, py)| prescan.px_to_mm(px as f64 + 0.5, py as f64 + 0.5))
                    .collect();
                let hull = convex_hull(&pts_mm);
                if hull.len() >= 4 {
                    Some(min_area_rect(&hull))
                } else {
                    None
                }
            };
            let fill_ratio = obb_check
                .as_ref()
                .map(|o| (area_mm2 / (o.width_mm * o.height_mm).max(1.0)).clamp(0.0, 1.0))
                .unwrap_or(1.0);

            if area_mm2 > 11500.0 || (area_mm2 > 5000.0 && fill_ratio < 0.72) {
                let sub = split_bridged_component(&comp, w, h, ppm);
                if sub.len() >= 2 {
                    work_queue.extend(sub);
                    continue;
                }
            }
            work_queue.push(comp);
        }

        for comp in work_queue {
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
            let mut comp_x0 = f64::INFINITY;
            let mut comp_y0 = f64::INFINITY;
            let mut comp_x1 = f64::NEG_INFINITY;
            let mut comp_y1 = f64::NEG_INFINITY;
            for &(mx, my) in &pts_mm {
                comp_x0 = comp_x0.min(mx);
                comp_y0 = comp_y0.min(my);
                comp_x1 = comp_x1.max(mx);
                comp_y1 = comp_y1.max(my);
            }
            let comp_aabb = (comp_x0, comp_y0, comp_x1, comp_y1);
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

            let mut best_cand: Option<(f64, DetectedFrame)> = None;

            // Evaluate ALL matching outer format candidates jointly using outer paper edges,
            // border/chin uniformity, and inner developed photo window edges.
            // Physical instant film cards are rectangular (fill_ratio >= 0.88); penalize circular
            // inner-window blobs (fill_ratio ≈ π/4 ≈ 0.785) so a round Polaroid inner window never
            // masquerades as an Instax Square outer card.
            let non_rect_outer_pen = if fill_ratio < 0.86 {
                (0.86 - fill_ratio) * 260.0
            } else {
                0.0
            };
            let outer_matches =
                match_outer_candidates_mm(obb.width_mm, obb.height_mm, opts.size_tolerance);
            for m in outer_matches {
                let base_angle = if m.axes_swapped {
                    obb.angle_deg + 90.0
                } else {
                    obb.angle_deg
                };
                for delta in [0.0, 180.0] {
                    let rot = normalize_angle_deg(base_angle + delta);
                    let rad = rot.to_radians();
                    let (sin_a, cos_a) = rad.sin_cos();
                    let exp_rx =
                        0.5 * (m.spec.outer_w_mm * cos_a.abs() + m.spec.outer_h_mm * sin_a.abs());
                    let exp_ry =
                        0.5 * (m.spec.outer_w_mm * sin_a.abs() + m.spec.outer_h_mm * cos_a.abs());
                    let (cx, cy) = unclip_center_at_bed_edges(
                        obb.center_x_mm,
                        obb.center_y_mm,
                        comp_aabb,
                        exp_rx,
                        exp_ry,
                        bed_w_mm,
                        bed_h_mm,
                    );
                    let cand_frame = DetectedFrame {
                        id: String::new(),
                        label: String::new(),
                        format: m.spec.format,
                        center_x_mm: cx,
                        center_y_mm: cy,
                        width_mm: m.spec.outer_w_mm,
                        height_mm: m.spec.outer_h_mm,
                        rotation_deg: rot,
                        output_rotation_deg: 0,
                        trim_mm: 0.0,
                        enabled: true,
                        confidence: 0.8,
                        chin_confidence: 0.5,
                    };
                    let (mut score, chin_conf) =
                        score_format_hypothesis(prescan, &cand_frame, &m.spec, bg_rgb, background);
                    let fit_bonus = (1.0 - m.rel_error / (opts.size_tolerance * 1.5)).clamp(0.0, 1.0) * 28.0;
                    score += fit_bonus + fill_ratio * 10.0 - non_rect_outer_pen;

                    if best_cand.as_ref().map_or(true, |(s, _)| score > *s) {
                        let mut f = cand_frame;
                        f.confidence = ((0.55 + score / 200.0).clamp(0.35, 1.0)) as f32;
                        f.chin_confidence = chin_conf;
                        best_cand = Some((score, f));
                    }
                }
            }

            if let Some((score, f)) = best_cand.as_ref() {
                let _ = (score, f);
            }

            // On WhiteLid (or fallback), the segmented blob may be the inner glossy photo window
            // of a white-bordered instant print (e.g. a 79x79 Polaroid 600 inner photo looks like
            // a 72x86 Instax Square outer frame!). Compete the best inner-window expansion against
            // any outer candidate using the joint outer + chin + inner scorer.
            let mut inner_matches =
                match_inner_candidates_mm(obb.width_mm, obb.height_mm, opts.size_tolerance);
            let touches_bed_edge = comp_x0 <= 1.5
                || comp_y0 <= 1.5
                || comp_x1 >= bed_w_mm - 1.5
                || comp_y1 >= bed_h_mm - 1.5;
            if touches_bed_edge {
                let max_span = obb.width_mm.max(obb.height_mm);
                for extra in match_inner_candidates_mm(max_span, max_span, opts.size_tolerance) {
                    if let Some(existing) = inner_matches
                        .iter_mut()
                        .find(|em| em.spec.format == extra.spec.format)
                    {
                        if extra.rel_error < existing.rel_error {
                            *existing = extra;
                        }
                    } else {
                        inner_matches.push(extra);
                    }
                }
            }
            if !inner_matches.is_empty() {
                if let Some((score, expanded)) = expand_inner_window_to_frame(
                    prescan,
                    &obb,
                    comp_aabb,
                    fill_ratio,
                    &inner_matches,
                    bed_w_mm,
                    bed_h_mm,
                    bg_rgb,
                    background,
                ) {
                    if best_cand.as_ref().map_or(true, |(s, _)| score > *s) {
                        best_cand = Some((score, expanded));
                    }
                }
            }

            if let Some((score, f)) = best_cand {
                candidates.push((score, f));
                continue;
            }

            // Fallback: keep large rectangular blobs as Custom only if strongly rectangular.
            if area_mm2 >= 2600.0 && area_mm2 <= 16000.0 && fill_ratio >= 0.72 {
                candidates.push((
                    -100.0,
                    DetectedFrame {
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
                    },
                ));
            }
        }
    }

    // Deduplicate overlapping detections (prefer standard formats, then higher joint score).
    candidates.sort_by(|(sa, fa), (sb, fb)| {
        let std_a = fa.format != InstantFormat::Custom;
        let std_b = fb.format != InstantFormat::Custom;
        std_b
            .cmp(&std_a)
            .then_with(|| sb.partial_cmp(sa).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut kept: Vec<DetectedFrame> = Vec::new();
    for (_, cand) in candidates {
        let overlaps = kept.iter().any(|k| aabb_iou(k.aabb_mm(), cand.aabb_mm()) > 0.35);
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
            if !crate::rectify::align_frame_to_inner_window(prescan, frame, 4.5, 4.0) {
                crate::rectify::align_frame_to_outer_edges(prescan, frame, 3.5, 4.5);
            }
            crate::rectify::fit_outer_card_bounds(prescan, frame, 3.0);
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

/// Refit an existing frame's pose, orientation, and dimensions when the user manually switches
/// its instant print format (e.g. from misidentified `Polaroid 600` to `Instax Wide`).
pub fn refit_frame_for_format(
    prescan: &ScanImage,
    frame: &mut DetectedFrame,
    new_format: InstantFormat,
) {
    frame.format = new_format;
    let Some(spec) = new_format.spec() else {
        return;
    };
    let (bg_rgb, _) = estimate_background(prescan);
    let bg_luma = 0.2126 * bg_rgb[0] + 0.7152 * bg_rgb[1] + 0.0722 * bg_rgb[2];
    let background = if bg_luma < 130.0 {
        DetectedBackground::DarkBacking
    } else {
        DetectedBackground::WhiteLid
    };

    let orig_cx = frame.center_x_mm;
    let orig_cy = frame.center_y_mm;
    let orig_rot = frame.rotation_deg;
    let shift_candidates: &[f64] = &[0.0, (spec.border_bottom_mm - spec.border_top_mm) * 0.5, -(spec.border_bottom_mm - spec.border_top_mm) * 0.5];

    let mut best: Option<(f64, DetectedFrame)> = None;
    for delta in [0.0, 90.0, 180.0, -90.0] {
        let angle = normalize_angle_deg(orig_rot + delta);
        let rad = angle.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        for &sy in shift_candidates {
            let mut cand = frame.clone();
            cand.format = new_format;
            cand.width_mm = spec.outer_w_mm;
            cand.height_mm = spec.outer_h_mm;
            cand.rotation_deg = angle;
            cand.center_x_mm = orig_cx - sy * sin_a;
            cand.center_y_mm = orig_cy + sy * cos_a;
            let (score, chin_conf) =
                score_format_hypothesis(prescan, &cand, &spec, bg_rgb, background);
            if best.as_ref().map_or(true, |(s, _)| score > *s) {
                cand.chin_confidence = chin_conf;
                best = Some((score, cand));
            }
        }
    }

    if let Some((_, mut winner)) = best {
        if !crate::rectify::align_frame_to_inner_window(prescan, &mut winner, 4.5, 4.5) {
            crate::rectify::align_frame_to_outer_edges(prescan, &mut winner, 3.5, 4.5);
        }
        crate::rectify::fit_outer_card_bounds(prescan, &mut winner, 3.0);
        *frame = winner;
    } else {
        frame.width_mm = spec.outer_w_mm;
        frame.height_mm = spec.outer_h_mm;
        if !crate::rectify::align_frame_to_inner_window(prescan, frame, 4.5, 4.5) {
            crate::rectify::align_frame_to_outer_edges(prescan, frame, 3.5, 4.5);
        }
        crate::rectify::fit_outer_card_bounds(prescan, frame, 3.0);
    }
}

/// Choose between `base_angle_deg` and `base_angle_deg + 180.0` so that the thicker bottom chin
/// sits at `+y` in local coordinates (bottom of upright image).
#[allow(dead_code)]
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

/// Neighbor-safe joint hypothesis score combining:
/// 1) Border & chin uniformity (penalizes neighboring dark photo bleed into borders),
/// 2) Background-aware outer paper edge contrast (rewards `inside ≈ border` AND `outside ≈ bg`),
/// 3) Inner developed photo window edge transitions (`border -> photo`).
fn score_format_hypothesis(
    img: &ScanImage,
    frame: &DetectedFrame,
    spec: &FormatSpec,
    bg_rgb: [f32; 3],
    background: DetectedBackground,
) -> (f64, f32) {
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
    let x_min = -hw + spec.border_side_mm + 2.0;
    let x_max = hw - spec.border_side_mm - 2.0;
    let chin_y0 = hh - spec.border_bottom_mm + 2.0;
    let chin_y1 = hh - spec.border_top_mm - 1.5;
    let chin_stats = sample_strip_stats(img, &to_bed, x_min, x_max, chin_y0, chin_y1);

    let top_y0 = -hh + spec.border_top_mm + 1.5;
    let top_y1 = -hh + spec.border_bottom_mm - 2.0;
    let top_stats = sample_strip_stats(img, &to_bed, x_min, x_max, top_y0, top_y1);

    let chin_dist = rgb_dist(chin_stats.mean, side_ref);
    let top_dist = rgb_dist(top_stats.mean, side_ref);
    let top_photo_signal = top_dist.min(55.0);
    let top_std_signal = top_stats.std.min(35.0);
    let chin_orient = (top_photo_signal - chin_dist) + 0.55 * (top_std_signal - chin_stats.std);
    let chin_uniform = (40.0 - chin_dist).clamp(-40.0, 40.0) - chin_stats.std * 0.85;
    let chin_conf = (chin_orient.abs() / 28.0).clamp(0.0, 1.0) as f32;

    // Background-aware outer edge score: rewards inside ≈ side_ref AND outside ≈ bg_rgb.
    // On WhiteLid, strongly penalizes expanding into a neighbor print's dark photo.
    let outer_sides = [
        ((-hw + 4.0, -hh), (hw - 4.0, -hh), (0.0, -1.0)),
        ((hw, -hh + 4.0), (hw, hh - 4.0), (1.0, 0.0)),
        ((hw - 4.0, hh), (-hw + 4.0, hh), (0.0, 1.0)),
        ((-hw, hh - 4.0), (-hw, -hh + 4.0), (-1.0, 0.0)),
    ];
    let mut outer_sum = 0.0f64;
    let mut outer_n = 0u32;
    let bg_luma = 0.2126 * bg_rgb[0] + 0.7152 * bg_rgb[1] + 0.0722 * bg_rgb[2];
    for (s0, s1, n) in outer_sides {
        for i in 0..14 {
            let t = i as f64 / 13.0;
            let lx = s0.0 + t * (s1.0 - s0.0);
            let ly = s0.1 + t * (s1.1 - s0.1);
            let (ix, iy) = frame.local_to_bed_mm(lx - n.0 * 1.5, ly - n.1 * 1.5);
            let (ox, oy) = frame.local_to_bed_mm(lx + n.0 * 1.8, ly + n.1 * 1.8);
            let (ipx, ipy) = img.mm_to_px(ix, iy);
            let (opx, opy) = img.mm_to_px(ox, oy);
            if let (Some(p_in), Some(p_out)) = (
                img.sample_rgb_f32_bilinear(ipx, ipy),
                img.sample_rgb_f32_bilinear(opx, opy),
            ) {
                let d_in_border = rgb_dist(p_in, side_ref);
                let d_out_bg = rgb_dist(p_out, bg_rgb);
                let in_ok = (36.0 - d_in_border).clamp(-36.0, 36.0);
                let out_ok = (36.0 - d_out_bg).clamp(-40.0, 36.0);
                let step_bonus = rgb_dist(p_in, p_out).min(45.0);
                let in_luma = (0.2126 * p_in[0] + 0.7152 * p_in[1] + 0.0722 * p_in[2]) as f64;
                let out_luma = 0.2126 * p_out[0] + 0.7152 * p_out[1] + 0.0722 * p_out[2];
                let neighbor_pen = if background == DetectedBackground::WhiteLid
                    && out_luma < bg_luma - 55.0
                {
                    -45.0
                } else {
                    0.0
                };
                let step_term = if neighbor_pen == 0.0 {
                    0.35 * step_bonus
                } else {
                    0.0
                };
                let mut min_edge_luma = f64::INFINITY;
                for d in [-0.45, 0.0, 0.45, 0.95] {
                    let (ex, ey) = frame.local_to_bed_mm(lx + n.0 * d, ly + n.1 * d);
                    let (epx, epy) = img.mm_to_px(ex, ey);
                    if let Some(pe) = img.sample_rgb_f32_bilinear(epx, epy) {
                        let el = (0.2126 * pe[0] + 0.7152 * pe[1] + 0.0722 * pe[2]) as f64;
                        if el < min_edge_luma {
                            min_edge_luma = el;
                        }
                    }
                }
                let bevel_dip = if neighbor_pen == 0.0
                    && background == DetectedBackground::WhiteLid
                    && min_edge_luma.is_finite()
                {
                    let ref_luma = in_luma.min(out_luma as f64);
                    (ref_luma - min_edge_luma).clamp(0.0, 42.0)
                } else {
                    0.0
                };
                outer_sum += 0.50 * in_ok + 0.65 * out_ok + step_term + 1.45 * bevel_dip + neighbor_pen;
                outer_n += 1;
            }
        }
    }
    let outer_score = if outer_n > 0 {
        outer_sum / outer_n as f64
    } else {
        0.0
    };

    // Inner developed photo window edge transitions: rewards border side ≈ side_ref AND
    // photo side differing from side_ref along all 4 inner window edges.
    let xl = -hw + spec.border_side_mm;
    let xr = hw - spec.border_side_mm;
    let yt = -hh + spec.border_top_mm;
    let yb = hh - spec.border_bottom_mm;
    let mx = (spec.inner_w_mm * 0.14).clamp(4.0, 8.0);
    let my = (spec.inner_h_mm * 0.14).clamp(4.0, 8.0);
    let inner_sides = [
        ((xl + mx, yt), (xr - mx, yt), (0.0, -1.0)),
        ((xr, yt + my), (xr, yb - my), (1.0, 0.0)),
        ((xr - mx, yb), (xl + mx, yb), (0.0, 1.0)),
        ((xl, yb - my), (xl, yt + my), (-1.0, 0.0)),
    ];
    let mut inner_sum = 0.0f64;
    let mut inner_n = 0u32;
    for (s0, s1, n) in inner_sides {
        for i in 0..14 {
            let t = i as f64 / 13.0;
            let lx = s0.0 + t * (s1.0 - s0.0);
            let ly = s0.1 + t * (s1.1 - s0.1);
            let (px_m, py_m) = frame.local_to_bed_mm(lx - n.0 * 0.9, ly - n.1 * 0.9);
            let (bx_m, by_m) = frame.local_to_bed_mm(lx + n.0 * 1.0, ly + n.1 * 1.0);
            let (ppx, ppy) = img.mm_to_px(px_m, py_m);
            let (bpx, bpy) = img.mm_to_px(bx_m, by_m);
            if let (Some(p_photo), Some(p_border)) = (
                img.sample_rgb_f32_bilinear(ppx, ppy),
                img.sample_rgb_f32_bilinear(bpx, bpy),
            ) {
                let d_border = rgb_dist(p_border, side_ref);
                let d_photo = rgb_dist(p_photo, side_ref).min(90.0);
                let d_step = rgb_dist(p_photo, p_border).min(90.0);
                let border_w = 1.0 / (1.0 + (d_border / 32.0).powi(2));
                inner_sum += (0.55 * d_step + 0.45 * d_photo) * border_w;
                inner_n += 1;
            }
        }
    }
    let inner_score = if inner_n > 0 {
        inner_sum / inner_n as f64
    } else {
        0.0
    };

    let total = 1.3 * outer_score + 1.2 * inner_score + 0.75 * chin_orient + 0.65 * chin_uniform;
    (total, chin_conf)
}

/// When a segmented component touches a physical scanner glass edge, recover its unclipped center
/// along the clipped axis by anchoring against the unclipped interior edge.
fn unclip_center_at_bed_edges(
    mut cx: f64,
    mut cy: f64,
    comp_aabb: (f64, f64, f64, f64),
    expected_rx: f64,
    expected_ry: f64,
    bed_w_mm: f64,
    bed_h_mm: f64,
) -> (f64, f64) {
    let (x0, y0, x1, y1) = comp_aabb;
    let span_x = x1 - x0;
    let span_y = y1 - y0;
    if x1 >= bed_w_mm - 1.5 && x0 > 4.0 && span_x < 2.0 * expected_rx {
        cx = x0 + expected_rx;
    } else if x0 <= 1.5 && x1 < bed_w_mm - 4.0 && span_x < 2.0 * expected_rx {
        cx = x1 - expected_rx;
    }
    if y1 >= bed_h_mm - 1.5 && y0 > 4.0 && span_y < 2.0 * expected_ry {
        cy = y0 + expected_ry;
    } else if y0 <= 1.5 && y1 < bed_h_mm - 4.0 && span_y < 2.0 * expected_ry {
        cy = y1 - expected_ry;
    }
    (cx, cy)
}

/// Expand a detected inner photograph window (common on white flatbed lids with white-bordered
/// prints) to the full outer instant print frame by scoring the candidate chin directions.
#[allow(clippy::too_many_arguments)]
fn expand_inner_window_to_frame(
    img: &ScanImage,
    obb: &MinAreaRect,
    comp_aabb: (f64, f64, f64, f64),
    fill_ratio: f64,
    inner_matches: &[crate::formats::FormatMatch],
    bed_w_mm: f64,
    bed_h_mm: f64,
    bg_rgb: [f32; 3],
    background: DetectedBackground,
) -> Option<(f64, DetectedFrame)> {
    let mut best: Option<(f64, DetectedFrame)> = None;
    let unclipped_diam = (comp_aabb.2 - comp_aabb.0).max(comp_aabb.3 - comp_aabb.1);

    for m in inner_matches {
        let spec = m.spec;
        let base_angle = if m.axes_swapped {
            obb.angle_deg + 90.0
        } else {
            obb.angle_deg
        };
        let is_square_inner = (spec.inner_w_mm - spec.inner_h_mm).abs() < 2.0;
        // Circular / round-frame inner windows (e.g. Polaroid 600 Round, fill_ratio ≈ π/4 ≈ 0.785)
        // have no straight inner sides, so min_area_rect's angle is arbitrary. Sweep full 360° and
        // refine against the rectangular outer card edges, bevel shadow, and bottom chin.
        let is_round_inner = is_square_inner && fill_ratio < 0.87;

        let eval_angle = |angle: f64| -> Option<(f64, DetectedFrame)> {
            let rad = angle.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();

            let (inner_rx, inner_ry) = if is_round_inner {
                let r = 0.5 * unclipped_diam.clamp(spec.inner_w_mm * 0.90, spec.inner_w_mm);
                (r, r)
            } else {
                (
                    0.5 * (spec.inner_w_mm * cos_a.abs() + spec.inner_h_mm * sin_a.abs()),
                    0.5 * (spec.inner_w_mm * sin_a.abs() + spec.inner_h_mm * cos_a.abs()),
                )
            };
            let (icx, icy) = unclip_center_at_bed_edges(
                obb.center_x_mm,
                obb.center_y_mm,
                comp_aabb,
                inner_rx,
                inner_ry,
                bed_w_mm,
                bed_h_mm,
            );

            // Offset from inner photo center to outer frame center (in local coords).
            // Since bottom border > top border, the outer frame center shifts DOWN (+y) by (bottom - top) / 2.
            let shift_y = (spec.border_bottom_mm - spec.border_top_mm) * 0.5;
            let cx = icx - shift_y * sin_a;
            let cy = icy + shift_y * cos_a;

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

            // Two horizontal Polaroid 600 cards side-by-side span 2 * 107.95 = 215.9 mm (exact A4/Letter
            // sensor width), so any gap between columns pushes up to ~10-15 mm of the outer border past
            // the glass edge. Allow up to 16 mm total outer overhang with a mild preference for in-bounds.
            let (x0, y0, x1, y1) = frame.aabb_mm();
            let overhang_mm = (-x0).max(0.0)
                + (-y0).max(0.0)
                + (x1 - bed_w_mm).max(0.0)
                + (y1 - bed_h_mm).max(0.0);
            if overhang_mm > 16.0 {
                return None;
            }

            let (joint, chin_conf) =
                score_format_hypothesis(img, &frame, &spec, bg_rgb, background);
            let inner_fit_bonus = (1.0 - (m.rel_error / 0.12)).clamp(0.0, 1.0) * 24.0;
            let total = joint + inner_fit_bonus - overhang_mm * 0.75;
            let mut f = frame;
            f.confidence = ((0.55 + total / 200.0).clamp(0.40, 0.96)) as f32;
            f.chin_confidence = chin_conf.max(0.25);
            Some((total, f))
        };

        if is_round_inner {
            let mut coarse: Vec<(f64, f64, DetectedFrame)> = Vec::with_capacity(40);
            for step in 0..36 {
                let a = step as f64 * 10.0;
                if let Some((s, f)) = eval_angle(a) {
                    coarse.push((s, a, f));
                }
            }
            for delta in [0.0, 90.0, 180.0, 270.0] {
                let a = base_angle + delta;
                if let Some((s, f)) = eval_angle(a) {
                    coarse.push((s, a, f));
                }
            }
            coarse.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut seeds: Vec<f64> = Vec::new();
            for &(_, a, _) in &coarse {
                if seeds
                    .iter()
                    .all(|&prev| normalize_angle_deg(a - prev).abs() > 15.0)
                {
                    seeds.push(a);
                    if seeds.len() >= 3 {
                        break;
                    }
                }
            }
            for (s, _, f) in coarse.into_iter().take(1) {
                if best.as_ref().map_or(true, |(bs, _)| s > *bs) {
                    best = Some((s, f));
                }
            }
            for seed in seeds {
                let mut local_best = seed;
                let mut local_score = f64::NEG_INFINITY;
                for d in [-6.0, -4.0, -2.0, 0.0, 2.0, 4.0, 6.0] {
                    let a = seed + d;
                    if let Some((s, f)) = eval_angle(a) {
                        if s > local_score {
                            local_score = s;
                            local_best = a;
                        }
                        if best.as_ref().map_or(true, |(bs, _)| s > *bs) {
                            best = Some((s, f));
                        }
                    }
                }
                for d in [-1.5, -1.0, -0.5, 0.5, 1.0, 1.5] {
                    let a = local_best + d;
                    if let Some((s, f)) = eval_angle(a) {
                        if best.as_ref().map_or(true, |(bs, _)| s > *bs) {
                            best = Some((s, f));
                        }
                    }
                }
            }
        } else {
            // For square inner windows, all 4 directions are valid; for rectangular inner windows,
            // only the 2 opposite directions along the canonical axis are valid.
            let offsets: &[f64] = if is_square_inner {
                &[0.0, 90.0, 180.0, 270.0]
            } else {
                &[0.0, 180.0]
            };
            for &delta in offsets {
                if let Some((total, f)) = eval_angle(base_angle + delta) {
                    if best.as_ref().map_or(true, |(s, _)| total > *s) {
                        best = Some((total, f));
                    }
                }
            }
        }
    }

    best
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
    pixels: Vec<(usize, usize)>,
}

/// Split an oversized / halo-bridged component into individual print components using
/// iterative morphological erosion to discover `2..=6` interior seeds, followed by
/// multi-source BFS watershed assignment.
fn split_bridged_component(comp: &Component, _img_w: usize, _img_h: usize, ppm: f64) -> Vec<Component> {
    if comp.pixels.is_empty() {
        return Vec::new();
    }
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for &(x, y) in &comp.pixels {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let lw = max_x - min_x + 1;
    let lh = max_y - min_y + 1;
    let mut local_mask = vec![false; lw * lh];
    for &(x, y) in &comp.pixels {
        local_mask[(y - min_y) * lw + (x - min_x)] = true;
    }

    let min_seed_px = (1200.0 * ppm * ppm).max(20.0) as usize;
    let mut seed_labels = vec![0u16; lw * lh];
    let mut num_seeds = 0u16;

    for radius_mm in [2.5f64, 4.5, 7.0, 9.5] {
        let r = (radius_mm * ppm).round().max(1.0) as i32;
        let eroded = morph_erode(&local_mask, lw, lh, r);
        let seed_comps = connected_components(&eroded, lw, lh);
        let valid: Vec<&Component> = seed_comps
            .iter()
            .filter(|sc| sc.count >= min_seed_px)
            .collect();
        if valid.len() >= 2 && valid.len() <= 6 {
            seed_labels.fill(0);
            for (idx, sc) in valid.iter().enumerate() {
                let lbl = (idx + 1) as u16;
                for &(lx, ly) in &sc.pixels {
                    seed_labels[ly * lw + lx] = lbl;
                }
            }
            num_seeds = valid.len() as u16;
            break;
        }
    }

    if num_seeds < 2 {
        return Vec::new();
    }

    // Multi-source BFS watershed inside `local_mask`.
    let mut q = std::collections::VecDeque::new();
    for ly in 0..lh {
        for lx in 0..lw {
            let idx = ly * lw + lx;
            if seed_labels[idx] > 0 {
                q.push_back((lx, ly));
            }
        }
    }
    while let Some((lx, ly)) = q.pop_front() {
        let lbl = seed_labels[ly * lw + lx];
        let neighbors = [
            (lx.wrapping_sub(1), ly, lx > 0),
            (lx + 1, ly, lx + 1 < lw),
            (lx, ly.wrapping_sub(1), ly > 0),
            (lx, ly + 1, ly + 1 < lh),
        ];
        for (nx, ny, ok) in neighbors {
            if !ok {
                continue;
            }
            let nidx = ny * lw + nx;
            if local_mask[nidx] && seed_labels[nidx] == 0 {
                seed_labels[nidx] = lbl;
                q.push_back((nx, ny));
            }
        }
    }

    let mut counts = vec![0usize; num_seeds as usize];
    let mut boundaries: Vec<Vec<(usize, usize)>> = vec![Vec::new(); num_seeds as usize];
    for ly in 0..lh {
        for lx in 0..lw {
            let idx = ly * lw + lx;
            let lbl = seed_labels[idx];
            if lbl == 0 {
                continue;
            }
            let s = (lbl - 1) as usize;
            counts[s] += 1;
            let mut is_b = lx == 0 || ly == 0 || lx + 1 == lw || ly + 1 == lh;
            if !is_b {
                is_b = seed_labels[idx - 1] != lbl
                    || seed_labels[idx + 1] != lbl
                    || seed_labels[idx - lw] != lbl
                    || seed_labels[idx + lw] != lbl;
            }
            if is_b {
                boundaries[s].push((min_x + lx, min_y + ly));
            }
        }
    }

    let mut out = Vec::with_capacity(num_seeds as usize);
    for s in 0..(num_seeds as usize) {
        if counts[s] > 0 && boundaries[s].len() >= 8 {
            out.push(Component {
                count: counts[s],
                boundary_pts: std::mem::take(&mut boundaries[s]),
                pixels: Vec::new(),
            });
        }
    }
    out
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
            let mut pixels = Vec::new();

            while let Some((x, y)) = stack.pop() {
                count += 1;
                pixels.push((x, y));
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
                pixels,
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

    #[test]
    fn detects_four_tightly_packed_mixed_prints_on_white_lid_with_halos() {
        let dpi = 55.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (215.9 * ppm).round() as u32;
        let h = (297.2 * ppm).round() as u32;
        let mut data = vec![0u8; (w * h * 3) as usize];
        for px in data.chunks_exact_mut(3) {
            px[0] = 252;
            px[1] = 253;
            px[2] = 253;
        }

        let placements: &[(InstantFormat, f64, f64, f64, [u8; 3])] = &[
            (InstantFormat::Polaroid600, 56.0, 68.0, 3.0, [242, 240, 234]),
            (InstantFormat::InstaxMini, 148.0, 64.0, 177.0, [244, 244, 242]),
            (InstantFormat::InstaxSquare, 56.0, 200.0, -5.0, [238, 240, 236]),
            (InstantFormat::InstaxWide, 150.0, 204.0, 92.0, [240, 238, 232]),
        ];

        for &(fmt, cx_mm, cy_mm, angle_deg, border) in placements {
            let spec = fmt.spec().unwrap();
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
                            data[idx] = 42;
                            data[idx + 1] = 58;
                            data[idx + 2] = 92;
                        } else {
                            data[idx] = border[0];
                            data[idx + 1] = border[1];
                            data[idx + 2] = border[2];
                        }
                    } else if data[idx] > 240 && lx.abs() <= hw + 10.0 && ly.abs() <= hh + 10.0 {
                        // Realistic soft lid-lift shadow fading from 230 at paper edge to 252 at +10mm.
                        let edge_d = (lx.abs() - hw).max(ly.abs() - hh).max(0.0);
                        let t = (edge_d / 10.0).clamp(0.0, 1.0);
                        let v = (230.0 + t * 22.0).round() as u8;
                        data[idx] = v;
                        data[idx + 1] = v;
                        data[idx + 2] = v;
                    }
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), data);
        let res = detect_frames(&img, &DetectOptions::default());
        assert_eq!(res.frames.len(), 4, "expected 4 prints, got {:?}", res.frames);
        for &(fmt, cx_mm, cy_mm, angle_deg, _) in placements {
            let m = res
                .frames
                .iter()
                .find(|f| (f.center_x_mm - cx_mm).hypot(f.center_y_mm - cy_mm) < 6.0)
                .unwrap_or_else(|| panic!("missing {:?} near ({cx_mm},{cy_mm}) in {:?}", fmt, res.frames));
            assert_eq!(m.format, fmt, "format mismatch for {fmt:?}: got {:?}", m.format);
            let aerr = normalize_angle_deg(m.rotation_deg - angle_deg).abs();
            assert!(aerr < 1.5, "angle error for {fmt:?}: got {aerr:.2}° (det={}, truth={angle_deg})", m.rotation_deg);
        }
    }

    #[test]
    fn refit_frame_for_format_fixes_misidentified_instax_wide() {
        let dpi = 100.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (160.0 * ppm).round() as u32;
        let h = (160.0 * ppm).round() as u32;
        let cx = 80.0;
        let cy = 80.0;
        let true_angle = -6.0f64;
        let spec = InstantFormat::InstaxWide.spec().unwrap();
        let hw = spec.outer_w_mm * 0.5;
        let hh = spec.outer_h_mm * 0.5;
        let inner_y0 = -hh + spec.border_top_mm;
        let inner_y1 = hh - spec.border_bottom_mm;
        let inner_hw = spec.inner_w_mm * 0.5;
        let rad = true_angle.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();

        let mut data = vec![24u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let bx = (x as f64 + 0.5) / ppm;
                let by = (y as f64 + 0.5) / ppm;
                let dx = bx - cx;
                let dy = by - cy;
                let lx = dx * cos_a + dy * sin_a;
                let ly = -dx * sin_a + dy * cos_a;
                let idx = (y * w + x) as usize * 3;
                if lx.abs() <= hw && ly.abs() <= hh {
                    if lx.abs() <= inner_hw && ly >= inner_y0 && ly <= inner_y1 {
                        data[idx] = 48;
                        data[idx + 1] = 88;
                        data[idx + 2] = 64;
                    } else {
                        data[idx] = 244;
                        data[idx + 1] = 241;
                        data[idx + 2] = 236;
                    }
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), data);
        let p_spec = InstantFormat::Polaroid600.spec().unwrap();
        let mut frame = DetectedFrame {
            id: "f1".into(),
            label: "Polaroid 600 #1".into(),
            format: InstantFormat::Polaroid600,
            center_x_mm: cx,
            center_y_mm: cy,
            width_mm: p_spec.outer_w_mm,
            height_mm: p_spec.outer_h_mm,
            rotation_deg: true_angle + 90.0, // wrongly rotated 90° off
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 0.5,
            chin_confidence: 0.5,
        };

        refit_frame_for_format(&img, &mut frame, InstantFormat::InstaxWide);
        assert_eq!(frame.format, InstantFormat::InstaxWide);
        assert!(
            (frame.width_mm - spec.outer_w_mm).abs() <= 1.2 && frame.width_mm <= spec.outer_w_mm + 0.1,
            "unexpected refitted width: {:.2} mm (nominal {:.2} mm)",
            frame.width_mm,
            spec.outer_w_mm
        );
        assert!(
            (frame.height_mm - spec.outer_h_mm).abs() <= 1.2 && frame.height_mm <= spec.outer_h_mm + 0.1,
            "unexpected refitted height: {:.2} mm (nominal {:.2} mm)",
            frame.height_mm,
            spec.outer_h_mm
        );
        let aerr = normalize_angle_deg(frame.rotation_deg - true_angle).abs();
        assert!(aerr < 1.0, "expected angle near {true_angle}°, got {:.2}°", frame.rotation_deg);
    }

    #[test]
    fn detects_polaroid_600_round_frame_prints_on_white_lid() {
        let dpi = 75.0;
        let ppm = dpi / MM_PER_INCH;
        let w = (215.9 * ppm).round() as u32;
        let h = (297.2 * ppm).round() as u32;
        let mut data = vec![241u8; (w * h * 3) as usize];

        let spec = InstantFormat::Polaroid600.spec().unwrap();
        let hw = spec.outer_w_mm * 0.5;
        let hh = spec.outer_h_mm * 0.5;
        let inner_cy = (-hh + spec.border_top_mm + hh - spec.border_bottom_mm) * 0.5;
        let radius_mm = 38.8;

        let placements = [
            (56.4f64, 64.1f64, 90.0f64),
            (171.0, 115.5, 90.0), // right-column card overhanging 215.9 mm glass by ~9 mm
            (57.4, 182.4, 91.0),
            (170.8, 218.5, 88.5), // right-column card overhanging 215.9 mm glass by ~9 mm
        ];
        for &(cx_mm, cy_mm, angle_deg) in &placements {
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
                        let r2 = lx * lx + (ly - inner_cy) * (ly - inner_cy);
                        if r2 <= radius_mm * radius_mm {
                            data[idx] = 85;
                            data[idx + 1] = 35;
                            data[idx + 2] = 40;
                        } else {
                            // Subtle paper-white border on white lid
                            data[idx] = 216;
                            data[idx + 1] = 220;
                            data[idx + 2] = 218;
                        }
                    } else if lx.abs() <= hw + 1.2 && ly.abs() <= hh + 1.2 {
                        // Subtle drop-shadow bevel along bottom (+by) and right (+bx) of card
                        if dy > 0.0 && (lx.abs() - hw).abs().min((ly.abs() - hh).abs()) < 1.0 {
                            data[idx] = 170;
                            data[idx + 1] = 170;
                            data[idx + 2] = 170;
                        }
                    }
                }
            }
        }

        let img = ScanImage::new_rgb8(w, h, dpi, (0.0, 0.0), data);
        let res = detect_frames(&img, &DetectOptions::default());
        assert_eq!(res.frames.len(), 4, "expected 4 round-frame Polaroids, got {:?}", res.frames);
        for &(cx_mm, cy_mm, truth_deg) in &placements {
            let f = res
                .frames
                .iter()
                .find(|f| (f.center_x_mm - cx_mm).hypot(f.center_y_mm - cy_mm) < 8.0)
                .unwrap_or_else(|| panic!("missing round Polaroid near ({cx_mm},{cy_mm}) in {:?}", res.frames));
            assert_eq!(f.format, InstantFormat::Polaroid600);
            let aerr = normalize_angle_deg(f.rotation_deg - truth_deg).abs();
            assert!(
                aerr < 3.5,
                "round-frame angle error {aerr:.2}° (det={:.2}°, truth={truth_deg}°)",
                f.rotation_deg
            );
        }
    }
}
