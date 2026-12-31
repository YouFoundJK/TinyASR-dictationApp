//! Zero-resident-DLL self-spawn subprocess bridge (`tinyasr-dictate.exe --<mode>`).
//!
//! By delegating editable keyboard input (`TextInputFramework.dll`), WinRT scheduled
//! alarms (`Windows.UI.Notifications.dll`), and COM SAPI TTS (`sapi.dll`) to a short-lived
//! self-spawned child of the single executable, the resident tray process keeps 0 bytes of
//! those OS DLLs loaded at idle while sharing `SEC_IMAGE` code pages with the child.

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use crate::win_util::CREATE_NO_WINDOW;

fn current_exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("Failed to resolve tinyasr-dictate.exe path: {e}"))
}

pub fn spawn_palette_ui() -> Result<(), String> {
    let exe = current_exe_path()?;
    Command::new(exe)
        .arg("--palette")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch tinyasr-dictate.exe --palette: {e}"))
}

pub fn schedule_windows_alarm(
    target_filetime_100ns: i64,
    is_alarm: bool,
    task: &str,
) -> Result<String, String> {
    let exe = current_exe_path()?;
    let output = Command::new(exe)
        .args([
            "--alarm-add",
            &target_filetime_100ns.to_string(),
            if is_alarm { "1" } else { "0" },
            task,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run tinyasr-dictate.exe --alarm-add: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Failed to schedule Windows alarm".to_string()
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(if stdout.is_empty() {
        task.to_string()
    } else {
        stdout
    })
}

pub fn list_windows_alarms() -> Result<Vec<String>, String> {
    let exe = current_exe_path()?;
    let output = Command::new(exe)
        .arg("--alarm-list")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run tinyasr-dictate.exe --alarm-list: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Failed to list Windows alarms".to_string()
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

pub fn cancel_windows_alarms(filter: Option<&str>) -> Result<usize, String> {
    let exe = current_exe_path()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--alarm-cancel");
    if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg(f);
    }
    let output = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run tinyasr-dictate.exe --alarm-cancel: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Failed to cancel Windows alarms".to_string()
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.trim().parse::<usize>().unwrap_or(0))
}

/// Strips markdown symbols so SAPI TTS reads prose cleanly.
pub fn sanitize_for_tts(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '*' | '`' | '#' | '_') {
            out.push(' ');
        } else if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Manages an ephemeral `tinyasr-dictate.exe --tts` worker so `sapi.dll` never stays resident.
pub struct TtsController {
    child: Mutex<Option<Child>>,
}

impl Default for TtsController {
    fn default() -> Self {
        Self::new()
    }
}

impl TtsController {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
        }
    }

    pub fn is_speaking(&self) -> bool {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = guard.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => {
                *guard = None;
                false
            }
            Ok(None) => true,
        }
    }

    pub fn stop(&self) -> bool {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut child) = guard.take() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(_)) => false,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                true
            }
        }
    }

    pub fn speak(&self, text: &str, voice_filter: &str) {
        let cleaned = sanitize_for_tts(text);
        if cleaned.is_empty() {
            return;
        }
        let Ok(exe) = current_exe_path() else {
            return;
        };
        let _ = self.stop();
        let mut cmd = Command::new(exe);
        cmd.arg("--tts");
        let vf = voice_filter.trim();
        if !vf.is_empty() {
            cmd.args(["--voice", vf]);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(cleaned.as_bytes());
        }
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(child);
    }
}

impl Drop for TtsController {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Single-source-of-truth audio feedback dispatcher for voice commands.
/// When `tts_confirm_commands` is enabled, earcon chimes are completely suppressed
/// and replaced by spoken Windows SAPI TTS confirmations.
pub fn emit_voice_cmd_audio(
    cfg: &crate::config::Config,
    tts: &TtsController,
    earcon: crate::earcon::EarconKind,
    spoken_confirm: Option<&str>,
    explicit_readback: Option<&str>,
) {
    if cfg.tts_confirm_commands {
        if let Some(phrase) = explicit_readback.or(spoken_confirm)
            && !phrase.trim().is_empty()
        {
            tts.speak(phrase, &cfg.tts_voice);
        }
    } else {
        crate::earcon::play_earcon(earcon, cfg.earcons_enabled);
        if cfg.tts_mode.should_speak(true)
            && let Some(readback) = explicit_readback
            && !readback.trim().is_empty()
        {
            tts.speak(readback, &cfg.tts_voice);
        }
    }
}
