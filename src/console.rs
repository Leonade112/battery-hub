//! Zero-mojibake Win32 CLI output helper.
//!
//! - When stdout/stderr is attached to a real console (`GetConsoleMode` succeeds), writes UTF-16
//!   directly via `WriteConsoleW` (immune to CP936/CP65001 code page mismatches).
//! - When stdout/stderr is redirected to a pipe or file (e.g. PowerShell 5.1 `| Out-Host`),
//!   queries `GetConsoleOutputCP()` (falling back to `GetACP()`) and transcodes UTF-8 -> UTF-16
//!   -> target code page via `WideCharToMultiByte` unless the code page is already `CP_UTF8 (65001)`.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Globalization::{CP_UTF8, WideCharToMultiByte};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Console::{
    CONSOLE_MODE, GetConsoleMode, GetConsoleOutputCP, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
    STD_OUTPUT_HANDLE, WriteConsoleW,
};
use windows::core::PCSTR;

/// Encodes a UTF-8 Rust `&str` into raw bytes for the specified Windows code page.
/// - For `CP_UTF8 (65001)` or `0`: returns UTF-8 bytes unchanged.
/// - For any other code page (e.g. `936` GBK): converts UTF-16 via `WideCharToMultiByte`.
pub fn encode_for_codepage(text: &str, codepage: u32) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    if codepage == 0 || codepage == CP_UTF8 {
        return text.as_bytes().to_vec();
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let needed = unsafe { WideCharToMultiByte(codepage, 0, &wide, None, PCSTR::null(), None) };
    if needed <= 0 {
        return text.as_bytes().to_vec();
    }
    let mut out = vec![0u8; needed as usize];
    let written =
        unsafe { WideCharToMultiByte(codepage, 0, &wide, Some(&mut out), PCSTR::null(), None) };
    if written <= 0 {
        return text.as_bytes().to_vec();
    }
    out.truncate(written as usize);
    out
}

/// Ensures the process is attached to the parent console when running CLI commands in a
/// `windows_subsystem = "windows"` Release binary.
pub fn attach_parent_console_if_needed() {
    #[cfg(not(debug_assertions))]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn target_pipe_codepage() -> u32 {
    unsafe {
        let cp = GetConsoleOutputCP();
        if cp != 0 { cp } else { CP_UTF8 }
    }
}

fn write_to_std_handle(std_id: STD_HANDLE, text: &str) {
    let handle = unsafe { GetStdHandle(std_id) };
    let Ok(h) = handle else {
        return;
    };
    if h.is_invalid() || h.0.is_null() {
        return;
    }

    let mut mode = CONSOLE_MODE(0);
    let is_console = unsafe { GetConsoleMode(h, &mut mode).is_ok() };
    if is_console {
        let wide: Vec<u16> = text.encode_utf16().collect();
        if !wide.is_empty() {
            let mut written = 0u32;
            unsafe {
                let _ = WriteConsoleW(h, &wide, Some(&mut written), None);
            }
        }
    } else {
        let cp = target_pipe_codepage();
        let bytes = encode_for_codepage(text, cp);
        write_all_bytes(h, &bytes);
    }
}

fn write_all_bytes(h: HANDLE, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let mut written = 0u32;
        let ok = unsafe { WriteFile(h, Some(bytes), Some(&mut written), None).is_ok() };
        if !ok || written == 0 {
            break;
        }
        bytes = &bytes[(written as usize).min(bytes.len())..];
    }
}

pub fn print_line(line: &str) {
    let mut s = String::with_capacity(line.len() + 2);
    s.push_str(line);
    s.push_str("\r\n");
    write_to_std_handle(STD_OUTPUT_HANDLE, &s);
}

pub fn eprint_line(line: &str) {
    let mut s = String::with_capacity(line.len() + 2);
    s.push_str(line);
    s.push_str("\r\n");
    write_to_std_handle(STD_ERROR_HANDLE, &s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_utf8_and_gbk_cp936_accurately() {
        // UTF-8 passthrough
        let utf8 = encode_for_codepage("电量: 75% 充电中", CP_UTF8);
        assert_eq!(utf8, "电量: 75% 充电中".as_bytes());

        // GBK (CP936): "中文" in GBK is 0xD6 0xD0 0xCE 0xC4
        let gbk = encode_for_codepage("中文", 936);
        assert_eq!(gbk, vec![0xD6, 0xD0, 0xCE, 0xC4]);

        // ASCII + symbols in GBK
        let gbk_ascii = encode_for_codepage("75%", 936);
        assert_eq!(gbk_ascii, b"75%");

        // Empty string
        assert!(encode_for_codepage("", 936).is_empty());
    }
}
