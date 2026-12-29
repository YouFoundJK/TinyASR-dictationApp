use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::mpsc::Sender;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, CreateFontW,
    CreatePen, CreateSolidBrush, DIB_RGB_COLORS, DeleteObject, Ellipse, HBRUSH, HFONT, HGDIOBJ,
    PS_SOLID, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, CreateIconIndirect, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, ES_READONLY, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, HMENU,
    HWND_TOPMOST, ICONINFO, IDC_ARROW, LoadCursorW, LWA_COLORKEY, MENU_ITEM_FLAGS, MF_CHECKED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostQuitMessage, RegisterClassExW,
    SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos, SetWindowTextW, ShowWindow,
    SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_GROUP, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, FillRect, PAINTSTRUCT};

use crate::audio::Recorder;
use crate::config::{Config, LangMode, OutputMode, TalkMode, vk_to_name};
use crate::engine::{EngineCmd, STATUS_ERROR, WM_APP_STATUS};
use crate::hotkey::{HotkeyHook, WM_APP_HOTKEY_DOWN, WM_APP_HOTKEY_UP, WM_APP_KEY_CAPTURED};

const WM_APP_TRAY: u32 = WM_APP + 10;

// Tray menu IDs
const IDM_SETTINGS: usize = 1001;
const IDM_EXIT: usize = 1002;
const IDM_TALK_HOLD: usize = 1010;
const IDM_TALK_TOGGLE: usize = 1011;
const IDM_LANG_AUTO: usize = 1020;
const IDM_LANG_EN: usize = 1021;
const IDM_LANG_HI: usize = 1022;
const IDM_LANG_ML: usize = 1023;
const IDM_OUT_AUTOPASTE: usize = 1030;
const IDM_OUT_SENDINPUT: usize = 1031;
const IDM_OUT_CLIPBOARD: usize = 1032;

// Settings dialog control IDs
const IDC_HOTKEY_EDIT: isize = 2001;
const IDC_HOTKEY_CHANGE: isize = 2002;
const IDC_TALK_HOLD: isize = 2003;
const IDC_TALK_TOGGLE: isize = 2004;
const IDC_LANG_COMBO: isize = 2005;
const IDC_OUT_COMBO: isize = 2006;
const IDC_BTN_SAVE: isize = 2007;
const IDC_BTN_CANCEL: isize = 2008;

const BST_CHECKED: usize = 1;
const COLOR_BTNFACE_BRUSH: isize = 15 + 1;

const DOT_SIZE: i32 = 24;
const DOT_COLORKEY: COLORREF = 0x00FF_00FF; // Magenta (BGR)
const COLOR_IDLE: (u8, u8, u8) = (0x2A, 0x9D, 0x8F); // Teal
const COLOR_RECORDING: (u8, u8, u8) = (0xE6, 0x39, 0x46); // Red
const COLOR_TRANSCRIBING: (u8, u8, u8) = (0xF4, 0xA2, 0x61); // Amber

const TRAY_ICON_ID: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppStatus {
    Idle,
    Recording,
    Transcribing,
}

struct AppState {
    config: Config,
    status: AppStatus,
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

pub fn run(config: Config, worker_tx: Sender<EngineCmd>, hwnd_out: &mut isize) -> Result<HWND, String> {
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(ptr::null()) };

    let main_class = wide("TinyAsrDictateMain");
    let dot_class = wide("TinyAsrDictateDot");
    let settings_class = wide("TinyAsrDictateSettings");

    unsafe {
        let wc_main = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(main_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: main_class.as_ptr(),
            hIconSm: ptr::null_mut(),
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
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: COLOR_BTNFACE_BRUSH as HBRUSH,
            lpszMenuName: ptr::null(),
            lpszClassName: settings_class.as_ptr(),
            hIconSm: ptr::null_mut(),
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
            wide("TinyASR Dot").as_ptr(),
            WS_POPUP,
            0,
            0,
            DOT_SIZE,
            DOT_SIZE,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if !dot_hwnd.is_null() {
            SetLayeredWindowAttributes(dot_hwnd, DOT_COLORKEY, 0, LWA_COLORKEY);
        }

        let font = create_ui_font();
        let icon_idle = create_circle_icon(COLOR_IDLE);
        let icon_rec = create_circle_icon(COLOR_RECORDING);
        let icon_busy = create_circle_icon(COLOR_TRANSCRIBING);

        let pending_vk = config.hotkey_vk;
        APP_STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                config,
                status: AppStatus::Idle,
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

fn create_ui_font() -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -13,
            0,
            0,
            0,
            400,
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

fn create_circle_icon(rgb: (u8, u8, u8)) -> HICON {
    let size = 16i32;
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
        let hbm_color = CreateDIBSection(ptr::null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !hbm_color.is_null() && !bits.is_null() {
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
            let cx = 7.5f32;
            let cy = 7.5f32;
            for y in 0..size {
                for x in 0..size {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let pixel = if dist <= 6.2 {
                        let (r, g, b) = rgb;
                        (0xFFu32 << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
                    } else if dist <= 7.2 {
                        // Subtle dark outline for contrast on light and dark taskbars.
                        let alpha = ((7.2 - dist) * 255.0).clamp(0.0, 255.0) as u32;
                        (alpha << 24) | 0x001A_1A1A
                    } else {
                        0x0000_0000
                    };
                    pixels[(y * size + x) as usize] = pixel;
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
        AppStatus::Recording => "Recording...",
        AppStatus::Transcribing => "Transcribing...",
    };
    let mut s = format!(
        "TinyASR Dictate [{status}] — {key} ({}, {})",
        state.config.talk_mode.as_str(),
        state.config.lang_mode.as_str().to_uppercase()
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

fn position_and_show_dot(st: &AppState) {
    if st.dot_hwnd.is_null() {
        return;
    }
    unsafe {
        match st.status {
            AppStatus::Idle => {
                ShowWindow(st.dot_hwnd, SW_HIDE);
            }
            AppStatus::Recording | AppStatus::Transcribing => {
                let mut wa: RECT = zeroed();
                let ok = SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    &mut wa as *mut RECT as *mut _,
                    0,
                );
                let (x, y) = if ok != 0 {
                    let cx = (wa.left + wa.right - DOT_SIZE) / 2;
                    let by = wa.bottom - DOT_SIZE - 18;
                    (cx, by)
                } else {
                    let sx = GetSystemMetrics(SM_CXSCREEN);
                    let sy = GetSystemMetrics(SM_CYSCREEN);
                    ((sx - DOT_SIZE) / 2, sy - DOT_SIZE - 64)
                };
                SetWindowPos(
                    st.dot_hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    DOT_SIZE,
                    DOT_SIZE,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                ShowWindow(st.dot_hwnd, SW_SHOWNOACTIVATE);
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(st.dot_hwnd, ptr::null(), 1);
            }
        }
    }
}

fn set_status(st: &mut AppState, status: AppStatus) {
    st.status = status;
    update_tray_icon(st);
    position_and_show_dot(st);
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
        lang_mode: st.config.lang_mode,
        output_mode: st.config.output_mode,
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
        append(lang_menu, check(st.config.lang_mode == LangMode::Auto), IDM_LANG_AUTO, LangMode::Auto.label());
        append(lang_menu, check(st.config.lang_mode == LangMode::En), IDM_LANG_EN, LangMode::En.label());
        append(lang_menu, check(st.config.lang_mode == LangMode::Hi), IDM_LANG_HI, LangMode::Hi.label());
        append(lang_menu, check(st.config.lang_mode == LangMode::Ml), IDM_LANG_ML, LangMode::Ml.label());
        append(menu, MF_POPUP, lang_menu as usize, "Language");

        let out_menu = CreatePopupMenu();
        append(out_menu, check(st.config.output_mode == OutputMode::AutoPaste), IDM_OUT_AUTOPASTE, OutputMode::AutoPaste.label());
        append(out_menu, check(st.config.output_mode == OutputMode::SendInput), IDM_OUT_SENDINPUT, OutputMode::SendInput.label());
        append(out_menu, check(st.config.output_mode == OutputMode::Clipboard), IDM_OUT_CLIPBOARD, OutputMode::Clipboard.label());
        append(menu, MF_POPUP, out_menu as usize, "Text Output");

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
    let h = 250;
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
        for mode in [LangMode::Auto, LangMode::En, LangMode::Hi, LangMode::Ml] {
            let w = wide(mode.label());
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(cb_lang, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            cb_lang,
            CB_SETCURSEL,
            st.config.lang_mode.to_index() as WPARAM,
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

        let btn_save = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Save").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            162,
            178,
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
            178,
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
                    IDM_LANG_AUTO => {
                        st.config.lang_mode = LangMode::Auto;
                        changed = true;
                    }
                    IDM_LANG_EN => {
                        st.config.lang_mode = LangMode::En;
                        let _ = st.worker_tx.send(EngineCmd::Preload(LangMode::En));
                        changed = true;
                    }
                    IDM_LANG_HI => {
                        st.config.lang_mode = LangMode::Hi;
                        let _ = st.worker_tx.send(EngineCmd::Preload(LangMode::Hi));
                        changed = true;
                    }
                    IDM_LANG_ML => {
                        st.config.lang_mode = LangMode::Ml;
                        let _ = st.worker_tx.send(EngineCmd::Preload(LangMode::Ml));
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
                    IDM_EXIT => unsafe {
                        DestroyWindow(hwnd);
                    },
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
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let bg_brush = CreateSolidBrush(DOT_COLORKEY);
            let rc = RECT {
                left: 0,
                top: 0,
                right: DOT_SIZE,
                bottom: DOT_SIZE,
            };
            FillRect(hdc, &rc, bg_brush);
            DeleteObject(bg_brush as HGDIOBJ);

            let status = with_state(|st| st.status).unwrap_or(AppStatus::Idle);
            let (r, g, b) = match status {
                AppStatus::Recording => COLOR_RECORDING,
                AppStatus::Transcribing => COLOR_TRANSCRIBING,
                AppStatus::Idle => COLOR_IDLE,
            };
            let color: COLORREF = (r as u32) | ((g as u32) << 8) | ((b as u32) << 16);
            let dot_brush = CreateSolidBrush(color);
            let ring_pen = CreatePen(PS_SOLID, 2, 0x001E_1E1E);
            let old_brush = SelectObject(hdc, dot_brush as HGDIOBJ);
            let old_pen = SelectObject(hdc, ring_pen as HGDIOBJ);
            Ellipse(hdc, 2, 2, DOT_SIZE - 2, DOT_SIZE - 2);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(dot_brush as HGDIOBJ);
            DeleteObject(ring_pen as HGDIOBJ);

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

                        let prev_lang = st.config.lang_mode;
                        st.config.hotkey_vk = st.pending_vk;
                        st.config.talk_mode = if hold_checked { TalkMode::Hold } else { TalkMode::Toggle };
                        st.config.lang_mode = LangMode::from_index(lang_idx);
                        st.config.output_mode = OutputMode::from_index(out_idx);
                        st.capturing_key = false;

                        HotkeyHook::set_hotkey(st.config.hotkey_vk);
                        let _ = st.config.save();
                        update_tray_icon(st);

                        if st.config.lang_mode != prev_lang && st.config.lang_mode != LangMode::Auto {
                            let _ = st.worker_tx.send(EngineCmd::Preload(st.config.lang_mode));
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
