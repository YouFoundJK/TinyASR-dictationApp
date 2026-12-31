//! Shared Win32, theming, process inspection, path, and URL utilities (SSOT).

use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::Foundation::{COLORREF, CloseHandle, HWND};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{CreateFontW, HFONT};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DARK_BG_COLOR: COLORREF = 0x0022_1E1E; // rgb(0x1E, 0x1E, 0x22)
pub const DARK_CTRL_COLOR: COLORREF = 0x002C_2626; // rgb(0x26, 0x26, 0x2C)
pub const DARK_TEXT_COLOR: COLORREF = 0x00F5_F2F0; // rgb(0xF0, 0xF2, 0xF5)

#[inline]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn exe_sibling_path(file_name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        return dir.join(file_name);
    }
    PathBuf::from(file_name)
}

pub fn is_windows_dark_mode() -> bool {
    let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value_name = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            &mut data as *mut u32 as *mut _,
            &mut size,
        )
    };
    status == 0 && data == 0
}

pub fn apply_window_theme(hwnd: HWND, dark: bool) {
    let flag: i32 = if dark { 1 } else { 0 };
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &flag as *const i32 as *const _,
            size_of::<i32>() as u32,
        );
        if hr != 0 {
            // Fallback for older Windows 10 builds (1809-1909).
            DwmSetWindowAttribute(
                hwnd,
                19,
                &flag as *const i32 as *const _,
                size_of::<i32>() as u32,
            );
        }
    }
}

pub fn apply_control_theme(ctrl: HWND, dark: bool) {
    unsafe {
        if dark {
            let theme = wide("DarkMode_Explorer");
            SetWindowTheme(ctrl, theme.as_ptr(), ptr::null());
        } else {
            SetWindowTheme(ctrl, ptr::null(), ptr::null());
        }
    }
}

pub fn create_ui_font(height: i32, weight: i32) -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            face.as_ptr(),
        )
    }
}

pub fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(proc);
        if ok == 0 || len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

pub fn foreground_process_path() -> Option<PathBuf> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        query_process_image_path(pid)
    }
}

/// Expands `%VAR%` placeholders using the process environment (leaving unknown vars intact).
pub fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(rel_end) = after_start.find('%') {
            let name = &after_start[..rel_end];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
                && let Some(val) = std::env::var_os(name)
            {
                out.push_str(&val.to_string_lossy());
                rest = &after_start[rel_end + 1..];
                continue;
            }
            out.push('%');
            rest = after_start;
        } else {
            out.push('%');
            rest = after_start;
        }
    }
    out.push_str(rest);
    out
}

/// RFC 3986 percent-encoding for URL query parameters.
pub fn percent_encode_url(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Opens a URL, file path, folder, executable, or Windows URI scheme (`ms-settings:`, `ms-clock:`)
/// directly via `ShellExecuteW` without spawning an intermediate console window.
pub fn shell_open(target: &str, args: Option<&str>) -> Result<(), String> {
    let op = wide("open");
    let t = wide(target);
    let a = args.map(wide);
    let a_ptr = a.as_ref().map_or(ptr::null(), |v| v.as_ptr());
    let ret = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            t.as_ptr(),
            a_ptr,
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret as isize) <= 32 {
        return Err(format!(
            "Failed to open \"{target}\" (ShellExecuteW code {})",
            ret as isize
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_known_env_vars_and_preserves_unknown() {
        let userprofile = std::env::var("USERPROFILE").unwrap_or_default();
        if !userprofile.is_empty() {
            assert_eq!(
                expand_env_vars("%USERPROFILE%\\Downloads"),
                format!("{userprofile}\\Downloads")
            );
        }
        assert_eq!(
            expand_env_vars("%DEFINITELY_MISSING_TINYASR_VAR_123%\\x"),
            "%DEFINITELY_MISSING_TINYASR_VAR_123%\\x"
        );
        assert_eq!(expand_env_vars("100% done"), "100% done");
    }

    #[test]
    fn percent_encodes_query_strings_rfc3986() {
        assert_eq!(
            percent_encode_url("rust async & await+100%?"),
            "rust%20async%20%26%20await%2B100%25%3F"
        );
        assert_eq!(percent_encode_url("AZaz09-_.~"), "AZaz09-_.~");
        assert_eq!(percent_encode_url("café"), "caf%C3%A9");
    }
}
