//! Batch fine-scan strip planner.
//!
//! Flatbed scanners sweep an axis-aligned carriage along Y. Merging frames whose Y intervals
//! overlap lets multiple side-by-side instant prints be captured in a single pass instead of
//! rewinding the carriage for each print.

use serde::{Deserialize, Serialize};

use crate::detect::DetectedFrame;
use crate::scanner::ScanRectMm;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedScanStrip {
    pub rect_mm: ScanRectMm,
    pub frame_indices: Vec<usize>,
}

/// Compute fine-scan rectangles (in mm) for all enabled frames.
pub fn plan_fine_scans(
    frames: &[DetectedFrame],
    bed_w_mm: f64,
    bed_h_mm: f64,
    margin_mm: f64,
    merge_strips: bool,
) -> Vec<PlannedScanStrip> {
    let mut items: Vec<(usize, f64, f64, f64, f64)> = Vec::new();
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

    if !merge_strips {
        return items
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
            .collect();
    }

    // Sort by top Y coordinate and merge overlapping Y ranges.
    items.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    let mut strips: Vec<PlannedScanStrip> = Vec::new();

    for (idx, x0, y0, x1, y1) in items {
        if let Some(last) = strips.last_mut() {
            let last_y1 = last.rect_mm.y_mm + last.rect_mm.height_mm;
            if y0 <= last_y1 {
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
