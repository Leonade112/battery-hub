//! Minimal native Win32 HID enumeration and conflict-free short-lived I/O layer.
//!
//! Design guarantees:
//! - Calls SetupAPI (`SetupDi*`), `hid.dll` (`HidD_*` / `HidP_*`), and `kernel32.dll`
//!   (`CreateFileW` / `WriteFile` / `ReadFile` / `CancelIoEx` / `CloseHandle`) directly via `windows`.
//! - Every communication handle opens with `FILE_SHARE_READ | FILE_SHARE_WRITE` and closes
//!   immediately on `Drop`, never holding vendor HID channels open so official web drivers
//!   (Bibimbap / S-Center / ATK Hub) stay available at all times.
//! - Zero long-lived background threads, zero windows, zero tray resources.

use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetAttributes,
    HidD_GetFeature, HidD_GetHidGuid, HidD_GetInputReport, HidD_GetManufacturerString,
    HidD_GetPreparsedData, HidD_GetProductString, HidD_SetFeature, HidD_SetOutputReport,
    HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

/// Metadata describing one Windows HID top-level collection.
#[derive(Clone, Debug)]
pub struct HidCollection {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub version_number: u16,
    /// USB interface number parsed from `&mi_XX` in the device path, if present.
    pub interface: Option<u8>,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
    pub product: String,
    pub manufacturer: String,
}

impl HidCollection {
    /// Physical USB instance identifier (path prefix up to `#` collection/guid tail),
    /// useful for grouping sibling collections from the same device.
    pub fn instance_prefix(&self) -> &str {
        // Typical Win32 HID path:
        // \\?\hid#vid_3710&pid_5406&mi_01&col05#8&1234&0&0004#{4d1e55b2-...}
        // Group by VID/PID/MI prefix or second '#' segment.
        self.path
            .rsplit_once('#')
            .map(|(head, _)| head)
            .unwrap_or(&self.path)
    }

    /// Groups sibling top-level collections on the SAME physical USB interface
    /// (e.g. Logitech `0xFF00:0x0001` & `0xFF00:0x0002`, or ZOWIE DW `0xFF03` & `0xFF04`)
    /// by stripping `&colNN` and the trailing `&NNNN` collection instance suffix.
    pub fn physical_sibling_key(&self) -> String {
        let lower = self.path.to_ascii_lowercase();
        let parts: Vec<&str> = lower.splitn(4, '#').collect();
        if parts.len() < 4 {
            return lower;
        }
        let mut hw = parts[1].to_string();
        if let Some(col) = hw.find("&col") {
            let end = (col + 6).min(hw.len());
            hw.replace_range(col..end, "");
        }
        let mut inst = parts[2].to_string();
        if let Some(amp) = inst.rfind('&') {
            inst.truncate(amp);
        }
        format!("{hw}#{inst}")
    }
}

/// Errors produced by low-level Win32 HID operations.
#[derive(Debug, Clone)]
pub enum HidError {
    OpenFailed { path: String, win32_err: u32 },
    EventCreateFailed(u32),
    WriteFailed(u32),
    ReadFailed(u32),
    FeatureFailed(u32),
    InvalidReportLength,
    Timeout,
}

impl fmt::Display for HidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenFailed { path, win32_err } => {
                write!(f, "CreateFileW failed (err={win32_err}) for {path}")
            }
            Self::EventCreateFailed(e) => write!(f, "CreateEventW failed (err={e})"),
            Self::WriteFailed(e) => write!(f, "HID write failed (err={e})"),
            Self::ReadFailed(e) => write!(f, "HID read failed (err={e})"),
            Self::FeatureFailed(e) => write!(f, "HID feature transfer failed (err={e})"),
            Self::InvalidReportLength => write!(f, "collection does not support requested report"),
            Self::Timeout => write!(f, "HID I/O timed out"),
        }
    }
}

/// Opens a Win32 HID handle with shared read/write access so official web drivers remain unblocked.
fn open_raw(path: &str, desired_access: u32, overlapped: bool) -> Result<HANDLE, HidError> {
    let flags = if overlapped {
        FILE_FLAG_OVERLAPPED
    } else {
        FILE_FLAGS_AND_ATTRIBUTES(0)
    };
    let wide_path = HSTRING::from(path);
    let handle = unsafe {
        CreateFileW(
            &wide_path,
            desired_access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    };
    match handle {
        Ok(h) if !h.is_invalid() => Ok(h),
        _ => {
            let err = unsafe { GetLastError().0 };
            Err(HidError::OpenFailed {
                path: path.to_string(),
                win32_err: err,
            })
        }
    }
}

/// Converts a NUL-terminated UTF-16 buffer into a trimmed Rust `String`.
fn utf16_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

/// Parses `&mi_XX` (hexadecimal USB interface index) from a Windows HID device path.
fn parse_interface_from_path(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find("&mi_")?;
    let rest = &lower[idx + 4..];
    let hex_len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
    if hex_len == 0 {
        return None;
    }
    u8::from_str_radix(&rest[..hex_len], 16).ok()
}

/// Enumerates all currently present HID top-level collections using SetupAPI and `hid.dll`.
/// Each metadata handle is opened with zero access (`0`) and closed immediately.
pub fn enumerate_hid() -> Vec<HidCollection> {
    let mut collections = Vec::new();
    unsafe {
        let guid = HidD_GetHidGuid();
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return collections;
        };

        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };

        let mut index = 0u32;
        while SetupDiEnumDeviceInterfaces(dev_info, None, &guid, index, &mut iface_data).is_ok() {
            index += 1;

            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required == 0 {
                continue;
            }

            // Allocate a u32-aligned buffer for the variable-length detail struct.
            let mut detail_buf = vec![0u32; (required as usize).div_ceil(4)];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required,
                None,
                None,
            )
            .is_err()
            {
                continue;
            }

            let path = PCWSTR((*detail_ptr).DevicePath.as_ptr())
                .to_string()
                .unwrap_or_default();
            if path.is_empty() {
                continue;
            }

            // Open with desired_access = 0 (metadata-only, works even on system-exclusive mice).
            let Ok(handle) = open_raw(&path, 0, false) else {
                continue;
            };

            let mut attrs = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let has_attrs = HidD_GetAttributes(handle, &mut attrs);

            let mut usage_page = 0u16;
            let mut usage = 0u16;
            let mut input_len = 0u16;
            let mut output_len = 0u16;
            let mut feature_len = 0u16;

            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if HidD_GetPreparsedData(handle, &mut preparsed) {
                let mut caps = HIDP_CAPS::default();
                if HidP_GetCaps(preparsed, &mut caps).is_ok() {
                    usage_page = caps.UsagePage;
                    usage = caps.Usage;
                    input_len = caps.InputReportByteLength;
                    output_len = caps.OutputReportByteLength;
                    feature_len = caps.FeatureReportByteLength;
                }
                let _ = HidD_FreePreparsedData(preparsed);
            }

            let mut prod_buf = [0u16; 128];
            let product = if HidD_GetProductString(
                handle,
                prod_buf.as_mut_ptr() as *mut c_void,
                ((prod_buf.len() - 1) * 2) as u32,
            ) {
                utf16_buf_to_string(&prod_buf)
            } else {
                String::new()
            };

            let mut mfg_buf = [0u16; 128];
            let manufacturer = if HidD_GetManufacturerString(
                handle,
                mfg_buf.as_mut_ptr() as *mut c_void,
                ((mfg_buf.len() - 1) * 2) as u32,
            ) {
                utf16_buf_to_string(&mfg_buf)
            } else {
                String::new()
            };

            let _ = CloseHandle(handle);

            if !has_attrs {
                continue;
            }

            let interface = parse_interface_from_path(&path);
            collections.push(HidCollection {
                path,
                vid: attrs.VendorID,
                pid: attrs.ProductID,
                version_number: attrs.VersionNumber,
                interface,
                usage_page,
                usage,
                input_len,
                output_len,
                feature_len,
                product,
                manufacturer,
            });
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    collections
}

/// RAII wrapper around a Win32 manual-reset event handle.
struct WinEvent(HANDLE);

impl WinEvent {
    fn new() -> Result<Self, HidError> {
        unsafe {
            CreateEventW(None, true, false, PCWSTR::null())
                .map(Self)
                .map_err(|_| HidError::EventCreateFailed(GetLastError().0))
        }
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Short-lived Win32 HID handle. Always closes via `CloseHandle` on `Drop`.
pub struct HidHandle {
    handle: HANDLE,
    overlapped: bool,
    input_len: usize,
    output_len: usize,
    feature_len: usize,
}

impl HidHandle {
    /// Opens a HID collection for overlapped read/write I/O.
    pub fn open_rw(coll: &HidCollection) -> Result<Self, HidError> {
        let handle = open_raw(&coll.path, GENERIC_READ.0 | GENERIC_WRITE.0, true)?;
        Ok(Self {
            handle,
            overlapped: true,
            input_len: usize::from(coll.input_len),
            output_len: usize::from(coll.output_len),
            feature_len: usize::from(coll.feature_len),
        })
    }

    /// Opens an input-only HID collection for overlapped read I/O (e.g. ZOWIE DW/U2 `0xFF04`).
    pub fn open_read_only(coll: &HidCollection) -> Result<Self, HidError> {
        let handle = open_raw(&coll.path, GENERIC_READ.0, true)?;
        Ok(Self {
            handle,
            overlapped: true,
            input_len: usize::from(coll.input_len),
            output_len: usize::from(coll.output_len),
            feature_len: usize::from(coll.feature_len),
        })
    }

    /// Opens an output-only HID collection for overlapped write I/O (e.g. ZOWIE DW/U2 `0xFF03`).
    pub fn open_write_only(coll: &HidCollection) -> Result<Self, HidError> {
        let handle = open_raw(&coll.path, GENERIC_WRITE.0, true)?;
        Ok(Self {
            handle,
            overlapped: true,
            input_len: usize::from(coll.input_len),
            output_len: usize::from(coll.output_len),
            feature_len: usize::from(coll.feature_len),
        })
    }

    /// Opens a HID collection with zero access (`0`), sufficient for Feature report queries.
    pub fn open_feature_only(coll: &HidCollection) -> Result<Self, HidError> {
        let handle = open_raw(&coll.path, 0, false)?;
        Ok(Self {
            handle,
            overlapped: false,
            input_len: usize::from(coll.input_len),
            output_len: usize::from(coll.output_len),
            feature_len: usize::from(coll.feature_len),
        })
    }

    /// Opens a HID collection for Feature report I/O (`open_rw` first with shared read/write,
    /// falling back to zero-access `open_feature_only` if exclusive mouse filters reject RW).
    pub fn open_feature(coll: &HidCollection) -> Result<Self, HidError> {
        Self::open_rw(coll).or_else(|_| Self::open_feature_only(coll))
    }

    /// Returns the collection's Input report length in bytes (including leading Report ID).
    pub fn input_len(&self) -> usize {
        self.input_len
    }

    /// Returns the collection's Output report length in bytes (including leading Report ID).
    pub fn output_len(&self) -> usize {
        self.output_len
    }

    /// Returns the collection's Feature report length in bytes (including leading Report ID).
    pub fn feature_len(&self) -> usize {
        self.feature_len
    }

    /// Discards any stale queued input reports on this handle.
    pub fn flush(&self) {
        unsafe {
            let _ = HidD_FlushQueue(self.handle);
        }
    }

    /// Waits for an overlapped I/O operation, safely cancelling and draining kernel completion
    /// on timeout before the caller's stack buffer/OVERLAPPED are released.
    fn wait_overlapped(
        &self,
        ov: &mut OVERLAPPED,
        event: &WinEvent,
        timeout_ms: u32,
    ) -> Result<usize, HidError> {
        let mut transferred = 0u32;
        unsafe {
            if timeout_ms > 0 && WaitForSingleObject(event.0, timeout_ms) == WAIT_OBJECT_0 {
                return GetOverlappedResult(self.handle, ov, &mut transferred, false)
                    .map(|_| transferred as usize)
                    .map_err(|_| HidError::ReadFailed(GetLastError().0));
            }
            let _ = CancelIoEx(self.handle, Some(ov as *const OVERLAPPED));
            match GetOverlappedResult(self.handle, ov, &mut transferred, true) {
                Ok(()) => Ok(transferred as usize),
                Err(e) if e.code() == ERROR_OPERATION_ABORTED.to_hresult() => {
                    Err(HidError::Timeout)
                }
                Err(_) => Err(HidError::Timeout),
            }
        }
    }

    /// Writes an output report (`data[0]` = Report ID). Zero-pads to `output_len`.
    /// Falls back to `HidD_SetOutputReport` if `WriteFile` is rejected by a driver without an OUT pipe.
    pub fn write_report(&self, data: &[u8], timeout_ms: u32) -> Result<(), HidError> {
        if !self.overlapped || self.output_len == 0 || data.is_empty() {
            return Err(HidError::InvalidReportLength);
        }
        let mut buf = vec![0u8; self.output_len];
        let copy_len = data.len().min(self.output_len);
        buf[..copy_len].copy_from_slice(&data[..copy_len]);

        let event = WinEvent::new()?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };

        let write_result = unsafe { WriteFile(self.handle, Some(&buf), None, Some(&mut ov)) };
        if write_result.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                // Fallback for HID interfaces without an interrupt OUT endpoint.
                let ok = unsafe {
                    HidD_SetOutputReport(
                        self.handle,
                        buf.as_ptr() as *const c_void,
                        buf.len() as u32,
                    )
                };
                return if ok {
                    Ok(())
                } else {
                    Err(HidError::WriteFailed(err.0))
                };
            }
        }
        self.wait_overlapped(&mut ov, &event, timeout_ms)
            .map(|_| ())
    }

    /// Reads one raw input report (preserving leading Report ID byte `buf[0]`).
    pub fn read_report(&self, timeout_ms: u32) -> Result<Vec<u8>, HidError> {
        if !self.overlapped || self.input_len == 0 {
            return Err(HidError::InvalidReportLength);
        }
        let mut buf = vec![0u8; self.input_len];
        let event = WinEvent::new()?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };

        let read_result = unsafe { ReadFile(self.handle, Some(&mut buf), None, Some(&mut ov)) };
        if read_result.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(HidError::ReadFailed(err.0));
            }
        }

        let got = self.wait_overlapped(&mut ov, &event, timeout_ms)?;
        buf.truncate(got);
        Ok(buf)
    }

    /// Sends one output report and reads matching input reports until `matcher` accepts or timeout expires.
    pub fn transact<T>(
        &self,
        request: &[u8],
        timeout_ms: u64,
        mut matcher: impl FnMut(&[u8]) -> Option<T>,
    ) -> Result<T, HidError> {
        self.flush();
        self.write_report(request, 500)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(HidError::Timeout);
            }
            let remaining_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            let frame = self.read_report(remaining_ms.max(1))?;
            if let Some(parsed) = matcher(&frame) {
                return Ok(parsed);
            }
        }
    }

    /// Sends a HID Feature report (`data[0]` = Report ID).
    pub fn set_feature(&self, data: &[u8]) -> Result<(), HidError> {
        if self.feature_len == 0 || data.is_empty() {
            return Err(HidError::InvalidReportLength);
        }
        let mut buf = vec![0u8; self.feature_len];
        let copy_len = data.len().min(self.feature_len);
        buf[..copy_len].copy_from_slice(&data[..copy_len]);
        let ok = unsafe {
            HidD_SetFeature(self.handle, buf.as_ptr() as *const c_void, buf.len() as u32)
        };
        if ok {
            Ok(())
        } else {
            Err(HidError::FeatureFailed(unsafe { GetLastError().0 }))
        }
    }

    /// Reads a HID Feature report (`out[0]` = Report ID).
    pub fn get_feature(&self, report_id: u8) -> Result<Vec<u8>, HidError> {
        if self.feature_len == 0 {
            return Err(HidError::InvalidReportLength);
        }
        let mut buf = vec![0u8; self.feature_len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetFeature(
                self.handle,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
            )
        };
        if ok {
            Ok(buf)
        } else {
            Err(HidError::FeatureFailed(unsafe { GetLastError().0 }))
        }
    }

    /// Reads an Input report via control-pipe `GET_REPORT(Input)` (`HidD_GetInputReport`),
    /// padded to the collection's `input_len` (`out[0]` = Report ID). Required by Rapoo `0xBA`.
    pub fn get_input_report(&self, report_id: u8) -> Result<Vec<u8>, HidError> {
        if self.input_len == 0 {
            return Err(HidError::InvalidReportLength);
        }
        let mut buf = vec![0u8; self.input_len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetInputReport(
                self.handle,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
            )
        };
        if ok {
            Ok(buf)
        } else {
            Err(HidError::ReadFailed(unsafe { GetLastError().0 }))
        }
    }
}

impl Drop for HidHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mi_interface_index() {
        let p = r"\\?\hid#vid_3710&pid_5406&mi_01&col05#8&1234&0&0004#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(parse_interface_from_path(p), Some(1));

        let p2 = r"\\?\hid#vid_395a&pid_000e&mi_02#7&abc#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(parse_interface_from_path(p2), Some(2));

        let p3 = r"\\?\hid#vid_373b&pid_11d9#7&abc#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(parse_interface_from_path(p3), None);
    }
}
