//! Global output color adjustments (contrast and saturation) for rectified scans.

use serde::{Deserialize, Serialize};

use crate::image_buf::{ImagePixels, ScanImage};

/// Global output color adjustments applied after rectification and before export.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorAdjustments {
    /// Contrast adjustment in `-100.0..=100.0` (`0.0` = neutral, `-100` = `0.5x`, `+100` = `2.0x`).
    #[serde(default)]
    pub contrast: f32,
    /// Saturation adjustment in `-100.0..=100.0` (`-100` = grayscale, `0.0` = neutral, `+100` = `2.0x`).
    #[serde(default)]
    pub saturation: f32,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            contrast: 0.0,
            saturation: 0.0,
        }
    }
}

impl ColorAdjustments {
    pub fn clamped(self) -> Self {
        Self {
            contrast: self.contrast.clamp(-100.0, 100.0),
            saturation: self.saturation.clamp(-100.0, 100.0),
        }
    }

    pub fn is_identity(self) -> bool {
        self.contrast.abs() < 1e-4 && self.saturation.abs() < 1e-4
    }
}

/// Apply global contrast and saturation adjustments in-place to an 8-bit or 16-bit RGB `ScanImage`.
pub fn apply_color_adjustments(img: &mut ScanImage, adj: ColorAdjustments) {
    let adj = adj.clamped();
    if adj.is_identity() {
        return;
    }

    let contrast_factor = 2.0_f32.powf(adj.contrast / 100.0);
    let sat_factor = (1.0 + adj.saturation / 100.0).clamp(0.0, 2.0);

    let adjust_rgb = |r: f32, g: f32, b: f32| -> (f32, f32, f32) {
        let mut r = ((r - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);
        let mut g = ((g - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);
        let mut b = ((b - 0.5) * contrast_factor + 0.5).clamp(0.0, 1.0);

        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        r = (y + (r - y) * sat_factor).clamp(0.0, 1.0);
        g = (y + (g - y) * sat_factor).clamp(0.0, 1.0);
        b = (y + (b - y) * sat_factor).clamp(0.0, 1.0);
        (r, g, b)
    };

    match &mut img.pixels {
        ImagePixels::Rgb8(buf) => {
            for px in buf.chunks_exact_mut(3) {
                let (r, g, b) = adjust_rgb(
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                );
                px[0] = (r * 255.0).round().clamp(0.0, 255.0) as u8;
                px[1] = (g * 255.0).round().clamp(0.0, 255.0) as u8;
                px[2] = (b * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        ImagePixels::Rgb16(buf) => {
            for px in buf.chunks_exact_mut(3) {
                let (r, g, b) = adjust_rgb(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_leaves_rgb8_and_rgb16_unchanged() {
        let orig8 = vec![12u8, 128, 240, 64, 100, 180];
        let mut img8 = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), orig8.clone());
        apply_color_adjustments(&mut img8, ColorAdjustments::default());
        match img8.pixels {
            ImagePixels::Rgb8(data) => assert_eq!(data, orig8),
            _ => panic!("expected Rgb8"),
        }

        let orig16 = vec![1024u16, 32768, 64000, 5000, 20000, 50000];
        let mut img16 = ScanImage::new_rgb16(2, 1, 300.0, (0.0, 0.0), orig16.clone());
        apply_color_adjustments(&mut img16, ColorAdjustments::default());
        match img16.pixels {
            ImagePixels::Rgb16(data) => assert_eq!(data, orig16),
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn minus_100_saturation_produces_grayscale() {
        let mut img8 = ScanImage::new_rgb8(1, 1, 300.0, (0.0, 0.0), vec![220, 90, 40]);
        apply_color_adjustments(
            &mut img8,
            ColorAdjustments {
                contrast: 0.0,
                saturation: -100.0,
            },
        );
        match img8.pixels {
            ImagePixels::Rgb8(d) => {
                assert!((d[0] as i32 - d[1] as i32).abs() <= 1);
                assert!((d[1] as i32 - d[2] as i32).abs() <= 1);
            }
            _ => panic!("expected Rgb8"),
        }

        let mut img16 = ScanImage::new_rgb16(1, 1, 300.0, (0.0, 0.0), vec![55000, 18000, 9000]);
        apply_color_adjustments(
            &mut img16,
            ColorAdjustments {
                contrast: 0.0,
                saturation: -100.0,
            },
        );
        match img16.pixels {
            ImagePixels::Rgb16(d) => {
                assert!((d[0] as i32 - d[1] as i32).abs() <= 1);
                assert!((d[1] as i32 - d[2] as i32).abs() <= 1);
            }
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn positive_saturation_boosts_chroma_and_preserves_gray() {
        let mut img = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), vec![200, 120, 100, 140, 140, 140]);
        apply_color_adjustments(
            &mut img,
            ColorAdjustments {
                contrast: 0.0,
                saturation: 50.0,
            },
        );
        match img.pixels {
            ImagePixels::Rgb8(d) => {
                // Chroma (R - B) increased for colored pixel.
                assert!((d[0] as i32 - d[2] as i32) > 100);
                // Neutral gray stays neutral.
                assert_eq!(d[3], 140);
                assert_eq!(d[4], 140);
                assert_eq!(d[5], 140);
            }
            _ => panic!("expected Rgb8"),
        }
    }

    #[test]
    fn contrast_widens_and_compresses_distance_from_midpoint() {
        let mut hi = ScanImage::new_rgb8(2, 1, 300.0, (0.0, 0.0), vec![80, 80, 80, 180, 180, 180]);
        let mut lo = hi.clone();

        apply_color_adjustments(
            &mut hi,
            ColorAdjustments {
                contrast: 50.0,
                saturation: 0.0,
            },
        );
        apply_color_adjustments(
            &mut lo,
            ColorAdjustments {
                contrast: -50.0,
                saturation: 0.0,
            },
        );

        match (hi.pixels, lo.pixels) {
            (ImagePixels::Rgb8(h), ImagePixels::Rgb8(l)) => {
                assert!(h[0] < 80 && h[3] > 180, "positive contrast must widen spread");
                assert!(l[0] > 80 && l[3] < 180, "negative contrast must compress spread");
            }
            _ => panic!("expected Rgb8"),
        }
    }
}
