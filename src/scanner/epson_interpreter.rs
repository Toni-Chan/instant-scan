//! Direct Epson flatbed scanner backend using native `arm64` Epson Scan 2
//! `Interpreter *.bundle` modules loaded via macOS `CoreFoundation` (`CFBundleCreate` +
//! `CFBundleLoadExecutable`) and raw USB bulk transfers via `nusb`.
//!
//! Using `CFBundleCreate` (rather than bare `dlopen`) is required because Epson's
//! `CUSD::DownLoadFirmware` looks up its firmware (`Esfw*.bin`) via
//! `CFBundleGetBundleWithIdentifier`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ScanError;
use crate::image_buf::ScanImage;
use crate::scanner::esci::{EsciChannel, EsciIdentity, EsciSession};
use crate::scanner::{BackendKind, FlatbedScanner, ScanRequest, ScannerCapabilities, ScannerDescriptor};

pub const EPSON_VENDOR_ID: u16 = 0x04B8;
pub const DEFAULT_MODELS_DIR: &str = "/Library/Image Capture/Support/EPSON/Epson Scan 2/Models";

/// Process-wide guard because Epson interpreter bundles keep singleton C++ state in globals.
static INTERPRETER_IN_USE: AtomicBool = AtomicBool::new(false);

struct InterpreterGuard;

impl InterpreterGuard {
    fn acquire() -> Result<Self, ScanError> {
        if INTERPRETER_IN_USE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Ok(Self)
        } else {
            Err(ScanError::Interpreter(
                "another Epson interpreter session is already active".into(),
            ))
        }
    }
}

impl Drop for InterpreterGuard {
    fn drop(&mut self) {
        INTERPRETER_IN_USE.store(false, Ordering::Release);
    }
}

/// Static metadata for supported Epson USB flatbed scanners.
#[derive(Debug, Clone, Copy)]
pub struct EpsonModelSpec {
    pub model_id: &'static str,
    pub product_id: u16,
    pub name: &'static str,
    pub bundle_name: &'static str,
    pub icc_name: Option<&'static str>,
    pub bed_width_mm: f64,
    pub bed_height_mm: f64,
    pub supported_dpis: &'static [u32],
}

pub const KNOWN_EPSON_MODELS: &[EpsonModelSpec] = &[
    EpsonModelSpec {
        model_id: "ES00A1",
        product_id: 0x013A,
        name: "EPSON Perfection V600 Photo (GT-X820)",
        bundle_name: "Interpreter A1.bundle",
        icc_name: Some("PERV600R.ICC"),
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400, 3200],
    },
    EpsonModelSpec {
        model_id: "ES00AD",
        product_id: 0x0142,
        name: "EPSON Perfection V330 Photo (GT-F730)",
        bundle_name: "Interpreter AD.bundle",
        icc_name: None,
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400],
    },
    EpsonModelSpec {
        model_id: "ES00DD",
        product_id: 0x014A,
        name: "EPSON Perfection V37 / V370 Photo",
        bundle_name: "Interpreter DD.bundle",
        icc_name: None,
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400, 3200],
    },
    EpsonModelSpec {
        model_id: "ES00EB",
        product_id: 0x013D,
        name: "EPSON Perfection V39",
        bundle_name: "Interpreter EB.bundle",
        icc_name: None,
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400, 4800],
    },
    EpsonModelSpec {
        model_id: "ES0283",
        product_id: 0x013F,
        name: "EPSON Perfection V39 II",
        bundle_name: "Interpreter 282.bundle",
        icc_name: Some("PERV392R.ICC"),
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400, 4800],
    },
];

/// Installed Epson Scan 2 model directory (with or without an `Interpreter *.bundle`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledEpsonModel {
    pub model_id: String,
    pub name: String,
    pub product_id: Option<u16>,
    pub command_type: Option<i64>,
    pub protocol: Option<i64>,
    pub interpreter_name: Option<String>,
    pub bundle_path: Option<PathBuf>,
    pub firmware_path: Option<PathBuf>,
    pub icc_path: Option<PathBuf>,
    pub plist_path: Option<PathBuf>,
}

/// Installed Epson Interpreter bundle discovered on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredBundle {
    pub model_id: String,
    pub product_id: Option<u16>,
    pub name: String,
    pub bundle_path: PathBuf,
    pub firmware_path: Option<PathBuf>,
    pub icc_path: Option<PathBuf>,
}

/// Verified C ABI callbacks for Epson `Interpreter *.bundle`.
///
/// Exact verified `arm64` signature from `Interpreter A1.bundle`:
/// - `INTInit(read_fn, write_fn, ctx) -> u8`
/// - `read_fn(buf, len, ctx, err_out: *mut i16) -> i8` (non-zero = success)
/// - `write_fn(buf, len, ctx, err_out: *mut i16) -> i8` (non-zero = success)
pub type UsbReadFn =
    unsafe extern "C" fn(buf: *mut u8, len: u32, ctx: *mut c_void, err_out: *mut i16) -> i8;
pub type UsbWriteFn =
    unsafe extern "C" fn(buf: *const u8, len: u32, ctx: *mut c_void, err_out: *mut i16) -> i8;

pub type IntInitFn =
    unsafe extern "C" fn(read_fn: UsbReadFn, write_fn: UsbWriteFn, ctx: *mut c_void) -> u8;
pub type IntCloseFn = unsafe extern "C" fn();
pub type IntReadFn = unsafe extern "C" fn(buf: *mut u8, len: u32) -> u8;
pub type IntWriteFn = unsafe extern "C" fn(buf: *const u8, len: u32) -> u8;
pub type IntGetUsbErrorFn = unsafe extern "C" fn() -> i16;
pub type IntGetInterpreterErrorFn = unsafe extern "C" fn() -> i32;

/// Summary of loaded bundle and resolved ABI symbols (safe for diagnostics).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleProbeResult {
    pub bundle_path: PathBuf,
    pub loaded: bool,
    pub symbols_ok: bool,
    pub missing_symbols: Vec<String>,
}

/// Base directory to search for Epson Scan 2 `Models/ES*` bundles.
pub fn models_root_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("EPSON_INTERPRETER_DIR") {
        if !override_dir.trim().is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    PathBuf::from(DEFAULT_MODELS_DIR)
}

#[derive(Default)]
struct ParsedHardwareInfo {
    model_name: Option<String>,
    product_id: Option<u16>,
    command_type: Option<i64>,
    protocol: Option<i64>,
    interpreter_name: Option<String>,
    reflective_icc: Option<String>,
}

fn find_model_plist(model_dir: &Path, model_id: &str) -> Option<PathBuf> {
    let base = model_dir
        .join(format!("{model_id}.bundle"))
        .join("Contents/Resources");
    for region in ["WW", "ALL", "US", "JP", "EU"] {
        let candidate = base.join(region).join(format!("{model_id}.plist"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn parse_model_plist(plist_path: &Path) -> ParsedHardwareInfo {
    let output = match std::process::Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist_path)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return ParsedHardwareInfo::default(),
    };
    let val: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(v) => v,
        Err(_) => return ParsedHardwareInfo::default(),
    };
    let hw = match val.get("HardwareInfo") {
        Some(h) => h,
        None => return ParsedHardwareInfo::default(),
    };
    let model_name = hw
        .get("ESModelName")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let product_id = hw
        .get("ESProductID")
        .and_then(|v| v.as_str())
        .and_then(|s| u16::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let command_type = hw.get("ESCommandType").and_then(|v| v.as_i64());
    let protocol = hw.get("ESProtocol").and_then(|v| v.as_i64());
    let interpreter_name = hw
        .get("ESInterpreterName")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let reflective_icc = hw
        .get("ESProfileName")
        .and_then(|p| p.get("Reflective"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    ParsedHardwareInfo {
        model_name,
        product_id,
        command_type,
        protocol,
        interpreter_name,
        reflective_icc,
    }
}

#[cfg(not(target_os = "macos"))]
fn parse_model_plist(_plist_path: &Path) -> ParsedHardwareInfo {
    ParsedHardwareInfo::default()
}

/// Scan the Epson Scan 2 models directory for all installed `ES*` model directories
/// (including native `ESC/I-2` models that do not ship an `Interpreter *.bundle`).
pub fn discover_installed_epson_models() -> Vec<InstalledEpsonModel> {
    let root = models_root_dir();
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return found,
    };
    for entry in entries.flatten() {
        let model_dir = entry.path();
        if !model_dir.is_dir() {
            continue;
        }
        let model_id = match model_dir.file_name().and_then(|n| n.to_str()) {
            Some(id) if id.starts_with("ES") => id.to_string(),
            _ => continue,
        };

        let plist_path = find_model_plist(&model_dir, &model_id);
        let parsed = plist_path
            .as_deref()
            .map(parse_model_plist)
            .unwrap_or_default();
        let spec = KNOWN_EPSON_MODELS.iter().find(|s| s.model_id == model_id);

        let mut bundle_path = None;
        let mut firmware_path = None;
        if let Ok(sub_entries) = std::fs::read_dir(&model_dir) {
            for sub in sub_entries.flatten() {
                let p = sub.path();
                let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if fname.starts_with("Interpreter ") && fname.ends_with(".bundle") && p.is_dir() {
                    firmware_path =
                        find_file_with_prefix(&p.join("Contents/Resources"), "Esfw", ".bin");
                    bundle_path = Some(p);
                    break;
                }
            }
        }
        if firmware_path.is_none() {
            firmware_path = find_file_with_prefix(&model_dir, "Esfw", ".bin")
                .or_else(|| find_file_with_prefix(&model_dir, "esfw", ".bin"));
        }

        let icc_name = parsed
            .reflective_icc
            .as_deref()
            .or_else(|| spec.and_then(|s| s.icc_name));
        let icc_path = icc_name.and_then(|icc| {
            let candidate = PathBuf::from("/Library/ColorSync/Profiles").join(icc);
            if candidate.exists() {
                Some(candidate)
            } else {
                find_icc_in_dir(&model_dir, icc)
            }
        });

        let name = parsed
            .model_name
            .or_else(|| spec.map(|s| s.name.to_string()))
            .unwrap_or_else(|| format!("EPSON {model_id}"));
        let product_id = parsed.product_id.or_else(|| spec.map(|s| s.product_id));

        found.push(InstalledEpsonModel {
            model_id,
            name,
            product_id,
            command_type: parsed.command_type,
            protocol: parsed.protocol,
            interpreter_name: parsed.interpreter_name,
            bundle_path,
            firmware_path,
            icc_path,
            plist_path,
        });
    }
    found.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    found
}

/// Scan the Epson Scan 2 models directory for installed `Interpreter *.bundle` bundles.
pub fn discover_installed_bundles() -> Vec<DiscoveredBundle> {
    discover_installed_epson_models()
        .into_iter()
        .filter_map(|m| {
            let bundle_path = m.bundle_path?;
            Some(DiscoveredBundle {
                model_id: m.model_id,
                product_id: m.product_id,
                name: m.name,
                bundle_path,
                firmware_path: m.firmware_path,
                icc_path: m.icc_path,
            })
        })
        .collect()
}

fn find_file_with_prefix(dir: &Path, prefix: &str, suffix: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let pfx = prefix.to_ascii_lowercase();
    let sfx = suffix.to_ascii_lowercase();
    for entry in entries.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str())?.to_ascii_lowercase();
        if name.starts_with(&pfx) && name.ends_with(&sfx) {
            return Some(p);
        }
    }
    None
}

fn find_icc_in_dir(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_icc_in_dir(&p, target_name) {
                return Some(found);
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case(target_name))
            .unwrap_or(false)
        {
            return Some(p);
        }
    }
    None
}

/// Connected USB Epson device summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedEpsonDevice {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product_name: String,
    pub serial: Option<String>,
    pub model_id: Option<String>,
}

/// List connected USB devices with Epson VID `0x04B8`.
#[cfg(feature = "usb")]
pub fn list_connected_epson_usb() -> Result<Vec<ConnectedEpsonDevice>, ScanError> {
    use nusb::MaybeFuture;

    let mut out = Vec::new();
    let iter = nusb::list_devices()
        .wait()
        .map_err(|e| ScanError::Usb(format!("list_devices: {e}")))?;
    for info in iter {
        if info.vendor_id() == EPSON_VENDOR_ID {
            let pid = info.product_id();
            let installed = discover_installed_epson_models();
            let model_id = installed
                .iter()
                .find(|m| m.product_id == Some(pid))
                .map(|m| m.model_id.clone())
                .or_else(|| {
                    KNOWN_EPSON_MODELS
                        .iter()
                        .find(|s| s.product_id == pid)
                        .map(|s| s.model_id.to_string())
                });
            let product_name = info
                .product_string()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("EPSON USB {:04X}:{:04X}", EPSON_VENDOR_ID, pid));
            out.push(ConnectedEpsonDevice {
                vendor_id: EPSON_VENDOR_ID,
                product_id: pid,
                product_name,
                serial: info.serial_number().map(|s| s.to_string()),
                model_id,
            });
        }
    }
    Ok(out)
}

#[cfg(not(feature = "usb"))]
pub fn list_connected_epson_usb() -> Result<Vec<ConnectedEpsonDevice>, ScanError> {
    Ok(Vec::new())
}

/// Build scanner descriptors for known/installed Epson interpreter models.
pub fn discover_epson_scanners() -> Vec<ScannerDescriptor> {
    let bundles = discover_installed_bundles();
    let usb_devices = list_connected_epson_usb().unwrap_or_default();
    let mut out = Vec::new();
    let mut seen_models = std::collections::HashSet::new();

    for spec in KNOWN_EPSON_MODELS {
        let has_bundle = bundles.iter().any(|b| b.model_id == spec.model_id);
        let usb_connected = usb_devices.iter().any(|d| d.product_id == spec.product_id);
        if !has_bundle && !usb_connected {
            continue;
        }
        seen_models.insert(spec.model_id.to_string());
        let detail = match (usb_connected, has_bundle) {
            (true, true) => "USB connected · native interpreter ready".to_string(),
            (false, true) => "Interpreter bundle installed · USB not connected".to_string(),
            (true, false) => "USB connected · interpreter bundle missing".to_string(),
            (false, false) => unreachable!(),
        };
        out.push(ScannerDescriptor {
            id: format!("epson:{}", spec.model_id),
            name: spec.name.to_string(),
            vendor: "EPSON".to_string(),
            backend: BackendKind::EpsonInterpreter,
            available: usb_connected && has_bundle,
            detail,
        });
    }

    // Also surface any dynamically discovered interpreter bundle not listed in KNOWN_EPSON_MODELS.
    for b in bundles {
        if seen_models.contains(&b.model_id) {
            continue;
        }
        let usb_connected = b
            .product_id
            .map(|pid| usb_devices.iter().any(|d| d.product_id == pid))
            .unwrap_or(false);
        let detail = if usb_connected {
            "USB connected · native interpreter ready".to_string()
        } else {
            "Interpreter bundle installed · USB not connected".to_string()
        };
        out.push(ScannerDescriptor {
            id: format!("epson:{}", b.model_id),
            name: b.name,
            vendor: "EPSON".to_string(),
            backend: BackendKind::EpsonInterpreter,
            available: usb_connected,
            detail,
        });
    }
    out
}

/// Loaded native macOS `Interpreter *.bundle` via `CoreFoundation`.
#[cfg(target_os = "macos")]
pub struct InterpreterBundle {
    cf_bundle: *const c_void,
    pub path: PathBuf,
    pub int_init: IntInitFn,
    pub int_close: IntCloseFn,
    pub int_read: IntReadFn,
    pub int_write: IntWriteFn,
    pub int_get_usb_error: IntGetUsbErrorFn,
    pub int_get_interpreter_error: IntGetInterpreterErrorFn,
}

#[cfg(target_os = "macos")]
unsafe impl Send for InterpreterBundle {}

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        buffer: *const u8,
        buf_len: isize,
        is_directory: u8,
    ) -> *const c_void;
    fn CFBundleCreate(allocator: *const c_void, bundle_url: *const c_void) -> *const c_void;
    fn CFBundleLoadExecutable(bundle: *const c_void) -> u8;
    fn CFBundleGetFunctionPointerForName(
        bundle: *const c_void,
        function_name: *const c_void,
    ) -> *mut c_void;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[cfg(target_os = "macos")]
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[cfg(target_os = "macos")]
impl InterpreterBundle {
    /// Load a macOS `.bundle` via `CFBundleCreate` + `CFBundleLoadExecutable` and resolve
    /// all 6 verified Epson interpreter entry points.
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        use std::os::unix::ffi::OsStrExt;

        if !path.is_dir() {
            return Err(ScanError::Interpreter(format!(
                "bundle path does not exist or is not a directory: {}",
                path.display()
            )));
        }

        let bytes = path.as_os_str().as_bytes();
        unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as isize,
                1,
            );
            if url.is_null() {
                return Err(ScanError::Interpreter(format!(
                    "CFURLCreateFromFileSystemRepresentation failed for {}",
                    path.display()
                )));
            }
            let bundle = CFBundleCreate(std::ptr::null(), url);
            CFRelease(url);
            if bundle.is_null() {
                return Err(ScanError::Interpreter(format!(
                    "CFBundleCreate failed for {}",
                    path.display()
                )));
            }
            if CFBundleLoadExecutable(bundle) == 0 {
                CFRelease(bundle);
                return Err(ScanError::Interpreter(format!(
                    "CFBundleLoadExecutable failed for {}",
                    path.display()
                )));
            }

            let resolve = |sym: &str| -> Result<*mut c_void, ScanError> {
                let name = CFStringCreateWithBytes(
                    std::ptr::null(),
                    sym.as_ptr(),
                    sym.len() as isize,
                    K_CF_STRING_ENCODING_UTF8,
                    0,
                );
                if name.is_null() {
                    return Err(ScanError::Interpreter(format!(
                        "CFStringCreateWithBytes failed for {sym}"
                    )));
                }
                let ptr = CFBundleGetFunctionPointerForName(bundle, name);
                CFRelease(name);
                if ptr.is_null() {
                    return Err(ScanError::Interpreter(format!(
                        "symbol not found in {}: {sym}",
                        path.display()
                    )));
                }
                Ok(ptr)
            };

            let int_init = match resolve("INTInit") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntInitFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };
            let int_close = match resolve("INTClose") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntCloseFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };
            let int_read = match resolve("INTRead") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntReadFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };
            let int_write = match resolve("INTWrite") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntWriteFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };
            let int_get_usb_error = match resolve("INTGetUSBError") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntGetUsbErrorFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };
            let int_get_interpreter_error = match resolve("INTGetInterpreterError") {
                Ok(p) => std::mem::transmute::<*mut c_void, IntGetInterpreterErrorFn>(p),
                Err(e) => {
                    CFRelease(bundle);
                    return Err(e);
                }
            };

            Ok(Self {
                cf_bundle: bundle,
                path: path.to_path_buf(),
                int_init,
                int_close,
                int_read,
                int_write,
                int_get_usb_error,
                int_get_interpreter_error,
            })
        }
    }

    /// Probe a bundle path without keeping it initialized.
    pub fn probe(path: &Path) -> BundleProbeResult {
        match Self::load(path) {
            Ok(_) => BundleProbeResult {
                bundle_path: path.to_path_buf(),
                loaded: true,
                symbols_ok: true,
                missing_symbols: Vec::new(),
            },
            Err(e) => BundleProbeResult {
                bundle_path: path.to_path_buf(),
                loaded: false,
                symbols_ok: false,
                missing_symbols: vec![e.to_string()],
            },
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for InterpreterBundle {
    fn drop(&mut self) {
        if !self.cf_bundle.is_null() {
            unsafe {
                CFRelease(self.cf_bundle);
            }
            self.cf_bundle = std::ptr::null();
        }
    }
}

/// Non-macOS stub so the crate compiles cross-platform.
#[cfg(not(target_os = "macos"))]
pub struct InterpreterBundle {
    pub path: PathBuf,
}

#[cfg(not(target_os = "macos"))]
impl InterpreterBundle {
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        Err(ScanError::Interpreter(format!(
            "macOS CFBundle loader unavailable on this platform: {}",
            path.display()
        )))
    }

    pub fn probe(path: &Path) -> BundleProbeResult {
        BundleProbeResult {
            bundle_path: path.to_path_buf(),
            loaded: false,
            symbols_ok: false,
            missing_symbols: vec!["macOS CFBundle loader unavailable".into()],
        }
    }
}

/// Blocking USB bulk transport built on `nusb 0.2`.
#[cfg(feature = "usb")]
pub struct NusbBulkTransport {
    _dev: nusb::Device,
    _iface: nusb::Interface,
    in_ep: nusb::Endpoint<nusb::transfer::Bulk, nusb::transfer::In>,
    out_ep: nusb::Endpoint<nusb::transfer::Bulk, nusb::transfer::Out>,
    in_max_packet: usize,
    read_buffer: Vec<u8>,
    trace: bool,
}

#[cfg(feature = "usb")]
impl NusbBulkTransport {
    pub fn open(vendor_id: u16, product_id: u16) -> Result<Self, ScanError> {
        use nusb::transfer::{Bulk, Direction, In, Out};
        use nusb::MaybeFuture;

        let info = nusb::list_devices()
            .wait()
            .map_err(|e| ScanError::Usb(format!("list_devices: {e}")))?
            .find(|d| d.vendor_id() == vendor_id && d.product_id() == product_id)
            .ok_or_else(|| {
                ScanError::NoScanner(format!(
                    "USB device {vendor_id:04X}:{product_id:04X} not connected"
                ))
            })?;

        let dev = info
            .open()
            .wait()
            .map_err(|e| ScanError::Usb(format!("open: {e}")))?;

        let default_cfg = dev
            .configurations()
            .next()
            .map(|c| c.configuration_value())
            .unwrap_or(1);
        let claim_err_msg = |e: nusb::Error| -> ScanError {
            let msg = format!("{e}");
            if msg.contains("0xe00002c5") || msg.to_ascii_lowercase().contains("exclusive") {
                ScanError::Usb(format!(
                    "claim_interface(0): {msg} — quit Epson ScanSmart / Epson Scanner Monitor / Event Manager and try again"
                ))
            } else {
                ScanError::Usb(format!("claim_interface(0): {msg}"))
            }
        };
        let claim_with_retry = || -> Result<nusb::Interface, ScanError> {
            let mut last_err = None;
            for attempt in 0..5 {
                match dev.claim_interface(0).wait() {
                    Ok(i) => return Ok(i),
                    Err(e)
                        if format!("{e}").to_ascii_lowercase().contains("not found")
                            && attempt < 4 =>
                    {
                        last_err = Some(e);
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    }
                    Err(e) => return Err(claim_err_msg(e)),
                }
            }
            Err(claim_err_msg(last_err.unwrap()))
        };

        if dev.active_configuration().is_err() {
            let _ = dev.set_configuration(default_cfg).wait();
            std::thread::sleep(std::time::Duration::from_millis(150));
        }

        let iface = match dev.claim_interface(0).wait() {
            Ok(i) => i,
            Err(first_err) if format!("{first_err}").to_ascii_lowercase().contains("not found") => {
                // macOS (especially behind chained USB 2.0 hubs) can leave an IOUSBHostDevice
                // unconfigured after abrupt exit or sleep; re-selecting Configuration 1 and
                // polling claim_interface(0) gives the hub time to republish IOUSBHostInterface@0.
                let _ = dev.set_configuration(default_cfg).wait();
                std::thread::sleep(std::time::Duration::from_millis(150));
                claim_with_retry()?
            }
            Err(e) => return Err(claim_err_msg(e)),
        };

        let mut in_addr = None;
        let mut out_addr = None;
        let mut in_max_packet = 512usize;

        if let Some(alt) = iface.descriptor() {
            for ep in alt.endpoints() {
                if ep.transfer_type() == nusb::descriptors::TransferType::Bulk {
                    match ep.direction() {
                        Direction::In if in_addr.is_none() => {
                            in_addr = Some(ep.address());
                            in_max_packet = ep.max_packet_size().max(64);
                        }
                        Direction::Out if out_addr.is_none() => {
                            out_addr = Some(ep.address());
                        }
                        _ => {}
                    }
                }
            }
        }

        let in_addr = in_addr
            .ok_or_else(|| ScanError::Usb("no bulk IN endpoint found on interface 0".into()))?;
        let out_addr = out_addr
            .ok_or_else(|| ScanError::Usb("no bulk OUT endpoint found on interface 0".into()))?;

        let mut in_ep = iface
            .endpoint::<Bulk, In>(in_addr)
            .map_err(|e| ScanError::Usb(format!("open IN ep 0x{in_addr:02X}: {e}")))?;
        let mut out_ep = iface
            .endpoint::<Bulk, Out>(out_addr)
            .map_err(|e| ScanError::Usb(format!("open OUT ep 0x{out_addr:02X}: {e}")))?;

        // Reset host + device DATA toggles and clear any leftover pipe stall from an
        // abruptly terminated prior session so INTInit's initial `1B 03` does not stall.
        let _ = out_ep.clear_halt().wait();
        let _ = in_ep.clear_halt().wait();

        let trace = std::env::var("INSTANT_SCAN_USB_TRACE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        Ok(Self {
            _dev: dev,
            _iface: iface,
            in_ep,
            out_ep,
            in_max_packet,
            read_buffer: Vec::new(),
            trace,
        })
    }

    pub fn bulk_write(&mut self, data: &[u8]) -> Result<(), ScanError> {
        use nusb::transfer::Buffer;

        if data.is_empty() {
            return Ok(());
        }
        if self.trace {
            let preview: String = data
                .iter()
                .take(16)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("[usb OUT {}B] {preview}", data.len());
        }
        let buf = Buffer::from(data.to_vec());
        let completion = self.out_ep.transfer_blocking(buf, std::time::Duration::from_secs(10));
        completion
            .status
            .map_err(|e| ScanError::Usb(format!("bulk OUT failed: {e:?}")))?;
        Ok(())
    }

    pub fn bulk_read(&mut self, out: &mut [u8]) -> Result<(), ScanError> {
        use nusb::transfer::Buffer;

        let mut filled = 0usize;
        while filled < out.len() {
            if !self.read_buffer.is_empty() {
                let take = (out.len() - filled).min(self.read_buffer.len());
                out[filled..filled + take].copy_from_slice(&self.read_buffer[..take]);
                self.read_buffer.drain(..take);
                filled += take;
                continue;
            }
            let rem = out.len() - filled;
            let rounded = round_up(rem, self.in_max_packet);
            let buf = Buffer::new(rounded);
            let completion = self.in_ep.transfer_blocking(buf, std::time::Duration::from_secs(30));
            completion
                .status
                .map_err(|e| ScanError::Usb(format!("bulk IN failed: {e:?}")))?;
            let data = completion.buffer;
            if data.is_empty() {
                return Err(ScanError::Usb("bulk IN returned 0 bytes".into()));
            }
            if self.trace {
                let preview: String = data
                    .iter()
                    .take(16)
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!("[usb IN  {}B] {preview}", data.len());
            }
            let take = (out.len() - filled).min(data.len());
            out[filled..filled + take].copy_from_slice(&data[..take]);
            if take < data.len() {
                self.read_buffer.extend_from_slice(&data[take..]);
            }
            filled += take;
        }
        Ok(())
    }
}

#[cfg(feature = "usb")]
fn round_up(n: usize, align: usize) -> usize {
    if align == 0 {
        return n.max(1);
    }
    let r = n % align;
    if r == 0 {
        n.max(align)
    } else {
        n + (align - r)
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
unsafe extern "C" fn usb_read_cb(
    buf: *mut u8,
    len: u32,
    ctx: *mut c_void,
    err_out: *mut i16,
) -> i8 {
    if buf.is_null() || ctx.is_null() {
        if !err_out.is_null() {
            *err_out = -1;
        }
        return 0;
    }
    let transport = &mut *(ctx as *mut NusbBulkTransport);
    let slice = std::slice::from_raw_parts_mut(buf, len as usize);
    match transport.bulk_read(slice) {
        Ok(()) => {
            if !err_out.is_null() {
                *err_out = 0;
            }
            1
        }
        Err(_) => {
            if !err_out.is_null() {
                *err_out = -5;
            }
            0
        }
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
unsafe extern "C" fn usb_write_cb(
    buf: *const u8,
    len: u32,
    ctx: *mut c_void,
    err_out: *mut i16,
) -> i8 {
    if buf.is_null() || ctx.is_null() {
        if !err_out.is_null() {
            *err_out = -1;
        }
        return 0;
    }
    let transport = &mut *(ctx as *mut NusbBulkTransport);
    let slice = std::slice::from_raw_parts(buf, len as usize);
    match transport.bulk_write(slice) {
        Ok(()) => {
            if !err_out.is_null() {
                *err_out = 0;
            }
            1
        }
        Err(_) => {
            if !err_out.is_null() {
                *err_out = -5;
            }
            0
        }
    }
}

/// `EsciChannel` adapter forwarding `INTWrite` / `INTRead` through a loaded `InterpreterBundle`.
#[cfg(all(feature = "usb", target_os = "macos"))]
pub struct InterpreterChannel {
    bundle: InterpreterBundle,
    _transport: Box<NusbBulkTransport>,
    _guard: InterpreterGuard,
    closed: bool,
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl InterpreterChannel {
    pub fn open(bundle_path: &Path, vendor_id: u16, product_id: u16) -> Result<Self, ScanError> {
        let guard = InterpreterGuard::acquire()?;
        let bundle = InterpreterBundle::load(bundle_path)?;
        let mut transport = Box::new(NusbBulkTransport::open(vendor_id, product_id)?);
        let ctx_ptr: *mut c_void = (&mut *transport as *mut NusbBulkTransport).cast();
        let ok = unsafe { (bundle.int_init)(usb_read_cb, usb_write_cb, ctx_ptr) };
        if ok == 0 {
            let usb_err = unsafe { (bundle.int_get_usb_error)() };
            let int_err = unsafe { (bundle.int_get_interpreter_error)() };
            return Err(ScanError::Interpreter(format!(
                "INTInit failed (usb_err={usb_err}, int_err={int_err})"
            )));
        }
        Ok(Self {
            bundle,
            _transport: transport,
            _guard: guard,
            closed: false,
        })
    }

    pub fn close_interpreter(&mut self) {
        if !self.closed {
            unsafe { (self.bundle.int_close)() };
            self.closed = true;
        }
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl EsciChannel for InterpreterChannel {
    fn write(&mut self, data: &[u8]) -> Result<(), ScanError> {
        if self.closed {
            return Err(ScanError::Interpreter("interpreter already closed".into()));
        }
        let ok = unsafe { (self.bundle.int_write)(data.as_ptr(), data.len() as u32) };
        if ok == 0 {
            let usb_err = unsafe { (self.bundle.int_get_usb_error)() };
            let int_err = unsafe { (self.bundle.int_get_interpreter_error)() };
            return Err(ScanError::Interpreter(format!(
                "INTWrite failed ({} bytes, usb_err={usb_err}, int_err={int_err})",
                data.len()
            )));
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
        if self.closed {
            return Err(ScanError::Interpreter("interpreter already closed".into()));
        }
        let ok = unsafe { (self.bundle.int_read)(buf.as_mut_ptr(), buf.len() as u32) };
        if ok == 0 {
            let usb_err = unsafe { (self.bundle.int_get_usb_error)() };
            let int_err = unsafe { (self.bundle.int_get_interpreter_error)() };
            return Err(ScanError::Interpreter(format!(
                "INTRead failed ({} bytes, usb_err={usb_err}, int_err={int_err})",
                buf.len()
            )));
        }
        Ok(())
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl Drop for InterpreterChannel {
    fn drop(&mut self) {
        self.close_interpreter();
    }
}

/// Native direct Epson flatbed scanner backed by `Interpreter *.bundle` + `EsciSession`.
#[cfg(all(feature = "usb", target_os = "macos"))]
pub struct EpsonInterpreterScanner {
    caps: ScannerCapabilities,
    identity: EsciIdentity,
    icc_bytes: Option<Vec<u8>>,
    session: EsciSession<InterpreterChannel>,
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl EpsonInterpreterScanner {
    pub fn open_model(model_id: &str) -> Result<Self, ScanError> {
        let spec = KNOWN_EPSON_MODELS.iter().find(|s| s.model_id == model_id);
        let bundles = discover_installed_bundles();
        let discovered = bundles
            .into_iter()
            .find(|b| b.model_id == model_id)
            .ok_or_else(|| {
                let hint = spec
                    .map(|s| s.bundle_name)
                    .unwrap_or("Interpreter *.bundle");
                ScanError::NoScanner(format!(
                    "interpreter bundle for {model_id} ({hint}) not found under {}",
                    models_root_dir().display()
                ))
            })?;

        let product_id = discovered
            .product_id
            .or_else(|| spec.map(|s| s.product_id))
            .ok_or_else(|| {
                ScanError::NoScanner(format!(
                    "unknown USB product ID for Epson model {model_id}"
                ))
            })?;

        let model_name = spec
            .map(|s| s.name.to_string())
            .unwrap_or_else(|| discovered.name.clone());
        let bed_width_mm = spec.map(|s| s.bed_width_mm).unwrap_or(215.9);
        let bed_height_mm = spec.map(|s| s.bed_height_mm).unwrap_or(297.18);
        let supported_dpis = spec
            .map(|s| s.supported_dpis.to_vec())
            .unwrap_or_else(|| vec![75, 100, 150, 300, 600, 1200, 2400]);

        let channel =
            InterpreterChannel::open(&discovered.bundle_path, EPSON_VENDOR_ID, product_id)?;
        let mut session = EsciSession::new(channel);
        session.reset()?;
        let identity = session.identify().unwrap_or_else(|_| EsciIdentity {
            optical_dpi: 6400,
            max_x_px: 54400,
            max_y_px: 74880,
            bed_width_mm,
            bed_height_mm,
            extended_commands: true,
            model_name: model_name.clone(),
        });

        let icc_bytes = discovered
            .icc_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok());

        let caps = ScannerCapabilities {
            id: format!("epson:{model_id}"),
            name: model_name,
            vendor: "EPSON".to_string(),
            backend: BackendKind::EpsonInterpreter,
            bed_width_mm: identity.bed_width_mm,
            bed_height_mm: identity.bed_height_mm,
            supported_dpis,
            supports_16bit: model_id != "ES0283",
            icc_profile_path: discovered.icc_path,
        };

        Ok(Self {
            caps,
            identity,
            icc_bytes,
            session,
        })
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl FlatbedScanner for EpsonInterpreterScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        self.caps.clone()
    }

    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.prescan_cancellable(dpi, &never)
    }

    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_region_cancellable(req, &never)
    }

    fn prescan_cancellable(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.prescan_with_progress(dpi, cancel, &mut |_| {})
    }

    fn prescan_with_progress(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let req = ScanRequest {
            rect_mm: crate::scanner::ScanRectMm::full_bed(
                self.caps.bed_width_mm,
                self.caps.bed_height_mm,
            ),
            dpi,
            bit_depth: crate::image_buf::BitDepth::Bits8,
            preview: true,
        };
        let mut img = self
            .session
            .scan_reflective_with_progress(&req, &self.identity, cancel, on_progress)?;
        img.icc_profile = self.icc_bytes.clone();
        Ok(img)
    }

    fn scan_region_cancellable(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.scan_region_with_progress(req, cancel, &mut |_| {})
    }

    fn scan_region_with_progress(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let mut img = self
            .session
            .scan_reflective_with_progress(req, &self.identity, cancel, on_progress)?;
        img.icc_profile = self.icc_bytes.clone();
        Ok(img)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        self.session.channel_mut().close_interpreter();
        Ok(())
    }
}

/// Placeholder for non-macOS compilation.
#[cfg(not(all(feature = "usb", target_os = "macos")))]
pub struct EpsonInterpreterScanner;

#[cfg(not(all(feature = "usb", target_os = "macos")))]
impl EpsonInterpreterScanner {
    pub fn open_model(_model_id: &str) -> Result<Self, ScanError> {
        Err(ScanError::NoScanner(
            "Direct Epson interpreter backend requires macOS with usb feature enabled".into(),
        ))
    }
}

#[cfg(not(all(feature = "usb", target_os = "macos")))]
impl FlatbedScanner for EpsonInterpreterScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        unreachable!()
    }
    fn prescan(&mut self, _dpi: u32) -> Result<ScanImage, ScanError> {
        unreachable!()
    }
    fn scan_region(&mut self, _req: &ScanRequest) -> Result<ScanImage, ScanError> {
        unreachable!()
    }
    fn close(&mut self) -> Result<(), ScanError> {
        Ok(())
    }
}
