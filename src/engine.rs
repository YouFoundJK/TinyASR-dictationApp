use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{LangMode, OutputMode};
use crate::output;

pub const WM_APP_STATUS: u32 = WM_APP + 12;

/// `wparam` codes for `WM_APP_STATUS`.
pub const STATUS_DONE: usize = 0;
pub const STATUS_ERROR: usize = 1;

const MIN_AUDIO_SAMPLES: usize = 2_400; // 150ms at 16 kHz

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPack {
    En,
    Hi,
    Ml,
}

impl ModelPack {
    pub fn file_name(self) -> &'static str {
        match self {
            ModelPack::En => "en-ru-uk.tzf",
            ModelPack::Hi => "hi-mr-ur.tzf",
            ModelPack::Ml => "ta-te-kn-ml.tzf",
        }
    }

    pub fn lang_code(self) -> &'static str {
        match self {
            ModelPack::En => "en",
            ModelPack::Hi => "hi",
            ModelPack::Ml => "ml",
        }
    }

    pub fn from_lang_code(code: &str) -> Option<Self> {
        let base = code.split(['-', '_']).next().unwrap_or(code);
        if base.eq_ignore_ascii_case("en") {
            Some(ModelPack::En)
        } else if base.eq_ignore_ascii_case("hi") {
            Some(ModelPack::Hi)
        } else if base.eq_ignore_ascii_case("ml") {
            Some(ModelPack::Ml)
        } else {
            None
        }
    }
}

pub enum EngineCmd {
    Transcribe {
        audio: Vec<f32>,
        lang_mode: LangMode,
        output_mode: OutputMode,
    },
    Preload(LangMode),
    Shutdown,
}

pub struct AsrEngine {
    models_dir: PathBuf,
    threads: usize,
    lid: Option<tinyasr::lid::Model>,
    /// Strictly at most ONE ASR model is held in RAM at any time.
    loaded: Option<(ModelPack, tinyasr::Models)>,
}

impl AsrEngine {
    pub fn new(models_dir: PathBuf, threads: usize) -> Result<Self, String> {
        let vad_path = models_dir.join("silero_vad.onnx");
        let lid_path = models_dir.join("tinylid.bin");

        let vad_bytes = std::fs::read(&vad_path)
            .map_err(|e| format!("Failed to read {}: {e}", vad_path.display()))?;
        let lid_bytes = std::fs::read(&lid_path)
            .map_err(|e| format!("Failed to read {}: {e}", lid_path.display()))?;

        let mut lid = tinyasr::lid::Model::from_bytes(&lid_bytes)
            .map_err(|e| format!("Failed to load tinylid: {e}"))?;
        lid.set_vad(&vad_bytes)
            .map_err(|e| format!("Failed to bind Silero VAD to tinylid: {e}"))?;
        lid.set_threads(threads);

        Ok(Self {
            models_dir,
            threads,
            lid: Some(lid),
            loaded: None,
        })
    }

    pub fn loaded_pack(&self) -> Option<ModelPack> {
        self.loaded.as_ref().map(|(p, _)| *p)
    }

    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    pub fn detect_pack(&self, audio: &[f32]) -> (ModelPack, Option<f32>) {
        if let Some(lid) = &self.lid
            && let Some((lang, prob)) = lid.detect(audio, &["en", "hi", "ml"])
            && let Some(pack) = ModelPack::from_lang_code(&lang)
        {
            return (pack, Some(prob));
        }
        // Fallback: keep whatever pack is already hot in RAM to avoid an unnecessary disk swap.
        (self.loaded_pack().unwrap_or(ModelPack::En), None)
    }

    pub fn ensure_pack(&mut self, pack: ModelPack) -> Result<&tinyasr::Models, String> {
        if let Some((current, _)) = &self.loaded
            && *current == pack
        {
            return Ok(&self.loaded.as_ref().unwrap().1);
        }

        // Explicitly drop the previous ASR model BEFORE loading the next one so peak RAM stays minimal.
        self.loaded = None;

        let asr_path = self.models_dir.join(pack.file_name());
        let vad_path = self.models_dir.join("silero_vad.onnx");
        let mut models = tinyasr::Models::load_file(&asr_path, &vad_path)
            .map_err(|e| format!("Failed to load {}: {e}", asr_path.display()))?;
        models.set_threads(self.threads);

        self.loaded = Some((pack, models));
        Ok(&self.loaded.as_ref().unwrap().1)
    }

    pub fn transcribe(
        &mut self,
        audio: &[f32],
        lang_mode: LangMode,
    ) -> Result<(String, &'static str), String> {
        if audio.len() < MIN_AUDIO_SAMPLES {
            return Ok((String::new(), ""));
        }

        let pack = match lang_mode {
            LangMode::Auto => self.detect_pack(audio).0,
            LangMode::En => ModelPack::En,
            LangMode::Hi => ModelPack::Hi,
            LangMode::Ml => ModelPack::Ml,
        };

        let models = self.ensure_pack(pack)?;
        let lang_code = pack.lang_code();
        let mut tx = tinyasr::Transcription::new(models, lang_code, tinyasr::DEFAULT_BEAM)
            .map_err(|e| format!("Failed to start transcription ({lang_code}): {e}"))?;
        tx.push(audio);
        tx.finish();

        let mut out = String::new();
        for words in tx {
            for word in words {
                if !out.is_empty() && !word.join {
                    out.push(' ');
                }
                out.push_str(&word.text);
            }
        }

        Ok((out.trim().to_string(), lang_code))
    }
}

pub fn spawn_worker(
    models_dir: PathBuf,
    threads: usize,
    notify_hwnd: Arc<AtomicIsize>,
) -> (Sender<EngineCmd>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<EngineCmd>();

    let handle = thread::Builder::new()
        .name("tinyasr-worker".to_string())
        .spawn(move || {
            let mut engine = match AsrEngine::new(models_dir, threads) {
                Ok(e) => e,
                Err(err) => {
                    post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                    return;
                }
            };

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    EngineCmd::Transcribe {
                        audio,
                        lang_mode,
                        output_mode,
                    } => match engine.transcribe(&audio, lang_mode) {
                        Ok((text, lang)) => {
                            if !text.is_empty() {
                                if let Err(err) = output::deliver_text(&text, output_mode) {
                                    post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                                    continue;
                                }
                            }
                            let msg = if text.is_empty() {
                                String::new()
                            } else {
                                format!("[{}] {}", lang.to_uppercase(), text)
                            };
                            post_status(notify_hwnd.load(Ordering::Acquire), STATUS_DONE, msg);
                        }
                        Err(err) => {
                            post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                        }
                    },
                    EngineCmd::Preload(lang_mode) => {
                        let pack = match lang_mode {
                            LangMode::Hi => ModelPack::Hi,
                            LangMode::Ml => ModelPack::Ml,
                            LangMode::En | LangMode::Auto => ModelPack::En,
                        };
                        if let Err(err) = engine.ensure_pack(pack) {
                            post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                        }
                    }
                    EngineCmd::Shutdown => break,
                }
            }
        })
        .expect("Failed to spawn TinyASR worker thread");

    (tx, handle)
}

fn post_status(hwnd_raw: isize, code: usize, message: String) {
    let hwnd = hwnd_raw as HWND;
    if hwnd.is_null() {
        return;
    }
    let ptr = Box::into_raw(Box::new(message)) as isize;
    unsafe {
        if PostMessageW(hwnd, WM_APP_STATUS, code, ptr) == 0 {
            // Reclaim if posting failed so nothing leaks.
            drop(Box::from_raw(ptr as *mut String));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use std::time::Instant;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    fn process_ram_mib() -> (f64, f64) {
        unsafe {
            let mut pmc: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let ok = GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut pmc as *mut _ as *mut _,
                pmc.cb,
            );
            if ok != 0 {
                let ws = pmc.WorkingSetSize as f64 / (1024.0 * 1024.0);
                let priv_b = pmc.PrivateUsage as f64 / (1024.0 * 1024.0);
                (ws, priv_b)
            } else {
                (0.0, 0.0)
            }
        }
    }

    #[test]
    fn verify_models_swap_and_ram() {
        let dir = crate::config::resolve_models_dir()
            .expect("models directory with all 5 files must exist");
        println!("Models dir: {}", dir.display());

        let (ws0, priv0) = process_ram_mib();
        println!("Baseline RAM: WS={ws0:.1} MiB, Private={priv0:.1} MiB");

        let t0 = Instant::now();
        let mut engine = AsrEngine::new(dir, 4).expect("AsrEngine::new should succeed");
        let (ws_lid, priv_lid) = process_ram_mib();
        println!(
            "After tinylid + VAD ({:?}): WS={ws_lid:.1} MiB, Private={priv_lid:.1} MiB",
            t0.elapsed()
        );

        let dummy_audio = vec![0.0f32; 16_000];
        let (detected, prob) = engine.detect_pack(&dummy_audio);
        println!("LID on 1s silence -> {detected:?} (prob={prob:?})");

        for (pack, expected_lang) in [
            (ModelPack::En, "en"),
            (ModelPack::Hi, "hi"),
            (ModelPack::Ml, "ml"),
            (ModelPack::En, "en"),
        ] {
            let t = Instant::now();
            let models = engine.ensure_pack(pack).expect("ensure_pack should succeed");
            let langs = models.langs();
            assert!(
                langs.contains(&expected_lang),
                "Model {} missing expected lang '{expected_lang}' (has {langs:?})",
                pack.file_name()
            );
            let load_ms = t.elapsed().as_secs_f64() * 1000.0;
            let (ws, priv_b) = process_ram_mib();
            println!(
                "Loaded {:<18} (langs={:?}) in {load_ms:6.1} ms | WS={ws:5.1} MiB, Private={priv_b:5.1} MiB",
                pack.file_name(),
                langs
            );

            let t_tx = Instant::now();
            let mode = match pack {
                ModelPack::En => LangMode::En,
                ModelPack::Hi => LangMode::Hi,
                ModelPack::Ml => LangMode::Ml,
            };
            let (text, lang) = engine
                .transcribe(&dummy_audio, mode)
                .expect("transcribe should succeed");
            assert_eq!(lang, expected_lang);
            println!(
                "  Transcribed 1s silence ({lang}) in {:.1} ms -> {:?}",
                t_tx.elapsed().as_secs_f64() * 1000.0,
                text
            );
        }
    }
}
