use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{Config, DiscoveredPack, LauncherBackend, OutputMode, discover_model_packs};
use crate::debug_log::DebugLogger;
use crate::earcon::{EarconKind, play_earcon};
use crate::helper_client::{TtsController, emit_voice_cmd_audio};
use crate::hotkey::{HotkeyHook, WM_APP_CONFIRM_KEY};
use crate::launcher::{NativeAction, RiskTier};
use crate::llm::{self, LlmRequest};
use crate::output;

pub const WM_APP_STATUS: u32 = WM_APP + 12;
pub const WM_APP_HF_STATE: u32 = WM_APP + 13;
pub const WM_APP_CONFIRM_REQ: u32 = WM_APP + 14;

pub struct PendingConfirm {
    pub label: String,
    pub action: NativeAction,
}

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
    let norm = normalize_cmd_text(raw_text);
    if norm == "wake up listener" {
        return Some(ControlCmd::WakeUpListener);
    }
    if matches!(norm.as_str(), "stop listening" | "go to sleep") {
        return Some(ControlCmd::Sleep);
    }
    if matches!(norm.as_str(), "show voice commands" | "voice commands help") {
        return Some(ControlCmd::ShowVoiceCommands);
    }
    if crate::phonetic::matches_standalone_phrase(
        &norm,
        enter_phrases,
        crate::phonetic::STRICT_CMD_THRESHOLD,
    ) {
        return Some(ControlCmd::PressEnter);
    }
    if crate::phonetic::matches_standalone_phrase(
        &norm,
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
    #[cfg_attr(not(test), allow(dead_code))]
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

    #[cfg_attr(not(test), allow(dead_code))]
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
        if !vad_path.is_file() {
            return Err(format!("Missing required VAD model: {}", vad_path.display()));
        }

        // `tinylid.bin` (~7 MiB) and its bound VAD bytes (~2.1 MiB) are strictly lazy-loaded
        // ONLY when `lang_mode == "auto"` and freed when switching back to a fixed language.
        Ok(Self {
            models_dir,
            threads,
            registry,
            lid: None,
            loaded: None,
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has_lid(&self) -> bool {
        self.lid.is_some() || self.models_dir.join("tinylid.bin").is_file()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_lid_loaded(&self) -> bool {
        self.lid.is_some()
    }

    fn ensure_lid(&mut self) -> Option<&tinyasr::lid::Model> {
        if self.lid.is_none() {
            let lid_path = self.models_dir.join("tinylid.bin");
            let vad_path = self.models_dir.join("silero_vad.onnx");
            if lid_path.is_file() && vad_path.is_file() {
                if let (Ok(lid_bytes), Ok(vad_bytes)) =
                    (std::fs::read(&lid_path), std::fs::read(&vad_path))
                    && let Ok(mut m) = tinyasr::lid::Model::from_bytes(&lid_bytes)
                    && m.set_vad(&vad_bytes).is_ok()
                {
                    m.set_threads(self.threads);
                    self.lid = Some(m);
                }
            }
        }
        self.lid.as_ref()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn registry(&self) -> &ModelRegistry {
        &self.registry
    }

    #[allow(dead_code)]
    pub fn loaded_path(&self) -> Option<&Path> {
        self.loaded.as_ref().map(|(p, _)| p.as_path())
    }

    fn resolve_target_lang(&mut self, audio: &[f32], lang_mode: &str, lid_langs: &[String]) -> String {
        let requested = lang_mode.trim().to_ascii_lowercase();
        if requested != "auto" {
            self.lid = None;
            if self.registry.path_for_lang(&requested).is_some() {
                return requested;
            }
            return self.registry.default_lang();
        }

        let candidates: Vec<String> = if lid_langs.is_empty() {
            self.registry.available_langs()
        } else {
            lid_langs
                .iter()
                .filter(|l| self.registry.path_for_lang(l).is_some())
                .cloned()
                .collect()
        };
        if !candidates.is_empty()
            && let Some(lid) = self.ensure_lid()
        {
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
            self.lid = None;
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

    #[cfg(test)]
    pub fn transcribe(
        &mut self,
        audio: &[f32],
        lang_mode: &str,
        lid_langs: &[String],
    ) -> Result<(String, String), String> {
        self.transcribe_with_context(audio, lang_mode, lid_langs, &[], 0.0)
    }

    pub fn transcribe_with_context(
        &mut self,
        audio: &[f32],
        lang_mode: &str,
        lid_langs: &[String],
        hotwords: &[String],
        hotwords_score: f32,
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
        if !hotwords.is_empty() {
            let refs: Vec<&str> = hotwords.iter().map(String::as_str).collect();
            tx.set_context_phrases(&refs, hotwords_score);
        }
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
    tts: Arc<TtsController>,
) -> (Sender<EngineCmd>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<EngineCmd>();

    let handle = thread::Builder::new()
        .name("tinyjarvis-worker".to_string())
        .spawn(move || {
            let mut engine = match AsrEngine::new(models_dir, threads) {
                Ok(e) => e,
                Err(err) => {
                    post_status(notify_hwnd.load(Ordering::Acquire), STATUS_ERROR, err);
                    return;
                }
            };

            let mut hf_needs_leading_space = false;
            let mut hf_sentence_open = false;
            let mut hf_last_chunk_at: Option<Instant> = None;
            let cfg_path = Config::config_path();
            let mut cached_cfg_mtime: Option<std::time::SystemTime> = None;
            let mut live_cfg = Config::default();
            let mut cached_hotwords: Vec<String> = Vec::new();
            let reload_live_cfg = |path: &Path,
                                   cached_mtime: &mut Option<std::time::SystemTime>,
                                   target: &mut Config,
                                   hotwords: &mut Vec<String>| {
                let mtime = crate::launcher::catalog::file_mtime(path);
                if mtime != *cached_mtime {
                    *cached_mtime = mtime;
                    if let Ok(text) = std::fs::read_to_string(path) {
                        *target = Config::parse_str(&text);
                        *hotwords = target.hotword_phrases();
                    }
                }
            };
            reload_live_cfg(
                &cfg_path,
                &mut cached_cfg_mtime,
                &mut live_cfg,
                &mut cached_hotwords,
            );
            let mut command_table = crate::launcher::CommandTable::new(live_cfg.bookmarks_enabled);

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    EngineCmd::ResetSpacing => {
                        hf_needs_leading_space = false;
                        hf_sentence_open = false;
                        hf_last_chunk_at = None;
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
                        reload_live_cfg(
                            &cfg_path,
                            &mut cached_cfg_mtime,
                            &mut live_cfg,
                            &mut cached_hotwords,
                        );
                        let t0 = Instant::now();
                        match engine.transcribe_with_context(
                            &audio,
                            &lang_mode,
                            &lid_langs,
                            &cached_hotwords,
                            live_cfg.hotwords_score,
                        ) {
                            Ok((raw_text, lang)) => {
                                let infer_ms = t0.elapsed().as_millis();
                                let maybe_collect = |kind: &str, formatted_text: &str| {
                                    if live_cfg.collect_audio && !raw_text.is_empty() {
                                        if let Err(err) = crate::collector::record_clip(
                                            &crate::collector::ClipRecord {
                                                audio: &audio,
                                                raw_text: &raw_text,
                                                formatted_text,
                                                lang: &lang,
                                                source: source.as_str(),
                                                kind,
                                                infer_ms,
                                                hotwords_count: cached_hotwords.len(),
                                                hotwords_score: live_cfg.hotwords_score,
                                            },
                                        ) {
                                            debug_logger.log("COLLECT_ERR", &err);
                                        }
                                    }
                                };

                                // Fast-path voice barge-in to silence TTS or answer Tier-B confirm prompt.
                                let norm_utt = normalize_cmd_text(&raw_text);
                                if tts.is_speaking()
                                    && matches!(
                                        norm_utt.as_str(),
                                        "stop" | "stop speaking" | "stop talking" | "quiet" | "be quiet"
                                    )
                                {
                                    tts.stop();
                                    maybe_collect("command", &raw_text);
                                    post_status(
                                        notify_hwnd.load(Ordering::Acquire),
                                        STATUS_DONE,
                                        "[CMD] Speech stopped".to_string(),
                                    );
                                    continue;
                                }
                                if HotkeyHook::is_confirm_active() {
                                    let confirm_yes = matches!(norm_utt.as_str(), "confirm" | "yes" | "do it")
                                        || crate::phonetic::matches_standalone_phrase(
                                            &norm_utt,
                                            &live_cfg.enter_phrases,
                                            crate::phonetic::STRICT_CMD_THRESHOLD,
                                        );
                                    let confirm_no = matches!(norm_utt.as_str(), "cancel" | "no" | "abort")
                                        || crate::phonetic::matches_standalone_phrase(
                                            &norm_utt,
                                            &live_cfg.escape_phrases,
                                            crate::phonetic::STRICT_CMD_THRESHOLD,
                                        );
                                    if confirm_yes || confirm_no {
                                        HotkeyHook::set_confirm_active(false);
                                        maybe_collect("command", &raw_text);
                                        let hwnd = notify_hwnd.load(Ordering::Acquire) as HWND;
                                        if !hwnd.is_null() {
                                            unsafe {
                                                PostMessageW(
                                                    hwnd,
                                                    WM_APP_CONFIRM_KEY,
                                                    usize::from(confirm_yes),
                                                    0,
                                                );
                                            }
                                        }
                                        continue;
                                    }
                                }

                                if let Some(cmd) = detect_control_command_with_phrases(
                                    &raw_text,
                                    &live_cfg.enter_phrases,
                                    &live_cfg.escape_phrases,
                                ) {
                                    maybe_collect("command", &raw_text);
                                    chatter_strikes.store(0, Ordering::Release);
                                    match cmd {
                                        ControlCmd::WakeUpListener => {
                                            hf_needs_leading_space = false;
                                            hf_sentence_open = false;
                                            hf_last_chunk_at = None;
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
                                            hf_sentence_open = false;
                                            hf_last_chunk_at = None;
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
                                            hf_sentence_open = false;
                                            hf_last_chunk_at = None;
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
                                            hf_sentence_open = false;
                                            hf_last_chunk_at = None;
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
                                    hf_sentence_open = false;
                                    hf_last_chunk_at = None;
                                    maybe_collect("command", &raw_text);
                                    chatter_strikes.store(0, Ordering::Release);
                                    let need_flow = live_cfg.launcher_backend == LauncherBackend::Flow;
                                    if need_flow
                                        && let Some(action) =
                                            crate::launcher::detect_direct_action(&spoken_cmd)
                                    {
                                        let res = crate::launcher::execute_direct_action(&action);
                                        match res {
                                            Ok(label) => {
                                                emit_voice_cmd_audio(
                                                    &live_cfg,
                                                    &tts,
                                                    EarconKind::Success,
                                                    Some(&label),
                                                    None,
                                                );
                                                post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_DONE,
                                                    format!("[CMD] {label}"),
                                                );
                                            }
                                            Err(err) => {
                                                emit_voice_cmd_audio(
                                                    &live_cfg,
                                                    &tts,
                                                    EarconKind::Error,
                                                    Some("Command failed"),
                                                    None,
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

                                    match command_table.resolve(
                                        &spoken_cmd,
                                        live_cfg.bookmarks_enabled,
                                        need_flow,
                                    ) {
                                        Ok(plan) if need_flow => {
                                            let hk = crate::launcher::LauncherHotkey::parse(
                                                &flow_launcher_hotkey,
                                            )
                                            .unwrap_or_default();
                                            let res = crate::launcher::send_to_flow_launcher(
                                                &plan.flow_query,
                                                &hk,
                                            );
                                            debug_logger.log(
                                                "LAUNCHER",
                                                &format!(
                                                    "backend=flow source={} infer_ms={infer_ms} rule_matched={} ok={}",
                                                    source.as_str(),
                                                    plan.rule_matched,
                                                    res.is_ok()
                                                ),
                                            );
                                            match res {
                                                Ok(()) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_DONE,
                                                    format!("[FLOW] {}", plan.flow_query),
                                                ),
                                                Err(err) => post_status(
                                                    notify_hwnd.load(Ordering::Acquire),
                                                    STATUS_ERROR,
                                                    err,
                                                ),
                                            }
                                        }
                                        Ok(plan) => {
                                            handle_native_plan(
                                                plan,
                                                &live_cfg,
                                                &notify_hwnd,
                                                &tts,
                                                &debug_logger,
                                                source,
                                                infer_ms,
                                                output_mode,
                                            );
                                        }
                                        Err(err) => {
                                            emit_voice_cmd_audio(
                                                &live_cfg,
                                                &tts,
                                                EarconKind::Error,
                                                Some("Command failed"),
                                                None,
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

                                let (clean_raw, ended_unfinished) =
                                    strip_synthetic_unfinished_ellipsis(&raw_text);
                                let continuing_open_sentence =
                                    source == TranscribeSource::HandsFree
                                        && hf_sentence_open
                                        && hf_last_chunk_at
                                            .is_some_and(|t| t.elapsed() < Duration::from_secs(15));
                                let text = if smart_format && !clean_raw.is_empty() {
                                    crate::format::format_text_with_context(
                                        &clean_raw,
                                        !continuing_open_sentence,
                                    )
                                } else {
                                    let mut t = clean_raw;
                                    if continuing_open_sentence && !t.is_empty() {
                                        crate::format::lowercase_continuation_lead(&mut t);
                                    }
                                    t
                                };
                                let chars = text.chars().count();
                                maybe_collect("dictation", &text);
                                if source == TranscribeSource::HandsFree
                                    && skip_paste_if_plain
                                    && !text.is_empty()
                                {
                                    hf_needs_leading_space = false;
                                    hf_sentence_open = false;
                                    hf_last_chunk_at = None;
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
                                    hf_sentence_open = ended_unfinished
                                        && !text.ends_with(['.', '?', '!', ':', '\n']);
                                    hf_last_chunk_at = Some(Instant::now());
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

fn normalize_cmd_text(raw_text: &str) -> String {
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
    norm.trim_end().to_string()
}

/// Strips synthetic trailing `"..."` / `'…'` emitted by `tinyasr::Transcription` when a
/// buffer ends on an unfinished clause, returning `(cleaned_text, ended_unfinished)`.
pub(crate) fn strip_synthetic_unfinished_ellipsis(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed
        .strip_suffix("...")
        .or_else(|| trimmed.strip_suffix('…'))
    {
        return (stripped.trim_end().to_string(), true);
    }
    let unfinished = !trimmed.is_empty()
        && !trimmed.ends_with(['.', '?', '!', ':', '"', '»']);
    (trimmed.to_string(), unfinished)
}

#[allow(clippy::too_many_arguments)]
fn handle_native_plan(
    plan: crate::launcher::ActionPlan,
    live_cfg: &Config,
    notify_hwnd: &Arc<AtomicIsize>,
    tts: &Arc<TtsController>,
    debug_logger: &Arc<DebugLogger>,
    source: TranscribeSource,
    infer_ms: u128,
    output_mode: OutputMode,
) {
    let earcons = live_cfg.earcons_enabled;
    let hwnd_raw = notify_hwnd.load(Ordering::Acquire);

    if plan.tier == RiskTier::Confirm {
        let prompt = format!("Confirm {}", plan.label);
        emit_voice_cmd_audio(live_cfg, tts, EarconKind::Confirm, Some(&prompt), None);
        HotkeyHook::set_confirm_active(true);
        post_confirm_req(
            hwnd_raw,
            PendingConfirm {
                label: plan.label,
                action: plan.action,
            },
        );
        return;
    }

    match plan.action {
        NativeAction::StopTts => {
            tts.stop();
            post_status(hwnd_raw, STATUS_DONE, "[CMD] Speech stopped".to_string());
        }
        NativeAction::LlmAsk { prompt } => {
            if !live_cfg.tts_confirm_commands {
                play_earcon(EarconKind::Success, earcons);
            }
            post_status(hwnd_raw, STATUS_DONE, "[CMD] Thinking...".to_string());
            let endpoint = live_cfg.llm_endpoint.clone();
            let model = live_cfg.llm_model.clone();
            let tts_mode = live_cfg.tts_mode;
            let tts_confirm = live_cfg.tts_confirm_commands;
            let tts_voice = live_cfg.tts_voice.clone();
            let notify_bg = Arc::clone(notify_hwnd);
            let tts_bg = Arc::clone(tts);
            thread::spawn(move || {
                let res = llm::query_chat_completion(&LlmRequest {
                    endpoint: &endpoint,
                    model: &model,
                    system_prompt: "Answer clearly in 1 to 2 concise spoken sentences unless a CLI command is requested.",
                    user_prompt: &prompt,
                    max_tokens: 180,
                });
                let h = notify_bg.load(Ordering::Acquire);
                match res {
                    Ok(answer) => {
                        let _ = output::set_clipboard_text_pub(&answer);
                        if tts_mode.should_speak(true) || tts_confirm {
                            tts_bg.speak(&answer, &tts_voice);
                        }
                        post_status(h, STATUS_DONE, format!("[LLM] {answer}"));
                    }
                    Err(err) => {
                        if tts_confirm {
                            tts_bg.speak("Request failed", &tts_voice);
                        } else {
                            play_earcon(EarconKind::Error, earcons);
                        }
                        post_status(h, STATUS_ERROR, err);
                    }
                }
            });
        }
        NativeAction::LlmTransformSelection { instruction } => {
            let selected = match output::copy_selection_text() {
                Ok(s) => s,
                Err(err) => {
                    emit_voice_cmd_audio(
                        live_cfg,
                        tts,
                        EarconKind::Error,
                        Some("No text selected"),
                        None,
                    );
                    post_status(hwnd_raw, STATUS_ERROR, err);
                    return;
                }
            };
            if !live_cfg.tts_confirm_commands {
                play_earcon(EarconKind::Success, earcons);
            }
            post_status(hwnd_raw, STATUS_DONE, "[CMD] Rewriting...".to_string());
            let endpoint = live_cfg.llm_endpoint.clone();
            let model = live_cfg.llm_model.clone();
            let tts_confirm = live_cfg.tts_confirm_commands;
            let tts_voice = live_cfg.tts_voice.clone();
            let notify_bg = Arc::clone(notify_hwnd);
            let tts_bg = Arc::clone(tts);
            thread::spawn(move || {
                let res = llm::query_chat_completion(&LlmRequest {
                    endpoint: &endpoint,
                    model: &model,
                    system_prompt: &instruction,
                    user_prompt: &selected,
                    max_tokens: 512,
                });
                let h = notify_bg.load(Ordering::Acquire);
                match res {
                    Ok(rewritten) => {
                        if let Err(err) = output::deliver_text_ex(&rewritten, output_mode, false) {
                            if tts_confirm {
                                tts_bg.speak("Rewrite failed", &tts_voice);
                            } else {
                                play_earcon(EarconKind::Error, earcons);
                            }
                            post_status(h, STATUS_ERROR, err);
                        } else {
                            if tts_confirm {
                                tts_bg.speak("Selection rewritten", &tts_voice);
                            }
                            post_status(h, STATUS_DONE, "[CMD] Rewritten".to_string());
                        }
                    }
                    Err(err) => {
                        if tts_confirm {
                            tts_bg.speak("Rewrite failed", &tts_voice);
                        } else {
                            play_earcon(EarconKind::Error, earcons);
                        }
                        post_status(h, STATUS_ERROR, err);
                    }
                }
            });
        }
        other => {
            let res = crate::launcher::execute_native_action(&other);
            debug_logger.log(
                "NATIVE_CMD",
                &format!(
                    "source={} infer_ms={infer_ms} ok={}",
                    source.as_str(),
                    res.is_ok()
                ),
            );
            match res {
                Ok(outcome) => {
                    let phrase =
                        crate::launcher::spoken_confirmation_for(&plan.label, &other, &outcome);
                    emit_voice_cmd_audio(
                        live_cfg,
                        tts,
                        EarconKind::Success,
                        Some(&phrase),
                        outcome.spoken_text.as_deref(),
                    );
                    post_status(hwnd_raw, STATUS_DONE, format!("[CMD] {}", outcome.label));
                }
                Err(err) => {
                    emit_voice_cmd_audio(
                        live_cfg,
                        tts,
                        EarconKind::Error,
                        Some("Command failed"),
                        None,
                    );
                    post_status(hwnd_raw, STATUS_ERROR, err);
                }
            }
        }
    }
}

pub(crate) fn post_confirm_req(hwnd_raw: isize, req: PendingConfirm) {
    let hwnd = hwnd_raw as HWND;
    if hwnd.is_null() {
        HotkeyHook::set_confirm_active(false);
        return;
    }
    let ptr = Box::into_raw(Box::new(req)) as isize;
    unsafe {
        if PostMessageW(hwnd, WM_APP_CONFIRM_REQ, 0, ptr) == 0 {
            HotkeyHook::set_confirm_active(false);
            drop(Box::from_raw(ptr as *mut PendingConfirm));
        }
    }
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
    fn tinylid_is_lazy_loaded_and_unloaded_on_fixed_lang() {
        let Some(dir) = crate::config::resolve_models_dir() else {
            println!("Skipping tinylid_is_lazy_loaded_and_unloaded_on_fixed_lang: no models/ dir.");
            return;
        };
        if !dir.join("tinylid.bin").is_file() {
            println!("Skipping tinylid_is_lazy_loaded_and_unloaded_on_fixed_lang: no tinylid.bin.");
            return;
        }
        let mut engine = AsrEngine::new(dir, 4).expect("AsrEngine::new should succeed");
        assert!(engine.has_lid());
        assert!(!engine.is_lid_loaded(), "tinylid must NOT load on startup");

        let dummy = vec![0.0f32; 16_000];
        let _ = engine.transcribe(&dummy, "en", &[]).expect("en transcribe");
        assert!(!engine.is_lid_loaded(), "tinylid must stay unloaded for fixed lang");

        let _ = engine.transcribe(&dummy, "auto", &[]).expect("auto transcribe");
        assert!(engine.is_lid_loaded(), "tinylid must lazy-load for auto mode");

        engine.preload_lang("en").expect("preload en");
        assert!(!engine.is_lid_loaded(), "tinylid must unload when switching to fixed lang");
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

    #[test]
    #[ignore]
    fn bench_prototype_model_vs_stock() {
        use crate::json::{JsonParser, JsonVal};

        fn norm_words(s: &str) -> Vec<String> {
            let mut out = Vec::new();
            let mut cur = String::new();
            for ch in s.chars() {
                if ch.is_ascii_alphanumeric() {
                    cur.push(ch.to_ascii_lowercase());
                } else if ch.is_ascii_whitespace() {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
            }
            if !cur.is_empty() {
                out.push(cur);
            }
            out
        }

        fn edit_distance(a: &[String], b: &[String]) -> usize {
            let mut dp: Vec<usize> = (0..=b.len()).collect();
            for (i, x) in a.iter().enumerate() {
                let mut prev = dp[0];
                dp[0] = i + 1;
                for (j, y) in b.iter().enumerate() {
                    let cur = dp[j + 1];
                    let cost = usize::from(x != y);
                    dp[j + 1] = (dp[j + 1] + 1).min(dp[j] + 1).min(prev + cost);
                    prev = cur;
                }
            }
            dp[b.len()]
        }

        fn load_wav_f32(path: &Path) -> Vec<f32> {
            let bytes = std::fs::read(path).expect("wav file must be readable");
            assert!(bytes.len() > 44, "wav too short: {}", path.display());
            // Find the "data" chunk cleanly (falls back to offset 44)
            let mut pos = 12usize;
            let mut data_slice: &[u8] = &bytes[44..];
            while pos + 8 <= bytes.len() {
                let id = &bytes[pos..pos + 4];
                let sz = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
                if id == b"data" {
                    let end = (pos + 8 + sz).min(bytes.len());
                    data_slice = &bytes[pos + 8..end];
                    break;
                }
                pos += 8 + sz;
            }
            data_slice
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect()
        }

        let base = Path::new("training_data");
        let comp_path = base.join("comparison.jsonl");
        let raw_comp =
            std::fs::read_to_string(&comp_path).expect("training_data/comparison.jsonl required");
        let mut good: Vec<(String, String, f64, String)> = Vec::new();
        for line in raw_comp.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let val = JsonParser::parse(line).expect("valid jsonl row");
            let dur = val.get("duration").and_then(JsonVal::as_f64).unwrap_or(0.0);
            let wtext = val
                .get("whisper_text")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .trim();
            let wlow = wtext.to_ascii_lowercase();
            if !(0.5..=30.0).contains(&dur) || wtext.is_empty() || wlow == "*singing*" || wlow == "you" {
                continue;
            }
            let id = val.get("id").and_then(JsonVal::as_str).unwrap_or("").to_string();
            let rel = val
                .get("audio_filepath")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_string();
            good.push((id, rel, dur, wtext.to_string()));
        }

        let n_val = (good.len() / 7).max(10);
        let val_clips = &good[good.len() - n_val..];
        println!("Loaded {} held-out validation clips (from {} filtered)", val_clips.len(), good.len());

        let wavs: Vec<Vec<f32>> = val_clips
            .iter()
            .map(|(_, rel, _, _)| load_wav_f32(&base.join(rel)))
            .collect();

        let vad_bytes = std::fs::read("models/silero_vad.onnx").expect("models/silero_vad.onnx");
        let new_en_bytes = std::fs::read("models/en.tzf").expect("models/en.tzf");
        let mut new_en_model = tinyasr::Models::load(tinyasr::Files {
            asr: &new_en_bytes,
            vad: &vad_bytes,
        })
        .expect("new en.tzf model load");
        new_en_model.set_threads(4);
        println!(
            "tinyasr_version={} | new en.tzf has_pnc={} langs={:?}",
            tinyasr::version(),
            new_en_model.has_pnc(),
            new_en_model.langs()
        );

        let stock_bytes = std::fs::read("models/en-ru-uk.tzf").ok();
        let mut stock_model = stock_bytes.as_deref().map(|b| {
            let mut m = tinyasr::Models::load(tinyasr::Files {
                asr: b,
                vad: &vad_bytes,
            })
            .expect("stock model load");
            m.set_threads(4);
            m
        });

        let proto_bytes = std::fs::read("training_data/exports/en-ru-uk-test.tzf").ok();
        let mut proto_model = proto_bytes.as_deref().map(|b| {
            let mut m = tinyasr::Models::load(tinyasr::Files {
                asr: b,
                vad: &vad_bytes,
            })
            .expect("prototype model load");
            m.set_threads(4);
            m
        });

        let hotwords: &[&str] = &[
            "TinyASR",
            "TinyJarvis",
            "Parakeet",
            "Hey System",
            "SSH Chimera",
            "Press enter",
            "Fundamental Measure Theory",
            "dipoles",
            "quadrupoles",
            "tetrahedral",
            "short-range",
            "repulsive",
            "TIP3P",
            "SPC/E",
            "Lennard-Jones",
            "Google Colab",
            "ContextGraph",
            "hotwords",
            "Zipformer",
            "WASAPI",
        ];

        let run_eval = |models: &tinyasr::Models, hw: &[&str], score: f32| -> (usize, usize, Vec<String>) {
            static TAIL_SILENCE: [f32; 8_000] = [0.0; 8_000];
            let mut tot_err = 0usize;
            let mut tot_words = 0usize;
            let mut hyps = Vec::with_capacity(val_clips.len());
            for (i, (_, _, _, wtext)) in val_clips.iter().enumerate() {
                let mut tx = tinyasr::Transcription::new(models, "en", tinyasr::DEFAULT_BEAM)
                    .expect("Transcription::new");
                if !hw.is_empty() {
                    tx.set_context_phrases(hw, score);
                }
                tx.push(&wavs[i]);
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
                let hyp = out.trim().to_string();
                let rw = norm_words(wtext);
                let hw_words = norm_words(&hyp);
                tot_words += rw.len();
                tot_err += edit_distance(&rw, &hw_words);
                hyps.push(hyp);
            }
            (tot_err, tot_words, hyps)
        };

        let stock_res = stock_model.as_ref().map(|m| {
            (run_eval(m, &[], 0.0), run_eval(m, hotwords, 1.5))
        });
        let proto_res = proto_model.as_ref().map(|m| {
            (run_eval(m, &[], 0.0), run_eval(m, hotwords, 1.5))
        });
        let t_new = std::time::Instant::now();
        let (e_new, w_new, h_new) = run_eval(&new_en_model, &[], 0.0);
        let new_ms = t_new.elapsed().as_millis();
        let (e_new_hw, w_new_hw, h_new_hw) = run_eval(&new_en_model, hotwords, 1.5);

        println!("\n=== BENCHMARK (13 held-out validation clips) ===");
        if let Some(((e_s, w_s, _), (e_sh, w_sh, _))) = &stock_res {
            println!("old en-ru-uk      : {e_s:3}/{w_s} = {:.2}% WER", 100.0 * *e_s as f64 / *w_s as f64);
            println!("old en-ru-uk + HW : {e_sh:3}/{w_sh} = {:.2}% WER", 100.0 * *e_sh as f64 / *w_sh as f64);
        }
        if let Some(((e_p, w_p, _), (e_ph, w_ph, _))) = &proto_res {
            println!("proto FT          : {e_p:3}/{w_p} = {:.2}% WER", 100.0 * *e_p as f64 / *w_p as f64);
            println!("proto FT + HW     : {e_ph:3}/{w_ph} = {:.2}% WER", 100.0 * *e_ph as f64 / *w_ph as f64);
        }
        println!("NEW en.tzf (TZF8) : {e_new:3}/{w_new} = {:.2}% WER ({new_ms} ms total)", 100.0 * e_new as f64 / w_new as f64);
        println!("NEW en.tzf + HW   : {e_new_hw:3}/{w_new_hw} = {:.2}% WER", 100.0 * e_new_hw as f64 / w_new_hw as f64);

        println!("\n=== PER-CLIP SIDE-BY-SIDE ===");
        for (i, (id, _, dur, wtext)) in val_clips.iter().enumerate() {
            println!("\n[{i:02}] {id} ({dur:.1}s)");
            println!("  REF      : {wtext}");
            if let Some(((_, _, h_s), (_, _, h_sh))) = &stock_res {
                println!("  OLD      : {}", h_s[i]);
                if h_sh[i] != h_s[i] {
                    println!("  OLD+HW   : {}", h_sh[i]);
                }
            }
            if let Some(((_, _, h_p), _)) = &proto_res {
                println!("  PROTO    : {}", h_p[i]);
            }
            println!("  NEW en   : {}", h_new[i]);
            if h_new_hw[i] != h_new[i] {
                println!("  NEW+HW   : {}", h_new_hw[i]);
            }
        }
    }
}
