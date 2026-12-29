use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::mpsc::Sender;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateBitmap,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW,
    Ellipse, EndPaint, FillRect, HBRUSH, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID,
    RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
    DT_LEFT, DT_SINGLELINE, DT_VCENTER,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, CreateIconIndirect, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, ES_READONLY, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, HMENU,
    HWND_TOPMOST, ICON_BIG, ICON_SMALL, ICONINFO, IDC_ARROW, KillTimer, LWA_ALPHA, LoadCursorW,
    MENU_ITEM_FLAGS, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostQuitMessage,
    RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_RBUTTONUP,
    WM_SETFONT, WM_SETICON, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_GROUP, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::audio::Recorder;
use crate::config::{Config, OutputMode, TalkMode, lang_display_name, vk_to_name};
use crate::engine::{EngineCmd, STATUS_ERROR, WM_APP_STATUS};
use crate::hotkey::{HotkeyHook, WM_APP_HOTKEY_DOWN, WM_APP_HOTKEY_UP, WM_APP_KEY_CAPTURED};

const WM_APP_TRAY: u32 = WM_APP + 10;

// Tray menu IDs
const IDM_SETTINGS: usize = 1001;
const IDM_EXIT: usize = 1002;
const IDM_TALK_HOLD: usize = 1010;
const IDM_TALK_TOGGLE: usize = 1011;
const IDM_OUT_AUTOPASTE: usize = 1030;
const IDM_OUT_SENDINPUT: usize = 1031;
const IDM_OUT_CLIPBOARD: usize = 1032;
const IDM_SMART_FORMAT: usize = 1040;
const IDM_LANG_BASE: usize = 1100;

// Settings dialog control IDs
const IDC_HOTKEY_EDIT: isize = 2001;
const IDC_HOTKEY_CHANGE: isize = 2002;
const IDC_TALK_HOLD: isize = 2003;
const IDC_TALK_TOGGLE: isize = 2004;
const IDC_LANG_COMBO: isize = 2005;
const IDC_OUT_COMBO: isize = 2006;
const IDC_SMART_FORMAT: isize = 2009;
const IDC_BTN_SAVE: isize = 2007;
const IDC_BTN_CANCEL: isize = 2008;

const BST_CHECKED: usize = 1;
const COLOR_BTNFACE_BRUSH: isize = 15 + 1;

// Floating dictation pill dimensions & animation
const PILL_W: i32 = 152;
const PILL_H: i32 = 34;
const TIMER_ANIM_ID: usize = 1;
const TIMER_ANIM_MS: u32 = 50;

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
    lang_options: Vec<String>,
    status: AppStatus,
    anim_tick: u32,
    bar_levels: [f32; 4],
    recorder: Option<Recorder>,
    worker_tx: Sender<EngineCmd>,
    hinstance: HINSTANCE,
    main_hwnd: HWND,
    dot_hwnd: HWND,
    settings_hwnd: HWND,
    icon_idle: HICON,
    icon_rec: HICON,
    icon_busy: HICON,
    font: HFONT,
    pill_font: HFONT,
    pending_vk: u32,
    capturing_key: bool,
    last_info: String,
}

thread_local! {
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn run(
    config: Config,
    available_langs: Vec<String>,
    has_lid: bool,
    worker_tx: Sender<EngineCmd>,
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

    let icon_idle = create_app_icon(
        (0x12, 0x26, 0x2E),
        IconGlyph::Mic {
            fg: (0xF2, 0xF7, 0xF8),
            accent: (0x3D, 0xD5, 0xB8),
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
            SetWindowRgn(dot_hwnd, rgn, 0);
            SetLayeredWindowAttributes(dot_hwnd, 0, 238, LWA_ALPHA);
        }

        let font = create_ui_font(-13, 400);
        let pill_font = create_ui_font(-13, 600);

        let pending_vk = config.hotkey_vk;
        APP_STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                config,
                lang_options,
                status: AppStatus::Idle,
                anim_tick: 0,
                bar_levels: [0.0; 4],
                recorder: None,
                worker_tx,
                hinstance,
                main_hwnd,
                dot_hwnd,
                settings_hwnd: ptr::null_mut(),
                icon_idle,
                icon_rec,
                icon_busy,
                font,
                pill_font,
                pending_vk,
                capturing_key: false,
                last_info: String::new(),
            });
        });

        add_tray_icon();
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

fn create_ui_font(height: i32, weight: i32) -> HFONT {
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
    let status = match state.status {
        AppStatus::Idle => "Ready",
        AppStatus::Recording => "Listening...",
        AppStatus::Transcribing => "Transcribing...",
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

fn update_tray_icon(st: &AppState) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = st.main_hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_ICON | NIF_TIP;
        nid.hIcon = match st.status {
            AppStatus::Idle => st.icon_idle,
            AppStatus::Recording => st.icon_rec,
            AppStatus::Transcribing => st.icon_busy,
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

fn position_and_show_pill(st: &mut AppState) {
    if st.dot_hwnd.is_null() {
        return;
    }
    unsafe {
        match st.status {
            AppStatus::Idle => {
                st.bar_levels = [0.0; 4];
                KillTimer(st.dot_hwnd, TIMER_ANIM_ID);
                ShowWindow(st.dot_hwnd, SW_HIDE);
            }
            AppStatus::Recording | AppStatus::Transcribing => {
                st.anim_tick = 0;
                st.bar_levels = [0.0; 4];
                let mut wa: RECT = zeroed();
                let ok = SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    &mut wa as *mut RECT as *mut _,
                    0,
                );
                let (x, y) = if ok != 0 {
                    let cx = (wa.left + wa.right - PILL_W) / 2;
                    let by = wa.bottom - PILL_H - 18;
                    (cx, by)
                } else {
                    let sx = GetSystemMetrics(SM_CXSCREEN);
                    let sy = GetSystemMetrics(SM_CYSCREEN);
                    ((sx - PILL_W) / 2, sy - PILL_H - 64)
                };
                SetWindowPos(
                    st.dot_hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    PILL_W,
                    PILL_H,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                ShowWindow(st.dot_hwnd, SW_SHOWNOACTIVATE);
                SetTimer(st.dot_hwnd, TIMER_ANIM_ID, TIMER_ANIM_MS, None);
                InvalidateRect(st.dot_hwnd, ptr::null(), 0);
            }
        }
    }
}

fn set_status(st: &mut AppState, status: AppStatus) {
    st.status = status;
    update_tray_icon(st);
    position_and_show_pill(st);
}

fn start_recording(st: &mut AppState) {
    if st.status != AppStatus::Idle {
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
    let Some(rec) = st.recorder.take() else {
        return;
    };
    let audio = rec.stop();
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

        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, IDM_EXIT, "Exit");

        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(st.main_hwnd);
        TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, st.main_hwnd, ptr::null());
        DestroyMenu(menu);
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
    let h = 282;
    let (x, y) = unsafe {
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        ((sx - w) / 2, (sy - h) / 2)
    };

    unsafe {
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

        let btn_save = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Save").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            162,
            210,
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
            210,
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
        WM_APP_STATUS => {
            let ptr = lparam as *mut String;
            let text = if !ptr.is_null() {
                unsafe { *Box::from_raw(ptr) }
            } else {
                String::new()
            };
            with_state(|st| {
                if wparam == STATUS_ERROR {
                    st.last_info = format!("Error: {text}");
                } else if !text.is_empty() {
                    st.last_info = text;
                }
                set_status(st, AppStatus::Idle);
            });
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            with_state(|st| {
                let mut changed = false;
                match id {
                    IDM_SETTINGS => open_settings_dialog(st),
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
                    let _ = st.config.save();
                    update_tray_icon(st);
                }
            });
            0
        }
        WM_DESTROY => {
            with_state(|st| {
                st.recorder.take();
                let _ = st.worker_tx.send(EngineCmd::Shutdown);
                remove_tray_icon(st);
                if !st.dot_hwnd.is_null() {
                    unsafe {
                        KillTimer(st.dot_hwnd, TIMER_ANIM_ID);
                        DestroyWindow(st.dot_hwnd);
                    }
                }
                if !st.settings_hwnd.is_null() {
                    unsafe {
                        DestroyWindow(st.settings_hwnd);
                    }
                }
                unsafe {
                    if !st.icon_idle.is_null() {
                        DestroyIcon(st.icon_idle);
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
            if wparam == TIMER_ANIM_ID {
                with_state(|st| {
                    st.anim_tick = st.anim_tick.wrapping_add(1);
                    if st.status == AppStatus::Recording {
                        let raw = st.recorder.as_ref().map_or(0.0, |r| r.level());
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
                            st.bar_levels[i] = if next < 0.015 { 0.0 } else { next };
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

            // Double-buffered paint for crisp, flicker-free animation.
            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, PILL_W, PILL_H);
            let old_bmp = SelectObject(mem_dc, mem_bmp as HGDIOBJ);

            let rc = RECT {
                left: 0,
                top: 0,
                right: PILL_W,
                bottom: PILL_H,
            };

            let bg_brush = CreateSolidBrush(rgb(0x16, 0x18, 0x1D));
            let border_pen = CreatePen(PS_SOLID, 1, rgb(0x36, 0x3B, 0x46));
            FillRect(mem_dc, &rc, bg_brush);
            let old_brush = SelectObject(mem_dc, bg_brush as HGDIOBJ);
            let old_pen = SelectObject(mem_dc, border_pen as HGDIOBJ);
            RoundRect(mem_dc, 0, 0, PILL_W, PILL_H, PILL_H, PILL_H);
            SelectObject(mem_dc, old_brush);
            SelectObject(mem_dc, old_pen);
            DeleteObject(bg_brush as HGDIOBJ);
            DeleteObject(border_pen as HGDIOBJ);

            let (status, tick, bar_levels, pill_font) = with_state(|st| {
                (st.status, st.anim_tick, st.bar_levels, st.pill_font)
            })
            .unwrap_or((AppStatus::Idle, 0, [0.0; 4], ptr::null_mut()));

            match status {
                AppStatus::Recording => {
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
                }
                AppStatus::Transcribing => {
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
                }
                AppStatus::Idle => {}
            }

            BitBlt(hdc, 0, 0, PILL_W, PILL_H, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp as HGDIOBJ);
            DeleteDC(mem_dc);

            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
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
                        let hold_checked = unsafe {
                            let r = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                                hwnd,
                                IDC_TALK_HOLD as i32,
                            );
                            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                                r,
                                BM_GETCHECK,
                                0,
                                0,
                            ) == BST_CHECKED as isize
                        };
                        let lang_idx = unsafe {
                            let cb = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                                hwnd,
                                IDC_LANG_COMBO as i32,
                            );
                            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                                cb,
                                CB_GETCURSEL,
                                0,
                                0,
                            ) as i32
                        };
                        let out_idx = unsafe {
                            let cb = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                                hwnd,
                                IDC_OUT_COMBO as i32,
                            );
                            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                                cb,
                                CB_GETCURSEL,
                                0,
                                0,
                            ) as i32
                        };

                        let smart_checked = unsafe {
                            let cb = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(
                                hwnd,
                                IDC_SMART_FORMAT as i32,
                            );
                            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                                cb,
                                BM_GETCHECK,
                                0,
                                0,
                            ) == BST_CHECKED as isize
                        };

                        let prev_lang = st.config.lang_mode.clone();
                        st.config.hotkey_vk = st.pending_vk;
                        st.config.talk_mode = if hold_checked { TalkMode::Hold } else { TalkMode::Toggle };
                        if let Some(code) = st.lang_options.get(lang_idx.max(0) as usize) {
                            st.config.lang_mode = code.clone();
                        }
                        st.config.output_mode = OutputMode::from_index(out_idx);
                        st.config.smart_format = smart_checked;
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
