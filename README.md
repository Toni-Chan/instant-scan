# Instant Scan

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)

Direct flatbed scanner workflow for **Polaroid** and **Instax** instant prints — built with a Rust core library, headless CLI tools, and a Tauri 2 desktop UI.

Prints are detected by their physical millimeter dimensions (white or colored borders on either a dark backing card or a white flatbed lid), oriented upright automatically using the thick bottom chin, adjusted interactively on the prescan bed, batch fine-scanned in merged Y-strips, rectified with Catmull-Rom bicubic interpolation, optionally tuned with global **Contrast** and **Saturation**, and saved in **8-bit / 16-bit TIFF** (with DPI + ICC tags), **PNG**, or **JPEG** keeping the full instant frame.

> **Windows + Epson Perfection V330 agents:** Start with [docs/WINDOWS_V330_HANDOFF.md](docs/WINDOWS_V330_HANDOFF.md).

---

## Supported Instant Formats

| Format | Outer Frame (mm) | Inner Photo (mm) | Top / Side / Bottom Chin (mm) |
| --- | ---: | ---: | ---: |
| Polaroid 600 / SX-70 / i-Type | `88.9 × 107.95` | `79.0 × 79.0` | `5.5 / 4.95 / 23.45` |
| Polaroid Go | `53.9 × 66.6` | `46.0 × 47.0` | `3.8 / 3.95 / 15.8` |
| Instax Mini | `54.0 × 86.0` | `46.0 × 62.0` | `6.0 / 4.0 / 18.0` |
| Instax Square | `72.0 × 86.0` | `62.0 × 62.0` | `7.0 / 5.0 / 17.0` |
| Instax Wide | `108.0 × 86.0` | `99.0 × 62.0` | `6.5 / 4.5 / 17.5` |

Custom manual dimensions are also supported.

---

## Architecture

```text
instant-scan/
├── Cargo.toml                  # instant-scan-core crate + CLI binaries
├── src/
│   ├── lib.rs                  # Public exports
│   ├── error.rs                # ScanError enum
│   ├── formats.rs              # Instant print millimeter specs & matching
│   ├── image_buf.rs            # 8/16-bit RGB ScanImage with mm↔px calibration
│   ├── adjust.rs               # Global levels, gamma, PCHIP curve, saturation & LUT pipeline
│   ├── lut.rs                  # sRGB .cube (3D/1D) & Hald CLUT PNG tetrahedral LUT engine
│   ├── detect.rs               # Background segmentation, OBB hull, chin orientation
│   ├── planner.rs              # Y-overlapping strip merge planner
│   ├── rectify.rs              # Edge refinement & Catmull-Rom bicubic rectification
│   ├── export.rs               # PNG (8/16), TIFF (8/16 + DPI + ICC), JPEG
│   ├── scanner/
│   │   ├── mod.rs              # Pluggable FlatbedScanner trait, OrientedScanner & discovery
│   │   ├── esci.rs             # Pure-Rust Epson ESC/I & FS/I protocol state machine
│   │   ├── epson_interpreter.rs # Direct Epson Interpreter (macOS CFBundle + Windows usbscan.sys & registry discovery)
│   │   ├── windows_usbscan.rs  # Windows stock usbscan.sys + STI lock & firmware transport
│   │   ├── windows_wia.rs      # Universal Windows WIA 2.0 flatbed backend (any installed Windows driver)
│   │   ├── escl.rs             # Driverless eSCL (AirScan / Mopria) network & IPP-USB backend
│   │   └── virtual_bed.rs      # Virtual presets & file-backed flatbed backend
│   └── bin/
│       ├── instant_scan.rs     # Headless CLI pipeline
│       └── v600_probe.rs       # Epson bundle & USB probe utility
├── tests/
│   └── pipeline_tests.rs       # End-to-end detection, rectify, planner, export, ABI tests
├── desktop/
│   ├── frontend/               # Zero-bundler HTML/CSS/JS darkroom UI
│   └── src-tauri/              # Tauri 2 Rust host & commands
└── docs/
    └── WINDOWS_V330_HANDOFF.md # Windows porting & Epson V330 implementation guide
```

---

## Universal Flatbed Support

Instant Scan discovers scanners across multiple backends in priority order:

1. **Direct Epson Interpreter (`epson:<MODEL>`)** — Fast native ESC/I + hardware fast-preview + automatic ICC profile on macOS (`Interpreter *.bundle`) and Windows (dynamic Windows Image Class registry discovery of installed `Esxuin*.dll` / `Esfw*.bin` over stock `usbscan.sys`).
2. **Windows WIA 2.0 (`wia:<DEVICE_ID>`)** — Universal Windows backend supporting any flatbed scanner with an installed Windows driver (Canon, HP, Brother, Plustek, Epson, WSD network scanners, etc.).
3. **eSCL / AirScan (`escl:http://<host>:<port>/eSCL`)** — Cross-platform driverless HTTP/XML scanning over Wi-Fi/LAN (auto-discovered via mDNS `_uscan._tcp.local.` or added manually via **+ Network…**) and IPP-USB.
4. **Virtual & File Flatbeds (`virtual:dark-mixed`, `virtual:white-lid`, `--input <FILE>`)** — Offline testing and post-processing of existing flatbed scans.

Per-scanner 180° bed orientation is persisted automatically per scanner ID via the **Flip Bed 180°** toggle in the Raw Bed view (or `--flip-bed-180` in the CLI).

### Registered Epson Models

Additional installed Epson models on Windows are discovered dynamically from the Windows Image Class registry (`DeviceData\ModelCode`, `ExtCmdModule`, `ExtBinModule`).

| Model ID | USB VID:PID | Scanner | macOS Bundle | Windows Module |
| --- | --- | --- | --- | --- |
| `ES00A1` | `04B8:013A` | EPSON Perfection V600 Photo (GT-X820) | `Interpreter A1.bundle` | `esintA1.dll` / `EsfwA1.bin` |
| `ES00AD` | `04B8:0142` | EPSON Perfection V330 Photo (GT-F730) | `Interpreter AD.bundle` | `esintad.dll` / `esfwad.bin` |
| `ES00DD` | `04B8:014A` | EPSON Perfection V37 / V370 Photo | `Interpreter DD.bundle` | `esxuindd.dll` / `esfwdd.bin` (`usbscan.sys` + STI lock) |
| `ES00EB` | `04B8:013D` | EPSON Perfection V39 | `Interpreter EB.bundle` | `esxuin*.dll` |
| `ES0283` | `04B8:013F` | EPSON Perfection V39 II | `Interpreter 282.bundle` | `esxuin*.dll` |

---

## Quick Start

### Run Tests

```bash
cargo test
```

### Run Headless CLI (Virtual Flatbed)

```bash
cargo run --bin instant-scan -- \
  --scanner virtual:dark-mixed \
  --prescan-dpi 100 \
  --fine-dpi 300 \
  --contrast 10 \
  --saturation 15 \
  --format tiff \
  --out ./out-scans
```

Use `--scanner virtual:white-lid` to test white-lid detection, or `--input <scan.png> --input-dpi 300` to process any existing flatbed scan.

### Probe Epson Bundles & USB Devices (macOS)

```bash
cargo run --bin v600-probe
# With hardware connected:
INSTANT_SCAN_USB_TRACE=1 cargo run --bin v600-probe -- --identify --prescan /tmp/prescan.png
```

### Run Tauri 2 Desktop App

```bash
cd desktop/src-tauri
cargo run
```

---

## License

Licensed under the [MIT + NO CLAUDE License (`MITNC-1.0`)](LICENSE) (`LicenseRef-MITNC-1.0`, source-available) — MIT-style permissions for all non-excluded parties; excludes Anthropic, PBC and its Affiliates, with text-and-data-mining rights reserved.
