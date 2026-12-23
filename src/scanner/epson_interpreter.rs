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
    /// True when the scanner's optical origin (0, 0) is rotated 180° relative to the physical
    /// flatbed orientation facing the user (e.g. Epson Perfection V37 / V370 Photo).
    pub rotate_bed_180: bool,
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
        rotate_bed_180: false,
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
        rotate_bed_180: false,
    },
    EpsonModelSpec {
        model_id: "ES00DD",
        product_id: 0x014A,
        name: "EPSON Perfection V37 / V370 Photo",
        bundle_name: "Interpreter DD.bundle",
        icc_name: Some("PERV370R.ICC"),
        bed_width_mm: 215.9,
        bed_height_mm: 297.18,
        supported_dpis: &[75, 100, 150, 300, 600, 1200, 2400, 3200],
        rotate_bed_180: true,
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
        rotate_bed_180: false,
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
        rotate_bed_180: false,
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

/// Base directory to search for Epson Scan 2 `Models/ES*` bundles (macOS)
/// or Epson interpreter DLLs (Windows `System32`).
pub fn models_root_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("EPSON_INTERPRETER_DIR") {
        if !override_dir.trim().is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        return PathBuf::from(sysroot).join("System32");
    }
    #[cfg(not(target_os = "windows"))]
    {
        PathBuf::from(DEFAULT_MODELS_DIR)
    }
}

#[cfg(not(target_os = "windows"))]
#[derive(Default)]
struct ParsedHardwareInfo {
    model_name: Option<String>,
    product_id: Option<u16>,
    command_type: Option<i64>,
    protocol: Option<i64>,
    interpreter_name: Option<String>,
    reflective_icc: Option<String>,
}

#[cfg(not(target_os = "windows"))]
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

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn parse_model_plist(_plist_path: &Path) -> ParsedHardwareInfo {
    ParsedHardwareInfo::default()
}

/// Scan the Epson Scan 2 models directory for all installed `ES*` model directories
/// (including native `ESC/I-2` models that do not ship an `Interpreter *.bundle`).
#[cfg(not(target_os = "windows"))]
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

/// Metadata discovered dynamically from the Windows Image Class registry
/// (`HKLM\SYSTEM\CurrentControlSet\Control\Class\{6bdd1fc6-810f-11d0-bec7-08002be2092f}\*`).
#[cfg(target_os = "windows")]
struct WinRegistryEpsonEntry {
    model_id: String,
    friendly_name: Option<String>,
    product_id: Option<u16>,
    ext_cmd_module: Option<String>,
    ext_bin_module: Option<String>,
    icm_profile: Option<String>,
}

#[cfg(target_os = "windows")]
fn parse_vid_pid_from_device_id(hw_id: &str) -> Option<(u16, u16)> {
    let lower = hw_id.to_ascii_lowercase();
    let v_idx = lower.find("vid_")?;
    let p_idx = lower.find("pid_")?;
    let vid = u16::from_str_radix(lower.get(v_idx + 4..v_idx + 8)?, 16).ok()?;
    let pid = u16::from_str_radix(lower.get(p_idx + 4..p_idx + 8)?, 16).ok()?;
    Some((vid, pid))
}

#[cfg(target_os = "windows")]
fn discover_epson_registry_entries() -> Vec<WinRegistryEpsonEntry> {
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as isize;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const ERROR_SUCCESS: i32 = 0;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: isize,
            dw_index: u32,
            lp_name: *mut u16,
            lpcch_name: *mut u32,
            lp_reserved: *mut u32,
            lp_class: *mut u16,
            lpcch_class: *mut u32,
            lpft_last_write_time: *mut c_void,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn query_reg_string(hkey: isize, name: &str) -> Option<String> {
        let wname = to_wide(name);
        let mut rtype = 0u32;
        let mut bytes = 0u32;
        if RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            std::ptr::null_mut(),
            &mut bytes,
        ) != ERROR_SUCCESS
            || (rtype != REG_SZ && rtype != REG_EXPAND_SZ)
            || bytes < 2
            || bytes > 8192
        {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut out_bytes = (buf.len() * 2) as u32;
        if RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            buf.as_mut_ptr() as *mut u8,
            &mut out_bytes,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    let mut out = Vec::new();
    let class_path =
        to_wide(r"SYSTEM\CurrentControlSet\Control\Class\{6bdd1fc6-810f-11d0-bec7-08002be2092f}");
    let mut class_key: isize = 0;
    unsafe {
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            class_path.as_ptr(),
            0,
            KEY_READ,
            &mut class_key,
        ) != ERROR_SUCCESS
        {
            return out;
        }
        let mut idx = 0u32;
        loop {
            let mut sub_buf = [0u16; 128];
            let mut sub_len = sub_buf.len() as u32;
            let rc = RegEnumKeyExW(
                class_key,
                idx,
                sub_buf.as_mut_ptr(),
                &mut sub_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            idx += 1;
            let sub_name = String::from_utf16_lossy(&sub_buf[..sub_len as usize]);
            if !sub_name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }

            let mut dev_key: isize = 0;
            let wsub = to_wide(&sub_name);
            if RegOpenKeyExW(class_key, wsub.as_ptr(), 0, KEY_READ, &mut dev_key) != ERROR_SUCCESS
            {
                continue;
            }

            let match_id = query_reg_string(dev_key, "MatchingDeviceId");
            let friendly_name = query_reg_string(dev_key, "FriendlyName")
                .or_else(|| query_reg_string(dev_key, "DriverDesc"));
            let icm_profile = query_reg_string(dev_key, "ICMProfile");
            let pid_from_hw = match_id
                .as_deref()
                .and_then(parse_vid_pid_from_device_id)
                .filter(|(vid, _)| *vid == EPSON_VENDOR_ID)
                .map(|(_, pid)| pid);

            let mut dd_key: isize = 0;
            let wdd = to_wide("DeviceData");
            if RegOpenKeyExW(dev_key, wdd.as_ptr(), 0, KEY_READ, &mut dd_key) == ERROR_SUCCESS {
                let model_code = query_reg_string(dd_key, "ModelCode");
                let ext_cmd = query_reg_string(dd_key, "ExtCmdModule");
                let ext_bin = query_reg_string(dd_key, "ExtBinModule");
                let dd_model = query_reg_string(dd_key, "Model");
                RegCloseKey(dd_key);

                let model_id = model_code.or_else(|| {
                    ext_cmd.as_deref().and_then(|dll| {
                        let lower = dll.to_ascii_lowercase();
                        let sfx = lower.strip_prefix("esxuin")?.strip_suffix(".dll")?;
                        if sfx.is_empty() || !sfx.chars().all(|c| c.is_ascii_alphanumeric()) {
                            return None;
                        }
                        let up = sfx.to_ascii_uppercase();
                        Some(if up.len() <= 2 {
                            format!("ES00{up}")
                        } else if up.len() == 3 {
                            format!("ES0{up}")
                        } else {
                            format!("ES{up}")
                        })
                    })
                });

                if let Some(mid) = model_id {
                    if pid_from_hw.is_some() || ext_cmd.is_some() {
                        out.push(WinRegistryEpsonEntry {
                            model_id: mid.to_ascii_uppercase(),
                            friendly_name: friendly_name.or(dd_model),
                            product_id: pid_from_hw,
                            ext_cmd_module: ext_cmd,
                            ext_bin_module: ext_bin,
                            icm_profile,
                        });
                    }
                }
            }
            RegCloseKey(dev_key);
        }
        RegCloseKey(class_key);
    }
    out
}

/// Windows discovery of Epson Scan interpreter DLLs (`esxuin*.dll`), firmware (`esfw*.bin`),
/// and reflective ICC profiles. Combines dynamic Windows Image Class registry inspection
/// (for arbitrary installed Epson flatbed models) with `KNOWN_EPSON_MODELS` metadata and
/// `modusd.cab` extraction fallback into `%LOCALAPPDATA%\instant-scan\interpreters\<model_id>`.
#[cfg(target_os = "windows")]
pub fn discover_installed_epson_models() -> Vec<InstalledEpsonModel> {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let sys32 = PathBuf::from(&sysroot).join("System32");
    let color_dir = sys32.join("spool").join("drivers").join("color");
    let pf_x86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());
    let local_app_data = std::env::var("LOCALAPPDATA").ok().map(PathBuf::from);
    let override_dir = std::env::var("EPSON_INTERPRETER_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let reg_entries = discover_epson_registry_entries();
    let mut candidate_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for spec in KNOWN_EPSON_MODELS {
        candidate_ids.insert(spec.model_id.to_string());
    }
    for r in &reg_entries {
        candidate_ids.insert(r.model_id.clone());
    }

    let mut found = Vec::new();
    for model_id in candidate_ids {
        let spec = KNOWN_EPSON_MODELS.iter().find(|s| s.model_id == model_id);
        let reg = reg_entries.iter().find(|r| r.model_id == model_id);

        let model_lower = model_id.to_ascii_lowercase();
        let suffix = model_id.trim_start_matches("ES").trim_start_matches('0');
        let dll_name = reg
            .and_then(|r| r.ext_cmd_module.clone())
            .unwrap_or_else(|| format!("Esxuin{suffix}.dll"));
        let fw_name = reg
            .and_then(|r| r.ext_bin_module.clone())
            .unwrap_or_else(|| format!("Esfw{suffix}.bin"));

        let cache_dir = local_app_data
            .as_ref()
            .map(|p| p.join("instant-scan").join("interpreters").join(&model_id));

        let mut search_dirs: Vec<PathBuf> = Vec::new();
        if let Some(ref d) = override_dir {
            search_dirs.push(d.clone());
        }
        search_dirs.push(sys32.clone());
        if let Some(ref d) = cache_dir {
            search_dirs.push(d.clone());
        }

        let find_in_search_dirs = |target: &str| -> Option<PathBuf> {
            search_dirs.iter().find_map(|d| find_file_ci(d, target))
        };

        let mut dll_path = find_in_search_dirs(&dll_name);
        let mut fw_path = find_in_search_dirs(&fw_name);

        let cab_path = PathBuf::from(&pf_x86)
            .join("epson")
            .join("escndv")
            .join(&model_lower)
            .join("modusd.cab");
        let twain_dir = PathBuf::from(&sysroot)
            .join("twain_32")
            .join("escndv")
            .join(&model_lower);

        if (dll_path.is_none() || fw_path.is_none()) && cab_path.is_file() {
            if let Some(ref dest) = cache_dir {
                let _ = std::fs::create_dir_all(dest);
                if dll_path.is_none() {
                    if let Some(extracted) = extract_from_cab(&cab_path, &dll_name, dest) {
                        dll_path = Some(extracted);
                    }
                }
                if fw_path.is_none() {
                    if let Some(extracted) = extract_from_cab(&cab_path, &fw_name, dest) {
                        fw_path = Some(extracted);
                    }
                }
            }
        }

        let icc_name = reg
            .and_then(|r| r.icm_profile.as_deref())
            .or_else(|| spec.and_then(|s| s.icc_name));
        let icc_path = icc_name.and_then(|icc| {
            find_file_ci(&color_dir, icc)
                .or_else(|| dll_path.as_ref().and_then(|p| p.parent()).and_then(|d| find_file_ci(d, icc)))
        });

        let name = spec
            .map(|s| s.name.to_string())
            .or_else(|| reg.and_then(|r| r.friendly_name.clone()))
            .unwrap_or_else(|| format!("EPSON {model_id}"));
        let product_id = reg
            .and_then(|r| r.product_id)
            .or_else(|| spec.map(|s| s.product_id));

        if dll_path.is_some() || cab_path.is_file() || twain_dir.is_dir() {
            found.push(InstalledEpsonModel {
                model_id,
                name,
                product_id,
                command_type: None,
                protocol: None,
                interpreter_name: Some(dll_name),
                bundle_path: dll_path,
                firmware_path: fw_path,
                icc_path,
                plist_path: None,
            });
        }
    }
    found.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    found
}

#[cfg(target_os = "windows")]
fn find_file_ci(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(target_name))
                .unwrap_or(false)
        {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn extract_from_cab(cab_path: &Path, file_name: &str, dest_dir: &Path) -> Option<PathBuf> {
    let status = std::process::Command::new("expand")
        .arg(cab_path)
        .arg(format!("-F:{file_name}"))
        .arg(dest_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    find_file_ci(dest_dir, file_name)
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

#[cfg(not(target_os = "windows"))]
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

#[cfg(not(target_os = "windows"))]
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
#[cfg(target_os = "windows")]
pub fn list_connected_epson_usb() -> Result<Vec<ConnectedEpsonDevice>, ScanError> {
    let installed = discover_installed_epson_models();
    let lookup_model = |pid: u16| -> (Option<String>, String) {
        if let Some(spec) = KNOWN_EPSON_MODELS.iter().find(|s| s.product_id == pid) {
            return (Some(spec.model_id.to_string()), spec.name.to_string());
        }
        if let Some(m) = installed.iter().find(|m| m.product_id == Some(pid)) {
            return (Some(m.model_id.clone()), m.name.clone());
        }
        (None, format!("EPSON USB {:04X}:{:04X}", EPSON_VENDOR_ID, pid))
    };

    let mut out = Vec::new();
    let mut seen_pids = std::collections::HashSet::new();

    for d in crate::scanner::windows_usbscan::list_usbscan_devices() {
        if d.vendor_id == EPSON_VENDOR_ID && seen_pids.insert(d.product_id) {
            let (model_id, product_name) = lookup_model(d.product_id);
            out.push(ConnectedEpsonDevice {
                vendor_id: d.vendor_id,
                product_id: d.product_id,
                product_name,
                serial: None,
                model_id,
            });
        }
    }

    #[cfg(feature = "usb")]
    {
        use nusb::MaybeFuture;
        if let Ok(iter) = nusb::list_devices().wait() {
            for info in iter {
                if info.vendor_id() == EPSON_VENDOR_ID {
                    let pid = info.product_id();
                    if seen_pids.insert(pid) {
                        let (model_id, fallback_name) = lookup_model(pid);
                        let product_name = info
                            .product_string()
                            .map(|s| s.to_string())
                            .unwrap_or(fallback_name);
                        out.push(ConnectedEpsonDevice {
                            vendor_id: EPSON_VENDOR_ID,
                            product_id: pid,
                            product_name,
                            serial: info.serial_number().map(|s| s.to_string()),
                            model_id,
                        });
                    }
                }
            }
        }
    }

    Ok(out)
}

/// List connected USB devices with Epson VID `0x04B8`.
#[cfg(all(feature = "usb", not(target_os = "windows")))]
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

#[cfg(all(not(feature = "usb"), not(target_os = "windows")))]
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

/// Verified Win64 ABI for Epson `Esxuin*.dll` (e.g. `EsxuinDD.dll` for V370 Photo).
///
/// Verified from `EsxuinDD.dll` and `esxw2ud.dll` disassembly:
/// - `INTInit(read_fn, write_fn) -> i32` (2 args, NO `ctx` pointer; non-zero = success)
/// - `read_fn(buf, len) -> i32` (non-zero = success)
/// - `write_fn(buf, len) -> i32` (non-zero = success)
/// - `INTRead(buf, len) -> i32` (non-zero = success)
/// - `INTWrite(buf, len) -> i32` (non-zero = success)
/// - `INTClose()` (void)
/// - `INTGetInterpreterError() -> i32` (optional)
#[cfg(target_os = "windows")]
pub type WinUsbReadFn = unsafe extern "system" fn(buf: *mut u8, len: u32) -> i32;
#[cfg(target_os = "windows")]
pub type WinUsbWriteFn = unsafe extern "system" fn(buf: *const u8, len: u32) -> i32;
#[cfg(target_os = "windows")]
pub type WinIntInitFn =
    unsafe extern "system" fn(read_fn: WinUsbReadFn, write_fn: WinUsbWriteFn) -> i32;
#[cfg(target_os = "windows")]
pub type WinIntCloseFn = unsafe extern "system" fn();
#[cfg(target_os = "windows")]
pub type WinIntReadFn = unsafe extern "system" fn(buf: *mut u8, len: u32) -> i32;
#[cfg(target_os = "windows")]
pub type WinIntWriteFn = unsafe extern "system" fn(buf: *const u8, len: u32) -> i32;
#[cfg(target_os = "windows")]
pub type WinIntGetInterpreterErrorFn = unsafe extern "system" fn() -> i32;

/// Loaded native Windows `Esxuin*.dll` interpreter module via `LoadLibraryW`.
#[cfg(target_os = "windows")]
pub struct InterpreterBundle {
    module: isize,
    pub path: PathBuf,
    pub int_init: WinIntInitFn,
    pub int_close: WinIntCloseFn,
    pub int_read: WinIntReadFn,
    pub int_write: WinIntWriteFn,
    pub int_get_interpreter_error: Option<WinIntGetInterpreterErrorFn>,
}

#[cfg(target_os = "windows")]
unsafe impl Send for InterpreterBundle {}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *mut c_void;
    fn FreeLibrary(h_lib_module: isize) -> i32;
    fn GetLastError() -> u32;
}

#[cfg(target_os = "windows")]
impl InterpreterBundle {
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        use std::os::windows::ffi::OsStrExt;

        if !path.is_file() {
            return Err(ScanError::Interpreter(format!(
                "interpreter DLL does not exist: {}",
                path.display()
            )));
        }

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            if module == 0 {
                return Err(ScanError::Interpreter(format!(
                    "LoadLibraryW failed for {} (win32 err {})",
                    path.display(),
                    GetLastError()
                )));
            }

            let resolve = |sym: &[u8]| -> Result<*mut c_void, ScanError> {
                let ptr = GetProcAddress(module, sym.as_ptr());
                if ptr.is_null() {
                    let name = std::str::from_utf8(&sym[..sym.len() - 1]).unwrap_or("?");
                    return Err(ScanError::Interpreter(format!(
                        "symbol not found in {}: {name}",
                        path.display()
                    )));
                }
                Ok(ptr)
            };

            let int_init = match resolve(b"INTInit\0") {
                Ok(p) => std::mem::transmute::<*mut c_void, WinIntInitFn>(p),
                Err(e) => {
                    FreeLibrary(module);
                    return Err(e);
                }
            };
            let int_close = match resolve(b"INTClose\0") {
                Ok(p) => std::mem::transmute::<*mut c_void, WinIntCloseFn>(p),
                Err(e) => {
                    FreeLibrary(module);
                    return Err(e);
                }
            };
            let int_read = match resolve(b"INTRead\0") {
                Ok(p) => std::mem::transmute::<*mut c_void, WinIntReadFn>(p),
                Err(e) => {
                    FreeLibrary(module);
                    return Err(e);
                }
            };
            let int_write = match resolve(b"INTWrite\0") {
                Ok(p) => std::mem::transmute::<*mut c_void, WinIntWriteFn>(p),
                Err(e) => {
                    FreeLibrary(module);
                    return Err(e);
                }
            };
            let err_ptr = GetProcAddress(module, b"INTGetInterpreterError\0".as_ptr());
            let int_get_interpreter_error = if err_ptr.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, WinIntGetInterpreterErrorFn>(err_ptr))
            };

            Ok(Self {
                module,
                path: path.to_path_buf(),
                int_init,
                int_close,
                int_read,
                int_write,
                int_get_interpreter_error,
            })
        }
    }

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

#[cfg(target_os = "windows")]
impl Drop for InterpreterBundle {
    fn drop(&mut self) {
        if self.module != 0 {
            unsafe {
                FreeLibrary(self.module);
            }
            self.module = 0;
        }
    }
}

/// Active `UsbScanTransport` handle used by `Esxuin*.dll` 2-arg callbacks (safe for concurrent
/// calls from `EsxuinDD.dll`'s streaming worker thread because `UsbScanTransport` is `Sync`).
#[cfg(target_os = "windows")]
static ACTIVE_USBSCAN_TRANSPORT: std::sync::Mutex<
    Option<std::sync::Arc<crate::scanner::windows_usbscan::UsbScanTransport>>,
> = std::sync::Mutex::new(None);

#[cfg(target_os = "windows")]
unsafe extern "system" fn win_usb_read_cb(buf: *mut u8, len: u32) -> i32 {
    if buf.is_null() {
        return 0;
    }
    let transport = match ACTIVE_USBSCAN_TRANSPORT.lock() {
        Ok(g) => g.clone(),
        Err(_) => return 0,
    };
    let Some(transport) = transport else {
        return 0;
    };
    let slice = std::slice::from_raw_parts_mut(buf, len as usize);
    if transport.read_exact(slice).is_ok() {
        1
    } else {
        0
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn win_usb_write_cb(buf: *const u8, len: u32) -> i32 {
    if buf.is_null() {
        return 0;
    }
    let transport = match ACTIVE_USBSCAN_TRANSPORT.lock() {
        Ok(g) => g.clone(),
        Err(_) => return 0,
    };
    let Some(transport) = transport else {
        return 0;
    };
    let slice = std::slice::from_raw_parts(buf, len as usize);
    if transport.write_all(slice).is_ok() {
        1
    } else {
        0
    }
}

/// `EsciChannel` adapter forwarding `INTWrite` / `INTRead` through a loaded Windows `Esxuin*.dll`
/// backed by stock `usbscan.sys`.
#[cfg(target_os = "windows")]
pub struct InterpreterChannel {
    bundle: InterpreterBundle,
    _transport: std::sync::Arc<crate::scanner::windows_usbscan::UsbScanTransport>,
    _guard: InterpreterGuard,
    scratch: Vec<u8>,
    closed: bool,
}

#[cfg(target_os = "windows")]
impl InterpreterChannel {
    pub fn open(
        dll_path: &Path,
        firmware_path: Option<&Path>,
        vendor_id: u16,
        product_id: u16,
    ) -> Result<Self, ScanError> {
        let guard = InterpreterGuard::acquire()?;
        let bundle = InterpreterBundle::load(dll_path)?;
        let transport = std::sync::Arc::new(crate::scanner::windows_usbscan::UsbScanTransport::open(
            vendor_id, product_id,
        )?);
        if let Some(fw) = firmware_path {
            transport.ensure_firmware_loaded(fw)?;
        }
        if let Ok(mut slot) = ACTIVE_USBSCAN_TRANSPORT.lock() {
            *slot = Some(std::sync::Arc::clone(&transport));
        }
        let ok = unsafe { (bundle.int_init)(win_usb_read_cb, win_usb_write_cb) };
        if ok == 0 {
            let int_err = bundle
                .int_get_interpreter_error
                .map(|f| unsafe { f() })
                .unwrap_or(0);
            if let Ok(mut slot) = ACTIVE_USBSCAN_TRANSPORT.lock() {
                *slot = None;
            }
            return Err(ScanError::Interpreter(format!(
                "INTInit failed (int_err={int_err})"
            )));
        }
        Ok(Self {
            bundle,
            _transport: transport,
            _guard: guard,
            scratch: Vec::with_capacity(65_536 + 64),
            closed: false,
        })
    }

    pub fn close_interpreter(&mut self) {
        if !self.closed {
            unsafe { (self.bundle.int_close)() };
            if let Ok(mut slot) = ACTIVE_USBSCAN_TRANSPORT.lock() {
                *slot = None;
            }
            self.closed = true;
        }
    }
}

#[cfg(target_os = "windows")]
impl EsciChannel for InterpreterChannel {
    fn write(&mut self, data: &[u8]) -> Result<(), ScanError> {
        if self.closed {
            return Err(ScanError::Interpreter("interpreter already closed".into()));
        }
        let ok = unsafe { (self.bundle.int_write)(data.as_ptr(), data.len() as u32) };
        if ok == 0 {
            let int_err = self
                .bundle
                .int_get_interpreter_error
                .map(|f| unsafe { f() })
                .unwrap_or(0);
            return Err(ScanError::Interpreter(format!(
                "INTWrite failed ({} bytes, int_err={int_err})",
                data.len()
            )));
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), ScanError> {
        if self.closed {
            return Err(ScanError::Interpreter("interpreter already closed".into()));
        }
        // Guard against EsxuinDD.dll writing a NUL byte at `buf[len]` (1 byte past the buffer)
        // or writing a full 64 KiB block on a shorter final block.
        let needed = buf.len().max(65_536) + 64;
        if self.scratch.len() < needed {
            self.scratch.resize(needed, 0);
        }
        let ok = unsafe { (self.bundle.int_read)(self.scratch.as_mut_ptr(), buf.len() as u32) };
        if ok == 0 {
            let int_err = self
                .bundle
                .int_get_interpreter_error
                .map(|f| unsafe { f() })
                .unwrap_or(0);
            return Err(ScanError::Interpreter(format!(
                "INTRead failed ({} bytes, int_err={int_err})",
                buf.len()
            )));
        }
        buf.copy_from_slice(&self.scratch[..buf.len()]);
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for InterpreterChannel {
    fn drop(&mut self) {
        self.close_interpreter();
    }
}

/// Non-macOS / non-Windows stub so the crate compiles cross-platform.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub struct InterpreterBundle {
    pub path: PathBuf,
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl InterpreterBundle {
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        Err(ScanError::Interpreter(format!(
            "Epson interpreter loader unavailable on this platform: {}",
            path.display()
        )))
    }

    pub fn probe(path: &Path) -> BundleProbeResult {
        BundleProbeResult {
            bundle_path: path.to_path_buf(),
            loaded: false,
            symbols_ok: false,
            missing_symbols: vec!["Epson interpreter loader unavailable".into()],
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
    scratch: Vec<u8>,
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
            scratch: Vec::new(),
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
        // Guard against Epson Interpreter bundles (e.g. Interpreter DD / 282) writing a
        // trailing NUL byte at `buf[len]` or a full 64 KiB block on a shorter final block.
        let needed = buf.len().max(65_536) + 64;
        if self.scratch.len() < needed {
            self.scratch.resize(needed, 0);
        }
        let ok = unsafe { (self.bundle.int_read)(self.scratch.as_mut_ptr(), buf.len() as u32) };
        if ok == 0 {
            let usb_err = unsafe { (self.bundle.int_get_usb_error)() };
            let int_err = unsafe { (self.bundle.int_get_interpreter_error)() };
            return Err(ScanError::Interpreter(format!(
                "INTRead failed ({} bytes, usb_err={usb_err}, int_err={int_err})",
                buf.len()
            )));
        }
        buf.copy_from_slice(&self.scratch[..buf.len()]);
        Ok(())
    }
}

#[cfg(all(feature = "usb", target_os = "macos"))]
impl Drop for InterpreterChannel {
    fn drop(&mut self) {
        self.close_interpreter();
    }
}

/// Transform a scan rectangle by 180° inside a flatbed of size `(bed_w, bed_h)`.
pub(crate) fn rotate_rect_180_mm(
    rect: crate::scanner::ScanRectMm,
    bed_w: f64,
    bed_h: f64,
) -> crate::scanner::ScanRectMm {
    let x1 = (rect.x_mm + rect.width_mm).clamp(0.0, bed_w);
    let y1 = (rect.y_mm + rect.height_mm).clamp(0.0, bed_h);
    let x0 = (bed_w - x1).clamp(0.0, bed_w);
    let y0 = (bed_h - y1).clamp(0.0, bed_h);
    crate::scanner::ScanRectMm {
        x_mm: x0,
        y_mm: y0,
        width_mm: rect.width_mm.min(bed_w - x0).max(0.0),
        height_mm: rect.height_mm.min(bed_h - y0).max(0.0),
    }
}

/// Rotate a scanned strip image 180° in-place and update `origin_mm` to the exact rotated
/// coordinate frame on a flatbed of size `(bed_w, bed_h)`.
pub(crate) fn rotate_scan_image_180_in_bed(img: &mut ScanImage, bed_w: f64, bed_h: f64) {
    let hw_x1 = img.origin_mm.0 + img.width_mm();
    let hw_y1 = img.origin_mm.1 + img.height_mm();
    img.rotate_180_in_place();
    img.origin_mm = ((bed_w - hw_x1).max(0.0), (bed_h - hw_y1).max(0.0));
}

/// Native direct Epson flatbed scanner backed by `Interpreter *.bundle` (macOS)
/// or `Esxuin*.dll` over `usbscan.sys` (Windows) + `EsciSession`.
#[cfg(any(all(feature = "usb", target_os = "macos"), target_os = "windows"))]
pub struct EpsonInterpreterScanner {
    caps: ScannerCapabilities,
    identity: EsciIdentity,
    icc_bytes: Option<Vec<u8>>,
    rotate_bed_180: bool,
    session: EsciSession<InterpreterChannel>,
}

#[cfg(any(all(feature = "usb", target_os = "macos"), target_os = "windows"))]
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
                    .unwrap_or("Interpreter *.bundle / Esxuin*.dll");
                ScanError::NoScanner(format!(
                    "interpreter module for {model_id} ({hint}) not found under {}",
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

        #[cfg(target_os = "macos")]
        let channel =
            InterpreterChannel::open(&discovered.bundle_path, EPSON_VENDOR_ID, product_id)?;
        #[cfg(target_os = "windows")]
        let channel = InterpreterChannel::open(
            &discovered.bundle_path,
            discovered.firmware_path.as_deref(),
            EPSON_VENDOR_ID,
            product_id,
        )?;
        let mut session = EsciSession::new(channel);
        session.reset()?;
        let identity = session.identify().unwrap_or_else(|_| EsciIdentity {
            optical_dpi: 4800,
            max_x_px: 40800,
            max_y_px: 56160,
            bed_width_mm,
            bed_height_mm,
            extended_commands: true,
            model_name: model_name.clone(),
        });

        let icc_bytes = discovered
            .icc_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok());

        let default_rotate_180 = spec.map(|s| s.rotate_bed_180).unwrap_or(false);
        let rotate_bed_180 = match std::env::var("INSTANT_SCAN_ROTATE_BED_180") {
            Ok(v) if v.trim() == "1" || v.trim().eq_ignore_ascii_case("true") => true,
            Ok(v) if v.trim() == "0" || v.trim().eq_ignore_ascii_case("false") => false,
            _ => default_rotate_180,
        };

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
            bed_rotated_180: rotate_bed_180,
        };

        Ok(Self {
            caps,
            identity,
            icc_bytes,
            rotate_bed_180,
            session,
        })
    }
}

#[cfg(any(all(feature = "usb", target_os = "macos"), target_os = "windows"))]
impl FlatbedScanner for EpsonInterpreterScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        self.caps.clone()
    }

    fn bed_rotated_180(&self) -> bool {
        self.rotate_bed_180
    }

    fn set_bed_rotated_180(&mut self, rotated: bool) {
        self.rotate_bed_180 = rotated;
        self.caps.bed_rotated_180 = rotated;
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
        if self.rotate_bed_180 {
            rotate_scan_image_180_in_bed(&mut img, self.caps.bed_width_mm, self.caps.bed_height_mm);
        }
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
        let hw_req = if self.rotate_bed_180 {
            let clamped = req
                .rect_mm
                .clamp_to_bed(self.caps.bed_width_mm, self.caps.bed_height_mm)?;
            ScanRequest {
                rect_mm: rotate_rect_180_mm(
                    clamped,
                    self.caps.bed_width_mm,
                    self.caps.bed_height_mm,
                ),
                dpi: req.dpi,
                bit_depth: req.bit_depth,
                preview: req.preview,
            }
        } else {
            req.clone()
        };
        let mut img = self
            .session
            .scan_reflective_with_progress(&hw_req, &self.identity, cancel, on_progress)?;
        if self.rotate_bed_180 {
            rotate_scan_image_180_in_bed(&mut img, self.caps.bed_width_mm, self.caps.bed_height_mm);
        }
        img.icc_profile = self.icc_bytes.clone();
        Ok(img)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        self.session.channel_mut().close_interpreter();
        Ok(())
    }
}

/// Placeholder for unsupported platform compilation.
#[cfg(not(any(all(feature = "usb", target_os = "macos"), target_os = "windows")))]
pub struct EpsonInterpreterScanner;

#[cfg(not(any(all(feature = "usb", target_os = "macos"), target_os = "windows")))]
impl EpsonInterpreterScanner {
    pub fn open_model(_model_id: &str) -> Result<Self, ScanError> {
        Err(ScanError::NoScanner(
            "Direct Epson interpreter backend requires macOS (with usb feature) or Windows".into(),
        ))
    }
}

#[cfg(not(any(all(feature = "usb", target_os = "macos"), target_os = "windows")))]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::ScanRectMm;

    #[test]
    fn rotate_180_bed_transforms_subregion_and_pixels_bijectively() {
        let bed_w = 215.9;
        let bed_h = 297.18;
        let dpi = 100.0;
        let ppm = dpi / crate::image_buf::MM_PER_INCH;

        // Requested strip in user-facing bed coordinates.
        let user_rect = ScanRectMm {
            x_mm: 20.0,
            y_mm: 35.0,
            width_mm: 80.0,
            height_mm: 100.0,
        };
        let hw_rect = rotate_rect_180_mm(user_rect, bed_w, bed_h);
        assert!((hw_rect.x_mm - (bed_w - 100.0)).abs() < 1e-6);
        assert!((hw_rect.y_mm - (bed_h - 135.0)).abs() < 1e-6);

        // Simulate hardware quantization of origin & pixel dimensions.
        let x_px = (hw_rect.x_mm * ppm).round() as u32;
        let y_px = (hw_rect.y_mm * ppm).round() as u32;
        let w_px = (hw_rect.width_mm * ppm).round() as u32;
        let h_px = (hw_rect.height_mm * ppm).round() as u32;
        let hw_origin = (x_px as f64 / ppm, y_px as f64 / ppm);

        // Encode a unique marker pixel at a known user-space coordinate (ux, uy).
        let target_ux = 42.5;
        let target_uy = 77.2;
        let target_hx = bed_w - target_ux;
        let target_hy = bed_h - target_uy;

        let mut data = vec![10u8; (w_px * h_px * 3) as usize];
        let hpx = ((target_hx - hw_origin.0) * ppm).floor() as u32;
        let hpy = ((target_hy - hw_origin.1) * ppm).floor() as u32;
        let idx = ((hpy * w_px + hpx) * 3) as usize;
        data[idx] = 240;
        data[idx + 1] = 120;
        data[idx + 2] = 60;

        let mut img = ScanImage::new_rgb8(w_px, h_px, dpi, hw_origin, data);
        rotate_scan_image_180_in_bed(&mut img, bed_w, bed_h);

        // Verify the marker pixel now appears at exact user coordinate (target_ux, target_uy).
        let (upx, upy) = img.mm_to_px(target_ux, target_uy);
        let p = img.pixel_rgb_f32(upx.floor() as i32, upy.floor() as i32);
        assert_eq!(p, [240.0, 120.0, 60.0]);
    }
}
