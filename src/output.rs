use std::mem::size_of;
use std::ptr;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, SendInput, VK_CONTROL, VK_ESCAPE,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_RETURN, VK_SHIFT,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
};

use crate::config::OutputMode;
use crate::win_util::query_process_image_path;

const CF_UNICODETEXT: u32 = 13;
const VK_A: u16 = 0x41;
const VK_C: u16 = 0x43;
const VK_V: u16 = 0x56;

#[allow(dead_code)]
pub fn deliver_text(text: &str, mode: OutputMode) -> Result<(), String> {
    deliver_text_ex(text, mode, false)
}

pub fn deliver_text_ex(text: &str, mode: OutputMode, leading_space: bool) -> Result<(), String> {
    let trimmed = text.trim_matches([' ', '\t', '\r']);
    if trimmed.is_empty() {
        return Ok(());
    }

    let owned;
    let payload = if leading_space && mode != OutputMode::Clipboard && !trimmed.starts_with('\n') {
        owned = format!(" {trimmed}");
        owned.as_str()
    } else {
        trimmed
    };

    match mode {
        OutputMode::Clipboard => set_clipboard_text(payload),
        OutputMode::AutoPaste => {
            let saved = get_clipboard_text();
            set_clipboard_text(payload)?;
            // Small pause so Windows clipboard viewers settle before Ctrl+V.
            thread::sleep(Duration::from_millis(20));
            send_ctrl_v()?;
            thread::sleep(Duration::from_millis(90));
            if let Some(prev) = saved {
                let _ = set_clipboard_text(&prev);
            }
            Ok(())
        }
        OutputMode::SendInput => send_unicode_text(payload),
    }
}

pub fn send_media_play_pause() -> Result<(), String> {
    send_extended_key(VK_MEDIA_PLAY_PAUSE)
}

pub fn send_media_next() -> Result<(), String> {
    send_extended_key(VK_MEDIA_NEXT_TRACK)
}

pub fn send_media_prev() -> Result<(), String> {
    send_extended_key(VK_MEDIA_PREV_TRACK)
}

pub fn set_clipboard_text_pub(text: &str) -> Result<(), String> {
    set_clipboard_text(text)
}

/// Copies the currently selected text in the foreground window without clobbering the user's clipboard.
pub fn copy_selection_text() -> Result<String, String> {
    let saved = get_clipboard_text();
    let _ = set_clipboard_text("");
    send_hotkey(&[VK_CONTROL], VK_C)?;
    thread::sleep(Duration::from_millis(85));
    let copied = get_clipboard_text().unwrap_or_default();
    if let Some(prev) = saved {
        let _ = set_clipboard_text(&prev);
    }
    if copied.trim().is_empty() {
        return Err("No selected text captured.".to_string());
    }
    Ok(copied)
}

pub fn send_volume_mute() -> Result<(), String> {
    send_extended_key(VK_VOLUME_MUTE)
}

pub fn send_volume_steps(up: bool, steps: u32) -> Result<(), String> {
    let vk = if up { VK_VOLUME_UP } else { VK_VOLUME_DOWN };
    let count = steps.clamp(1, 50) as usize;
    let mut inputs = Vec::with_capacity(count * 2);
    for _ in 0..count {
        inputs.push(make_key_input(vk, 0, KEYEVENTF_EXTENDEDKEY));
        inputs.push(make_key_input(vk, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for volume keys".to_string());
    }
    Ok(())
}

pub fn send_enter() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_RETURN, 0, 0),
        make_key_input(VK_RETURN, 0, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for Enter".to_string());
    }
    Ok(())
}

pub fn send_escape() -> Result<(), String> {
    let inputs = [
        make_key_input(VK_ESCAPE, 0, 0),
        make_key_input(VK_ESCAPE, 0, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for Escape".to_string());
    }
    Ok(())
}

fn send_extended_key(vk: u16) -> Result<(), String> {
    let inputs = [
        make_key_input(vk, 0, KEYEVENTF_EXTENDEDKEY),
        make_key_input(vk, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for extended media key".to_string());
    }
    Ok(())
}

fn open_clipboard_retry() -> Result<(), String> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("Could not open Windows clipboard".to_string())
}

fn get_clipboard_text() -> Option<String> {
    if open_clipboard_retry().is_err() {
        return None;
    }
    let result = unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            None
        } else {
            let ptr = GlobalLock(handle as _) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                GlobalUnlock(handle as _);
                Some(text)
            }
        }
    };
    unsafe {
        CloseClipboard();
    }
    result
}

fn set_clipboard_text(text: &str) -> Result<(), String> {
    open_clipboard_retry()?;
    let res = unsafe {
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return Err("EmptyClipboard failed".to_string());
        }

        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * size_of::<u16>();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return Err("GlobalAlloc failed".to_string());
        }

        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("GlobalLock failed".to_string());
        }

        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        GlobalUnlock(hmem);

        if SetClipboardData(CF_UNICODETEXT, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("SetClipboardData failed".to_string());
        }

        CloseClipboard();
        Ok(())
    };
    res
}

fn make_key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_ctrl_v() -> Result<(), String> {
    send_hotkey(&[VK_CONTROL], VK_V)
}

pub fn send_ctrl_a() -> Result<(), String> {
    send_hotkey(&[VK_CONTROL], VK_A)
}

pub fn send_hotkey(modifiers: &[u16], key_vk: u16) -> Result<(), String> {
    let mut inputs = Vec::with_capacity((modifiers.len() + 1) * 2);
    for &m in modifiers {
        inputs.push(make_key_input(m, 0, 0));
    }
    inputs.push(make_key_input(key_vk, 0, 0));
    inputs.push(make_key_input(key_vk, 0, KEYEVENTF_KEYUP));
    for &m in modifiers.iter().rev() {
        inputs.push(make_key_input(m, 0, KEYEVENTF_KEYUP));
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for hotkey".to_string());
    }
    Ok(())
}

fn send_unicode_text(text: &str) -> Result<(), String> {
    let mut inputs = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        if unit == b'\r' as u16 {
            continue;
        }
        if unit == b'\n' as u16 {
            // Shift+Enter inserts a newline without submitting chat prompts (Slack, Discord, Antigravity, etc.).
            inputs.push(make_key_input(VK_SHIFT, 0, 0));
            inputs.push(make_key_input(VK_RETURN, 0, 0));
            inputs.push(make_key_input(VK_RETURN, 0, KEYEVENTF_KEYUP));
            inputs.push(make_key_input(VK_SHIFT, 0, KEYEVENTF_KEYUP));
        } else {
            inputs.push(make_key_input(0, unit, KEYEVENTF_UNICODE));
            inputs.push(make_key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    }
    if inputs.is_empty() {
        return Ok(());
    }

    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed while typing Unicode text".to_string());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusKind {
    TextInput,
    NonText,
    Unknown,
}

pub fn classify_focus_names(
    has_caret: bool,
    focus_class: &str,
    fg_class: &str,
    process_name: &str,
) -> FocusKind {
    if has_caret {
        return FocusKind::TextInput;
    }
    let focus_lower = focus_class.to_ascii_lowercase();
    if focus_lower.starts_with("edit") || focus_lower.starts_with("richedit") {
        return FocusKind::TextInput;
    }
    match fg_class {
        "ConsoleWindowClass"
        | "CASCADIA_HOSTING_WINDOW_CLASS"
        | "mintty"
        | "VirtualConsoleClass"
        | "TinyJarvisPaletteWnd" => return FocusKind::TextInput,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "CabinetWClass" => {
            return FocusKind::NonText;
        }
        _ => {}
    }
    let proc_lower = process_name.to_ascii_lowercase();
    if proc_lower == "flow.launcher.exe" {
        return FocusKind::TextInput;
    }
    if matches!(
        proc_lower.as_str(),
        "vlc.exe"
            | "mpv.exe"
            | "wmplayer.exe"
            | "video.ui.exe"
            | "microsoft.photos.exe"
            | "photosapp.exe"
            | "spotify.exe"
    ) {
        return FocusKind::NonText;
    }
    FocusKind::Unknown
}

fn window_class_name(hwnd: windows_sys::Win32::Foundation::HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn process_file_name(pid: u32) -> String {
    query_process_image_path(pid)
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
        .unwrap_or_default()
}

pub fn detect_focus_kind() -> FocusKind {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return FocusKind::NonText;
        }
        let mut pid: u32 = 0;
        let tid = GetWindowThreadProcessId(fg, &mut pid);
        let mut gui: GUITHREADINFO = std::mem::zeroed();
        gui.cbSize = size_of::<GUITHREADINFO>() as u32;
        let (has_caret, focus_class) = if GetGUIThreadInfo(tid, &mut gui) != 0 {
            (!gui.hwndCaret.is_null(), window_class_name(gui.hwndFocus))
        } else {
            (false, String::new())
        };
        let fg_class = window_class_name(fg);
        let proc_name = process_file_name(pid);
        classify_focus_names(has_caret, &focus_class, &fg_class, &proc_name)
    }
}

pub fn last_user_input_tick() -> Option<u32> {
    unsafe {
        let mut info: LASTINPUTINFO = std::mem::zeroed();
        info.cbSize = size_of::<LASTINPUTINFO>() as u32;
        if GetLastInputInfo(&mut info) != 0 {
            Some(info.dwTime)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_focus_windows_conservatively() {
        assert_eq!(
            classify_focus_names(true, "", "SomeApp", "app.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "Edit", "Notepad", "notepad.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "RichEditD2DPT", "Notepad", "notepad.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "", "CASCADIA_HOSTING_WINDOW_CLASS", "WindowsTerminal.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "", "HwndWrapper[Flow.Launcher;;]", "Flow.Launcher.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "", "TinyJarvisPaletteWnd", "tinyjarvis.exe"),
            FocusKind::TextInput
        );
        assert_eq!(
            classify_focus_names(false, "", "Progman", "explorer.exe"),
            FocusKind::NonText
        );
        assert_eq!(
            classify_focus_names(false, "DirectUIHWND", "CabinetWClass", "explorer.exe"),
            FocusKind::NonText
        );
        assert_eq!(
            classify_focus_names(false, "", "Qt5QWindowIcon", "vlc.exe"),
            FocusKind::NonText
        );
        assert_eq!(
            classify_focus_names(false, "", "Chrome_WidgetWin_1", "chrome.exe"),
            FocusKind::Unknown
        );
        assert_eq!(
            classify_focus_names(false, "", "Chrome_WidgetWin_1", "Code.exe"),
            FocusKind::Unknown
        );
    }
}
