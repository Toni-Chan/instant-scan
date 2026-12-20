//! Batch fine-scan strip planner and time estimator.
//!
//! Flatbed scanners sweep an axis-aligned carriage along Y. Merging frames whose Y intervals
//! overlap — or whose empty gap is faster to scan than rewinding and recalibrating — lets
//! multiple instant prints be captured in a single pass.

use serde::{Deserialize, Serialize};

use crate::detect::DetectedFrame;
use crate::scanner::ScanRectMm;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPassMode {
    /// Merge frames when scanning the empty gap between them is faster than a carriage rewind + recalibration.
    Smart,
    /// Always capture all enabled frames in 1 single bounding-box pass.
    SinglePass,
    /// Scan each enabled frame in its own individual pass.
    PerFrame,
}

impl ScanPassMode {
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "single" | "single_pass" | "single-pass" => Self::SinglePass,
            "per_frame" | "per-frame" | "individual" => Self::PerFrame,
            _ => Self::Smart,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedScanStrip {
    pub rect_mm: ScanRectMm,
    pub frame_indices: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FineScanEstimate {
    pub passes: usize,
    pub frame_count: usize,
    pub total_height_mm: f64,
    pub estimated_sec: f64,
}

/// Compute fine-scan rectangles (in mm) for all enabled frames.
/// Preserves the classic Y-overlap merge behavior used by existing callers and tests.
pub fn plan_fine_scans(
    frames: &[DetectedFrame],
    bed_w_mm: f64,
    bed_h_mm: f64,
    margin_mm: f64,
    merge_strips: bool,
) -> Vec<PlannedScanStrip> {
    let items = collect_clamped_aabbs(frames, bed_w_mm, bed_h_mm, margin_mm);
    if !merge_strips {
        return items_to_individual_strips(items);
    }
    merge_by_gap(items, 0.0)
}

/// Plan fine-scan passes according to `mode` and target `dpi`.
pub fn plan_fine_scans_for_mode(
    frames: &[DetectedFrame],
    bed_w_mm: f64,
    bed_h_mm: f64,
    margin_mm: f64,
    dpi: u32,
    mode: ScanPassMode,
) -> Vec<PlannedScanStrip> {
    let items = collect_clamped_aabbs(frames, bed_w_mm, bed_h_mm, margin_mm);
    if items.is_empty() {
        return Vec::new();
    }
    match mode {
        ScanPassMode::PerFrame => items_to_individual_strips(items),
        ScanPassMode::SinglePass => {
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            let mut indices = Vec::with_capacity(items.len());
            for (idx, ax0, ay0, ax1, ay1) in items {
                x0 = x0.min(ax0);
                y0 = y0.min(ay0);
                x1 = x1.max(ax1);
                y1 = y1.max(ay1);
                indices.push(idx);
            }
            vec![PlannedScanStrip {
                rect_mm: ScanRectMm {
                    x_mm: x0,
                    y_mm: y0,
                    width_mm: x1 - x0,
                    height_mm: y1 - y0,
                },
                frame_indices: indices,
            }]
        }
        ScanPassMode::Smart => {
            // Maximum empty Y gap where scanning through is faster than rewind + recalibration.
            let max_gap_mm = if dpi <= 300 {
                180.0
            } else if dpi <= 600 {
                80.0
            } else {
                0.0
            };
            merge_by_gap(items, max_gap_mm)
        }
    }
}

/// Estimate total fine-scan wall-clock duration in seconds.
/// When `measured_sec_per_mm_300` is available from a real prescan, the estimate self-calibrates.
pub fn estimate_fine_scan(
    strips: &[PlannedScanStrip],
    dpi: u32,
    is_virtual: bool,
    measured_sec_per_mm_300: Option<f64>,
) -> FineScanEstimate {
    let frame_count: usize = strips.iter().map(|s| s.frame_indices.len()).sum();
    let total_height_mm: f64 = strips.iter().map(|s| s.rect_mm.height_mm).sum();

    if strips.is_empty() {
        return FineScanEstimate {
            passes: 0,
            frame_count: 0,
            total_height_mm: 0.0,
            estimated_sec: 0.0,
        };
    }

    let estimated_sec = if is_virtual {
        0.25 * strips.len() as f64 + 0.15 * frame_count as f64
    } else {
        // V39 II snaps <300 DPI requests to 300 DPI hardware optical resolution.
        let hw_dpi = (dpi.max(300)) as f64;
        let sec_per_mm_300 = measured_sec_per_mm_300.unwrap_or(0.036).clamp(0.015, 0.12);
        let sec_per_mm = sec_per_mm_300 * (hw_dpi / 300.0).powf(1.35);
        let mut secs = 0.0;
        for (i, strip) in strips.iter().enumerate() {
            let overhead = if i == 0 { 6.0 } else { 7.5 };
            secs += overhead + strip.rect_mm.height_mm * sec_per_mm;
        }
        secs += frame_count as f64 * 0.55 * (dpi.max(50) as f64 / 300.0).powi(2);
        secs
    };

    FineScanEstimate {
        passes: strips.len(),
        frame_count,
        total_height_mm,
        estimated_sec,
    }
}

fn collect_clamped_aabbs(
    frames: &[DetectedFrame],
    bed_w_mm: f64,
    bed_h_mm: f64,
    margin_mm: f64,
) -> Vec<(usize, f64, f64, f64, f64)> {
    let mut items = Vec::new();
    for (idx, frame) in frames.iter().enumerate() {
        if !frame.enabled {
            continue;
        }
        let (x0, y0, x1, y1) = frame.aabb_mm();
        let cx0 = (x0 - margin_mm).clamp(0.0, bed_w_mm);
        let cy0 = (y0 - margin_mm).clamp(0.0, bed_h_mm);
        let cx1 = (x1 + margin_mm).clamp(0.0, bed_w_mm);
        let cy1 = (y1 + margin_mm).clamp(0.0, bed_h_mm);
        if cx1 - cx0 > 0.5 && cy1 - cy0 > 0.5 {
            items.push((idx, cx0, cy0, cx1, cy1));
        }
    }
    items
}

fn items_to_individual_strips(items: Vec<(usize, f64, f64, f64, f64)>) -> Vec<PlannedScanStrip> {
    items
        .into_iter()
        .map(|(idx, x0, y0, x1, y1)| PlannedScanStrip {
            rect_mm: ScanRectMm {
                x_mm: x0,
                y_mm: y0,
                width_mm: x1 - x0,
                height_mm: y1 - y0,
            },
            frame_indices: vec![idx],
        })
        .collect()
}

fn merge_by_gap(
    mut items: Vec<(usize, f64, f64, f64, f64)>,
    max_gap_mm: f64,
) -> Vec<PlannedScanStrip> {
    items.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    let mut strips: Vec<PlannedScanStrip> = Vec::new();

    for (idx, x0, y0, x1, y1) in items {
        if let Some(last) = strips.last_mut() {
            let last_y1 = last.rect_mm.y_mm + last.rect_mm.height_mm;
            if y0 <= last_y1 + max_gap_mm {
                let nx0 = last.rect_mm.x_mm.min(x0);
                let ny0 = last.rect_mm.y_mm.min(y0);
                let nx1 = (last.rect_mm.x_mm + last.rect_mm.width_mm).max(x1);
                let ny1 = last_y1.max(y1);
                last.rect_mm = ScanRectMm {
                    x_mm: nx0,
                    y_mm: ny0,
                    width_mm: nx1 - nx0,
                    height_mm: ny1 - ny0,
                };
                last.frame_indices.push(idx);
                continue;
            }
        }
        strips.push(PlannedScanStrip {
            rect_mm: ScanRectMm {
                x_mm: x0,
                y_mm: y0,
                width_mm: x1 - x0,
                height_mm: y1 - y0,
            },
            frame_indices: vec![idx],
        });
    }

    strips
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::InstantFormat;

    fn mk_frame(id: &str, cx: f64, cy: f64) -> DetectedFrame {
        DetectedFrame {
            id: id.into(),
            label: id.into(),
            format: InstantFormat::Polaroid600,
            center_x_mm: cx,
            center_y_mm: cy,
            width_mm: 88.9,
            height_mm: 107.95,
            rotation_deg: 0.0,
            output_rotation_deg: 0,
            trim_mm: 0.0,
            enabled: true,
            confidence: 1.0,
            chin_confidence: 1.0,
        }
    }

    #[test]
    fn smart_vs_single_vs_per_frame_for_two_separated_rows() {
        // Two vertically separated rows with a 50 mm gap between them.
        let frames = vec![mk_frame("f1", 55.0, 60.0), mk_frame("f2", 145.0, 224.0)];

        let smart_300 = plan_fine_scans_for_mode(&frames, 215.9, 297.18, 3.0, 300, ScanPassMode::Smart);
        let smart_1200 = plan_fine_scans_for_mode(&frames, 215.9, 297.18, 3.0, 1200, ScanPassMode::Smart);
        let single = plan_fine_scans_for_mode(&frames, 215.9, 297.18, 3.0, 1200, ScanPassMode::SinglePass);
        let per_frame = plan_fine_scans_for_mode(&frames, 215.9, 297.18, 3.0, 300, ScanPassMode::PerFrame);

        assert_eq!(smart_300.len(), 1);
        assert_eq!(smart_1200.len(), 2);
        assert_eq!(single.len(), 1);
        assert_eq!(per_frame.len(), 2);

        let est_single = estimate_fine_scan(&smart_300, 300, false, None);
        let est_per = estimate_fine_scan(&per_frame, 300, false, None);
        assert!(
            est_single.estimated_sec < est_per.estimated_sec,
            "expected single pass ({:.1}s) faster than per-frame ({:.1}s) at 300 DPI",
            est_single.estimated_sec,
            est_per.estimated_sec
        );
    }
}
