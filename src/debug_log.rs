use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB rotation cap
const LOG_FILE_NAME: &str = "tinyasr-debug.log";

struct LogState {
    writer: BufWriter<File>,
    bytes_written: u64,
}

/// Opt-in, privacy-first diagnostic logger.
///
/// When disabled (the default), [`log`](Self::log) returns immediately on a relaxed
/// atomic load with zero allocations and no open file handle.
/// Never logs raw audio samples or transcribed user text.
pub struct DebugLogger {
    enabled: AtomicBool,
    start: Instant,
    path: PathBuf,
    file: Mutex<Option<LogState>>,
}

impl DebugLogger {
    pub fn new(enabled: bool) -> Self {
        Self::with_path(Self::default_path(), enabled)
    }

    pub fn with_path(path: PathBuf, enabled: bool) -> Self {
        let logger = Self {
            enabled: AtomicBool::new(enabled),
            start: Instant::now(),
            path,
            file: Mutex::new(None),
        };
        if enabled {
            let mut guard = logger.file.lock().unwrap_or_else(|e| e.into_inner());
            logger.write_line_locked(&mut guard, "SESSION_START", "debug_log=true privacy=metrics_only");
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
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.enabled.swap(on, Ordering::AcqRel);
        if on && !prev {
            self.write_line_locked(&mut guard, "SESSION_START", "debug_log=true privacy=metrics_only");
        } else if !on && prev
            && let Some(mut state) = guard.take()
        {
            let secs = self.start.elapsed().as_secs_f64();
            let _ = writeln!(state.writer, "[+{secs:08.3}s] SESSION_END debug_log=false");
            let _ = state.writer.flush();
        }
    }

    pub fn log(&self, event: &str, detail: &str) {
        if !self.is_enabled() {
            return;
        }
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_enabled() {
            return;
        }
        self.write_line_locked(&mut guard, event, detail);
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

        let logger = DebugLogger::with_path(path.clone(), false);
        logger.log("MONITOR", "mic_rms=0.0010 spk_rms=0.0000");

        assert!(!logger.is_enabled());
        assert!(!path.exists(), "disabled logger must not create a log file");
    }

    #[test]
    fn enabled_logger_writes_and_closes_cleanly() {
        let path = temp_log_path("enabled");
        let _ = fs::remove_file(&path);

        let logger = DebugLogger::with_path(path.clone(), true);
        logger.log("SPEECH_START", "mic_rms=0.0250 spk_rms=0.0000 vad_prob=0.91");
        logger.set_enabled(false);
        logger.log("SHOULD_NOT_APPEAR", "secret=123");

        let content = fs::read_to_string(&path).expect("log file should exist");
        assert!(content.contains("SESSION_START"));
        assert!(content.contains("SPEECH_START mic_rms=0.0250 spk_rms=0.0000 vad_prob=0.91"));
        assert!(content.contains("SESSION_END"));
        assert!(!content.contains("SHOULD_NOT_APPEAR"));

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
}
