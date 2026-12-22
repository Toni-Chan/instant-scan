//! Pure-Rust Epson ESC/I & FS/I reflective flatbed protocol state machine.
//!
//! Runs over any bidirectional [`EsciChannel`] — either a native macOS Epson
//! `Interpreter *.bundle` (`INTWrite`/`INTRead`), a raw USB transport, or an
//! in-memory mock for offline testing.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::ScanError;
use crate::image_buf::{BitDepth, ScanImage, MM_PER_INCH};
use crate::scanner::ScanRequest;

pub const ESC: u8 = 0x1B;
pub const FS: u8 = 0x1C;
pub const ACK: u8 = 0x06;
pub const NAK: u8 = 0x15;
pub const STX: u8 = 0x02;
pub const CAN: u8 = 0x18;

/// Bidirectional byte stream carrying ESC/I commands and image blocks.
pub trait EsciChannel: Send {
    fn write(&mut self, data: &[u8]) -> Result<(), ScanError>;
    fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError>;
}

/// Capabilities reported by `FS I` (extended identity) or `ESC I` (classic identity).
#[derive(Debug, Clone, PartialEq)]
pub struct EsciIdentity {
    pub optical_dpi: u32,
    pub max_x_px: u32,
    pub max_y_px: u32,
    pub bed_width_mm: f64,
    pub bed_height_mm: f64,
    pub extended_commands: bool,
    pub model_name: String,
}

impl EsciIdentity {
    pub fn default_v600() -> Self {
        Self {
            optical_dpi: 6400,
            max_x_px: 54400,
            max_y_px: 74880,
            bed_width_mm: 215.9,
            bed_height_mm: 297.18,
            extended_commands: true,
            model_name: "EPSON Perfection V600".to_string(),
        }
    }
}

pub struct EsciSession<C: EsciChannel> {
    channel: C,
    trace: bool,
    desynced: bool,
    v370_gamma_uploaded: bool,
}

impl<C: EsciChannel> EsciSession<C> {
    pub fn new(channel: C) -> Self {
        let trace = std::env::var("INSTANT_SCAN_ESCI_TRACE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        Self {
            channel,
            trace,
            desynced: false,
            v370_gamma_uploaded: false,
        }
    }

    pub fn into_inner(self) -> C {
        self.channel
    }

    pub fn channel_mut(&mut self) -> &mut C {
        &mut self.channel
    }

    fn write_traced(&mut self, data: &[u8]) -> Result<(), ScanError> {
        if self.trace {
            let preview: String = data
                .iter()
                .take(24)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("[esci OUT {}B] {preview}", data.len());
        }
        self.channel.write(data)
    }

    /// Read exact number of bytes into `buf` (handles short reads).
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
        let mut offset = 0;
        while offset < buf.len() {
            self.channel.read(&mut buf[offset..])?;
            // EsciChannel::read fills the provided slice or returns an error.
            offset = buf.len();
        }
        if self.trace {
            let preview: String = buf
                .iter()
                .take(24)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("[esci IN  {}B] {preview}", buf.len());
        }
        Ok(())
    }

    fn expect_ack(&mut self, cmd_name: &str) -> Result<u8, ScanError> {
        let mut b = [0u8; 1];
        self.read_exact(&mut b)?;
        if b[0] == ACK {
            Ok(ACK)
        } else if b[0] == NAK {
            Err(ScanError::Protocol(format!("{cmd_name}: device returned NAK (0x15)")))
        } else {
            Err(ScanError::Protocol(format!(
                "{cmd_name}: expected ACK (0x06), got 0x{:02X}",
                b[0]
            )))
        }
    }

    /// Reset the scanner (`ESC @`).
    pub fn reset(&mut self) -> Result<(), ScanError> {
        self.write_traced(&[ESC, b'@'])?;
        self.expect_ack("ESC @")?;
        self.desynced = false;
        self.v370_gamma_uploaded = false;
        Ok(())
    }

    /// Query extended identity via `FS I` (80-byte direct reply starting with `"D"`/`"D2"`),
    /// or 14-byte STX-framed reply, falling back to classic `ESC I` on NAK.
    pub fn identify(&mut self) -> Result<EsciIdentity, ScanError> {
        self.write_traced(&[FS, b'I'])?;
        // Standard Epson Interpreter FS I returns an 80-byte block in a single INTRead call.
        // Fall back to reading 1 byte if a mock/device rejects the 80-byte read.
        let mut payload = [0u8; 80];
        if self.read_exact(&mut payload).is_ok() {
            if payload[0] == b'D' {
                return parse_fs_i_payload(&payload);
            }
            if payload[0] == NAK {
                return self.identify_classic();
            }
            if payload[0] == STX {
                return parse_fs_i_payload(&payload[14..]);
            }
            return Err(ScanError::Protocol(format!(
                "FS I: unexpected response byte 0x{:02X}",
                payload[0]
            )));
        }

        // Single-byte fallback (e.g. framed mock returning NAK or short STX header).
        let mut first = [0u8; 1];
        self.read_exact(&mut first)?;
        if first[0] == NAK {
            return self.identify_classic();
        }
        Err(ScanError::Protocol(format!(
            "FS I: unexpected response byte 0x{:02X}",
            first[0]
        )))
    }

    fn identify_classic(&mut self) -> Result<EsciIdentity, ScanError> {
        self.channel.write(&[ESC, b'I'])?;
        let mut hdr = [0u8; 4];
        self.read_exact(&mut hdr)?;
        if hdr[0] != STX {
            return Err(ScanError::Protocol(format!(
                "ESC I: expected STX (0x02), got 0x{:02X}",
                hdr[0]
            )));
        }
        let payload_len = u16::from_le_bytes([hdr[2], hdr[3]]) as usize;
        if payload_len < 10 || payload_len > 1024 {
            return Err(ScanError::Protocol(format!(
                "ESC I: invalid payload length {payload_len}"
            )));
        }
        let mut payload = vec![0u8; payload_len];
        self.read_exact(&mut payload)?;

        // Classic ESC I: [cmd_level(2), res_pairs..., 0x41 ('A'), max_x_le(2), max_y_le(2)]
        let mut optical_dpi = 300u32;
        let mut max_x = 2550u32;
        let mut max_y = 3510u32;
        if let Some(pos) = payload.iter().position(|&b| b == b'A') {
            if pos + 5 <= payload.len() {
                max_x = u16::from_le_bytes([payload[pos + 1], payload[pos + 2]]) as u32;
                max_y = u16::from_le_bytes([payload[pos + 3], payload[pos + 4]]) as u32;
            }
            if pos >= 4 {
                let mut i = 2;
                while i + 2 <= pos && payload[i] == b'R' {
                    let r = u16::from_le_bytes([payload[i + 1], payload[i + 2]]) as u32;
                    if r > optical_dpi {
                        optical_dpi = r;
                    }
                    i += 3;
                }
            }
        }
        let bed_width_mm = (max_x as f64 / optical_dpi as f64) * MM_PER_INCH;
        let bed_height_mm = (max_y as f64 / optical_dpi as f64) * MM_PER_INCH;
        Ok(EsciIdentity {
            optical_dpi,
            max_x_px: max_x,
            max_y_px: max_y,
            bed_width_mm,
            bed_height_mm,
            extended_commands: false,
            model_name: "EPSON ESC/I Scanner".to_string(),
        })
    }

    /// Perform a reflective flatbed scan using extended `FS W`/`FS G`, falling back to
    /// classic `ESC R`/`ESC A`/`ESC C`/`ESC D`/`ESC g`/`ESC G` if `FS W` returns NAK.
    pub fn scan_reflective(
        &mut self,
        req: &ScanRequest,
        id: &EsciIdentity,
    ) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_reflective_cancellable(req, id, &never)
    }

    /// Perform a reflective flatbed scan with cooperative cancellation.
    /// When `cancel` becomes true, sends `CAN` (`0x18`) mid-stream, discards partial data,
    /// and returns `Err(ScanError::Cancelled)`.
    pub fn scan_reflective_cancellable(
        &mut self,
        req: &ScanRequest,
        id: &EsciIdentity,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.scan_reflective_with_progress(req, id, cancel, &mut |_| {})
    }

    /// Perform a reflective flatbed scan with cooperative cancellation and block-level progress (`0.0..=1.0`).
    pub fn scan_reflective_with_progress(
        &mut self,
        req: &ScanRequest,
        id: &EsciIdentity,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        if self.desynced {
            return Err(ScanError::Protocol(
                "scanner stream desynced after previous error — reconnect scanner".into(),
            ));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let clamped = req.rect_mm.clamp_to_bed(id.bed_width_mm, id.bed_height_mm)?;
        let requested_dpi = req.dpi.max(50);
        // Hardware ESC/I interpreters (e.g. V39 II Interpreter 282) only accept discrete optical
        // resolutions (300, 600, 1200, 2400, 4800). Scan at the lowest supported hardware DPI
        // >= requested_dpi, then downsample cleanly in software if needed.
        let v370 = is_v370_family(id);
        let hw_dpi = select_hardware_dpi(requested_dpi, id);
        let px_per_mm = hw_dpi as f64 / MM_PER_INCH;
        let x_px = (clamped.x_mm * px_per_mm).round() as u32;
        let y_px = (clamped.y_mm * px_per_mm).round() as u32;
        let (max_w_px, max_h_px) = if v370 {
            (
                (id.bed_width_mm * px_per_mm + 1e-6).floor() as u32,
                (id.bed_height_mm * px_per_mm + 1e-6).floor() as u32,
            )
        } else {
            (
                (id.bed_width_mm * px_per_mm).floor() as u32,
                (id.bed_height_mm * px_per_mm).floor() as u32,
            )
        };
        // Epson ESC_A requires width aligned to a multiple of 8 pixels for 8-bit/RGB on hardware
        // (except V370 / esxw2ud.dll, which scans exact widths like 850x1170 at 100 DPI).
        let raw_w = (clamped.width_mm * px_per_mm).round().max(1.0) as u32;
        let w_px = if !v370 && id.optical_dpi >= 600 && raw_w >= 8 {
            (raw_w & !7).min(max_w_px & !7).max(8)
        } else {
            raw_w.min(max_w_px).max(1)
        };
        let h_px = (clamped.height_mm * px_per_mm).round().max(1.0) as u32;
        let mut h_px = h_px.min(max_h_px.saturating_sub(y_px)).max(1);
        if v370
            && req.preview
            && req.bit_depth == BitDepth::Bits8
            && hw_dpi == 100
            && x_px == 0
            && y_px == 0
            && w_px == 850
            && h_px == 1170
            && env_flag_default("INSTANT_SCAN_V370_FAST_PREVIEW", true)
        {
            // Match EsxuinDD.dll:0x1001e6d0 exact hardware fast-preview dimensions (0x352 x 0x491),
            // which uses 1E 68 + 1E 48 to sweep the bed immediately without 64-line calibration.
            h_px = 1169;
        }
        let x_px = x_px.min(max_w_px.saturating_sub(w_px));
        let origin_mm = (x_px as f64 / px_per_mm, y_px as f64 / px_per_mm);

        let mut img = if id.extended_commands {
            if v370 {
                // Do not send `ESC @` before every pass: `open_model` already resets once on
                // connect, and resetting between strips wipes EsxuinDD.dll's shading cache.
                self.query_extended_status()?;
                if !self.v370_gamma_uploaded {
                    self.upload_identity_gamma_channel(b'R')?;
                    self.upload_identity_gamma_channel(b'G')?;
                    self.upload_identity_gamma_channel(b'B')?;
                    self.v370_gamma_uploaded = true;
                }
            } else if id.optical_dpi >= 600 {
                self.upload_identity_gamma()?;
            }
            let params = build_fs_w_params_for_identity(
                id,
                hw_dpi,
                x_px,
                y_px,
                w_px,
                h_px,
                req.bit_depth,
                req.preview,
            );
            self.write_traced(&[FS, b'W'])?;
            let mut reply = [0u8; 1];
            self.read_exact(&mut reply)?;
            if reply[0] == ACK {
                self.write_traced(&params)?;
                let mut ack2 = [0u8; 1];
                self.read_exact(&mut ack2)?;
                if ack2[0] == ACK {
                    if v370 {
                        self.query_extended_status()?;
                    }
                    self.read_fs_g_image(
                        w_px,
                        h_px,
                        hw_dpi as f64,
                        origin_mm,
                        req.bit_depth,
                        cancel,
                        on_progress,
                    )?
                } else if ack2[0] == NAK {
                    self.scan_classic(
                        hw_dpi,
                        x_px,
                        y_px,
                        w_px,
                        h_px,
                        origin_mm,
                        req.bit_depth,
                        req.preview,
                        cancel,
                        on_progress,
                    )?
                } else {
                    return Err(ScanError::Protocol(format!(
                        "FS W params: unexpected reply 0x{:02X}",
                        ack2[0]
                    )));
                }
            } else if reply[0] == NAK {
                self.scan_classic(
                    hw_dpi,
                    x_px,
                    y_px,
                    w_px,
                    h_px,
                    origin_mm,
                    req.bit_depth,
                    req.preview,
                    cancel,
                    on_progress,
                )?
            } else {
                return Err(ScanError::Protocol(format!(
                    "FS W: unexpected reply 0x{:02X}",
                    reply[0]
                )));
            }
        } else {
            self.scan_classic(
                hw_dpi,
                x_px,
                y_px,
                w_px,
                h_px,
                origin_mm,
                req.bit_depth,
                req.preview,
                cancel,
                on_progress,
            )?
        };

        if requested_dpi < hw_dpi {
            img = img.resample_to_dpi(requested_dpi as f64);
        }
        Ok(img)
    }

    /// Query extended scanner status (`FS F`, 16 bytes), polling while warm-up bit `0x02` is set
    /// (matching `esxw2ud.dll:0x18000fd6b` and `0x18000f2b0`).
    fn query_extended_status(&mut self) -> Result<[u8; 16], ScanError> {
        let mut status = [0u8; 16];
        for _ in 0..30 {
            self.write_traced(&[FS, b'F'])?;
            self.read_exact(&mut status)?;
            if (status[0] & 0x02) == 0 {
                return Ok(status);
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Ok(status)
    }

    /// Upload an identity 8-bit gamma LUT for all channels (`ESC z` with `'M'` = 0x4D).
    /// Required before `FS W` on `Interpreter 282` (V39 II) to populate its internal
    /// `0x1e7370` RGB gamma shadow buffer so `CalcGammaTblS` does not zero G/B LUTs.
    /// Tolerates NAK cleanly for scanners/mocks that do not implement `ESC z`.
    fn upload_identity_gamma(&mut self) -> Result<(), ScanError> {
        self.upload_identity_gamma_channel(b'M')
    }

    /// Upload an identity 8-bit gamma LUT for the given `ESC z` channel selector (`'M'`, `'R'`, `'G'`, `'B'`).
    fn upload_identity_gamma_channel(&mut self, channel: u8) -> Result<(), ScanError> {
        self.write_traced(&[ESC, b'z'])?;
        let mut ack = [0u8; 1];
        self.read_exact(&mut ack)?;
        if ack[0] == NAK {
            return Ok(());
        }
        if ack[0] != ACK {
            return Err(ScanError::Protocol(format!(
                "ESC z: expected ACK (0x06), got 0x{:02X}",
                ack[0]
            )));
        }
        let mut payload = [0u8; 257];
        payload[0] = channel;
        for i in 0..256 {
            payload[1 + i] = i as u8;
        }
        self.write_traced(&payload)?;
        self.expect_ack("ESC z payload")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_fs_g_image(
        &mut self,
        w_px: u32,
        h_px: u32,
        dpi: f64,
        origin_mm: (f64, f64),
        bit_depth: BitDepth,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let bytes_per_sample = match bit_depth {
            BitDepth::Bits8 => 1usize,
            BitDepth::Bits16 => 2usize,
        };
        let row_bytes = w_px as usize * 3 * bytes_per_sample;
        let expected_bytes = row_bytes * h_px as usize;
        let mut raw = Vec::with_capacity(expected_bytes);

        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        on_progress(0.0);
        self.desynced = true;
        self.write_traced(&[FS, b'G'])?;
        // Verified Interpreter 282 FS G protocol:
        //   1. Write [0x1C, 0x47] (FS G)
        //   2. Read 14-byte header ONCE:
        //        [0]      STX (0x02)
        //        [1]      status (bit 0x80 = EOF / error)
        //        [2..6]   block_size (u32 LE, bytes per normal block)
        //        [6..10]  remaining_blocks (u32 LE, total_blocks - 1)
        //        [10..14] last_block_size (u32 LE, bytes in final block)
        //   3. Read `total_blocks = remaining_blocks + 1` raw data blocks directly,
        //      sending ACK (0x06) between blocks (no per-block 14-byte headers).
        let mut hdr = [0u8; 14];
        self.read_exact(&mut hdr)?;
        if hdr[0] != STX {
            return Err(ScanError::Protocol(format!(
                "FS G: expected STX (0x02), got 0x{:02X}",
                hdr[0]
            )));
        }
        let status = hdr[1];
        let block_size = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
        let remaining = u32::from_le_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
        let last_size = u32::from_le_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]) as usize;
        let total_blocks = remaining.saturating_add(1);
        if self.trace {
            eprintln!(
                "[esci FS G] status=0x{status:02X} block_size={block_size} total_blocks={total_blocks} last_size={last_size}"
            );
        }
        if (status & 0x80) != 0 && block_size == 0 {
            self.desynced = false;
            return Err(ScanError::Protocol("FS G: immediate EOF with 0-byte block".into()));
        }
        if block_size == 0 || block_size > 64 * 1024 * 1024 || last_size > 64 * 1024 * 1024 {
            return Err(ScanError::Protocol(format!(
                "FS G: unreasonable block sizes block_size={block_size} last_size={last_size}"
            )));
        }

        let mut last_reported_pct: i32 = -1;
        // Reuse a single padded block buffer across all blocks (with +64B guard slack for
        // Epson interpreters such as EsxuinDD.dll that write a trailing 0x00 at `buf[len]`).
        let mut chunk_buf = vec![0u8; block_size.max(last_size) + 64];
        for b_idx in 0..total_blocks {
            // Never call INTWrite(CAN) while Interpreter 282 is in m_nPhase == 2 waiting for
            // INTRead(chunk); always complete the pending block read first so m_nPhase returns to 0.
            let len = if b_idx + 1 == total_blocks && last_size > 0 {
                last_size
            } else {
                block_size
            };
            let chunk = &mut chunk_buf[..len];
            self.channel.read(chunk).map_err(|e| {
                ScanError::Protocol(format!("FS G block {b_idx}/{total_blocks} ({len}B): {e}"))
            })?;
            if cancel.load(Ordering::Acquire) {
                if b_idx + 1 < total_blocks {
                    if self.cancel().is_ok() {
                        self.desynced = false;
                    }
                } else {
                    self.desynced = false;
                }
                return Err(ScanError::Cancelled);
            }
            if self.trace && (b_idx == 0 || b_idx == 50) {
                let preview: String = chunk
                    .iter()
                    .take(24)
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!("[esci FS G blk {b_idx} ({len}B)] {preview}");
            }
            raw.extend_from_slice(chunk);
            let frac = (b_idx + 1) as f32 / total_blocks as f32;
            let pct = (frac * 100.0) as i32;
            if pct > last_reported_pct {
                last_reported_pct = pct;
                on_progress(frac.clamp(0.0, 1.0));
            }
            if b_idx + 1 < total_blocks {
                self.channel.write(&[ACK]).map_err(|e| {
                    ScanError::Protocol(format!("FS G ACK after block {b_idx}/{total_blocks}: {e}"))
                })?;
            }
        }

        self.desynced = false;
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        // V39 II / Interpreter 282 FS G color_mode 0x13 returns pixel-interleaved RGBRGB...
        assemble_scan_image_interleaved(w_px, h_px, dpi, origin_mm, bit_depth, &raw)
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_classic(
        &mut self,
        dpi: u32,
        x_px: u32,
        y_px: u32,
        w_px: u32,
        h_px: u32,
        origin_mm: (f64, f64),
        bit_depth: BitDepth,
        preview: bool,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let dpi16 = dpi.min(u16::MAX as u32) as u16;
        // ESC R: set main/sub resolution.
        self.channel.write(&[ESC, b'R'])?;
        self.expect_ack("ESC R")?;
        let mut r_params = [0u8; 4];
        r_params[0..2].copy_from_slice(&dpi16.to_le_bytes());
        r_params[2..4].copy_from_slice(&dpi16.to_le_bytes());
        self.channel.write(&r_params)?;
        self.expect_ack("ESC R params")?;

        // ESC A: set scan area (x, y, w, h as u16 LE).
        self.channel.write(&[ESC, b'A'])?;
        self.expect_ack("ESC A")?;
        let mut a_params = [0u8; 8];
        a_params[0..2].copy_from_slice(&(x_px.min(u16::MAX as u32) as u16).to_le_bytes());
        a_params[2..4].copy_from_slice(&(y_px.min(u16::MAX as u32) as u16).to_le_bytes());
        a_params[4..6].copy_from_slice(&(w_px.min(u16::MAX as u32) as u16).to_le_bytes());
        a_params[6..8].copy_from_slice(&(h_px.min(u16::MAX as u32) as u16).to_le_bytes());
        self.channel.write(&a_params)?;
        self.expect_ack("ESC A params")?;

        // ESC C: color mode (0x13 = RGB line sequence).
        self.channel.write(&[ESC, b'C'])?;
        self.expect_ack("ESC C")?;
        self.channel.write(&[0x13])?;
        self.expect_ack("ESC C params")?;

        // ESC D: data bit depth.
        self.channel.write(&[ESC, b'D'])?;
        self.expect_ack("ESC D")?;
        self.channel.write(&[bit_depth.bits()])?;
        self.expect_ack("ESC D params")?;

        // ESC g: scan mode (0x01 draft for preview, 0x00 normal).
        self.channel.write(&[ESC, b'g'])?;
        self.expect_ack("ESC g")?;
        self.channel.write(&[if preview { 0x01 } else { 0x00 }])?;
        self.expect_ack("ESC g params")?;

        // ESC G: start scan and read 6-byte headers until EOF.
        let expected_bytes = w_px as usize
            * h_px as usize
            * 3
            * if bit_depth == BitDepth::Bits16 { 2 } else { 1 };
        let mut raw = Vec::with_capacity(expected_bytes);
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        on_progress(0.0);
        let mut last_reported_pct: i32 = -1;
        self.desynced = true;
        self.channel.write(&[ESC, b'G'])?;
        loop {
            let mut hdr = [0u8; 6];
            self.read_exact(&mut hdr)?;
            if hdr[0] != STX {
                return Err(ScanError::Protocol(format!(
                    "ESC G: expected STX (0x02), got 0x{:02X}",
                    hdr[0]
                )));
            }
            let status = hdr[1];
            let block_bytes = u16::from_le_bytes([hdr[2], hdr[3]]) as usize;
            let lines = u16::from_le_bytes([hdr[4], hdr[5]]) as usize;
            let total = block_bytes.saturating_mul(lines.max(1));
            if total > 0 {
                let mut chunk = vec![0u8; total];
                self.read_exact(&mut chunk)?;
                raw.extend_from_slice(&chunk);
                let frac = (raw.len() as f32 / expected_bytes.max(1) as f32).clamp(0.0, 1.0);
                let pct = (frac * 100.0) as i32;
                if pct > last_reported_pct {
                    last_reported_pct = pct;
                    on_progress(frac);
                }
            }
            if status & 0x80 != 0 {
                self.desynced = false;
                if cancel.load(Ordering::Acquire) {
                    return Err(ScanError::Cancelled);
                }
                on_progress(1.0);
                break;
            }
            if cancel.load(Ordering::Acquire) {
                if self.cancel().is_ok() {
                    self.desynced = false;
                }
                return Err(ScanError::Cancelled);
            }
            self.channel.write(&[ACK])?;
        }

        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        assemble_scan_image(w_px, h_px, dpi as f64, origin_mm, bit_depth, &raw)
    }

    /// Cancel the active scan (`CAN`) and consume the 1-byte reply so the interpreter
    /// state machine transitions cleanly back to idle phase 0.
    pub fn cancel(&mut self) -> Result<(), ScanError> {
        self.channel.write(&[CAN])?;
        let mut b = [0u8; 1];
        self.channel.read(&mut b)?;
        Ok(())
    }
}

fn env_flag(name: &str) -> bool {
    env_flag_default(name, false)
}

fn env_flag_default(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => {
            let s = v.trim();
            if s == "1" || s.eq_ignore_ascii_case("true") {
                true
            } else if s == "0" || s.eq_ignore_ascii_case("false") {
                false
            } else {
                default
            }
        }
        Err(_) => default,
    }
}

fn is_v370_family(id: &EsciIdentity) -> bool {
    id.model_name.contains("GT-F740")
        || id.model_name.contains("GT-S640")
        || id.model_name.contains("V370")
        || id.model_name.contains("V37")
}

/// Build the 64-byte Epson `FS W` extended parameter block tailored for the connected model.
///
/// For the V37 / V370 / GT-F740 family (`EsxuinDD.dll`), matches `esxw2ud.dll`'s
/// `HostExtScanCmd::SetupScanParameter`:
/// - `p[27] = 0x00` (`ESC g` normal mode for color; `0x01` draft is 1-bit B&W only)
/// - `p[28]` (`ESC d` lines per block) = `(0x10000 / row_bytes).clamp(1, 0xFE)` rounded down to even if `> 1`
/// - `p[29] = 0x04` (`ESC Z` user gamma LUT uploaded via `ESC z`)
/// - `p[33] = 0x00` (`ESC t`), `p[42..44] = 0`
#[allow(clippy::too_many_arguments)]
pub fn build_fs_w_params_for_identity(
    id: &EsciIdentity,
    dpi: u32,
    x_px: u32,
    y_px: u32,
    w_px: u32,
    h_px: u32,
    bit_depth: BitDepth,
    preview: bool,
) -> [u8; 64] {
    if !is_v370_family(id) {
        return build_fs_w_params(dpi, x_px, y_px, w_px, h_px, bit_depth, preview);
    }

    let bytes_per_sample = (bit_depth.bits() as usize / 8).max(1);
    let row_bytes = (w_px as usize).saturating_mul(3).saturating_mul(bytes_per_sample).max(1);
    let mut lines = (0x10000usize / row_bytes).clamp(1, 0xFE);
    if lines > 1 {
        lines &= !1;
    }

    let mut p = [0u8; 64];
    p[0..4].copy_from_slice(&dpi.to_le_bytes()); // 0x00: resolution X (ESC R)
    p[4..8].copy_from_slice(&dpi.to_le_bytes()); // 0x04: resolution Y (ESC R)
    p[8..12].copy_from_slice(&x_px.to_le_bytes()); // 0x08: offset X (ESC A)
    p[12..16].copy_from_slice(&y_px.to_le_bytes()); // 0x0C: offset Y (ESC A)
    p[16..20].copy_from_slice(&w_px.to_le_bytes()); // 0x10: width px (ESC A)
    p[20..24].copy_from_slice(&h_px.to_le_bytes()); // 0x14: height px (ESC A)
    p[24] = 0x13; // 0x18: color mode (ESC C): 3-channel RGB
    p[25] = bit_depth.bits(); // 0x19: bit depth (ESC D): 8 or 16
    p[26] = 0x00; // 0x1A: option / source (ESC e): reflective flatbed
    p[27] = if preview
        && bit_depth == BitDepth::Bits8
        && dpi == 100
        && x_px == 0
        && y_px == 0
        && w_px == 850
        && h_px == 1169
        && env_flag_default("INSTANT_SCAN_V370_FAST_PREVIEW", true)
    {
        0x01
    } else {
        0x00
    }; // 0x1B: scan mode (ESC g): 0x01 fast-preview (EsxuinDD.dll:0x1001e6d0), else 0x00 normal
    p[28] = lines as u8; // 0x1C: ESC d line count (even when > 1)
    p[29] = 0x04; // 0x1D: ESC Z user gamma LUT (from ESC z)
    p[33] = 0x00; // 0x21: ESC t
    p[37] = 0x00; // 0x25: ESC N
    if env_flag("INSTANT_SCAN_V370_SKIP_CAL") {
        p[38] = 0x01;
    }
    p[42..44].copy_from_slice(&[0, 0]);
    p
}

/// Build the 64-byte Epson `FS W` extended parameter block (verified against `Interpreter 282`).
pub fn build_fs_w_params(
    dpi: u32,
    x_px: u32,
    y_px: u32,
    w_px: u32,
    h_px: u32,
    bit_depth: BitDepth,
    preview: bool,
) -> [u8; 64] {
    let mut p = [0u8; 64];
    p[0..4].copy_from_slice(&dpi.to_le_bytes()); // 0x00: resolution X (ESC R)
    p[4..8].copy_from_slice(&dpi.to_le_bytes()); // 0x04: resolution Y (ESC R)
    p[8..12].copy_from_slice(&x_px.to_le_bytes()); // 0x08: offset X (ESC A)
    p[12..16].copy_from_slice(&y_px.to_le_bytes()); // 0x0C: offset Y (ESC A)
    p[16..20].copy_from_slice(&w_px.to_le_bytes()); // 0x10: width px (ESC A)
    p[20..24].copy_from_slice(&h_px.to_le_bytes()); // 0x14: height px (ESC A)
    p[24] = 0x13; // 0x18: color mode (ESC C): 0x13 = 3-channel RGB
    p[25] = bit_depth.bits(); // 0x19: bit depth (ESC D): 8 or 16
    p[26] = 0x00; // 0x1A: option / source (ESC e): 0x00 reflective flatbed
    p[27] = if preview { 0x01 } else { 0x00 }; // 0x1B: scan mode (ESC g): 0x01 draft, 0x00 normal
    p[28] = 0x00; // 0x1C: ESC d
    p[29] = 0x03; // 0x1D: ESC Z (Interpreter 282 requires 0x03 or 0x04; 0x00 returns NAK)
    p[33] = 0x80; // 0x21: ESC t (default from Init_ESC_Param)
    p[37] = 0x00; // 0x25: ESC N
    p[42..44].copy_from_slice(&10000u16.to_le_bytes()); // 0x2A: lightIntensityFB (0x2710 default)
    p
}

/// Parse an 80-byte Epson `FS I` extended identity payload (verified against `Interpreter 282`).
pub fn parse_fs_i_payload(payload: &[u8]) -> Result<EsciIdentity, ScanError> {
    if payload.len() < 26 {
        return Err(ScanError::Protocol(format!(
            "FS I payload too short: {} bytes",
            payload.len()
        )));
    }

    // Standard 80-byte Epson Interpreter FS I starts with command level `"D2"` (0x44, 0x32):
    //   [0x04..0x06] optical_dpi (u16 LE)  — verified 0x12C0 = 4800 on V39 II
    //   [0x14..0x18] flatbed max X in optical_dpi px (u32 LE) — verified 0x9F60 = 40800 (215.9 mm)
    //   [0x18..0x1C] flatbed max Y in optical_dpi px (u32 LE) — verified 0xDB60 = 56160 (297.18 mm)
    //   [0x2E..0x42] ASCII model name
    let (optical_dpi, max_x_px, max_y_px) = if payload[0] == b'D' && payload.len() >= 28 {
        let dpi = u16::from_le_bytes([payload[4], payload[5]]) as u32;
        let mx = u32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
        let my = u32::from_le_bytes([payload[24], payload[25], payload[26], payload[27]]);
        (dpi.max(50), mx, my)
    } else {
        let dpi = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]).max(50);
        let mx = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
        let my = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
        (dpi, mx, my)
    };

    let bed_width_mm = if max_x_px > 0 {
        (max_x_px as f64 / optical_dpi as f64) * MM_PER_INCH
    } else {
        215.9
    };
    let bed_height_mm = if max_y_px > 0 {
        (max_y_px as f64 / optical_dpi as f64) * MM_PER_INCH
    } else {
        297.18
    };

    // Optional ASCII model name starting at offset 46 in standard Epson FS I blocks.
    let model_name = if payload.len() >= 66 {
        let slice = &payload[46..66];
        let trimmed = String::from_utf8_lossy(slice)
            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_string();
        if trimmed.is_empty() {
            "EPSON Flatbed Scanner".to_string()
        } else {
            trimmed
        }
    } else {
        "EPSON Flatbed Scanner".to_string()
    };

    Ok(EsciIdentity {
        optical_dpi,
        max_x_px,
        max_y_px,
        bed_width_mm,
        bed_height_mm,
        extended_commands: true,
        model_name,
    })
}

fn select_hardware_dpi(requested_dpi: u32, id: &EsciIdentity) -> u32 {
    // Only snap when talking to a real 4800/6400 DPI Epson interpreter; keep exact DPI
    // for low-DPI mock unit test identities.
    if !id.extended_commands || id.optical_dpi < 600 {
        return requested_dpi;
    }
    if id.model_name.contains("V39") || id.model_name.contains("GT-S650") {
        const V39_DPIS: &[u32] = &[300, 600, 1200, 2400, 4800];
        return V39_DPIS
            .iter()
            .copied()
            .find(|&d| d >= requested_dpi)
            .unwrap_or(4800);
    }
    requested_dpi
}

/// Convert pixel-interleaved RGB bytes (`R,G,B,R,G,B...`) into a `ScanImage`.
fn assemble_scan_image_interleaved(
    w_px: u32,
    h_px: u32,
    dpi: f64,
    origin_mm: (f64, f64),
    bit_depth: BitDepth,
    raw: &[u8],
) -> Result<ScanImage, ScanError> {
    match bit_depth {
        BitDepth::Bits8 => {
            let expected = w_px as usize * h_px as usize * 3;
            if raw.len() < expected {
                return Err(ScanError::Protocol(format!(
                    "short RGB8 image stream: got {} bytes, expected {expected}",
                    raw.len()
                )));
            }
            Ok(ScanImage::new_rgb8(
                w_px,
                h_px,
                dpi,
                origin_mm,
                raw[..expected].to_vec(),
            ))
        }
        BitDepth::Bits16 => {
            let expected_bytes = w_px as usize * h_px as usize * 3 * 2;
            if raw.len() < expected_bytes {
                return Err(ScanError::Protocol(format!(
                    "short RGB16 image stream: got {} bytes, expected {expected_bytes}",
                    raw.len()
                )));
            }
            let out: Vec<u16> = raw[..expected_bytes]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            Ok(ScanImage::new_rgb16(w_px, h_px, dpi, origin_mm, out))
        }
    }
}

/// Convert line-sequential RGB bytes (`[R row][G row][B row]`) into interleaved `ScanImage`.
fn assemble_scan_image(
    w_px: u32,
    h_px: u32,
    dpi: f64,
    origin_mm: (f64, f64),
    bit_depth: BitDepth,
    raw: &[u8],
) -> Result<ScanImage, ScanError> {
    match bit_depth {
        BitDepth::Bits8 => {
            let expected = w_px as usize * h_px as usize * 3;
            if raw.len() < expected {
                return Err(ScanError::Protocol(format!(
                    "short RGB8 image stream: got {} bytes, expected {expected}",
                    raw.len()
                )));
            }
            let w = w_px as usize;
            let row_stride = w * 3;
            let mut out = vec![0u8; expected];
            for y in 0..h_px as usize {
                let src_row = y * row_stride;
                let dst_row = y * row_stride;
                for x in 0..w {
                    out[dst_row + x * 3] = raw[src_row + x];
                    out[dst_row + x * 3 + 1] = raw[src_row + w + x];
                    out[dst_row + x * 3 + 2] = raw[src_row + 2 * w + x];
                }
            }
            Ok(ScanImage::new_rgb8(w_px, h_px, dpi, origin_mm, out))
        }
        BitDepth::Bits16 => {
            let expected_bytes = w_px as usize * h_px as usize * 3 * 2;
            if raw.len() < expected_bytes {
                return Err(ScanError::Protocol(format!(
                    "short RGB16 image stream: got {} bytes, expected {expected_bytes}",
                    raw.len()
                )));
            }
            let w = w_px as usize;
            let plane_bytes = w * 2;
            let row_bytes = plane_bytes * 3;
            let mut out = vec![0u16; w * h_px as usize * 3];
            for y in 0..h_px as usize {
                let src_row = y * row_bytes;
                let dst_row = y * w * 3;
                for x in 0..w {
                    let r_off = src_row + x * 2;
                    let g_off = src_row + plane_bytes + x * 2;
                    let b_off = src_row + 2 * plane_bytes + x * 2;
                    out[dst_row + x * 3] = u16::from_le_bytes([raw[r_off], raw[r_off + 1]]);
                    out[dst_row + x * 3 + 1] = u16::from_le_bytes([raw[g_off], raw[g_off + 1]]);
                    out[dst_row + x * 3 + 2] = u16::from_le_bytes([raw[b_off], raw[b_off + 1]]);
                }
            }
            Ok(ScanImage::new_rgb16(w_px, h_px, dpi, origin_mm, out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_buf::ImagePixels;
    use std::collections::VecDeque;

    struct MockChannel {
        written: Vec<Vec<u8>>,
        to_read: VecDeque<u8>,
    }

    impl MockChannel {
        fn new() -> Self {
            Self {
                written: Vec::new(),
                to_read: VecDeque::new(),
            }
        }
        fn push_slice(&mut self, bytes: &[u8]) {
            self.to_read.extend(bytes);
        }
    }

    impl EsciChannel for MockChannel {
        fn write(&mut self, data: &[u8]) -> Result<(), ScanError> {
            self.written.push(data.to_vec());
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
            for slot in buf.iter_mut() {
                *slot = self
                    .to_read
                    .pop_front()
                    .ok_or_else(|| ScanError::Protocol("mock EOF".into()))?;
            }
            Ok(())
        }
    }

    #[test]
    fn test_reset_and_fs_i_identify() {
        let mut ch = MockChannel::new();
        ch.push_slice(&[ACK]);

        let mut payload = [0u8; 80];
        payload[0] = b'D';
        payload[1] = b'2';
        payload[4..6].copy_from_slice(&4800u16.to_le_bytes());
        payload[20..24].copy_from_slice(&40800u32.to_le_bytes());
        payload[24..28].copy_from_slice(&56160u32.to_le_bytes());
        payload[46..62].copy_from_slice(b"Perfection V39II");
        ch.push_slice(&payload);

        let mut session = EsciSession::new(ch);
        session.reset().unwrap();
        let id = session.identify().unwrap();
        assert_eq!(id.optical_dpi, 4800);
        assert_eq!(id.max_x_px, 40800);
        assert_eq!(id.max_y_px, 56160);
        assert_eq!(id.model_name, "Perfection V39II");
        assert!((id.bed_width_mm - 215.9).abs() < 0.01);
        assert!((id.bed_height_mm - 297.18).abs() < 0.01);
        assert!(id.extended_commands);
    }

    #[test]
    fn test_fs_w_fs_g_multiblock_rgb8() {
        let mut ch = MockChannel::new();
        ch.push_slice(&[ACK, ACK]); // ESC z + 257-byte LUT payload
        ch.push_slice(&[ACK, ACK]); // FS W + params

        // 2x2 pixel-interleaved image at 50 dpi => 2 px = 1.016 mm
        let row0 = vec![10u8, 30, 50, 20, 40, 60];
        let row1 = vec![70u8, 90, 110, 80, 100, 120];

        let mut hdr = [0u8; 14];
        hdr[0] = STX;
        hdr[1] = 0x02;
        hdr[2..6].copy_from_slice(&6u32.to_le_bytes()); // block_size
        hdr[6..10].copy_from_slice(&1u32.to_le_bytes()); // remaining_blocks (2 total)
        hdr[10..14].copy_from_slice(&6u32.to_le_bytes()); // last_block_size
        ch.push_slice(&hdr);
        ch.push_slice(&row0);
        ch.push_slice(&row1);

        let id = EsciIdentity::default_v600();
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: 2.0 / (50.0 / MM_PER_INCH),
                height_mm: 2.0 / (50.0 / MM_PER_INCH),
            },
            dpi: 50,
            bit_depth: BitDepth::Bits8,
            preview: false,
        };
        let mut session = EsciSession::new(ch);
        let img = session.scan_reflective(&req, &id).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        match img.pixels {
            ImagePixels::Rgb8(data) => {
                assert_eq!(data, vec![10, 30, 50, 20, 40, 60, 70, 90, 110, 80, 100, 120]);
            }
            _ => panic!("expected Rgb8"),
        }
        // Verify ESC z identity LUT upload precedes FS W.
        let written = session.into_inner().written;
        assert_eq!(written[0], vec![ESC, b'z']);
        assert_eq!(written[1].len(), 257);
        assert_eq!(written[1][0], b'M');
        assert_eq!(written[1][1], 0);
        assert_eq!(written[1][256], 255);
        assert_eq!(written[2], vec![FS, b'W']);
        // Exactly one ACK written between block 0 and block 1 (not after final block).
        let ack_count = written.iter().filter(|w| *w == &[ACK]).count();
        assert_eq!(ack_count, 1);
    }

    #[test]
    fn test_fs_w_fs_g_rgb16() {
        let mut ch = MockChannel::new();
        ch.push_slice(&[ACK, ACK]); // ESC z + payload
        ch.push_slice(&[ACK, ACK]); // FS W + params

        // 1x1 RGB16 pixel
        let mut raw = Vec::new();
        raw.extend_from_slice(&1000u16.to_le_bytes());
        raw.extend_from_slice(&20000u16.to_le_bytes());
        raw.extend_from_slice(&65000u16.to_le_bytes());

        let mut hdr = [0u8; 14];
        hdr[0] = STX;
        hdr[1] = 0x02;
        hdr[2..6].copy_from_slice(&6u32.to_le_bytes());
        hdr[6..10].copy_from_slice(&0u32.to_le_bytes());
        hdr[10..14].copy_from_slice(&6u32.to_le_bytes());
        ch.push_slice(&hdr);
        ch.push_slice(&raw);

        let id = EsciIdentity::default_v600();
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: 1.0 / (50.0 / MM_PER_INCH),
                height_mm: 1.0 / (50.0 / MM_PER_INCH),
            },
            dpi: 50,
            bit_depth: BitDepth::Bits16,
            preview: false,
        };
        let mut session = EsciSession::new(ch);
        let img = session.scan_reflective(&req, &id).unwrap();
        match img.pixels {
            ImagePixels::Rgb16(data) => assert_eq!(data, vec![1000, 20000, 65000]),
            _ => panic!("expected Rgb16"),
        }
    }

    #[test]
    fn test_fs_w_nak_falls_back_to_classic() {
        let mut ch = MockChannel::new();
        ch.push_slice(&[NAK]); // ESC z unsupported (tolerated)
        ch.push_slice(&[NAK]); // FS W rejected
        // Classic: ESC R, params, ESC A, params, ESC C, params, ESC D, params, ESC g, params
        ch.push_slice(&[ACK; 10]);
        // ESC G: 1x1 RGB8
        let mut hdr = [0u8; 6];
        hdr[0] = STX;
        hdr[1] = 0x80;
        hdr[2..4].copy_from_slice(&3u16.to_le_bytes());
        hdr[4..6].copy_from_slice(&1u16.to_le_bytes());
        ch.push_slice(&hdr);
        ch.push_slice(&[12, 34, 56]);

        let id = EsciIdentity::default_v600();
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: 1.0 / (50.0 / MM_PER_INCH),
                height_mm: 1.0 / (50.0 / MM_PER_INCH),
            },
            dpi: 50,
            bit_depth: BitDepth::Bits8,
            preview: true,
        };
        let mut session = EsciSession::new(ch);
        let img = session.scan_reflective(&req, &id).unwrap();
        assert!(matches!(img.pixels, ImagePixels::Rgb8(data) if data == vec![12, 34, 56]));
    }

    #[test]
    fn test_fs_g_cancel_mid_stream_sends_can() {
        use std::sync::Arc;

        struct CancellingChannel {
            written: Vec<Vec<u8>>,
            to_read: VecDeque<u8>,
            cancel: Arc<AtomicBool>,
            read_calls: usize,
        }

        impl EsciChannel for CancellingChannel {
            fn write(&mut self, data: &[u8]) -> Result<(), ScanError> {
                self.written.push(data.to_vec());
                Ok(())
            }
            fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
                self.read_calls += 1;
                for slot in buf.iter_mut() {
                    *slot = self
                        .to_read
                        .pop_front()
                        .ok_or_else(|| ScanError::Protocol("mock EOF".into()))?;
                }
                // After reading the first block payload (read #6: esc_z ack1/2, ack1, ack2, hdr0, row0), trip cancel.
                if self.read_calls == 6 {
                    self.cancel.store(true, Ordering::Release);
                }
                Ok(())
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let mut to_read = VecDeque::new();
        to_read.extend([ACK, ACK, ACK, ACK]);

        let mut hdr0 = [0u8; 14];
        hdr0[0] = STX;
        hdr0[1] = 0x02;
        hdr0[2..6].copy_from_slice(&6u32.to_le_bytes());
        hdr0[6..10].copy_from_slice(&1u32.to_le_bytes());
        hdr0[10..14].copy_from_slice(&6u32.to_le_bytes());
        to_read.extend(hdr0);
        to_read.extend([10u8, 30, 50, 20, 40, 60]);
        to_read.push_back(ACK); // response to CAN

        let ch = CancellingChannel {
            written: Vec::new(),
            to_read,
            cancel: Arc::clone(&cancel),
            read_calls: 0,
        };
        let id = EsciIdentity::default_v600();
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: 2.0 / (50.0 / MM_PER_INCH),
                height_mm: 2.0 / (50.0 / MM_PER_INCH),
            },
            dpi: 50,
            bit_depth: BitDepth::Bits8,
            preview: false,
        };

        let mut session = EsciSession::new(ch);
        let res = session.scan_reflective_cancellable(&req, &id, &cancel);
        assert!(matches!(res, Err(ScanError::Cancelled)));
        assert!(session.into_inner().written.iter().any(|w| w == &[CAN]));
    }

    #[test]
    fn test_v39ii_4800dpi_esc_z_and_fs_g_multiblock() {
        let mut ch = MockChannel::new();
        ch.push_slice(&[ACK, ACK]); // ESC z + 257B 'M' LUT
        ch.push_slice(&[ACK, ACK]); // FS W + 64B params

        // 8x8 RGB8 image at hardware 300 DPI (0.68 x 0.68 mm, above clamp_to_bed minimum).
        let w_px = 8usize;
        let h_px = 8usize;
        let row_bytes = w_px * 3;
        let half_bytes = row_bytes * (h_px / 2);
        let blk0: Vec<u8> = (0..half_bytes).map(|i| (i as u8).wrapping_mul(3)).collect();
        let blk1: Vec<u8> = (0..half_bytes).map(|i| 100u8.wrapping_add(i as u8)).collect();

        let mut hdr = [0u8; 14];
        hdr[0] = STX;
        hdr[1] = 0x02;
        hdr[2..6].copy_from_slice(&(half_bytes as u32).to_le_bytes());
        hdr[6..10].copy_from_slice(&1u32.to_le_bytes());
        hdr[10..14].copy_from_slice(&(half_bytes as u32).to_le_bytes());
        ch.push_slice(&hdr);
        ch.push_slice(&blk0);
        ch.push_slice(&blk1);

        let id = EsciIdentity {
            optical_dpi: 4800,
            max_x_px: 40800,
            max_y_px: 56160,
            bed_width_mm: 215.9,
            bed_height_mm: 297.18,
            extended_commands: true,
            model_name: "Perfection V39II".to_string(),
        };
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: w_px as f64 / (300.0 / MM_PER_INCH),
                height_mm: h_px as f64 / (300.0 / MM_PER_INCH),
            },
            dpi: 300,
            bit_depth: BitDepth::Bits8,
            preview: true,
        };
        let mut session = EsciSession::new(ch);
        let img = session.scan_reflective(&req, &id).unwrap();
        assert_eq!(img.width, w_px as u32);
        assert_eq!(img.height, h_px as u32);
        let mut expected = blk0;
        expected.extend_from_slice(&blk1);
        assert!(matches!(img.pixels, ImagePixels::Rgb8(data) if data == expected));

        let written = session.into_inner().written;
        assert_eq!(written[0], vec![ESC, b'z']);
        assert_eq!(written[1].len(), 257);
        assert_eq!(written[1][0], b'M');
        assert_eq!(written[2], vec![FS, b'W']);
        let fs_w = &written[3];
        assert_eq!(fs_w.len(), 64);
        assert_eq!(fs_w[24], 0x13);
        assert_eq!(fs_w[29], 0x03);
        assert_eq!(fs_w[33], 0x80);
        assert_eq!(u16::from_le_bytes([fs_w[42], fs_w[43]]), 10000);
        assert_eq!(written.iter().filter(|w| *w == &[ACK]).count(), 1);
    }

    #[test]
    fn test_fs_g_cancel_during_header_reads_block0_before_can() {
        use std::sync::Arc;

        struct PhaseAwareChannel {
            events: Vec<String>,
            to_read: VecDeque<u8>,
            cancel: Arc<AtomicBool>,
            read_calls: usize,
        }

        impl EsciChannel for PhaseAwareChannel {
            fn write(&mut self, data: &[u8]) -> Result<(), ScanError> {
                if data == [CAN] {
                    self.events.push("write:CAN".to_string());
                } else if data == [ACK] {
                    self.events.push("write:ACK".to_string());
                } else {
                    self.events.push(format!("write:{}B", data.len()));
                }
                Ok(())
            }
            fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
                self.read_calls += 1;
                for slot in buf.iter_mut() {
                    *slot = self
                        .to_read
                        .pop_front()
                        .ok_or_else(|| ScanError::Protocol("mock EOF".into()))?;
                }
                self.events.push(format!("read:{}:{}B", self.read_calls, buf.len()));
                // Trip cancel during read #5 (the 14-byte FS G header), when Interpreter 282
                // has just entered m_nPhase == 2 and expects INTRead(block0) before CAN.
                if self.read_calls == 5 {
                    self.cancel.store(true, Ordering::Release);
                }
                Ok(())
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let mut to_read = VecDeque::new();
        to_read.extend([ACK, ACK, ACK, ACK]);

        let mut hdr = [0u8; 14];
        hdr[0] = STX;
        hdr[1] = 0x02;
        hdr[2..6].copy_from_slice(&6u32.to_le_bytes());
        hdr[6..10].copy_from_slice(&1u32.to_le_bytes());
        hdr[10..14].copy_from_slice(&6u32.to_le_bytes());
        to_read.extend(hdr);
        to_read.extend([10u8, 30, 50, 20, 40, 60]); // block 0
        to_read.push_back(ACK); // reply to CAN

        let ch = PhaseAwareChannel {
            events: Vec::new(),
            to_read,
            cancel: Arc::clone(&cancel),
            read_calls: 0,
        };
        let id = EsciIdentity::default_v600();
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm {
                x_mm: 0.0,
                y_mm: 0.0,
                width_mm: 2.0 / (50.0 / MM_PER_INCH),
                height_mm: 2.0 / (50.0 / MM_PER_INCH),
            },
            dpi: 50,
            bit_depth: BitDepth::Bits8,
            preview: false,
        };

        let mut session = EsciSession::new(ch);
        let res = session.scan_reflective_cancellable(&req, &id, &cancel);
        assert!(matches!(res, Err(ScanError::Cancelled)));
        assert!(!session.desynced);

        let events = session.into_inner().events;
        let blk0_pos = events.iter().position(|e| e == "read:6:6B").expect("block 0 must be read");
        let can_pos = events.iter().position(|e| e == "write:CAN").expect("CAN must be sent");
        assert!(blk0_pos < can_pos, "block 0 must complete before CAN: {events:?}");
        assert!(!events[blk0_pos..].contains(&"write:ACK".to_string()));
    }

    #[test]
    fn test_v370_fs_w_params_match_esxw2ud() {
        let id = EsciIdentity {
            optical_dpi: 4800,
            max_x_px: 40800,
            max_y_px: 56160,
            bed_width_mm: 215.9,
            bed_height_mm: 297.18,
            extended_commands: true,
            model_name: "EPSON GT-F740".to_string(),
        };
        let p = build_fs_w_params_for_identity(&id, 100, 0, 0, 848, 1169, BitDepth::Bits8, true);
        assert_eq!(u32::from_le_bytes([p[0], p[1], p[2], p[3]]), 100);
        assert_eq!(u32::from_le_bytes([p[16], p[17], p[18], p[19]]), 848);
        assert_eq!(u32::from_le_bytes([p[20], p[21], p[22], p[23]]), 1169);
        assert_eq!(p[24], 0x13);
        assert_eq!(p[25], 8);
        assert_eq!(p[26], 0x00);
        assert_eq!(p[27], 0x00);
        assert_eq!(p[28], 24); // 65536 / (848 * 3) = 25 -> rounded down to even 24
        assert_eq!(p[29], 0x04);
        assert_eq!(p[33], 0x00);
        assert_eq!([p[42], p[43]], [0, 0]);
    }

    #[test]
    fn test_v370_100dpi_full_bed_preview_enables_hardware_fast_preview() {
        let id = EsciIdentity {
            optical_dpi: 4800,
            max_x_px: 40800,
            max_y_px: 56160,
            bed_width_mm: 215.9,
            bed_height_mm: 297.18,
            extended_commands: true,
            model_name: "EPSON GT-F740".to_string(),
        };
        let fast = build_fs_w_params_for_identity(&id, 100, 0, 0, 850, 1169, BitDepth::Bits8, true);
        assert_eq!(fast[27], 0x01);
        assert_eq!(fast[29], 0x04);

        let normal =
            build_fs_w_params_for_identity(&id, 100, 0, 0, 850, 1169, BitDepth::Bits8, false);
        assert_eq!(normal[27], 0x00);
    }
}
