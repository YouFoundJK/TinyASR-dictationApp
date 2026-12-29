use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{DiscoveredPack, OutputMode, discover_model_packs};
use crate::output;

pub const WM_APP_STATUS: u32 = WM_APP + 12;

/// `wparam` codes for `WM_APP_STATUS`.
pub const STATUS_DONE: usize = 0;
pub const STATUS_ERROR: usize = 1;

const MIN_AUDIO_SAMPLES: usize = 2_400; // 150ms at 16 kHz

pub struct ModelRegistry {
    packs: Vec<DiscoveredPack>,
    /// Maps lowercase language code (e.g. `"en"`, `"de"`) to the `.tzf` path that serves it.
    lang_to_path: BTreeMap<String, PathBuf>,
}

impl ModelRegistry {
    pub fn scan(models_dir: &Path) -> Result<Self, String> {
        let packs = discover_model_packs(models_dir);
        if packs.is_empty() {
            return Err(format!(
                "No .tzf model files found in {}",
                models_dir.display()
            ));
        }

        let mut lang_to_path = BTreeMap::new();
        for pack in &packs {
            for lang in &pack.langs {
                lang_to_path
                    .entry(lang.clone())
                    .or_insert_with(|| pack.path.clone());
            }
        }

        Ok(Self {
            packs,
            lang_to_path,
        })
    }

    pub fn available_langs(&self) -> Vec<String> {
        let mut langs: Vec<String> = self.lang_to_path.keys().cloned().collect();
        langs.sort_by(|a, b| match (a.as_str(), b.as_str()) {
            ("en", "en") => std::cmp::Ordering::Equal,
            ("en", _) => std::cmp::Ordering::Less,
            (_, "en") => std::cmp::Ordering::Greater,
            _ => a.cmp(b),
        });
        langs
    }

    pub fn packs(&self) -> &[DiscoveredPack] {
        &self.packs
    }

    pub fn path_for_lang(&self, lang: &str) -> Option<&PathBuf> {
        let base = lang.split(['-', '_']).next().unwrap_or(lang);
        let key = base.to_ascii_lowercase();
        self.lang_to_path.get(&key)
    }

    pub fn default_lang(&self) -> String {
        if self.lang_to_path.contains_key("en") {
            "en".to_string()
        } else {
            self.lang_to_path
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "en".to_string())
        }
    }
}

pub enum EngineCmd {
    Transcribe {
        audio: Vec<f32>,
        lang_mode: String,
        lid_langs: Vec<String>,
        output_mode: OutputMode,
        smart_format: bool,
    },
    Preload(String),
    Shutdown,
}

pub struct AsrEngine {
    models_dir: PathBuf,
    threads: usize,
    registry: ModelRegistry,
    lid: Option<tinyasr::lid::Model>,
    /// Strictly at most ONE ASR model is held in RAM at any time.
    loaded: Option<(PathBuf, tinyasr::Models)>,
}

impl AsrEngine {
    pub fn new(models_dir: PathBuf, threads: usize) -> Result<Self, String> {
        let registry = ModelRegistry::scan(&models_dir)?;
        let vad_path = models_dir.join("silero_vad.onnx");
        let lid_path = models_dir.join("tinylid.bin");

        let vad_bytes = std::fs::read(&vad_path)
            .map_err(|e| format!("Failed to read {}: {e}", vad_path.display()))?;

        let lid = if lid_path.is_file() {
            let lid_bytes = std::fs::read(&lid_path)
                .map_err(|e| format!("Failed to read {}: {e}", lid_path.display()))?;
            let mut m = tinyasr::lid::Model::from_bytes(&lid_bytes)
                .map_err(|e| format!("Failed to load tinylid: {e}"))?;
            m.set_vad(&vad_bytes)
                .map_err(|e| format!("Failed to bind Silero VAD to tinylid: {e}"))?;
            m.set_threads(threads);
            Some(m)
        } else {
            None
        };

        Ok(Self {
            models_dir,
            threads,
            registry,
            lid,
            loaded: None,
        })
    }

    pub fn has_lid(&self) -> bool {
        self.lid.is_some()
    }

    pub fn registry(&self) -> &ModelRegistry {
        &self.registry
    }

    pub fn loaded_path(&self) -> Option<&Path> {
        self.loaded.as_ref().map(|(p, _)| p.as_path())
    }

    fn resolve_target_lang(&self, audio: &[f32], lang_mode: &str, lid_langs: &[String]) -> String {
        let requested = lang_mode.trim().to_ascii_lowercase();
        if requested != "auto" {
            if self.registry.path_for_lang(&requested).is_some() {
                return requested;
            }
            return self.registry.default_lang();
        }

        if let Some(lid) = &self.lid {
            let candidates: Vec<String> = if lid_langs.is_empty() {
                self.registry.available_langs()
            } else {
                lid_langs
                    .iter()
                    .filter(|l| self.registry.path_for_lang(l).is_some())
                    .cloned()
                    .collect()
            };
            if !candidates.is_empty() {
                let refs: Vec<&str> = candidates.iter().map(|s| s.as_str()).collect();
                if let Some((detected, _prob)) = lid.detect(audio, &refs) {
                    let base = detected
                        .split(['-', '_'])
                        .next()
                        .unwrap_or(&detected)
                        .to_ascii_lowercase();
                    if self.registry.path_for_lang(&base).is_some() {
                        return base;
                    }
                }
            }
        }

        // Fallback: keep whatever model is already hot in RAM to avoid an unnecessary swap.
        if let Some((_, models)) = &self.loaded
            && let Some(first) = models.langs().first()
        {
            return (*first).to_string();
        }
        self.registry.default_lang()
    }

    pub fn ensure_pack_path(&mut self, asr_path: &Path) -> Result<&tinyasr::Models, String> {
        if let Some((current, _)) = &self.loaded
            && current == asr_path
        {
            return Ok(&self.loaded.as_ref().unwrap().1);
        }

        // Explicitly drop the previous ASR model BEFORE loading the next one so peak RAM stays minimal.
        self.loaded = None;

        let vad_path = self.models_dir.join("silero_vad.onnx");
        let mut models = tinyasr::Models::load_file(asr_path, &vad_path)
            .map_err(|e| format!("Failed to load {}: {e}", asr_path.display()))?;
        models.set_threads(self.threads);

        self.loaded = Some((asr_path.to_path_buf(), models));
        Ok(&self.loaded.as_ref().unwrap().1)
    }

    pub fn preload_lang(&mut self, lang_mode: &str) -> Result<(), String> {
        let target = if lang_mode.eq_ignore_ascii_case("auto") {
            self.registry.default_lang()
        } else {
            lang_mode.to_string()
        };
        if let Some(path) = self.registry.path_for_lang(&target).cloned() {
            let _ = self.ensure_pack_path(&path)?;
        }
        Ok(())
    }

    pub fn transcribe(
        &mut self,
        audio: &[f32],
        lang_mode: &str,
        lid_langs: &[String],
    ) -> Result<(String, String), String> {
        if audio.len() < MIN_AUDIO_SAMPLES {
            return Ok((String::new(), String::new()));
        }

        let lang_code = self.resolve_target_lang(audio, lang_mode, lid_langs);
        let asr_path = self
            .registry
            .path_for_lang(&lang_code)
            .cloned()
            .ok_or_else(|| format!("No .tzf model file found for language '{lang_code}'"))?;

        let models = self.ensure_pack_path(&asr_path)?;
        let mut tx = tinyasr::Transcription::new(models, &lang_code, tinyasr::DEFAULT_BEAM)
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
                        lid_langs,
                        output_mode,
                        smart_format,
                    } => match engine.transcribe(&audio, &lang_mode, &lid_langs) {
                        Ok((raw_text, lang)) => {
                            let text = if smart_format && !raw_text.is_empty() {
                                crate::format::format_text(&raw_text)
                            } else {
                                raw_text
                            };
                            if !text.is_empty()
                                && let Err(err) = output::deliver_text(&text, output_mode)
                            {
                                post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                                continue;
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
                        if let Err(err) = engine.preload_lang(&lang_mode) {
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
        let Some(dir) = crate::config::resolve_models_dir() else {
            println!("Skipping verify_models_swap_and_ram: no models/ directory found.");
            return;
        };
        println!("Models dir: {}", dir.display());

        let (ws0, priv0) = process_ram_mib();
        println!("Baseline RAM: WS={ws0:.1} MiB, Private={priv0:.1} MiB");

        let t0 = Instant::now();
        let mut engine = AsrEngine::new(dir, 4).expect("AsrEngine::new should succeed");
        let (ws_lid, priv_lid) = process_ram_mib();
        println!(
            "After registry + optional tinylid/VAD ({:?}, has_lid={}): WS={ws_lid:.1} MiB, Private={priv_lid:.1} MiB",
            t0.elapsed(),
            engine.has_lid()
        );

        let dummy_audio = vec![0.0f32; 16_000];
        let packs: Vec<(String, PathBuf, String)> = engine
            .registry()
            .packs()
            .iter()
            .map(|p| (p.file_name.clone(), p.path.clone(), p.langs[0].clone()))
            .collect();
        assert!(!packs.is_empty(), "expected at least one .tzf model pack");

        for (file_name, path, first_lang) in &packs {
            let t = Instant::now();
            let models = engine
                .ensure_pack_path(path)
                .expect("ensure_pack_path should succeed");
            let langs = models.langs();
            assert!(!langs.is_empty(), "Model {file_name} should expose at least one language");
            let load_ms = t.elapsed().as_secs_f64() * 1000.0;
            let (ws, priv_b) = process_ram_mib();
            println!(
                "Loaded {file_name:<18} (langs={langs:?}) in {load_ms:6.1} ms | WS={ws:5.1} MiB, Private={priv_b:5.1} MiB"
            );

            let t_tx = Instant::now();
            let (text, lang) = engine
                .transcribe(&dummy_audio, first_lang, &[])
                .expect("transcribe should succeed");
            assert_eq!(lang, *first_lang);
            println!(
                "  Transcribed 1s silence ({lang}) in {:.1} ms -> {text:?}",
                t_tx.elapsed().as_secs_f64() * 1000.0
            );
        }

        if let Some((first_file, first_path, _)) = packs.first()
            && packs.len() > 1
        {
            let t = Instant::now();
            let _ = engine.ensure_pack_path(first_path).expect("swap back should succeed");
            let (ws, priv_b) = process_ram_mib();
            println!(
                "Swapped back to {first_file:<18} in {:6.1} ms | WS={ws:5.1} MiB, Private={priv_b:5.1} MiB",
                t.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    fn verify_no_memory_leak() {
        let Some(dir) = crate::config::resolve_models_dir() else {
            println!("Skipping verify_no_memory_leak: no models/ directory found.");
            return;
        };

        let mut engine = AsrEngine::new(dir, 4).expect("AsrEngine::new should succeed");
        let packs: Vec<String> = engine
            .registry()
            .packs()
            .iter()
            .map(|p| p.langs[0].clone())
            .collect();
        assert!(!packs.is_empty());

        let dummy_audio = vec![0.0f32; 16_000];
        let mut priv_cycle2 = 0.0f64;
        let mut priv_cycle10 = 0.0f64;

        for cycle in 1..=10 {
            for lang in &packs {
                let _ = engine
                    .transcribe(&dummy_audio, lang, &[])
                    .expect("cycle transcribe should succeed");
            }
            if engine.has_lid() {
                let _ = engine
                    .transcribe(&dummy_audio, "auto", &[])
                    .expect("cycle auto transcribe should succeed");
            }
            let (ws, priv_b) = process_ram_mib();
            println!("Leak check cycle {cycle:2}/10: WS={ws:5.1} MiB, Private={priv_b:5.1} MiB");
            if cycle == 2 {
                priv_cycle2 = priv_b;
            }
            if cycle == 10 {
                priv_cycle10 = priv_b;
            }
        }

        let growth = priv_cycle10 - priv_cycle2;
        println!(
            "Private RAM delta (cycle 2 -> cycle 10): {growth:+.2} MiB"
        );
        assert!(
            growth < 10.0,
            "Unexpected Private RAM growth across 10 cycles: {growth:+.2} MiB"
        );
    }
}
