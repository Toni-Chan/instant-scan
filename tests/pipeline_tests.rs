use instant_scan_core::scanner::virtual_bed::{preset_ground_truth, VirtualBedPreset, VirtualFlatbedScanner};
use instant_scan_core::{
    detect_frames, next_output_path, plan_fine_scans, rectify_frame, save_scan_image,
    BackgroundMode, BitDepth, DetectOptions, DetectedBackground, ExportFormat, ExportOptions,
    FlatbedScanner, ImagePixels, RectifyOptions, ScanImage, ScanRequest, MM_PER_INCH,
};

fn angular_diff_deg(a: f64, b: f64) -> f64 {
    let mut d = (a - b) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    }
    if d <= -180.0 {
        d += 360.0;
    }
    d.abs()
}

#[test]
fn detect_and_rectify_dark_mixed_preset() {
    let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::DarkMixed);
    let prescan = scanner.prescan(100).unwrap();
    let det = detect_frames(
        &prescan,
        &DetectOptions {
            background_mode: BackgroundMode::Auto,
            ..Default::default()
        },
    );

    assert_eq!(det.background, DetectedBackground::DarkBacking);
    let gt = preset_ground_truth(VirtualBedPreset::DarkMixed);
    assert_eq!(
        det.frames.len(),
        gt.len(),
        "expected {} frames, got {}: {:?}",
        gt.len(),
        det.frames.len(),
        det.frames
    );

    for truth in &gt {
        let matched = det
            .frames
            .iter()
            .find(|f| {
                (f.center_x_mm - truth.center_x_mm).hypot(f.center_y_mm - truth.center_y_mm) < 5.0
            })
            .unwrap_or_else(|| panic!("no detected frame near {:?} in {:?}", truth, det.frames));

        assert_eq!(matched.format, truth.format, "format mismatch for {truth:?}");
        let center_err =
            (matched.center_x_mm - truth.center_x_mm).hypot(matched.center_y_mm - truth.center_y_mm);
        assert!(
            center_err < 2.0,
            "center error too large for {:?}: {center_err:.2} mm",
            truth.format
        );
        let rot_err = angular_diff_deg(matched.rotation_deg, truth.rotation_deg);
        assert!(
            rot_err < 2.0,
            "rotation error too large for {:?}: detected={:.2}°, truth={:.2}°, err={rot_err:.2}°",
            truth.format,
            matched.rotation_deg,
            truth.rotation_deg
        );
    }

    // Verify full strip-scan + rectify pipeline produces upright outputs of expected size.
    let caps = scanner.capabilities();
    let strips = plan_fine_scans(&det.frames, caps.bed_width_mm, caps.bed_height_mm, 3.0, true);
    assert_eq!(strips.len(), 2, "4 prints in 2 rows should merge into 2 strips");

    let rectify_opts = RectifyOptions::default();
    for strip in &strips {
        let region = scanner
            .scan_region(&ScanRequest {
                rect_mm: strip.rect_mm,
                dpi: 150,
                bit_depth: BitDepth::Bits8,
                preview: false,
            })
            .unwrap();
        for &fi in &strip.frame_indices {
            let f = &det.frames[fi];
            let rect = rectify_frame(&region, f, &rectify_opts).unwrap();
            let exp_w = (f.width_mm * 150.0 / MM_PER_INCH).round() as i32;
            let exp_h = (f.height_mm * 150.0 / MM_PER_INCH).round() as i32;
            assert!(
                (exp_w - 14..=exp_w + 1).contains(&(rect.width as i32)),
                "unexpected rectified width {} vs exp_w {exp_w}",
                rect.width
            );
            assert!(
                (exp_h - 14..=exp_h + 1).contains(&(rect.height as i32)),
                "unexpected rectified height {} vs exp_h {exp_h}",
                rect.height
            );

            // Confirm the thick chin is at the BOTTOM of the rectified print (uniform border color)
            // rather than the TOP (inside the photograph), and zero dark background/bevel sliver remains.
            let spec = f.format.spec().unwrap();
            let ppm = rect.px_per_mm();
            let top_y = ((spec.border_top_mm + 4.0) * ppm) as i32;
            let bot_y = rect.height as i32 - ((spec.border_top_mm + 4.0) * ppm) as i32;
            let mid_x = rect.width as i32 / 2;
            let mid_y = rect.height as i32 / 2;
            let side_x = ((spec.border_side_mm * 0.5) * ppm).max(1.0) as i32;
            let side_ref = rect.pixel_rgb_f32(side_x, mid_y);
            let top_px = rect.pixel_rgb_f32(mid_x, top_y);
            let bot_px = rect.pixel_rgb_f32(mid_x, bot_y);
            let dist = |a: [f32; 3], b: [f32; 3]| {
                ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
            };
            assert!(
                dist(bot_px, side_ref) < 25.0 && dist(top_px, side_ref) > dist(bot_px, side_ref) + 20.0,
                "print {:?} does not appear upright after rectification (top={top_px:?}, bot={bot_px:?}, side={side_ref:?})",
                f.format
            );
            for (edge_name, edge_px) in [
                ("top", rect.pixel_rgb_f32(mid_x, 0)),
                ("bottom", rect.pixel_rgb_f32(mid_x, rect.height as i32 - 1)),
                ("left", rect.pixel_rgb_f32(0, mid_y)),
                ("right", rect.pixel_rgb_f32(rect.width as i32 - 1, mid_y)),
            ] {
                assert!(
                    dist(edge_px, side_ref) < 25.0,
                    "print {:?} {edge_name} outer edge still shows sliver ({edge_px:?} vs border {side_ref:?})",
                    f.format
                );
            }
        }
    }
}

#[test]
fn detect_white_lid_preset() {
    let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::WhiteLid);
    let prescan = scanner.prescan(100).unwrap();
    let det = detect_frames(
        &prescan,
        &DetectOptions {
            background_mode: BackgroundMode::Auto,
            ..Default::default()
        },
    );

    assert_eq!(det.background, DetectedBackground::WhiteLid);
    let gt = preset_ground_truth(VirtualBedPreset::WhiteLid);
    assert_eq!(
        det.frames.len(),
        gt.len(),
        "expected {} frames on white lid, got {}: {:?}",
        gt.len(),
        det.frames.len(),
        det.frames
    );

    for truth in &gt {
        let matched = det
            .frames
            .iter()
            .find(|f| {
                (f.center_x_mm - truth.center_x_mm).hypot(f.center_y_mm - truth.center_y_mm) < 6.0
            })
            .unwrap_or_else(|| panic!("no detected frame near {:?} in {:?}", truth, det.frames));
        assert_eq!(matched.format, truth.format, "format mismatch for {truth:?}");
        let center_err =
            (matched.center_x_mm - truth.center_x_mm).hypot(matched.center_y_mm - truth.center_y_mm);
        assert!(
            center_err < 2.5,
            "white-lid center error for {:?}: {center_err:.2} mm",
            truth.format
        );
        let rot_err = angular_diff_deg(matched.rotation_deg, truth.rotation_deg);
        assert!(
            rot_err < 2.5,
            "white-lid rotation error for {:?}: detected={:.2}°, truth={:.2}°, err={rot_err:.2}°",
            truth.format,
            matched.rotation_deg,
            truth.rotation_deg
        );
    }
}

#[test]
fn planner_merges_overlapping_y_only() {
    let gt = preset_ground_truth(VirtualBedPreset::DarkMixed);
    let frames: Vec<_> = gt
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let spec = p.format.spec().unwrap();
            instant_scan_core::DetectedFrame {
                id: format!("f{i}"),
                label: format!("F{i}"),
                format: p.format,
                center_x_mm: p.center_x_mm,
                center_y_mm: p.center_y_mm,
                width_mm: spec.outer_w_mm,
                height_mm: spec.outer_h_mm,
                rotation_deg: p.rotation_deg,
                output_rotation_deg: 0,
                trim_mm: 0.0,
                enabled: true,
                confidence: 1.0,
                chin_confidence: 1.0,
            }
        })
        .collect();

    let merged = plan_fine_scans(&frames, 215.9, 297.18, 2.0, true);
    let unmerged = plan_fine_scans(&frames, 215.9, 297.18, 2.0, false);
    assert_eq!(merged.len(), 2);
    assert_eq!(unmerged.len(), 4);
}

#[test]
fn export_png_tiff_jpeg_and_no_overwrite() {
    let dir = std::env::temp_dir().join(format!("instant_scan_export_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 8-bit image with synthetic ICC profile
    let mut img8 = ScanImage::new_rgb8(4, 3, 300.0, (0.0, 0.0), vec![200u8; 4 * 3 * 3]);
    img8.icc_profile = Some(vec![0xAA, 0xBB, 0xCC, 0xDD]);

    // 16-bit image
    let mut img16 = ScanImage::new_rgb16(4, 3, 600.0, (0.0, 0.0), vec![40000u16; 4 * 3 * 3]);
    img16.icc_profile = Some(vec![1, 2, 3, 4, 5]); // odd length tests TIFF padding

    let p_png8 = save_scan_image(
        &img8,
        instant_scan_core::InstantFormat::Polaroid600,
        &ExportOptions {
            output_dir: dir.clone(),
            prefix: "test".into(),
            format: ExportFormat::Png,
        },
        1,
    )
    .unwrap();
    let p_png8_2 = next_output_path(
        &dir,
        "test",
        instant_scan_core::InstantFormat::Polaroid600,
        ExportFormat::Png,
        1,
    );
    assert_ne!(p_png8, p_png8_2, "must not overwrite existing file");

    let p_png16 = save_scan_image(
        &img16,
        instant_scan_core::InstantFormat::InstaxMini,
        &ExportOptions {
            output_dir: dir.clone(),
            prefix: "test".into(),
            format: ExportFormat::Png,
        },
        1,
    )
    .unwrap();
    let p_tiff8 = save_scan_image(
        &img8,
        instant_scan_core::InstantFormat::Polaroid600,
        &ExportOptions {
            output_dir: dir.clone(),
            prefix: "test".into(),
            format: ExportFormat::Tiff,
        },
        1,
    )
    .unwrap();
    let p_tiff16 = save_scan_image(
        &img16,
        instant_scan_core::InstantFormat::InstaxSquare,
        &ExportOptions {
            output_dir: dir.clone(),
            prefix: "test".into(),
            format: ExportFormat::Tiff,
        },
        1,
    )
    .unwrap();
    let p_jpg = save_scan_image(
        &img16,
        instant_scan_core::InstantFormat::InstaxWide,
        &ExportOptions {
            output_dir: dir.clone(),
            prefix: "test".into(),
            format: ExportFormat::Jpeg { quality: 90 },
        },
        1,
    )
    .unwrap();

    // Verify TIFF headers & ICC tag 34675 (0x8773 LE = [0x73, 0x87])
    for path in [&p_tiff8, &p_tiff16] {
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[0..4], b"II*\0", "valid little-endian TIFF header");
        let n_tags = u16::from_le_bytes([bytes[8], bytes[9]]);
        let mut found_icc = false;
        let mut found_unit = false;
        for i in 0..n_tags as usize {
            let off = 10 + i * 12;
            let tag = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
            if tag == 34675 {
                found_icc = true;
            }
            if tag == 296 {
                found_unit = true;
            }
        }
        assert!(found_icc, "missing ICC tag 34675 in {}", path.display());
        assert!(found_unit, "missing ResolutionUnit tag 296 in {}", path.display());
    }

    assert!(std::fs::metadata(&p_png8).unwrap().len() > 0);
    assert!(std::fs::metadata(&p_png16).unwrap().len() > 0);
    assert!(std::fs::metadata(&p_jpg).unwrap().len() > 0);

    // Ensure 16-bit PNG preserves bit depth.
    let loaded = image::open(&p_png16).unwrap();
    assert_eq!(loaded.width(), 4);
    assert_eq!(loaded.height(), 3);
    assert!(matches!(img16.pixels, ImagePixels::Rgb16(_)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(all(target_os = "macos", feature = "epson-interpreter"))]
#[test]
fn macos_interpreter_a1_bundle_loads_and_resolves_symbols() {
    use std::path::PathBuf;
    use instant_scan_core::scanner::epson_interpreter::InterpreterBundle;
    let path = PathBuf::from(
        "/Library/Image Capture/Support/EPSON/Epson Scan 2/Models/ES00A1/Interpreter A1.bundle",
    );
    if !path.is_dir() {
        return;
    }
    let probe = InterpreterBundle::probe(&path);
    assert!(
        probe.loaded && probe.symbols_ok,
        "Interpreter A1 probe failed: {probe:?}"
    );
}

#[test]
fn cancellable_virtual_scan_and_rectify_abort_cleanly() {
    use std::sync::atomic::AtomicBool;
    use instant_scan_core::{rectify_frame_cancellable, ScanError, ScanRectMm};

    let mut scanner = VirtualFlatbedScanner::from_preset(VirtualBedPreset::DarkMixed);
    let cancelled = AtomicBool::new(true);

    let prescan_res = scanner.prescan_cancellable(100, &cancelled);
    assert!(matches!(prescan_res, Err(ScanError::Cancelled)));

    let region_res = scanner.scan_region_cancellable(
        &ScanRequest {
            rect_mm: ScanRectMm::full_bed(100.0, 100.0),
            dpi: 100,
            bit_depth: BitDepth::Bits8,
            preview: false,
        },
        &cancelled,
    );
    assert!(matches!(region_res, Err(ScanError::Cancelled)));

    let fresh = scanner.prescan(100).unwrap();
    let frame = instant_scan_core::DetectedFrame {
        id: "f1".into(),
        label: "F1".into(),
        format: instant_scan_core::InstantFormat::Polaroid600,
        center_x_mm: 56.0,
        center_y_mm: 74.0,
        width_mm: 88.9,
        height_mm: 107.95,
        rotation_deg: 0.0,
        output_rotation_deg: 0,
        trim_mm: 0.0,
        enabled: true,
        confidence: 1.0,
        chin_confidence: 1.0,
    };
    let rect_res = rectify_frame_cancellable(&fresh, &frame, &RectifyOptions::default(), &cancelled);
    assert!(matches!(rect_res, Err(ScanError::Cancelled)));
}
