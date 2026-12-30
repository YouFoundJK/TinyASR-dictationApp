use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB rotation cap
const LOG_FILE_NAME: &str = "tinyasr-debug.log";

struct LogState {
    writer: BufWriter<File>,
    bytes_written: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DebugLogLevel {
    Off = 0,
    Stats = 1,
    Full = 2,
}

impl DebugLogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            DebugLogLevel::Off => "off",
            DebugLogLevel::Stats => "stats",
            DebugLogLevel::Full => "full",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "no" => Some(DebugLogLevel::Off),
            "stats" | "ram" | "cpu" => Some(DebugLogLevel::Stats),
            "full" | "true" | "1" | "yes" | "on" => Some(DebugLogLevel::Full),
            _ => None,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => DebugLogLevel::Stats,
            2 => DebugLogLevel::Full,
            _ => DebugLogLevel::Off,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => DebugLogLevel::Stats,
            2 => DebugLogLevel::Full,
            _ => DebugLogLevel::Off,
        }
    }

    pub fn to_index(self) -> i32 {
        self as i32
    }

    pub fn label(self) -> &'static str {
        match self {
            DebugLogLevel::Off => "Off",
            DebugLogLevel::Stats => "Stats Only (10m CPU/RAM)",
            DebugLogLevel::Full => "Full Diagnostics",
        }
    }
}

fn is_stats_mode_event(event: &str) -> bool {
    event == "STATS"
        || event.ends_with("_ERROR")
        || event.ends_with("_FAILED")
        || event == "LOOPBACK_UNAVAILABLE"
        || event == "LOOPBACK_RECONNECTED"
}

/// Opt-in, privacy-first diagnostic logger with 3 levels (`off` | `stats` | `full`).
///
/// When `Off` (the default), [`log`](Self::log) returns immediately on a relaxed
/// atomic load with zero allocations and no open file handle.
/// Never logs raw audio samples or transcribed user text.
pub struct DebugLogger {
    level: AtomicU8,
    start: Instant,
    path: PathBuf,
    file: Mutex<Option<LogState>>,
}

impl DebugLogger {
    pub fn new(level: DebugLogLevel) -> Self {
        Self::with_path(Self::default_path(), level)
    }

    pub fn with_path(path: PathBuf, level: DebugLogLevel) -> Self {
        let logger = Self {
            level: AtomicU8::new(level as u8),
            start: Instant::now(),
            path,
            file: Mutex::new(None),
        };
        if level != DebugLogLevel::Off {
            let mut guard = logger.file.lock().unwrap_or_else(|e| e.into_inner());
            logger.write_line_locked(
                &mut guard,
                "SESSION_START",
                &format!("debug_log={} privacy=metrics_only", level.as_str()),
            );
        }
        logger
    }

    pub fn default_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            return dir.join(LOG_FILE_NAME);
        }
        PathBuf::from(LOG_FILE_NAME)
    }

    #[inline]
    pub fn level(&self) -> DebugLogLevel {
        DebugLogLevel::from_u8(self.level.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.level() != DebugLogLevel::Off
    }

    pub fn set_level(&self, next: DebugLogLevel) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let prev = DebugLogLevel::from_u8(self.level.swap(next as u8, Ordering::AcqRel));
        if prev == next {
            return;
        }
        match (prev, next) {
            (DebugLogLevel::Off, _) => {
                self.write_line_locked(
                    &mut guard,
                    "SESSION_START",
                    &format!("debug_log={} privacy=metrics_only", next.as_str()),
                );
            }
            (_, DebugLogLevel::Off) => {
                if let Some(mut state) = guard.take() {
                    let secs = self.start.elapsed().as_secs_f64();
                    let _ = writeln!(state.writer, "[+{secs:08.3}s] SESSION_END debug_log=off");
                    let _ = state.writer.flush();
                }
            }
            _ => {
                self.write_line_locked(
                    &mut guard,
                    "LOG_LEVEL",
                    &format!("debug_log={}", next.as_str()),
                );
            }
        }
    }

    pub fn log(&self, event: &str, detail: &str) {
        let lvl = self.level();
        if lvl == DebugLogLevel::Off {
            return;
        }
        if lvl == DebugLogLevel::Stats && !is_stats_mode_event(event) {
            return;
        }
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let lvl = self.level();
        if lvl == DebugLogLevel::Off {
            return;
        }
        if lvl == DebugLogLevel::Stats && !is_stats_mode_event(event) {
            return;
        }
        self.write_line_locked(&mut guard, event, detail);
    }

    pub fn log_resource_stats(&self, prev: &mut Option<(Instant, f64)>, hands_free: bool) {
        if !self.is_enabled() {
            return;
        }
        let Some(sample) = sample_process_resources() else {
            return;
        };
        let now = Instant::now();
        let cpu_pct = if let Some((t0, cpu0)) = prev.replace((now, sample.cpu_total_secs)) {
            let wall = now.duration_since(t0).as_secs_f64();
            if wall > 0.0 {
                ((sample.cpu_total_secs - cpu0) / wall * 100.0).max(0.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.log(
            "STATS",
            &format!(
                "ws_mib={:.2} private_mib={:.2} cpu_pct={cpu_pct:.2} cpu_total_s={:.2} hands_free={hands_free}",
                sample.ws_mib, sample.private_mib, sample.cpu_total_secs
            ),
        );
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".old");
        PathBuf::from(os)
    }

    fn rotate_locked(&self, guard: &mut Option<LogState>) {
        if let Some(mut state) = guard.take() {
            let _ = state.writer.flush();
        }
        let backup = Self::backup_path(&self.path);
        let _ = fs::remove_file(&backup);
        if fs::rename(&self.path, &backup).is_err() {
            // If rename fails (e.g. `.old` is locked open in an editor), truncate active log
            // so a forgotten debug session cannot grow unbounded past MAX_LOG_BYTES.
            if let Ok(f) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)
            {
                *guard = Some(LogState {
                    writer: BufWriter::new(f),
                    bytes_written: 0,
                });
            }
        }
    }

    fn write_line_locked(&self, guard: &mut Option<LogState>, event: &str, detail: &str) {
        if let Some(state) = guard.as_ref()
            && state.bytes_written >= MAX_LOG_BYTES
        {
            self.rotate_locked(guard);
        }

        if guard.is_none() {
            let Ok(f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            else {
                return;
            };
            let existing_len = f.metadata().map(|m| m.len()).unwrap_or(0);
            if existing_len >= MAX_LOG_BYTES {
                drop(f);
                self.rotate_locked(guard);
            } else {
                *guard = Some(LogState {
                    writer: BufWriter::new(f),
                    bytes_written: existing_len,
                });
            }
        }

        if guard.is_none() {
            let Ok(f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            else {
                return;
            };
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            *guard = Some(LogState {
                writer: BufWriter::new(f),
                bytes_written: len,
            });
        }

        if let Some(state) = guard.as_mut() {
            let secs = self.start.elapsed().as_secs_f64();
            let line = format!("[+{secs:08.3}s] {event} {detail}\n");
            if state.writer.write_all(line.as_bytes()).is_ok() {
                state.bytes_written = state.bytes_written.saturating_add(line.len() as u64);
                let _ = state.writer.flush();
            }
        }
    }
}

pub struct ResourceSample {
    pub ws_mib: f64,
    pub private_mib: f64,
    pub cpu_total_secs: f64,
}

fn filetime_to_secs(ft: FILETIME) -> f64 {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    ticks as f64 / 10_000_000.0
}

pub fn sample_process_resources() -> Option<ResourceSample> {
    unsafe {
        let proc = GetCurrentProcess();
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(proc, &mut pmc, pmc.cb) == 0 {
            return None;
        }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        if GetProcessTimes(proc, &mut creation, &mut exit, &mut kernel, &mut user) == 0 {
            return None;
        }
        Some(ResourceSample {
            ws_mib: pmc.WorkingSetSize as f64 / (1024.0 * 1024.0),
            private_mib: pmc.PagefileUsage as f64 / (1024.0 * 1024.0),
            cpu_total_secs: filetime_to_secs(kernel) + filetime_to_secs(user),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "tinyasr_debug_test_{}_{}.log",
            std::process::id(),
            name
        ))
    }

    #[test]
    fn disabled_logger_creates_no_file() {
        let path = temp_log_path("disabled");
        let _ = fs::remove_file(&path);

        let logger = DebugLogger::with_path(path.clone(), DebugLogLevel::Off);
        logger.log("MONITOR", "mic_rms=0.0010 spk_rms=0.0000");

        assert!(!logger.is_enabled());
        assert!(!path.exists(), "disabled logger must not create a log file");
    }

    #[test]
    fn enabled_logger_writes_and_closes_cleanly() {
        let path = temp_log_path("enabled");
        let _ = fs::remove_file(&path);

        let logger = DebugLogger::with_path(path.clone(), DebugLogLevel::Full);
        logger.log("SPEECH_START", "mic_rms=0.0250 spk_rms=0.0000 vad_prob=0.91");
        logger.set_level(DebugLogLevel::Off);
        logger.log("SHOULD_NOT_APPEAR", "secret=123");

        let content = fs::read_to_string(&path).expect("log file should exist");
        assert!(content.contains("SESSION_START debug_log=full"));
        assert!(content.contains("SPEECH_START mic_rms=0.0250 spk_rms=0.0000 vad_prob=0.91"));
        assert!(content.contains("SESSION_END debug_log=off"));
        assert!(!content.contains("SHOULD_NOT_APPEAR"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn stats_mode_logs_stats_and_errors_only() {
        let path = temp_log_path("stats_only");
        let _ = fs::remove_file(&path);

        let logger = DebugLogger::with_path(path.clone(), DebugLogLevel::Stats);
        let mut prev = None;
        logger.log("MONITOR", "mic_rms=0.0010");
        logger.log("SPEECH_START", "mic_rms=0.0200");
        logger.log("LOOPBACK_ERROR", "err=DeviceNotAvailable");
        logger.log_resource_stats(&mut prev, false);
        logger.set_level(DebugLogLevel::Off);

        let content = fs::read_to_string(&path).expect("log file should exist");
        assert!(content.contains("SESSION_START debug_log=stats"));
        assert!(content.contains("LOOPBACK_ERROR"));
        assert!(content.contains("STATS ws_mib="));
        assert!(!content.contains("MONITOR"));
        assert!(!content.contains("SPEECH_START"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn backup_path_preserves_custom_name() {
        let p = PathBuf::from("C:/tmp/custom_run.log");
        assert_eq!(
            DebugLogger::backup_path(&p),
            PathBuf::from("C:/tmp/custom_run.log.old")
        );
    }

    #[test]
    fn resource_stats_log_only_when_enabled() {
        let sample = sample_process_resources().expect("sample should succeed");
        assert!(sample.ws_mib > 0.0 && sample.ws_mib.is_finite());
        assert!(sample.private_mib > 0.0 && sample.private_mib.is_finite());
        assert!(sample.cpu_total_secs >= 0.0 && sample.cpu_total_secs.is_finite());

        let path = temp_log_path("stats");
        let _ = fs::remove_file(&path);

        let mut prev = None;
        let disabled = DebugLogger::with_path(path.clone(), DebugLogLevel::Off);
        disabled.log_resource_stats(&mut prev, false);
        assert!(!path.exists());

        let enabled = DebugLogger::with_path(path.clone(), DebugLogLevel::Stats);
        enabled.log_resource_stats(&mut prev, true);
        let content = fs::read_to_string(&path).expect("log file should exist");
        assert!(content.contains("STATS ws_mib="));
        assert!(content.contains("hands_free=true"));

        let _ = fs::remove_file(&path);
    }
}
