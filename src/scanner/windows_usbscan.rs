//! Windows stock `usbscan.sys` transport for direct Epson interpreter DLLs.
//!
//! Enumerates `GUID_DEVINTERFACE_IMAGE` interfaces via SetupAPI (falling back to
//! `\\.\usbscan0`..`\\.\usbscan15`), performs overlapped bulk read/write I/O, and
//! implements the Epson `Esfw*.bin` firmware upload protocol verified against
//! Epson's `esxw2ud.dll`.

use std::ffi::c_void;
use std::path::Path;
use std::ptr;

use crate::error::ScanError;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `{6bdd1fc6-810f-11d0-bec7-08002be2092f}` — `GUID_DEVINTERFACE_IMAGE`.
const GUID_DEVINTERFACE_IMAGE: Guid = Guid {
    data1: 0x6BDD_1FC6,
    data2: 0x810F,
    data3: 0x11D0,
    data4: [0xBE, 0xC7, 0x08, 0x00, 0x2B, 0xE2, 0x09, 0x2F],
};

#[repr(C)]
struct SpDeviceInterfaceData {
    cb_size: u32,
    interface_class_guid: Guid,
    flags: u32,
    reserved: usize,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: isize,
}

#[repr(C)]
#[derive(Default)]
struct UsbScanDeviceDescriptor {
    vendor_id: u16,
    product_id: u16,
    bcd_device: u16,
    language_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UsbScanPipeInfo {
    max_packet_size: u16,
    endpoint_address: u8,
    interval: u8,
    pipe_type: u32,
}

#[repr(C)]
#[derive(Default)]
struct UsbScanPipeConfig {
    number_of_pipes: u32,
    pipes: [UsbScanPipeInfo; 8],
}

const USBSCAN_PIPE_BULK: u32 = 2;

#[allow(dead_code)]
#[repr(C)]
struct UsbScanTimeout {
    timeout_read: u32,
    timeout_write: u32,
    timeout_event: u32,
}

const INVALID_HANDLE_VALUE: isize = -1;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
/// `FILE_FLAG_OVERLAPPED | FILE_FLAG_SESSION_AWARE | FILE_ATTRIBUTE_SYSTEM`
/// (exact `CreateFileW` flags used by Epson's `esxw2ud.dll:0x18002bb89`).
const FILE_FLAG_EPSON_USBSCAN: u32 = 0x4080_0004;
const DIGCF_PRESENT: u32 = 0x0000_0002;
const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_SHARING_VIOLATION: u32 = 32;
const ERROR_IO_PENDING: u32 = 997;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;

#[allow(dead_code)]
const IOCTL_CANCEL_IO: u32 = 0x8000_2004;
const IOCTL_GET_DEVICE_DESCRIPTOR: u32 = 0x8000_2018;
#[allow(dead_code)]
const IOCTL_RESET_PIPE: u32 = 0x8000_201C;
const IOCTL_GET_PIPE_CONFIGURATION: u32 = 0x8000_2028;
#[allow(dead_code)]
const IOCTL_SET_TIMEOUT: u32 = 0x8000_202C;
#[allow(dead_code)]
const ALL_PIPE: u32 = 3;

const FW_HEADER_LEN: usize = 0x100;
const FW_CHUNK_SIZE: usize = 0xFFF0;
const ACK: u8 = 0x06;

const STI_VERSION_REAL: u32 = 0x0000_0002;
const STI_VERSION_UNICODE: u32 = 0x0100_0002;
const STI_DEVICE_CREATE_STATUS: u32 = 0x0000_0001;
const STI_MAX_INTERNAL_NAME_LENGTH: usize = 128;
const COINIT_MULTITHREADED: u32 = 0x0000_0000;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

#[repr(C)]
struct StiDeviceInformationW {
    dw_size: u32,
    device_type: u32,
    sz_device_internal_name: [u16; STI_MAX_INTERNAL_NAME_LENGTH],
    device_capabilities: u32,
    dw_hardware_configuration: u32,
    psz_vendor_description: *const u16,
    psz_device_description: *const u16,
    psz_port_name: *const u16,
    psz_prop_provider: *const u16,
    psz_local_name: *const u16,
}

#[repr(C)]
struct IStillImageW {
    lp_vtbl: *const IStillImageWVtbl,
}

#[repr(C)]
struct IStillImageWVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IStillImageW, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IStillImageW) -> u32,
    release: unsafe extern "system" fn(*mut IStillImageW) -> u32,
    initialize: unsafe extern "system" fn(*mut IStillImageW, isize, u32) -> i32,
    get_device_list:
        unsafe extern "system" fn(*mut IStillImageW, u32, u32, *mut u32, *mut *mut c_void) -> i32,
    get_device_info:
        unsafe extern "system" fn(*mut IStillImageW, *const u16, *mut *mut c_void) -> i32,
    create_device: unsafe extern "system" fn(
        *mut IStillImageW,
        *const u16,
        u32,
        *mut *mut IStiDevice,
        *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct IStiDevice {
    lp_vtbl: *const IStiDeviceVtbl,
}

#[repr(C)]
struct IStiDeviceVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IStiDevice, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IStiDevice) -> u32,
    release: unsafe extern "system" fn(*mut IStiDevice) -> u32,
    initialize: unsafe extern "system" fn(*mut IStiDevice, isize, *const u16, u32, u32) -> i32,
    get_capabilities: unsafe extern "system" fn(*mut IStiDevice, *mut c_void) -> i32,
    get_status: unsafe extern "system" fn(*mut IStiDevice, *mut c_void) -> i32,
    device_reset: unsafe extern "system" fn(*mut IStiDevice) -> i32,
    diagnostic: unsafe extern "system" fn(*mut IStiDevice, *mut c_void) -> i32,
    escape: unsafe extern "system" fn(
        *mut IStiDevice,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut u32,
    ) -> i32,
    get_last_error: unsafe extern "system" fn(*mut IStiDevice, *mut u32) -> i32,
    lock_device: unsafe extern "system" fn(*mut IStiDevice, u32) -> i32,
    unlock_device: unsafe extern "system" fn(*mut IStiDevice) -> i32,
}

type StiCreateInstanceWFn =
    unsafe extern "system" fn(isize, u32, *mut *mut IStillImageW, *mut c_void) -> i32;

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *const c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
}

#[link(name = "setupapi")]
extern "system" {
    fn SetupDiGetClassDevsW(
        class_guid: *const Guid,
        enumerator: *const u16,
        hwnd_parent: isize,
        flags: u32,
    ) -> isize;
    fn SetupDiEnumDeviceInterfaces(
        device_info_set: isize,
        device_info_data: *const c_void,
        interface_class_guid: *const Guid,
        member_index: u32,
        device_interface_data: *mut SpDeviceInterfaceData,
    ) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(
        device_info_set: isize,
        device_interface_data: *mut SpDeviceInterfaceData,
        device_interface_detail_data: *mut u8,
        device_interface_detail_data_size: u32,
        required_size: *mut u32,
        device_info_data: *mut c_void,
    ) -> i32;
    fn SetupDiDestroyDeviceInfoList(device_info_set: isize) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: isize,
    ) -> isize;
    fn CloseHandle(h_object: isize) -> i32;
    fn ReadFile(
        h_file: isize,
        lp_buffer: *mut u8,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut Overlapped,
    ) -> i32;
    fn WriteFile(
        h_file: isize,
        lp_buffer: *const u8,
        n_number_of_bytes_to_write: u32,
        lp_number_of_bytes_written: *mut u32,
        lp_overlapped: *mut Overlapped,
    ) -> i32;
    fn DeviceIoControl(
        h_device: isize,
        dw_io_control_code: u32,
        lp_in_buffer: *const c_void,
        n_in_buffer_size: u32,
        lp_out_buffer: *mut c_void,
        n_out_buffer_size: u32,
        lp_bytes_returned: *mut u32,
        lp_overlapped: *mut Overlapped,
    ) -> i32;
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> isize;
    fn WaitForSingleObject(h_handle: isize, dw_milliseconds: u32) -> u32;
    fn GetOverlappedResult(
        h_file: isize,
        lp_overlapped: *const Overlapped,
        lp_number_of_bytes_transferred: *mut u32,
        b_wait: i32,
    ) -> i32;
    fn CancelIo(h_file: isize) -> i32;
    fn GetLastError() -> u32;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *mut c_void;
    fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
}

/// RAII guard for a Win32 event handle used with overlapped I/O.
struct EventGuard(isize);

impl EventGuard {
    fn new_auto_reset() -> Result<Self, ScanError> {
        let h = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if h == 0 || h == INVALID_HANDLE_VALUE {
            return Err(ScanError::Usb(format!(
                "CreateEventW failed (win32 err {})",
                unsafe { GetLastError() }
            )));
        }
        Ok(Self(h))
    }

    fn as_overlapped(&self) -> Overlapped {
        Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: self.0,
        }
    }
}

impl Drop for EventGuard {
    fn drop(&mut self) {
        if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// RAII guard for SetupAPI `HDEVINFO`.
struct DevInfoGuard(isize);

impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && self.0 != 0 {
            unsafe {
                SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

unsafe fn wide_ptr_to_string(ptr_w: *const u16) -> String {
    if ptr_w.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 512 && unsafe { *ptr_w.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr_w, len) };
    String::from_utf16_lossy(slice)
}

enum StiAcquireOutcome {
    Locked {
        guard: StiLockGuard,
        summary: String,
    },
    Unavailable(String),
    Busy(String),
}

/// RAII guard that holds `IStiDevice::LockDevice` on a dedicated MTA thread so
/// Windows `stisvc` suspends its 1,000 ms `ESC 0x03` button-status polling while
/// we talk directly to `\\.\UsbscanN`.
struct StiLockGuard {
    unlock_tx: Option<std::sync::mpsc::SyncSender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl StiLockGuard {
    fn acquire(vendor_id: u16, product_id: u16, device_path: &str) -> StiAcquireOutcome {
        let disabled = std::env::var("INSTANT_SCAN_DISABLE_STI_LOCK")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if disabled {
            return StiAcquireOutcome::Unavailable("disabled via INSTANT_SCAN_DISABLE_STI_LOCK".into());
        }

        let (ready_tx, ready_rx) =
            std::sync::mpsc::sync_channel::<Result<String, (bool, String)>>(1);
        let (unlock_tx, unlock_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let target_path = device_path.to_string();

        let spawned = std::thread::Builder::new()
            .name("sti-device-lock".into())
            .spawn(move || unsafe {
                let hr_co = CoInitializeEx(ptr::null(), COINIT_MULTITHREADED);
                let should_uninit = hr_co >= 0;
                if hr_co < 0 && hr_co != RPC_E_CHANGED_MODE {
                    let _ = ready_tx.send(Err((
                        false,
                        format!("CoInitializeEx failed (hr=0x{:08X})", hr_co as u32),
                    )));
                    return;
                }

                struct ComGuard(bool);
                impl Drop for ComGuard {
                    fn drop(&mut self) {
                        if self.0 {
                            unsafe {
                                CoUninitialize();
                            }
                        }
                    }
                }
                let _com_guard = ComGuard(should_uninit);

                let sti_dll = to_wide_null("sti.dll");
                let h_sti = LoadLibraryW(sti_dll.as_ptr());
                if h_sti == 0 {
                    let _ = ready_tx.send(Err((
                        false,
                        format!("LoadLibraryW(sti.dll) failed (win32 err {})", GetLastError()),
                    )));
                    return;
                }
                let proc_ptr = GetProcAddress(h_sti, b"StiCreateInstanceW\0".as_ptr());
                if proc_ptr.is_null() {
                    let _ = ready_tx.send(Err((
                        false,
                        "StiCreateInstanceW not found in sti.dll".into(),
                    )));
                    return;
                }
                let sti_create: StiCreateInstanceWFn = std::mem::transmute(proc_ptr);

                let h_inst = GetModuleHandleW(ptr::null());
                let mut p_sti: *mut IStillImageW = ptr::null_mut();
                let mut hr = sti_create(h_inst, STI_VERSION_REAL, &mut p_sti, ptr::null_mut());
                if hr < 0 || p_sti.is_null() {
                    p_sti = ptr::null_mut();
                    hr = sti_create(h_inst, STI_VERSION_UNICODE, &mut p_sti, ptr::null_mut());
                }
                if hr < 0 || p_sti.is_null() {
                    let _ = ready_tx.send(Err((
                        false,
                        format!("StiCreateInstanceW failed (hr=0x{:08X})", hr as u32),
                    )));
                    return;
                }

                let mut count = 0u32;
                let mut buf_ptr: *mut c_void = ptr::null_mut();
                let hr_list = ((*(*p_sti).lp_vtbl).get_device_list)(
                    p_sti,
                    0,
                    0,
                    &mut count,
                    &mut buf_ptr,
                );
                if hr_list < 0 || buf_ptr.is_null() || count == 0 {
                    if !buf_ptr.is_null() {
                        LocalFree(buf_ptr);
                    }
                    ((*(*p_sti).lp_vtbl).release)(p_sti);
                    let _ = ready_tx.send(Err((
                        false,
                        format!(
                            "IStillImageW::GetDeviceList returned count={count} (hr=0x{:08X})",
                            hr_list as u32
                        ),
                    )));
                    return;
                }

                let entries = std::slice::from_raw_parts(
                    buf_ptr.cast::<StiDeviceInformationW>(),
                    count as usize,
                );
                let mut matched_internal: Option<(String, String)> = None;
                for info in entries {
                    let internal = wide_slice_to_string(&info.sz_device_internal_name);
                    if internal.is_empty() {
                        continue;
                    }
                    let port = wide_ptr_to_string(info.psz_port_name);
                    let is_match = if !port.is_empty() && port.eq_ignore_ascii_case(&target_path) {
                        true
                    } else if parse_vid_pid_from_path(&port) == Some((vendor_id, product_id)) {
                        true
                    } else if port.starts_with(r"\\.\") || port.starts_with(r"\\?\") {
                        query_device_descriptor(&port)
                            .map(|d| d.vendor_id == vendor_id && d.product_id == product_id)
                            .unwrap_or(false)
                    } else {
                        false
                    };
                    if is_match {
                        matched_internal = Some((internal, port));
                        break;
                    }
                }
                LocalFree(buf_ptr);

                let (internal_name, matched_port) = match matched_internal {
                    Some(pair) => pair,
                    None => {
                        ((*(*p_sti).lp_vtbl).release)(p_sti);
                        let _ = ready_tx.send(Err((
                            false,
                            format!(
                                "no STI device matched {vendor_id:04X}:{product_id:04X} ({target_path})"
                            ),
                        )));
                        return;
                    }
                };

                let internal_wide = to_wide_null(&internal_name);
                let mut p_dev: *mut IStiDevice = ptr::null_mut();
                let hr_dev = ((*(*p_sti).lp_vtbl).create_device)(
                    p_sti,
                    internal_wide.as_ptr(),
                    STI_DEVICE_CREATE_STATUS,
                    &mut p_dev,
                    ptr::null_mut(),
                );
                if hr_dev < 0 || p_dev.is_null() {
                    ((*(*p_sti).lp_vtbl).release)(p_sti);
                    let _ = ready_tx.send(Err((
                        false,
                        format!(
                            "IStillImageW::CreateDevice({internal_name}) failed (hr=0x{:08X})",
                            hr_dev as u32
                        ),
                    )));
                    return;
                }

                let mut hr_lock = ((*(*p_dev).lp_vtbl).lock_device)(p_dev, 5_000);
                if hr_lock < 0 {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    hr_lock = ((*(*p_dev).lp_vtbl).lock_device)(p_dev, 5_000);
                }
                if hr_lock < 0 {
                    ((*(*p_dev).lp_vtbl).release)(p_dev);
                    ((*(*p_sti).lp_vtbl).release)(p_sti);
                    let _ = ready_tx.send(Err((
                        true,
                        format!(
                            "scanner {internal_name} is locked by another Windows imaging app (IStiDevice::LockDevice hr=0x{:08X})",
                            hr_lock as u32
                        ),
                    )));
                    return;
                }

                if ready_tx
                    .send(Ok(format!("{internal_name} (port={matched_port})")))
                    .is_ok()
                {
                    let _ = unlock_rx.recv();
                }

                let _ = ((*(*p_dev).lp_vtbl).unlock_device)(p_dev);
                ((*(*p_dev).lp_vtbl).release)(p_dev);
                ((*(*p_sti).lp_vtbl).release)(p_sti);
            });

        let worker = match spawned {
            Ok(w) => w,
            Err(e) => {
                return StiAcquireOutcome::Unavailable(format!(
                    "failed to spawn sti-device-lock thread: {e}"
                ));
            }
        };

        match ready_rx.recv() {
            Ok(Ok(summary)) => StiAcquireOutcome::Locked {
                guard: Self {
                    unlock_tx: Some(unlock_tx),
                    worker: Some(worker),
                },
                summary,
            },
            Ok(Err((is_busy, msg))) => {
                let _ = worker.join();
                if is_busy {
                    StiAcquireOutcome::Busy(msg)
                } else {
                    StiAcquireOutcome::Unavailable(msg)
                }
            }
            Err(e) => {
                let _ = worker.join();
                StiAcquireOutcome::Unavailable(format!("sti-device-lock channel closed: {e}"))
            }
        }
    }
}

impl Drop for StiLockGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.unlock_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Discovered `usbscan.sys` device interface.
#[derive(Debug, Clone)]
pub struct UsbScanDeviceInfo {
    pub device_path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
}

/// Case-insensitively parse `vid_XXXX` and `pid_YYYY` from a Windows USB device path.
pub fn parse_vid_pid_from_path(path: &str) -> Option<(u16, u16)> {
    let lower = path.to_ascii_lowercase();
    let parse_hex_after = |tag: &str| -> Option<u16> {
        let start = lower.find(tag)? + tag.len();
        let slice = lower.get(start..start + 4)?;
        if !slice.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(slice, 16).ok()
    };
    Some((parse_hex_after("vid_")?, parse_hex_after("pid_")?))
}

fn wait_overlapped(handle: isize, ov: &Overlapped, timeout_ms: u32) -> Result<u32, ScanError> {
    let wait = unsafe { WaitForSingleObject(ov.h_event, timeout_ms) };
    if wait == WAIT_TIMEOUT {
        unsafe {
            CancelIo(handle);
        }
        let mut ignored = 0u32;
        let _ = unsafe { GetOverlappedResult(handle, ov, &mut ignored, 1) };
        return Err(ScanError::Usb(format!(
            "usbscan overlapped I/O timed out after {timeout_ms}ms"
        )));
    }
    if wait != WAIT_OBJECT_0 {
        return Err(ScanError::Usb(format!(
            "WaitForSingleObject failed (status=0x{wait:08X}, win32 err {})",
            unsafe { GetLastError() }
        )));
    }
    let mut transferred = 0u32;
    let ok = unsafe { GetOverlappedResult(handle, ov, &mut transferred, 0) };
    if ok == 0 {
        return Err(ScanError::Usb(format!(
            "GetOverlappedResult failed (win32 err {})",
            unsafe { GetLastError() }
        )));
    }
    Ok(transferred)
}

fn ioctl_overlapped(
    handle: isize,
    code: u32,
    in_buf: *const c_void,
    in_len: u32,
    out_buf: *mut c_void,
    out_len: u32,
    timeout_ms: u32,
) -> Result<u32, ScanError> {
    let event = EventGuard::new_auto_reset()?;
    let mut ov = event.as_overlapped();
    let mut bytes_returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            code,
            in_buf,
            in_len,
            out_buf,
            out_len,
            &mut bytes_returned,
            &mut ov,
        )
    };
    if ok != 0 {
        return Ok(bytes_returned);
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_IO_PENDING {
        return wait_overlapped(handle, &ov, timeout_ms);
    }
    Err(ScanError::Usb(format!(
        "DeviceIoControl(0x{code:08X}) failed (win32 err {err})"
    )))
}

fn query_device_descriptor_on_handle(handle: isize) -> Option<UsbScanDeviceDescriptor> {
    let mut desc = UsbScanDeviceDescriptor::default();
    let mut bytes_returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_GET_DEVICE_DESCRIPTOR,
            ptr::null(),
            0,
            (&mut desc as *mut UsbScanDeviceDescriptor).cast(),
            std::mem::size_of::<UsbScanDeviceDescriptor>() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };
    if ok != 0 && desc.vendor_id != 0 {
        return Some(desc);
    }
    let res = ioctl_overlapped(
        handle,
        IOCTL_GET_DEVICE_DESCRIPTOR,
        ptr::null(),
        0,
        (&mut desc as *mut UsbScanDeviceDescriptor).cast(),
        std::mem::size_of::<UsbScanDeviceDescriptor>() as u32,
        2_000,
    );
    if res.is_ok() && desc.vendor_id != 0 {
        Some(desc)
    } else {
        None
    }
}

fn query_device_descriptor(path: &str) -> Option<UsbScanDeviceDescriptor> {
    let wide = to_wide_null(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle == 0 {
        return None;
    }
    let res = query_device_descriptor_on_handle(handle);
    unsafe {
        CloseHandle(handle);
    }
    res
}

/// Enumerate present Windows `usbscan.sys` scanner interfaces.
pub fn list_usbscan_devices() -> Vec<UsbScanDeviceInfo> {
    let mut out = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    let mut seen_vid_pid = std::collections::HashSet::new();

    let h_info = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_IMAGE,
            ptr::null(),
            0,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if h_info != INVALID_HANDLE_VALUE && h_info != 0 {
        let _guard = DevInfoGuard(h_info);
        let mut index = 0u32;
        loop {
            let mut iface_data = SpDeviceInterfaceData {
                cb_size: std::mem::size_of::<SpDeviceInterfaceData>() as u32,
                interface_class_guid: GUID_DEVINTERFACE_IMAGE,
                flags: 0,
                reserved: 0,
            };
            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(
                    h_info,
                    ptr::null(),
                    &GUID_DEVINTERFACE_IMAGE,
                    index,
                    &mut iface_data,
                )
            };
            if ok == 0 {
                break;
            }
            index += 1;

            let mut required_size = 0u32;
            unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    h_info,
                    &mut iface_data,
                    ptr::null_mut(),
                    0,
                    &mut required_size,
                    ptr::null_mut(),
                );
            }
            if required_size <= 4 {
                continue;
            }
            let mut buf = vec![0u8; required_size as usize];
            let detail_cb_size: u32 = if cfg!(target_pointer_width = "64") {
                8
            } else {
                6
            };
            buf[0..4].copy_from_slice(&detail_cb_size.to_le_bytes());

            let ok2 = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    h_info,
                    &mut iface_data,
                    buf.as_mut_ptr(),
                    required_size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if ok2 == 0 {
                continue;
            }

            // `SP_DEVICE_INTERFACE_DETAIL_DATA_W.DevicePath` begins at byte offset 4 on both x86 and x64.
            let wide_bytes = &buf[4..];
            let mut units = Vec::with_capacity(wide_bytes.len() / 2);
            for chunk in wide_bytes.chunks_exact(2) {
                let code = u16::from_le_bytes([chunk[0], chunk[1]]);
                if code == 0 {
                    break;
                }
                units.push(code);
            }
            let device_path = String::from_utf16_lossy(&units);
            if device_path.is_empty() {
                continue;
            }
            let path_key = device_path.to_ascii_lowercase();
            if !seen_paths.insert(path_key) {
                continue;
            }

            let (vendor_id, product_id, bcd_device) =
                if let Some((v, p)) = parse_vid_pid_from_path(&device_path) {
                    // Avoid opening/closing the usbscan.sys handle during enumeration.
                    (v, p, 0)
                } else if let Some(d) = query_device_descriptor(&device_path) {
                    (d.vendor_id, d.product_id, d.bcd_device)
                } else {
                    continue;
                };
            seen_vid_pid.insert((vendor_id, product_id));
            out.push(UsbScanDeviceInfo {
                device_path,
                vendor_id,
                product_id,
                bcd_device,
            });
        }
    }

    // Fallback: probe legacy `\\.\usbscan0`..`\\.\usbscan15` device nodes only if SetupAPI found none.
    if out.is_empty() {
        for n in 0..16u32 {
            let path = format!(r"\\.\usbscan{n}");
            if let Some(desc) = query_device_descriptor(&path) {
                if seen_vid_pid.insert((desc.vendor_id, desc.product_id)) {
                    out.push(UsbScanDeviceInfo {
                        device_path: path,
                        vendor_id: desc.vendor_id,
                        product_id: desc.product_id,
                        bcd_device: desc.bcd_device,
                    });
                }
            }
        }
    }

    out
}

/// Strip the 256-byte (`0x100`) `"EDLA"` header from an Epson `Esfw*.bin` file (when present)
/// and populate the trailing 1-byte wrapping sum checksum expected by `ESC 0x06`.
pub fn prepare_firmware_payload(raw: &[u8]) -> Result<Vec<u8>, ScanError> {
    if raw.len() <= FW_HEADER_LEN {
        return Err(ScanError::Interpreter(format!(
            "firmware file is too small ({} bytes; expected > {FW_HEADER_LEN})",
            raw.len()
        )));
    }
    let mut body = if raw.starts_with(b"EDLA") || raw.len() > FW_HEADER_LEN {
        raw[FW_HEADER_LEN..].to_vec()
    } else {
        raw.to_vec()
    };
    if body.is_empty() {
        return Err(ScanError::Interpreter("firmware payload is empty".into()));
    }
    let sum = body[..body.len() - 1]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    let last = body.len() - 1;
    body[last] = sum;
    Ok(body)
}

fn open_usbscan_handle(path: &str) -> Result<isize, ScanError> {
    let wide = to_wide_null(path);
    let mut handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_EPSON_USBSCAN,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle == 0 {
        handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                0,
            )
        };
    }
    if handle == INVALID_HANDLE_VALUE || handle == 0 {
        let err = unsafe { GetLastError() };
        return if err == ERROR_ACCESS_DENIED || err == ERROR_SHARING_VIOLATION {
            Err(ScanError::Usb(format!(
                "CreateFileW({path}) failed (win32 err {err}) — close Epson Scan / Event Manager and try again"
            )))
        } else {
            Err(ScanError::Usb(format!(
                "CreateFileW({path}) failed (win32 err {err})"
            )))
        };
    }
    Ok(handle)
}

/// Blocking overlapped transport backed by Windows stock `usbscan.sys`.
pub struct UsbScanTransport {
    handle: isize,
    sti_lock: Option<StiLockGuard>,
    trace: bool,
    trace_file: Option<std::sync::Mutex<std::fs::File>>,
    max_read_chunk: usize,
    single_read: bool,
    started: std::time::Instant,
}

unsafe impl Send for UsbScanTransport {}
unsafe impl Sync for UsbScanTransport {}

impl UsbScanTransport {
    pub fn open(vendor_id: u16, product_id: u16) -> Result<Self, ScanError> {
        let override_path = std::env::var("INSTANT_SCAN_USB_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty());

        let device_path = if let Some(path) = override_path {
            path
        } else {
            // Resolve `\\.\Usbscan0`..`\\.\Usbscan15` first via kernel-cached descriptor IOCTL
            // (zero Bulk USB traffic), then acquire the Windows STI device lock BEFORE opening
            // our session handle so `stisvc` cannot inject 1,000 ms `ESC 0x03` status polls.
            let mut matched_path: Option<String> = None;
            for n in 0..16u32 {
                let path = format!(r"\\.\Usbscan{n}");
                if let Some(desc) = query_device_descriptor(&path) {
                    if desc.vendor_id == vendor_id && desc.product_id == product_id {
                        matched_path = Some(path);
                        break;
                    }
                }
            }

            match matched_path {
                Some(path) => path,
                None => {
                    let info = list_usbscan_devices()
                        .into_iter()
                        .find(|d| d.vendor_id == vendor_id && d.product_id == product_id)
                        .ok_or_else(|| {
                            ScanError::NoScanner(format!(
                                "usbscan device {vendor_id:04X}:{product_id:04X} not found (ensure scanner is powered on and bound to usbscan.sys)"
                            ))
                        })?;
                    info.device_path
                }
            }
        };

        let (sti_lock, sti_note) = match StiLockGuard::acquire(vendor_id, product_id, &device_path)
        {
            StiAcquireOutcome::Locked { guard, summary } => {
                (Some(guard), format!("locked {summary}"))
            }
            StiAcquireOutcome::Unavailable(reason) => (None, format!("unavailable ({reason})")),
            StiAcquireOutcome::Busy(msg) => return Err(ScanError::Usb(msg)),
        };

        let handle = open_usbscan_handle(&device_path)?;

        // Query USB pipe configuration (matches esxw2ud.dll:0x180032347, NULL overlapped first).
        // Do NOT call IOCTL_CANCEL_IO / IOCTL_RESET_PIPE or IOCTL_SET_TIMEOUT on open.
        let mut pipe_cfg = UsbScanPipeConfig::default();
        let mut bytes_returned = 0u32;
        let ok_sync = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_GET_PIPE_CONFIGURATION,
                ptr::null(),
                0,
                (&mut pipe_cfg as *mut UsbScanPipeConfig).cast(),
                std::mem::size_of::<UsbScanPipeConfig>() as u32,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };
        let pipe_ok = if ok_sync != 0 {
            true
        } else {
            ioctl_overlapped(
                handle,
                IOCTL_GET_PIPE_CONFIGURATION,
                ptr::null(),
                0,
                (&mut pipe_cfg as *mut UsbScanPipeConfig).cast(),
                std::mem::size_of::<UsbScanPipeConfig>() as u32,
                2_000,
            )
            .is_ok()
        };
        let pipe_count = if pipe_ok {
            (pipe_cfg.number_of_pipes as usize).min(pipe_cfg.pipes.len())
        } else {
            0
        };
        let in_max_packet = pipe_cfg.pipes[..pipe_count]
            .iter()
            .find(|p| p.pipe_type == USBSCAN_PIPE_BULK && (p.endpoint_address & 0x80) != 0)
            .map(|p| (p.max_packet_size as usize).max(64))
            .unwrap_or(512);

        let trace = std::env::var("INSTANT_SCAN_USB_TRACE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let trace_file = std::env::var("INSTANT_SCAN_USB_TRACE_FILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .and_then(|p| std::fs::File::create(p).ok())
            .map(std::sync::Mutex::new);
        let max_read_chunk = std::env::var("INSTANT_SCAN_USB_MAX_READ")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let single_read = std::env::var("INSTANT_SCAN_USB_SINGLE_READ")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        let transport = Self {
            handle,
            sti_lock,
            trace,
            trace_file,
            max_read_chunk,
            single_read,
            started: std::time::Instant::now(),
        };

        if transport.tracing_enabled() {
            transport.log_trace(&format!("[usbscan STI] {sti_note}"));
            transport.log_trace(&format!(
                "[usbscan OPEN] {:04X}:{:04X} pipes={pipe_count} in_max_packet={in_max_packet} max_read_chunk={max_read_chunk} single_read={single_read} {device_path}",
                vendor_id, product_id
            ));
        }

        Ok(transport)
    }

    fn tracing_enabled(&self) -> bool {
        self.trace || self.trace_file.is_some()
    }

    fn log_trace(&self, msg: &str) {
        if let Some(ref mutex) = self.trace_file {
            if let Ok(mut f) = mutex.lock() {
                use std::io::Write;
                let _ = writeln!(f, "{msg}");
                let _ = f.flush();
            }
        }
        if self.trace {
            eprintln!("{msg}");
        }
    }

    fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }

    pub fn write_all(&self, data: &[u8]) -> Result<(), ScanError> {
        if data.is_empty() {
            return Ok(());
        }
        let total = data.len();
        if self.tracing_enabled() {
            let preview: String = data
                .iter()
                .take(64)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            self.log_trace(&format!(
                "[usbscan OUT +{}ms {total}B] {preview}",
                self.elapsed_ms()
            ));
        }
        let mut offset = 0usize;
        while offset < total {
            let chunk = &data[offset..];
            let req_len = chunk.len().min(u32::MAX as usize) as u32;
            let event = EventGuard::new_auto_reset()?;
            let mut ov = event.as_overlapped();
            let mut written = 0u32;
            let ok = unsafe { WriteFile(self.handle, chunk.as_ptr(), req_len, &mut written, &mut ov) };
            let n = if ok != 0 {
                written
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    match wait_overlapped(self.handle, &ov, 300_000) {
                        Ok(n) => n,
                        Err(e) => {
                            if self.tracing_enabled() {
                                self.log_trace(&format!(
                                    "[usbscan OUT +{}ms ERR offset={offset}/{total} req={req_len}B: {e}]",
                                    self.elapsed_ms()
                                ));
                            }
                            return Err(e);
                        }
                    }
                } else {
                    let e = ScanError::Usb(format!("usbscan WriteFile failed (win32 err {err})"));
                    if self.tracing_enabled() {
                        self.log_trace(&format!(
                            "[usbscan OUT +{}ms ERR offset={offset}/{total} req={req_len}B: {e}]",
                            self.elapsed_ms()
                        ));
                    }
                    return Err(e);
                }
            };
            if n == 0 {
                let e = ScanError::Usb("usbscan WriteFile wrote 0 bytes".into());
                if self.tracing_enabled() {
                    self.log_trace(&format!(
                        "[usbscan OUT +{}ms ERR offset={offset}/{total} req={req_len}B: {e}]",
                        self.elapsed_ms()
                    ));
                }
                return Err(e);
            }
            offset += n as usize;
        }
        Ok(())
    }

    /// Read directly into `out` (matching `esxw2ud.dll:0x18001e450` — auto-reset event, no heap
    /// temp buffer, no 512B rounding). When `INSTANT_SCAN_USB_SINGLE_READ=1`, returns after the
    /// first completed `ReadFile` call; otherwise loops until `out` is completely filled.
    pub fn read_exact(&self, out: &mut [u8]) -> Result<(), ScanError> {
        if out.is_empty() {
            return Ok(());
        }
        let total = out.len();
        let mut filled = 0usize;
        while filled < total {
            let dst = &mut out[filled..];
            let rem = dst.len();
            let req_len = if self.max_read_chunk > 0 {
                rem.min(self.max_read_chunk)
            } else {
                rem
            }
            .min(u32::MAX as usize) as u32;
            let event = EventGuard::new_auto_reset()?;
            let mut ov = event.as_overlapped();
            let mut read = 0u32;
            let ok = unsafe { ReadFile(self.handle, dst.as_mut_ptr(), req_len, &mut read, &mut ov) };
            let n = if ok != 0 {
                read
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    match wait_overlapped(self.handle, &ov, 300_000) {
                        Ok(n) => n,
                        Err(e) => {
                            if self.tracing_enabled() {
                                self.log_trace(&format!(
                                    "[usbscan IN  +{}ms ERR filled={filled}/{total}B req={req_len}B: {e}]",
                                    self.elapsed_ms()
                                ));
                            }
                            return Err(e);
                        }
                    }
                } else {
                    let e = ScanError::Usb(format!("usbscan ReadFile failed (win32 err {err})"));
                    if self.tracing_enabled() {
                        self.log_trace(&format!(
                            "[usbscan IN  +{}ms ERR filled={filled}/{total}B req={req_len}B: {e}]",
                            self.elapsed_ms()
                        ));
                    }
                    return Err(e);
                }
            };
            if n == 0 {
                let e = ScanError::Usb("usbscan ReadFile returned 0 bytes".into());
                if self.tracing_enabled() {
                    self.log_trace(&format!(
                        "[usbscan IN  +{}ms ERR filled={filled}/{total}B req={req_len}B: {e}]",
                        self.elapsed_ms()
                    ));
                }
                return Err(e);
            }
            filled += n as usize;
            if self.tracing_enabled() && n < req_len {
                self.log_trace(&format!(
                    "[usbscan IN  +{}ms partial {n}/{req_len}B (filled {filled}/{total}B)]",
                    self.elapsed_ms()
                ));
            }
            if self.single_read {
                break;
            }
        }
        if self.tracing_enabled() {
            let preview: String = out[..filled.min(out.len())]
                .iter()
                .take(16)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            self.log_trace(&format!(
                "[usbscan IN  +{}ms {filled}/{total}B] {preview}",
                self.elapsed_ms()
            ));
        }
        Ok(())
    }

    /// Check scanner status (`ESC 0x03`) and upload `Esfw*.bin` when firmware is not yet loaded.
    ///
    /// Matches the exact sequence verified in `esxw2ud.dll` (`0x180035180` + `0x1800329e0`).
    pub fn ensure_firmware_loaded(&self, firmware_path: &Path) -> Result<(), ScanError> {
        let mut status = [0u8; 2];
        for attempt in 0..4 {
            self.write_all(&[0x1B, 0x03])?;
            self.read_exact(&mut status)?;
            if (status[0] & 0x10) != 0 {
                if self.tracing_enabled() {
                    self.log_trace(&format!(
                        "[usbscan FW] already loaded (status={:02X} {:02X})",
                        status[0], status[1]
                    ));
                }
                return Ok(());
            }
            // Recover from a 1-byte FIFO shift left by a previously aborted read
            // (e.g. seeing [01, 18] instead of [18, 01]).
            if (status[1] & 0x10) != 0 && attempt < 3 {
                let mut drain = [0u8; 1];
                self.read_exact(&mut drain)?;
                if self.tracing_enabled() {
                    self.log_trace(&format!(
                        "[usbscan FW] resynced 1 shifted FIFO byte ({:02X}) after status={:02X} {:02X}",
                        drain[0], status[0], status[1]
                    ));
                }
                continue;
            }
            break;
        }

        if self.tracing_enabled() {
            self.log_trace(&format!(
                "[usbscan FW] loading {} (status={:02X} {:02X})",
                firmware_path.display(),
                status[0],
                status[1]
            ));
        }

        let raw = std::fs::read(firmware_path).map_err(|e| {
            ScanError::Interpreter(format!(
                "failed to read firmware {}: {e}",
                firmware_path.display()
            ))
        })?;
        let body = prepare_firmware_payload(&raw)?;

        // 1. Start firmware download: ESC 0x06 -> expect ACK.
        self.write_all(&[0x1B, 0x06])?;
        let mut ack = [0u8; 1];
        self.read_exact(&mut ack)?;
        if ack[0] != ACK {
            return Err(ScanError::Interpreter(format!(
                "firmware download ESC 0x06 expected ACK (0x06), got 0x{:02X}",
                ack[0]
            )));
        }

        // 2. Send 4-byte LE total payload length (including trailing checksum byte).
        let len_le = (body.len() as u32).to_le_bytes();
        self.write_all(&len_le)?;

        // 3. Stream payload bytes (excluding checksum) in <= 0xFFF0-byte chunks.
        let data = &body[..body.len() - 1];
        for chunk in data.chunks(FW_CHUNK_SIZE) {
            self.write_all(chunk)?;
        }

        // 4. Send trailing 1-byte checksum -> expect ACK.
        self.write_all(&body[body.len() - 1..])?;
        self.read_exact(&mut ack)?;
        if ack[0] != ACK {
            return Err(ScanError::Interpreter(format!(
                "firmware payload expected ACK (0x06), got 0x{:02X}",
                ack[0]
            )));
        }

        // 5. Commit/start firmware: ESC 0x16 -> expect ACK.
        self.write_all(&[0x1B, 0x16])?;
        self.read_exact(&mut ack)?;
        if ack[0] != ACK {
            return Err(ScanError::Interpreter(format!(
                "firmware finalize ESC 0x16 expected ACK (0x06), got 0x{:02X}",
                ack[0]
            )));
        }

        if self.tracing_enabled() {
            self.log_trace(&format!("[usbscan FW] upload complete ({} bytes)", body.len()));
        }
        Ok(())
    }
}

impl Drop for UsbScanTransport {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && self.handle != 0 {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
        // Release the Windows STI device lock only AFTER closing `\\.\UsbscanN` so `stisvc`
        // never resumes `ESC 0x03` button polling while our handle is still open.
        drop(self.sti_lock.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vid_pid_from_windows_image_interface_path() {
        let path = r"\\?\usb#vid_04b8&pid_014a#5&2887ce2c&0&1#{6bdd1fc6-810f-11d0-bec7-08002be2092f}";
        assert_eq!(parse_vid_pid_from_path(path), Some((0x04B8, 0x014A)));
        let upper = r"\\?\USB#VID_04B8&PID_013A#0001#{6BDD1FC6-810F-11D0-BEC7-08002BE2092F}";
        assert_eq!(parse_vid_pid_from_path(upper), Some((0x04B8, 0x013A)));
        assert_eq!(parse_vid_pid_from_path(r"\\.\usbscan0"), None);
    }

    #[test]
    fn prepares_firmware_payload_strips_edla_header_and_computes_checksum() {
        let mut raw = vec![0u8; FW_HEADER_LEN];
        raw[0..4].copy_from_slice(b"EDLA");
        raw.extend_from_slice(&[0x10, 0x20, 0xF0, 0x00]); // sum mod 256 = 0x20
        let payload = prepare_firmware_payload(&raw).unwrap();
        assert_eq!(payload, vec![0x10, 0x20, 0xF0, 0x20]);
    }

    #[test]
    fn rejects_short_firmware_file() {
        assert!(prepare_firmware_payload(&[0u8; FW_HEADER_LEN]).is_err());
    }

    #[test]
    fn matches_pipe_config_abi() {
        assert_eq!(std::mem::size_of::<UsbScanPipeInfo>(), 8);
        assert_eq!(std::mem::size_of::<UsbScanPipeConfig>(), 0x44);
    }

    #[test]
    fn matches_sti_com_abi() {
        let ptr_sz = std::mem::size_of::<usize>();
        assert_eq!(
            std::mem::size_of::<StiDeviceInformationW>(),
            0x110 + 5 * ptr_sz
        );
        assert_eq!(std::mem::offset_of!(StiDeviceInformationW, sz_device_internal_name), 0x08);
        assert_eq!(std::mem::offset_of!(StiDeviceInformationW, dw_hardware_configuration), 0x10C);
        assert_eq!(std::mem::offset_of!(StiDeviceInformationW, psz_port_name), 0x110 + 2 * ptr_sz);
        assert_eq!(std::mem::offset_of!(IStillImageWVtbl, get_device_list), 4 * ptr_sz);
        assert_eq!(std::mem::offset_of!(IStillImageWVtbl, create_device), 6 * ptr_sz);
        assert_eq!(std::mem::offset_of!(IStiDeviceVtbl, lock_device), 10 * ptr_sz);
        assert_eq!(std::mem::offset_of!(IStiDeviceVtbl, unlock_device), 11 * ptr_sz);
    }

    #[test]
    fn wide_helpers_parse_utf16_strings() {
        let wide = to_wide_null(r"\\.\Usbscan0");
        assert_eq!(wide_slice_to_string(&wide), r"\\.\Usbscan0");
        assert_eq!(unsafe { wide_ptr_to_string(wide.as_ptr()) }, r"\\.\Usbscan0");
        assert_eq!(unsafe { wide_ptr_to_string(ptr::null()) }, "");
    }
}
