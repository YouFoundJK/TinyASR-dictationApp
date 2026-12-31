use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateBitmap,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW,
    Ellipse, EndPaint, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID,
    RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, CreateIconIndirect, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, ES_MULTILINE, ES_READONLY, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, HMENU,
    HWND_TOPMOST, ICON_BIG, ICON_SMALL, ICONINFO, IDC_ARROW, KillTimer, LWA_ALPHA, LoadCursorW,
    MENU_ITEM_FLAGS, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostQuitMessage,
    RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_PAINT, WM_RBUTTONUP,
    WM_SETFONT, WM_SETICON, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_GROUP, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::audio::Recorder;
use crate::config::{Config, LauncherBackend, OutputMode, TalkMode, lang_display_name, vk_to_name};
use crate::debug_log::{DebugLogLevel, DebugLogger};
use crate::earcon::{EarconKind, play_earcon};
use crate::engine::{
    EngineCmd, HF_STATE_SPEECH_END, HF_STATE_SPEECH_START, PendingConfirm, STATUS_ARM_HANDS_FREE,
    STATUS_DISARM_HANDS_FREE, STATUS_ERROR, STATUS_SHOW_VOICE_COMMANDS, TranscribeSource,
    WM_APP_CONFIRM_REQ, WM_APP_HF_STATE, WM_APP_STATUS,
};
use crate::handsfree::{HandsFreeHandle, HandsFreeRuntimeCfg};
use crate::helper_client::{TtsController, emit_voice_cmd_audio, spawn_palette_ui};
use crate::hotkey::{
    HotkeyHook, WM_APP_CONFIRM_KEY, WM_APP_HOTKEY_DOWN, WM_APP_HOTKEY_UP, WM_APP_KEY_CAPTURED,
};
use crate::launcher::{LauncherHotkey, execute_native_action, spoken_confirmation_for};
use crate::win_util::{
    DARK_BG_COLOR, DARK_CTRL_COLOR, DARK_TEXT_COLOR, apply_control_theme, apply_window_theme,
    create_ui_font, is_windows_dark_mode, rgb, wide,
};

const WM_APP_TRAY: u32 = WM_APP + 10;
const HOTKEY_ID_PALETTE: i32 = 42;

// Tray menu IDs
const IDM_SETTINGS: usize = 1001;
const IDM_EXIT: usize = 1002;
const IDM_TALK_HOLD: usize = 1010;
const IDM_TALK_TOGGLE: usize = 1011;
const IDM_OUT_AUTOPASTE: usize = 1030;
const IDM_OUT_SENDINPUT: usize = 1031;
const IDM_OUT_CLIPBOARD: usize = 1032;
const IDM_SMART_FORMAT: usize = 1040;
const IDM_VOICE_COMMANDS: usize = 1041;
const IDM_HANDS_FREE: usize = 1042;
const IDM_AUTO_PAUSE: usize = 1043;
const IDM_DEBUG_OFF: usize = 1044;
const IDM_FLOW_LAUNCHER: usize = 1045;
const IDM_EDIT_COMMANDS: usize = 1046;
const IDM_RESULT_PILL: usize = 1047;
const IDM_DEBUG_STATS: usize = 1048;
const IDM_DEBUG_FULL: usize = 1049;
const IDM_OPEN_PALETTE: usize = 1050;
const IDM_TTS_CONFIRM: usize = 1051;
const IDM_LANG_BASE: usize = 1100;

// Settings dialog control IDs
const IDC_HOTKEY_EDIT: isize = 2001;
const IDC_HOTKEY_CHANGE: isize = 2002;
const IDC_TALK_HOLD: isize = 2003;
const IDC_TALK_TOGGLE: isize = 2004;
const IDC_LANG_COMBO: isize = 2005;
const IDC_OUT_COMBO: isize = 2006;
const IDC_SMART_FORMAT: isize = 2009;
const IDC_AUTO_PAUSE: isize = 2010;
const IDC_DEBUG_COMBO: isize = 2011;
const IDC_FLOW_LAUNCHER: isize = 2012;
const IDC_RESULT_PILL: isize = 2013;
const IDC_TTS_CONFIRM: isize = 2014;
const IDC_BTN_SAVE: isize = 2007;
const IDC_BTN_CANCEL: isize = 2008;

// Help window control IDs
const IDC_HELP_EDIT: isize = 2101;
const IDC_HELP_CLOSE: isize = 2102;

const BST_CHECKED: usize = 1;
const COLOR_BTNFACE_BRUSH: isize = 15 + 1;

// Floating dictation pill dimensions & animation
const PILL_W: i32 = 152;
const PILL_TOAST_W: i32 = 300;
const PILL_CONFIRM_W: i32 = 390;
const PILL_LLM_W: i32 = 400;
const PILL_H: i32 = 34;
const TIMER_ANIM_ID: usize = 1;
const TIMER_ANIM_MS: u32 = 50;
const TIMER_TOAST_ID: usize = 2;
const TIMER_STATS_ID: usize = 3;
const TIMER_STATS_MS: u32 = 10 * 60 * 1000; // 10 minutes
const TOAST_MS_NORMAL: u32 = 1800;
const TOAST_MS_ERROR: u32 = 2500;
const TOAST_MS_LLM: u32 = 5000;
const TOAST_MS_CONFIRM: u32 = 6500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastKind {
    Command,
    Transcript,
    Error,
    Confirm,
    Llm,
}

const TRAY_ICON_ID: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppStatus {
    Idle,
    Recording,
    Transcribing,
}

#[derive(Clone, Copy)]
enum IconGlyph {
    Mic { fg: (u8, u8, u8), accent: (u8, u8, u8) },
    Dots { fg: (u8, u8, u8) },
}

struct AppState {
    config: Config,
    models_dir: PathBuf,
    lang_options: Vec<String>,
    status: AppStatus,
    anim_tick: u32,
    bar_levels: [f32; 4],
    toast: Option<(ToastKind, String)>,
    pill_cur_w: i32,
    recorder: Option<Recorder>,
    hands_free: Option<HandsFreeHandle>,
    hf_speaking: bool,
    manual_from_hf: bool,
    notify_hwnd: Arc<AtomicIsize>,
    debug_logger: Arc<DebugLogger>,
    pending_hf_jobs: Arc<AtomicUsize>,
    chatter_strikes: Arc<AtomicUsize>,
    tts: Arc<TtsController>,
    pending_confirm: Option<PendingConfirm>,
    palette_hotkey_registered: bool,
    worker_tx: Sender<EngineCmd>,
    hinstance: HINSTANCE,
    main_hwnd: HWND,
    dot_hwnd: HWND,
    settings_hwnd: HWND,
    help_hwnd: HWND,
    icon_idle: HICON,
    icon_armed: HICON,
    icon_rec: HICON,
    icon_busy: HICON,
    font: HFONT,
    pill_font: HFONT,
    dark_bg_brush: HBRUSH,
    dark_ctrl_brush: HBRUSH,
    help_dark: bool,
    settings_dark: bool,
    pending_vk: u32,
    capturing_key: bool,
    last_info: String,
    last_cpu_sample: Option<(std::time::Instant, f64)>,
}

thread_local! {
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    config: Config,
    models_dir: PathBuf,
    available_langs: Vec<String>,
    has_lid: bool,
    worker_tx: Sender<EngineCmd>,
    notify_hwnd: Arc<AtomicIsize>,
    debug_logger: Arc<DebugLogger>,
    pending_hf_jobs: Arc<AtomicUsize>,
    chatter_strikes: Arc<AtomicUsize>,
    tts: Arc<TtsController>,
    hwnd_out: &mut isize,
) -> Result<HWND, String> {
    let mut lang_options = Vec::new();
    if has_lid {
        lang_options.push("auto".to_string());
    }
    lang_options.extend(available_langs);

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(ptr::null()) };

    let main_class = wide("TinyAsrDictateMain");
    let dot_class = wide("TinyAsrDictateDot");
    let settings_class = wide("TinyAsrDictateSettings");
    let help_class = wide("TinyAsrDictateHelp");

    let icon_idle = create_app_icon(
        (0x12, 0x26, 0x2E),
        IconGlyph::Mic {
            fg: (0xF2, 0xF7, 0xF8),
            accent: (0x3D, 0xD5, 0xB8),
        },
    );
    let icon_armed = create_app_icon(
        (0x14, 0x7D, 0x64),
        IconGlyph::Mic {
            fg: (0xFF, 0xFF, 0xFF),
            accent: (0x9C, 0xF6, 0xDF),
        },
    );
    let icon_rec = create_app_icon(
        (0xD9, 0x2D, 0x42),
        IconGlyph::Mic {
            fg: (0xFF, 0xFF, 0xFF),
            accent: (0xFF, 0xC8, 0xCE),
        },
    );
    let icon_busy = create_app_icon(
        (0xD9, 0x82, 0x2B),
        IconGlyph::Dots {
            fg: (0xFF, 0xFF, 0xFF),
        },
    );

    unsafe {
        let wc_main = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(main_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon_idle,
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: main_class.as_ptr(),
            hIconSm: icon_idle,
        };
        RegisterClassExW(&wc_main);

        let wc_dot = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(dot_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: dot_class.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc_dot);

        let wc_settings = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(settings_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon_idle,
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: COLOR_BTNFACE_BRUSH as HBRUSH,
            lpszMenuName: ptr::null(),
            lpszClassName: settings_class.as_ptr(),
            hIconSm: icon_idle,
        };
        RegisterClassExW(&wc_settings);

        let wc_help = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(help_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon_idle,
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: COLOR_BTNFACE_BRUSH as HBRUSH,
            lpszMenuName: ptr::null(),
            lpszClassName: help_class.as_ptr(),
            hIconSm: icon_idle,
        };
        RegisterClassExW(&wc_help);

        let main_hwnd = CreateWindowExW(
            0,
            main_class.as_ptr(),
            wide("TinyASR Dictate").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if main_hwnd.is_null() {
            if !icon_idle.is_null() {
                DestroyIcon(icon_idle);
            }
            if !icon_armed.is_null() {
                DestroyIcon(icon_armed);
            }
            if !icon_rec.is_null() {
                DestroyIcon(icon_rec);
            }
            if !icon_busy.is_null() {
                DestroyIcon(icon_busy);
            }
            return Err("Failed to create message window".to_string());
        }

        let dot_hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            dot_class.as_ptr(),
            wide("TinyASR Dictate Pill").as_ptr(),
            WS_POPUP,
            0,
            0,
            PILL_W,
            PILL_H,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if !dot_hwnd.is_null() {
            let rgn = CreateRoundRectRgn(0, 0, PILL_W + 1, PILL_H + 1, PILL_H, PILL_H);
            if SetWindowRgn(dot_hwnd, rgn, 0) == 0 && !rgn.is_null() {
                DeleteObject(rgn as HGDIOBJ);
            }
            SetLayeredWindowAttributes(dot_hwnd, 0, 238, LWA_ALPHA);
        }

        let font = create_ui_font(-13, 400);
        let pill_font = create_ui_font(-13, 600);
        let dark_bg_brush = CreateSolidBrush(DARK_BG_COLOR);
        let dark_ctrl_brush = CreateSolidBrush(DARK_CTRL_COLOR);

        let pending_vk = config.hotkey_vk;
        APP_STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                config,
                models_dir,
                lang_options,
                status: AppStatus::Idle,
                anim_tick: 0,
                bar_levels: [0.0; 4],
                toast: None,
                pill_cur_w: PILL_W,
                recorder: None,
                hands_free: None,
                hf_speaking: false,
                manual_from_hf: false,
                notify_hwnd,
                debug_logger,
                pending_hf_jobs,
                chatter_strikes,
                tts,
                pending_confirm: None,
                palette_hotkey_registered: false,
                worker_tx,
                hinstance,
                main_hwnd,
                dot_hwnd,
                settings_hwnd: ptr::null_mut(),
                help_hwnd: ptr::null_mut(),
                icon_idle,
                icon_armed,
                icon_rec,
                icon_busy,
                font,
                pill_font,
                dark_bg_brush,
                dark_ctrl_brush,
                help_dark: false,
                settings_dark: false,
                pending_vk,
                capturing_key: false,
                last_info: String::new(),
                last_cpu_sample: None,
            });
        });

        add_tray_icon();
        with_state(|st| {
            sync_debug_stats_timer(st);
            sync_palette_hotkey(st);
        });
        *hwnd_out = main_hwnd as isize;
        Ok(main_hwnd)
    }
}

pub fn message_loop() {
    unsafe {
        let mut msg = zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    APP_STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn rounded_rect_sdf(x: f32, y: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let dx = (x - cx).abs() - (hx - r);
    let dy = (y - cy).abs() - (hy - r);
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
}

fn blend_rgba(dst: &mut u32, r: u8, g: u8, b: u8, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let da = ((*dst >> 24) & 0xFF) as f32 / 255.0;
    let dr = ((*dst >> 16) & 0xFF) as f32;
    let dg = ((*dst >> 8) & 0xFF) as f32;
    let db = (*dst & 0xFF) as f32;

    let out_a = a + da * (1.0 - a);
    if out_a <= 0.001 {
        *dst = 0;
        return;
    }
    let out_r = ((r as f32 * a + dr * da * (1.0 - a)) / out_a).clamp(0.0, 255.0) as u32;
    let out_g = ((g as f32 * a + dg * da * (1.0 - a)) / out_a).clamp(0.0, 255.0) as u32;
    let out_b = ((b as f32 * a + db * da * (1.0 - a)) / out_a).clamp(0.0, 255.0) as u32;
    let oa = (out_a * 255.0).clamp(0.0, 255.0) as u32;
    *dst = (oa << 24) | (out_r << 16) | (out_g << 8) | out_b;
}

/// Generates a crisp 32x32 anti-aliased app badge icon (zero external assets).
fn create_app_icon(bg: (u8, u8, u8), glyph: IconGlyph) -> HICON {
    let size = 32i32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [unsafe { zeroed() }],
    };

    unsafe {
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbm_color =
            CreateDIBSection(ptr::null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !hbm_color.is_null() && !bits.is_null() {
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
            pixels.fill(0);
            let center = (size as f32 - 1.0) * 0.5;

            for y in 0..size {
                for x in 0..size {
                    let fx = x as f32;
                    let fy = y as f32;
                    let p = &mut pixels[(y * size + x) as usize];

                    // Rounded-square badge background
                    let d_bg = rounded_rect_sdf(fx, fy, center, center, 14.2, 14.2, 7.2);
                    let a_bg = (0.5 - d_bg).clamp(0.0, 1.0);
                    blend_rgba(p, bg.0, bg.1, bg.2, a_bg);

                    // Subtle crisp inner rim
                    let rim = (1.0 - (d_bg + 0.5).abs()).clamp(0.0, 1.0) * 0.22;
                    blend_rgba(p, 0xFF, 0xFF, 0xFF, rim * a_bg);

                    match glyph {
                        IconGlyph::Mic { fg, accent } => {
                            // Mic capsule (centered vertically around y=12.5)
                            let d_cap = rounded_rect_sdf(fx, fy, center, 12.2, 3.6, 6.2, 3.6);
                            let a_cap = (0.55 - d_cap).clamp(0.0, 1.0);
                            blend_rgba(p, fg.0, fg.1, fg.2, a_cap);

                            // Cradle arc beneath capsule
                            let dx = fx - center;
                            let dy = fy - 14.2;
                            let r_arc = (dx * dx + dy * dy).sqrt();
                            if fy >= 13.0 {
                                let d_arc = (r_arc - 6.6).abs() - 1.05;
                                let a_arc = (0.55 - d_arc).clamp(0.0, 1.0);
                                blend_rgba(p, accent.0, accent.1, accent.2, a_arc);
                            }

                            // Stem
                            let d_stem = rounded_rect_sdf(fx, fy, center, 22.8, 1.05, 2.6, 0.6);
                            blend_rgba(p, accent.0, accent.1, accent.2, (0.55 - d_stem).clamp(0.0, 1.0));

                            // Base
                            let d_base = rounded_rect_sdf(fx, fy, center, 25.0, 4.5, 1.05, 1.0);
                            blend_rgba(p, accent.0, accent.1, accent.2, (0.55 - d_base).clamp(0.0, 1.0));
                        }
                        IconGlyph::Dots { fg } => {
                            for dx_dot in [-7.0f32, 0.0, 7.0] {
                                let d = ((fx - (center + dx_dot)).powi(2) + (fy - center).powi(2)).sqrt() - 2.3;
                                blend_rgba(p, fg.0, fg.1, fg.2, (0.55 - d).clamp(0.0, 1.0));
                            }
                        }
                    }
                }
            }
        }

        let mask = vec![0u8; ((size * size) / 8) as usize];
        let hbm_mask = CreateBitmap(size, size, 1, 1, mask.as_ptr() as *const _);
        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii);
        if !hbm_color.is_null() {
            DeleteObject(hbm_color as HGDIOBJ);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask as HGDIOBJ);
        }
        icon
    }
}

fn fill_tooltip(tip: &mut [u16; 128], text: &str) {
    tip.fill(0);
    for (i, u) in text.encode_utf16().take(127).enumerate() {
        tip[i] = u;
    }
}

fn build_tooltip(state: &AppState) -> String {
    let key = vk_to_name(state.config.hotkey_vk);
    let status = match (state.status, state.hands_free.is_some(), state.hf_speaking) {
        (AppStatus::Recording, _, _) => "Listening...",
        (AppStatus::Transcribing, _, _) => "Transcribing...",
        (AppStatus::Idle, true, true) => "Hands-Free (Listening...)",
        (AppStatus::Idle, true, false) => "Hands-Free (Armed)",
        (AppStatus::Idle, false, _) => "Ready",
    };
    let mut s = format!(
        "TinyASR Dictate [{status}] — {key} ({}, {})",
        state.config.talk_mode.as_str(),
        state.config.lang_mode.to_uppercase()
    );
    if !state.last_info.is_empty() && state.status == AppStatus::Idle {
        s.push('\n');
        s.push_str(&state.last_info);
    }
    s
}

fn add_tray_icon() {
    with_state(|st| unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = st.main_hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = st.icon_idle;
        fill_tooltip(&mut nid.szTip, &build_tooltip(st));
        Shell_NotifyIconW(NIM_ADD, &nid);
    });
}

fn sync_debug_stats_timer(st: &mut AppState) {
    if st.main_hwnd.is_null() {
        return;
    }
    if st.config.debug_log != DebugLogLevel::Off {
        unsafe {
            SetTimer(st.main_hwnd, TIMER_STATS_ID, TIMER_STATS_MS, None);
        }
        st.debug_logger
            .log_resource_stats(&mut st.last_cpu_sample, st.hands_free.is_some());
    } else {
        unsafe {
            KillTimer(st.main_hwnd, TIMER_STATS_ID);
        }
        st.last_cpu_sample = None;
    }
}

fn update_tray_icon(st: &AppState) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = st.main_hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_ICON | NIF_TIP;
        nid.hIcon = match (st.status, st.hands_free.is_some(), st.hf_speaking) {
            (AppStatus::Recording, _, _) | (AppStatus::Idle, true, true) => st.icon_rec,
            (AppStatus::Transcribing, _, _) => st.icon_busy,
            (AppStatus::Idle, true, false) => st.icon_armed,
            (AppStatus::Idle, false, _) => st.icon_idle,
        };
        fill_tooltip(&mut nid.szTip, &build_tooltip(st));
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_tray_icon(st: &AppState) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = st.main_hwnd;
        nid.uID = TRAY_ICON_ID;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn sync_palette_hotkey(st: &mut AppState) {
    if st.main_hwnd.is_null() {
        return;
    }
    if st.palette_hotkey_registered {
        unsafe {
            UnregisterHotKey(st.main_hwnd, HOTKEY_ID_PALETTE);
        }
        st.palette_hotkey_registered = false;
    }
    let want = st.config.flow_launcher_enabled
        && st.config.launcher_backend == LauncherBackend::Native
        && st.config.palette_hotkey_enabled;
    if want && let Some(hk) = LauncherHotkey::parse(&st.config.flow_launcher_hotkey) {
        let ok = unsafe {
            RegisterHotKey(
                st.main_hwnd,
                HOTKEY_ID_PALETTE,
                hk.to_win32_register_mods(),
                hk.key_vk as u32,
            )
        };
        st.palette_hotkey_registered = ok != 0;
    }
}

fn show_pill_toast(st: &mut AppState, kind: ToastKind, text: &str) {
    if (!st.config.show_result_pill && kind != ToastKind::Confirm) || st.dot_hwnd.is_null() {
        if kind == ToastKind::Confirm {
            st.pending_confirm = None;
            HotkeyHook::set_confirm_active(false);
        }
        return;
    }
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        return;
    }
    st.toast = Some((kind, single_line));
    position_and_show_pill(st);
    let ms = match kind {
        ToastKind::Confirm => TOAST_MS_CONFIRM,
        ToastKind::Llm => TOAST_MS_LLM,
        ToastKind::Error => TOAST_MS_ERROR,
        ToastKind::Command | ToastKind::Transcript => TOAST_MS_NORMAL,
    };
    unsafe {
        SetTimer(st.dot_hwnd, TIMER_TOAST_ID, ms, None);
    }
}

fn position_and_show_pill(st: &mut AppState) {
    if st.dot_hwnd.is_null() {
        return;
    }
    let is_active = st.status != AppStatus::Idle || (st.hands_free.is_some() && st.hf_speaking);
    let (show_pill, target_w, needs_anim) = if is_active {
        if st.pending_confirm.is_none() {
            st.toast = None;
            unsafe {
                KillTimer(st.dot_hwnd, TIMER_TOAST_ID);
            }
        }
        (true, PILL_W, true)
    } else if let Some((kind, _)) = st.toast.as_ref() {
        let w = match kind {
            ToastKind::Confirm => PILL_CONFIRM_W,
            ToastKind::Llm => PILL_LLM_W,
            _ => PILL_TOAST_W,
        };
        (true, w, false)
    } else {
        (false, PILL_W, false)
    };

    unsafe {
        if !show_pill {
            st.bar_levels = [0.0; 4];
            KillTimer(st.dot_hwnd, TIMER_ANIM_ID);
            KillTimer(st.dot_hwnd, TIMER_TOAST_ID);
            ShowWindow(st.dot_hwnd, SW_HIDE);
        } else {
            st.anim_tick = 0;
            if !needs_anim {
                st.bar_levels = [0.0; 4];
                KillTimer(st.dot_hwnd, TIMER_ANIM_ID);
            }
            let mut wa: RECT = zeroed();
            let ok = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                &mut wa as *mut RECT as *mut _,
                0,
            );
            let sy = GetSystemMetrics(SM_CYSCREEN);
            let (x, y) = if ok != 0 {
                let cx = (wa.left + wa.right - target_w) / 2;
                let margin = if wa.bottom >= sy - 8 { 64 } else { 22 };
                let by = wa.bottom - PILL_H - margin;
                (cx, by)
            } else {
                let sx = GetSystemMetrics(SM_CXSCREEN);
                ((sx - target_w) / 2, sy - PILL_H - 64)
            };
            let resized = target_w != st.pill_cur_w;
            let flags = if resized {
                st.pill_cur_w = target_w;
                let rgn = CreateRoundRectRgn(0, 0, target_w + 1, PILL_H + 1, PILL_H, PILL_H);
                if !rgn.is_null() && SetWindowRgn(st.dot_hwnd, rgn, 1) == 0 {
                    DeleteObject(rgn as HGDIOBJ);
                }
                SWP_NOACTIVATE | SWP_SHOWWINDOW
            } else {
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW
            };
            SetWindowPos(
                st.dot_hwnd,
                HWND_TOPMOST,
                x,
                y,
                target_w,
                PILL_H,
                flags,
            );
            ShowWindow(st.dot_hwnd, SW_SHOWNOACTIVATE);
            if needs_anim {
                SetTimer(st.dot_hwnd, TIMER_ANIM_ID, TIMER_ANIM_MS, None);
            }
            InvalidateRect(st.dot_hwnd, ptr::null(), 0);
        }
    }
}

fn set_status(st: &mut AppState, status: AppStatus) {
    st.status = status;
    update_tray_icon(st);
    position_and_show_pill(st);
}

fn arm_hands_free(st: &mut AppState) {
    if st.hands_free.is_some() {
        update_tray_icon(st);
        position_and_show_pill(st);
        return;
    }
    let runtime_cfg = HandsFreeRuntimeCfg {
        lang_mode: st.config.lang_mode.clone(),
        lid_langs: st.config.lid_langs.clone(),
        output_mode: st.config.output_mode,
        smart_format: st.config.smart_format,
        auto_pause_media: st.config.auto_pause_media,
        flow_launcher_enabled: st.config.flow_launcher_enabled,
        flow_launcher_hotkey: st.config.flow_launcher_hotkey.clone(),
        flow_launcher_wake_words: st.config.flow_launcher_wake_words.clone(),
        idle_sleep_mins: st.config.hands_free_idle_sleep_mins,
        strict_speaker_gate: st.config.hands_free_strict_speaker_gate,
    };
    st.chatter_strikes.store(0, Ordering::Release);
    let _ = st.worker_tx.send(EngineCmd::ResetSpacing);
    match HandsFreeHandle::start(
        st.models_dir.clone(),
        runtime_cfg,
        st.worker_tx.clone(),
        Arc::clone(&st.notify_hwnd),
        Arc::clone(&st.debug_logger),
        Arc::clone(&st.pending_hf_jobs),
        Arc::clone(&st.chatter_strikes),
    ) {
        Ok(handle) => {
            st.hands_free = Some(handle);
            st.hf_speaking = false;
            st.manual_from_hf = false;
            st.last_info = "Hands-Free armed".to_string();
            update_tray_icon(st);
            position_and_show_pill(st);
        }
        Err(err) => {
            st.last_info = format!("Hands-Free error: {err}");
            update_tray_icon(st);
            position_and_show_pill(st);
        }
    }
}

fn disarm_hands_free(st: &mut AppState) {
    st.chatter_strikes.store(0, Ordering::Release);
    let _ = st.worker_tx.send(EngineCmd::ResetSpacing);
    if let Some(hf) = st.hands_free.take() {
        if st.manual_from_hf {
            let _ = hf.end_manual_capture();
            st.manual_from_hf = false;
            if st.status == AppStatus::Recording {
                st.status = AppStatus::Idle;
            }
        }
        st.hf_speaking = false;
        hf.stop();
        st.last_info = "Hands-Free off".to_string();
    }
    update_tray_icon(st);
    position_and_show_pill(st);
}

fn sync_hf_runtime_cfg(st: &AppState) {
    if let Some(hf) = &st.hands_free {
        hf.update_cfg(|c| {
            c.lang_mode = st.config.lang_mode.clone();
            c.lid_langs = st.config.lid_langs.clone();
            c.output_mode = st.config.output_mode;
            c.smart_format = st.config.smart_format;
            c.auto_pause_media = st.config.auto_pause_media;
            c.flow_launcher_enabled = st.config.flow_launcher_enabled;
            c.flow_launcher_hotkey = st.config.flow_launcher_hotkey.clone();
            c.flow_launcher_wake_words = st.config.flow_launcher_wake_words.clone();
            c.idle_sleep_mins = st.config.hands_free_idle_sleep_mins;
            c.strict_speaker_gate = st.config.hands_free_strict_speaker_gate;
        });
    }
}

fn start_recording(st: &mut AppState) {
    if st.status != AppStatus::Idle {
        return;
    }
    let _ = st.tts.stop();
    if let Some(hf) = &st.hands_free {
        hf.begin_manual_capture();
        st.manual_from_hf = true;
        st.hf_speaking = false;
        set_status(st, AppStatus::Recording);
        return;
    }
    match Recorder::start() {
        Ok(rec) => {
            st.recorder = Some(rec);
            set_status(st, AppStatus::Recording);
        }
        Err(err) => {
            st.last_info = format!("Mic error: {err}");
            update_tray_icon(st);
        }
    }
}

fn stop_recording_and_transcribe(st: &mut AppState) {
    let audio = if st.manual_from_hf {
        st.manual_from_hf = false;
        if let Some(hf) = &st.hands_free {
            hf.end_manual_capture()
        } else {
            return;
        }
    } else {
        let Some(rec) = st.recorder.take() else {
            return;
        };
        rec.stop()
    };
    if audio.len() < 2_400 {
        set_status(st, AppStatus::Idle);
        return;
    }
    set_status(st, AppStatus::Transcribing);
    let _ = st.worker_tx.send(EngineCmd::Transcribe {
        audio,
        lang_mode: st.config.lang_mode.clone(),
        lid_langs: st.config.lid_langs.clone(),
        output_mode: st.config.output_mode,
        smart_format: st.config.smart_format,
        flow_launcher_enabled: st.config.flow_launcher_enabled,
        flow_launcher_hotkey: st.config.flow_launcher_hotkey.clone(),
        flow_launcher_wake_words: st.config.flow_launcher_wake_words.clone(),
        skip_paste_if_plain: false,
        source: TranscribeSource::Manual,
    });
}

fn show_tray_menu(st: &AppState) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }

        let append = |m: HMENU, flags: MENU_ITEM_FLAGS, id: usize, label: &str| {
            let w = wide(label);
            windows_sys::Win32::UI::WindowsAndMessaging::AppendMenuW(m, flags, id, w.as_ptr());
        };
        let check = |cond: bool| -> MENU_ITEM_FLAGS {
            MF_STRING | if cond { MF_CHECKED } else { MF_UNCHECKED }
        };

        append(menu, MF_STRING, IDM_SETTINGS, "Settings...");
        append(menu, check(st.hands_free.is_some()), IDM_HANDS_FREE, "Hands-Free Mode");
        append(menu, MF_SEPARATOR, 0, "");

        let talk_menu = CreatePopupMenu();
        append(talk_menu, check(st.config.talk_mode == TalkMode::Hold), IDM_TALK_HOLD, TalkMode::Hold.label());
        append(talk_menu, check(st.config.talk_mode == TalkMode::Toggle), IDM_TALK_TOGGLE, TalkMode::Toggle.label());
        append(menu, MF_POPUP, talk_menu as usize, "Talk Mode");

        let lang_menu = CreatePopupMenu();
        for (idx, code) in st.lang_options.iter().enumerate() {
            append(
                lang_menu,
                check(st.config.lang_mode.eq_ignore_ascii_case(code)),
                IDM_LANG_BASE + idx,
                &lang_display_name(code),
            );
        }
        append(menu, MF_POPUP, lang_menu as usize, "Language");

        let out_menu = CreatePopupMenu();
        append(out_menu, check(st.config.output_mode == OutputMode::AutoPaste), IDM_OUT_AUTOPASTE, OutputMode::AutoPaste.label());
        append(out_menu, check(st.config.output_mode == OutputMode::SendInput), IDM_OUT_SENDINPUT, OutputMode::SendInput.label());
        append(out_menu, check(st.config.output_mode == OutputMode::Clipboard), IDM_OUT_CLIPBOARD, OutputMode::Clipboard.label());
        append(menu, MF_POPUP, out_menu as usize, "Text Output");

        append(menu, check(st.config.smart_format), IDM_SMART_FORMAT, "Smart Formatting (Lists & Cleanup)");
        append(menu, check(st.config.auto_pause_media), IDM_AUTO_PAUSE, "Auto-Pause Media (Hands-Free)");
        append(menu, check(st.config.show_result_pill), IDM_RESULT_PILL, "Show Result Toast Pill");
        append(menu, check(st.config.flow_launcher_enabled), IDM_FLOW_LAUNCHER, "Voice Commands (\"Hey Jarvis, ...\")");
        append(menu, check(st.config.tts_confirm_commands), IDM_TTS_CONFIRM, "Speak Command Confirmations (TTS)");
        if st.config.launcher_backend == LauncherBackend::Native {
            append(
                menu,
                MF_STRING,
                IDM_OPEN_PALETTE,
                &format!("Open Command Bar ({})...", st.config.flow_launcher_hotkey),
            );
        }
        append(menu, MF_STRING, IDM_EDIT_COMMANDS, "Edit Config & Commands...");
        let debug_menu = CreatePopupMenu();
        append(debug_menu, check(st.config.debug_log == DebugLogLevel::Off), IDM_DEBUG_OFF, DebugLogLevel::Off.label());
        append(debug_menu, check(st.config.debug_log == DebugLogLevel::Stats), IDM_DEBUG_STATS, DebugLogLevel::Stats.label());
        append(debug_menu, check(st.config.debug_log == DebugLogLevel::Full), IDM_DEBUG_FULL, DebugLogLevel::Full.label());
        append(menu, MF_POPUP, debug_menu as usize, "Debug Logging");
        append(menu, MF_STRING, IDM_VOICE_COMMANDS, "Voice Commands...");

        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, IDM_EXIT, "Exit");

        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(st.main_hwnd);
        TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, st.main_hwnd, ptr::null());
        DestroyMenu(menu);
    }
}

fn open_help_window(st: &mut AppState) {
    if !st.help_hwnd.is_null() {
        unsafe {
            ShowWindow(st.help_hwnd, SW_SHOW);
            SetForegroundWindow(st.help_hwnd);
        }
        return;
    }

    let class = wide("TinyAsrDictateHelp");
    let title = wide("TinyASR Dictate — Voice Commands");
    let w = 460;
    let h = 410;
    let (x, y) = unsafe {
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        ((sx - w) / 2, (sy - h) / 2)
    };

    let body = "Smart Formatting Voice Commands (0 MB RAM, instant)\r\n\
                Keep this window open while dictating. Press Esc or Close to free it.\r\n\r\n\
                Lists & Structure:\r\n\
                  • \"bullet point\" / \"new bullet\"  →  - \r\n\
                  • \"item one\" / \"one,\" (most reliable at start)  →  1. \r\n\
                  • \"number one\" .. \"number twenty\", \"no. 1\", \"#1\"  →  1. \r\n\
                  • \"next item\" / \"next point\" / \"next number\"  →  auto-increments\r\n\
                  • \"checkbox\" / \"checklist\"  →  - [ ] \r\n\
                  • \"new line\" / \"next line\" / \"line break\"  →  line break (no submit)\r\n\
                  • \"new paragraph\" / \"paragraph break\"  →  blank line\r\n\r\n\
                Punctuation & Wrappers:\r\n\
                  • \"question mark\" / \"exclamation mark\"  →  ? / !\r\n\
                  • \"colon\" / \"semicolon\" / \"ellipsis\" (\"dot dot dot\")  →  : / ; / ...\r\n\
                  • \"open quote\" / \"close quote\"  →  \"...\"\r\n\
                  • \"open paren\" / \"close paren\"  →  (...)\r\n\r\n\
                Automatic Cleanup:\r\n\
                  • Removes standalone fillers (um, uh, erm, hmm)\r\n\
                  • Collapses immediate stutters (\"the the\" → \"the\")\r\n\
                  • \"scratch that\" removes the previous phrase\r\n\
                  • Auto-capitalizes after breaks and list markers\r\n\r\n\
                Hands-Free & App Control:\r\n\
                  • Hold/tap hotkey + \"wake up listener\"  →  arm Hands-Free\r\n\
                  • \"stop listening\" / \"go to sleep\"  →  disarm (0% CPU)\r\n\
                  • \"show voice commands\" / \"voice commands help\"  →  open this window\r\n\
                  • \"press enter\" / \"hit enter\" / \"send prompt\" / \"submit now\"  →  Enter (standalone)\r\n\
                  • \"press escape\" / \"hit escape\"  →  Esc (standalone only)\r\n\r\n\
                Native Voice Commands & Silent Palette (Alt+S):\r\n\
                  • \"Hey Jarvis, ...\" / \"Hey System, ...\" / \"Hey Launcher, ...\"  →  native command\r\n\
                  • Alt+S opens the silent command palette (0 idle RAM, 100% silent for nighttime use)\r\n\
                  • Tier A (safe) runs instantly; Tier B (power/kill/shell) asks Amber Confirm (Enter/Esc)\r\n\
                  • Web: \"youtube <q>\", \"search <q> on youtube\", \"search <q>\", \"open <site/bookmark>\"\r\n\
                  • Config-only [sites], [apps], [folders], [commands] (zero Start Menu scanning)\r\n\
                  • Media: \"play\" / \"pause\" / \"next track\" / \"sound up [N]\" / \"mute\"\r\n\
                  • Alarms (Windows native): \"remind me in 5 min to ...\", \"set alarm for 6:30 am\",\r\n\
                    \"show my reminders\", \"cancel all alarms\", \"open clock\"\r\n\
                  • Tools: \"open vscode here\", \"ssh <host>\", \"settings bluetooth\", \"calculate 15% of 200\"\r\n\
                  • Local LLM: \"ask <q>\", \"fix grammar\", \"make concise\" (\"stop\" silences TTS)\r\n\
                  • Optional tray/Settings toggle: Speak Command Confirmations (TTS) replaces chimes\r\n\
                  • Single config file: Edit Config & Commands... (tinyasr-dictate.cfg)\r\n\r\n\
                Note: Common words like \"task\" and \"to do\" are intentionally never auto-triggered.";

    unsafe {
        let dark = is_windows_dark_mode();
        st.help_dark = dark;
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x,
            y,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            st.hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        st.help_hwnd = hwnd;
        apply_window_theme(hwnd, dark);

        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            st.icon_idle as LPARAM,
        );
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_BIG as WPARAM,
            st.icon_idle as LPARAM,
        );

        let font = st.font;
        let edit = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            wide(body).as_ptr(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WS_TABSTOP
                | ES_MULTILINE as u32
                | ES_READONLY as u32
                | windows_sys::Win32::UI::WindowsAndMessaging::WS_BORDER,
            14,
            14,
            416,
            312,
            hwnd,
            IDC_HELP_EDIT as HMENU,
            st.hinstance,
            ptr::null(),
        );
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(edit, WM_SETFONT, font as WPARAM, 1);
        apply_control_theme(edit, dark);

        let btn_close = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Close").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            346,
            336,
            84,
            28,
            hwnd,
            IDC_HELP_CLOSE as HMENU,
            st.hinstance,
            ptr::null(),
        );
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(btn_close, WM_SETFONT, font as WPARAM, 1);
        apply_control_theme(btn_close, dark);

        SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn help_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            if let Some(brush) = with_state(|st| st.help_dark.then_some(st.dark_bg_brush)).flatten()
            {
                let hdc = wparam as HDC;
                let mut rc: RECT = unsafe { zeroed() };
                unsafe {
                    GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, brush);
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            if let Some((dark, bg, ctrl_bg)) =
                with_state(|st| (st.help_dark, st.dark_bg_brush, st.dark_ctrl_brush))
                && dark
            {
                let hdc = wparam as HDC;
                let is_help_edit = msg != WM_CTLCOLORBTN;
                let (bk_col, brush) = if is_help_edit {
                    (DARK_CTRL_COLOR, ctrl_bg)
                } else {
                    (DARK_BG_COLOR, bg)
                };
                unsafe {
                    SetTextColor(hdc, DARK_TEXT_COLOR);
                    SetBkColor(hdc, bk_col);
                }
                return brush as LRESULT;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            if (wparam & 0xFFFF) as isize == IDC_HELP_CLOSE {
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_KEYDOWN => {
            if wparam == 0x1B {
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            with_state(|st| {
                st.help_hwnd = ptr::null_mut();
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn open_settings_dialog(st: &mut AppState) {
    if !st.settings_hwnd.is_null() {
        unsafe {
            ShowWindow(st.settings_hwnd, SW_SHOW);
            SetForegroundWindow(st.settings_hwnd);
        }
        return;
    }

    st.pending_vk = st.config.hotkey_vk;
    st.capturing_key = false;

    let class = wide("TinyAsrDictateSettings");
    let title = wide("TinyASR Dictate — Settings");
    let w = 360;
    let h = 414;
    let (x, y) = unsafe {
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        ((sx - w) / 2, (sy - h) / 2)
    };

    unsafe {
        let dark = is_windows_dark_mode();
        st.settings_dark = dark;
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x,
            y,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            st.hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        st.settings_hwnd = hwnd;
        apply_window_theme(hwnd, dark);

        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            st.icon_idle as LPARAM,
        );
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_BIG as WPARAM,
            st.icon_idle as LPARAM,
        );

        let font = st.font;
        let apply_font = |ctrl: HWND| {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
            apply_control_theme(ctrl, dark);
        };
        let label = |text: &str, lx: i32, ly: i32, lw: i32, lh: i32| {
            let h = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE,
                lx,
                ly,
                lw,
                lh,
                hwnd,
                ptr::null_mut(),
                st.hinstance,
                ptr::null(),
            );
            apply_font(h);
            h
        };

        label("Hotkey:", 16, 20, 82, 20);
        let hk_edit = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            wide(&vk_to_name(st.pending_vk)).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_READONLY as u32 | ES_AUTOHSCROLL as u32 | windows_sys::Win32::UI::WindowsAndMessaging::WS_BORDER,
            106,
            17,
            132,
            24,
            hwnd,
            IDC_HOTKEY_EDIT as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(hk_edit);

        let btn_change = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Change Key...").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            246,
            16,
            92,
            26,
            hwnd,
            IDC_HOTKEY_CHANGE as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(btn_change);

        label("Talk Mode:", 16, 58, 82, 20);
        let r_hold = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Hold to Talk").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | BS_AUTORADIOBUTTON as u32,
            106,
            56,
            105,
            22,
            hwnd,
            IDC_TALK_HOLD as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(r_hold);
        let r_toggle = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Press to Toggle").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTORADIOBUTTON as u32,
            218,
            56,
            120,
            22,
            hwnd,
            IDC_TALK_TOGGLE as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(r_toggle);

        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            if st.config.talk_mode == TalkMode::Hold { r_hold } else { r_toggle },
            BM_SETCHECK,
            BST_CHECKED as WPARAM,
            0,
        );

        label("Language:", 16, 98, 82, 20);
        let cb_lang = CreateWindowExW(
            0,
            wide("COMBOBOX").as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            106,
            95,
            232,
            140,
            hwnd,
            IDC_LANG_COMBO as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_lang);
        for code in &st.lang_options {
            let w = wide(&lang_display_name(code));
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(cb_lang, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        let selected_lang = st
            .lang_options
            .iter()
            .position(|c| c.eq_ignore_ascii_case(&st.config.lang_mode))
            .unwrap_or(0);
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            cb_lang,
            CB_SETCURSEL,
            selected_lang as WPARAM,
            0,
        );

        label("Text Output:", 16, 138, 82, 20);
        let cb_out = CreateWindowExW(
            0,
            wide("COMBOBOX").as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            106,
            135,
            232,
            120,
            hwnd,
            IDC_OUT_COMBO as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_out);
        for mode in [OutputMode::AutoPaste, OutputMode::SendInput, OutputMode::Clipboard] {
            let w = wide(mode.label());
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(cb_out, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            cb_out,
            CB_SETCURSEL,
            st.config.output_mode.to_index() as WPARAM,
            0,
        );

        let cb_smart = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Smart Formatting (lists, cleanup, cues)").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            16,
            174,
            320,
            22,
            hwnd,
            IDC_SMART_FORMAT as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_smart);
        if st.config.smart_format {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_smart,
                BM_SETCHECK,
                BST_CHECKED as WPARAM,
                0,
            );
        }

        let cb_auto_pause = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Auto-pause media in Hands-Free mode").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            16,
            200,
            320,
            22,
            hwnd,
            IDC_AUTO_PAUSE as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_auto_pause);
        if st.config.auto_pause_media {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_auto_pause,
                BM_SETCHECK,
                BST_CHECKED as WPARAM,
                0,
            );
        }

        label("Debug Log:", 16, 228, 82, 20);
        let cb_debug_log = CreateWindowExW(
            0,
            wide("COMBOBOX").as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            106,
            224,
            232,
            120,
            hwnd,
            IDC_DEBUG_COMBO as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_debug_log);
        for lvl in [DebugLogLevel::Off, DebugLogLevel::Stats, DebugLogLevel::Full] {
            let w = wide(lvl.label());
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_debug_log,
                CB_ADDSTRING,
                0,
                w.as_ptr() as LPARAM,
            );
        }
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            cb_debug_log,
            CB_SETCURSEL,
            st.config.debug_log.to_index() as WPARAM,
            0,
        );

                        let cb_flow_launcher = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Voice commands & palette (\"Hey Jarvis, ...\")").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            16,
            252,
            320,
            22,
            hwnd,
            IDC_FLOW_LAUNCHER as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_flow_launcher);
        if st.config.flow_launcher_enabled {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_flow_launcher,
                BM_SETCHECK,
                BST_CHECKED as WPARAM,
                0,
            );
        }

        let cb_result_pill = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Show result toast pill (command / preview)").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            16,
            278,
            320,
            22,
            hwnd,
            IDC_RESULT_PILL as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_result_pill);
        if st.config.show_result_pill {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_result_pill,
                BM_SETCHECK,
                BST_CHECKED as WPARAM,
                0,
            );
        }

        let cb_tts_confirm = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Speak command confirmations via Windows TTS").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            16,
            304,
            320,
            22,
            hwnd,
            IDC_TTS_CONFIRM as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(cb_tts_confirm);
        if st.config.tts_confirm_commands {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                cb_tts_confirm,
                BM_SETCHECK,
                BST_CHECKED as WPARAM,
                0,
            );
        }

        let btn_save = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Save").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            162,
            340,
            84,
            28,
            hwnd,
            IDC_BTN_SAVE as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(btn_save);

        let btn_cancel = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Cancel").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            254,
            340,
            84,
            28,
            hwnd,
            IDC_BTN_CANCEL as HMENU,
            st.hinstance,
            ptr::null(),
        );
        apply_font(btn_cancel);

        SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID_PALETTE {
                if let Err(err) = spawn_palette_ui() {
                    with_state(|st| {
                        play_earcon(EarconKind::Error, st.config.earcons_enabled);
                        show_pill_toast(st, ToastKind::Error, &err);
                    });
                }
            }
            0
        }
        WM_APP_CONFIRM_REQ => {
            let ptr = lparam as *mut PendingConfirm;
            if !ptr.is_null() {
                let req = unsafe { *Box::from_raw(ptr) };
                with_state(|st| {
                    if st.dot_hwnd.is_null() || st.status == AppStatus::Recording {
                        st.pending_confirm = None;
                        HotkeyHook::set_confirm_active(false);
                        show_pill_toast(
                            st,
                            ToastKind::Error,
                            &format!("Deferred confirm cancelled while busy: {}", req.label),
                        );
                        return;
                    }
                    let msg = format!("Confirm: {}?  (Enter / Esc)", req.label);
                    st.pending_confirm = Some(req);
                    st.status = AppStatus::Idle;
                    show_pill_toast(st, ToastKind::Confirm, &msg);
                });
            }
            0
        }
        WM_APP_CONFIRM_KEY => {
            let approved = wparam != 0;
            with_state(|st| {
                HotkeyHook::set_confirm_active(false);
                let Some(req) = st.pending_confirm.take() else {
                    return;
                };
                if approved {
                    match execute_native_action(&req.action) {
                        Ok(outcome) => {
                            let phrase =
                                spoken_confirmation_for(&req.label, &req.action, &outcome);
                            emit_voice_cmd_audio(
                                &st.config,
                                &st.tts,
                                EarconKind::Success,
                                Some(&phrase),
                                outcome.spoken_text.as_deref(),
                            );
                            st.last_info = format!("[CMD] {}", outcome.label);
                            show_pill_toast(st, ToastKind::Command, &outcome.label);
                        }
                        Err(err) => {
                            emit_voice_cmd_audio(
                                &st.config,
                                &st.tts,
                                EarconKind::Error,
                                Some("Command failed"),
                                None,
                            );
                            st.last_info = format!("Error: {err}");
                            show_pill_toast(st, ToastKind::Error, &err);
                        }
                    }
                } else {
                    st.last_info = "[CMD] Cancelled".to_string();
                    show_pill_toast(st, ToastKind::Command, "Cancelled");
                }
                update_tray_icon(st);
            });
            0
        }
        WM_TIMER => {
            if wparam == TIMER_STATS_ID {
                with_state(|st| {
                    st.debug_logger
                        .log_resource_stats(&mut st.last_cpu_sample, st.hands_free.is_some());
                });
            }
            0
        }
        WM_APP_TRAY => {
            if (lparam as u32) == WM_RBUTTONUP {
                with_state(|st| show_tray_menu(st));
            }
            0
        }
        WM_APP_HOTKEY_DOWN => {
            with_state(|st| match st.config.talk_mode {
                TalkMode::Hold => start_recording(st),
                TalkMode::Toggle => match st.status {
                    AppStatus::Idle => start_recording(st),
                    AppStatus::Recording => stop_recording_and_transcribe(st),
                    AppStatus::Transcribing => {}
                },
            });
            0
        }
        WM_APP_HOTKEY_UP => {
            with_state(|st| {
                if st.config.talk_mode == TalkMode::Hold && st.status == AppStatus::Recording {
                    stop_recording_and_transcribe(st);
                }
            });
            0
        }
        WM_APP_KEY_CAPTURED => {
            let vk = wparam as u32;
            with_state(|st| {
                st.capturing_key = false;
                if vk != 0 {
                    st.pending_vk = vk;
                }
                if !st.settings_hwnd.is_null() {
                    let edit = unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                            st.settings_hwnd,
                            IDC_HOTKEY_EDIT as i32,
                        )
                    };
                    if !edit.is_null() {
                        let w = wide(&vk_to_name(st.pending_vk));
                        unsafe {
                            SetWindowTextW(edit, w.as_ptr());
                        }
                    }
                }
            });
            0
        }
        WM_APP_HF_STATE => {
            match wparam {
                HF_STATE_SPEECH_START => {
                    with_state(|st| {
                        if st.hands_free.is_some() && !st.manual_from_hf {
                            st.hf_speaking = true;
                            update_tray_icon(st);
                            position_and_show_pill(st);
                        }
                    });
                }
                HF_STATE_SPEECH_END => {
                    let queued = lparam != 0;
                    with_state(|st| {
                        if st.hands_free.is_some() {
                            st.hf_speaking = false;
                            if queued && st.status == AppStatus::Idle {
                                st.status = AppStatus::Transcribing;
                            }
                            update_tray_icon(st);
                            position_and_show_pill(st);
                        }
                    });
                }
                _ => {}
            }
            0
        }
        WM_APP_STATUS => {
            let ptr = lparam as *mut String;
            let text = if !ptr.is_null() {
                unsafe { *Box::from_raw(ptr) }
            } else {
                String::new()
            };
            with_state(|st| {
                let pending = st.pending_hf_jobs.load(Ordering::Acquire);
                match wparam {
                    STATUS_ARM_HANDS_FREE => {
                        if st.status == AppStatus::Transcribing && pending == 0 {
                            st.status = AppStatus::Idle;
                        }
                        arm_hands_free(st);
                        show_pill_toast(st, ToastKind::Command, "Hands-Free armed");
                    }
                    STATUS_DISARM_HANDS_FREE => {
                        if st.status == AppStatus::Transcribing && pending == 0 {
                            st.status = AppStatus::Idle;
                        }
                        disarm_hands_free(st);
                        let msg = if text.is_empty() {
                            "Hands-Free off"
                        } else {
                            text.as_str()
                        };
                        show_pill_toast(st, ToastKind::Command, msg);
                    }
                    STATUS_SHOW_VOICE_COMMANDS => {
                        if st.status == AppStatus::Transcribing && pending == 0 {
                            st.status = AppStatus::Idle;
                        }
                        update_tray_icon(st);
                        position_and_show_pill(st);
                        open_help_window(st);
                        show_pill_toast(st, ToastKind::Command, "Voice Commands");
                    }
                    STATUS_ERROR => {
                        st.last_info = format!("Error: {text}");
                        if st.status != AppStatus::Recording {
                            let next = if pending > 0 {
                                AppStatus::Transcribing
                            } else {
                                AppStatus::Idle
                            };
                            set_status(st, next);
                            if next == AppStatus::Idle && !text.is_empty() {
                                show_pill_toast(st, ToastKind::Error, &text);
                            }
                        }
                    }
                    _ => {
                        let toast_info = if let Some(cmd) = text.strip_prefix("[FLOW] ") {
                            Some((ToastKind::Command, format!("Flow → {cmd}")))
                        } else if let Some(ans) = text.strip_prefix("[LLM] ") {
                            Some((ToastKind::Llm, ans.to_string()))
                        } else if let Some(cmd) = text.strip_prefix("[CMD] ") {
                            Some((ToastKind::Command, cmd.to_string()))
                        } else if let Some(msg) = text.strip_prefix("[SKIP] ") {
                            Some((ToastKind::Transcript, msg.to_string()))
                        } else if !text.is_empty() {
                            let preview = if text.starts_with('[')
                                && let Some(pos) = text.find("] ")
                            {
                                &text[pos + 2..]
                            } else {
                                text.as_str()
                            };
                            Some((ToastKind::Transcript, preview.to_string()))
                        } else {
                            None
                        };
                        if !text.is_empty() {
                            st.last_info = text;
                        }
                        if st.status != AppStatus::Recording {
                            let next = if pending > 0 {
                                AppStatus::Transcribing
                            } else {
                                AppStatus::Idle
                            };
                            set_status(st, next);
                            if next == AppStatus::Idle
                                && let Some((kind, msg)) = toast_info
                            {
                                show_pill_toast(st, kind, &msg);
                            }
                        }
                    }
                }
            });
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            with_state(|st| {
                let mut changed = false;
                match id {
                    IDM_SETTINGS => open_settings_dialog(st),
                    IDM_HANDS_FREE => {
                        if st.hands_free.is_some() {
                            disarm_hands_free(st);
                        } else {
                            arm_hands_free(st);
                        }
                    }
                    IDM_AUTO_PAUSE => {
                        st.config.auto_pause_media = !st.config.auto_pause_media;
                        sync_hf_runtime_cfg(st);
                        changed = true;
                    }
                    IDM_DEBUG_OFF => {
                        st.config.debug_log = DebugLogLevel::Off;
                        st.debug_logger.set_level(DebugLogLevel::Off);
                        sync_debug_stats_timer(st);
                        changed = true;
                    }
                    IDM_DEBUG_STATS => {
                        st.config.debug_log = DebugLogLevel::Stats;
                        st.debug_logger.set_level(DebugLogLevel::Stats);
                        sync_debug_stats_timer(st);
                        changed = true;
                    }
                    IDM_DEBUG_FULL => {
                        st.config.debug_log = DebugLogLevel::Full;
                        st.debug_logger.set_level(DebugLogLevel::Full);
                        sync_debug_stats_timer(st);
                        changed = true;
                    }
                    IDM_RESULT_PILL => {
                        st.config.show_result_pill = !st.config.show_result_pill;
                        if !st.config.show_result_pill {
                            st.toast = None;
                            position_and_show_pill(st);
                        }
                        changed = true;
                    }
                    IDM_FLOW_LAUNCHER => {
                        st.config.flow_launcher_enabled = !st.config.flow_launcher_enabled;
                        sync_palette_hotkey(st);
                        changed = true;
                    }
                    IDM_TTS_CONFIRM => {
                        st.config.tts_confirm_commands = !st.config.tts_confirm_commands;
                        if !st.config.tts_confirm_commands {
                            st.tts.stop();
                        }
                        changed = true;
                    }
                    IDM_OPEN_PALETTE => {
                        if let Err(err) = spawn_palette_ui() {
                            show_pill_toast(st, ToastKind::Error, &err);
                        }
                    }
                    IDM_EDIT_COMMANDS => {
                        match st.config.ensure_config_file() {
                            Ok(path) => {
                                if let Err(err) =
                                    crate::win_util::shell_open(&path.to_string_lossy(), None)
                                {
                                    st.last_info = err.clone();
                                    show_pill_toast(st, ToastKind::Error, &err);
                                    update_tray_icon(st);
                                }
                            }
                            Err(err) => {
                                st.last_info = err;
                                update_tray_icon(st);
                            }
                        }
                    }
                    IDM_TALK_HOLD => {
                        st.config.talk_mode = TalkMode::Hold;
                        changed = true;
                    }
                    IDM_TALK_TOGGLE => {
                        st.config.talk_mode = TalkMode::Toggle;
                        changed = true;
                    }
                    IDM_OUT_AUTOPASTE => {
                        st.config.output_mode = OutputMode::AutoPaste;
                        changed = true;
                    }
                    IDM_OUT_SENDINPUT => {
                        st.config.output_mode = OutputMode::SendInput;
                        changed = true;
                    }
                    IDM_OUT_CLIPBOARD => {
                        st.config.output_mode = OutputMode::Clipboard;
                        changed = true;
                    }
                    IDM_SMART_FORMAT => {
                        st.config.smart_format = !st.config.smart_format;
                        changed = true;
                    }
                    IDM_VOICE_COMMANDS => open_help_window(st),
                    IDM_EXIT => unsafe {
                        DestroyWindow(hwnd);
                    },
                    other if other >= IDM_LANG_BASE && other < IDM_LANG_BASE + st.lang_options.len() => {
                        let code = st.lang_options[other - IDM_LANG_BASE].clone();
                        st.config.lang_mode = code.clone();
                        if !code.eq_ignore_ascii_case("auto") {
                            let _ = st.worker_tx.send(EngineCmd::Preload(code));
                        }
                        changed = true;
                    }
                    _ => {}
                }
                if changed {
                    sync_hf_runtime_cfg(st);
                    let _ = st.config.save();
                    update_tray_icon(st);
                }
            });
            0
        }
        WM_DESTROY => {
            with_state(|st| {
                // Zero notify_hwnd first so background threads stop posting to this destroyed HWND.
                st.notify_hwnd.store(0, Ordering::Release);
                unsafe {
                    KillTimer(hwnd, TIMER_STATS_ID);
                    if st.palette_hotkey_registered {
                        UnregisterHotKey(hwnd, HOTKEY_ID_PALETTE);
                        st.palette_hotkey_registered = false;
                    }
                }
                HotkeyHook::set_confirm_active(false);
                st.pending_confirm = None;
                st.tts.stop();
                st.recorder.take();
                disarm_hands_free(st);
                let _ = st.worker_tx.send(EngineCmd::Shutdown);
                remove_tray_icon(st);
                if !st.dot_hwnd.is_null() {
                    unsafe {
                        KillTimer(st.dot_hwnd, TIMER_ANIM_ID);
                        KillTimer(st.dot_hwnd, TIMER_TOAST_ID);
                        DestroyWindow(st.dot_hwnd);
                    }
                }
                if !st.settings_hwnd.is_null() {
                    unsafe {
                        DestroyWindow(st.settings_hwnd);
                    }
                }
                if !st.help_hwnd.is_null() {
                    unsafe {
                        DestroyWindow(st.help_hwnd);
                    }
                }
                unsafe {
                    if !st.icon_idle.is_null() {
                        DestroyIcon(st.icon_idle);
                    }
                    if !st.icon_armed.is_null() {
                        DestroyIcon(st.icon_armed);
                    }
                    if !st.icon_rec.is_null() {
                        DestroyIcon(st.icon_rec);
                    }
                    if !st.icon_busy.is_null() {
                        DestroyIcon(st.icon_busy);
                    }
                    if !st.font.is_null() {
                        DeleteObject(st.font as HGDIOBJ);
                    }
                    if !st.pill_font.is_null() {
                        DeleteObject(st.pill_font as HGDIOBJ);
                    }
                    if !st.dark_bg_brush.is_null() {
                        DeleteObject(st.dark_bg_brush as HGDIOBJ);
                    }
                    if !st.dark_ctrl_brush.is_null() {
                        DeleteObject(st.dark_ctrl_brush as HGDIOBJ);
                    }
                }
            });
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn dot_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            if wparam == TIMER_TOAST_ID {
                unsafe {
                    KillTimer(hwnd, TIMER_TOAST_ID);
                }
                with_state(|st| {
                    if st.pending_confirm.take().is_some() {
                        HotkeyHook::set_confirm_active(false);
                    }
                    st.toast = None;
                    position_and_show_pill(st);
                });
            } else if wparam == TIMER_ANIM_ID {
                with_state(|st| {
                    st.anim_tick = st.anim_tick.wrapping_add(1);
                    if st.status == AppStatus::Recording
                        || (st.status == AppStatus::Idle && st.hands_free.is_some() && st.hf_speaking)
                    {
                        let raw = if st.manual_from_hf {
                            st.hands_free.as_ref().map_or(0.0, |h| h.level())
                        } else if let Some(r) = &st.recorder {
                            r.level()
                        } else {
                            st.hands_free.as_ref().map_or(0.0, |h| h.level())
                        };
                        // Shift rolling history so bars ripple naturally when speaking and drop flat in silence.
                        let weights = [0.72f32, 1.0, 0.88, 0.68];
                        let prev = st.bar_levels;
                        for i in 0..4 {
                            let target = if i == 1 {
                                (raw * weights[i]).clamp(0.0, 1.0)
                            } else if i == 0 {
                                (prev[1] * 0.65 + raw * weights[i] * 0.35).clamp(0.0, 1.0)
                            } else if i == 2 {
                                (prev[1] * 0.7 + raw * weights[i] * 0.3).clamp(0.0, 1.0)
                            } else {
                                (prev[2] * 0.7 + raw * weights[i] * 0.3).clamp(0.0, 1.0)
                            };
                            let cur = prev[i];
                            let next = if target > cur {
                                cur + (target - cur) * 0.65 // fast attack
                            } else {
                                cur * 0.76 + target * 0.24 // smooth decay to flat
                            };
                            st.bar_levels[i] = if !next.is_finite() || next < 0.015 {
                                0.0
                            } else {
                                next
                            };
                        }
                    }
                });
                unsafe {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);

            let (status, hf_armed, hf_speaking, tick, bar_levels, pill_font, toast, pill_w) =
                with_state(|st| {
                    (
                        st.status,
                        st.hands_free.is_some(),
                        st.hf_speaking,
                        st.anim_tick,
                        st.bar_levels,
                        st.pill_font,
                        st.toast.clone(),
                        st.pill_cur_w,
                    )
                })
                .unwrap_or((
                    AppStatus::Idle,
                    false,
                    false,
                    0,
                    [0.0; 4],
                    ptr::null_mut(),
                    None,
                    PILL_W,
                ));

            // Double-buffered paint for crisp, flicker-free animation.
            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, pill_w, PILL_H);
            let old_bmp = SelectObject(mem_dc, mem_bmp as HGDIOBJ);

            let rc = RECT {
                left: 0,
                top: 0,
                right: pill_w,
                bottom: PILL_H,
            };

            let bg_brush = CreateSolidBrush(rgb(0x16, 0x18, 0x1D));
            let border_pen = CreatePen(PS_SOLID, 1, rgb(0x36, 0x3B, 0x46));
            FillRect(mem_dc, &rc, bg_brush);
            let old_brush = SelectObject(mem_dc, bg_brush as HGDIOBJ);
            let old_pen = SelectObject(mem_dc, border_pen as HGDIOBJ);
            RoundRect(mem_dc, 0, 0, pill_w, PILL_H, PILL_H, PILL_H);
            SelectObject(mem_dc, old_brush);
            SelectObject(mem_dc, old_pen);
            DeleteObject(bg_brush as HGDIOBJ);
            DeleteObject(border_pen as HGDIOBJ);

            let show_listening =
                status == AppStatus::Recording || (status == AppStatus::Idle && hf_armed && hf_speaking);

            if show_listening {
                // Live microphone-reactive waveform bars (flat & muted when silent, bright crimson on voice)
                for i in 0..4 {
                    let lvl = bar_levels[i];
                    let color = if lvl < 0.04 {
                        rgb(0x6B, 0x3A, 0x42)
                    } else {
                        rgb(0xFF, 0x4D, 0x5A)
                    };
                    let bar_brush = CreateSolidBrush(color);
                    let no_pen = CreatePen(PS_SOLID, 1, color);
                    let ob = SelectObject(mem_dc, bar_brush as HGDIOBJ);
                    let op = SelectObject(mem_dc, no_pen as HGDIOBJ);
                    let bh = 3 + (lvl * 15.0).round() as i32;
                    let bx = 18 + i as i32 * 6;
                    let by = (PILL_H - bh) / 2;
                    RoundRect(mem_dc, bx, by, bx + 3, by + bh, 3, 3);
                    SelectObject(mem_dc, ob);
                    SelectObject(mem_dc, op);
                    DeleteObject(bar_brush as HGDIOBJ);
                    DeleteObject(no_pen as HGDIOBJ);
                }

                SetBkMode(mem_dc, TRANSPARENT as i32);
                SetTextColor(mem_dc, rgb(0xF3, 0xF4, 0xF6));
                let old_font = if !pill_font.is_null() {
                    SelectObject(mem_dc, pill_font as HGDIOBJ)
                } else {
                    ptr::null_mut()
                };
                let mut text_rc = RECT {
                    left: 48,
                    top: 0,
                    right: PILL_W - 12,
                    bottom: PILL_H,
                };
                let mut label = wide("Listening...");
                DrawTextW(
                    mem_dc,
                    label.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                if !old_font.is_null() {
                    SelectObject(mem_dc, old_font);
                }
            } else if status == AppStatus::Transcribing {
                // Pulsing amber progress dots
                let active = (tick / 3) % 3;
                for i in 0..3 {
                    let is_lit = i == active;
                    let color = if is_lit {
                        rgb(0xFF, 0xB8, 0x4D)
                    } else {
                        rgb(0x6B, 0x56, 0x35)
                    };
                    let brush = CreateSolidBrush(color);
                    let pen = CreatePen(PS_SOLID, 1, color);
                    let ob = SelectObject(mem_dc, brush as HGDIOBJ);
                    let op = SelectObject(mem_dc, pen as HGDIOBJ);
                    let dx = 16 + i as i32 * 8;
                    let cy = PILL_H / 2;
                    let r = if is_lit { 3 } else { 2 };
                    Ellipse(mem_dc, dx - r, cy - r, dx + r, cy + r);
                    SelectObject(mem_dc, ob);
                    SelectObject(mem_dc, op);
                    DeleteObject(brush as HGDIOBJ);
                    DeleteObject(pen as HGDIOBJ);
                }

                SetBkMode(mem_dc, TRANSPARENT as i32);
                SetTextColor(mem_dc, rgb(0xF3, 0xF4, 0xF6));
                let old_font = if !pill_font.is_null() {
                    SelectObject(mem_dc, pill_font as HGDIOBJ)
                } else {
                    ptr::null_mut()
                };
                let mut text_rc = RECT {
                    left: 44,
                    top: 0,
                    right: PILL_W - 10,
                    bottom: PILL_H,
                };
                let mut label = wide("Transcribing...");
                DrawTextW(
                    mem_dc,
                    label.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                if !old_font.is_null() {
                    SelectObject(mem_dc, old_font);
                }
            } else if let Some((kind, text)) = toast {
                let color = match kind {
                    ToastKind::Command => rgb(0x2E, 0xCC, 0x71),
                    ToastKind::Error => rgb(0xFF, 0x5C, 0x5C),
                    ToastKind::Confirm => rgb(0xFF, 0xB8, 0x4D),
                    ToastKind::Llm => rgb(0xA7, 0x8B, 0xFA),
                    ToastKind::Transcript => rgb(0x6C, 0xB4, 0xEE),
                };
                let brush = CreateSolidBrush(color);
                let pen = CreatePen(PS_SOLID, 1, color);
                let ob = SelectObject(mem_dc, brush as HGDIOBJ);
                let op = SelectObject(mem_dc, pen as HGDIOBJ);
                let cy = PILL_H / 2;
                Ellipse(mem_dc, 14, cy - 4, 22, cy + 4);
                SelectObject(mem_dc, ob);
                SelectObject(mem_dc, op);
                DeleteObject(brush as HGDIOBJ);
                DeleteObject(pen as HGDIOBJ);

                SetBkMode(mem_dc, TRANSPARENT as i32);
                SetTextColor(mem_dc, rgb(0xF3, 0xF4, 0xF6));
                let old_font = if !pill_font.is_null() {
                    SelectObject(mem_dc, pill_font as HGDIOBJ)
                } else {
                    ptr::null_mut()
                };
                let mut text_rc = RECT {
                    left: 32,
                    top: 0,
                    right: pill_w - 14,
                    bottom: PILL_H,
                };
                let mut label = wide(&text);
                DrawTextW(
                    mem_dc,
                    label.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                if !old_font.is_null() {
                    SelectObject(mem_dc, old_font);
                }
            } else if hf_armed {
                // Calm emerald dot when Hands-Free is armed and waiting for speech.
                let color = rgb(0x3D, 0xD5, 0xB8);
                let brush = CreateSolidBrush(color);
                let pen = CreatePen(PS_SOLID, 1, color);
                let ob = SelectObject(mem_dc, brush as HGDIOBJ);
                let op = SelectObject(mem_dc, pen as HGDIOBJ);
                let cy = PILL_H / 2;
                Ellipse(mem_dc, 20, cy - 4, 28, cy + 4);
                SelectObject(mem_dc, ob);
                SelectObject(mem_dc, op);
                DeleteObject(brush as HGDIOBJ);
                DeleteObject(pen as HGDIOBJ);

                SetBkMode(mem_dc, TRANSPARENT as i32);
                SetTextColor(mem_dc, rgb(0xD8, 0xF5, 0xEE));
                let old_font = if !pill_font.is_null() {
                    SelectObject(mem_dc, pill_font as HGDIOBJ)
                } else {
                    ptr::null_mut()
                };
                let mut text_rc = RECT {
                    left: 40,
                    top: 0,
                    right: PILL_W - 10,
                    bottom: PILL_H,
                };
                let mut label = wide("Hands-Free");
                DrawTextW(
                    mem_dc,
                    label.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                if !old_font.is_null() {
                    SelectObject(mem_dc, old_font);
                }
            }

            BitBlt(hdc, 0, 0, pill_w, PILL_H, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp as HGDIOBJ);
            DeleteDC(mem_dc);

            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn dlg_is_checked(hwnd: HWND, id: isize) -> bool {
    unsafe {
        let ctrl = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(hwnd, id as i32);
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(ctrl, BM_GETCHECK, 0, 0)
            == BST_CHECKED as isize
    }
}

unsafe fn dlg_combo_sel(hwnd: HWND, id: isize) -> i32 {
    unsafe {
        let ctrl = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(hwnd, id as i32);
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(ctrl, CB_GETCURSEL, 0, 0) as i32
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => 0,
        WM_ERASEBKGND => {
            if let Some(brush) =
                with_state(|st| st.settings_dark.then_some(st.dark_bg_brush)).flatten()
            {
                let hdc = wparam as HDC;
                let mut rc: RECT = unsafe { zeroed() };
                unsafe {
                    GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, brush);
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if let Some((dark, bg)) = with_state(|st| (st.settings_dark, st.dark_bg_brush))
                && dark
            {
                let hdc = wparam as HDC;
                unsafe {
                    SetTextColor(hdc, DARK_TEXT_COLOR);
                    SetBkColor(hdc, DARK_BG_COLOR);
                }
                return bg as LRESULT;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            if let Some((dark, brush)) = with_state(|st| (st.settings_dark, st.dark_ctrl_brush))
                && dark
            {
                let hdc = wparam as HDC;
                unsafe {
                    SetTextColor(hdc, DARK_TEXT_COLOR);
                    SetBkColor(hdc, DARK_CTRL_COLOR);
                }
                return brush as LRESULT;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            match id {
                IDC_HOTKEY_CHANGE => {
                    with_state(|st| {
                        st.capturing_key = true;
                        HotkeyHook::set_capturing(true);
                        let edit = unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                                hwnd,
                                IDC_HOTKEY_EDIT as i32,
                            )
                        };
                        if !edit.is_null() {
                            let w = wide("Press any key...");
                            unsafe {
                                SetWindowTextW(edit, w.as_ptr());
                            }
                        }
                    });
                }
                IDC_BTN_SAVE => {
                    HotkeyHook::set_capturing(false);
                    with_state(|st| {
                        let hold_checked = unsafe { dlg_is_checked(hwnd, IDC_TALK_HOLD) };
                        let lang_idx = unsafe { dlg_combo_sel(hwnd, IDC_LANG_COMBO) };
                        let out_idx = unsafe { dlg_combo_sel(hwnd, IDC_OUT_COMBO) };
                        let smart_checked = unsafe { dlg_is_checked(hwnd, IDC_SMART_FORMAT) };
                        let auto_pause_checked = unsafe { dlg_is_checked(hwnd, IDC_AUTO_PAUSE) };
                        let debug_log_idx = unsafe { dlg_combo_sel(hwnd, IDC_DEBUG_COMBO) };
                        let debug_log_level = DebugLogLevel::from_index(debug_log_idx);
                        let flow_launcher_checked = unsafe { dlg_is_checked(hwnd, IDC_FLOW_LAUNCHER) };
                        let result_pill_checked = unsafe { dlg_is_checked(hwnd, IDC_RESULT_PILL) };
                        let tts_confirm_checked = unsafe { dlg_is_checked(hwnd, IDC_TTS_CONFIRM) };

                        let prev_lang = st.config.lang_mode.clone();
                        st.config.hotkey_vk = st.pending_vk;
                        st.config.talk_mode = if hold_checked { TalkMode::Hold } else { TalkMode::Toggle };
                        if let Some(code) = st.lang_options.get(lang_idx.max(0) as usize) {
                            st.config.lang_mode = code.clone();
                        }
                        st.config.output_mode = OutputMode::from_index(out_idx);
                        st.config.smart_format = smart_checked;
                        st.config.auto_pause_media = auto_pause_checked;
                        st.config.debug_log = debug_log_level;
                        st.config.flow_launcher_enabled = flow_launcher_checked;
                        st.config.show_result_pill = result_pill_checked;
                        st.config.tts_confirm_commands = tts_confirm_checked;
                        if !tts_confirm_checked {
                            st.tts.stop();
                        }
                        if !result_pill_checked {
                            st.toast = None;
                            position_and_show_pill(st);
                        }
                        st.debug_logger.set_level(debug_log_level);
                        sync_debug_stats_timer(st);
                        sync_palette_hotkey(st);
                        sync_hf_runtime_cfg(st);
                        st.capturing_key = false;

                        HotkeyHook::set_hotkey(st.config.hotkey_vk);
                        let _ = st.config.save();
                        update_tray_icon(st);

                        if st.config.lang_mode != prev_lang && !st.config.lang_mode.eq_ignore_ascii_case("auto") {
                            let _ = st.worker_tx.send(EngineCmd::Preload(st.config.lang_mode.clone()));
                        }
                    });
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
                IDC_BTN_CANCEL => {
                    HotkeyHook::set_capturing(false);
                    with_state(|st| {
                        st.capturing_key = false;
                    });
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            HotkeyHook::set_capturing(false);
            with_state(|st| {
                st.capturing_key = false;
            });
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            with_state(|st| {
                st.settings_hwnd = ptr::null_mut();
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
