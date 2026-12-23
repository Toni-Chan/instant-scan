use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use instant_scan_core::adjust::preset_curve_points;
use instant_scan_core::{
    companion_output_path, detect_frames, discover_scanners, estimate_fine_scan,
    normalize_cardinal_deg, open_scanner, plan_fine_scans_for_mode, process_rectified_frame,
    save_scan_image, write_scan_image_to_path, BackendKind, BackgroundMode, BitDepth,
    ColorAdjustments, ColorLut, DetectOptions, ExportFormat, ExportOptions, FlatbedScanner,
    InstantFormat, RectifyOptions, ReframeOptions, ScanPassMode, ScanRectMm, ScanRequest,
};

struct CliArgs {
    list_scanners: bool,
    flip_bed_180: bool,
    scanner: String,
    input: Option<PathBuf>,
    input_dpi: f64,
    prescan_dpi: u32,
    fine_dpi: u32,
    bit_depth: BitDepth,
    format: ExportFormat,
    out_dir: PathBuf,
    prefix: String,
    background: BackgroundMode,
    pass_mode: ScanPassMode,
    gamma: f32,
    curve_spec: String,
    curve_points: Vec<[f32; 2]>,
    saturation: f32,
    lut_path: Option<PathBuf>,
    lut_strength: f32,
    apply_scanner_icc: bool,
    auto_levels: bool,
    neutralize_white_border: bool,
    black_point: f32,
    white_point: f32,
    format_angles: std::collections::HashMap<InstantFormat, i16>,
    reframe: ReframeOptions,
    sweep_override: Option<bool>,
}

fn parse_hex_color(raw: &str) -> Result<[u8; 3], String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "white" | "classic" | "classic-white" => return Ok([248, 247, 244]),
        "pure-white" | "pure" => return Ok([255, 255, 255]),
        "black" | "matte-black" => return Ok([18, 18, 20]),
        other => {
            let hex = other.trim_start_matches('#');
            if hex.len() != 6 {
                return Err(format!(
                    "invalid --reframe-border '{raw}' (use white|pure-white|black|#RRGGBB)"
                ));
            }
            let r = u8::from_str_radix(&hex[0..2], 16)
                .map_err(|_| format!("invalid hex color '{raw}'"))?;
            let g = u8::from_str_radix(&hex[2..4], 16)
                .map_err(|_| format!("invalid hex color '{raw}'"))?;
            let b = u8::from_str_radix(&hex[4..6], 16)
                .map_err(|_| format!("invalid hex color '{raw}'"))?;
            Ok([r, g, b])
        }
    }
}

fn parse_curve_spec(spec: &str) -> Result<Vec<[f32; 2]>, String> {
    if let Some(preset) = preset_curve_points(spec) {
        return Ok(preset);
    }
    let mut pts = Vec::new();
    for pair in spec.split(',') {
        let trimmed = pair.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((xs, ys)) = trimmed.split_once(':') else {
            return Err(format!(
                "invalid --curve value '{spec}' (use linear|polaroid|s-curve|shadow-lift or x:y,...)"
            ));
        };
        let x = xs
            .trim()
            .parse::<f32>()
            .map_err(|_| format!("invalid curve X '{xs}'"))?;
        let y = ys
            .trim()
            .parse::<f32>()
            .map_err(|_| format!("invalid curve Y '{ys}'"))?;
        pts.push([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]);
    }
    if pts.len() < 2 {
        return Err("custom --curve requires at least two x:y points".to_string());
    }
    Ok(pts)
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
        list_scanners: false,
        flip_bed_180: false,
        scanner: "virtual:dark-mixed".to_string(),
        input: None,
        input_dpi: 300.0,
        prescan_dpi: 100,
        fine_dpi: 300,
        bit_depth: BitDepth::Bits8,
        format: ExportFormat::Tiff,
        out_dir: PathBuf::from("./instant-scans"),
        prefix: "instant".to_string(),
        background: BackgroundMode::Auto,
        pass_mode: ScanPassMode::Smart,
        gamma: 1.22,
        curve_spec: "linear".to_string(),
        curve_points: vec![[0.0, 0.0], [1.0, 1.0]],
        saturation: 0.0,
        lut_path: None,
        lut_strength: 1.0,
        apply_scanner_icc: true,
        auto_levels: true,
        neutralize_white_border: false,
        black_point: 0.0,
        white_point: 255.0,
        format_angles: std::collections::HashMap::new(),
        reframe: ReframeOptions::default(),
        sweep_override: None,
    };

    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut need_val = || {
            it.next()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "--list-scanners" => args.list_scanners = true,
            "--flip-bed-180" => args.flip_bed_180 = true,
            "--scanner" => args.scanner = need_val()?,
            "--input" => args.input = Some(PathBuf::from(need_val()?)),
            "--input-dpi" => {
                args.input_dpi = need_val()?
                    .parse::<f64>()
                    .map_err(|_| "invalid --input-dpi".to_string())?;
            }
            "--prescan-dpi" => {
                args.prescan_dpi = need_val()?
                    .parse::<u32>()
                    .map_err(|_| "invalid --prescan-dpi".to_string())?;
            }
            "--fine-dpi" => {
                args.fine_dpi = need_val()?
                    .parse::<u32>()
                    .map_err(|_| "invalid --fine-dpi".to_string())?;
            }
            "--bit-depth" => {
                let b = need_val()?
                    .parse::<u8>()
                    .map_err(|_| "invalid --bit-depth".to_string())?;
                args.bit_depth = BitDepth::from_bits(b).map_err(|e| e.to_string())?;
            }
            "--format" => {
                args.format = ExportFormat::from_name(&need_val()?).map_err(|e| e.to_string())?;
            }
            "--out" => args.out_dir = PathBuf::from(need_val()?),
            "--prefix" => args.prefix = need_val()?,
            "--background" => {
                args.background = match need_val()?.to_ascii_lowercase().as_str() {
                    "auto" => BackgroundMode::Auto,
                    "dark" | "dark_backing" => BackgroundMode::DarkBacking,
                    "white" | "white_lid" => BackgroundMode::WhiteLid,
                    other => return Err(format!("unknown --background: {other}")),
                };
            }
            "--no-merge-strips" => args.pass_mode = ScanPassMode::PerFrame,
            "--pass-mode" => {
                let m = need_val()?;
                args.pass_mode = match m.trim().to_ascii_lowercase().as_str() {
                    "smart" => ScanPassMode::Smart,
                    "single" | "single_pass" | "single-pass" => ScanPassMode::SinglePass,
                    "per_frame" | "per-frame" | "individual" => ScanPassMode::PerFrame,
                    other => return Err(format!("unknown --pass-mode: {other}")),
                };
            }
            "--no-icc" => args.apply_scanner_icc = false,
            "--no-auto-levels" => args.auto_levels = false,
            "--neutralize-border" => args.neutralize_white_border = true,
            "--black-point" => {
                args.black_point = need_val()?
                    .parse::<f32>()
                    .map_err(|_| "invalid --black-point (expected 0..120)".to_string())?
                    .clamp(0.0, 120.0);
            }
            "--white-point" => {
                args.white_point = need_val()?
                    .parse::<f32>()
                    .map_err(|_| "invalid --white-point (expected 135..255)".to_string())?
                    .clamp(135.0, 255.0);
            }
            "--gamma" => {
                args.gamma = need_val()?
                    .parse::<f32>()
                    .map_err(|_| "invalid --gamma (expected 0.40..2.50)".to_string())?
                    .clamp(0.40, 2.50);
            }
            "--curve" => {
                let spec = need_val()?;
                args.curve_points = parse_curve_spec(&spec)?;
                args.curve_spec = spec;
            }
            "--saturation" => {
                args.saturation = need_val()?
                    .parse::<f32>()
                    .map_err(|_| "invalid --saturation (expected -100..100)".to_string())?
                    .clamp(-100.0, 100.0);
            }
            "--lut" => {
                args.lut_path = Some(PathBuf::from(need_val()?));
            }
            "--lut-strength" => {
                let raw = need_val()?
                    .parse::<f32>()
                    .map_err(|_| "invalid --lut-strength (expected 0..100)".to_string())?;
                args.lut_strength = (raw.clamp(0.0, 100.0)) / 100.0;
            }
            "--format-angle" => {
                let raw = need_val()?;
                let Some((fmt_s, deg_s)) = raw.split_once('=') else {
                    return Err(format!(
                        "invalid --format-angle '{raw}' (expected FMT=DEG, e.g. instax_wide=90)"
                    ));
                };
                let Some(fmt) = InstantFormat::from_id(&fmt_s.trim().to_ascii_lowercase()) else {
                    return Err(format!(
                        "unknown film format '{fmt_s}' (use polaroid_600|polaroid_go|instax_mini|instax_square|instax_wide)"
                    ));
                };
                let deg = deg_s
                    .trim()
                    .parse::<i16>()
                    .map_err(|_| format!("invalid angle '{deg_s}' in --format-angle"))?;
                let norm = normalize_cardinal_deg(deg);
                if norm == 0 {
                    args.format_angles.remove(&fmt);
                } else {
                    args.format_angles.insert(fmt, norm);
                }
            }
            "--reframe" => args.reframe.enabled = true,
            "--reframe-no-inner" => args.reframe.export_inner = false,
            "--reframe-inset" => {
                args.reframe.inner_inset_mm = need_val()?
                    .parse::<f64>()
                    .map_err(|_| "invalid --reframe-inset (expected mm, e.g. 0.6)".to_string())?
                    .clamp(0.0, 4.0);
            }
            "--reframe-border" => {
                args.reframe.border_rgb = parse_hex_color(&need_val()?)?;
            }
            "--single-sweep" => args.sweep_override = Some(true),
            "--two-pass" => args.sweep_override = Some(false),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(args)
}

fn print_usage() {
    println!(
        "\
instant-scan — direct flatbed Polaroid / Instax instant print scanner CLI

USAGE:
    instant-scan [OPTIONS]

OPTIONS:
    --list-scanners         List all discovered scanners (Epson Direct, Windows WIA, eSCL/AirScan, Virtual)
    --scanner <ID>          auto | epson:<MODEL> | wia:<ID> | escl:<URL> | virtual:dark-mixed | virtual:white-lid
    --flip-bed-180          Toggle 180-degree flatbed orientation for this run
    --input <FILE>          Use a scanned flatbed PNG/JPEG file as virtual bed
    --input-dpi <DPI>       DPI of --input image (default: 300)
    --prescan-dpi <DPI>     Prescan DPI for frame detection (default: 100)
    --fine-dpi <DPI>        Fine scan DPI (default: 300)
    --bit-depth <8|16>      Output bit depth (default: 8)
    --format <png|tiff|jpeg> Export format (default: tiff)
    --out <DIR>             Output directory (default: ./instant-scans)
    --prefix <PREFIX>       Filename prefix (default: instant)
    --background <MODE>     auto | dark | white (default: auto)
    --no-icc                Disable automatic Scanner ICC -> sRGB conversion
    --no-auto-levels        Disable automatic black/white point levels
    --neutralize-border     Per-channel auto-levels to remove white-border tint
    --black-point <0..120>  Manual black point (default: 0)
    --white-point <135..255> Manual white point (default: 255)
    --gamma <0.40..2.50>    Midtone gamma lift (default: 1.22)
    --curve <PRESET|PTS>    linear | polaroid | s-curve | shadow-lift | x:y,...
    --saturation <VAL>      Global output saturation, -100..100 (default: 0)
    --lut <FILE>            Apply an sRGB .cube (3D/1D) or Hald CLUT .png color LUT
    --lut-strength <0..100> LUT blend intensity percentage (default: 100)
    --pass-mode <MODE>      smart | single | per-frame (default: smart)
    --no-merge-strips       Alias for --pass-mode per-frame
    --single-sweep          Scan full bed once at --fine-dpi (auto-enabled on hardware <= 300 DPI)
    --two-pass              Force separate prescan + fine-scan passes even at <= 300 DPI
    --format-angle <F=DEG>  Default output angle per film (0|90|-90|180), repeatable
                            e.g. --format-angle instax_wide=90
    --reframe               Strip scanned borders and reframe in crisp synthetic border
    --reframe-inset <MM>    Extra inner crop inset in mm (default: 0.6)
    --reframe-border <CLR>  white | pure-white | black | #RRGGBB (default: white)
    --reframe-no-inner      Do not save companion borderless _inner image"
    );
}

fn run(args: CliArgs) -> Result<(), Box<dyn std::error::Error>> {
    if args.list_scanners {
        let scanners = discover_scanners();
        println!("Discovered {} scanner(s):", scanners.len());
        for s in scanners {
            let status = if s.available { "ready" } else { "offline" };
            println!(
                "  [{:<17}] ({:<7}) {:<34} {} — {}",
                format!("{:?}", s.backend),
                status,
                s.id,
                s.name,
                s.detail
            );
        }
        return Ok(());
    }

    let mut scanner: Box<dyn FlatbedScanner> = if let Some(path) = &args.input {
        Box::new(instant_scan_core::OrientedScanner::new(
            Box::new(
                instant_scan_core::scanner::virtual_bed::VirtualFlatbedScanner::from_image_file(
                    path,
                    args.input_dpi,
                )?,
            ),
            false,
        ))
    } else {
        open_scanner(&args.scanner)?
    };
    if args.flip_bed_180 {
        let cur = scanner.bed_rotated_180();
        scanner.set_bed_rotated_180(!cur);
    }

    let caps = scanner.capabilities();
    println!(
        "Scanner: {} ({:.1} x {:.1} mm)",
        caps.name, caps.bed_width_mm, caps.bed_height_mm
    );

    let never_cancel = AtomicBool::new(false);
    let is_virtual = caps.backend == BackendKind::VirtualFlatbed;
    let job_t0 = Instant::now();

    let export_opts = ExportOptions {
        output_dir: args.out_dir,
        prefix: args.prefix,
        format: args.format,
    };
    let rectify_opts = RectifyOptions::default();
    let lut_summary = if let Some(ref lut_p) = args.lut_path {
        let lut = ColorLut::load_cached(lut_p)?;
        let info = lut.info(lut_p);
        let dim = if info.kind == "3D" {
            format!("{}^3", info.size)
        } else {
            format!("{} 1D", info.size)
        };
        Some(format!(
            "{} ({dim}, {:.0}%)",
            info.title.as_deref().unwrap_or(&info.name),
            args.lut_strength * 100.0
        ))
    } else {
        None
    };

    let adjustments = ColorAdjustments {
        apply_scanner_icc: args.apply_scanner_icc,
        auto_levels: args.auto_levels,
        neutralize_white_border: args.neutralize_white_border,
        black_point: args.black_point,
        white_point: args.white_point,
        gamma: args.gamma,
        curve_points: args.curve_points,
        saturation: args.saturation,
        lut_path: args.lut_path.as_ref().map(|p| p.display().to_string()),
        lut_strength: args.lut_strength,
    }
    .clamped();

    // On hardware flatbeds at <= 300 DPI, a separate 100 DPI prescan + full-bed carriage return
    // (~16s total) takes as long as scanning the entire bed at 300 DPI (~15.5s). Default to a
    // single full-bed hardware sweep at --fine-dpi and detect frames on an in-memory 100 DPI view.
    let use_single_sweep = args
        .sweep_override
        .unwrap_or(!is_virtual && (args.fine_dpi <= 300 || args.prescan_dpi == 0));

    if use_single_sweep {
        println!(
            "Direct scanning full bed at {} DPI ({}-bit, single hardware sweep)...",
            args.fine_dpi,
            args.bit_depth.bits()
        );
        let sweep_t0 = Instant::now();
        let mut sweep_started: Option<Instant> = None;
        let full_scan = scanner.scan_region_with_progress(
            &ScanRequest {
                rect_mm: ScanRectMm::full_bed(caps.bed_width_mm, caps.bed_height_mm),
                dpi: args.fine_dpi,
                bit_depth: args.bit_depth,
                preview: false,
            },
            &never_cancel,
            &mut |f| {
                if f > 0.0 && sweep_started.is_none() {
                    sweep_started = Some(Instant::now());
                }
                let pct = (f * 100.0).round() as u32;
                if f >= 0.04 {
                    let s_el = sweep_started
                        .map(|s| s.elapsed().as_secs_f64())
                        .unwrap_or_else(|| sweep_t0.elapsed().as_secs_f64());
                    let eta = s_el * ((1.0 - f) / f) as f64;
                    print!("\r  Scanning: {pct:3}% (~{eta:.0}s left)   ");
                } else {
                    print!("\r  Scanning: calibrating...       ");
                }
                let _ = std::io::stdout().flush();
            },
        )?;
        println!(
            "\r  Hardware scan complete in {:.1}s.          ",
            sweep_t0.elapsed().as_secs_f64()
        );

        let detect_dpi = if args.prescan_dpi > 0 {
            (args.prescan_dpi as f64).min(full_scan.dpi)
        } else {
            100.0f64.min(full_scan.dpi)
        };
        let mut resampled;
        let detect_view = if full_scan.dpi > detect_dpi + 10.0 {
            resampled = full_scan.resample_to_dpi(detect_dpi);
            if adjustments.apply_scanner_icc {
                instant_scan_core::apply_scanner_icc_to_srgb(&mut resampled);
            }
            &resampled
        } else if adjustments.apply_scanner_icc && full_scan.icc_profile.is_some() {
            resampled = full_scan.clone();
            instant_scan_core::apply_scanner_icc_to_srgb(&mut resampled);
            &resampled
        } else {
            &full_scan
        };

        let mut det = detect_frames(
            detect_view,
            &DetectOptions {
                background_mode: args.background,
                ..Default::default()
            },
        );
        for f in &mut det.frames {
            if let Some(&deg) = args.format_angles.get(&f.format) {
                f.output_rotation_deg = deg;
            }
        }
        println!(
            "Detected background: {:?} (RGB {:.0},{:.0},{:.0}) — {} frame(s)",
            det.background,
            det.background_rgb[0],
            det.background_rgb[1],
            det.background_rgb[2],
            det.frames.len()
        );
        println!(
            "{:<10} {:<15} {:>14} {:>14} {:>9} {:>6} {:>7} {:>6}",
            "ID", "Format", "Center (mm)", "Size (mm)", "Rot (deg)", "Out", "Conf", "Chin"
        );
        for f in &det.frames {
            let out_str = if f.output_rotation_deg == 0 {
                "0°".to_string()
            } else {
                format!("{:+}°", f.output_rotation_deg)
            };
            println!(
                "{:<10} {:<15} {:>6.1},{:>6.1} {:>6.1}x{:>6.1} {:>9.2} {:>6} {:>7.2} {:>6.2}",
                f.id,
                f.format.id(),
                f.center_x_mm,
                f.center_y_mm,
                f.width_mm,
                f.height_mm,
                f.rotation_deg,
                out_str,
                f.confidence,
                f.chin_confidence
            );
        }

        if det.frames.is_empty() {
            scanner.close()?;
            println!("No instant frames detected.");
            return Ok(());
        }

        if !adjustments.is_identity() {
            println!(
                "Tone pipeline: icc={}, auto_levels={}, neutralize_border={}, bp={:.0}, wp={:.0}, gamma={:.2}, curve={}, saturation={:+.1}, lut={}",
                adjustments.apply_scanner_icc,
                adjustments.auto_levels,
                adjustments.neutralize_white_border,
                adjustments.black_point,
                adjustments.white_point,
                adjustments.gamma,
                args.curve_spec,
                adjustments.saturation,
                lut_summary.as_deref().unwrap_or("none")
            );
        }

        let proc_t0 = Instant::now();
        let mut saved_count = 0u32;
        for frame in &det.frames {
            let out = process_rectified_frame(
                &full_scan,
                frame,
                &rectify_opts,
                &adjustments,
                &args.reframe,
                &never_cancel,
            )?;
            let out_path =
                save_scan_image(&out.primary, frame.format, &export_opts, saved_count + 1)?;
            saved_count += 1;
            println!(
                "  Saved {} -> {} ({}x{} px, {:.0} DPI)",
                frame.id,
                out_path.display(),
                out.primary.width,
                out.primary.height,
                out.primary.dpi
            );
            if let Some(inner) = out.inner_content {
                let inner_path = companion_output_path(&out_path, "inner");
                write_scan_image_to_path(&inner, &inner_path, args.format)?;
                saved_count += 1;
                println!(
                    "  Saved {} (inner) -> {} ({}x{} px, {:.0} DPI)",
                    frame.id,
                    inner_path.display(),
                    inner.width,
                    inner.height,
                    inner.dpi
                );
            }
        }

        scanner.close()?;
        println!(
            "Done. Saved {saved_count} file(s) in {:.1}s total (post-processed in {:.2}s).",
            job_t0.elapsed().as_secs_f64(),
            proc_t0.elapsed().as_secs_f64()
        );
        return Ok(());
    }

    println!("Prescanning at {} DPI...", args.prescan_dpi);
    let pre_t0 = Instant::now();
    let mut pre_scan_started: Option<Instant> = None;
    let prescan = scanner.prescan_with_progress(args.prescan_dpi, &never_cancel, &mut |f| {
        if f > 0.0 && pre_scan_started.is_none() {
            pre_scan_started = Some(Instant::now());
        }
        let pct = (f * 100.0).round() as u32;
        if f >= 0.04 {
            let s_el = pre_scan_started
                .map(|s| s.elapsed().as_secs_f64())
                .unwrap_or_else(|| pre_t0.elapsed().as_secs_f64());
            let eta = s_el * ((1.0 - f) / f) as f64;
            print!("\r  Prescan: {pct:3}% (~{eta:.0}s left)   ");
        } else {
            print!("\r  Prescan: calibrating...       ");
        }
        let _ = std::io::stdout().flush();
    })?;
    let pre_elapsed = pre_t0.elapsed().as_secs_f64();
    println!("\r  Prescan complete in {pre_elapsed:.1}s.          ");

    let measured_sec_per_mm_300 = if !is_virtual && caps.bed_height_mm > 10.0 {
        let s_el = pre_scan_started
            .map(|s| s.elapsed().as_secs_f64())
            .unwrap_or(pre_elapsed);
        Some((((s_el - 5.5).max(3.0)) / caps.bed_height_mm).clamp(0.015, 0.12))
    } else {
        None
    };
    let mut det = detect_frames(
        &prescan,
        &DetectOptions {
            background_mode: args.background,
            ..Default::default()
        },
    );
    for f in &mut det.frames {
        if let Some(&deg) = args.format_angles.get(&f.format) {
            f.output_rotation_deg = deg;
        }
    }
    println!(
        "Detected background: {:?} (RGB {:.0},{:.0},{:.0}) — {} frame(s)",
        det.background,
        det.background_rgb[0],
        det.background_rgb[1],
        det.background_rgb[2],
        det.frames.len()
    );
    println!(
        "{:<10} {:<15} {:>14} {:>14} {:>9} {:>6} {:>7} {:>6}",
        "ID", "Format", "Center (mm)", "Size (mm)", "Rot (deg)", "Out", "Conf", "Chin"
    );
    for f in &det.frames {
        let out_str = if f.output_rotation_deg == 0 {
            "0°".to_string()
        } else {
            format!("{:+}°", f.output_rotation_deg)
        };
        println!(
            "{:<10} {:<15} {:>6.1},{:>6.1} {:>6.1}x{:>6.1} {:>9.2} {:>6} {:>7.2} {:>6.2}",
            f.id,
            f.format.id(),
            f.center_x_mm,
            f.center_y_mm,
            f.width_mm,
            f.height_mm,
            f.rotation_deg,
            out_str,
            f.confidence,
            f.chin_confidence
        );
    }

    if det.frames.is_empty() {
        println!("No instant frames detected.");
        return Ok(());
    }

    let strips = plan_fine_scans_for_mode(
        &det.frames,
        caps.bed_width_mm,
        caps.bed_height_mm,
        3.0,
        args.fine_dpi,
        args.pass_mode,
    );
    let est = estimate_fine_scan(&strips, args.fine_dpi, is_virtual, measured_sec_per_mm_300);
    println!(
        "Fine scanning {} frame(s) across {} pass(es) [{:?}] at {} DPI ({}-bit, est ~{:.0}s)...",
        det.frames.len(),
        strips.len(),
        args.pass_mode,
        args.fine_dpi,
        args.bit_depth.bits(),
        est.estimated_sec
    );

    if !adjustments.is_identity() {
        println!(
            "Tone pipeline: icc={}, auto_levels={}, neutralize_border={}, bp={:.0}, wp={:.0}, gamma={:.2}, curve={}, saturation={:+.1}, lut={}",
            adjustments.apply_scanner_icc,
            adjustments.auto_levels,
            adjustments.neutralize_white_border,
            adjustments.black_point,
            adjustments.white_point,
            adjustments.gamma,
            args.curve_spec,
            adjustments.saturation,
            lut_summary.as_deref().unwrap_or("none")
        );
    }

    let fine_t0 = Instant::now();
    let mut saved_count = 0u32;
    for (s_idx, strip) in strips.iter().enumerate() {
        println!(
            "  Pass {}/{}: ({:.1}, {:.1}) {:.1}x{:.1} mm -> {} frame(s)",
            s_idx + 1,
            strips.len(),
            strip.rect_mm.x_mm,
            strip.rect_mm.y_mm,
            strip.rect_mm.width_mm,
            strip.rect_mm.height_mm,
            strip.frame_indices.len()
        );
        let mut s_started: Option<Instant> = None;
        let region = scanner.scan_region_with_progress(
            &ScanRequest {
                rect_mm: strip.rect_mm,
                dpi: args.fine_dpi,
                bit_depth: args.bit_depth,
                preview: false,
            },
            &never_cancel,
            &mut |f| {
                if f > 0.0 && s_started.is_none() {
                    s_started = Some(Instant::now());
                }
                let pct = (f * 100.0).round() as u32;
                if f >= 0.04 {
                    let s_el = s_started
                        .map(|s| s.elapsed().as_secs_f64())
                        .unwrap_or(0.0);
                    let eta = s_el * ((1.0 - f) / f) as f64;
                    print!("\r    Scanning: {pct:3}% (~{eta:.0}s left)   ");
                } else {
                    print!("\r    Scanning: calibrating...       ");
                }
                let _ = std::io::stdout().flush();
            },
        )?;
        println!("\r    Scan pass complete.            ");
        for &fi in &strip.frame_indices {
            let frame = &det.frames[fi];
            let out = process_rectified_frame(
                &region,
                frame,
                &rectify_opts,
                &adjustments,
                &args.reframe,
                &never_cancel,
            )?;
            let out_path = save_scan_image(&out.primary, frame.format, &export_opts, saved_count + 1)?;
            saved_count += 1;
            println!(
                "    Saved {} -> {} ({}x{} px, {:.0} DPI)",
                frame.id,
                out_path.display(),
                out.primary.width,
                out.primary.height,
                out.primary.dpi
            );
            if let Some(inner) = out.inner_content {
                let inner_path = companion_output_path(&out_path, "inner");
                write_scan_image_to_path(&inner, &inner_path, args.format)?;
                saved_count += 1;
                println!(
                    "    Saved {} (inner) -> {} ({}x{} px, {:.0} DPI)",
                    frame.id,
                    inner_path.display(),
                    inner.width,
                    inner.height,
                    inner.dpi
                );
            }
        }
    }

    scanner.close()?;
    println!(
        "Done. Saved {saved_count} file(s) in {:.1}s fine ({:.1}s total).",
        fine_t0.elapsed().as_secs_f64(),
        job_t0.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            print_usage();
            return ExitCode::from(2);
        }
    };
    if let Err(e) = run(args) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
