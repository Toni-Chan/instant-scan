//! Universal Windows flatbed scanner backend via Windows Image Acquisition 2.0 (WIA 2.0).
//!
//! Works with any flatbed scanner that has a standard Windows driver installed
//! (Canon, HP, Epson, Brother, Plustek, etc.) using Win32 COM (`IWiaDevMgr2`,
//! `IWiaItem2`, `IWiaPropertyStorage`, `IWiaTransfer`) with zero external crates.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;

use crate::error::ScanError;
use crate::image_buf::{BitDepth, ScanImage, MM_PER_INCH};
use crate::scanner::{
    BackendKind, FlatbedScanner, ScanRectMm, ScanRequest, ScannerCapabilities, ScannerDescriptor,
};

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSCTX_LOCAL_SERVER: u32 = 0x4;
const COINIT_MULTITHREADED: u32 = 0x0;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_POINTER: i32 = 0x8000_4003u32 as i32;

const WIA_DEVINFO_ENUM_DEFAULT: i32 = 0x0000_0000;
const STI_DEVICE_TYPE_SCANNER: u32 = 1;

#[inline]
fn is_wia_scanner_device_type(dev_type: u32) -> bool {
    // From Windows SDK sti.h: #define GET_STIDEVICE_TYPE(dwDevType) HIWORD(dwDevType)
    ((dev_type >> 16) & 0xFFFF) == STI_DEVICE_TYPE_SCANNER
}

const PRSPEC_PROPID: u32 = 1;
const VT_EMPTY: u16 = 0;
const VT_I2: u16 = 2;
const VT_I4: u16 = 3;
const VT_BSTR: u16 = 8;
const VT_UI2: u16 = 18;
const VT_UI4: u16 = 19;
const VT_LPWSTR: u16 = 31;
const VT_CLSID: u16 = 72;
const VT_VECTOR: u16 = 0x1000;

const WIA_PROP_RANGE: u32 = 0x10;
const WIA_PROP_LIST: u32 = 0x20;

// Device Information Properties (WIA_DIP_*)
const WIA_DIP_DEV_ID: u32 = 2;
const WIA_DIP_VEND_DESC: u32 = 3;
const WIA_DIP_DEV_TYPE: u32 = 5;
const WIA_DIP_PORT_NAME: u32 = 6;
const WIA_DIP_DEV_NAME: u32 = 7;

// Scanner Device Properties (WIA_DPS_*, WIA_DPS_FIRST = 3074)
const WIA_DPS_HORIZONTAL_BED_SIZE: u32 = 3074;
const WIA_DPS_VERTICAL_BED_SIZE: u32 = 3075;
const WIA_DPS_DOCUMENT_HANDLING_SELECT: u32 = 3088;
const WIA_DPS_OPTICAL_XRES: u32 = 3090;
const WIA_DPS_PREVIEW: u32 = 3100;
const WIA_FINAL_SCAN: i32 = 0;
const WIA_PREVIEW_SCAN: i32 = 1;
const WIA_FLATBED: i32 = 0x002;

// Common Item Properties (WIA_IPA_*, WIA_IPA_FIRST = 4098)
const WIA_IPA_ITEM_NAME: u32 = 4098;
const WIA_IPA_DATATYPE: u32 = 4103;
const WIA_IPA_DEPTH: u32 = 4104;
const WIA_IPA_FORMAT: u32 = 4106;
const WIA_IPA_TYMED: u32 = 4108;
const WIA_IPA_ICM_PROFILE_NAME: u32 = 4120;

const WIA_DATA_COLOR: i32 = 3;
const TYMED_FILE: i32 = 2;

// Scanner Item Properties (WIA_IPS_*, WIA_IPS_FIRST = 6146)
const WIA_IPS_CUR_INTENT: u32 = 6146;
const WIA_IPS_XRES: u32 = 6147;
const WIA_IPS_YRES: u32 = 6148;
const WIA_IPS_XPOS: u32 = 6149;
const WIA_IPS_YPOS: u32 = 6150;
const WIA_IPS_XEXTENT: u32 = 6151;
const WIA_IPS_YEXTENT: u32 = 6152;
const WIA_IPS_MAX_HORIZONTAL_SIZE: u32 = 6165;
const WIA_IPS_MAX_VERTICAL_SIZE: u32 = 6166;
const WIA_INTENT_IMAGE_TYPE_COLOR: i32 = 0x0000_0001;

// Transfer messages
const WIA_TRANSFER_MSG_STATUS: i32 = 1;

// GUIDs from Windows SDK wia_lh.h / wiadef.h
const IID_IUNKNOWN: Guid = Guid {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const CLSID_WIA_DEV_MGR2: Guid = Guid {
    data1: 0xB6C2_92BC,
    data2: 0x7C88,
    data3: 0x41EE,
    data4: [0x8B, 0x54, 0x8E, 0xC9, 0x26, 0x17, 0xE5, 0x99],
};
const IID_IWIA_DEV_MGR2: Guid = Guid {
    data1: 0x79C0_7CF1,
    data2: 0xCBDD,
    data3: 0x41EE,
    data4: [0x8E, 0xC3, 0xF0, 0x00, 0x80, 0xCA, 0xDA, 0x7A],
};
const IID_IWIA_PROPERTY_STORAGE: Guid = Guid {
    data1: 0x98B5_E8A0,
    data2: 0x29CC,
    data3: 0x491A,
    data4: [0xAA, 0xC0, 0xE6, 0xDB, 0x4F, 0xDC, 0xCE, 0xB6],
};
const IID_IWIA_TRANSFER: Guid = Guid {
    data1: 0xC39D_6942,
    data2: 0x2F4E,
    data3: 0x4D04,
    data4: [0x92, 0xFE, 0x4E, 0xF4, 0xD3, 0xA1, 0xDE, 0x5A],
};
const IID_IWIA_TRANSFER_CALLBACK: Guid = Guid {
    data1: 0x27D4_EAAF,
    data2: 0x28A6,
    data3: 0x4CA5,
    data4: [0x9A, 0xAB, 0xE6, 0x78, 0x16, 0x8B, 0x95, 0x27],
};
const WIA_CATEGORY_FLATBED: Guid = Guid {
    data1: 0xFB60_7B1F,
    data2: 0x43F3,
    data3: 0x488B,
    data4: [0x85, 0x5B, 0xFB, 0x70, 0x3E, 0xC3, 0x42, 0xA6],
};
const WIA_IMG_FMT_BMP: Guid = Guid {
    data1: 0xB96B_3CAB,
    data2: 0x0728,
    data3: 0x11D3,
    data4: [0x9D, 0x7B, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
};
const WIA_IMG_FMT_PNG: Guid = Guid {
    data1: 0xB96B_3CAF,
    data2: 0x0728,
    data3: 0x11D3,
    data4: [0x9D, 0x7B, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct PropSpec {
    ul_kind: u32,
    propid: usize,
}

impl PropSpec {
    const fn from_id(id: u32) -> Self {
        Self {
            ul_kind: PRSPEC_PROPID,
            propid: id as usize,
        }
    }
}

/// 64-bit Windows `PROPVARIANT` (24 bytes: 8-byte header + 16-byte payload).
#[repr(C)]
#[derive(Clone, Copy)]
struct PropVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    val1: usize,
    val2: usize,
}

impl PropVariant {
    const fn empty() -> Self {
        Self {
            vt: VT_EMPTY,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            val1: 0,
            val2: 0,
        }
    }

    const fn from_i4(v: i32) -> Self {
        Self {
            vt: VT_I4,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            val1: (v as u32) as usize,
            val2: 0,
        }
    }

    fn from_clsid_ptr(guid: &Guid) -> Self {
        Self {
            vt: VT_CLSID,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            val1: (guid as *const Guid) as usize,
            val2: 0,
        }
    }

    fn as_i32(&self) -> Option<i32> {
        match self.vt {
            VT_I4 => Some(self.val1 as u32 as i32),
            VT_UI4 => Some(self.val1 as u32 as i32),
            VT_I2 => Some(self.val1 as u16 as i16 as i32),
            VT_UI2 => Some(self.val1 as u16 as i32),
            _ => None,
        }
    }

    unsafe fn as_string(&self) -> Option<String> {
        if self.vt != VT_BSTR && self.vt != VT_LPWSTR {
            return None;
        }
        let ptr = self.val1 as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 4096 && *ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }

    unsafe fn as_i32_vec(&self) -> Option<Vec<i32>> {
        if (self.vt & VT_VECTOR) == 0 {
            return None;
        }
        let base_vt = self.vt & !VT_VECTOR;
        let count = (self.val1 as u32) as usize;
        let ptr = self.val2 as *const u8;
        if ptr.is_null() || count == 0 || count > 4096 {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        match base_vt {
            VT_I4 => {
                let s = std::slice::from_raw_parts(ptr as *const i32, count);
                out.extend_from_slice(s);
            }
            VT_UI4 => {
                let s = std::slice::from_raw_parts(ptr as *const u32, count);
                out.extend(s.iter().map(|&v| v as i32));
            }
            VT_I2 => {
                let s = std::slice::from_raw_parts(ptr as *const i16, count);
                out.extend(s.iter().map(|&v| v as i32));
            }
            VT_UI2 => {
                let s = std::slice::from_raw_parts(ptr as *const u16, count);
                out.extend(s.iter().map(|&v| v as i32));
            }
            _ => return None,
        }
        Some(out)
    }

    unsafe fn clear(&mut self) {
        if self.vt != VT_EMPTY {
            let _ = PropVariantClear(self);
            *self = Self::empty();
        }
    }
}

#[repr(C)]
struct IUnknown {
    lp_vtbl: *const IUnknownVtbl,
}

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut IUnknown, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IUnknown) -> u32,
    release: unsafe extern "system" fn(*mut IUnknown) -> u32,
}

#[repr(C)]
struct IWiaDevMgr2 {
    lp_vtbl: *const IWiaDevMgr2Vtbl,
}

#[repr(C)]
struct IWiaDevMgr2Vtbl {
    query_interface:
        unsafe extern "system" fn(*mut IWiaDevMgr2, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IWiaDevMgr2) -> u32,
    release: unsafe extern "system" fn(*mut IWiaDevMgr2) -> u32,
    enum_device_info:
        unsafe extern "system" fn(*mut IWiaDevMgr2, i32, *mut *mut IEnumWiaDevInfo) -> i32,
    create_device:
        unsafe extern "system" fn(*mut IWiaDevMgr2, i32, *const u16, *mut *mut IWiaItem2) -> i32,
}

#[repr(C)]
struct IEnumWiaDevInfo {
    lp_vtbl: *const IEnumWiaDevInfoVtbl,
}

#[repr(C)]
struct IEnumWiaDevInfoVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IEnumWiaDevInfo, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IEnumWiaDevInfo) -> u32,
    release: unsafe extern "system" fn(*mut IEnumWiaDevInfo) -> u32,
    next: unsafe extern "system" fn(
        *mut IEnumWiaDevInfo,
        u32,
        *mut *mut IWiaPropertyStorage,
        *mut u32,
    ) -> i32,
}

#[repr(C)]
struct IWiaPropertyStorage {
    lp_vtbl: *const IWiaPropertyStorageVtbl,
}

#[repr(C)]
struct IWiaPropertyStorageVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IWiaPropertyStorage, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IWiaPropertyStorage) -> u32,
    release: unsafe extern "system" fn(*mut IWiaPropertyStorage) -> u32,
    read_multiple: unsafe extern "system" fn(
        *mut IWiaPropertyStorage,
        u32,
        *const PropSpec,
        *mut PropVariant,
    ) -> i32,
    write_multiple: unsafe extern "system" fn(
        *mut IWiaPropertyStorage,
        u32,
        *const PropSpec,
        *const PropVariant,
        u32,
    ) -> i32,
    delete_multiple:
        unsafe extern "system" fn(*mut IWiaPropertyStorage, u32, *const PropSpec) -> i32,
    read_property_names: *const c_void,
    write_property_names: *const c_void,
    delete_property_names: *const c_void,
    commit: *const c_void,
    revert: *const c_void,
    enum_props: *const c_void,
    set_times: *const c_void,
    set_class: *const c_void,
    stat: *const c_void,
    get_count: unsafe extern "system" fn(*mut IWiaPropertyStorage, *mut u32) -> i32,
    get_property_attributes: unsafe extern "system" fn(
        *mut IWiaPropertyStorage,
        u32,
        *const PropSpec,
        *mut u32,
        *mut PropVariant,
    ) -> i32,
}

#[repr(C)]
struct IEnumWiaItem2 {
    lp_vtbl: *const IEnumWiaItem2Vtbl,
}

#[repr(C)]
struct IEnumWiaItem2Vtbl {
    query_interface:
        unsafe extern "system" fn(*mut IEnumWiaItem2, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IEnumWiaItem2) -> u32,
    release: unsafe extern "system" fn(*mut IEnumWiaItem2) -> u32,
    next:
        unsafe extern "system" fn(*mut IEnumWiaItem2, u32, *mut *mut IWiaItem2, *mut u32) -> i32,
}

#[repr(C)]
struct IWiaItem2 {
    lp_vtbl: *const IWiaItem2Vtbl,
}

#[repr(C)]
struct IWiaItem2Vtbl {
    query_interface:
        unsafe extern "system" fn(*mut IWiaItem2, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IWiaItem2) -> u32,
    release: unsafe extern "system" fn(*mut IWiaItem2) -> u32,
    create_child_item: *const c_void,
    delete_item: *const c_void,
    enum_child_items:
        unsafe extern "system" fn(*mut IWiaItem2, *const Guid, *mut *mut IEnumWiaItem2) -> i32,
    find_item_by_name: *const c_void,
    get_item_category: unsafe extern "system" fn(*mut IWiaItem2, *mut Guid) -> i32,
    get_item_type: unsafe extern "system" fn(*mut IWiaItem2, *mut i32) -> i32,
}

#[repr(C)]
struct WiaTransferParams {
    l_message: i32,
    l_percent_complete: i32,
    ul_transferred_bytes: u64,
    hr_error_status: i32,
}

#[repr(C)]
struct IWiaTransfer {
    lp_vtbl: *const IWiaTransferVtbl,
}

#[repr(C)]
struct IWiaTransferVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IWiaTransfer, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IWiaTransfer) -> u32,
    release: unsafe extern "system" fn(*mut IWiaTransfer) -> u32,
    download: unsafe extern "system" fn(*mut IWiaTransfer, i32, *mut IWiaTransferCallback) -> i32,
    upload: *const c_void,
    cancel: unsafe extern "system" fn(*mut IWiaTransfer) -> i32,
}

#[repr(C)]
struct IWiaTransferCallback {
    lp_vtbl: *const IWiaTransferCallbackVtbl,
}

#[repr(C)]
struct IWiaTransferCallbackVtbl {
    query_interface: unsafe extern "system" fn(
        *mut IWiaTransferCallback,
        *const Guid,
        *mut *mut c_void,
    ) -> i32,
    add_ref: unsafe extern "system" fn(*mut IWiaTransferCallback) -> u32,
    release: unsafe extern "system" fn(*mut IWiaTransferCallback) -> u32,
    transfer_callback:
        unsafe extern "system" fn(*mut IWiaTransferCallback, i32, *const WiaTransferParams) -> i32,
    get_next_stream: unsafe extern "system" fn(
        *mut IWiaTransferCallback,
        i32,
        *const u16,
        *const u16,
        *mut *mut IStream,
    ) -> i32,
}

#[repr(C)]
struct IStream {
    lp_vtbl: *const IStreamVtbl,
}

#[repr(C)]
struct IStreamVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IStream, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut IStream) -> u32,
    release: unsafe extern "system" fn(*mut IStream) -> u32,
    read: unsafe extern "system" fn(*mut IStream, *mut u8, u32, *mut u32) -> i32,
    write: unsafe extern "system" fn(*mut IStream, *const u8, u32, *mut u32) -> i32,
    seek: unsafe extern "system" fn(*mut IStream, i64, u32, *mut u64) -> i32,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *const c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
    fn PropVariantClear(pvar: *mut PropVariant) -> i32;
    fn CreateStreamOnHGlobal(
        hglobal: isize,
        f_delete_on_release: i32,
        ppstm: *mut *mut IStream,
    ) -> i32;
    fn GetHGlobalFromStream(pstm: *mut IStream, phglobal: *mut isize) -> i32;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocString(psz: *const u16) -> *mut u16;
    fn SysFreeString(bstr: *mut u16);
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalSize(hmem: isize) -> usize;
    fn GlobalLock(hmem: isize) -> *const u8;
    fn GlobalUnlock(hmem: isize) -> i32;
}

unsafe fn release_com<T>(ptr: *mut T) {
    if !ptr.is_null() {
        let unk = ptr as *mut IUnknown;
        ((*(*unk).lp_vtbl).release)(unk);
    }
}

struct ComApartment {
    should_uninit: bool,
}

impl ComApartment {
    fn init_mta() -> Self {
        let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr >= 0 && hr != RPC_E_CHANGED_MODE,
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn read_prop_string(storage: *mut IWiaPropertyStorage, prop_id: u32) -> Option<String> {
    let spec = [PropSpec::from_id(prop_id)];
    let mut val = [PropVariant::empty()];
    let hr = ((*(*storage).lp_vtbl).read_multiple)(storage, 1, spec.as_ptr(), val.as_mut_ptr());
    let out = if hr == S_OK { val[0].as_string() } else { None };
    val[0].clear();
    out
}

unsafe fn read_prop_i32(storage: *mut IWiaPropertyStorage, prop_id: u32) -> Option<i32> {
    let spec = [PropSpec::from_id(prop_id)];
    let mut val = [PropVariant::empty()];
    let hr = ((*(*storage).lp_vtbl).read_multiple)(storage, 1, spec.as_ptr(), val.as_mut_ptr());
    let out = if hr == S_OK { val[0].as_i32() } else { None };
    val[0].clear();
    out
}

unsafe fn write_prop_i32(storage: *mut IWiaPropertyStorage, prop_id: u32, value: i32) -> i32 {
    let spec = [PropSpec::from_id(prop_id)];
    let val = [PropVariant::from_i4(value)];
    ((*(*storage).lp_vtbl).write_multiple)(storage, 1, spec.as_ptr(), val.as_ptr(), 2)
}

unsafe fn write_prop_guid(storage: *mut IWiaPropertyStorage, prop_id: u32, guid: &Guid) -> i32 {
    let spec = [PropSpec::from_id(prop_id)];
    let val = [PropVariant::from_clsid_ptr(guid)];
    ((*(*storage).lp_vtbl).write_multiple)(storage, 1, spec.as_ptr(), val.as_ptr(), 2)
}

/// Query valid integer range `(min, max)` for a WIA property if the driver advertises one.
unsafe fn read_prop_range(storage: *mut IWiaPropertyStorage, prop_id: u32) -> Option<(i32, i32)> {
    let spec = [PropSpec::from_id(prop_id)];
    let mut flags = [0u32];
    let mut val = [PropVariant::empty()];
    let hr = ((*(*storage).lp_vtbl).get_property_attributes)(
        storage,
        1,
        spec.as_ptr(),
        flags.as_mut_ptr(),
        val.as_mut_ptr(),
    );
    let out = if hr == S_OK && (flags[0] & WIA_PROP_RANGE) != 0 {
        val[0].as_i32_vec().and_then(|v| {
            // WIA_RANGE_MIN = 0, WIA_RANGE_NOM = 1, WIA_RANGE_MAX = 2, WIA_RANGE_STEP = 3
            if v.len() >= 3 {
                Some((v[0], v[2]))
            } else {
                None
            }
        })
    } else {
        None
    };
    val[0].clear();
    out
}

/// Query supported DPI values from `WIA_IPS_XRES` attributes (list or range).
unsafe fn query_supported_dpis(storage: *mut IWiaPropertyStorage) -> Vec<u32> {
    let standard = [75u32, 100, 150, 200, 300, 600, 1200, 2400];
    let spec = [PropSpec::from_id(WIA_IPS_XRES)];
    let mut flags = [0u32];
    let mut val = [PropVariant::empty()];
    let hr = ((*(*storage).lp_vtbl).get_property_attributes)(
        storage,
        1,
        spec.as_ptr(),
        flags.as_mut_ptr(),
        val.as_mut_ptr(),
    );
    let mut out = Vec::new();
    if hr == S_OK {
        if let Some(elems) = val[0].as_i32_vec() {
            if (flags[0] & WIA_PROP_LIST) != 0 && elems.len() > 2 {
                // WIA_LIST_COUNT = 0, WIA_LIST_NOM = 1, WIA_LIST_VALUES = 2..
                for &d in &elems[2..] {
                    if d >= 50 && d <= 4800 {
                        out.push(d as u32);
                    }
                }
            } else if (flags[0] & WIA_PROP_RANGE) != 0 && elems.len() >= 3 {
                let min_d = elems[0].max(50) as u32;
                let max_d = elems[2].min(4800) as u32;
                for &d in &standard {
                    if d >= min_d && d <= max_d {
                        out.push(d);
                    }
                }
            }
        }
    }
    val[0].clear();
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        vec![75, 100, 150, 300, 600, 1200]
    } else {
        out
    }
}

unsafe fn query_property_storage(item: *mut IWiaItem2) -> Result<*mut IWiaPropertyStorage, ScanError> {
    let mut ps: *mut c_void = ptr::null_mut();
    let hr = ((*(*item).lp_vtbl).query_interface)(item, &IID_IWIA_PROPERTY_STORAGE, &mut ps);
    if hr < 0 || ps.is_null() {
        return Err(ScanError::Protocol(format!(
            "WIA QueryInterface(IWiaPropertyStorage) failed (hr=0x{:08X})",
            hr as u32
        )));
    }
    Ok(ps as *mut IWiaPropertyStorage)
}

unsafe fn create_dev_mgr2() -> Result<*mut IWiaDevMgr2, ScanError> {
    let mut mgr: *mut c_void = ptr::null_mut();
    let hr = CoCreateInstance(
        &CLSID_WIA_DEV_MGR2,
        ptr::null_mut(),
        CLSCTX_LOCAL_SERVER,
        &IID_IWIA_DEV_MGR2,
        &mut mgr,
    );
    if hr < 0 || mgr.is_null() {
        return Err(ScanError::NoScanner(format!(
            "Windows WIA 2.0 service unavailable (hr=0x{:08X})",
            hr as u32
        )));
    }
    Ok(mgr as *mut IWiaDevMgr2)
}

/// Discover all installed Windows WIA 2.0 flatbed scanner devices.
pub fn discover_wia_scanners() -> Vec<ScannerDescriptor> {
    // Run on a dedicated short-lived MTA thread so COM apartment mode never clashes with the caller.
    thread::Builder::new()
        .name("wia-discover".into())
        .spawn(|| unsafe { discover_wia_scanners_inner() })
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
}

unsafe fn discover_wia_scanners_inner() -> Vec<ScannerDescriptor> {
    let _com = ComApartment::init_mta();
    let Ok(mgr) = create_dev_mgr2() else {
        return Vec::new();
    };
    let mut enum_info: *mut IEnumWiaDevInfo = ptr::null_mut();
    let hr = ((*(*mgr).lp_vtbl).enum_device_info)(mgr, WIA_DEVINFO_ENUM_DEFAULT, &mut enum_info);
    if hr < 0 || enum_info.is_null() {
        release_com(mgr);
        return Vec::new();
    }

    let mut out = Vec::new();
    loop {
        let mut ps: *mut IWiaPropertyStorage = ptr::null_mut();
        let mut fetched: u32 = 0;
        let next_hr = ((*(*enum_info).lp_vtbl).next)(enum_info, 1, &mut ps, &mut fetched);
        if next_hr != S_OK || fetched == 0 || ps.is_null() {
            break;
        }
        let dev_type = read_prop_i32(ps, WIA_DIP_DEV_TYPE).unwrap_or(0) as u32;
        let is_scanner = is_wia_scanner_device_type(dev_type);
        if is_scanner {
            if let Some(dev_id) = read_prop_string(ps, WIA_DIP_DEV_ID) {
                let name = read_prop_string(ps, WIA_DIP_DEV_NAME)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Windows WIA Scanner".to_string());
                let vendor = read_prop_string(ps, WIA_DIP_VEND_DESC)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "WIA".to_string());
                let port = read_prop_string(ps, WIA_DIP_PORT_NAME).unwrap_or_default();
                let display_name = if name.to_ascii_lowercase().contains("(wia)") {
                    name
                } else {
                    format!("{name} (WIA)")
                };
                out.push(ScannerDescriptor {
                    id: format!("wia:{dev_id}"),
                    name: display_name,
                    vendor,
                    backend: BackendKind::WindowsWia,
                    available: true,
                    detail: if port.is_empty() {
                        "Windows WIA 2.0 installed driver".to_string()
                    } else {
                        format!("Windows WIA 2.0 driver · {port}")
                    },
                });
            }
        }
        release_com(ps);
    }

    release_com(enum_info);
    release_com(mgr);
    out
}

unsafe fn find_flatbed_item(root: *mut IWiaItem2) -> Result<*mut IWiaItem2, ScanError> {
    // Pass 1: WIA 2.0 category filter for WIA_CATEGORY_FLATBED.
    let mut enum_items: *mut IEnumWiaItem2 = ptr::null_mut();
    let hr = ((*(*root).lp_vtbl).enum_child_items)(root, &WIA_CATEGORY_FLATBED, &mut enum_items);
    if hr >= 0 && !enum_items.is_null() {
        let mut child: *mut IWiaItem2 = ptr::null_mut();
        let mut fetched = 0u32;
        let next_hr = ((*(*enum_items).lp_vtbl).next)(enum_items, 1, &mut child, &mut fetched);
        release_com(enum_items);
        if next_hr == S_OK && fetched == 1 && !child.is_null() {
            return Ok(child);
        }
    }

    // Pass 2: enumerate all children (handles WIA 1.0 compatibility drivers).
    let mut enum_all: *mut IEnumWiaItem2 = ptr::null_mut();
    let hr = ((*(*root).lp_vtbl).enum_child_items)(root, ptr::null(), &mut enum_all);
    if hr < 0 || enum_all.is_null() {
        return Err(ScanError::NoScanner(format!(
            "WIA scanner has no flatbed child item (hr=0x{:08X})",
            hr as u32
        )));
    }

    let mut fallback: *mut IWiaItem2 = ptr::null_mut();
    let mut chosen: *mut IWiaItem2 = ptr::null_mut();
    loop {
        let mut child: *mut IWiaItem2 = ptr::null_mut();
        let mut fetched = 0u32;
        let next_hr = ((*(*enum_all).lp_vtbl).next)(enum_all, 1, &mut child, &mut fetched);
        if next_hr != S_OK || fetched == 0 || child.is_null() {
            break;
        }
        let mut cat = Guid {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        };
        let cat_ok = ((*(*child).lp_vtbl).get_item_category)(child, &mut cat) == S_OK;
        let is_flatbed_cat = cat_ok && cat == WIA_CATEGORY_FLATBED;
        let name = query_property_storage(child)
            .ok()
            .and_then(|ps| {
                let n = read_prop_string(ps, WIA_IPA_ITEM_NAME);
                release_com(ps);
                n
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_flatbed_cat || name.contains("flatbed") || name.contains("platen") {
            chosen = child;
            break;
        }
        if fallback.is_null() {
            fallback = child;
        } else {
            release_com(child);
        }
    }
    release_com(enum_all);

    if !chosen.is_null() {
        release_com(fallback);
        Ok(chosen)
    } else if !fallback.is_null() {
        Ok(fallback)
    } else {
        Err(ScanError::NoScanner(
            "WIA device exposes no scannable flatbed item".into(),
        ))
    }
}

fn find_windows_icc_profile(profile_name: &str) -> Option<PathBuf> {
    let trimmed = profile_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_file() {
        return Some(direct);
    }
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let color_dir = PathBuf::from(sysroot)
        .join("System32")
        .join("spool")
        .join("drivers")
        .join("color");
    let entries = std::fs::read_dir(&color_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(trimmed))
                .unwrap_or(false)
        {
            return Some(p);
        }
    }
    None
}

/// Custom COM callback object implementing `IWiaTransferCallback`.
#[repr(C)]
struct TransferCallbackObj {
    lp_vtbl: *const IWiaTransferCallbackVtbl,
    ref_count: AtomicU32,
    cancel: *const AtomicBool,
    progress_tx: mpsc::Sender<f32>,
    streams: Mutex<Vec<*mut IStream>>,
    last_error: Mutex<Option<i32>>,
}

static TRANSFER_CALLBACK_VTBL: IWiaTransferCallbackVtbl = IWiaTransferCallbackVtbl {
    query_interface: cb_query_interface,
    add_ref: cb_add_ref,
    release: cb_release,
    transfer_callback: cb_transfer_callback,
    get_next_stream: cb_get_next_stream,
};

unsafe extern "system" fn cb_query_interface(
    this: *mut IWiaTransferCallback,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let id = *riid;
    if id == IID_IUNKNOWN || id == IID_IWIA_TRANSFER_CALLBACK {
        *ppv = this as *mut c_void;
        cb_add_ref(this);
        S_OK
    } else {
        *ppv = ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn cb_add_ref(this: *mut IWiaTransferCallback) -> u32 {
    let obj = &*(this as *mut TransferCallbackObj);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn cb_release(this: *mut IWiaTransferCallback) -> u32 {
    let obj = &*(this as *mut TransferCallbackObj);
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let boxed = Box::from_raw(this as *mut TransferCallbackObj);
        if let Ok(mut streams) = boxed.streams.lock() {
            for s in streams.drain(..) {
                release_com(s);
            }
        };
    }
    prev.saturating_sub(1)
}

unsafe extern "system" fn cb_transfer_callback(
    this: *mut IWiaTransferCallback,
    _l_flags: i32,
    params: *const WiaTransferParams,
) -> i32 {
    let obj = &*(this as *mut TransferCallbackObj);
    if !obj.cancel.is_null() && (*obj.cancel).load(Ordering::Acquire) {
        return S_FALSE;
    }
    if !params.is_null() {
        let p = &*params;
        if p.hr_error_status < 0 {
            if let Ok(mut err) = obj.last_error.lock() {
                *err = Some(p.hr_error_status);
            }
        }
        if p.l_message == WIA_TRANSFER_MSG_STATUS {
            let frac = (p.l_percent_complete as f32 / 100.0).clamp(0.0, 1.0);
            let _ = obj.progress_tx.send(frac);
        }
    }
    S_OK
}

unsafe extern "system" fn cb_get_next_stream(
    this: *mut IWiaTransferCallback,
    _l_flags: i32,
    _bstr_item_name: *const u16,
    _bstr_full_item_name: *const u16,
    pp_destination: *mut *mut IStream,
) -> i32 {
    if pp_destination.is_null() {
        return E_POINTER;
    }
    let obj = &*(this as *mut TransferCallbackObj);
    if !obj.cancel.is_null() && (*obj.cancel).load(Ordering::Acquire) {
        *pp_destination = ptr::null_mut();
        return S_FALSE;
    }
    let mut stm: *mut IStream = ptr::null_mut();
    let hr = CreateStreamOnHGlobal(0, 1, &mut stm);
    if hr < 0 || stm.is_null() {
        *pp_destination = ptr::null_mut();
        return hr;
    }
    // Keep our own reference so we can read the HGLOBAL after Download() finishes.
    ((*(*stm).lp_vtbl).add_ref)(stm);
    if let Ok(mut streams) = obj.streams.lock() {
        streams.push(stm);
    }
    *pp_destination = stm;
    S_OK
}

unsafe fn extract_stream_bytes(stm: *mut IStream) -> Result<Vec<u8>, ScanError> {
    let mut exact_len: u64 = 0;
    // STREAM_SEEK_END = 2 gives the exact written byte length without HGLOBAL heap rounding.
    let seek_ok = ((*(*stm).lp_vtbl).seek)(stm, 0, 2, &mut exact_len) == S_OK && exact_len > 0;
    let mut hglobal: isize = 0;
    let hr = GetHGlobalFromStream(stm, &mut hglobal);
    if hr < 0 || hglobal == 0 {
        return Err(ScanError::Protocol(format!(
            "WIA GetHGlobalFromStream failed (hr=0x{:08X})",
            hr as u32
        )));
    }
    let alloc_size = GlobalSize(hglobal);
    let size = if seek_ok {
        (exact_len as usize).min(alloc_size)
    } else {
        alloc_size
    };
    if size == 0 {
        return Err(ScanError::Protocol("WIA transfer returned empty image stream".into()));
    }
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        return Err(ScanError::Protocol("WIA GlobalLock failed".into()));
    }
    let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
    GlobalUnlock(hglobal);
    Ok(bytes)
}

/// Decode a WIA transfer payload (Windows BMP, headerless DIB, PNG, or JPEG) into `ScanImage`.
pub(crate) fn decode_wia_image_bytes(
    bytes: &[u8],
    dpi: f64,
    origin_mm: (f64, f64),
) -> Result<ScanImage, ScanError> {
    if bytes.len() >= 54 && &bytes[0..2] == b"BM" {
        return decode_bmp_or_dib(bytes, true, dpi, origin_mm);
    }
    // Headerless DIB (WiaImgFmt_MEMORYBMP): first 4 bytes = biSize (40, 52, 56, 108, or 124).
    if bytes.len() >= 40 {
        let bi_size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if matches!(bi_size, 40 | 52 | 56 | 108 | 124) {
            if let Ok(img) = decode_bmp_or_dib(bytes, false, dpi, origin_mm) {
                return Ok(img);
            }
        }
    }
    // Fallback to PNG / JPEG via `image` crate.
    let dyn_img = image::load_from_memory(bytes)
        .map_err(|e| ScanError::Protocol(format!("failed to decode WIA image stream: {e}")))?;
    match dyn_img {
        image::DynamicImage::ImageRgb16(rgb16) => {
            let (w, h) = rgb16.dimensions();
            Ok(ScanImage::new_rgb16(w, h, dpi, origin_mm, rgb16.into_raw()))
        }
        other => {
            let rgb8 = other.to_rgb8();
            let (w, h) = rgb8.dimensions();
            Ok(ScanImage::new_rgb8(w, h, dpi, origin_mm, rgb8.into_raw()))
        }
    }
}

fn decode_bmp_or_dib(
    bytes: &[u8],
    has_file_header: bool,
    dpi: f64,
    origin_mm: (f64, f64),
) -> Result<ScanImage, ScanError> {
    let dib_off = if has_file_header { 14 } else { 0 };
    if bytes.len() < dib_off + 40 {
        return Err(ScanError::Protocol("WIA BMP/DIB payload truncated".into()));
    }
    let bi_size = u32::from_le_bytes(bytes[dib_off..dib_off + 4].try_into().unwrap()) as usize;
    let width = i32::from_le_bytes(bytes[dib_off + 4..dib_off + 8].try_into().unwrap());
    let height_raw = i32::from_le_bytes(bytes[dib_off + 8..dib_off + 12].try_into().unwrap());
    let bit_count = u16::from_le_bytes(bytes[dib_off + 14..dib_off + 16].try_into().unwrap());
    let compression = u32::from_le_bytes(bytes[dib_off + 16..dib_off + 20].try_into().unwrap());
    let clr_used = u32::from_le_bytes(bytes[dib_off + 32..dib_off + 36].try_into().unwrap());

    if width <= 0 || height_raw == 0 {
        return Err(ScanError::Protocol(format!(
            "invalid WIA BMP dimensions {width}x{height_raw}"
        )));
    }
    // BI_RGB = 0, BI_BITFIELDS = 3 (sometimes used for 32-bit BGRA)
    if compression != 0 && !(compression == 3 && bit_count == 32) {
        return Err(ScanError::Protocol(format!(
            "unsupported WIA BMP compression={compression} bpp={bit_count}"
        )));
    }

    let w = width as u32;
    let top_down = height_raw < 0;
    let h = height_raw.unsigned_abs();

    let pixel_off = if has_file_header {
        let bf_off = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
        if bf_off >= dib_off + bi_size && bf_off < bytes.len() {
            bf_off
        } else {
            dib_off + bi_size
        }
    } else {
        let palette_entries = if bit_count <= 8 {
            if clr_used > 0 {
                clr_used as usize
            } else {
                1usize << bit_count
            }
        } else if compression == 3 && bi_size == 40 {
            3
        } else {
            0
        };
        dib_off + bi_size + palette_entries * 4
    };

    let row_stride = (((w as usize) * (bit_count as usize) + 31) / 32) * 4;
    let needed = pixel_off + row_stride * (h as usize);
    if bytes.len() < needed {
        return Err(ScanError::Protocol(format!(
            "WIA BMP pixel buffer truncated ({} < {needed})",
            bytes.len()
        )));
    }

    match bit_count {
        24 => {
            let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
            for y in 0..h as usize {
                let src_y = if top_down { y } else { h as usize - 1 - y };
                let src_row = &bytes[pixel_off + src_y * row_stride..pixel_off + (src_y + 1) * row_stride];
                let dst_row = &mut rgb[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for x in 0..w as usize {
                    dst_row[x * 3] = src_row[x * 3 + 2];
                    dst_row[x * 3 + 1] = src_row[x * 3 + 1];
                    dst_row[x * 3 + 2] = src_row[x * 3];
                }
            }
            Ok(ScanImage::new_rgb8(w, h, dpi, origin_mm, rgb))
        }
        32 => {
            let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
            for y in 0..h as usize {
                let src_y = if top_down { y } else { h as usize - 1 - y };
                let src_row = &bytes[pixel_off + src_y * row_stride..pixel_off + (src_y + 1) * row_stride];
                let dst_row = &mut rgb[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for x in 0..w as usize {
                    dst_row[x * 3] = src_row[x * 4 + 2];
                    dst_row[x * 3 + 1] = src_row[x * 4 + 1];
                    dst_row[x * 3 + 2] = src_row[x * 4];
                }
            }
            Ok(ScanImage::new_rgb8(w, h, dpi, origin_mm, rgb))
        }
        48 => {
            let mut rgb = vec![0u16; (w as usize) * (h as usize) * 3];
            for y in 0..h as usize {
                let src_y = if top_down { y } else { h as usize - 1 - y };
                let src_row = &bytes[pixel_off + src_y * row_stride..pixel_off + (src_y + 1) * row_stride];
                let dst_row = &mut rgb[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for x in 0..w as usize {
                    let b = u16::from_le_bytes([src_row[x * 6], src_row[x * 6 + 1]]);
                    let g = u16::from_le_bytes([src_row[x * 6 + 2], src_row[x * 6 + 3]]);
                    let r = u16::from_le_bytes([src_row[x * 6 + 4], src_row[x * 6 + 5]]);
                    dst_row[x * 3] = r;
                    dst_row[x * 3 + 1] = g;
                    dst_row[x * 3 + 2] = b;
                }
            }
            Ok(ScanImage::new_rgb16(w, h, dpi, origin_mm, rgb))
        }
        8 => {
            let pal_off = dib_off + bi_size;
            let pal_entries = if clr_used > 0 { clr_used as usize } else { 256 };
            let has_palette = pal_off + pal_entries * 4 <= pixel_off;
            let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
            for y in 0..h as usize {
                let src_y = if top_down { y } else { h as usize - 1 - y };
                let src_row = &bytes[pixel_off + src_y * row_stride..pixel_off + (src_y + 1) * row_stride];
                let dst_row = &mut rgb[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for x in 0..w as usize {
                    let idx = src_row[x] as usize;
                    if has_palette && idx < pal_entries {
                        let po = pal_off + idx * 4;
                        dst_row[x * 3] = bytes[po + 2];
                        dst_row[x * 3 + 1] = bytes[po + 1];
                        dst_row[x * 3 + 2] = bytes[po];
                    } else {
                        let v = idx as u8;
                        dst_row[x * 3] = v;
                        dst_row[x * 3 + 1] = v;
                        dst_row[x * 3 + 2] = v;
                    }
                }
            }
            Ok(ScanImage::new_rgb8(w, h, dpi, origin_mm, rgb))
        }
        other => Err(ScanError::Protocol(format!(
            "unsupported WIA BMP bit depth: {other}"
        ))),
    }
}

enum WorkerCmd {
    Scan {
        req: ScanRequest,
        cancel_ptr: usize,
        progress_tx: mpsc::Sender<f32>,
        reply: mpsc::Sender<Result<ScanImage, ScanError>>,
    },
    Close {
        reply: mpsc::Sender<()>,
    },
}

/// Windows WIA 2.0 flatbed scanner driven on a dedicated COM MTA worker thread.
pub struct WiaFlatbedScanner {
    caps: ScannerCapabilities,
    tx: Option<mpsc::Sender<WorkerCmd>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl WiaFlatbedScanner {
    pub fn open(device_id: &str) -> Result<Self, ScanError> {
        let dev_id = device_id.to_string();
        let (init_tx, init_rx) = mpsc::channel::<Result<ScannerCapabilities, ScanError>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();

        let worker = thread::Builder::new()
            .name("wia-scanner".into())
            .spawn(move || unsafe {
                wia_worker_main(dev_id, init_tx, cmd_rx);
            })
            .map_err(|e| ScanError::Protocol(format!("failed to spawn WIA thread: {e}")))?;

        let caps = init_rx
            .recv()
            .map_err(|_| ScanError::NoScanner("WIA worker thread exited unexpectedly".into()))??;

        Ok(Self {
            caps,
            tx: Some(cmd_tx),
            worker: Some(worker),
        })
    }

    fn run_scan(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| ScanError::NoScanner("WIA scanner already closed".into()))?;
        let (prog_tx, prog_rx) = mpsc::channel::<f32>();
        let (reply_tx, reply_rx) = mpsc::channel::<Result<ScanImage, ScanError>>();
        tx.send(WorkerCmd::Scan {
            req: req.clone(),
            cancel_ptr: (cancel as *const AtomicBool) as usize,
            progress_tx: prog_tx,
            reply: reply_tx,
        })
        .map_err(|_| ScanError::NoScanner("WIA worker channel closed".into()))?;

        on_progress(0.0);
        // Pump progress messages until worker finishes (and drops prog_tx).
        while let Ok(p) = prog_rx.recv() {
            on_progress(p);
        }
        let img = reply_rx
            .recv()
            .map_err(|_| ScanError::Protocol("WIA worker dropped scan reply".into()))??;
        on_progress(1.0);
        Ok(img)
    }
}

impl FlatbedScanner for WiaFlatbedScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        self.caps.clone()
    }

    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.prescan_with_progress(dpi, &never, &mut |_| {})
    }

    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_region_with_progress(req, &never, &mut |_| {})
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
            rect_mm: ScanRectMm::full_bed(self.caps.bed_width_mm, self.caps.bed_height_mm),
            dpi,
            bit_depth: BitDepth::Bits8,
            preview: true,
        };
        self.run_scan(&req, cancel, on_progress)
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
        self.run_scan(req, cancel, on_progress)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        if let Some(tx) = self.tx.take() {
            let (reply_tx, reply_rx) = mpsc::channel();
            let _ = tx.send(WorkerCmd::Close { reply: reply_tx });
            let _ = reply_rx.recv();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        Ok(())
    }
}

impl Drop for WiaFlatbedScanner {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

unsafe fn wia_worker_main(
    dev_id: String,
    init_tx: mpsc::Sender<Result<ScannerCapabilities, ScanError>>,
    cmd_rx: mpsc::Receiver<WorkerCmd>,
) {
    let _com = ComApartment::init_mta();
    let mgr = match create_dev_mgr2() {
        Ok(m) => m,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let wide_id: Vec<u16> = dev_id.encode_utf16().chain(std::iter::once(0)).collect();
    let bstr_id = SysAllocString(wide_id.as_ptr());
    let mut root: *mut IWiaItem2 = ptr::null_mut();
    let hr = ((*(*mgr).lp_vtbl).create_device)(mgr, 0, bstr_id, &mut root);
    SysFreeString(bstr_id);
    if hr < 0 || root.is_null() {
        release_com(mgr);
        let _ = init_tx.send(Err(ScanError::NoScanner(format!(
            "WIA CreateDevice failed for '{dev_id}' (hr=0x{:08X})",
            hr as u32
        ))));
        return;
    }

    let flatbed = match find_flatbed_item(root) {
        Ok(f) => f,
        Err(e) => {
            release_com(root);
            release_com(mgr);
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let root_ps = query_property_storage(root).ok();
    let fb_ps = match query_property_storage(flatbed) {
        Ok(ps) => ps,
        Err(e) => {
            if let Some(rps) = root_ps {
                release_com(rps);
            }
            release_com(flatbed);
            release_com(root);
            release_com(mgr);
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    // Select flatbed handling if root supports it (for combo ADF + flatbed devices).
    if let Some(rps) = root_ps {
        let _ = write_prop_i32(rps, WIA_DPS_DOCUMENT_HANDLING_SELECT, WIA_FLATBED);
    }

    let name = root_ps
        .and_then(|rps| read_prop_string(rps, WIA_DIP_DEV_NAME))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Windows WIA Scanner".to_string());
    let vendor = root_ps
        .and_then(|rps| read_prop_string(rps, WIA_DIP_VEND_DESC))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "WIA".to_string());

    // Bed size in thousandths of an inch (prefer flatbed item WIA_IPS_MAX_*_SIZE, fallback root WIA_DPS_*_BED_SIZE).
    let w_milli_in = read_prop_i32(fb_ps, WIA_IPS_MAX_HORIZONTAL_SIZE)
        .filter(|&v| v > 1000)
        .or_else(|| {
            root_ps
                .and_then(|rps| read_prop_i32(rps, WIA_DPS_HORIZONTAL_BED_SIZE))
                .filter(|&v| v > 1000)
        })
        .unwrap_or(8500);
    let h_milli_in = read_prop_i32(fb_ps, WIA_IPS_MAX_VERTICAL_SIZE)
        .filter(|&v| v > 1000)
        .or_else(|| {
            root_ps
                .and_then(|rps| read_prop_i32(rps, WIA_DPS_VERTICAL_BED_SIZE))
                .filter(|&v| v > 1000)
        })
        .unwrap_or(11700);
    let bed_width_mm = (w_milli_in as f64 / 1000.0) * MM_PER_INCH;
    let bed_height_mm = (h_milli_in as f64 / 1000.0) * MM_PER_INCH;

    let mut supported_dpis = query_supported_dpis(fb_ps);
    if let Some(opt_dpi) = root_ps
        .and_then(|rps| read_prop_i32(rps, WIA_DPS_OPTICAL_XRES))
        .filter(|&d| d >= 100 && d <= 4800)
    {
        supported_dpis.retain(|&d| d <= opt_dpi as u32);
        if supported_dpis.is_empty() {
            supported_dpis.push(300);
        }
    }

    let icc_profile_path = read_prop_string(fb_ps, WIA_IPA_ICM_PROFILE_NAME)
        .or_else(|| root_ps.and_then(|rps| read_prop_string(rps, WIA_IPA_ICM_PROFILE_NAME)))
        .and_then(|name| find_windows_icc_profile(&name));
    let icc_bytes = icc_profile_path
        .as_ref()
        .and_then(|p| std::fs::read(p).ok());

    let display_name = if name.to_ascii_lowercase().contains("(wia)") {
        name
    } else {
        format!("{name} (WIA)")
    };

    let caps = ScannerCapabilities {
        id: format!("wia:{dev_id}"),
        name: display_name,
        vendor,
        backend: BackendKind::WindowsWia,
        bed_width_mm,
        bed_height_mm,
        supported_dpis: supported_dpis.clone(),
        supports_16bit: false,
        icc_profile_path,
        bed_rotated_180: false,
    };
    let _ = init_tx.send(Ok(caps.clone()));

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCmd::Close { reply } => {
                let _ = reply.send(());
                break;
            }
            WorkerCmd::Scan {
                req,
                cancel_ptr,
                progress_tx,
                reply,
            } => {
                let res = perform_wia_scan(
                    root_ps,
                    flatbed,
                    fb_ps,
                    &caps,
                    icc_bytes.as_deref(),
                    &req,
                    cancel_ptr as *const AtomicBool,
                    progress_tx,
                );
                let _ = reply.send(res);
            }
        }
    }

    release_com(fb_ps);
    if let Some(rps) = root_ps {
        release_com(rps);
    }
    release_com(flatbed);
    release_com(root);
    release_com(mgr);
}

fn pick_nearest_dpi(requested: u32, supported: &[u32]) -> u32 {
    if supported.is_empty() {
        return requested.clamp(75, 2400);
    }
    *supported
        .iter()
        .min_by_key(|&&d| (d as i64 - requested as i64).abs())
        .unwrap_or(&requested)
}

#[allow(clippy::too_many_arguments)]
unsafe fn perform_wia_scan(
    root_ps: Option<*mut IWiaPropertyStorage>,
    flatbed: *mut IWiaItem2,
    fb_ps: *mut IWiaPropertyStorage,
    caps: &ScannerCapabilities,
    icc_bytes: Option<&[u8]>,
    req: &ScanRequest,
    cancel: *const AtomicBool,
    progress_tx: mpsc::Sender<f32>,
) -> Result<ScanImage, ScanError> {
    if !cancel.is_null() && (*cancel).load(Ordering::Acquire) {
        return Err(ScanError::Cancelled);
    }

    let rect = req
        .rect_mm
        .clamp_to_bed(caps.bed_width_mm, caps.bed_height_mm)?;
    let chosen_dpi = pick_nearest_dpi(req.dpi, &caps.supported_dpis);

    // Best-effort preview mode hint on root / item.
    let preview_val = if req.preview {
        WIA_PREVIEW_SCAN
    } else {
        WIA_FINAL_SCAN
    };
    if let Some(rps) = root_ps {
        let _ = write_prop_i32(rps, WIA_DPS_PREVIEW, preview_val);
        let _ = write_prop_i32(rps, WIA_DPS_DOCUMENT_HANDLING_SELECT, WIA_FLATBED);
    }
    let _ = write_prop_i32(fb_ps, WIA_DPS_PREVIEW, preview_val);

    // Color intent & 24-bit RGB (or 48-bit if requested and accepted).
    let _ = write_prop_i32(fb_ps, WIA_IPS_CUR_INTENT, WIA_INTENT_IMAGE_TYPE_COLOR);
    let _ = write_prop_i32(fb_ps, WIA_IPA_DATATYPE, WIA_DATA_COLOR);
    let desired_bpp = match req.bit_depth {
        BitDepth::Bits16 => 48,
        BitDepth::Bits8 => 24,
    };
    if write_prop_i32(fb_ps, WIA_IPA_DEPTH, desired_bpp) < 0 && desired_bpp != 24 {
        let _ = write_prop_i32(fb_ps, WIA_IPA_DEPTH, 24);
    }

    // Set DPI before setting pixel extents (WIA recalculates extent ranges on DPI change).
    let _ = write_prop_i32(fb_ps, WIA_IPS_XRES, chosen_dpi as i32);
    let _ = write_prop_i32(fb_ps, WIA_IPS_YRES, chosen_dpi as i32);
    let actual_dpi = read_prop_i32(fb_ps, WIA_IPS_XRES)
        .filter(|&d| d > 0)
        .unwrap_or(chosen_dpi as i32) as f64;

    let ppm = actual_dpi / MM_PER_INCH;
    let max_x_px = (caps.bed_width_mm * ppm).floor().max(16.0) as i32;
    let max_y_px = (caps.bed_height_mm * ppm).floor().max(16.0) as i32;

    let (xpos_min, xpos_max) = read_prop_range(fb_ps, WIA_IPS_XPOS).unwrap_or((0, max_x_px - 1));
    let (ypos_min, ypos_max) = read_prop_range(fb_ps, WIA_IPS_YPOS).unwrap_or((0, max_y_px - 1));
    let (xext_min, xext_max) = read_prop_range(fb_ps, WIA_IPS_XEXTENT).unwrap_or((16, max_x_px));
    let (yext_min, yext_max) = read_prop_range(fb_ps, WIA_IPS_YEXTENT).unwrap_or((16, max_y_px));

    let xpos = ((rect.x_mm * ppm).round() as i32).clamp(xpos_min, xpos_max);
    let ypos = ((rect.y_mm * ppm).round() as i32).clamp(ypos_min, ypos_max);
    let avail_w = (xext_max - xpos).max(xext_min);
    let avail_h = (yext_max - ypos).max(yext_min);
    let xext = ((rect.width_mm * ppm).round() as i32).clamp(xext_min, avail_w);
    let yext = ((rect.height_mm * ppm).round() as i32).clamp(yext_min, avail_h);

    // Reset origin to 0 first so growing extent doesn't momentarily exceed bed bounds on strict drivers.
    let _ = write_prop_i32(fb_ps, WIA_IPS_XPOS, xpos_min);
    let _ = write_prop_i32(fb_ps, WIA_IPS_YPOS, ypos_min);
    let _ = write_prop_i32(fb_ps, WIA_IPS_XEXTENT, xext);
    let _ = write_prop_i32(fb_ps, WIA_IPS_YEXTENT, yext);
    let _ = write_prop_i32(fb_ps, WIA_IPS_XPOS, xpos);
    let _ = write_prop_i32(fb_ps, WIA_IPS_YPOS, ypos);
    // Re-apply extent in case moving origin clipped extent on a driver.
    let _ = write_prop_i32(fb_ps, WIA_IPS_XEXTENT, xext);
    let _ = write_prop_i32(fb_ps, WIA_IPS_YEXTENT, yext);

    let actual_xpos = read_prop_i32(fb_ps, WIA_IPS_XPOS).unwrap_or(xpos).max(0) as f64;
    let actual_ypos = read_prop_i32(fb_ps, WIA_IPS_YPOS).unwrap_or(ypos).max(0) as f64;
    let origin_mm = (actual_xpos / ppm, actual_ypos / ppm);

    // Prefer uncompressed BMP (universal across WIA drivers); fall back to PNG if BMP rejected.
    let _ = write_prop_i32(fb_ps, WIA_IPA_TYMED, TYMED_FILE);
    if write_prop_guid(fb_ps, WIA_IPA_FORMAT, &WIA_IMG_FMT_BMP) < 0 {
        let _ = write_prop_guid(fb_ps, WIA_IPA_FORMAT, &WIA_IMG_FMT_PNG);
    }

    // Query IWiaTransfer and run Download().
    let mut xfer_ptr: *mut c_void = ptr::null_mut();
    let hr = ((*(*flatbed).lp_vtbl).query_interface)(flatbed, &IID_IWIA_TRANSFER, &mut xfer_ptr);
    if hr < 0 || xfer_ptr.is_null() {
        return Err(ScanError::Protocol(format!(
            "WIA QueryInterface(IWiaTransfer) failed (hr=0x{:08X})",
            hr as u32
        )));
    }
    let xfer = xfer_ptr as *mut IWiaTransfer;

    let cb = Box::into_raw(Box::new(TransferCallbackObj {
        lp_vtbl: &TRANSFER_CALLBACK_VTBL,
        ref_count: AtomicU32::new(1),
        cancel,
        progress_tx,
        streams: Mutex::new(Vec::new()),
        last_error: Mutex::new(None),
    }));

    let dl_hr = ((*(*xfer).lp_vtbl).download)(xfer, 0, cb as *mut IWiaTransferCallback);
    release_com(xfer);

    let cancelled = !cancel.is_null() && (*cancel).load(Ordering::Acquire);
    let stream_bytes = {
        let obj = &*cb;
        if cancelled {
            Err(ScanError::Cancelled)
        } else if dl_hr < 0 {
            Err(ScanError::Protocol(format!(
                "WIA Download failed (hr=0x{:08X})",
                dl_hr as u32
            )))
        } else {
            let guard = obj
                .streams
                .lock()
                .map_err(|_| ScanError::Protocol("WIA stream lock poisoned".into()))?;
            if let Some(&stm) = guard.first() {
                extract_stream_bytes(stm)
            } else {
                Err(ScanError::Protocol(
                    "WIA Download completed without producing an image stream".into(),
                ))
            }
        }
    };

    // Release our reference to the COM callback (frees streams & object when refcount hits 0).
    cb_release(cb as *mut IWiaTransferCallback);

    let bytes = stream_bytes?;
    let mut img = decode_wia_image_bytes(&bytes, actual_dpi, origin_mm)?;
    if let Some(icc) = icc_bytes {
        img.icc_profile = Some(icc.to_vec());
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_propvariant_and_propspec_win64_abi() {
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::size_of::<PropSpec>(), 16);
        assert_eq!(std::mem::size_of::<PropVariant>(), 24);
        assert_eq!(std::mem::size_of::<WiaTransferParams>(), 24);
        assert!(is_wia_scanner_device_type(0x0001_0000));
        assert!(is_wia_scanner_device_type(0x0001_0001));
        assert!(!is_wia_scanner_device_type(0x0002_0001));
    }

    #[test]
    fn decodes_24bit_bottom_up_bmp_into_scan_image() {
        // 3x2 24-bit BMP (row stride = 12 bytes, 3 bytes padding per row)
        let w = 3u32;
        let h = 2u32;
        let row_stride = 12usize;
        let pixel_size = row_stride * h as usize;
        let file_size = 54 + pixel_size;
        let mut bmp = vec![0u8; file_size];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        bmp[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());

        // Bottom row (y=1 in output): pixel (0,1) = RGB(10, 20, 30) -> BGR(30, 20, 10)
        bmp[54..57].copy_from_slice(&[30, 20, 10]);
        // Top row (y=0 in output): pixel (2,0) = RGB(200, 150, 100) -> BGR(100, 150, 200)
        bmp[54 + row_stride + 6..54 + row_stride + 9].copy_from_slice(&[100, 150, 200]);

        let img = decode_wia_image_bytes(&bmp, 300.0, (12.5, 25.0)).unwrap();
        assert_eq!(img.width, 3);
        assert_eq!(img.height, 2);
        assert_eq!(img.origin_mm, (12.5, 25.0));
        assert_eq!(img.pixel_rgb_f32(0, 1), [10.0, 20.0, 30.0]);
        assert_eq!(img.pixel_rgb_f32(2, 0), [200.0, 150.0, 100.0]);
    }
}
