//! Pure-Rust ICC v2/v4 scanner input profile (`mft2` / `mft1` `A2B0`) -> sRGB transformer.
//!
//! Converts raw scanner-native RGB pixels (e.g. Epson `PERV392R.ICC`, `PERV600R.ICC`, `PERV370R.icc`)
//! into display-ready sRGB using the profile's 1D input LUTs, trilinear 3D CLUT, 1D output LUTs,
//! PCS decoding (`Lab` or `XYZ`), Bradford D50->D65 adaptation, and sRGB companding.

use std::sync::OnceLock;

use crate::image_buf::{ImagePixels, ScanImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PcsKind {
    Lab,
    Xyz,
}

/// Parsed 3-channel scanner-to-sRGB transform built from an ICC `A2B0` (or `A2B1`) `mft2`/`mft1` tag.
#[derive(Debug, Clone)]
pub struct ScannerIccTransform {
    pcs: PcsKind,
    is_16bit: bool,
    grid: usize,
    in_luts: [Vec<f32>; 3],
    in_luts_u8: [[f32; 256]; 3],
    clut: Vec<f32>,
    out_luts: [Vec<f32>; 3],
}

fn build_u8_in_luts(in_luts: &[Vec<f32>; 3]) -> [[f32; 256]; 3] {
    let mut out = [[0.0f32; 256]; 3];
    for ch in 0..3 {
        for b in 0..256 {
            out[ch][b] = interp_1d(&in_luts[ch], b as f32 / 255.0);
        }
    }
    out
}

impl ScannerIccTransform {
    /// Parse an ICC input profile from raw bytes. Returns `None` if unsupported or malformed.
    pub fn from_icc_bytes(data: &[u8]) -> Option<Self> {
        if data.len() < 132 {
            return None;
        }
        if &data[16..20] != b"RGB " {
            return None;
        }
        let pcs = match &data[20..24] {
            b"Lab " => PcsKind::Lab,
            b"XYZ " => PcsKind::Xyz,
            _ => return None,
        };

        let tag_count = u32::from_be_bytes([data[128], data[129], data[130], data[131]]) as usize;
        if 132usize.checked_add(tag_count.checked_mul(12)?)? > data.len() {
            return None;
        }

        let mut a2b0_slice = None;
        let mut a2b1_slice = None;
        for i in 0..tag_count {
            let base = 132 + i * 12;
            let sig = &data[base..base + 4];
            let off = u32::from_be_bytes([data[base + 4], data[base + 5], data[base + 6], data[base + 7]]) as usize;
            let sz = u32::from_be_bytes([data[base + 8], data[base + 9], data[base + 10], data[base + 11]]) as usize;
            let end = off.checked_add(sz)?;
            if end > data.len() {
                continue;
            }
            if sig == b"A2B0" {
                a2b0_slice = Some(&data[off..end]);
            } else if sig == b"A2B1" {
                a2b1_slice = Some(&data[off..end]);
            }
        }

        let tag = a2b0_slice.or(a2b1_slice)?;
        if tag.len() < 52 {
            return None;
        }
        let tag_type = &tag[0..4];
        let in_ch = tag[8] as usize;
        let out_ch = tag[9] as usize;
        let grid = tag[10] as usize;
        if in_ch != 3 || out_ch != 3 || !(2..=65).contains(&grid) {
            return None;
        }

        let clut_samples = grid.checked_mul(grid)?.checked_mul(grid)?.checked_mul(3)?;

        match tag_type {
            b"mft2" => {
                let in_entries = u16::from_be_bytes([tag[48], tag[49]]) as usize;
                let out_entries = u16::from_be_bytes([tag[50], tag[51]]) as usize;
                if in_entries < 2 || out_entries < 2 {
                    return None;
                }
                let in_total = 3usize.checked_mul(in_entries)?;
                let out_total = 3usize.checked_mul(out_entries)?;
                let total_u16 = in_total.checked_add(clut_samples)?.checked_add(out_total)?;
                let needed_bytes = 52usize.checked_add(total_u16.checked_mul(2)?)?;
                if tag.len() < needed_bytes {
                    return None;
                }

                let mut pos = 52usize;
                let read_u16_vec = |pos: &mut usize, count: usize| -> Vec<f32> {
                    let mut v = Vec::with_capacity(count);
                    for _ in 0..count {
                        let raw = u16::from_be_bytes([tag[*pos], tag[*pos + 1]]);
                        v.push(raw as f32 / 65535.0);
                        *pos += 2;
                    }
                    v
                };

                let in_luts = [
                    read_u16_vec(&mut pos, in_entries),
                    read_u16_vec(&mut pos, in_entries),
                    read_u16_vec(&mut pos, in_entries),
                ];
                let clut = read_u16_vec(&mut pos, clut_samples);
                let out_luts = [
                    read_u16_vec(&mut pos, out_entries),
                    read_u16_vec(&mut pos, out_entries),
                    read_u16_vec(&mut pos, out_entries),
                ];

                let in_luts_u8 = build_u8_in_luts(&in_luts);
                Some(Self {
                    pcs,
                    is_16bit: true,
                    grid,
                    in_luts,
                    in_luts_u8,
                    clut,
                    out_luts,
                })
            }
            b"mft1" => {
                let in_entries = 256usize;
                let out_entries = 256usize;
                let total_u8 = (3 * in_entries)
                    .checked_add(clut_samples)?
                    .checked_add(3 * out_entries)?;
                let needed_bytes = 48usize.checked_add(total_u8)?;
                if tag.len() < needed_bytes {
                    return None;
                }

                let mut pos = 48usize;
                let read_u8_vec = |pos: &mut usize, count: usize| -> Vec<f32> {
                    let v = tag[*pos..*pos + count]
                        .iter()
                        .map(|&b| b as f32 / 255.0)
                        .collect();
                    *pos += count;
                    v
                };

                let in_luts = [
                    read_u8_vec(&mut pos, in_entries),
                    read_u8_vec(&mut pos, in_entries),
                    read_u8_vec(&mut pos, in_entries),
                ];
                let clut = read_u8_vec(&mut pos, clut_samples);
                let out_luts = [
                    read_u8_vec(&mut pos, out_entries),
                    read_u8_vec(&mut pos, out_entries),
                    read_u8_vec(&mut pos, out_entries),
                ];

                let in_luts_u8 = build_u8_in_luts(&in_luts);
                Some(Self {
                    pcs,
                    is_16bit: false,
                    grid,
                    in_luts,
                    in_luts_u8,
                    clut,
                    out_luts,
                })
            }
            _ => None,
        }
    }

    /// Transform 8-bit scanner RGB `[0..=255]` directly using precomputed 8-bit input LUTs.
    #[inline]
    pub fn transform_rgb8(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let (sr, sg, sb) = self.transform_mapped(
            self.in_luts_u8[0][r as usize],
            self.in_luts_u8[1][g as usize],
            self.in_luts_u8[2][b as usize],
        );
        [
            (sr * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
            (sg * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
            (sb * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
        ]
    }

    /// Transform normalized scanner RGB `[0.0, 1.0]` into normalized sRGB `[0.0, 1.0]`.
    #[inline]
    pub fn transform_rgb(&self, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
        let v0 = interp_1d(&self.in_luts[0], r);
        let v1 = interp_1d(&self.in_luts[1], g);
        let v2 = interp_1d(&self.in_luts[2], b);
        self.transform_mapped(v0, v1, v2)
    }

    #[inline]
    fn transform_mapped(&self, v0: f32, v1: f32, v2: f32) -> (f32, f32, f32) {

        let g_max = (self.grid - 1) as f32;
        let p0 = (v0 * g_max).clamp(0.0, g_max);
        let p1 = (v1 * g_max).clamp(0.0, g_max);
        let p2 = (v2 * g_max).clamp(0.0, g_max);

        let max_i = self.grid - 2;
        let i0 = (p0 as usize).min(max_i);
        let i1 = (p1 as usize).min(max_i);
        let i2 = (p2 as usize).min(max_i);
        let f0 = p0 - i0 as f32;
        let f1 = p1 - i1 as f32;
        let f2 = p2 - i2 as f32;

        let stride_g = self.grid * 3;
        let stride_r = self.grid * stride_g;
        let base000 = i0 * stride_r + i1 * stride_g + i2 * 3;

        let mut pcs_n = [0.0f32; 3];
        for c in 0..3 {
            let c000 = self.clut[base000 + c];
            let c001 = self.clut[base000 + 3 + c];
            let c010 = self.clut[base000 + stride_g + c];
            let c011 = self.clut[base000 + stride_g + 3 + c];
            let c100 = self.clut[base000 + stride_r + c];
            let c101 = self.clut[base000 + stride_r + 3 + c];
            let c110 = self.clut[base000 + stride_r + stride_g + c];
            let c111 = self.clut[base000 + stride_r + stride_g + 3 + c];

            let c00 = c000 + (c001 - c000) * f2;
            let c01 = c010 + (c011 - c010) * f2;
            let c10 = c100 + (c101 - c100) * f2;
            let c11 = c110 + (c111 - c110) * f2;
            let c0 = c00 + (c01 - c00) * f1;
            let c1 = c10 + (c11 - c10) * f1;
            pcs_n[c] = c0 + (c1 - c0) * f0;
        }

        let o0 = interp_1d(&self.out_luts[0], pcs_n[0]);
        let o1 = interp_1d(&self.out_luts[1], pcs_n[1]);
        let o2 = interp_1d(&self.out_luts[2], pcs_n[2]);

        let (x, y, z) = match self.pcs {
            PcsKind::Lab => {
                let (l, a, b_val) = if self.is_16bit {
                    (
                        o0 * (65535.0 / 65280.0) * 100.0,
                        o1 * (65535.0 / 256.0) - 128.0,
                        o2 * (65535.0 / 256.0) - 128.0,
                    )
                } else {
                    (o0 * 100.0, o1 * 255.0 - 128.0, o2 * 255.0 - 128.0)
                };
                lab_to_xyz_d50(l, a, b_val)
            }
            PcsKind::Xyz => {
                let scale = if self.is_16bit {
                    65535.0 / 32768.0
                } else {
                    255.0 / 128.0
                };
                (o0 * scale, o1 * scale, o2 * scale)
            }
        };

        // Combined Bradford D50->D65 + XYZ->linear sRGB matrix.
        let rl = 3.1338561 * x - 1.6168667 * y - 0.4906146 * z;
        let gl = -0.9787684 * x + 1.9161415 * y + 0.0334540 * z;
        let bl = 0.0719453 * x - 0.2289914 * y + 1.4052427 * z;

        (linear_to_srgb(rl), linear_to_srgb(gl), linear_to_srgb(bl))
    }
}

#[inline]
fn interp_1d(lut: &[f32], x: f32) -> f32 {
    let max_idx = (lut.len() - 1) as f32;
    let t = (x.clamp(0.0, 1.0)) * max_idx;
    let i = t as usize;
    let i1 = (i + 1).min(lut.len() - 1);
    let f = t - i as f32;
    lut[i] + (lut[i1] - lut[i]) * f
}

#[inline]
fn lab_to_xyz_d50(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;
    const DELTA: f32 = 6.0 / 29.0;
    const THREE_DELTA_SQ: f32 = 3.0 * DELTA * DELTA;
    const FOUR_29: f32 = 4.0 / 29.0;

    let finv = |t: f32| {
        if t > DELTA {
            t * t * t
        } else {
            THREE_DELTA_SQ * (t - FOUR_29)
        }
    };
    (0.96422 * finv(fx), 1.0 * finv(fy), 0.82521 * finv(fz))
}

const SRGB_LUT_STEPS: usize = 4096;

fn srgb_encode_lut() -> &'static [f32; SRGB_LUT_STEPS + 1] {
    static LUT: OnceLock<Box<[f32; SRGB_LUT_STEPS + 1]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = Box::new([0.0f32; SRGB_LUT_STEPS + 1]);
        for (i, slot) in table.iter_mut().enumerate() {
            let u = i as f32 / SRGB_LUT_STEPS as f32;
            *slot = if u <= 0.0031308 {
                12.92 * u
            } else {
                1.055 * u.powf(1.0 / 2.4) - 0.055
            };
        }
        table
    })
}

#[inline]
fn linear_to_srgb(u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    if u <= 0.0031308 {
        return 12.92 * u;
    }
    let lut = srgb_encode_lut();
    let t = u * SRGB_LUT_STEPS as f32;
    let i = (t as usize).min(SRGB_LUT_STEPS - 1);
    let f = t - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * f
}

/// Apply the image's attached scanner ICC profile in-place to convert pixels to sRGB.
/// Clears `img.icc_profile` on success so downstream exporters never double-tag sRGB data.
pub fn apply_scanner_icc_to_srgb(img: &mut ScanImage) -> bool {
    let transform = match img.icc_profile.as_deref() {
        Some(bytes) => match ScannerIccTransform::from_icc_bytes(bytes) {
            Some(t) => t,
            None => return false,
        },
        None => return false,
    };

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16);

    match &mut img.pixels {
        ImagePixels::Rgb8(buf) => {
            let px_count = buf.len() / 3;
            if threads > 1 && px_count >= 65_536 {
                let chunk_bytes = ((px_count.div_ceil(threads)) * 3).max(3);
                let tf = &transform;
                std::thread::scope(|s| {
                    for chunk in buf.chunks_mut(chunk_bytes) {
                        s.spawn(move || {
                            for px in chunk.chunks_exact_mut(3) {
                                let out = tf.transform_rgb8(px[0], px[1], px[2]);
                                px[0] = out[0];
                                px[1] = out[1];
                                px[2] = out[2];
                            }
                        });
                    }
                });
            } else {
                for px in buf.chunks_exact_mut(3) {
                    let out = transform.transform_rgb8(px[0], px[1], px[2]);
                    px[0] = out[0];
                    px[1] = out[1];
                    px[2] = out[2];
                }
            }
        }
        ImagePixels::Rgb16(buf) => {
            let px_count = buf.len() / 3;
            if threads > 1 && px_count >= 65_536 {
                let chunk_samples = ((px_count.div_ceil(threads)) * 3).max(3);
                let tf = &transform;
                std::thread::scope(|s| {
                    for chunk in buf.chunks_mut(chunk_samples) {
                        s.spawn(move || {
                            for px in chunk.chunks_exact_mut(3) {
                                let (r, g, b) = tf.transform_rgb(
                                    px[0] as f32 / 65535.0,
                                    px[1] as f32 / 65535.0,
                                    px[2] as f32 / 65535.0,
                                );
                                px[0] = (r * 65535.0).round().clamp(0.0, 65535.0) as u16;
                                px[1] = (g * 65535.0).round().clamp(0.0, 65535.0) as u16;
                                px[2] = (b * 65535.0).round().clamp(0.0, 65535.0) as u16;
                            }
                        });
                    }
                });
            } else {
                for px in buf.chunks_exact_mut(3) {
                    let (r, g, b) = transform.transform_rgb(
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

    img.icc_profile = None;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_mft2_lab_icc() -> Vec<u8> {
        let grid = 2usize;
        let in_entries = 2usize;
        let out_entries = 2usize;

        // Build mft2 tag: identity input/output LUTs, 2x2x2 CLUT mapping black->L=0, white->L=100, neutral a=b=0.
        let mut tag = Vec::new();
        tag.extend_from_slice(b"mft2");
        tag.extend_from_slice(&[0u8; 4]);
        tag.push(3); // in_ch
        tag.push(3); // out_ch
        tag.push(grid as u8);
        tag.push(0); // pad
        // Identity 3x3 matrix (s15Fixed16Number)
        let mat: [i32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 65536];
        for m in mat {
            tag.extend_from_slice(&m.to_be_bytes());
        }
        tag.extend_from_slice(&(in_entries as u16).to_be_bytes());
        tag.extend_from_slice(&(out_entries as u16).to_be_bytes());
        // Input LUTs: [0, 65535] for R, G, B
        for _ in 0..3 {
            tag.extend_from_slice(&0u16.to_be_bytes());
            tag.extend_from_slice(&65535u16.to_be_bytes());
        }
        // CLUT (2x2x2): simple grayscale Lab from luminance of grid corner.
        for ri in 0..2 {
            for gi in 0..2 {
                for bi in 0..2 {
                    let l_norm = 0.2126 * ri as f32 + 0.7152 * gi as f32 + 0.0722 * bi as f32;
                    let l_u16 = (l_norm * 65280.0).round() as u16;
                    let ab_u16 = 32768u16; // a=0, b=0
                    tag.extend_from_slice(&l_u16.to_be_bytes());
                    tag.extend_from_slice(&ab_u16.to_be_bytes());
                    tag.extend_from_slice(&ab_u16.to_be_bytes());
                }
            }
        }
        // Output LUTs: [0, 65535] for L, a, b
        for _ in 0..3 {
            tag.extend_from_slice(&0u16.to_be_bytes());
            tag.extend_from_slice(&65535u16.to_be_bytes());
        }

        let mut icc = vec![0u8; 144];
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"Lab ");
        icc[128..132].copy_from_slice(&1u32.to_be_bytes());
        icc[132..136].copy_from_slice(b"A2B0");
        icc[136..140].copy_from_slice(&144u32.to_be_bytes());
        icc[140..144].copy_from_slice(&(tag.len() as u32).to_be_bytes());
        icc.extend_from_slice(&tag);
        let total_len = icc.len() as u32;
        icc[0..4].copy_from_slice(&total_len.to_be_bytes());
        icc
    }

    #[test]
    fn parses_synthetic_mft2_and_clears_icc_after_apply() {
        let icc = build_synthetic_mft2_lab_icc();
        let mut img = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), vec![0, 0, 0, 255, 255, 255]);
        img.icc_profile = Some(icc);
        assert!(apply_scanner_icc_to_srgb(&mut img));
        assert!(img.icc_profile.is_none());
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                assert!(d[0] <= 2 && d[1] <= 2 && d[2] <= 2, "black stayed dark: {:?}", &d[0..3]);
                assert!(d[3] >= 253 && d[4] >= 253 && d[5] >= 253, "white stayed bright: {:?}", &d[3..6]);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn macos_v392r_icc_lifts_midtones_when_installed() {
        let path = std::path::Path::new("/Library/ColorSync/Profiles/PERV392R.ICC");
        if !path.is_file() {
            return;
        }
        let bytes = std::fs::read(path).expect("read PERV392R.ICC");
        let xform = ScannerIccTransform::from_icc_bytes(&bytes).expect("parse PERV392R.ICC");

        let (sr, sg, sb) = xform.transform_rgb(128.0 / 255.0, 92.0 / 255.0, 80.0 / 255.0);
        let (sr8, sg8, sb8) = (sr * 255.0, sg * 255.0, sb * 255.0);
        assert!(
            sr8 > 150.0 && sg8 > 110.0 && sb8 > 90.0,
            "expected skin highlight lift, got ({sr8:.1}, {sg8:.1}, {sb8:.1})"
        );

        let (wr, wg, wb) = xform.transform_rgb(252.0 / 255.0, 253.0 / 255.0, 253.0 / 255.0);
        let (wr8, wg8, wb8) = (wr * 255.0, wg * 255.0, wb * 255.0);
        assert!(
            wr8 >= 248.0 && wg8 >= 250.0 && wb8 >= 249.0,
            "expected white lid preserved, got ({wr8:.1}, {wg8:.1}, {wb8:.1})"
        );
    }
}
