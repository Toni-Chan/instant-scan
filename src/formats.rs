use serde::{Deserialize, Serialize};

/// Supported instant print physical formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstantFormat {
    #[serde(rename = "polaroid_600", alias = "polaroid600")]
    Polaroid600,
    PolaroidGo,
    InstaxMini,
    InstaxSquare,
    InstaxWide,
    Custom,
}

/// Physical dimensions (in millimeters) of an instant print format, upright with chin at bottom.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FormatSpec {
    pub format: InstantFormat,
    pub id: &'static str,
    pub label: &'static str,
    pub outer_w_mm: f64,
    pub outer_h_mm: f64,
    pub inner_w_mm: f64,
    pub inner_h_mm: f64,
    pub border_top_mm: f64,
    pub border_side_mm: f64,
    pub border_bottom_mm: f64,
}

pub const STANDARD_FORMATS: &[FormatSpec] = &[
    FormatSpec {
        format: InstantFormat::Polaroid600,
        id: "polaroid_600",
        label: "Polaroid 600 / SX-70 / i-Type",
        outer_w_mm: 88.9,
        outer_h_mm: 107.95,
        inner_w_mm: 79.0,
        inner_h_mm: 79.0,
        border_top_mm: 5.5,
        border_side_mm: 4.95,
        border_bottom_mm: 23.45,
    },
    FormatSpec {
        format: InstantFormat::PolaroidGo,
        id: "polaroid_go",
        label: "Polaroid Go",
        outer_w_mm: 53.9,
        outer_h_mm: 66.6,
        inner_w_mm: 46.0,
        inner_h_mm: 47.0,
        border_top_mm: 3.8,
        border_side_mm: 3.95,
        border_bottom_mm: 15.8,
    },
    FormatSpec {
        format: InstantFormat::InstaxMini,
        id: "instax_mini",
        label: "Instax Mini",
        outer_w_mm: 54.0,
        outer_h_mm: 86.0,
        inner_w_mm: 46.0,
        inner_h_mm: 62.0,
        border_top_mm: 6.0,
        border_side_mm: 4.0,
        border_bottom_mm: 18.0,
    },
    FormatSpec {
        format: InstantFormat::InstaxSquare,
        id: "instax_square",
        label: "Instax Square",
        outer_w_mm: 72.0,
        outer_h_mm: 86.0,
        inner_w_mm: 62.0,
        inner_h_mm: 62.0,
        border_top_mm: 7.0,
        border_side_mm: 5.0,
        border_bottom_mm: 17.0,
    },
    FormatSpec {
        format: InstantFormat::InstaxWide,
        id: "instax_wide",
        label: "Instax Wide",
        outer_w_mm: 108.0,
        outer_h_mm: 86.0,
        inner_w_mm: 99.0,
        inner_h_mm: 62.0,
        border_top_mm: 6.5,
        border_side_mm: 4.5,
        border_bottom_mm: 17.5,
    },
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FormatMatch {
    pub spec: FormatSpec,
    /// True if the input box had width matched to `spec.outer_h_mm` / `spec.inner_h_mm`.
    pub axes_swapped: bool,
    /// Lower is better (0.0 = exact match).
    pub rel_error: f64,
}

impl InstantFormat {
    pub fn spec(self) -> Option<FormatSpec> {
        STANDARD_FORMATS.iter().copied().find(|s| s.format == self)
    }

    pub fn id(self) -> &'static str {
        match self.spec() {
            Some(s) => s.id,
            None => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self.spec() {
            Some(s) => s.label,
            None => "Custom",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "polaroid_600" | "polaroid600" => Some(Self::Polaroid600),
            "polaroid_go" | "polaroidgo" => Some(Self::PolaroidGo),
            "instax_mini" | "instaxmini" => Some(Self::InstaxMini),
            "instax_square" | "instaxsquare" => Some(Self::InstaxSquare),
            "instax_wide" | "instaxwide" => Some(Self::InstaxWide),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

fn best_match(
    w_mm: f64,
    h_mm: f64,
    tol_ratio: f64,
    dims: fn(&FormatSpec) -> (f64, f64),
) -> Option<FormatMatch> {
    if w_mm <= 0.0 || h_mm <= 0.0 {
        return None;
    }
    let mut best: Option<FormatMatch> = None;
    for spec in STANDARD_FORMATS {
        let (tw, th) = dims(spec);
        for swapped in [false, true] {
            let (ew, eh) = if swapped { (th, tw) } else { (tw, th) };
            let err_w = (w_mm - ew).abs() / ew;
            let err_h = (h_mm - eh).abs() / eh;
            let max_err = err_w.max(err_h);
            if max_err <= tol_ratio {
                let score = (err_w * err_w + err_h * err_h).sqrt();
                if best.map_or(true, |b| score < b.rel_error) {
                    best = Some(FormatMatch {
                        spec: *spec,
                        axes_swapped: swapped,
                        rel_error: score,
                    });
                }
            }
        }
    }
    best
}

/// Match an observed outer frame bounding box (in mm) against standard instant print formats.
pub fn match_outer_mm(w_mm: f64, h_mm: f64, tol_ratio: f64) -> Option<FormatMatch> {
    best_match(w_mm, h_mm, tol_ratio, |s| (s.outer_w_mm, s.outer_h_mm))
}

/// Return all candidate outer-frame format matches within tolerance, sorted by best fit.
pub fn match_outer_candidates_mm(w_mm: f64, h_mm: f64, tol_ratio: f64) -> Vec<FormatMatch> {
    if w_mm <= 0.0 || h_mm <= 0.0 {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for spec in STANDARD_FORMATS {
        let (tw, th) = (spec.outer_w_mm, spec.outer_h_mm);
        let try_swapped = (tw - th).abs() > 2.0;
        let options: &[bool] = if try_swapped { &[false, true] } else { &[false] };
        for &swapped in options {
            let (ew, eh) = if swapped { (th, tw) } else { (tw, th) };
            let err_w = (w_mm - ew).abs() / ew;
            let err_h = (h_mm - eh).abs() / eh;
            let max_err = err_w.max(err_h);
            if max_err <= tol_ratio {
                let score = (err_w * err_w + err_h * err_h).sqrt();
                matches.push(FormatMatch {
                    spec: *spec,
                    axes_swapped: swapped,
                    rel_error: score,
                });
            }
        }
    }
    matches.sort_by(|a, b| a.rel_error.partial_cmp(&b.rel_error).unwrap_or(std::cmp::Ordering::Equal));
    matches
}

/// Match an observed inner photograph window (in mm) against standard instant print formats.
pub fn match_inner_mm(w_mm: f64, h_mm: f64, tol_ratio: f64) -> Option<FormatMatch> {
    best_match(w_mm, h_mm, tol_ratio, |s| (s.inner_w_mm, s.inner_h_mm))
}

/// Return all candidate inner-window format matches within tolerance, sorted by best fit.
pub fn match_inner_candidates_mm(w_mm: f64, h_mm: f64, tol_ratio: f64) -> Vec<FormatMatch> {
    if w_mm <= 0.0 || h_mm <= 0.0 {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for spec in STANDARD_FORMATS {
        let (tw, th) = (spec.inner_w_mm, spec.inner_h_mm);
        // For nearly square inner windows (Polaroid 600 79x79, Polaroid Go 46x47, Instax Square 62x62),
        // avoid emitting duplicate swapped matches when tw == th.
        let try_swapped = (tw - th).abs() > 2.0;
        let options: &[bool] = if try_swapped { &[false, true] } else { &[false] };
        for &swapped in options {
            let (ew, eh) = if swapped { (th, tw) } else { (tw, th) };
            let err_w = (w_mm - ew).abs() / ew;
            let err_h = (h_mm - eh).abs() / eh;
            let max_err = err_w.max(err_h);
            if max_err <= tol_ratio {
                let score = (err_w * err_w + err_h * err_h).sqrt();
                matches.push(FormatMatch {
                    spec: *spec,
                    axes_swapped: swapped,
                    rel_error: score,
                });
            }
        }
    }
    matches.sort_by(|a, b| a.rel_error.partial_cmp(&b.rel_error).unwrap_or(std::cmp::Ordering::Equal));
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_format_serde_matches_id() {
        let all = [
            InstantFormat::Polaroid600,
            InstantFormat::PolaroidGo,
            InstantFormat::InstaxMini,
            InstantFormat::InstaxSquare,
            InstantFormat::InstaxWide,
            InstantFormat::Custom,
        ];
        for fmt in all {
            let expected = format!("\"{}\"", fmt.id());
            assert_eq!(serde_json::to_string(&fmt).unwrap(), expected);
            let decoded: InstantFormat = serde_json::from_str(&expected).unwrap();
            assert_eq!(decoded, fmt);
        }
        let legacy: InstantFormat = serde_json::from_str("\"polaroid600\"").unwrap();
        assert_eq!(legacy, InstantFormat::Polaroid600);
    }
}
