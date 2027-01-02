//! Ephemeral zero-idle-RAM subcommand dispatcher for `tinyjarvis.exe`.
//!
//! Invoked via self-spawn **before** `CreateMutexW` so the short-lived child handles
//! editable keyboard input (`TextInputFramework.dll`), WinRT scheduled alarms
//! (`Windows.UI.Notifications.dll`), and COM SAPI TTS (`sapi.dll`), then exits immediately
//! so the resident tray process keeps 0 bytes of those OS DLLs loaded.
//!
//! Modes:
//! - `--palette`: silent nighttime keyboard command bar (`Alt+S`)
//! - `--alarm-add <filetime_100ns> <is_alarm_0_1> <task...>`
//! - `--alarm-list`
//! - `--alarm-cancel [filter]`
//! - `--tts [--voice <substring>]` (reads UTF-8 text from stdin)

use std::cell::RefCell;
use std::io::Read;
use std::mem::{size_of, zeroed};
use std::process::ExitCode;
use std::ptr;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use crate::config::Config;
use crate::helper_client::list_windows_alarms;
use crate::launcher::{
    ActionPlan, CommandTable, NativeAction, RiskTier, execute_native_action,
    extract_launcher_query, inspect_explorer_hwnd, query_explorer_dir_for_window, resolve_action,
};
use crate::llm::{self, LlmRequest};
use crate::output;
use crate::win_util::{
    DARK_BG_COLOR, DARK_CTRL_COLOR, DARK_TEXT_COLOR, apply_control_theme, apply_window_theme,
    create_ui_font, is_windows_dark_mode, rgb, wide,
};

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::DateTime;
use windows::UI::Notifications::{ScheduledToastNotification, ToastNotificationManager};
use windows::Win32::Media::Speech::{
    ISpObjectTokenCategory, ISpVoice, SPCAT_VOICES, SPF_IS_NOT_XML, SpObjectTokenCategory, SpVoice,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::HSTRING;

use windows_sys::Win32::Foundation::{
    COLORREF, CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HINSTANCE, HWND, LPARAM,
    LRESULT, SYSTEMTIME, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID,
    RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::System::Time::FileTimeToSystemTime;
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL,
    ES_MULTILINE, ES_READONLY, FindWindowW, GetClientRect, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, HWND_TOPMOST, IDC_ARROW, LoadCursorW,
    MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
    SW_SHOW, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_PAINT,
    WM_SETFONT, WNDCLASSEXW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    WS_VSCROLL,
};

const AUMIDS: [&str; 2] = [
    "Microsoft.WindowsAlarms_8wekyb3d8bbwe!App",
    "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe",
];

const PALETTE_CLASS: &str = "TinyJarvisPaletteWnd";
const PALETTE_MUTEX: &str = "Local\\TinyJarvisPaletteMutex";

const PALETTE_W: i32 = 540;
const PALETTE_H_COMPACT: i32 = 76;
const PALETTE_H_EXPANDED: i32 = 240;

const IDC_INPUT: isize = 3001;
const IDC_RESULT: isize = 3002;
const WM_APP_ASYNC_DONE: u32 = WM_APP + 50;

/// Dispatches ephemeral self-spawned subcommands before acquiring the tray mutex.
/// Returns `Some(ExitCode)` when `mode` is a known subcommand, or `None` for normal tray startup.
pub fn try_dispatch_subcommand(mode: &str, rest: &[String]) -> Option<ExitCode> {
    let code = match mode {
        "--alarm-add" => match cmd_alarm_add(rest) {
            Ok(msg) => {
                println!("{msg}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "--alarm-list" => match cmd_alarm_list() {
            Ok(lines) => {
                for l in lines {
                    println!("{l}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "--alarm-cancel" => {
            let filter = if rest.is_empty() {
                None
            } else {
                Some(rest.join(" "))
            };
            match cmd_alarm_cancel(filter.as_deref()) {
                Ok(n) => {
                    println!("{n}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "--tts" => {
            let voice = parse_flag_value(rest, "--voice");
            match cmd_tts(voice.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "--palette" => {
            run_palette_ui();
            ExitCode::SUCCESS
        }
        _ => return None,
    };
    Some(code)
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// WinRT Scheduled Alarms / Reminders (`WpnService`)
// ---------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn format_filetime_local_hm(universal_time: i64) -> String {
    let u = universal_time as u64;
    let ft = FILETIME {
        dwLowDateTime: (u & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (u >> 32) as u32,
    };
    unsafe {
        let mut utc: SYSTEMTIME = zeroed();
        let mut local: SYSTEMTIME = zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(ptr::null(), &utc, &mut local) != 0
        {
            return format!("{:02}:{:02}", local.wHour, local.wMinute);
        }
    }
    "??:??".to_string()
}

const MAX_SCHEDULED_TOAST_ID_LEN: usize = 15;
const TICKS_PER_SEC: i64 = 10_000_000;

fn scheduled_toast_id(ft: i64, task: &str) -> String {
    // Windows ScheduledToastNotification.Id accepts at most 15 UTF-16 code units
    // (16-WCHAR internal buffer including NUL; 16 chars fails with 0x803E0120).
    let mut mix = (ft as u64) ^ fnv1a_64(task);
    mix ^= mix >> 33;
    mix = mix.wrapping_mul(0xff51_afd7_ed55_8ccd);
    mix ^= mix >> 33;
    mix &= 0x000F_FFFF_FFFF_FFFF;
    format!("ta{mix:013x}")
}

fn current_utc_filetime_100ns() -> i64 {
    unsafe {
        let mut ft: FILETIME = zeroed();
        GetSystemTimeAsFileTime(&mut ft);
        (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
    }
}

fn build_scheduled_toast(
    ft: i64,
    is_alarm: bool,
    task: &str,
) -> Result<(ScheduledToastNotification, &'static str, String), String> {
    let title = if is_alarm { "Alarm" } else { "Reminder" };
    let task_trimmed = task.trim();
    let task_clean = if task_trimmed.is_empty() {
        title
    } else {
        task_trimmed
    };
    let scenario = if is_alarm { "alarm" } else { "reminder" };
    let audio = if is_alarm {
        r#"<audio src="ms-winsoundevent:Notification.Looping.Alarm" loop="true"/>"#
    } else {
        r#"<audio src="ms-winsoundevent:Notification.Reminder"/>"#
    };
    let xml_str = format!(
        r#"<toast scenario="{scenario}"><visual><binding template="ToastGeneric"><text>{title}</text><text>{}</text></binding></visual>{audio}<actions><input id="snoozeTime" type="selection" title="Snooze" defaultInput="5"><selection id="5" content="5 min"/><selection id="15" content="15 min"/><selection id="60" content="1 hr"/></input><action activationType="system" arguments="snooze" hint-inputId="snoozeTime" content=""/><action activationType="system" arguments="dismiss" content=""/></actions></toast>"#,
        xml_escape(task_clean)
    );

    let now_ft = current_utc_filetime_100ns();
    let safe_ft = ft.max(now_ft + 2 * TICKS_PER_SEC);

    let doc = XmlDocument::new().map_err(|e| format!("XmlDocument::new failed: {e}"))?;
    doc.LoadXml(&HSTRING::from(xml_str))
        .map_err(|e| format!("LoadXml failed: {e}"))?;

    let toast = ScheduledToastNotification::CreateScheduledToastNotification(
        &doc,
        DateTime {
            UniversalTime: safe_ft,
        },
    )
    .map_err(|e| format!("CreateScheduledToastNotification failed: {e}"))?;

    let id = scheduled_toast_id(safe_ft, task_clean);
    debug_assert!(id.len() <= MAX_SCHEDULED_TOAST_ID_LEN);
    toast
        .SetId(&HSTRING::from(id))
        .map_err(|e| format!("SetId failed: {e}"))?;

    Ok((toast, title, task_clean.to_string()))
}

fn cmd_alarm_add(args: &[String]) -> Result<String, String> {
    if args.len() < 3 {
        return Err("Usage: --alarm-add <filetime_100ns> <0|1> <task>".to_string());
    }
    let ft = args[0]
        .parse::<i64>()
        .map_err(|_| "Invalid FILETIME argument".to_string())?;
    let is_alarm = args[1] == "1";
    let task = args[2..].join(" ");
    let (toast, title, task_clean) = build_scheduled_toast(ft, is_alarm, &task)?;

    let mut last_err = String::new();
    for aumid in AUMIDS {
        match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid)) {
            Ok(notifier) => match notifier.AddToSchedule(&toast) {
                Ok(()) => return Ok(format!("{title}: {task_clean}")),
                Err(e) => last_err = format!("AddToSchedule ({aumid}): {e}"),
            },
            Err(e) => last_err = format!("CreateToastNotifierWithId ({aumid}): {e}"),
        }
    }
    Err(if last_err.is_empty() {
        "Failed to schedule Windows notification".to_string()
    } else {
        last_err
    })
}

fn cmd_alarm_list() -> Result<Vec<String>, String> {
    let mut seen = Vec::<String>::new();
    let mut lines = Vec::<String>::new();
    let mut any_ok = false;
    let mut last_err = String::new();

    for aumid in AUMIDS {
        let notifier = match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid)) {
            Ok(n) => n,
            Err(e) => {
                last_err = format!("CreateToastNotifierWithId ({aumid}): {e}");
                continue;
            }
        };
        let list = match notifier.GetScheduledToastNotifications() {
            Ok(l) => l,
            Err(e) => {
                last_err = format!("GetScheduledToastNotifications ({aumid}): {e}");
                continue;
            }
        };
        any_ok = true;
        let count = list.Size().unwrap_or(0);
        for i in 0..count {
            let Ok(item) = list.GetAt(i) else { continue };
            let id = item.Id().map(|s| s.to_string()).unwrap_or_default();
            if !id.is_empty() && seen.contains(&id) {
                continue;
            }
            if !id.is_empty() {
                seen.push(id);
            }
            let when = item
                .DeliveryTime()
                .map(|dt| format_filetime_local_hm(dt.UniversalTime))
                .unwrap_or_else(|_| "??:??".to_string());
            let task = item
                .Content()
                .ok()
                .and_then(|c| c.GetElementsByTagName(&HSTRING::from("text")).ok())
                .and_then(|nodes| {
                    let n = nodes.Length().unwrap_or(0);
                    if n >= 2 {
                        nodes.Item(1).ok()?.InnerText().ok().map(|s| s.to_string())
                    } else if n == 1 {
                        nodes.Item(0).ok()?.InnerText().ok().map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Scheduled item".to_string());
            lines.push(format!("{when} — {task}"));
        }
    }

    if !any_ok && !last_err.is_empty() {
        return Err(last_err);
    }
    Ok(lines)
}

fn cmd_alarm_cancel(filter: Option<&str>) -> Result<usize, String> {
    let f_lower = filter.map(|s| s.trim().to_ascii_lowercase());
    let cancel_all = f_lower.as_deref() == Some("all");
    let mut removed = 0usize;

    for aumid in AUMIDS {
        let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid)) else {
            continue;
        };
        let Ok(list) = notifier.GetScheduledToastNotifications() else {
            continue;
        };
        let count = list.Size().unwrap_or(0);
        let mut to_remove = Vec::new();
        for i in 0..count {
            let Ok(item) = list.GetAt(i) else { continue };
            let matches = if cancel_all || f_lower.as_deref().is_none_or(str::is_empty) {
                true
            } else {
                let needle = f_lower.as_deref().unwrap_or("");
                let body = item
                    .Content()
                    .ok()
                    .and_then(|c| c.GetElementsByTagName(&HSTRING::from("text")).ok())
                    .and_then(|nodes| {
                        let n = nodes.Length().unwrap_or(0);
                        (n >= 1)
                            .then(|| nodes.Item(n - 1).ok()?.InnerText().ok().map(|s| s.to_string()))
                            .flatten()
                    })
                    .unwrap_or_default();
                body.to_ascii_lowercase().contains(needle)
            };
            if matches {
                to_remove.push(item);
                if f_lower.as_deref().is_none_or(str::is_empty) {
                    break;
                }
            }
        }
        for item in to_remove {
            if notifier.RemoveFromSchedule(&item).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Zero-Idle-RAM COM SAPI TTS (`--tts`)
// ---------------------------------------------------------------------------

fn cmd_tts(voice_filter: Option<&str>) -> Result<(), String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| format!("Failed reading TTS stdin: {e}"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        return Err(format!("CoInitializeEx failed: {hr:?}"));
    }

    let speak_res = (|| -> Result<(), String> {
        let voice: ISpVoice = unsafe {
            CoCreateInstance(&SpVoice, None, CLSCTX_ALL)
                .map_err(|e| format!("CoCreateInstance(SpVoice) failed: {e}"))?
        };
        if let Some(vf) = voice_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let needle = vf.to_ascii_lowercase();
            unsafe {
                if let Ok(cat) =
                    CoCreateInstance::<_, ISpObjectTokenCategory>(&SpObjectTokenCategory, None, CLSCTX_ALL)
                    && cat.SetId(SPCAT_VOICES, false).is_ok()
                    && let Ok(tokens) = cat.EnumTokens(None, None)
                {
                    let mut count: u32 = 0;
                    if tokens.GetCount(&mut count).is_ok() {
                        for idx in 0..count {
                            if let Ok(tok) = tokens.Item(idx)
                                && let Ok(pwstr) = tok.GetStringValue(None)
                            {
                                let desc = pwstr.to_string().unwrap_or_default();
                                windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                                if desc.to_ascii_lowercase().contains(&needle) {
                                    let _ = voice.SetVoice(&tok);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let w = wide(trimmed);
        unsafe {
            voice
                .Speak(
                    windows::core::PCWSTR(w.as_ptr()),
                    SPF_IS_NOT_XML.0 as u32,
                    None,
                )
                .map_err(|e| format!("ISpVoice::Speak failed: {e}"))?;
        }
        Ok(())
    })();

    unsafe {
        CoUninitialize();
    }
    speak_res
}

// ---------------------------------------------------------------------------
// Silent Nighttime Ephemeral Keyboard Command Bar (`--palette`)
// ---------------------------------------------------------------------------

struct PaletteState {
    cfg: Config,
    table: CommandTable,
    dark: bool,
    hwnd: HWND,
    input_hwnd: HWND,
    result_hwnd: HWND,
    font_input: HFONT,
    font_meta: HFONT,
    bg_brush: HBRUSH,
    ctrl_brush: HBRUSH,
    preview_text: String,
    preview_color: COLORREF,
    last_plan: Option<ActionPlan>,
    armed_confirm: bool,
    showing_result: bool,
    async_rx: Option<Receiver<Result<String, String>>>,
    prev_explorer: Option<(isize, Option<String>)>,
    cached_cwd: Option<Option<String>>,
}

thread_local! {
    static PALETTE: RefCell<Option<PaletteState>> = const { RefCell::new(None) };
}

fn with_palette<R>(f: impl FnOnce(&mut PaletteState) -> R) -> Option<R> {
    PALETTE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn run_palette_ui() {
    let mutex_name = wide(PALETTE_MUTEX);
    let mutex = unsafe { CreateMutexW(ptr::null(), 1, mutex_name.as_ptr()) };
    if mutex.is_null() {
        return;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Toggle behavior: pressing Alt+S again closes the open palette.
        unsafe {
            let existing = FindWindowW(wide(PALETTE_CLASS).as_ptr(), ptr::null());
            if !existing.is_null() {
                PostMessageW(existing, WM_CLOSE, 0, 0);
            }
            CloseHandle(mutex);
        }
        return;
    }

    // Capture any active File Explorer window BEFORE creating our palette steals focus.
    let prev_explorer = inspect_explorer_hwnd(unsafe { GetForegroundWindow() } as isize);

    let cfg = Config::load();
    let table = CommandTable::new(cfg.bookmarks_enabled);
    let dark = is_windows_dark_mode();
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(ptr::null()) };
    let cls = wide(PALETTE_CLASS);

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(palette_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        let x = (sx - PALETTE_W) / 2;
        let y = sy / 4;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            wide("TinyJarvis Command Bar").as_ptr(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            PALETTE_W,
            PALETTE_H_COMPACT,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            CloseHandle(mutex);
            return;
        }
        apply_window_theme(hwnd, dark);
        let rgn = CreateRoundRectRgn(0, 0, PALETTE_W + 1, PALETTE_H_COMPACT + 1, 14, 14);
        if !rgn.is_null() && SetWindowRgn(hwnd, rgn, 1) == 0 {
            DeleteObject(rgn as HGDIOBJ);
        }

        let font_input = create_ui_font(-18, 500);
        let font_meta = create_ui_font(-12, 500);
        let bg_color = if dark { DARK_BG_COLOR } else { rgb(0xF8, 0xF9, 0xFB) };
        let ctrl_color = if dark { DARK_CTRL_COLOR } else { rgb(0xFF, 0xFF, 0xFF) };
        let bg_brush = CreateSolidBrush(bg_color);
        let ctrl_brush = CreateSolidBrush(ctrl_color);

        let input_hwnd = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            16,
            14,
            PALETTE_W - 32,
            28,
            hwnd,
            IDC_INPUT as _,
            hinstance,
            ptr::null(),
        );
        SendMessageW(input_hwnd, WM_SETFONT, font_input as WPARAM, 1);
        apply_control_theme(input_hwnd, dark);

        let result_hwnd = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32,
            16,
            76,
            PALETTE_W - 32,
            PALETTE_H_EXPANDED - 92,
            hwnd,
            IDC_RESULT as _,
            hinstance,
            ptr::null(),
        );
        SendMessageW(result_hwnd, WM_SETFONT, font_meta as WPARAM, 1);
        apply_control_theme(result_hwnd, dark);

        PALETTE.with(|cell| {
            *cell.borrow_mut() = Some(PaletteState {
                cfg,
                table,
                dark,
                hwnd,
                input_hwnd,
                result_hwnd,
                font_input,
                font_meta,
                bg_brush,
                ctrl_brush,
                preview_text: "Silent mode — youtube <q>, open <site/app/folder>, remind ..., math, ask <q>"
                    .to_string(),
                preview_color: if dark {
                    rgb(0x9C, 0xA3, 0xAF)
                } else {
                    rgb(0x4B, 0x55, 0x63)
                },
                last_plan: None,
                armed_confirm: false,
                showing_result: false,
                async_rx: None,
                prev_explorer,
                cached_cwd: None,
            });
        });

        SetForegroundWindow(hwnd);
        SetFocus(input_hwnd);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            if msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_KEYDOWN {
                if msg.wParam == VK_ESCAPE as usize {
                    DestroyWindow(hwnd);
                    continue;
                }
                if msg.wParam == VK_RETURN as usize {
                    if handle_enter_key() {
                        DestroyWindow(hwnd);
                    }
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        CloseHandle(mutex);
    }
}

fn read_input_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if got <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn update_preview(st: &mut PaletteState) {
    let raw = read_input_text(st.input_hwnd);
    let trimmed = raw.trim();
    st.armed_confirm = false;
    if trimmed.is_empty() {
        st.last_plan = None;
        st.preview_text =
            "Silent mode — youtube <q>, open <site/app/folder>, remind ..., math, ask <q>"
                .to_string();
        st.preview_color = if st.dark {
            rgb(0x9C, 0xA3, 0xAF)
        } else {
            rgb(0x4B, 0x55, 0x63)
        };
    } else {
        let stripped = extract_launcher_query(trimmed, &st.cfg.flow_launcher_wake_words)
            .unwrap_or_else(|| trimmed.to_string());
        // Lazy-query the captured File Explorer HWND at most ONCE (zero powershell.exe per keystroke).
        let prev_exp = st.prev_explorer.clone();
        let cached_cwd = &mut st.cached_cwd;
        let mut cwd_fn = || -> Option<String> {
            let (hwnd_val, tab) = prev_exp.as_ref()?;
            if let Some(ref cached) = *cached_cwd {
                return cached.clone();
            }
            let queried = query_explorer_dir_for_window(*hwnd_val, tab.as_deref());
            *cached_cwd = Some(queried.clone());
            queried
        };
        match resolve_action(&stripped, &st.table.catalog, None, &mut cwd_fn) {
            Ok(plan) => {
                if matches!(plan.action, NativeAction::Unmatched { .. }) {
                    st.preview_text = format!("No match for \"{stripped}\" (try: search {stripped})");
                    st.preview_color = rgb(0xFF, 0x7A, 0x7A);
                    st.last_plan = None;
                } else {
                    match plan.tier {
                        RiskTier::Safe => {
                            st.preview_text = format!("Enter → {}", plan.label);
                            st.preview_color = rgb(0x3D, 0xD5, 0xB8);
                        }
                        RiskTier::Confirm => {
                            st.preview_text = format!(
                                "CONFIRM required → {} (press Enter twice)",
                                plan.label
                            );
                            st.preview_color = rgb(0xFF, 0xB8, 0x4D);
                        }
                    }
                    st.last_plan = Some(plan);
                }
            }
            Err(e) => {
                st.preview_text = e;
                st.preview_color = rgb(0xFF, 0x7A, 0x7A);
                st.last_plan = None;
            }
        }
    }
    unsafe {
        InvalidateRect(st.hwnd, ptr::null(), 1);
    }
}

fn expand_for_result(st: &mut PaletteState, text: &str, status: &str, color: COLORREF) {
    st.showing_result = true;
    st.preview_text = status.to_string();
    st.preview_color = color;
    unsafe {
        SetWindowPos(
            st.hwnd,
            HWND_TOPMOST,
            0,
            0,
            PALETTE_W,
            PALETTE_H_EXPANDED,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        let rgn = CreateRoundRectRgn(0, 0, PALETTE_W + 1, PALETTE_H_EXPANDED + 1, 14, 14);
        if !rgn.is_null() && SetWindowRgn(st.hwnd, rgn, 1) == 0 {
            DeleteObject(rgn as HGDIOBJ);
        }
        let crlf = text.replace("\r\n", "\n").replace('\n', "\r\n");
        SetWindowTextW(st.result_hwnd, wide(&crlf).as_ptr());
        ShowWindow(st.result_hwnd, SW_SHOW);
        InvalidateRect(st.hwnd, ptr::null(), 1);
    }
}

/// Returns `true` when the palette window should close immediately.
fn handle_enter_key() -> bool {
    with_palette(|st| {
        if st.showing_result && !st.armed_confirm && st.last_plan.is_none() {
            return true;
        }
        let Some(plan) = st.last_plan.clone() else {
            return false;
        };
        if plan.tier == RiskTier::Confirm && !st.armed_confirm {
            st.armed_confirm = true;
            st.preview_text = format!(
                "PRESS ENTER AGAIN to execute: {}  (Esc to cancel)",
                plan.label
            );
            st.preview_color = rgb(0xFF, 0xB8, 0x4D);
            unsafe {
                InvalidateRect(st.hwnd, ptr::null(), 1);
            }
            return false;
        }

        // Async silent LLM query or alarm list inside expanded result pane
        match plan.action {
            NativeAction::LlmAsk { prompt } => {
                let endpoint = st.cfg.llm_endpoint.clone();
                let model = st.cfg.llm_model.clone();
                let hwnd_raw = st.hwnd as isize;
                let (tx, rx) = mpsc::channel();
                st.async_rx = Some(rx);
                st.last_plan = None;
                st.preview_text = "Querying localhost LLM (silent)...".to_string();
                st.preview_color = rgb(0x6C, 0xB4, 0xEE);
                unsafe {
                    InvalidateRect(st.hwnd, ptr::null(), 1);
                }
                thread::spawn(move || {
                    let res = llm::query_chat_completion(&LlmRequest {
                        endpoint: &endpoint,
                        model: &model,
                        system_prompt: "Answer clearly and concisely in plain text.",
                        user_prompt: &prompt,
                        max_tokens: 256,
                    });
                    if let Ok(ref ans) = res {
                        let _ = output::set_clipboard_text_pub(ans);
                    }
                    let _ = tx.send(res);
                    unsafe {
                        PostMessageW(hwnd_raw as HWND, WM_APP_ASYNC_DONE, 0, 0);
                    }
                });
                false
            }
            NativeAction::AlarmList => {
                st.last_plan = None;
                match list_windows_alarms() {
                    Ok(items) => {
                        let body = if items.is_empty() {
                            "No scheduled alarms or reminders.".to_string()
                        } else {
                            items.join("\n")
                        };
                        expand_for_result(
                            st,
                            &body,
                            "Scheduled alarms & reminders (Esc to close)",
                            rgb(0x3D, 0xD5, 0xB8),
                        );
                    }
                    Err(e) => {
                        expand_for_result(st, &e, "Error", rgb(0xFF, 0x7A, 0x7A));
                    }
                }
                false
            }
            NativeAction::CopyMath { expr, value } => {
                let _ = output::set_clipboard_text_pub(&value);
                st.last_plan = None;
                expand_for_result(
                    st,
                    &format!("{expr}\n= {value}"),
                    "Copied to clipboard (Esc to close)",
                    rgb(0x3D, 0xD5, 0xB8),
                );
                false
            }
            other => match execute_native_action(&other) {
                Ok(_) => true,
                Err(e) => {
                    st.preview_text = e;
                    st.preview_color = rgb(0xFF, 0x7A, 0x7A);
                    unsafe {
                        InvalidateRect(st.hwnd, ptr::null(), 1);
                    }
                    false
                }
            },
        }
    })
    .unwrap_or(true)
}

unsafe extern "system" fn palette_wnd_proc(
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
            let mut rc = zeroed();
            GetClientRect(hwnd, &mut rc);

            if let Some((dark, bg_brush, preview, pcolor, font_meta)) = with_palette(|st| {
                (
                    st.dark,
                    st.bg_brush,
                    st.preview_text.clone(),
                    st.preview_color,
                    st.font_meta,
                )
            }) {
                FillRect(hdc, &rc, bg_brush);
                let border = CreatePen(
                    PS_SOLID,
                    1,
                    if dark { rgb(0x3E, 0x44, 0x52) } else { rgb(0xD1, 0xD5, 0xDB) },
                );
                let old_pen = SelectObject(hdc, border as HGDIOBJ);
                let old_brush = SelectObject(hdc, bg_brush as HGDIOBJ);
                RoundRect(hdc, 0, 0, rc.right, rc.bottom, 14, 14);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                DeleteObject(border as HGDIOBJ);

                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, pcolor);
                let old_font = SelectObject(hdc, font_meta as HGDIOBJ);
                let mut text_rc = windows_sys::Win32::Foundation::RECT {
                    left: 16,
                    top: 46,
                    right: rc.right - 16,
                    bottom: 68,
                };
                let mut w = wide(&preview);
                DrawTextW(
                    hdc,
                    w.as_mut_ptr(),
                    -1,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                SelectObject(hdc, old_font);
            }

            EndPaint(hwnd, &ps);
            0
        },
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            if let Some((dark, ctrl_brush)) = with_palette(|st| (st.dark, st.ctrl_brush)) {
                let hdc = wparam as HDC;
                unsafe {
                    SetTextColor(
                        hdc,
                        if dark {
                            DARK_TEXT_COLOR
                        } else {
                            rgb(0x11, 0x18, 0x27)
                        },
                    );
                    SetBkColor(
                        hdc,
                        if dark {
                            DARK_CTRL_COLOR
                        } else {
                            rgb(0xFF, 0xFF, 0xFF)
                        },
                    );
                }
                return ctrl_brush as LRESULT;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == IDC_INPUT && code == EN_CHANGE {
                with_palette(|st| {
                    if st.showing_result {
                        st.showing_result = false;
                        unsafe {
                            ShowWindow(st.result_hwnd, SW_HIDE);
                            SetWindowPos(
                                st.hwnd,
                                HWND_TOPMOST,
                                0,
                                0,
                                PALETTE_W,
                                PALETTE_H_COMPACT,
                                SWP_NOMOVE | SWP_NOZORDER,
                            );
                            let rgn =
                                CreateRoundRectRgn(0, 0, PALETTE_W + 1, PALETTE_H_COMPACT + 1, 14, 14);
                            if !rgn.is_null() && SetWindowRgn(st.hwnd, rgn, 1) == 0 {
                                DeleteObject(rgn as HGDIOBJ);
                            }
                        }
                    }
                    update_preview(st);
                });
            }
            0
        }
        WM_APP_ASYNC_DONE => {
            with_palette(|st| {
                if let Some(rx) = st.async_rx.take()
                    && let Ok(res) = rx.try_recv()
                {
                    match res {
                        Ok(ans) => expand_for_result(
                            st,
                            &ans,
                            "Answer copied to clipboard (Esc to close)",
                            rgb(0x6C, 0xB4, 0xEE),
                        ),
                        Err(e) => expand_for_result(st, &e, "LLM Error", rgb(0xFF, 0x7A, 0x7A)),
                    }
                }
            });
            0
        }
        WM_ACTIVATE => {
            if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
                let keep_open = with_palette(|st| st.showing_result).unwrap_or(false);
                if !keep_open {
                    unsafe {
                        DestroyWindow(hwnd);
                    }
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
            with_palette(|st| unsafe {
                if !st.font_input.is_null() {
                    DeleteObject(st.font_input as HGDIOBJ);
                }
                if !st.font_meta.is_null() {
                    DeleteObject(st.font_meta as HGDIOBJ);
                }
                if !st.bg_brush.is_null() {
                    DeleteObject(st.bg_brush as HGDIOBJ);
                }
                if !st.ctrl_brush.is_null() {
                    DeleteObject(st.ctrl_brush as HGDIOBJ);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_escapes_entities_and_strips_control_chars() {
        let raw = "Buy <milk> & \"eggs\" 'now'\x00\x07\x1f\tok\n";
        let escaped = xml_escape(raw);
        assert_eq!(escaped, "Buy &lt;milk&gt; &amp; &quot;eggs&quot; &apos;now&apos;\tok\n");
    }

    #[test]
    fn scheduled_toast_id_fits_winrt_15_char_limit_and_is_distinct() {
        let id1 = scheduled_toast_id(134_000_000_000_000_000, "take pills");
        let id2 = scheduled_toast_id(134_000_000_000_000_000, "call mom");
        let id3 = scheduled_toast_id(134_000_000_000_000_001, "take pills");
        for id in [&id1, &id2, &id3] {
            assert_eq!(id.len(), 15);
            assert!(id.len() <= MAX_SCHEDULED_TOAST_ID_LEN);
            assert!(id.starts_with("ta"));
            assert!(id.bytes().all(|b| b.is_ascii_alphanumeric()));
        }
        assert_ne!(id1, id2);
        assert_ne!(id1, id3);
    }

    #[test]
    fn build_scheduled_toast_sets_id_without_winrt_error() {
        let future_ft = current_utc_filetime_100ns() + 600 * TICKS_PER_SEC;
        let (alarm, alarm_title, alarm_task) =
            build_scheduled_toast(future_ft, true, "alarm").expect("alarm toast should build");
        assert_eq!(alarm_title, "Alarm");
        assert_eq!(alarm_task, "alarm");
        assert!(alarm.Id().unwrap().to_string().len() <= MAX_SCHEDULED_TOAST_ID_LEN);

        let (rem, rem_title, rem_task) =
            build_scheduled_toast(0, false, "   ").expect("reminder toast with empty task & past ft should build");
        assert_eq!(rem_title, "Reminder");
        assert_eq!(rem_task, "Reminder");
        assert!(rem.Id().unwrap().to_string().len() <= MAX_SCHEDULED_TOAST_ID_LEN);
        assert!(rem.DeliveryTime().unwrap().UniversalTime > current_utc_filetime_100ns());
    }

    #[test]
    fn parse_flag_value_extracts_following_arg() {
        let args = vec!["--foo".to_string(), "--voice".to_string(), "Zira".to_string()];
        assert_eq!(parse_flag_value(&args, "--voice").as_deref(), Some("Zira"));
        assert_eq!(parse_flag_value(&args, "--missing"), None);
        assert_eq!(parse_flag_value(&args[..2], "--voice"), None);
    }
}
