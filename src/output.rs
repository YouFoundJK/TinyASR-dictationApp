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
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, SendInput, VK_CONTROL, VK_MEDIA_PLAY_PAUSE, VK_RETURN, VK_SHIFT,
};

use crate::config::OutputMode;

const CF_UNICODETEXT: u32 = 13;
const VK_A: u16 = 0x41;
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
    let inputs = [
        make_key_input(VK_MEDIA_PLAY_PAUSE, 0, KEYEVENTF_EXTENDEDKEY),
        make_key_input(VK_MEDIA_PLAY_PAUSE, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err("SendInput failed for VK_MEDIA_PLAY_PAUSE".to_string());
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
