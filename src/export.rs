//! Image exporters: PNG (8/16-bit), uncompressed TIFF (8/16-bit with DPI & ICC tags), and JPEG.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::Local;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use serde::{Deserialize, Serialize};

use crate::error::ScanError;
use crate::formats::InstantFormat;
use crate::image_buf::{BitDepth, ImagePixels, ScanImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExportFormat {
    Png,
    Tiff,
    Jpeg { quality: u8 },
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Tiff => "tiff",
            Self::Jpeg { .. } => "jpg",
        }
    }

    pub fn from_name(name: &str) -> Result<Self, ScanError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "png" => Ok(Self::Png),
            "tif" | "tiff" => Ok(Self::Tiff),
            "jpg" | "jpeg" => Ok(Self::Jpeg { quality: 92 }),
            other => Err(ScanError::Image(format!("unsupported export format: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportOptions {
    pub output_dir: PathBuf,
    pub prefix: String,
    pub format: ExportFormat,
}

/// Generate a non-overwriting path `{output_dir}/{prefix}_{YYYYMMDD}_{seq:03}_{format_id}.{ext}`.
pub fn next_output_path(
    output_dir: &Path,
    prefix: &str,
    instant_format: InstantFormat,
    export_format: ExportFormat,
    start_seq: u32,
) -> PathBuf {
    let date = Local::now().format("%Y%m%d").to_string();
    let clean_prefix: String = prefix
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let pfx = if clean_prefix.is_empty() {
        "instant"
    } else {
        &clean_prefix
    };
    let fmt_id = instant_format.id();
    let ext = export_format.ext();

    let mut seq = start_seq.max(1);
    loop {
        let candidate = output_dir.join(format!("{pfx}_{date}_{seq:03}_{fmt_id}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        seq += 1;
    }
}

/// Generate a non-overwriting companion path derived from `primary_path`,
/// e.g. `.../instant_20261220_001_polaroid_600.png` -> `.../instant_20261220_001_polaroid_600_inner.png`.
pub fn companion_output_path(primary_path: &Path, suffix: &str) -> PathBuf {
    let parent = primary_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = primary_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("scan");
    let ext = primary_path.extension().and_then(|e| e.to_str());
    let clean_suffix = suffix.trim_matches('_');

    let mut attempt = 0u32;
    loop {
        let name = if attempt == 0 {
            match ext {
                Some(e) => format!("{stem}_{clean_suffix}.{e}"),
                None => format!("{stem}_{clean_suffix}"),
            }
        } else {
            match ext {
                Some(e) => format!("{stem}_{clean_suffix}_{attempt}.{e}"),
                None => format!("{stem}_{clean_suffix}_{attempt}"),
            }
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
        attempt += 1;
    }
}

/// Save a `ScanImage` to disk in the requested format (creating `output_dir` if needed).
pub fn save_scan_image(
    img: &ScanImage,
    instant_format: InstantFormat,
    opts: &ExportOptions,
    start_seq: u32,
) -> Result<PathBuf, ScanError> {
    std::fs::create_dir_all(&opts.output_dir)?;
    let path = next_output_path(
        &opts.output_dir,
        &opts.prefix,
        instant_format,
        opts.format,
        start_seq,
    );
    write_scan_image_to_path(img, &path, opts.format)?;
    Ok(path)
}

/// Write a `ScanImage` directly to `path`.
pub fn write_scan_image_to_path(
    img: &ScanImage,
    path: &Path,
    format: ExportFormat,
) -> Result<(), ScanError> {
    match format {
        ExportFormat::Png => write_png(img, path),
        ExportFormat::Tiff => write_tiff(img, path),
        ExportFormat::Jpeg { quality } => write_jpeg(img, path, quality),
    }
}

fn write_png(img: &ScanImage, path: &Path) -> Result<(), ScanError> {
    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let encoder = PngEncoder::new_with_quality(&mut writer, CompressionType::Fast, FilterType::Sub);
    match &img.pixels {
        ImagePixels::Rgb8(buf) => {
            encoder.write_image(buf, img.width, img.height, ColorType::Rgb8.into())?;
        }
        ImagePixels::Rgb16(buf) => {
            // PNG stores 16-bit samples in big-endian byte order.
            let mut be = Vec::with_capacity(buf.len() * 2);
            for &v in buf {
                be.extend_from_slice(&v.to_be_bytes());
            }
            encoder.write_image(&be, img.width, img.height, ColorType::Rgb16.into())?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn write_jpeg(img: &ScanImage, path: &Path, quality: u8) -> Result<(), ScanError> {
    let rgb = img.to_rgb8_image();
    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let encoder = JpegEncoder::new_with_quality(&mut writer, quality.clamp(1, 100));
    encoder.write_image(rgb.as_raw(), rgb.width(), rgb.height(), ColorType::Rgb8.into())?;
    writer.flush()?;
    Ok(())
}

/// Pure-Rust little-endian uncompressed RGB TIFF writer (8-bit or 16-bit) with DPI and optional
/// embedded ICC profile (tag `34675`).
fn write_tiff(img: &ScanImage, path: &Path) -> Result<(), ScanError> {
    let w = img.width;
    let h = img.height;
    let bits: u16 = match img.bit_depth {
        BitDepth::Bits8 => 8,
        BitDepth::Bits16 => 16,
    };

    let raw_bytes: Vec<u8> = match &img.pixels {
        ImagePixels::Rgb8(buf) => buf.clone(),
        ImagePixels::Rgb16(buf) => {
            let mut out = Vec::with_capacity(buf.len() * 2);
            for &v in buf {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        }
    };

    let has_icc = img.icc_profile.as_ref().map_or(false, |p| !p.is_empty());
    let num_tags: u16 = if has_icc { 13 } else { 12 };

    let ifd_offset: u32 = 8;
    let ifd_size: u32 = 2 + (num_tags as u32) * 12 + 4;
    let mut extra_cursor: u32 = ifd_offset + ifd_size;

    // Extra data payloads placed right after IFD.
    let bps_offset = extra_cursor;
    extra_cursor += 6; // 3 x u16
    let xres_offset = extra_cursor;
    extra_cursor += 8; // rational (num, den)
    let yres_offset = extra_cursor;
    extra_cursor += 8;
    let icc_offset = if has_icc {
        let off = extra_cursor;
        let len = img.icc_profile.as_ref().unwrap().len() as u32;
        extra_cursor += len + (len & 1);
        off
    } else {
        0
    };
    let strip_offset = extra_cursor;
    let strip_bytes = raw_bytes.len() as u32;

    let dpi_num = (img.dpi * 100.0).round().max(100.0) as u32;
    let dpi_den = 100u32;

    let mut out = Vec::with_capacity(strip_offset as usize + raw_bytes.len());
    // TIFF header: little-endian ("II"), magic 42, IFD offset 8.
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&ifd_offset.to_le_bytes());

    // IFD entry count (entries MUST be sorted by ascending tag ID).
    out.extend_from_slice(&num_tags.to_le_bytes());

    let push_entry = |buf: &mut Vec<u8>, tag: u16, field_type: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&field_type.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };

    const TYPE_SHORT: u16 = 3;
    const TYPE_LONG: u16 = 4;
    const TYPE_RATIONAL: u16 = 5;
    const TYPE_UNDEFINED: u16 = 7;

    push_entry(&mut out, 256, TYPE_LONG, 1, w); // ImageWidth
    push_entry(&mut out, 257, TYPE_LONG, 1, h); // ImageLength
    push_entry(&mut out, 258, TYPE_SHORT, 3, bps_offset); // BitsPerSample
    push_entry(&mut out, 259, TYPE_SHORT, 1, 1); // Compression = uncompressed
    push_entry(&mut out, 262, TYPE_SHORT, 1, 2); // PhotometricInterpretation = RGB
    push_entry(&mut out, 273, TYPE_LONG, 1, strip_offset); // StripOffsets
    push_entry(&mut out, 277, TYPE_SHORT, 1, 3); // SamplesPerPixel = 3
    push_entry(&mut out, 278, TYPE_LONG, 1, h); // RowsPerStrip
    push_entry(&mut out, 279, TYPE_LONG, 1, strip_bytes); // StripByteCounts
    push_entry(&mut out, 282, TYPE_RATIONAL, 1, xres_offset); // XResolution
    push_entry(&mut out, 283, TYPE_RATIONAL, 1, yres_offset); // YResolution
    push_entry(&mut out, 296, TYPE_SHORT, 1, 2); // ResolutionUnit = inch
    if has_icc {
        let icc_len = img.icc_profile.as_ref().unwrap().len() as u32;
        push_entry(&mut out, 34675, TYPE_UNDEFINED, icc_len, icc_offset);
    }
    // Next IFD offset = 0.
    out.extend_from_slice(&0u32.to_le_bytes());

    // BitsPerSample [bits, bits, bits]
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    // XResolution & YResolution
    out.extend_from_slice(&dpi_num.to_le_bytes());
    out.extend_from_slice(&dpi_den.to_le_bytes());
    out.extend_from_slice(&dpi_num.to_le_bytes());
    out.extend_from_slice(&dpi_den.to_le_bytes());

    // Optional ICC profile
    if let Some(icc) = &img.icc_profile {
        if !icc.is_empty() {
            out.extend_from_slice(icc);
            if icc.len() & 1 == 1 {
                out.push(0);
            }
        }
    }

    // Strip pixel payload
    out.extend_from_slice(&raw_bytes);

    let mut file = File::create(path)?;
    file.write_all(&out)?;
    Ok(())
}
