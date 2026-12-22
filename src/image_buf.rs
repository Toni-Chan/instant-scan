use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use image::RgbImage;
use serde::{Deserialize, Serialize};

use crate::error::ScanError;

pub const MM_PER_INCH: f64 = 25.4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitDepth {
    #[serde(rename = "8")]
    Bits8,
    #[serde(rename = "16")]
    Bits16,
}

impl BitDepth {
    pub fn bits(self) -> u8 {
        match self {
            Self::Bits8 => 8,
            Self::Bits16 => 16,
        }
    }

    pub fn from_bits(bits: u8) -> Result<Self, ScanError> {
        match bits {
            8 => Ok(Self::Bits8),
            16 => Ok(Self::Bits16),
            other => Err(ScanError::Protocol(format!("unsupported bit depth: {other}"))),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ImagePixels {
    Rgb8(Vec<u8>),
    Rgb16(Vec<u16>),
}

/// An RGB flatbed scan (full bed or cropped region) with physical millimeter calibration.
#[derive(Debug, Clone)]
pub struct ScanImage {
    pub width: u32,
    pub height: u32,
    pub dpi: f64,
    /// Top-left origin of this image on the flatbed, in millimeters.
    pub origin_mm: (f64, f64),
    pub bit_depth: BitDepth,
    pub pixels: ImagePixels,
    pub icc_profile: Option<Vec<u8>>,
}

impl ScanImage {
    pub fn new_rgb8(
        width: u32,
        height: u32,
        dpi: f64,
        origin_mm: (f64, f64),
        data: Vec<u8>,
    ) -> Self {
        debug_assert_eq!(data.len(), width as usize * height as usize * 3);
        Self {
            width,
            height,
            dpi,
            origin_mm,
            bit_depth: BitDepth::Bits8,
            pixels: ImagePixels::Rgb8(data),
            icc_profile: None,
        }
    }

    pub fn new_rgb16(
        width: u32,
        height: u32,
        dpi: f64,
        origin_mm: (f64, f64),
        data: Vec<u16>,
    ) -> Self {
        debug_assert_eq!(data.len(), width as usize * height as usize * 3);
        Self {
            width,
            height,
            dpi,
            origin_mm,
            bit_depth: BitDepth::Bits16,
            pixels: ImagePixels::Rgb16(data),
            icc_profile: None,
        }
    }

    #[inline]
    pub fn px_per_mm(&self) -> f64 {
        self.dpi / MM_PER_INCH
    }

    #[inline]
    pub fn width_mm(&self) -> f64 {
        self.width as f64 / self.px_per_mm()
    }

    #[inline]
    pub fn height_mm(&self) -> f64 {
        self.height as f64 / self.px_per_mm()
    }

    #[inline]
    pub fn mm_to_px(&self, x_mm: f64, y_mm: f64) -> (f64, f64) {
        let ppm = self.px_per_mm();
        ((x_mm - self.origin_mm.0) * ppm, (y_mm - self.origin_mm.1) * ppm)
    }

    #[inline]
    pub fn px_to_mm(&self, x_px: f64, y_px: f64) -> (f64, f64) {
        let ppm = self.px_per_mm();
        (self.origin_mm.0 + x_px / ppm, self.origin_mm.1 + y_px / ppm)
    }

    /// Read pixel `(x, y)` normalized to `[0.0, 255.0]` RGB floats (clamped to bounds).
    #[inline]
    pub fn pixel_rgb_f32(&self, x: i32, y: i32) -> [f32; 3] {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let idx = (cy * self.width as usize + cx) * 3;
        match &self.pixels {
            ImagePixels::Rgb8(buf) => [buf[idx] as f32, buf[idx + 1] as f32, buf[idx + 2] as f32],
            ImagePixels::Rgb16(buf) => [
                buf[idx] as f32 / 257.0,
                buf[idx + 1] as f32 / 257.0,
                buf[idx + 2] as f32 / 257.0,
            ],
        }
    }

    /// Read pixel `(x, y)` in raw channel range (`0..=255` for 8-bit, `0..=65535` for 16-bit).
    #[inline]
    pub fn pixel_raw_f64(&self, x: i32, y: i32) -> [f64; 3] {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let idx = (cy * self.width as usize + cx) * 3;
        match &self.pixels {
            ImagePixels::Rgb8(buf) => [buf[idx] as f64, buf[idx + 1] as f64, buf[idx + 2] as f64],
            ImagePixels::Rgb16(buf) => [buf[idx] as f64, buf[idx + 1] as f64, buf[idx + 2] as f64],
        }
    }

    /// Sample normalized RGB `[0.0, 255.0]` with bilinear interpolation at floating pixel coordinates.
    #[inline]
    pub fn sample_rgb_f32_bilinear(&self, x: f64, y: f64) -> Option<[f32; 3]> {
        if x < -0.5 || y < -0.5 || x > (self.width as f64 - 0.5) || y > (self.height as f64 - 0.5) {
            return None;
        }
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = (x - x0 as f64) as f32;
        let fy = (y - y0 as f64) as f32;

        let p00 = self.pixel_rgb_f32(x0, y0);
        let p10 = self.pixel_rgb_f32(x0 + 1, y0);
        let p01 = self.pixel_rgb_f32(x0, y0 + 1);
        let p11 = self.pixel_rgb_f32(x0 + 1, y0 + 1);

        let mut out = [0.0f32; 3];
        for c in 0..3 {
            let top = p00[c] + (p10[c] - p00[c]) * fx;
            let bot = p01[c] + (p11[c] - p01[c]) * fx;
            out[c] = top + (bot - top) * fy;
        }
        Some(out)
    }

    /// Convert to an 8-bit `image::RgbImage`.
    pub fn to_rgb8_image(&self) -> RgbImage {
        match &self.pixels {
            ImagePixels::Rgb8(buf) => RgbImage::from_raw(self.width, self.height, buf.clone())
                .expect("ScanImage buffer size mismatch"),
            ImagePixels::Rgb16(buf) => {
                let mut out = Vec::with_capacity(buf.len());
                for &v in buf {
                    out.push((v >> 8) as u8);
                }
                RgbImage::from_raw(self.width, self.height, out)
                    .expect("ScanImage buffer size mismatch")
            }
        }
    }

    /// Resample to a target DPI using area averaging (downscale) or bilinear sampling (upscale).
    pub fn resample_to_dpi(&self, target_dpi: f64) -> Self {
        if (target_dpi - self.dpi).abs() < 0.01 {
            return self.clone();
        }
        let scale = target_dpi / self.dpi;
        let new_w = ((self.width as f64 * scale).round() as u32).max(1);
        let new_h = ((self.height as f64 * scale).round() as u32).max(1);
        let actual_dpi = self.dpi * (new_w as f64 / self.width as f64);

        let inv_x = self.width as f64 / new_w as f64;
        let inv_y = self.height as f64 / new_h as f64;

        let pixels = match &self.pixels {
            ImagePixels::Rgb8(src) => {
                let mut dst = vec![0u8; new_w as usize * new_h as usize * 3];
                if inv_x > 1.2 || inv_y > 1.2 {
                    // Box/area average for clean alias-free downsampling.
                    for oy in 0..new_h {
                        let y0 = ((oy as f64 * inv_y).floor() as u32).min(self.height - 1);
                        let y1 = (((oy + 1) as f64 * inv_y).ceil() as u32).clamp(y0 + 1, self.height);
                        for ox in 0..new_w {
                            let x0 = ((ox as f64 * inv_x).floor() as u32).min(self.width - 1);
                            let x1 = (((ox + 1) as f64 * inv_x).ceil() as u32).clamp(x0 + 1, self.width);
                            let mut sum = [0u64; 3];
                            let mut count = 0u64;
                            for y in y0..y1 {
                                let row = y as usize * self.width as usize * 3;
                                for x in x0..x1 {
                                    let idx = row + x as usize * 3;
                                    sum[0] += src[idx] as u64;
                                    sum[1] += src[idx + 1] as u64;
                                    sum[2] += src[idx + 2] as u64;
                                    count += 1;
                                }
                            }
                            let didx = (oy as usize * new_w as usize + ox as usize) * 3;
                            dst[didx] = (sum[0] / count) as u8;
                            dst[didx + 1] = (sum[1] / count) as u8;
                            dst[didx + 2] = (sum[2] / count) as u8;
                        }
                    }
                } else {
                    for oy in 0..new_h {
                        let sy = (oy as f64 + 0.5) * inv_y - 0.5;
                        for ox in 0..new_w {
                            let sx = (ox as f64 + 0.5) * inv_x - 0.5;
                            let rgb = sample_bilinear_raw(self, sx, sy);
                            let didx = (oy as usize * new_w as usize + ox as usize) * 3;
                            dst[didx] = rgb[0].round().clamp(0.0, 255.0) as u8;
                            dst[didx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
                            dst[didx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
                        }
                    }
                }
                ImagePixels::Rgb8(dst)
            }
            ImagePixels::Rgb16(src) => {
                let mut dst = vec![0u16; new_w as usize * new_h as usize * 3];
                if inv_x > 1.2 || inv_y > 1.2 {
                    for oy in 0..new_h {
                        let y0 = ((oy as f64 * inv_y).floor() as u32).min(self.height - 1);
                        let y1 = (((oy + 1) as f64 * inv_y).ceil() as u32).clamp(y0 + 1, self.height);
                        for ox in 0..new_w {
                            let x0 = ((ox as f64 * inv_x).floor() as u32).min(self.width - 1);
                            let x1 = (((ox + 1) as f64 * inv_x).ceil() as u32).clamp(x0 + 1, self.width);
                            let mut sum = [0u64; 3];
                            let mut count = 0u64;
                            for y in y0..y1 {
                                let row = y as usize * self.width as usize * 3;
                                for x in x0..x1 {
                                    let idx = row + x as usize * 3;
                                    sum[0] += src[idx] as u64;
                                    sum[1] += src[idx + 1] as u64;
                                    sum[2] += src[idx + 2] as u64;
                                    count += 1;
                                }
                            }
                            let didx = (oy as usize * new_w as usize + ox as usize) * 3;
                            dst[didx] = (sum[0] / count) as u16;
                            dst[didx + 1] = (sum[1] / count) as u16;
                            dst[didx + 2] = (sum[2] / count) as u16;
                        }
                    }
                } else {
                    for oy in 0..new_h {
                        let sy = (oy as f64 + 0.5) * inv_y - 0.5;
                        for ox in 0..new_w {
                            let sx = (ox as f64 + 0.5) * inv_x - 0.5;
                            let rgb = sample_bilinear_raw(self, sx, sy);
                            let didx = (oy as usize * new_w as usize + ox as usize) * 3;
                            dst[didx] = rgb[0].round().clamp(0.0, 65535.0) as u16;
                            dst[didx + 1] = rgb[1].round().clamp(0.0, 65535.0) as u16;
                            dst[didx + 2] = rgb[2].round().clamp(0.0, 65535.0) as u16;
                        }
                    }
                }
                ImagePixels::Rgb16(dst)
            }
        };

        Self {
            width: new_w,
            height: new_h,
            dpi: actual_dpi,
            origin_mm: self.origin_mm,
            bit_depth: self.bit_depth,
            pixels,
            icc_profile: self.icc_profile.clone(),
        }
    }

    /// Exact lossless 180-degree rotation in-place with zero extra allocation.
    pub fn rotate_180_in_place(&mut self) {
        let n_px = (self.width as usize).saturating_mul(self.height as usize);
        let half = n_px / 2;
        match &mut self.pixels {
            ImagePixels::Rgb8(buf) => {
                for i in 0..half {
                    let a = i * 3;
                    let b = (n_px - 1 - i) * 3;
                    buf.swap(a, b);
                    buf.swap(a + 1, b + 1);
                    buf.swap(a + 2, b + 2);
                }
            }
            ImagePixels::Rgb16(buf) => {
                for i in 0..half {
                    let a = i * 3;
                    let b = (n_px - 1 - i) * 3;
                    buf.swap(a, b);
                    buf.swap(a + 1, b + 1);
                    buf.swap(a + 2, b + 2);
                }
            }
        }
    }

    /// Exact lossless cardinal clockwise rotation (`0`, `90`, `180`, `-90`/`270` degrees).
    pub fn rotate_cw_90_deg(&self, deg: i16) -> Self {
        let steps = (((deg as i32).rem_euclid(360) + 45) / 90) % 4;
        if steps == 0 {
            return self.clone();
        }
        if steps == 2 {
            let mut copy = self.clone();
            copy.rotate_180_in_place();
            copy.origin_mm = (0.0, 0.0);
            return copy;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let (new_w, new_h) = if steps == 2 { (w, h) } else { (h, w) };

        let pixels = match &self.pixels {
            ImagePixels::Rgb8(src) => {
                let mut dst = vec![0u8; new_w * new_h * 3];
                for sy in 0..h {
                    for sx in 0..w {
                        let (dx, dy) = match steps {
                            1 => (h - 1 - sy, sx),
                            2 => (w - 1 - sx, h - 1 - sy),
                            _ => (sy, w - 1 - sx),
                        };
                        let si = (sy * w + sx) * 3;
                        let di = (dy * new_w + dx) * 3;
                        dst[di] = src[si];
                        dst[di + 1] = src[si + 1];
                        dst[di + 2] = src[si + 2];
                    }
                }
                ImagePixels::Rgb8(dst)
            }
            ImagePixels::Rgb16(src) => {
                let mut dst = vec![0u16; new_w * new_h * 3];
                for sy in 0..h {
                    for sx in 0..w {
                        let (dx, dy) = match steps {
                            1 => (h - 1 - sy, sx),
                            2 => (w - 1 - sx, h - 1 - sy),
                            _ => (sy, w - 1 - sx),
                        };
                        let si = (sy * w + sx) * 3;
                        let di = (dy * new_w + dx) * 3;
                        dst[di] = src[si];
                        dst[di + 1] = src[si + 1];
                        dst[di + 2] = src[si + 2];
                    }
                }
                ImagePixels::Rgb16(dst)
            }
        };

        Self {
            width: new_w as u32,
            height: new_h as u32,
            dpi: self.dpi,
            origin_mm: (0.0, 0.0),
            bit_depth: self.bit_depth,
            pixels,
            icc_profile: self.icc_profile.clone(),
        }
    }

    /// Crop a pixel rectangle safely clamped to image bounds.
    pub fn crop_rect(&self, x0: u32, y0: u32, width: u32, height: u32) -> Self {
        let sx0 = x0.min(self.width.saturating_sub(1));
        let sy0 = y0.min(self.height.saturating_sub(1));
        let cw = width.max(1).min(self.width - sx0);
        let ch = height.max(1).min(self.height - sy0);
        let src_w = self.width as usize;
        let dst_w = cw as usize;
        let dst_h = ch as usize;

        let pixels = match &self.pixels {
            ImagePixels::Rgb8(src) => {
                let mut dst = vec![0u8; dst_w * dst_h * 3];
                for y in 0..dst_h {
                    let s_start = ((sy0 as usize + y) * src_w + sx0 as usize) * 3;
                    let d_start = y * dst_w * 3;
                    dst[d_start..d_start + dst_w * 3]
                        .copy_from_slice(&src[s_start..s_start + dst_w * 3]);
                }
                ImagePixels::Rgb8(dst)
            }
            ImagePixels::Rgb16(src) => {
                let mut dst = vec![0u16; dst_w * dst_h * 3];
                for y in 0..dst_h {
                    let s_start = ((sy0 as usize + y) * src_w + sx0 as usize) * 3;
                    let d_start = y * dst_w * 3;
                    dst[d_start..d_start + dst_w * 3]
                        .copy_from_slice(&src[s_start..s_start + dst_w * 3]);
                }
                ImagePixels::Rgb16(dst)
            }
        };

        Self {
            width: cw,
            height: ch,
            dpi: self.dpi,
            origin_mm: (0.0, 0.0),
            bit_depth: self.bit_depth,
            pixels,
            icc_profile: self.icc_profile.clone(),
        }
    }

    /// Resize image to exact pixel dimensions using bilinear interpolation.
    pub fn resize_exact(&self, new_w: u32, new_h: u32) -> Self {
        let nw = new_w.max(1);
        let nh = new_h.max(1);
        if nw == self.width && nh == self.height {
            return self.clone();
        }
        let scale_x = self.width as f64 / nw as f64;
        let scale_y = self.height as f64 / nh as f64;

        let pixels = match &self.pixels {
            ImagePixels::Rgb8(_) => {
                let mut dst = vec![0u8; nw as usize * nh as usize * 3];
                for y in 0..nh {
                    let sy = ((y as f64 + 0.5) * scale_y - 0.5).clamp(0.0, self.height as f64 - 1.0);
                    let row = y as usize * nw as usize * 3;
                    for x in 0..nw {
                        let sx = ((x as f64 + 0.5) * scale_x - 0.5).clamp(0.0, self.width as f64 - 1.0);
                        let p = sample_bilinear_raw(self, sx, sy);
                        let idx = row + x as usize * 3;
                        dst[idx] = p[0].round().clamp(0.0, 255.0) as u8;
                        dst[idx + 1] = p[1].round().clamp(0.0, 255.0) as u8;
                        dst[idx + 2] = p[2].round().clamp(0.0, 255.0) as u8;
                    }
                }
                ImagePixels::Rgb8(dst)
            }
            ImagePixels::Rgb16(_) => {
                let mut dst = vec![0u16; nw as usize * nh as usize * 3];
                for y in 0..nh {
                    let sy = ((y as f64 + 0.5) * scale_y - 0.5).clamp(0.0, self.height as f64 - 1.0);
                    let row = y as usize * nw as usize * 3;
                    for x in 0..nw {
                        let sx = ((x as f64 + 0.5) * scale_x - 0.5).clamp(0.0, self.width as f64 - 1.0);
                        let p = sample_bilinear_raw(self, sx, sy);
                        let idx = row + x as usize * 3;
                        dst[idx] = p[0].round().clamp(0.0, 65535.0) as u16;
                        dst[idx + 1] = p[1].round().clamp(0.0, 65535.0) as u16;
                        dst[idx + 2] = p[2].round().clamp(0.0, 65535.0) as u16;
                    }
                }
                ImagePixels::Rgb16(dst)
            }
        };

        Self {
            width: nw,
            height: nh,
            dpi: self.dpi,
            origin_mm: (0.0, 0.0),
            bit_depth: self.bit_depth,
            pixels,
            icc_profile: self.icc_profile.clone(),
        }
    }

    /// Composite `self` at `(dst_x, dst_y)` onto a solid-colored canvas of `(canvas_w, canvas_h)`.
    pub fn composite_on_solid(
        &self,
        canvas_w: u32,
        canvas_h: u32,
        dst_x: u32,
        dst_y: u32,
        bg_rgb8: [u8; 3],
    ) -> Self {
        let cw = canvas_w.max(1) as usize;
        let ch = canvas_h.max(1) as usize;
        let dx0 = dst_x as usize;
        let dy0 = dst_y as usize;
        let sw = self.width as usize;
        let sh = self.height as usize;

        let copy_w = sw.min(cw.saturating_sub(dx0));
        let copy_h = sh.min(ch.saturating_sub(dy0));

        let pixels = match &self.pixels {
            ImagePixels::Rgb8(src) => {
                let mut dst = vec![0u8; cw * ch * 3];
                for p in dst.chunks_exact_mut(3) {
                    p[0] = bg_rgb8[0];
                    p[1] = bg_rgb8[1];
                    p[2] = bg_rgb8[2];
                }
                for y in 0..copy_h {
                    let s_start = y * sw * 3;
                    let d_start = ((dy0 + y) * cw + dx0) * 3;
                    dst[d_start..d_start + copy_w * 3]
                        .copy_from_slice(&src[s_start..s_start + copy_w * 3]);
                }
                ImagePixels::Rgb8(dst)
            }
            ImagePixels::Rgb16(src) => {
                let bg16 = [
                    bg_rgb8[0] as u16 * 257,
                    bg_rgb8[1] as u16 * 257,
                    bg_rgb8[2] as u16 * 257,
                ];
                let mut dst = vec![0u16; cw * ch * 3];
                for p in dst.chunks_exact_mut(3) {
                    p[0] = bg16[0];
                    p[1] = bg16[1];
                    p[2] = bg16[2];
                }
                for y in 0..copy_h {
                    let s_start = y * sw * 3;
                    let d_start = ((dy0 + y) * cw + dx0) * 3;
                    dst[d_start..d_start + copy_w * 3]
                        .copy_from_slice(&src[s_start..s_start + copy_w * 3]);
                }
                ImagePixels::Rgb16(dst)
            }
        };

        Self {
            width: canvas_w.max(1),
            height: canvas_h.max(1),
            dpi: self.dpi,
            origin_mm: (0.0, 0.0),
            bit_depth: self.bit_depth,
            pixels,
            icc_profile: self.icc_profile.clone(),
        }
    }

    /// Encode a downscaled preview as a PNG data URL (`data:image/png;base64,...`).
    pub fn encode_png_data_url(&self, max_dim: u32) -> Result<String, ScanError> {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use image::{ColorType, ImageEncoder};

        let mut img = self.to_rgb8_image();
        let longest = img.width().max(img.height());
        if max_dim > 0 && longest > max_dim {
            let scale = max_dim as f64 / longest as f64;
            let nw = ((img.width() as f64 * scale).round() as u32).max(1);
            let nh = ((img.height() as f64 * scale).round() as u32).max(1);
            img = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
        }
        let mut buf = Vec::with_capacity((img.width() as usize * img.height() as usize).min(1 << 20));
        let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::Sub);
        encoder.write_image(img.as_raw(), img.width(), img.height(), ColorType::Rgb8.into())?;
        Ok(format!("data:image/png;base64,{}", BASE64.encode(buf)))
    }
}

fn sample_bilinear_raw(img: &ScanImage, x: f64, y: f64) -> [f64; 3] {
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let p00 = img.pixel_raw_f64(x0, y0);
    let p10 = img.pixel_raw_f64(x0 + 1, y0);
    let p01 = img.pixel_raw_f64(x0, y0 + 1);
    let p11 = img.pixel_raw_f64(x0 + 1, y0 + 1);
    let mut out = [0.0; 3];
    for c in 0..3 {
        let top = p00[c] + (p10[c] - p00[c]) * fx;
        let bot = p01[c] + (p11[c] - p01[c]) * fx;
        out[c] = top + (bot - top) * fy;
    }
    out
}
