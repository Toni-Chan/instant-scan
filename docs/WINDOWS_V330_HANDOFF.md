# Windows & Epson Perfection V330 Handoff Guide

This guide gives agents on a Windows machine everything needed to pick up from the existing macOS/cross-platform `instant-scan` codebase and bring up the **Epson Perfection V330 Photo (`GT-F730`)**.

---

## 1. Current State (What Already Works Cross-Platform)

Already implemented, tested (13/13 tests passing), and platform-independent:

- `src/formats.rs`, `src/image_buf.rs`, `src/adjust.rs` (global contrast & saturation, 8/16-bit)
- `src/detect.rs`, `src/planner.rs`, `src/rectify.rs`, `src/export.rs`
- `src/scanner/mod.rs` (`FlatbedScanner` trait)
- `src/scanner/esci.rs` (pure-Rust Epson ESC/I & FS/I protocol state machine: `ESC @`, `FS I` / `ESC I`, `FS W` / `FS G`, classic fallback)
- `src/scanner/virtual_bed.rs` (virtual presets & file-backed flatbed)
- `src/bin/instant_scan.rs` (headless CLI)
- `desktop/` (Tauri 2 UI, interactive SVG frame overlays, Global Output controls, upright preview, folder picker, saved-scans gallery)

What is **macOS-only today**:

- `src/scanner/epson_interpreter.rs` has a macOS `CoreFoundation` (`CFBundleCreate` + `CFBundleLoadExecutable`) loader for `Interpreter *.bundle`. On Windows it currently compiles cleanly with a stub (`InterpreterBundle::load` returns an error) and `EpsonInterpreterScanner` returns `NoScanner`.

---

## 2. Epson Perfection V330 Target Hardware

Already registered in `KNOWN_EPSON_MODELS` (`src/scanner/epson_interpreter.rs`):

- **Model ID:** `ES00AD`
- **USB VID:PID:** `04B8:0142` (Seiko Epson Corp.)
- **Product Name:** `EPSON Perfection V330 Photo (GT-F730)`
- **Bed Size:** `215.9 × 297.18 mm` (A4/Letter flatbed)
- **Supported DPIs:** `75, 100, 150, 300, 600, 1200, 2400`
- **Firmware / Interpreter:**
  - Windows: typically `esintad.dll` (or `esci-interpreter` equivalent) + `esfwad.bin` installed with Epson Scan / Epson Scan 2
  - macOS: `Interpreter AD.bundle` + `EsfwAD.bin`

> **Note:** On macOS, `Interpreter A1.bundle` (V600) exports `INTInit`, `INTRead`, `INTWrite`, `INTClose`, `INTGetUSBError`, and `INTGetInterpreterError` with verified `arm64` signature:
> ```c
> uint8_t INTInit(UsbReadFn read_fn, UsbWriteFn write_fn, void* ctx);
> void    INTClose(void);
> uint8_t INTRead(uint8_t* buf, uint32_t len);
> uint8_t INTWrite(const uint8_t* buf, uint32_t len);
> int16_t INTGetUSBError(void);
> int32_t INTGetInterpreterError(void);
> // read_fn/write_fn(buf, len, ctx, int16_t* err_out) -> int8_t (nonzero = ok)
> ```
> **Do not assume the Windows DLL has identical exports or calling convention** — inspect it directly first!

---

## 3. Windows Prerequisites

1. **Rust MSVC toolchain:** `x86_64-pc-windows-msvc` + Visual Studio C++ Build Tools.
2. **WebView2 Runtime:** required for Tauri 2 (preinstalled on Windows 11; install Evergreen WebView2 on Windows 10 if missing).
3. **Icons for installer bundling (optional):** `desktop/src-tauri/tauri.conf.json` currently lists `icons/icon.png`. If building an NSIS/MSI installer on Windows, add `desktop/src-tauri/icons/icon.ico` and reference it in `tauri.conf.json` (or `tauri.windows.conf.json`).
4. **Build & sanity-check before touching USB:**
   ```powershell
   cargo test
   cargo run --bin instant-scan -- --scanner virtual:dark-mixed --prescan-dpi 100 --fine-dpi 300 --format tiff --out .\out-scans
   cd desktop\src-tauri
   cargo run
   ```

---

## 4. Step-by-Step: Inspect the Installed Epson V330 Driver on Windows

Before writing the Windows loader, locate and inspect the installed Epson Scan files (typically under `C:\Windows\twain_32\escndv\`, `C:\Program Files (x86)\epson\`, or `C:\Program Files\epson\`):

```powershell
# Find V330 interpreter DLL and firmware
Get-ChildItem -Path "C:\Program Files (x86)\epson","C:\Program Files\epson","C:\Windows\twain_32" -Recurse -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -match "esint|esfw|ad|0142" } |
  Select-Object FullName, Length

# Inspect PE architecture (x86 32-bit vs x64 64-bit) and exported functions
dumpbin /headers "<path-to-esintad.dll>" | Select-String "machine"
dumpbin /exports "<path-to-esintad.dll>"
```

**Critical 32-bit vs 64-bit check:**
Many older Windows Epson Scan interpreter DLLs (`esint*.dll`) are **32-bit (`x86`) only**, while the Tauri 2 desktop app is typically **64-bit (`x86_64`)**. A 64-bit process **cannot** `LoadLibraryW` a 32-bit DLL directly. If `dumpbin /headers` reports `14C machine (x86)`:
- Build a tiny `i686-pc-windows-msvc` helper binary (e.g. `esint-bridge-x86.exe`) that loads the 32-bit DLL and talks to `instant-scan` over stdin/stdout or a named pipe implementing `EsciChannel`.
- Or compile the core CLI/app for `i686-pc-windows-msvc` during initial hardware bring-up.

Also note the exact **calling convention** (`cdecl` vs `stdcall` — `@N` name decoration in `dumpbin /exports` reveals `stdcall`) and whether `INTInit` expects a firmware path or reads `esfwad.bin` relative to the DLL directory.

---

## 5. Recommended Windows Backend Options

Implement whichever fits the driver reality on the Windows box — all plug cleanly into `FlatbedScanner` in `src/scanner/mod.rs`:

### Option A — Direct Interpreter DLL + WinUSB (`nusb`)
- Matches the macOS Option 1 architecture (`EsciSession<InterpreterChannel>`).
- Requires replacing/binding the USB driver for `04B8:0142` to **WinUSB** (via Zadig for dev, or a signed `.inf` catalog for distribution — note that binding WinUSB replaces Epson's `usbscan.sys` driver so Epson Scan won't see the scanner while WinUSB is bound).
- On Windows, `nusb 0.2` already uses WinUSB natively.
- Implement `LoadLibraryW` + `GetProcAddress` in `src/scanner/epson_interpreter.rs` behind `#[cfg(target_os = "windows")]` (or spawn the `x86` IPC helper if `esintad.dll` is 32-bit).

### Option B — Direct Interpreter DLL + stock `usbscan.sys`
- Avoids replacing the stock Windows driver (both Epson Scan and `instant-scan` keep working).
- Open the scanner device interface (`GUID_DEVINTERFACE_USBSCAN` via SetupAPI / `windows-sys`) with `CreateFileW`, and implement `EsciChannel` / USB read & write callbacks using `ReadFile` / `WriteFile` and `IOCTL_GET_USB_DESCRIPTOR` / `IOCTL_CANCEL_IO`.

### Option C — WIA 2.0 (`IWiaDevMgr2`) `FlatbedScanner` Backend
- Best general-purpose Windows backend to add alongside direct Epson support: works with the **stock** Epson V330 Windows driver *and* supports other flatbed scanners (Canon, HP, Brother, newer Epsons) out of the box.
- Add `src/scanner/wia.rs` (`BackendKind::Wia` or new variant in `src/scanner/mod.rs`) implementing `FlatbedScanner`.

---

## 6. Windows Hardware Verification Checklist

1. Confirm USB device detection:
   ```powershell
   Get-PnpDevice | Where-Object { $_.InstanceId -match "VID_04B8&PID_0142" }
   ```
   (And run `cargo run --bin v600-probe` to confirm `nusb` sees `04B8:0142` if WinUSB is bound.)
2. Verify `INTInit` + firmware upload (`esfwad.bin`) + `ESC @` + `FS I` identity query with `INSTANT_SCAN_USB_TRACE=1`.
3. Capture a 100 DPI full-bed prescan PNG and inspect orientation, DPI scaling, and RGB channel ordering (confirm line-sequential vs pixel-interleaved RGB on V330).
4. Place 2–4 mixed instant prints on a matte dark card, run `instant-scan` and the Tauri 2 desktop app, verify upright chin detection, Y-strip merging, global contrast/saturation, and fine-scan edge refinement at 300–600 DPI.
5. Check whether the V330 returns an ICC profile path in its Windows driver folder; if so, wire `icc_name` / path lookup so TIFF exports embed it automatically.

---

## 7. Notes for Agents Updating This Repo

- Keep all imaging, detection, rectification, adjustment, and export logic platform-independent.
- Keep `src/scanner/epson_interpreter.rs` cross-platform using `#[cfg(target_os = "macos")]` and `#[cfg(target_os = "windows")]` blocks.
- Run `cargo test` and `cargo check` in `desktop/src-tauri` before pushing.
- If adding a new crate dependency, verify it builds cleanly on both macOS and Windows.
