//! Native Win32/OS action execution, alarm `FILETIME` math, Explorer `{cwd}` capture,
//! process killer (with OS denylist), and legacy Flow Launcher bridge.

use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::UI::Shell::{
    IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, IWebBrowserApp,
    SID_STopLevelBrowser, SHGetPathFromIDListW, ShellWindows,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Power::SetSuspendState;
use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows_sys::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
use windows_sys::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowTextW,
};

use crate::config::OutputMode;
use crate::helper_client;
use crate::output;
use crate::phonetic::{STRICT_CMD_THRESHOLD, best_fuzzy_match};
use crate::win_util::{CREATE_NO_WINDOW, foreground_process_path, shell_open};

use super::{AlarmTime, DirectAction, LauncherHotkey, NativeAction, SystemPowerOp};

const FLOW_POLL_INTERVAL: Duration = Duration::from_millis(20);
const FLOW_POLL_TIMEOUT: Duration = Duration::from_millis(500);
const TICKS_PER_SEC: i64 = 10_000_000;
const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SEC;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOutcome {
    pub label: String,
    pub spoken_text: Option<String>,
}

impl ExecOutcome {
    pub fn silent(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            spoken_text: None,
        }
    }

    pub fn spoken(label: impl Into<String>, spoken: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            spoken_text: Some(spoken.into()),
        }
    }
}

fn filetime_to_i64(ft: FILETIME) -> i64 {
    (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
}

/// Converts a structured [`AlarmTime`] to a future UTC Win32 `FILETIME` (100 ns intervals since 1601).
pub fn compute_alarm_filetime_100ns(time: &AlarmTime) -> Result<(i64, String), String> {
    let now_ft = unsafe {
        let mut ft: FILETIME = zeroed();
        GetSystemTimeAsFileTime(&mut ft);
        filetime_to_i64(ft)
    };
    let min_ft = now_ft + 3 * TICKS_PER_SEC;

    match *time {
        AlarmTime::RelativeSecs(secs) => {
            let delta = (secs as i64).saturating_mul(TICKS_PER_SEC);
            let target = (now_ft + delta).max(min_ft);
            Ok((target, format_relative_short(secs)))
        }
        AlarmTime::LocalClock { hour, minute } => {
            let mut local: SYSTEMTIME = unsafe { zeroed() };
            unsafe {
                GetLocalTime(&mut local);
            }
            local.wHour = hour;
            local.wMinute = minute;
            local.wSecond = 0;
            local.wMilliseconds = 0;

            let mut utc_st: SYSTEMTIME = unsafe { zeroed() };
            let mut utc_ft: FILETIME = unsafe { zeroed() };
            let ok = unsafe {
                TzSpecificLocalTimeToSystemTime(ptr::null(), &local, &mut utc_st) != 0
                    && SystemTimeToFileTime(&utc_st, &mut utc_ft) != 0
            };
            if !ok {
                return Err("Failed to convert local alarm time to UTC FILETIME".to_string());
            }
            let mut target = filetime_to_i64(utc_ft);
            if target <= min_ft {
                target += TICKS_PER_DAY;
            }
            Ok((target, format!("{hour:02}:{minute:02}")))
        }
    }
}

fn format_relative_short(secs: u64) -> String {
    if secs >= 3600 && secs % 3600 == 0 {
        format!("in {}h", secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        format!("in {}m", secs / 60)
    } else {
        format!("in {secs}s")
    }
}

pub fn execute_direct_action(action: &DirectAction) -> Result<String, String> {
    match *action {
        DirectAction::VolumeUp(steps) => {
            output::send_volume_steps(true, steps)?;
            Ok(format!("Volume +{}%", steps * 2))
        }
        DirectAction::VolumeDown(steps) => {
            output::send_volume_steps(false, steps)?;
            Ok(format!("Volume -{}%", steps * 2))
        }
        DirectAction::VolumeMute => {
            output::send_volume_mute()?;
            Ok("Mute / Unmute".to_string())
        }
        DirectAction::MediaPlayPause => {
            output::send_media_play_pause()?;
            Ok("Play / Pause".to_string())
        }
        DirectAction::MediaNext => {
            output::send_media_next()?;
            Ok("Next track".to_string())
        }
        DirectAction::MediaPrev => {
            output::send_media_prev()?;
            Ok("Previous track".to_string())
        }
    }
}

fn quote_cmd_token(token: &str) -> String {
    let clean = if token.ends_with('\\') {
        format!("{token}.")
    } else {
        token.to_string()
    };
    if clean.is_empty() || clean.contains([' ', '\t', '&', '|', '(', ')', '^', '<', '>']) {
        format!("\"{}\"", clean.replace('"', ""))
    } else {
        clean
    }
}

fn spawn_hidden_cmd_line(raw_cmd: &str, cwd: Option<&str>) -> Result<(), String> {
    let trimmed = raw_cmd.trim();
    if trimmed.is_empty() {
        return Err("Empty shell command".to_string());
    }
    let mut sh = Command::new("cmd.exe");
    sh.arg("/d")
        .arg("/s")
        .arg("/c")
        .raw_arg(format!("\"{trimmed}\""))
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = cwd {
        sh.current_dir(dir);
    }
    sh.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to run command: {e}"))
}

fn spawn_tool(program: &str, args: &[String], cwd: Option<&str>) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Fall back to `cmd.exe /d /s /c` for `.cmd`/`.bat` shims like VS Code's `code.cmd`
            // without Rust's MSVCRT `\"` escaping breaking inner quotes.
            let mut line = quote_cmd_token(program);
            for arg in args {
                line.push(' ');
                line.push_str(&quote_cmd_token(arg));
            }
            spawn_hidden_cmd_line(&line, cwd)
                .map_err(|e2| format!("Failed to launch \"{program}\": {e2}"))
        }
        Err(e) => Err(format!("Failed to launch \"{program}\": {e}")),
    }
}

fn is_protected_process(stem_lower: &str) -> bool {
    matches!(
        stem_lower,
        "system"
            | "idle"
            | "registry"
            | "memcompression"
            | "smss"
            | "csrss"
            | "wininit"
            | "services"
            | "lsass"
            | "svchost"
            | "winlogon"
            | "dwm"
            | "fontdrvhost"
            | "explorer"
            | "audiodg"
            | "conhost"
            | "sihost"
            | "taskhostw"
            | "runtimebroker"
            | "shellhost"
            | "applicationframehost"
            | "dllhost"
            | "spoolsv"
            | "searchhost"
            | "startmenuexperiencehost"
            | "ctfmon"
            | "tinyjarvis"
    )
}

fn kill_matching_processes(target: &str) -> Result<String, String> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Err("Failed to snapshot running processes".to_string());
    }

    let my_pid = std::process::id();
    let mut entries: Vec<(u32, String)> = Vec::new();
    let mut pe: PROCESSENTRY32W = unsafe { zeroed() };
    pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut pe) } != 0 {
        loop {
            if pe.th32ProcessID != my_pid && pe.th32ProcessID != 0 {
                let nul = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..nul]);
                entries.push((pe.th32ProcessID, name));
            }
            if unsafe { Process32NextW(snap, &mut pe) } == 0 {
                break;
            }
        }
    }
    unsafe {
        CloseHandle(snap);
    }

    let unique_stems: Vec<String> = {
        let mut v = Vec::new();
        for (_, name) in &entries {
            let stem = Path::new(name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(name.as_str());
            let low = stem.to_ascii_lowercase();
            if !is_protected_process(&low) && !v.contains(&low) {
                v.push(low);
            }
        }
        v
    };

    let Some(matched_stem) = best_fuzzy_match(target, &unique_stems, STRICT_CMD_THRESHOLD) else {
        return Err(format!("No running app matching \"{target}\" found."));
    };

    let mut killed = 0usize;
    for (pid, name) in entries {
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name.as_str());
        if stem.eq_ignore_ascii_case(matched_stem) {
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    if TerminateProcess(h, 1) != 0 {
                        killed += 1;
                    }
                    CloseHandle(h);
                }
            }
        }
    }

    if killed == 0 {
        return Err(format!("Could not terminate \"{matched_stem}\" (access denied)."));
    }
    Ok(format!("Closed {matched_stem} ({killed})"))
}

fn execute_power_op(op: SystemPowerOp) -> Result<String, String> {
    match op {
        SystemPowerOp::Lock => {
            if unsafe { LockWorkStation() } == 0 {
                return Err("LockWorkStation failed".to_string());
            }
            Ok("Locked PC".to_string())
        }
        SystemPowerOp::Sleep => {
            if unsafe { SetSuspendState(0, 0, 0) } == 0 {
                return Err("SetSuspendState (sleep) failed".to_string());
            }
            Ok("Sleeping PC".to_string())
        }
        SystemPowerOp::Hibernate => {
            if unsafe { SetSuspendState(1, 0, 0) } == 0 {
                return Err("SetSuspendState (hibernate) failed".to_string());
            }
            Ok("Hibernating PC".to_string())
        }
        SystemPowerOp::EmptyRecycleBin => {
            let hr = unsafe { SHEmptyRecycleBinW(ptr::null_mut(), ptr::null(), SHERB_NOCONFIRMATION) };
            // E_UNEXPECTED (0x8000FFFF) is returned when the bin is already empty.
            if hr < 0 && hr != -2147418113 {
                return Err(format!("Empty Recycle Bin failed (HRESULT 0x{hr:08X})"));
            }
            Ok("Recycle Bin emptied".to_string())
        }
        SystemPowerOp::Shutdown => {
            Command::new("shutdown.exe")
                .args(["/s", "/t", "0"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("shutdown failed: {e}"))?;
            Ok("Shutting down PC".to_string())
        }
        SystemPowerOp::Restart => {
            Command::new("shutdown.exe")
                .args(["/r", "/t", "0"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("restart failed: {e}"))?;
            Ok("Restarting PC".to_string())
        }
        SystemPowerOp::Logoff => {
            Command::new("shutdown.exe")
                .arg("/l")
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("logoff failed: {e}"))?;
            Ok("Signing out".to_string())
        }
    }
}

fn friendly_program_stem(raw: &str) -> &str {
    let trimmed = raw.trim().trim_matches('"');
    Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

fn first_cmd_token(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"').map(|(tok, _)| tok).unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    }
}

/// Produces a crisp, natural spoken confirmation phrase for Windows SAPI TTS.
pub fn spoken_confirmation_for(
    plan_label: &str,
    action: &NativeAction,
    outcome: &ExecOutcome,
) -> String {
    if let Some(ref s) = outcome.spoken_text {
        return s.clone();
    }
    match action {
        NativeAction::OpenSsh { host } => format!("Opening SSH {host}"),
        NativeAction::OpenClockApp => "Opening Clock".to_string(),
        NativeAction::DirectMedia(_)
        | NativeAction::AlarmCancel { .. }
        | NativeAction::KillProcess { .. }
        | NativeAction::SystemPower(_) => outcome.label.clone(),
        NativeAction::SpawnTool { program, .. } => {
            if program.eq_ignore_ascii_case("wt.exe") {
                "Opening Terminal".to_string()
            } else {
                format!("Opening {}", friendly_program_stem(program))
            }
        }
        NativeAction::OpenUrl { url } => {
            if let Some(rest) = plan_label.strip_prefix("Search ") {
                format!("Searching {}", rest.replace('"', ""))
            } else if let Some(rest) = plan_label.strip_prefix("Bookmark: ") {
                format!("Opening {rest}")
            } else if let Some(rest) = plan_label.strip_prefix("Settings: ") {
                format!("Opening {rest} settings")
            } else if let Some(rest) = plan_label.strip_prefix("Open ")
                && !rest.contains("://")
            {
                format!("Opening {rest}")
            } else {
                let no_scheme = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"))
                    .unwrap_or(url);
                let host = no_scheme
                    .strip_prefix("www.")
                    .unwrap_or(no_scheme)
                    .split('/')
                    .next()
                    .unwrap_or(no_scheme);
                format!("Opening {host}")
            }
        }
        NativeAction::OpenPath { path } => {
            if let Some(rest) = plan_label.strip_prefix("Folder: ") {
                format!("Opening {rest}")
            } else if let Some(rest) = plan_label.strip_prefix("Settings: ") {
                format!("Opening {rest} settings")
            } else if let Some(rest) = plan_label.strip_prefix("Launch ")
                && !rest.contains(['\\', '/'])
            {
                format!("Opening {rest}")
            } else {
                let name = Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("item");
                format!("Opening {name}")
            }
        }
        NativeAction::RunShell { cmd } => {
            let stem = friendly_program_stem(first_cmd_token(cmd));
            if stem.eq_ignore_ascii_case("wt") {
                "Opening Terminal".to_string()
            } else {
                format!("Running {stem}")
            }
        }
        _ => plan_label.to_string(),
    }
}

pub fn execute_native_action(action: &NativeAction) -> Result<ExecOutcome, String> {
    match action {
        NativeAction::DirectMedia(da) => Ok(ExecOutcome::silent(execute_direct_action(da)?)),
        NativeAction::StopTts => Ok(ExecOutcome::silent("Speech stopped")),
        NativeAction::OpenUrl { url } => {
            shell_open(url, None)?;
            Ok(ExecOutcome::silent(format!("Opened {url}")))
        }
        NativeAction::OpenPath { path } => {
            let p = Path::new(path);
            if p.exists() || path.contains('\\') || path.contains('/') {
                shell_open(path, None)?;
            } else {
                spawn_tool(path, &[], None)?;
            }
            Ok(ExecOutcome::silent(format!("Opened {path}")))
        }
        NativeAction::OpenSsh { host } => {
            if Command::new("wt.exe")
                .args(["ssh", host])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .is_err()
            {
                Command::new("cmd.exe")
                    .args(["/c", "start", "", "ssh", host])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| format!("Failed to start ssh {host}: {e}"))?;
            }
            Ok(ExecOutcome::silent(format!("SSH → {host}")))
        }
        NativeAction::SpawnTool { program, args, cwd } => {
            spawn_tool(program, args, cwd.as_deref())?;
            Ok(ExecOutcome::silent(format!("Launched {program}")))
        }
        NativeAction::RunShell { cmd } => {
            spawn_hidden_cmd_line(cmd, None)?;
            Ok(ExecOutcome::silent(format!("Ran: {cmd}")))
        }
        NativeAction::AlarmSchedule(spec) => {
            let (ft, when) = compute_alarm_filetime_100ns(&spec.time)?;
            let _ = helper_client::schedule_windows_alarm(ft, spec.is_alarm, &spec.task)?;
            let kind = if spec.is_alarm { "Alarm" } else { "Reminder" };
            Ok(ExecOutcome::spoken(
                format!("{kind} {when}: {}", spec.task),
                format!("{kind} set for {} to {}", spec.summary_time, spec.task),
            ))
        }
        NativeAction::AlarmList => {
            let items = helper_client::list_windows_alarms()?;
            if items.is_empty() {
                Ok(ExecOutcome::spoken(
                    "No scheduled alarms or reminders",
                    "You have no scheduled alarms or reminders.",
                ))
            } else {
                let summary = items.join(" | ");
                let spoken = format!("You have {} scheduled. {}", items.len(), items.join(". "));
                Ok(ExecOutcome::spoken(summary, spoken))
            }
        }
        NativeAction::AlarmCancel { filter } => {
            let removed = helper_client::cancel_windows_alarms(filter.as_deref())?;
            Ok(ExecOutcome::silent(if removed == 0 {
                "No matching alarms found".to_string()
            } else {
                format!("Cancelled {removed} alarm(s)")
            }))
        }
        NativeAction::OpenClockApp => {
            shell_open("ms-clock:", None)?;
            Ok(ExecOutcome::silent("Opened Windows Clock"))
        }
        NativeAction::ReadClock => {
            let mut st: SYSTEMTIME = unsafe { zeroed() };
            unsafe {
                GetLocalTime(&mut st);
            }
            let (h12, ampm) = match st.wHour {
                0 => (12, "AM"),
                1..=11 => (st.wHour, "AM"),
                12 => (12, "PM"),
                _ => (st.wHour - 12, "PM"),
            };
            let text = format!("{h12}:{:02} {ampm}", st.wMinute);
            Ok(ExecOutcome::spoken(text.clone(), format!("It is {text}")))
        }
        NativeAction::CopyMath { expr, value } => {
            let _ = output::set_clipboard_text_pub(value);
            Ok(ExecOutcome::spoken(
                format!("{expr} = {value} (copied)"),
                value.clone(),
            ))
        }
        NativeAction::KillProcess { target } => Ok(ExecOutcome::silent(kill_matching_processes(target)?)),
        NativeAction::SystemPower(op) => Ok(ExecOutcome::silent(execute_power_op(*op)?)),
        NativeAction::LlmAsk { .. } | NativeAction::LlmTransformSelection { .. } => {
            Err("LLM actions are handled asynchronously by the caller".to_string())
        }
        NativeAction::FlowOnly { query } | NativeAction::Unmatched { query } => {
            Err(format!("Unknown command: \"{query}\""))
        }
    }
}

// ---------------------------------------------------------------------------
// Active File Explorer Directory Capture ({cwd})
// ---------------------------------------------------------------------------

pub fn parse_explorer_tab_title(title: &str) -> Option<String> {
    let base = title
        .trim()
        .strip_suffix(" - File Explorer")
        .unwrap_or(title.trim())
        .trim();
    if base.is_empty() {
        return None;
    }
    if let Some(pos) = base.rfind(" and ") {
        let tail = base[pos + 5..].trim();
        let mut parts = tail.split_whitespace();
        if let (Some(num), Some(more), Some(tabs)) = (parts.next(), parts.next(), parts.next())
            && num.chars().all(|c| c.is_ascii_digit())
            && more.eq_ignore_ascii_case("more")
            && matches!(tabs.to_ascii_lowercase().as_str(), "tab" | "tabs")
            && parts.next().is_none()
        {
            let tab_name = base[..pos].trim();
            if !tab_name.is_empty() {
                return Some(tab_name.to_string());
            }
        }
    }
    Some(base.to_string())
}

/// Pure Win32 check (zero subprocesses): returns `(hwnd_val, active_tab_title)` if `hwnd_raw`
/// is a File Explorer (`CabinetWClass`) window.
pub fn inspect_explorer_hwnd(hwnd_raw: isize) -> Option<(isize, Option<String>)> {
    let hwnd = hwnd_raw as windows_sys::Win32::Foundation::HWND;
    if hwnd.is_null() {
        return None;
    }
    unsafe {
        let mut cls = [0u16; 64];
        let cls_len = GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32);
        if cls_len <= 0 {
            return None;
        }
        let class_name = String::from_utf16_lossy(&cls[..cls_len as usize]);
        if class_name != "CabinetWClass" {
            return None;
        }
        let mut title = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let tab = if title_len > 0 {
            parse_explorer_tab_title(&String::from_utf16_lossy(&title[..title_len as usize]))
        } else {
            None
        };
        Some((hwnd_raw, tab))
    }
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Queries the active folder path of a previously inspected File Explorer HWND via pure native
/// COM (`IShellWindows` → `IWebBrowserApp` → `IShellBrowser` → `IFolderView` → `IPersistFolder2`),
/// avoiding any `powershell.exe` subprocess overhead.
pub fn query_explorer_dir_for_window(hwnd_val: isize, active_tab: Option<&str>) -> Option<String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _guard = ComGuard(hr.is_ok());

        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let count = shell_windows.Count().ok()?;
        let mut first_path: Option<String> = None;

        for i in 0..count {
            let Ok(disp) = shell_windows.Item(&windows::core::VARIANT::from(i)) else {
                continue;
            };
            let Ok(browser) = disp.cast::<IWebBrowserApp>() else {
                continue;
            };
            let Ok(w_hwnd) = browser.HWND() else {
                continue;
            };
            if w_hwnd.0 != hwnd_val {
                continue;
            }

            let Ok(sp) = browser.cast::<IServiceProvider>() else {
                continue;
            };
            let Ok(shell_browser) = sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else {
                continue;
            };
            let Ok(shell_view) = shell_browser.QueryActiveShellView() else {
                continue;
            };
            let Ok(folder_view) = shell_view.cast::<IFolderView>() else {
                continue;
            };
            let Ok(persist) = folder_view.GetFolder::<IPersistFolder2>() else {
                continue;
            };
            let Ok(pidl) = persist.GetCurFolder() else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }

            let mut buf = [0u16; 260];
            let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
            CoTaskMemFree(Some(pidl as *const _));
            if !ok {
                continue;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = String::from_utf16_lossy(&buf[..end]).trim().to_string();
            if path.is_empty() {
                continue;
            }

            if first_path.is_none() {
                first_path = Some(path.clone());
            }
            if let Some(target_name) = active_tab
                && let Ok(loc_name) = browser.LocationName()
                && loc_name.to_string().trim().eq_ignore_ascii_case(target_name)
            {
                return Some(path);
            }
        }
        first_path
    }
}

pub fn capture_active_explorer_dir() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    let (hwnd_val, active_tab) = inspect_explorer_hwnd(hwnd as isize)?;
    query_explorer_dir_for_window(hwnd_val, active_tab.as_deref())
}

// ---------------------------------------------------------------------------
// Legacy Flow Launcher Bridge (used only when `launcher_backend = flow`)
// ---------------------------------------------------------------------------

pub fn is_flow_launcher_foreground() -> bool {
    let Some(path) = foreground_process_path() else {
        return false;
    };
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("flow.launcher.exe"))
}

pub fn send_to_flow_launcher(query: &str, hotkey: &LauncherHotkey) -> Result<(), String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(());
    }

    if !is_flow_launcher_foreground() {
        output::send_hotkey(&hotkey.modifiers, hotkey.key_vk)?;
        let deadline = Instant::now() + FLOW_POLL_TIMEOUT;
        while Instant::now() < deadline {
            if is_flow_launcher_foreground() {
                break;
            }
            thread::sleep(FLOW_POLL_INTERVAL);
        }
        if !is_flow_launcher_foreground() {
            return Err(
                "Flow Launcher did not come to the foreground; aborted pasting query.".to_string(),
            );
        }
    }

    thread::sleep(Duration::from_millis(35));
    output::send_ctrl_a()?;
    thread::sleep(Duration::from_millis(15));
    output::deliver_text_ex(query, OutputMode::AutoPaste, false)
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};
    use super::{ExecOutcome, compute_alarm_filetime_100ns, is_protected_process, parse_explorer_tab_title};
    use super::super::*;
    use super::super::catalog::{NamedTarget, parse_chromium_bookmarks_into};
    use super::super::intent::strip_conversational_fillers;
    use crate::config::ConfigSections;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_F9, VK_LWIN, VK_MENU, VK_SHIFT, VK_SPACE};

    fn test_catalog() -> Catalog {
        let mut cat = Catalog::with_builtins(false);
        cat.apply_sections(&ConfigSections {
            sites: "docs = https://docs.rs | https://docs.rs/releases/search?query={q:url}".to_string(),
            apps: "vscode = code\nobsidian = %USERPROFILE%\\Apps\\Obsidian.exe".to_string(),
            folders: "downloads = C:\\Users\\test\\Downloads\ndesktop = C:\\Users\\test\\Desktop".to_string(),
            commands: "ssh prod = cmd:wt ssh root@prod.example.com\ncursor here = cmd:cursor \"{cwd}\"".to_string(),
        });
        cat.ssh_hosts = vec![
            "chimera".to_string(),
            "chimera-compute".to_string(),
            "oracle".to_string(),
            "g1".to_string(),
        ];
        cat
    }

    #[test]
    fn parses_launcher_hotkeys_and_register_mods() {
        let hk = LauncherHotkey::parse("Alt+S").unwrap();
        assert_eq!(hk.modifiers, vec![VK_MENU]);
        assert_eq!(hk.key_vk, b'S' as u16);
        assert_eq!(hk.to_win32_register_mods(), MOD_ALT | MOD_NOREPEAT);

        let hk2 = LauncherHotkey::parse("ctrl + shift + space").unwrap();
        assert_eq!(hk2.modifiers, vec![VK_CONTROL, VK_SHIFT]);
        assert_eq!(hk2.key_vk, VK_SPACE);

        assert_eq!(
            LauncherHotkey::parse("Win+F9").unwrap(),
            LauncherHotkey {
                modifiers: vec![VK_LWIN],
                key_vk: VK_F9,
            }
        );
        assert!(LauncherHotkey::parse("").is_none());
        assert!(LauncherHotkey::parse("Alt+A+B").is_none());
    }

    #[test]
    fn extracts_exact_wake_phrases_only() {
        let wakes = default_wake_words();
        assert_eq!(
            extract_launcher_query("Hey Jarvis, youtube rust async.", &wakes),
            Some("youtube rust async".to_string())
        );
        assert_eq!(
            extract_launcher_query("Hay system, sound up twenty!", &wakes),
            Some("sound up twenty".to_string())
        );
        assert_eq!(extract_launcher_query("Jarvis, open youtube.", &wakes), None);
        assert_eq!(extract_launcher_query("System, ssh chimera.", &wakes), None);
    }

    #[test]
    fn strips_conversational_fillers() {
        assert_eq!(
            strip_conversational_fillers("Can you please search rust on youtube for me?"),
            "search rust on youtube for me?"
        );
        assert_eq!(
            strip_conversational_fillers("Could you please open youtube right now."),
            "open youtube"
        );
    }

    #[test]
    fn resolves_bidirectional_web_search_and_bookmarks() {
        let mut cat = test_catalog();
        parse_chromium_bookmarks_into(
            r#"{"roots":{"bookmark_bar":{"type":"folder","children":[{"type":"url","name":"Hacker News","url":"https://news.ycombinator.com"}]}}}"#,
            &mut cat.bookmarks,
            100,
        );
        let mut no_cwd = || None;

        let p1 = resolve_action("search youtube for acoustic echo cancellation", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(p1.tier, RiskTier::Safe);
        assert_eq!(
            p1.action,
            NativeAction::OpenUrl {
                url: "https://www.youtube.com/results?search_query=acoustic%20echo%20cancellation".to_string()
            }
        );

        let p2 = resolve_action("search acoustic echo cancellation on youtube", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(p2.action, p1.action);

        let p3 = resolve_action("youtube rust async", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(
            p3.action,
            NativeAction::OpenUrl {
                url: "https://www.youtube.com/results?search_query=rust%20async".to_string()
            }
        );

        let p4 = resolve_action("search docs for tokio", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(
            p4.action,
            NativeAction::OpenUrl {
                url: "https://docs.rs/releases/search?query=tokio".to_string()
            }
        );

        let p5 = resolve_action("open hacker news", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(
            p5.action,
            NativeAction::OpenUrl {
                url: "https://news.ycombinator.com".to_string()
            }
        );
    }

    #[test]
    fn resolves_risk_tiers_correctly() {
        let cat = test_catalog();
        let mut no_cwd = || None;

        let lock = resolve_action("lock screen", &cat, None, &mut no_cwd).unwrap();
        assert_eq!(lock.tier, RiskTier::Safe);
        assert_eq!(lock.action, NativeAction::SystemPower(SystemPowerOp::Lock));

        for cmd in [
            "shut down",
            "restart pc",
            "sleep",
            "hibernate",
            "log out",
            "empty trash",
            "kill chrome",
            "run ipconfig",
        ] {
            let plan = resolve_action(cmd, &cat, None, &mut no_cwd).unwrap();
            assert_eq!(plan.tier, RiskTier::Confirm, "expected Confirm for {cmd:?}");
        }
    }

    #[test]
    fn resolves_alarms_ssh_cwd_settings_math_and_llm() {
        let cat = test_catalog();
        let mut fake_cwd = || Some("D:\\Codes\\tinyASR".to_string());

        let rem = resolve_action("remind me in 5 minutes to check the build", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(rem.tier, RiskTier::Safe);
        assert_eq!(
            rem.action,
            NativeAction::AlarmSchedule(AlarmSpec {
                time: AlarmTime::RelativeSecs(300),
                is_alarm: false,
                task: "check the build".to_string(),
                summary_time: "in 5 minutes".to_string(),
            })
        );

        let alarm = resolve_action("set an alarm for 6.30 am", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            alarm.action,
            NativeAction::AlarmSchedule(AlarmSpec {
                time: AlarmTime::LocalClock { hour: 6, minute: 30 },
                is_alarm: true,
                task: "alarm".to_string(),
                summary_time: "6:30 am".to_string(),
            })
        );

        let setup_alarm =
            resolve_action("Set up alarm in five minutes", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            setup_alarm.action,
            NativeAction::AlarmSchedule(AlarmSpec {
                time: AlarmTime::RelativeSecs(300),
                is_alarm: true,
                task: "alarm".to_string(),
                summary_time: "in 5 minutes".to_string(),
            })
        );

        let wake_up =
            resolve_action("set a wake up alarm for 7 am", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            wake_up.action,
            NativeAction::AlarmSchedule(AlarmSpec {
                time: AlarmTime::LocalClock { hour: 7, minute: 0 },
                is_alarm: true,
                task: "set a wake up".to_string(),
                summary_time: "7 am".to_string(),
            })
        );

        let ssh = resolve_action("ssh camera", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(ssh.action, NativeAction::OpenSsh { host: "chimera".to_string() });

        let cwd = resolve_action("open vscode here", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            cwd.action,
            NativeAction::SpawnTool {
                program: "code".to_string(),
                args: vec!["D:\\Codes\\tinyASR".to_string()],
                cwd: Some("D:\\Codes\\tinyASR".to_string()),
            }
        );

        let settings = resolve_action("settings bluetooth", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            settings.action,
            NativeAction::OpenUrl {
                url: "ms-settings:bluetooth".to_string()
            }
        );

        let math = resolve_action("calculate 15 percent of 200", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            math.action,
            NativeAction::CopyMath {
                expr: "( ( 15 ) / 100 ) * ( 200 )".to_string(),
                value: "30".to_string(),
            }
        );

        let ask = resolve_action("ask what is the ffmpeg flag to strip audio", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            ask.action,
            NativeAction::LlmAsk {
                prompt: "what is the ffmpeg flag to strip audio".to_string(),
            }
        );

        let cancel = resolve_action("cancel all alarms", &cat, None, &mut fake_cwd).unwrap();
        assert_eq!(
            cancel.action,
            NativeAction::AlarmCancel {
                filter: Some("all".to_string())
            }
        );
    }

    #[test]
    fn parses_explorer_tab_titles() {
        assert_eq!(
            parse_explorer_tab_title("TinyASR and 3 more tabs - File Explorer"),
            Some("TinyASR".to_string())
        );
        assert_eq!(
            parse_explorer_tab_title("Codes - File Explorer"),
            Some("Codes".to_string())
        );
    }

    #[test]
    fn compute_alarm_filetime_is_always_future() {
        let (ft_rel, lbl_rel) = compute_alarm_filetime_100ns(&AlarmTime::RelativeSecs(120)).unwrap();
        assert_eq!(lbl_rel, "in 2m");
        assert!(ft_rel > 130_000_000_000_000_000);

        let (ft_clk, _) = compute_alarm_filetime_100ns(&AlarmTime::LocalClock { hour: 6, minute: 30 }).unwrap();
        assert!(ft_clk > 130_000_000_000_000_000);
    }

    #[test]
    fn protects_critical_windows_processes() {
        assert!(is_protected_process("explorer"));
        assert!(is_protected_process("lsass"));
        assert!(is_protected_process("tinyjarvis"));
        assert!(!is_protected_process("notepad"));
    }

    #[test]
    fn flow_context_parses_settings_json() {
        let mut ctx = FlowContext::default();
        ctx.apply_flow_settings_json(
            r#"{"PluginSettings":{"Plugins":{"sys":{"Name":"System Commands","Disabled":false,"ActionKeywords":["sys"]}}}}"#,
        );
        assert_eq!(ctx.sys_kw.as_deref(), Some("sys"));
    }

    #[test]
    fn named_target_list_stays_bounded_on_bookmarks() {
        let mut out: Vec<NamedTarget> = Vec::new();
        parse_chromium_bookmarks_into(
            r#"{"roots":{"b":{"children":[{"type":"url","name":"A","url":"https://a.test"},{"type":"url","name":"B","url":"https://b.test"}]}}}"#,
            &mut out,
            1,
        );
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn run_shell_preserves_quoted_paths_through_cmd_shim_silently() {
        let tmp = std::env::temp_dir();
        let pid = std::process::id();
        let shim = tmp.join(format!("tinyasr_shim_{pid}.cmd"));
        let out_file = tmp.join(format!("tinyasr_shim_out_{pid}.txt"));
        let _ = std::fs::remove_file(&out_file);
        std::fs::write(
            &shim,
            format!("@echo off\r\necho %~1>\"{}\"\r\n", out_file.display()),
        )
        .unwrap();

        let cmd = format!("\"{}\" \"D:\\ProgramFiles\\TinyASR\"", shim.display());
        execute_native_action(&NativeAction::RunShell { cmd }).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut content = None;
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&out_file) {
                let t = text.trim().to_string();
                if !t.is_empty() {
                    content = Some(t);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }

        let _ = std::fs::remove_file(&shim);
        let _ = std::fs::remove_file(&out_file);
        assert_eq!(content.as_deref(), Some("D:\\ProgramFiles\\TinyASR"));
    }

    #[test]
    fn sanitizes_drive_root_cwd_for_quotes() {
        let cat = test_catalog();
        let mut root_cwd = || Some("D:\\".to_string());
        let p_root = resolve_action("cursor here", &cat, None, &mut root_cwd).unwrap();
        assert_eq!(
            p_root.action,
            NativeAction::RunShell {
                cmd: "cursor \"D:\\.\"".to_string()
            }
        );

        let mut normal_cwd = || Some("D:\\ProgramFiles\\TinyASR".to_string());
        let p_normal = resolve_action("cursor here", &cat, None, &mut normal_cwd).unwrap();
        assert_eq!(
            p_normal.action,
            NativeAction::RunShell {
                cmd: "cursor \"D:\\ProgramFiles\\TinyASR\"".to_string()
            }
        );
    }

    #[test]
    fn formats_concise_spoken_confirmations() {
        assert_eq!(
            spoken_confirmation_for(
                "SSH oracle",
                &NativeAction::OpenSsh {
                    host: "oracle".to_string()
                },
                &ExecOutcome::silent("SSH → oracle"),
            ),
            "Opening SSH oracle"
        );
        assert_eq!(
            spoken_confirmation_for(
                "Search scholar for \"rust\"",
                &NativeAction::OpenUrl {
                    url: "https://scholar.google.com/scholar?q=rust".to_string()
                },
                &ExecOutcome::silent("Opened"),
            ),
            "Searching scholar for rust"
        );
        assert_eq!(
            spoken_confirmation_for(
                "Open https://github.com/dkaraush/tinyasr",
                &NativeAction::OpenUrl {
                    url: "https://www.github.com/dkaraush/tinyasr".to_string()
                },
                &ExecOutcome::silent("Opened"),
            ),
            "Opening github.com"
        );
        assert_eq!(
            spoken_confirmation_for(
                "Folder: oracle mount",
                &NativeAction::OpenPath {
                    path: "\\\\wsl.localhost\\Ubuntu\\mnt\\AWS_clawdbot\\home\\ubuntu".to_string()
                },
                &ExecOutcome::silent("Opened"),
            ),
            "Opening oracle mount"
        );
        assert_eq!(
            spoken_confirmation_for(
                "Run rscode \"D:\\ProgramFiles\\TinyASR\"",
                &NativeAction::RunShell {
                    cmd: "rscode \"D:\\ProgramFiles\\TinyASR\"".to_string()
                },
                &ExecOutcome::silent("Ran"),
            ),
            "Running rscode"
        );
    }
}
