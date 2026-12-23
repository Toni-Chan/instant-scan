//! sRGB 3D and 1D Look-Up Table (LUT) loader and fast tetrahedral interpolator.
//!
//! Supports:
//! - Standard Adobe / Iridas `.cube` 3D LUTs (`LUT_3D_SIZE N`, e.g. 17³, 33³, 65³)
//! - Standard Adobe / Iridas `.cube` 1D LUTs (`LUT_1D_SIZE N`, e.g. 256, 1024, 4096)
//! - Hald CLUT `.png` identity/graded images (e.g. level 8 = 512×512 = 64³ cube)
//!
//! Operates on normalized sRGB `[0.0, 1.0]` values with optional `DOMAIN_MIN` / `DOMAIN_MAX`
//! rescaling and strength blending (`0.0..=1.0`), cached in memory by `(path, mtime)`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::ScanError;
use crate::image_buf::{ImagePixels, ScanImage};

/// Summary metadata about a loaded LUT file (for UI badges and CLI logs).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LutInfo {
    pub path: String,
    pub name: String,
    pub title: Option<String>,
    /// `"3D"` or `"1D"`.
    pub kind: String,
    /// Grid dimension (`N` for `N×N×N` 3D LUT or entry count for 1D LUT).
    pub size: usize,
}

#[derive(Debug, Clone)]
enum LutData {
    /// 3D RGB cube stored in Adobe `.cube` order: red varies fastest, then green, then blue.
    /// `index = r + g * size + b * size * size`.
    Cube3D {
        size: usize,
        entries: Vec<[f32; 3]>,
    },
    /// 1D per-channel table (`entries[i] = [r_out, g_out, b_out]`).
    Curve1D {
        entries: Vec<[f32; 3]>,
    },
}

/// Parsed sRGB color LUT ready for fast repeated application.
#[derive(Debug, Clone)]
pub struct ColorLut {
    pub title: Option<String>,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    data: LutData,
}

impl ColorLut {
    /// Parse a `.cube` LUT from UTF-8 text.
    pub fn parse_cube(text: &str) -> Result<Self, ScanError> {
        let mut title: Option<String> = None;
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut size_3d: Option<usize> = None;
        let mut size_1d: Option<usize> = None;
        let mut entries: Vec<[f32; 3]> = Vec::new();

        // Strip UTF-8 BOM if present.
        let cleaned = text.strip_prefix('\u{feff}').unwrap_or(text);

        for (line_no, raw_line) in cleaned.lines().enumerate() {
            // Strip `#` comments.
            let line = match raw_line.find('#') {
                Some(idx) => &raw_line[..idx],
                None => raw_line,
            }
            .trim();
            if line.is_empty() {
                continue;
            }

            let mut tokens = line.split_whitespace();
            let Some(first) = tokens.next() else {
                continue;
            };

            // Header keywords (case-insensitive per Adobe Cube spec).
            if first.eq_ignore_ascii_case("TITLE") {
                let rest = line[first.len()..].trim();
                let unquoted = rest
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(rest)
                    .trim();
                if !unquoted.is_empty() {
                    title = Some(unquoted.to_string());
                }
                continue;
            }
            if first.eq_ignore_ascii_case("LUT_3D_SIZE") {
                let n = tokens
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or_else(|| {
                        ScanError::Protocol(format!(
                            "invalid LUT_3D_SIZE on line {}",
                            line_no + 1
                        ))
                    })?;
                if !(2..=256).contains(&n) {
                    return Err(ScanError::Protocol(format!(
                        "unsupported LUT_3D_SIZE {n} (expected 2..=256)"
                    )));
                }
                size_3d = Some(n);
                entries.reserve(n * n * n);
                continue;
            }
            if first.eq_ignore_ascii_case("LUT_1D_SIZE") {
                let n = tokens
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or_else(|| {
                        ScanError::Protocol(format!(
                            "invalid LUT_1D_SIZE on line {}",
                            line_no + 1
                        ))
                    })?;
                if !(2..=65_536).contains(&n) {
                    return Err(ScanError::Protocol(format!(
                        "unsupported LUT_1D_SIZE {n} (expected 2..=65536)"
                    )));
                }
                size_1d = Some(n);
                entries.reserve(n);
                continue;
            }
            if first.eq_ignore_ascii_case("DOMAIN_MIN") {
                domain_min = parse_triple_tokens(&mut tokens, line_no + 1, "DOMAIN_MIN")?;
                continue;
            }
            if first.eq_ignore_ascii_case("DOMAIN_MAX") {
                domain_max = parse_triple_tokens(&mut tokens, line_no + 1, "DOMAIN_MAX")?;
                continue;
            }
            if first.eq_ignore_ascii_case("LUT_1D_INPUT_RANGE")
                || first.eq_ignore_ascii_case("LUT_3D_INPUT_RANGE")
            {
                let lo = tokens.next().and_then(|s| s.parse::<f32>().ok());
                let hi = tokens.next().and_then(|s| s.parse::<f32>().ok());
                if let (Some(a), Some(b)) = (lo, hi) {
                    if a.is_finite() && b.is_finite() && (b - a).abs() > 1e-6 {
                        domain_min = [a, a, a];
                        domain_max = [b, b, b];
                    }
                }
                continue;
            }

            // Data triplet: `R G B`
            if let Ok(r) = first.parse::<f32>() {
                let g = tokens
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .ok_or_else(|| {
                        ScanError::Protocol(format!(
                            "malformed LUT entry on line {}",
                            line_no + 1
                        ))
                    })?;
                let b = tokens
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .ok_or_else(|| {
                        ScanError::Protocol(format!(
                            "malformed LUT entry on line {}",
                            line_no + 1
                        ))
                    })?;
                if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                    return Err(ScanError::Protocol(format!(
                        "non-finite LUT value on line {}",
                        line_no + 1
                    )));
                }
                entries.push([r, g, b]);
            }
        }

        for c in 0..3 {
            if (domain_max[c] - domain_min[c]).abs() < 1e-6 {
                return Err(ScanError::Protocol(
                    "invalid LUT DOMAIN_MIN / DOMAIN_MAX (zero span)".into(),
                ));
            }
        }

        if let Some(n) = size_3d {
            let expected = n * n * n;
            if entries.len() != expected {
                return Err(ScanError::Protocol(format!(
                    "3D .cube LUT expected {expected} entries ({n}³), found {}",
                    entries.len()
                )));
            }
            return Ok(Self {
                title,
                domain_min,
                domain_max,
                data: LutData::Cube3D { size: n, entries },
            });
        }

        if let Some(n) = size_1d {
            if entries.len() != n {
                return Err(ScanError::Protocol(format!(
                    "1D .cube LUT expected {n} entries, found {}",
                    entries.len()
                )));
            }
            return Ok(Self {
                title,
                domain_min,
                domain_max,
                data: LutData::Curve1D { entries },
            });
        }

        Err(ScanError::Protocol(
            ".cube file is missing LUT_3D_SIZE or LUT_1D_SIZE".into(),
        ))
    }

    /// Load a Hald CLUT PNG image (square image whose width = `level³`, cube size = `level²`).
    pub fn load_hald_png(path: &Path) -> Result<Self, ScanError> {
        let dyn_img = image::open(path)
            .map_err(|e| ScanError::Protocol(format!("failed to open Hald CLUT image: {e}")))?;
        let (w, h) = (dyn_img.width(), dyn_img.height());
        if w != h || w < 8 {
            return Err(ScanError::Protocol(format!(
                "Hald CLUT PNG must be square (e.g. 512×512 for level 8), got {w}×{h}"
            )));
        }
        // Find integer level where level^3 == w (e.g. 4->64, 6->216, 8->512, 12->1728).
        let level = (w as f64).cbrt().round() as u32;
        if level < 2 || level * level * level != w {
            return Err(ScanError::Protocol(format!(
                "image {w}×{h} is not a valid Hald CLUT (width must be level³, e.g. 64, 216, 512, 1728)"
            )));
        }
        let cube_size = (level * level) as usize;
        let expected = cube_size * cube_size * cube_size;
        let entries: Vec<[f32; 3]> = match dyn_img {
            image::DynamicImage::ImageRgb16(rgb16) => rgb16
                .into_raw()
                .chunks_exact(3)
                .map(|c| {
                    [
                        c[0] as f32 / 65535.0,
                        c[1] as f32 / 65535.0,
                        c[2] as f32 / 65535.0,
                    ]
                })
                .collect(),
            other => other
                .to_rgb8()
                .into_raw()
                .chunks_exact(3)
                .map(|c| {
                    [
                        c[0] as f32 / 255.0,
                        c[1] as f32 / 255.0,
                        c[2] as f32 / 255.0,
                    ]
                })
                .collect(),
        };
        if entries.len() != expected {
            return Err(ScanError::Protocol(format!(
                "Hald CLUT pixel count mismatch ({} != {expected})",
                entries.len()
            )));
        }
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());
        Ok(Self {
            title,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            data: LutData::Cube3D {
                size: cube_size,
                entries,
            },
        })
    }

    /// Load a LUT from disk (`.cube` or Hald CLUT `.png`) without caching.
    pub fn load_from_path(path: &Path) -> Result<Self, ScanError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" => Self::load_hald_png(path),
            "cube" => {
                let text = std::fs::read_to_string(path).map_err(|e| {
                    ScanError::Protocol(format!("failed to read LUT '{}': {e}", path.display()))
                })?;
                Self::parse_cube(&text)
            }
            _ => {
                // Attempt .cube text parse first; fall back to Hald PNG.
                if let Ok(text) = std::fs::read_to_string(path) {
                    if let Ok(lut) = Self::parse_cube(&text) {
                        return Ok(lut);
                    }
                }
                Self::load_hald_png(path).map_err(|_| {
                    ScanError::Protocol(format!(
                        "unsupported LUT file '{}' (expected .cube or Hald CLUT .png)",
                        path.display()
                    ))
                })
            }
        }
    }

    /// Load a LUT using a process-wide `(path, mtime)` RAM cache for instant preview updates.
    pub fn load_cached(path: &Path) -> Result<Arc<Self>, ScanError> {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Option<SystemTime>, Arc<ColorLut>)>>> =
            OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

        let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if let Ok(guard) = cache.lock() {
            if let Some((cached_mtime, lut)) = guard.get(path) {
                if *cached_mtime == mtime {
                    return Ok(Arc::clone(lut));
                }
            }
        }

        let loaded = Arc::new(Self::load_from_path(path)?);
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= 16 {
                guard.clear();
            }
            guard.insert(path.to_path_buf(), (mtime, Arc::clone(&loaded)));
        }
        Ok(loaded)
    }

    pub fn info(&self, path: &Path) -> LutInfo {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("LUT")
            .to_string();
        let (kind, size) = match &self.data {
            LutData::Cube3D { size, .. } => ("3D".to_string(), *size),
            LutData::Curve1D { entries } => ("1D".to_string(), entries.len()),
        };
        LutInfo {
            path: path.display().to_string(),
            name,
            title: self.title.clone(),
            kind,
            size,
        }
    }

    /// Evaluate the LUT at normalized sRGB `(r, g, b)` in `[0.0, 1.0]`.
    #[inline]
    pub fn sample(&self, r: f32, g: f32, b: f32) -> [f32; 3] {
        let nr = ((r - self.domain_min[0]) / (self.domain_max[0] - self.domain_min[0]))
            .clamp(0.0, 1.0);
        let ng = ((g - self.domain_min[1]) / (self.domain_max[1] - self.domain_min[1]))
            .clamp(0.0, 1.0);
        let nb = ((b - self.domain_min[2]) / (self.domain_max[2] - self.domain_min[2]))
            .clamp(0.0, 1.0);

        match &self.data {
            LutData::Cube3D { size, entries } => {
                sample_3d_tetrahedral(*size, entries, nr, ng, nb)
            }
            LutData::Curve1D { entries } => sample_1d_linear(entries, nr, ng, nb),
        }
    }

    /// Apply this sRGB LUT in-place to `img` with blend `strength` in `0.0..=1.0`,
    /// parallelized across CPU cores for large high-DPI scans.
    pub fn apply_to_image(&self, img: &mut ScanImage, strength: f32) {
        let s = strength.clamp(0.0, 1.0);
        if s <= 1e-4 {
            return;
        }
        let inv_s = 1.0 - s;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 16);

        match &mut img.pixels {
            ImagePixels::Rgb8(buf) => {
                let total_px = buf.len() / 3;
                if total_px < 16_384 || threads <= 1 {
                    apply_lut_rgb8_slice(self, buf, s, inv_s);
                } else {
                    let chunk_px = (total_px + threads - 1) / threads;
                    let chunk_bytes = chunk_px * 3;
                    std::thread::scope(|scope| {
                        for chunk in buf.chunks_mut(chunk_bytes) {
                            scope.spawn(move || apply_lut_rgb8_slice(self, chunk, s, inv_s));
                        }
                    });
                }
            }
            ImagePixels::Rgb16(buf) => {
                let total_px = buf.len() / 3;
                if total_px < 16_384 || threads <= 1 {
                    apply_lut_rgb16_slice(self, buf, s, inv_s);
                } else {
                    let chunk_px = (total_px + threads - 1) / threads;
                    let chunk_elems = chunk_px * 3;
                    std::thread::scope(|scope| {
                        for chunk in buf.chunks_mut(chunk_elems) {
                            scope.spawn(move || apply_lut_rgb16_slice(self, chunk, s, inv_s));
                        }
                    });
                }
            }
        }
    }
}

fn parse_triple_tokens<'a, I: Iterator<Item = &'a str>>(
    tokens: &mut I,
    line_no: usize,
    label: &str,
) -> Result<[f32; 3], ScanError> {
    let r = tokens
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .ok_or_else(|| ScanError::Protocol(format!("invalid {label} on line {line_no}")))?;
    let g = tokens
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .ok_or_else(|| ScanError::Protocol(format!("invalid {label} on line {line_no}")))?;
    let b = tokens
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .ok_or_else(|| ScanError::Protocol(format!("invalid {label} on line {line_no}")))?;
    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return Err(ScanError::Protocol(format!(
            "non-finite {label} on line {line_no}"
        )));
    }
    Ok([r, g, b])
}

#[inline]
fn sample_1d_linear(entries: &[[f32; 3]], r: f32, g: f32, b: f32) -> [f32; 3] {
    let max_idx = (entries.len() - 1) as f32;
    let interp = |v: f32, ch: usize| -> f32 {
        let pos = v * max_idx;
        let i0 = (pos as usize).min(entries.len() - 1);
        let i1 = (i0 + 1).min(entries.len() - 1);
        let f = pos - i0 as f32;
        (entries[i0][ch] + (entries[i1][ch] - entries[i0][ch]) * f).clamp(0.0, 1.0)
    };
    [interp(r, 0), interp(g, 1), interp(b, 2)]
}

/// Fast tetrahedral interpolation over a 3D RGB cube (`index = r + g * N + b * N * N`).
#[inline]
fn sample_3d_tetrahedral(
    size: usize,
    entries: &[[f32; 3]],
    r: f32,
    g: f32,
    b: f32,
) -> [f32; 3] {
    let max_f = (size - 1) as f32;
    let rf = r * max_f;
    let gf = g * max_f;
    let bf = b * max_f;

    let r0 = (rf as usize).min(size - 1);
    let g0 = (gf as usize).min(size - 1);
    let b0 = (bf as usize).min(size - 1);
    let r1 = (r0 + 1).min(size - 1);
    let g1 = (g0 + 1).min(size - 1);
    let b1 = (b0 + 1).min(size - 1);

    let dr = rf - r0 as f32;
    let dg = gf - g0 as f32;
    let db = bf - b0 as f32;

    let stride_g = size;
    let stride_b = size * size;
    let idx = |ri: usize, gi: usize, bi: usize| -> [f32; 3] {
        entries[ri + gi * stride_g + bi * stride_b]
    };

    let c000 = idx(r0, g0, b0);
    let c111 = idx(r1, g1, b1);

    let (w0, w1, w2, w3, p1, p2) = if dr >= dg {
        if dg >= db {
            // dr >= dg >= db
            (1.0 - dr, dr - dg, dg - db, db, idx(r1, g0, b0), idx(r1, g1, b0))
        } else if dr >= db {
            // dr >= db > dg
            (1.0 - dr, dr - db, db - dg, dg, idx(r1, g0, b0), idx(r1, g0, b1))
        } else {
            // db > dr >= dg
            (1.0 - db, db - dr, dr - dg, dg, idx(r0, g0, b1), idx(r1, g0, b1))
        }
    } else if db >= dg {
        // db >= dg > dr
        (1.0 - db, db - dg, dg - dr, dr, idx(r0, g0, b1), idx(r0, g1, b1))
    } else if db >= dr {
        // dg > db >= dr
        (1.0 - dg, dg - db, db - dr, dr, idx(r0, g1, b0), idx(r0, g1, b1))
    } else {
        // dg > dr > db
        (1.0 - dg, dg - dr, dr - db, db, idx(r0, g1, b0), idx(r1, g1, b0))
    };

    [
        (w0 * c000[0] + w1 * p1[0] + w2 * p2[0] + w3 * c111[0]).clamp(0.0, 1.0),
        (w0 * c000[1] + w1 * p1[1] + w2 * p2[1] + w3 * c111[1]).clamp(0.0, 1.0),
        (w0 * c000[2] + w1 * p1[2] + w2 * p2[2] + w3 * c111[2]).clamp(0.0, 1.0),
    ]
}

fn apply_lut_rgb8_slice(lut: &ColorLut, buf: &mut [u8], s: f32, inv_s: f32) {
    const INV_255: f32 = 1.0 / 255.0;
    for px in buf.chunks_exact_mut(3) {
        let r = px[0] as f32 * INV_255;
        let g = px[1] as f32 * INV_255;
        let b = px[2] as f32 * INV_255;
        let mapped = lut.sample(r, g, b);
        let ro = (r * inv_s + mapped[0] * s).clamp(0.0, 1.0);
        let go = (g * inv_s + mapped[1] * s).clamp(0.0, 1.0);
        let bo = (b * inv_s + mapped[2] * s).clamp(0.0, 1.0);
        px[0] = (ro * 255.0 + 0.5) as u8;
        px[1] = (go * 255.0 + 0.5) as u8;
        px[2] = (bo * 255.0 + 0.5) as u8;
    }
}

fn apply_lut_rgb16_slice(lut: &ColorLut, buf: &mut [u16], s: f32, inv_s: f32) {
    const INV_65535: f32 = 1.0 / 65535.0;
    for px in buf.chunks_exact_mut(3) {
        let r = px[0] as f32 * INV_65535;
        let g = px[1] as f32 * INV_65535;
        let b = px[2] as f32 * INV_65535;
        let mapped = lut.sample(r, g, b);
        let ro = (r * inv_s + mapped[0] * s).clamp(0.0, 1.0);
        let go = (g * inv_s + mapped[1] * s).clamp(0.0, 1.0);
        let bo = (b * inv_s + mapped[2] * s).clamp(0.0, 1.0);
        px[0] = (ro * 65535.0 + 0.5) as u16;
        px[1] = (go * 65535.0 + 0.5) as u16;
        px[2] = (bo * 65535.0 + 0.5) as u16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_3d_cube_and_interpolates_tetrahedrally_with_strength() {
        // 2x2x2 3D LUT that swaps R and B channels (Red varies fastest).
        let cube = "\
# Synthetic channel-swap 3D LUT
TITLE \"Swap R and B\"
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
LUT_3D_SIZE 2
0.0 0.0 0.0
0.0 0.0 1.0
0.0 1.0 0.0
0.0 1.0 1.0
1.0 0.0 0.0
1.0 0.0 1.0
1.0 1.0 0.0
1.0 1.0 1.0
";
        let lut = ColorLut::parse_cube(cube).unwrap();
        assert_eq!(lut.title.as_deref(), Some("Swap R and B"));

        // Exact swap at arbitrary interior RGB point.
        let out = lut.sample(0.25, 0.50, 0.75);
        assert!((out[0] - 0.75).abs() < 1e-5);
        assert!((out[1] - 0.50).abs() < 1e-5);
        assert!((out[2] - 0.25).abs() < 1e-5);

        // Apply at 50% strength on 8-bit image.
        let mut img = ScanImage::new_rgb8(1, 1, 300.0, (0.0, 0.0), vec![200, 100, 40]);
        lut.apply_to_image(&mut img, 0.5);
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                // Midpoint between (200, 100, 40) and (40, 100, 200) is (120, 100, 120).
                assert!((d[0] as i32 - 120).abs() <= 1);
                assert!((d[1] as i32 - 100).abs() <= 1);
                assert!((d[2] as i32 - 120).abs() <= 1);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn parses_1d_cube_and_applies_to_16bit() {
        let cube = "\
TITLE \"Invert 1D\"
LUT_1D_SIZE 3
1.0 1.0 1.0
0.5 0.5 0.5
0.0 0.0 0.0
";
        let lut = ColorLut::parse_cube(cube).unwrap();
        let mut img16 = ScanImage::new_rgb16(1, 1, 300.0, (0.0, 0.0), vec![0, 32768, 65535]);
        lut.apply_to_image(&mut img16, 1.0);
        match img16.pixels {
            ImagePixels::Rgb16(d) => {
                assert_eq!(d[0], 65535);
                assert!((d[1] as i32 - 32768).abs() <= 2);
                assert_eq!(d[2], 0);
            }
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn loads_identity_hald_clut_png() {
        // Level 2 Hald CLUT -> 8x8 PNG -> 4x4x4 cube.
        let level = 2u32;
        let w = level * level * level; // 8
        let cube = (level * level) as usize; // 4
        let mut raw = Vec::with_capacity((w * w * 3) as usize);
        for b in 0..cube {
            for g in 0..cube {
                for r in 0..cube {
                    raw.push(((r as f32 / (cube - 1) as f32) * 255.0).round() as u8);
                    raw.push(((g as f32 / (cube - 1) as f32) * 255.0).round() as u8);
                    raw.push(((b as f32 / (cube - 1) as f32) * 255.0).round() as u8);
                }
            }
        }
        let path = std::env::temp_dir().join(format!(
            "instant_scan_hald_test_{}.png",
            std::process::id()
        ));
        image::RgbImage::from_raw(w, w, raw)
            .unwrap()
            .save(&path)
            .unwrap();
        let lut = ColorLut::load_from_path(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let out = lut.sample(0.3, 0.6, 0.9);
        assert!((out[0] - 0.3).abs() < 0.02);
        assert!((out[1] - 0.6).abs() < 0.02);
        assert!((out[2] - 0.9).abs() < 0.02);
    }
}
