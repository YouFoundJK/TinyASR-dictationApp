use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, PostMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use crate::config::is_modifier_vk;

pub const WM_APP_HOTKEY_DOWN: u32 = WM_APP + 1;
pub const WM_APP_HOTKEY_UP: u32 = WM_APP + 2;
pub const WM_APP_KEY_CAPTURED: u32 = WM_APP + 3;
pub const WM_APP_CONFIRM_KEY: u32 = WM_APP + 4;

const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;

static HOTKEY_VK: AtomicU32 = AtomicU32::new(0x77); // F8
static CAPTURING: AtomicBool = AtomicBool::new(false);
static CONFIRM_ACTIVE: AtomicBool = AtomicBool::new(false);
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static IS_DOWN: AtomicBool = AtomicBool::new(false);
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);

pub struct HotkeyHook;

impl HotkeyHook {
    pub fn install(hwnd: HWND, initial_vk: u32) -> Result<Self, String> {
        TARGET_HWND.store(hwnd as isize, Ordering::SeqCst);
        HOTKEY_VK.store(initial_vk, Ordering::SeqCst);
        CAPTURING.store(false, Ordering::SeqCst);
        CONFIRM_ACTIVE.store(false, Ordering::SeqCst);
        IS_DOWN.store(false, Ordering::SeqCst);

        let hook: HHOOK = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), std::ptr::null_mut(), 0)
        };
        if hook.is_null() {
            return Err("Failed to install global keyboard hook (WH_KEYBOARD_LL)".to_string());
        }
        HOOK_HANDLE.store(hook as isize, Ordering::SeqCst);
        Ok(Self)
    }

    pub fn set_hotkey(vk: u32) {
        HOTKEY_VK.store(vk, Ordering::SeqCst);
        IS_DOWN.store(false, Ordering::SeqCst);
    }

    pub fn set_capturing(enabled: bool) {
        CAPTURING.store(enabled, Ordering::SeqCst);
        if enabled {
            IS_DOWN.store(false, Ordering::SeqCst);
        }
    }

    pub fn set_confirm_active(enabled: bool) {
        CONFIRM_ACTIVE.store(enabled, Ordering::SeqCst);
    }

    pub fn is_confirm_active() -> bool {
        CONFIRM_ACTIVE.load(Ordering::Acquire)
    }
}

impl Drop for HotkeyHook {
    fn drop(&mut self) {
        let raw = HOOK_HANDLE.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                UnhookWindowsHookEx(raw as HHOOK);
            }
        }
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };

        // Never react to our own injected SendInput events.
        if (kb.flags & LLKHF_INJECTED) != 0 {
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
        }

        let msg = wparam as u32;
        let is_down_msg = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up_msg = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        let vk = kb.vkCode;
        let hwnd = TARGET_HWND.load(Ordering::Relaxed) as HWND;

        if CAPTURING.load(Ordering::Relaxed) && is_down_msg {
            CAPTURING.store(false, Ordering::SeqCst);
            let captured = if vk == VK_ESCAPE { 0 } else { vk };
            if !hwnd.is_null() {
                unsafe {
                    PostMessageW(hwnd, WM_APP_KEY_CAPTURED, captured as WPARAM, 0);
                }
            }
            return 1;
        }

        if CONFIRM_ACTIVE.load(Ordering::Relaxed)
            && is_down_msg
            && (vk == VK_RETURN || vk == VK_ESCAPE)
            && !hwnd.is_null()
        {
            CONFIRM_ACTIVE.store(false, Ordering::SeqCst);
            unsafe {
                PostMessageW(
                    hwnd,
                    WM_APP_CONFIRM_KEY,
                    usize::from(vk == VK_RETURN),
                    0,
                );
            }
            return 1;
        }

        let target_vk = HOTKEY_VK.load(Ordering::Relaxed);
        if vk == target_vk && !hwnd.is_null() {
            if is_down_msg {
                if !IS_DOWN.swap(true, Ordering::SeqCst) {
                    unsafe {
                        PostMessageW(hwnd, WM_APP_HOTKEY_DOWN, vk as WPARAM, 0);
                    }
                }
                if !is_modifier_vk(vk) {
                    return 1;
                }
            } else if is_up_msg {
                if IS_DOWN.swap(false, Ordering::SeqCst) {
                    unsafe {
                        PostMessageW(hwnd, WM_APP_HOTKEY_UP, vk as WPARAM, 0);
                    }
                }
                if !is_modifier_vk(vk) {
                    return 1;
                }
            }
        }
    }

    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}
