use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Instant;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{DiscoveredPack, OutputMode, discover_model_packs};
use crate::debug_log::DebugLogger;
use crate::output;

pub const WM_APP_STATUS: u32 = WM_APP + 12;
pub const WM_APP_HF_STATE: u32 = WM_APP + 13;

/// `wparam` codes for `WM_APP_STATUS` (all carry a heap `*mut String` in `lparam`).
pub const STATUS_DONE: usize = 0;
pub const STATUS_ERROR: usize = 1;
pub const STATUS_ARM_HANDS_FREE: usize = 2;
pub const STATUS_DISARM_HANDS_FREE: usize = 3;
pub const STATUS_SHOW_VOICE_COMMANDS: usize = 4;

/// `wparam` codes for `WM_APP_HF_STATE` (carry integer flags in `lparam`, never pointers).
pub const HF_STATE_SPEECH_START: usize = 1;
pub const HF_STATE_SPEECH_END: usize = 2;

const MIN_AUDIO_SAMPLES: usize = 2_400; // 150ms at 16 kHz

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscribeSource {
    Manual,
    HandsFree,
}

impl TranscribeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            TranscribeSource::Manual => "manual",
            TranscribeSource::HandsFree => "handsfree",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlCmd {
    WakeUpListener,
    Sleep,
    ShowVoiceCommands,
    PressEnter,
    PressEscape,
}

/// Detects standalone voice control commands before formatting or typing.
/// Only matches when the entire normalized utterance is the exact command phrase.
pub fn detect_control_command_with_phrases(
    raw_text: &str,
    enter_phrases: &[String],
    escape_phrases: &[String],
) -> Option<ControlCmd> {
    let mut norm = String::with_capacity(raw_text.len());
    let mut prev_space = true;
    for ch in raw_text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                norm.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            norm.push(' ');
            prev_space = true;
        }
    }
    let norm = norm.trim_end();
    if norm == "wake up listener" {
        return Some(ControlCmd::WakeUpListener);
    }
    if matches!(norm, "stop listening" | "go to sleep") {
        return Some(ControlCmd::Sleep);
    }
    if matches!(norm, "show voice commands" | "voice commands help") {
        return Some(ControlCmd::ShowVoiceCommands);
    }
    if crate::phonetic::matches_standalone_phrase(
        norm,
        enter_phrases,
        crate::phonetic::STRICT_CMD_THRESHOLD,
    ) {
        return Some(ControlCmd::PressEnter);
    }
    if crate::phonetic::matches_standalone_phrase(
        norm,
        escape_phrases,
        crate::phonetic::STRICT_CMD_THRESHOLD,
    ) {
        return Some(ControlCmd::PressEscape);
    }
    None
}

#[cfg(test)]
pub fn detect_control_command(raw_text: &str) -> Option<ControlCmd> {
    detect_control_command_with_phrases(
        raw_text,
        &crate::config::default_enter_phrases(),
        &crate::config::default_escape_phrases(),
    )
}

struct PendingJobGuard<'a> {
    counter: Option<&'a AtomicUsize>,
}

impl Drop for PendingJobGuard<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.counter {
            c.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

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
        flow_launcher_enabled: bool,
        flow_launcher_hotkey: String,
        flow_launcher_wake_words: Vec<String>,
        skip_paste_if_plain: bool,
        source: TranscribeSource,
    },
    CheckEou {
        audio: Vec<f32>,
        lang_mode: String,
        reply: mpsc::Sender<Option<f32>>,
    },
    ResetSpacing,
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

    pub fn check_eou(&mut self, audio: &[f32], lang_mode: &str) -> Option<f32> {
        if audio.len() < MIN_AUDIO_SAMPLES {
            return None;
        }
        if self.loaded.is_none() {
            let _ = self.preload_lang(lang_mode);
        }
        let (_, models) = self.loaded.as_ref()?;
        let langs = models.langs();
        let requested = lang_mode.trim().to_ascii_lowercase();
        let target = if requested != "auto"
            && let Some(code) = langs.iter().find(|c| {
                c.eq_ignore_ascii_case(&requested)
                    || c.split(['-', '_'])
                        .next()
                        .is_some_and(|b| b.eq_ignore_ascii_case(&requested))
            })
        {
            *code
        } else {
            *langs.first()?
        };
        models.end_of_turn(audio, target)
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
        // 500 ms static trailing silence lets Zipformer2 flush short 1-2 word utterances and final syllables.
        static TAIL_SILENCE: [f32; 8_000] = [0.0; 8_000];
        tx.push(audio);
        tx.push(&TAIL_SILENCE);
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
    debug_logger: Arc<DebugLogger>,
    pending_hf_jobs: Arc<AtomicUsize>,
    chatter_strikes: Arc<AtomicUsize>,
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

            let mut hf_needs_leading_space = false;
            let mut command_table = crate::launcher::CommandTable::new();
            let cfg_path = crate::config::Config::config_path();
            let mut phrase_cache_mtime: Option<std::time::SystemTime> = None;
            let mut enter_phrases = crate::config::default_enter_phrases();
            let mut escape_phrases = crate::config::default_escape_phrases();
            let reload_phrases = |path: &std::path::Path,
                                  cached_mtime: &mut Option<std::time::SystemTime>,
                                  enter: &mut Vec<String>,
                                  escape: &mut Vec<String>| {
                let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
                if mtime != *cached_mtime {
                    *cached_mtime = mtime;
                    if let Ok(text) = std::fs::read_to_string(path) {
                        let parsed = crate::config::Config::parse_str(&text);
                        *enter = parsed.enter_phrases;
                        *escape = parsed.escape_phrases;
                    }
                }
            };
            reload_phrases(&cfg_path, &mut phrase_cache_mtime, &mut enter_phrases, &mut escape_phrases);

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    EngineCmd::ResetSpacing => {
                        hf_needs_leading_space = false;
                    }
                    EngineCmd::CheckEou {
                        audio,
                        lang_mode,
                        reply,
                    } => {
                        let t0 = Instant::now();
                        let prob = engine.check_eou(&audio, &lang_mode);
                        let eou_ms = t0.elapsed().as_millis();
                        match prob {
                            Some(p) => debug_logger.log(
                                "EOU_PROBE",
                                &format!("prob={p:.3} eou_ms={eou_ms} dur_ms={}", (audio.len() * 1000) / 16_000),
                            ),
                            None => debug_logger.log(
                                "EOU_PROBE",
                                &format!("prob=none eou_ms={eou_ms} dur_ms={}", (audio.len() * 1000) / 16_000),
                            ),
                        }
                        let _ = reply.send(prob);
                    }
                    EngineCmd::Transcribe {
                        audio,
                        lang_mode,
                        lid_langs,
                        output_mode,
                        smart_format,
                        flow_launcher_enabled,
                        flow_launcher_hotkey,
                        flow_launcher_wake_words,
                        skip_paste_if_plain,
                        source,
                    } => {
                        let _guard = PendingJobGuard {
                            counter: (source == TranscribeSource::HandsFree)
                                .then_some(pending_hf_jobs.as_ref()),
                        };
                        let t0 = Instant::now();
                        match engine.transcribe(&audio, &lang_mode, &lid_langs) {
                            Ok((raw_text, lang)) => {
                                let infer_ms = t0.elapsed().as_millis();
                                reload_phrases(
                                    &cfg_path,
                                    &mut phrase_cache_mtime,
                                    &mut enter_phrases,
                                    &mut escape_phrases,
                                );
                                if let Some(cmd) = detect_control_command_with_phrases(
                                    &raw_text,
                                    &enter_phrases,
                                    &escape_phrases,
                                ) {
                                    chatter_strikes.store(0, Ordering::Release);
                                    match cmd {
                                        ControlCmd::WakeUpListener => {
                                            hf_needs_leading_space = false;
                                            debug_logger.log(
                                                "VOICE_CMD",
                                                &format!(
                                                    "cmd=wake_up_listener source={} infer_ms={infer_ms}",
                                                    source.as_str()
                                                ),
                                            );
                                            post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_ARM_HANDS_FREE,
                                                String::new(),
                                            );
                                        }
                                        ControlCmd::Sleep => {
                                            hf_needs_leading_space = false;
                                            debug_logger.log(
                                                "VOICE_CMD",
                                                &format!(
                                                    "cmd=sleep source={} infer_ms={infer_ms}",
                                                    source.as_str()
                                                ),
                                            );
                                            post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_DISARM_HANDS_FREE,
                                                String::new(),
                                            );
                                        }
                                        ControlCmd::ShowVoiceCommands => {
                                            debug_logger.log(
                                                "VOICE_CMD",
                                                &format!(
                                                    "cmd=show_voice_commands source={} infer_ms={infer_ms}",
                                                    source.as_str()
                                                ),
                                            );
                                            post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_SHOW_VOICE_COMMANDS,
                                                String::new(),
                                            );
                                        }
                                        ControlCmd::PressEnter => {
                                            hf_needs_leading_space = false;
                                            let res = output::send_enter();
                                            debug_logger.log(
                                                "VOICE_CMD",
                                                &format!(
                                                    "cmd=press_enter source={} infer_ms={infer_ms} ok={}",
                                                    source.as_str(),
                                                    res.is_ok()
                                                ),
                                            );
                                            match res {
                                                Ok(()) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_DONE,
                                                    "[CMD] Enter".to_string(),
                                                ),
                                                Err(err) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_ERROR,
                                                    err,
                                                ),
                                            }
                                        }
                                        ControlCmd::PressEscape => {
                                            hf_needs_leading_space = false;
                                            let res = output::send_escape();
                                            debug_logger.log(
                                                "VOICE_CMD",
                                                &format!(
                                                    "cmd=press_escape source={} infer_ms={infer_ms} ok={}",
                                                    source.as_str(),
                                                    res.is_ok()
                                                ),
                                            );
                                            match res {
                                                Ok(()) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_DONE,
                                                    "[CMD] Escape".to_string(),
                                                ),
                                                Err(err) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_ERROR,
                                                    err,
                                                ),
                                            }
                                        }
                                    }
                                    continue;
                                }

                                if flow_launcher_enabled
                                    && let Some(spoken_cmd) =
                                        crate::launcher::extract_launcher_query(
                                            &raw_text,
                                            &flow_launcher_wake_words,
                                        )
                                {
                                    hf_needs_leading_space = false;
                                    chatter_strikes.store(0, Ordering::Release);
                                    if let Some(action) =
                                        crate::launcher::detect_direct_action(&spoken_cmd)
                                    {
                                        let res = crate::launcher::execute_direct_action(&action);
                                        debug_logger.log(
                                            "DIRECT_ACTION",
                                            &format!(
                                                "source={} infer_ms={infer_ms} ok={}",
                                                source.as_str(),
                                                res.is_ok()
                                            ),
                                        );
                                        match res {
                                            Ok(label) => post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_DONE,
                                                format!("[CMD] {label}"),
                                            ),
                                            Err(err) => post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_ERROR,
                                                err,
                                            ),
                                        }
                                        continue;
                                    }
                                    match command_table.resolve(&spoken_cmd) {
                                        Ok(resolved) => {
                                            let hk = crate::launcher::LauncherHotkey::parse(
                                                &flow_launcher_hotkey,
                                            )
                                            .unwrap_or_default();
                                            let res = crate::launcher::send_to_flow_launcher(
                                                &resolved.query,
                                                &hk,
                                            );
                                            let ok = res.is_ok();
                                            debug_logger.log(
                                                "LAUNCHER",
                                                &format!(
                                                    "source={} infer_ms={infer_ms} rule_matched={} ok={ok}",
                                                    source.as_str(),
                                                    resolved.rule_matched
                                                ),
                                            );
                                            match res {
                                                Ok(()) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_DONE,
                                                    format!("[FLOW] {}", resolved.query),
                                                ),
                                                Err(err) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_ERROR,
                                                    err,
                                                ),
                                            }
                                        }
                                        Err(err) => {
                                            debug_logger.log(
                                                "LAUNCHER",
                                                &format!(
                                                    "source={} infer_ms={infer_ms} rule_matched=false ok=false",
                                                    source.as_str()
                                                ),
                                            );
                                            post_status(
                                                notify_hwnd.load(Ordering::Acquire),
                                                STATUS_ERROR,
                                                err,
                                            );
                                        }
                                    }
                                    continue;
                                }

                                let text = if smart_format && !raw_text.is_empty() {
                                    crate::format::format_text(&raw_text)
                                } else {
                                    raw_text
                                };
                                let chars = text.chars().count();
                                if source == TranscribeSource::HandsFree
                                    && skip_paste_if_plain
                                    && !text.is_empty()
                                {
                                    hf_needs_leading_space = false;
                                    let strikes = chatter_strikes.fetch_add(1, Ordering::AcqRel) + 1;
                                    debug_logger.log(
                                        "PASTE_SKIPPED",
                                        &format!(
                                            "reason=non_text_window infer_ms={infer_ms} chars={chars} strikes={strikes}"
                                        ),
                                    );
                                    if strikes >= 3 {
                                        debug_logger.log(
                                            "HANDS_FREE_AUTO_SLEEP",
                                            "reason=room_chatter",
                                        );
                                        post_status(
                                            notify_hwnd.load(Ordering::Acquire),
                                            STATUS_DISARM_HANDS_FREE,
                                            "Hands-Free auto-slept (room chatter)".to_string(),
                                        );
                                    } else {
                                        post_status(
                                            notify_hwnd.load(Ordering::Acquire),
                                            STATUS_DONE,
                                            "[SKIP] No text box focused".to_string(),
                                        );
                                    }
                                    continue;
                                }
                                let leading_space = source == TranscribeSource::HandsFree
                                    && hf_needs_leading_space
                                    && output_mode != OutputMode::Clipboard;
                                if !text.is_empty() {
                                    chatter_strikes.store(0, Ordering::Release);
                                }
                                if !text.is_empty()
                                    && let Err(err) =
                                        output::deliver_text_ex(&text, output_mode, leading_space)
                                {
                                    debug_logger.log(
                                        "DELIVER_ERROR",
                                        &format!("source={} mode={}", source.as_str(), output_mode.as_str()),
                                    );
                                    post_status(
                                        notify_hwnd.load(Ordering::Acquire),
                                        STATUS_ERROR,
                                        err,
                                    );
                                    continue;
                                }
                                if !text.is_empty() && source == TranscribeSource::HandsFree {
                                    if output_mode == OutputMode::Clipboard {
                                        hf_needs_leading_space = false;
                                    } else {
                                        hf_needs_leading_space = !text.ends_with('\n');
                                    }
                                }
                                debug_logger.log(
                                    "TRANSCRIBE",
                                    &format!(
                                        "source={} lang={} infer_ms={infer_ms} chars={chars} leading_space={leading_space}",
                                        source.as_str(),
                                        if lang.is_empty() { "-" } else { &lang }
                                    ),
                                );
                                let msg = if text.is_empty() {
                                    String::new()
                                } else {
                                    format!("[{}] {}", lang.to_uppercase(), text)
                                };
                                post_status(notify_hwnd.load(Ordering::Acquire), STATUS_DONE, msg);
                            }
                            Err(err) => {
                                debug_logger.log(
                                    "TRANSCRIBE_ERROR",
                                    &format!("source={} infer_ms={}", source.as_str(), t0.elapsed().as_millis()),
                                );
                                post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                            }
                        }
                    }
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

pub(crate) fn post_status(hwnd_raw: isize, code: usize, message: String) {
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
    fn detects_exact_voice_control_commands_only() {
        assert_eq!(
            detect_control_command("Wake up listener."),
            Some(ControlCmd::WakeUpListener)
        );
        assert_eq!(
            detect_control_command("  wake up, listener! "),
            Some(ControlCmd::WakeUpListener)
        );
        assert_eq!(detect_control_command("Stop listening."), Some(ControlCmd::Sleep));
        assert_eq!(detect_control_command("go to sleep!"), Some(ControlCmd::Sleep));
        assert_eq!(
            detect_control_command("Show voice commands."),
            Some(ControlCmd::ShowVoiceCommands)
        );
        assert_eq!(
            detect_control_command("voice commands help"),
            Some(ControlCmd::ShowVoiceCommands)
        );

        // Must NOT trigger when embedded inside a sentence
        assert_eq!(
            detect_control_command("I need to go to sleep early tonight."),
            None
        );
        assert_eq!(
            detect_control_command("Please stop listening to that podcast."),
            None
        );
        assert_eq!(
            detect_control_command("Can you wake up listener later"),
            None
        );
        assert_eq!(
            detect_control_command("Please show voice commands later"),
            None
        );
        assert_eq!(
            detect_control_command("Press enter."),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Hit enter"),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Press Ender."),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Press Endar"),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Heat Ender"),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Send prompt."),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Submit now."),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command("Press escape!"),
            Some(ControlCmd::PressEscape)
        );
        assert_eq!(
            detect_control_command("Hit escape"),
            Some(ControlCmd::PressEscape)
        );
        assert_eq!(
            detect_control_command("Then press enter to continue"),
            None
        );
        assert_eq!(detect_control_command("enter"), None);
    }

    #[test]
    fn detects_custom_enter_and_escape_phrases() {
        let enter = vec!["send it".to_string(), "go ahead".to_string()];
        let escape = vec!["cancel that".to_string()];
        assert_eq!(
            detect_control_command_with_phrases("Send it!", &enter, &escape),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command_with_phrases("go ahead.", &enter, &escape),
            Some(ControlCmd::PressEnter)
        );
        assert_eq!(
            detect_control_command_with_phrases("Cancel that", &enter, &escape),
            Some(ControlCmd::PressEscape)
        );
        // Embedded sentence must still NOT trigger.
        assert_eq!(
            detect_control_command_with_phrases("I will send it tomorrow", &enter, &escape),
            None
        );
        // Removed default phrase no longer triggers.
        assert_eq!(
            detect_control_command_with_phrases("press enter", &enter, &escape),
            None
        );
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
