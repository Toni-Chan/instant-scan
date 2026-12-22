use std::path::PathBuf;
use std::process::ExitCode;

use instant_scan_core::scanner::epson_interpreter::{
    discover_installed_epson_models, list_connected_epson_usb, models_root_dir,
    EpsonInterpreterScanner, InterpreterBundle, EPSON_VENDOR_ID,
};
use instant_scan_core::FlatbedScanner;

fn main() -> ExitCode {
    let mut do_identify = false;
    let mut prescan_out: Option<PathBuf> = None;
    let mut model_id: Option<String> = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--identify" => do_identify = true,
            "--model" => {
                if let Some(m) = it.next() {
                    model_id = Some(m);
                }
            }
            "--prescan" => {
                if let Some(p) = it.next() {
                    prescan_out = Some(p.into());
                }
            }
            "-h" | "--help" => {
                println!(
                    "\
v600-probe — inspect macOS Epson Scan 2 models, Interpreter bundles & USB scanners

USAGE:
    v600-probe [--model ES00A1|ES0282|...] [--identify] [--prescan <out.png>]"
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
    let models = discover_installed_epson_models();
    if models.is_empty() {
        println!("No Epson Scan 2 ES* model directories found.");
    } else {
        println!("Installed Epson Scan 2 models ({}):", models.len());
        for m in &models {
            let pid_str = m
                .product_id
                .map(|p| format!("{EPSON_VENDOR_ID:04X}:{p:04X}"))
                .unwrap_or_else(|| "unknown".to_string());
            let proto_str = format!(
                "cmd_type={} protocol={}",
                m.command_type
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".to_string()),
                m.protocol
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".to_string())
            );
            println!("  - {} ({}) [{}] {}", m.model_id, m.name, pid_str, proto_str);
            if let Some(bundle_path) = &m.bundle_path {
                let probe = InterpreterBundle::probe(bundle_path);
                println!(
                    "      interpreter: {} (loaded={} symbols_ok={}{})",
                    bundle_path.display(),
                    probe.loaded,
                    probe.symbols_ok,
                    if probe.missing_symbols.is_empty() {
                        String::new()
                    } else {
                        format!(" err={:?}", probe.missing_symbols)
                    }
                );
            } else {
                println!("      interpreter: none (direct protocol / ESC/I-2)");
            }
            if let Some(fw) = &m.firmware_path {
                println!("      firmware: {}", fw.display());
            }
            if let Some(icc) = &m.icc_path {
                println!("      icc: {}", icc.display());
            }
        }
    }

    println!("\nConnected USB Epson devices (VID 0x{EPSON_VENDOR_ID:04X}):");
    let mut first_connected_model: Option<String> = None;
    match list_connected_epson_usb() {
        Ok(devs) if devs.is_empty() => {
            println!("  0 Epson USB devices connected (OS USB/usbscan stack does not currently see VID 0x04B8 — wake scanner, check power/cable, or replug).");
        }
        Ok(devs) => {
            for d in devs {
                if first_connected_model.is_none() {
                    first_connected_model = d.model_id.clone();
                }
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
        let default_model = if cfg!(target_os = "windows") {
            "ES00DD"
        } else {
            "ES00A1"
        };
        let model_id = model_id
            .or(first_connected_model)
            .unwrap_or_else(|| default_model.to_string());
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
