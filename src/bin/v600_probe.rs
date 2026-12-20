use std::path::PathBuf;
use std::process::ExitCode;

use instant_scan_core::scanner::epson_interpreter::{
    discover_installed_bundles, list_connected_epson_usb, models_root_dir, EpsonInterpreterScanner,
    InterpreterBundle,
};
use instant_scan_core::FlatbedScanner;

fn main() -> ExitCode {
    let mut do_identify = false;
    let mut prescan_out: Option<PathBuf> = None;
    let mut model_id = "ES00A1".to_string();

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--identify" => do_identify = true,
            "--model" => {
                if let Some(m) = it.next() {
                    model_id = m;
                }
            }
            "--prescan" => {
                if let Some(p) = it.next() {
                    prescan_out = Some(PathBuf::from(p));
                }
            }
            "-h" | "--help" => {
                println!(
                    "\
v600-probe — inspect macOS Epson Interpreter bundles & USB scanners

USAGE:
    v600-probe [--model ES00A1] [--identify] [--prescan <out.png>]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    println!("Epson Scan 2 models dir: {}", models_root_dir().display());
    let bundles = discover_installed_bundles();
    if bundles.is_empty() {
        println!("No Epson Interpreter *.bundle packages found.");
    } else {
        println!("Installed Epson Interpreter bundles ({}):", bundles.len());
        for b in &bundles {
            let probe = InterpreterBundle::probe(&b.bundle_path);
            println!(
                "  - {} ({})\n      bundle: {}\n      loaded={} symbols_ok={}{}",
                b.model_id,
                b.name,
                b.bundle_path.display(),
                probe.loaded,
                probe.symbols_ok,
                if probe.missing_symbols.is_empty() {
                    String::new()
                } else {
                    format!(" err={:?}", probe.missing_symbols)
                }
            );
            if let Some(fw) = &b.firmware_path {
                println!("      firmware: {}", fw.display());
            }
            if let Some(icc) = &b.icc_path {
                println!("      icc: {}", icc.display());
            }
        }
    }

    println!("\nConnected USB Epson devices (VID 0x04B8):");
    match list_connected_epson_usb() {
        Ok(devs) if devs.is_empty() => {
            println!("  0 Epson USB devices connected.");
        }
        Ok(devs) => {
            for d in devs {
                println!(
                    "  - {:04X}:{:04X} {} model={} serial={}",
                    d.vendor_id,
                    d.product_id,
                    d.product_name,
                    d.model_id.as_deref().unwrap_or("unknown"),
                    d.serial.as_deref().unwrap_or("-")
                );
            }
        }
        Err(e) => {
            println!("  USB enumeration error: {e}");
        }
    }

    if do_identify || prescan_out.is_some() {
        println!("\nOpening Epson model {model_id}...");
        match EpsonInterpreterScanner::open_model(&model_id) {
            Ok(mut scanner) => {
                let caps = scanner.capabilities();
                println!(
                    "Connected: {} ({:.1} x {:.1} mm)",
                    caps.name, caps.bed_width_mm, caps.bed_height_mm
                );
                if let Some(out_path) = prescan_out {
                    println!("Running 100 DPI prescan -> {}", out_path.display());
                    match scanner.prescan(100) {
                        Ok(img) => {
                            if let Err(e) = instant_scan_core::write_scan_image_to_path(
                                &img,
                                &out_path,
                                instant_scan_core::ExportFormat::Png,
                            ) {
                                eprintln!("Failed to save prescan: {e}");
                                return ExitCode::FAILURE;
                            }
                            println!("Saved {}x{} prescan.", img.width, img.height);
                        }
                        Err(e) => {
                            eprintln!("Prescan failed: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
                let _ = scanner.close();
            }
            Err(e) => {
                eprintln!("Could not open {model_id}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    ExitCode::SUCCESS
}
