use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyNameTextW, MAPVK_VK_TO_VSC, MapVirtualKeyW};

use crate::debug_log::DebugLogLevel;
use crate::win_util::exe_sibling_path;

pub const DEFAULT_HOTKEY_VK: u32 = 0x77; // VK_F8
pub const DEFAULT_LLM_ENDPOINT: &str = "http://127.0.0.1:39090/v1/chat/completions";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TalkMode {
    Hold,
    Toggle,
}

impl TalkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TalkMode::Hold => "hold",
            TalkMode::Toggle => "toggle",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "toggle" | "press" => TalkMode::Toggle,
            _ => TalkMode::Hold,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TalkMode::Hold => "Hold to Talk",
            TalkMode::Toggle => "Press to Toggle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    AutoPaste,
    SendInput,
    Clipboard,
}

impl OutputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputMode::AutoPaste => "autopaste",
            OutputMode::SendInput => "sendinput",
            OutputMode::Clipboard => "clipboard",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sendinput" | "type" | "direct" => OutputMode::SendInput,
            "clipboard" | "copy" => OutputMode::Clipboard,
            _ => OutputMode::AutoPaste,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OutputMode::AutoPaste => "Auto-Paste (Clipboard)",
            OutputMode::SendInput => "Direct Type (SendInput)",
            OutputMode::Clipboard => "Copy to Clipboard Only",
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => OutputMode::SendInput,
            2 => OutputMode::Clipboard,
            _ => OutputMode::AutoPaste,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            OutputMode::AutoPaste => 0,
            OutputMode::SendInput => 1,
            OutputMode::Clipboard => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherBackend {
    Native,
    Flow,
}

impl LauncherBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            LauncherBackend::Native => "native",
            LauncherBackend::Flow => "flow",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "flow" | "flowlauncher" | "flow_launcher" => LauncherBackend::Flow,
            _ => LauncherBackend::Native,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtsMode {
    VoiceOnly,
    Always,
    Off,
}

impl TtsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TtsMode::VoiceOnly => "voice_only",
            TtsMode::Always => "always",
            TtsMode::Off => "off",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" | "on" | "true" => TtsMode::Always,
            "off" | "false" | "none" => TtsMode::Off,
            _ => TtsMode::VoiceOnly,
        }
    }

    pub fn should_speak(self, is_voice: bool) -> bool {
        match self {
            TtsMode::VoiceOnly => is_voice,
            TtsMode::Always => true,
            TtsMode::Off => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPack {
    pub file_name: String,
    pub path: PathBuf,
    pub langs: Vec<String>,
}

pub fn default_enter_phrases() -> Vec<String> {
    ["press enter", "hit enter", "send prompt", "submit now"]
        .into_iter()
        .map(String::from)
        .collect()
}

pub fn default_escape_phrases() -> Vec<String> {
    ["press escape", "hit escape"]
        .into_iter()
        .map(String::from)
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigSections {
    pub sites: String,
    pub apps: String,
    pub folders: String,
    pub commands: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub hotkey_vk: u32,
    pub talk_mode: TalkMode,
    /// `"auto"` (when `tinylid.bin` is present), `"en"`, or any language code found in `models/*.tzf`.
    pub lang_mode: String,
    /// Optional comma-separated list of candidate languages for `"auto"` mode (empty = all discovered).
    pub lid_langs: Vec<String>,
    pub output_mode: OutputMode,
    pub smart_format: bool,
    pub auto_pause_media: bool,
    pub hands_free_idle_sleep_mins: u32,
    pub hands_free_strict_speaker_gate: bool,
    pub debug_log: DebugLogLevel,
    pub show_result_pill: bool,
    pub flow_launcher_enabled: bool,
    pub launcher_backend: LauncherBackend,
    pub flow_launcher_hotkey: String,
    pub palette_hotkey_enabled: bool,
    pub flow_launcher_wake_words: Vec<String>,
    pub earcons_enabled: bool,
    pub bookmarks_enabled: bool,
    pub llm_endpoint: String,
    pub llm_model: String,
    pub tts_mode: TtsMode,
    pub tts_voice: String,
    pub tts_confirm_commands: bool,
    pub enter_phrases: Vec<String>,
    pub escape_phrases: Vec<String>,
    /// Per-BPE-token log-prob bonus for `[hotwords]` ContextGraph biasing (default 1.3; 0 = library default).
    pub hotwords_score: f32,
    /// Opt-in local training data collector: writes 16 kHz WAV clips + `manifest.jsonl` under `training_data\`.
    pub collect_audio: bool,
    pub raw_sites_section: String,
    pub raw_apps_section: String,
    pub raw_folders_section: String,
    pub raw_commands_section: String,
    pub raw_hotwords_section: String,
    pub threads: usize,
}

impl Default for Config {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(4);
        Self {
            hotkey_vk: DEFAULT_HOTKEY_VK,
            talk_mode: TalkMode::Hold,
            lang_mode: "auto".to_string(),
            lid_langs: Vec::new(),
            output_mode: OutputMode::AutoPaste,
            smart_format: true,
            auto_pause_media: true,
            hands_free_idle_sleep_mins: 25,
            hands_free_strict_speaker_gate: false,
            debug_log: DebugLogLevel::Off,
            show_result_pill: true,
            flow_launcher_enabled: true,
            launcher_backend: LauncherBackend::Native,
            flow_launcher_hotkey: crate::launcher::DEFAULT_FLOW_HOTKEY.to_string(),
            palette_hotkey_enabled: true,
            flow_launcher_wake_words: crate::launcher::default_wake_words(),
            earcons_enabled: true,
            bookmarks_enabled: true,
            llm_endpoint: DEFAULT_LLM_ENDPOINT.to_string(),
            llm_model: String::new(),
            tts_mode: TtsMode::VoiceOnly,
            tts_voice: String::new(),
            tts_confirm_commands: false,
            enter_phrases: default_enter_phrases(),
            escape_phrases: default_escape_phrases(),
            hotwords_score: tinyasr::DEFAULT_CONTEXT_SCORE,
            collect_audio: false,
            raw_sites_section: String::new(),
            raw_apps_section: String::new(),
            raw_folders_section: String::new(),
            raw_commands_section: String::new(),
            raw_hotwords_section: String::new(),
            threads,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveSection {
    Top,
    Sites,
    Apps,
    Folders,
    Commands,
    Hotwords,
    Other,
}

impl Config {
    pub fn config_path() -> PathBuf {
        exe_sibling_path("tinyjarvis.cfg")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse_str(&contents)
    }

    pub fn parse_str(contents: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = ActiveSection::Top;
        let mut sites_lines = Vec::new();
        let mut apps_lines = Vec::new();
        let mut folders_lines = Vec::new();
        let mut commands_lines = Vec::new();
        let mut hotwords_lines = Vec::new();

        for raw_line in contents.lines() {
            let line = raw_line.trim();
            if line.starts_with('[') && line.ends_with(']') {
                let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
                section = match name.as_str() {
                    "sites" => ActiveSection::Sites,
                    "apps" => ActiveSection::Apps,
                    "folders" => ActiveSection::Folders,
                    "commands" => ActiveSection::Commands,
                    "hotwords" => ActiveSection::Hotwords,
                    _ => ActiveSection::Other,
                };
                continue;
            }
            if section != ActiveSection::Top {
                if !line.is_empty()
                    && !line.starts_with('#')
                    && let Some((k, v)) = line.split_once('=')
                {
                    let k = k.trim().to_ascii_lowercase();
                    let v = v.trim();
                    if cfg.try_apply_top_level_kv(&k, v) {
                        continue;
                    }
                }
                match section {
                    ActiveSection::Sites => sites_lines.push(raw_line),
                    ActiveSection::Apps => apps_lines.push(raw_line),
                    ActiveSection::Folders => folders_lines.push(raw_line),
                    ActiveSection::Commands => commands_lines.push(raw_line),
                    ActiveSection::Hotwords => hotwords_lines.push(raw_line),
                    ActiveSection::Other | ActiveSection::Top => {}
                }
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim();
                let _ = cfg.try_apply_top_level_kv(&k, v);
            }
        }

        cfg.raw_sites_section = sites_lines.join("\n").trim_end().to_string();
        cfg.raw_apps_section = apps_lines.join("\n").trim_end().to_string();
        cfg.raw_folders_section = folders_lines.join("\n").trim_end().to_string();
        cfg.raw_commands_section = commands_lines.join("\n").trim_end().to_string();
        cfg.raw_hotwords_section = hotwords_lines.join("\n").trim_end().to_string();
        cfg
    }

    /// Applies a known TinyJarvis top-level setting anywhere in `tinyjarvis.cfg`.
    /// Returns `true` only when `k` is a known setting key and `v` parses cleanly for its type,
    /// so user entries like `threads = https://threads.net` inside `[sites]` stay untouched.
    fn try_apply_top_level_kv(&mut self, k: &str, v: &str) -> bool {
        match k {
            "hotkey_vk" => {
                if let Ok(vk) = parse_vk(v)
                    && vk != 0
                {
                    self.hotkey_vk = vk;
                    return true;
                }
                false
            }
            "talk_mode" => match v.to_ascii_lowercase().as_str() {
                "hold" | "toggle" | "press" => {
                    self.talk_mode = TalkMode::from_str(v);
                    true
                }
                _ => false,
            },
            "lang_mode" => {
                let normalized = v.to_ascii_lowercase();
                if !normalized.is_empty() {
                    self.lang_mode = normalized;
                }
                true
            }
            "lid_langs" => {
                self.lid_langs = parse_csv_lower(v);
                true
            }
            "output_mode" => match v.to_ascii_lowercase().as_str() {
                "autopaste" | "sendinput" | "type" | "direct" | "clipboard" | "copy" => {
                    self.output_mode = OutputMode::from_str(v);
                    true
                }
                _ => false,
            },
            "smart_format" => {
                if let Some(b) = parse_bool(v) {
                    self.smart_format = b;
                    return true;
                }
                false
            }
            "auto_pause_media" => {
                if let Some(b) = parse_bool(v) {
                    self.auto_pause_media = b;
                    return true;
                }
                false
            }
            "hands_free_idle_sleep_mins" => {
                if let Ok(m) = v.parse::<u32>() {
                    self.hands_free_idle_sleep_mins = m.min(1440);
                    return true;
                }
                false
            }
            "hands_free_strict_speaker_gate" => {
                if let Some(b) = parse_bool(v) {
                    self.hands_free_strict_speaker_gate = b;
                    return true;
                }
                false
            }
            "debug_log" => {
                if let Some(lvl) = DebugLogLevel::from_str(v) {
                    self.debug_log = lvl;
                    return true;
                }
                false
            }
            "show_result_pill" => {
                if let Some(b) = parse_bool(v) {
                    self.show_result_pill = b;
                    return true;
                }
                false
            }
            "flow_launcher_enabled" | "commands_enabled" => {
                if let Some(b) = parse_bool(v) {
                    self.flow_launcher_enabled = b;
                    return true;
                }
                false
            }
            "launcher_backend" => match v.to_ascii_lowercase().as_str() {
                "native" | "flow" | "flowlauncher" | "flow_launcher" => {
                    self.launcher_backend = LauncherBackend::from_str(v);
                    true
                }
                _ => false,
            },
            "flow_launcher_hotkey" | "command_hotkey" => {
                if !v.is_empty() {
                    self.flow_launcher_hotkey = v.to_string();
                }
                true
            }
            "palette_hotkey_enabled" => {
                if let Some(b) = parse_bool(v) {
                    self.palette_hotkey_enabled = b;
                    return true;
                }
                false
            }
            "flow_launcher_wake_words" | "wake_words" => {
                let words = parse_csv_lower(v);
                if !words.is_empty() {
                    self.flow_launcher_wake_words = words;
                }
                true
            }
            "earcons_enabled" => {
                if let Some(b) = parse_bool(v) {
                    self.earcons_enabled = b;
                    return true;
                }
                false
            }
            "bookmarks_enabled" => {
                if let Some(b) = parse_bool(v) {
                    self.bookmarks_enabled = b;
                    return true;
                }
                false
            }
            "llm_endpoint" => {
                if !v.is_empty() {
                    self.llm_endpoint = v.to_string();
                }
                true
            }
            "llm_model" => {
                self.llm_model = v.to_string();
                true
            }
            "tts_mode" => match v.to_ascii_lowercase().as_str() {
                "voice_only" | "always" | "on" | "true" | "off" | "false" | "none" => {
                    self.tts_mode = TtsMode::from_str(v);
                    true
                }
                _ => false,
            },
            "tts_voice" => {
                self.tts_voice = v.to_string();
                true
            }
            "tts_confirm_commands" => {
                if let Some(b) = parse_bool(v) {
                    self.tts_confirm_commands = b;
                    return true;
                }
                false
            }
            "enter_phrases" => {
                self.enter_phrases = parse_csv_lower(v);
                true
            }
            "escape_phrases" => {
                self.escape_phrases = parse_csv_lower(v);
                true
            }
            "hotwords_score" => {
                if let Ok(score) = v.parse::<f32>()
                    && score.is_finite()
                {
                    self.hotwords_score = score.clamp(0.0, 5.0);
                    return true;
                }
                false
            }
            "collect_audio" => {
                if let Some(b) = parse_bool(v) {
                    self.collect_audio = b;
                    return true;
                }
                false
            }
            "threads" => {
                if let Ok(t) = v.parse::<usize>()
                    && (1..=8).contains(&t)
                {
                    self.threads = t;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Parses active hotword phrases from `[hotwords]` (one phrase per line; `#` lines ignored).
    pub fn hotword_phrases(&self) -> Vec<String> {
        self.raw_hotwords_section
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(String::from)
            .collect()
    }

    pub fn read_sections(contents: &str) -> ConfigSections {
        let cfg = Self::parse_str(contents);
        ConfigSections {
            sites: cfg.raw_sites_section,
            apps: cfg.raw_apps_section,
            folders: cfg.raw_folders_section,
            commands: cfg.raw_commands_section,
        }
    }

    pub fn ensure_config_file(&self) -> Result<PathBuf, String> {
        let path = Self::config_path();
        if !path.exists() {
            self.save()?;
        }
        Ok(path)
    }

    pub fn serialize(&self) -> String {
        let lid_line = if self.lid_langs.is_empty() {
            "# lid_langs=en,hi,ml\n".to_string()
        } else {
            format!("lid_langs={}\n", self.lid_langs.join(","))
        };
        let sites_body = if self.raw_sites_section.trim().is_empty() {
            "# Optional overrides & custom sites (format: name = home_url | search_url_with_{q:url})\n\
             # Built-ins already include: youtube, google, maps, github, reddit, wikipedia, duckduckgo, gmail, calendar, chatgpt, claude\n\
             # docs = https://docs.rs | https://docs.rs/releases/search?query={q:url}"
        } else {
            self.raw_sites_section.as_str()
        };
        let apps_body = if self.raw_apps_section.trim().is_empty() {
            "# Explicit app registry (zero Start Menu auto-scanning; supports %ENV% vars)\n\
             # vscode = code\n\
             # terminal = wt.exe\n\
             # notepad = notepad.exe"
        } else {
            self.raw_apps_section.as_str()
        };
        let folders_body = if self.raw_folders_section.trim().is_empty() {
            "# Explicit folder registry (supports %USERPROFILE% and other env vars)\n\
             downloads = %USERPROFILE%\\Downloads\n\
             desktop = %USERPROFILE%\\Desktop\n\
             documents = %USERPROFILE%\\Documents"
        } else {
            self.raw_folders_section.as_str()
        };
        let commands_body = if self.raw_commands_section.trim().is_empty() {
            "# Custom command overrides (hot-reloads on save — no restart needed)\n\
             # Native action prefixes: url:, cmd:, app:, folder:, confirm:, or legacy Flow `> `\n\
             # youtube {q} = url:https://www.youtube.com/results?search_query={q:url}\n\
             # vscode here = cmd:code \"{cwd}\"\n\
             # terminal here = cmd:wt -d \"{cwd}\""
        } else {
            self.raw_commands_section.as_str()
        };
        let hotwords_body = if self.raw_hotwords_section.trim().is_empty() {
            "# Custom terminology & proper nouns for ContextGraph beam biasing (up to 64 phrases, hot-reloads on save)\n\
             # One phrase per line. Best for rare words, acronyms, names, or 2-3 word terms (>= 2 BPE tokens).\n\
             # TinyASR\n\
             # Parakeet\n\
             # Google Colab"
        } else {
            self.raw_hotwords_section.as_str()
        };

        format!(
            "# TinyJarvis configuration\n\
             hotkey_vk=0x{:02X}\n\
             talk_mode={}\n\
             lang_mode={}\n\
             {lid_line}\
             output_mode={}\n\
             smart_format={}\n\
             auto_pause_media={}\n\
             hands_free_idle_sleep_mins={}\n\
             hands_free_strict_speaker_gate={}\n\
             debug_log={}\n\
             show_result_pill={}\n\
             flow_launcher_enabled={}\n\
             launcher_backend={}\n\
             flow_launcher_hotkey={}\n\
             palette_hotkey_enabled={}\n\
             flow_launcher_wake_words={}\n\
             earcons_enabled={}\n\
             bookmarks_enabled={}\n\
             llm_endpoint={}\n\
             llm_model={}\n\
             tts_mode={}\n\
             tts_voice={}\n\
             tts_confirm_commands={}\n\
             enter_phrases={}\n\
             escape_phrases={}\n\
             hotwords_score={:.2}\n\
             collect_audio={}\n\
             threads={}\n\
             \n\
             [sites]\n\
             {sites_body}\n\
             \n\
             [apps]\n\
             {apps_body}\n\
             \n\
             [folders]\n\
             {folders_body}\n\
             \n\
             [commands]\n\
             {commands_body}\n\
             \n\
             [hotwords]\n\
             {hotwords_body}\n",
            self.hotkey_vk,
            self.talk_mode.as_str(),
            self.lang_mode,
            self.output_mode.as_str(),
            self.smart_format,
            self.auto_pause_media,
            self.hands_free_idle_sleep_mins,
            self.hands_free_strict_speaker_gate,
            self.debug_log.as_str(),
            self.show_result_pill,
            self.flow_launcher_enabled,
            self.launcher_backend.as_str(),
            self.flow_launcher_hotkey,
            self.palette_hotkey_enabled,
            self.flow_launcher_wake_words.join(","),
            self.earcons_enabled,
            self.bookmarks_enabled,
            self.llm_endpoint,
            self.llm_model,
            self.tts_mode.as_str(),
            self.tts_voice,
            self.tts_confirm_commands,
            self.enter_phrases.join(","),
            self.escape_phrases.join(","),
            self.hotwords_score,
            self.collect_audio,
            self.threads,
        )
    }

    /// Saves GUI-editable fields while strictly preserving every hand-edited top-level key
    /// and all `[sites]`, `[apps]`, `[folders]`, and `[commands]` sections on disk.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        let to_save = if let Ok(raw) = fs::read_to_string(&path) {
            let mut merged = Self::parse_str(&raw);
            merged.hotkey_vk = self.hotkey_vk;
            merged.talk_mode = self.talk_mode;
            merged.lang_mode = self.lang_mode.clone();
            merged.output_mode = self.output_mode;
            merged.smart_format = self.smart_format;
            merged.auto_pause_media = self.auto_pause_media;
            merged.debug_log = self.debug_log;
            merged.show_result_pill = self.show_result_pill;
            merged.flow_launcher_enabled = self.flow_launcher_enabled;
            merged.tts_confirm_commands = self.tts_confirm_commands;
            merged
        } else {
            self.clone()
        };

        let text = to_save.serialize();
        let tmp_path = path.with_extension("cfg.tmp");
        fs::write(&tmp_path, text)
            .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("Failed to replace {}: {e}", path.display())
        })
    }
}

fn parse_csv_lower(v: &str) -> Vec<String> {
    v.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_vk(s: &str) -> Result<u32, std::num::ParseIntError> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        s.parse::<u32>()
    }
}

pub fn discover_model_packs(dir: &Path) -> Vec<DiscoveredPack> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut packs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("tzf") {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
            continue;
        };
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let langs: Vec<String> = stem
            .split('-')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !langs.is_empty() {
            packs.push(DiscoveredPack {
                file_name,
                path,
                langs,
            });
        }
    }

    // Sort alphabetically, placing English packs first and preferring dedicated single-language packs
    // (e.g. `en.tzf` before `en-ru-uk.tzf`).
    packs.sort_by(|a, b| {
        let a_en = a.langs.iter().any(|l| l == "en");
        let b_en = b.langs.iter().any(|l| l == "en");
        match (a_en, b_en) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a
                .langs
                .len()
                .cmp(&b.langs.len())
                .then_with(|| a.file_name.cmp(&b.file_name)),
        }
    });
    packs
}

#[cfg(test)]
fn has_required_models(dir: &Path) -> bool {
    dir.join("silero_vad.onnx").is_file() && !discover_model_packs(dir).is_empty()
}

pub fn candidate_models_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            if let Some(dir) = cur {
                candidates.push(dir.join("models"));
                cur = dir.parent();
            } else {
                break;
            }
        }
    }
    candidates.push(PathBuf::from("models"));
    candidates.push(PathBuf::from("../../models"));
    candidates.push(PathBuf::from("../../../models"));
    candidates
}

#[cfg(test)]
pub fn resolve_models_dir() -> Option<PathBuf> {
    candidate_models_dirs()
        .into_iter()
        .find(|p| has_required_models(p))
}

pub fn lang_display_name(code: &str) -> String {
    if code.eq_ignore_ascii_case("auto") {
        return "Auto (detect)".to_string();
    }
    let lower = code.to_ascii_lowercase();
    let name = match lower.as_str() {
        "en" => "English",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "fr" => "French",
        "de" => "German",
        "nl" => "Dutch",
        "ru" => "Russian",
        "uk" => "Ukrainian",
        "be" => "Belarusian",
        "pl" => "Polish",
        "cs" => "Czech",
        "sk" => "Slovak",
        "bg" => "Bulgarian",
        "sr" => "Serbian",
        "hr" => "Croatian",
        "bs" => "Bosnian",
        "sl" => "Slovenian",
        "mk" => "Macedonian",
        "ro" => "Romanian",
        "sq" => "Albanian",
        "el" => "Greek",
        "hu" => "Hungarian",
        "fi" => "Finnish",
        "et" => "Estonian",
        "lt" => "Lithuanian",
        "lv" => "Latvian",
        "sv" => "Swedish",
        "no" => "Norwegian",
        "da" => "Danish",
        "is" => "Icelandic",
        "af" => "Afrikaans",
        "tr" => "Turkish",
        "az" => "Azerbaijani",
        "ar" => "Arabic",
        "he" => "Hebrew",
        "fa" => "Persian",
        "hi" => "Hindi",
        "mr" => "Marathi",
        "ur" => "Urdu",
        "bn" => "Bengali",
        "gu" => "Gujarati",
        "pa" => "Punjabi",
        "si" => "Sinhala",
        "or" => "Odia",
        "as" => "Assamese",
        "ta" => "Tamil",
        "te" => "Telugu",
        "kn" => "Kannada",
        "ml" => "Malayalam",
        "th" => "Thai",
        "lo" => "Lao",
        "vi" => "Vietnamese",
        "id" => "Indonesian",
        "ms" => "Malay",
        "km" => "Khmer",
        "my" => "Burmese",
        "zh" => "Chinese",
        "yue" => "Cantonese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "am" => "Amharic",
        "ka" => "Georgian",
        "hy" => "Armenian",
        "kk" => "Kazakh",
        "ky" => "Kyrgyz",
        "uz" => "Uzbek",
        "tg" => "Tajik",
        "tk" => "Turkmen",
        "tt" => "Tatar",
        "ba" => "Bashkir",
        "mn" => "Mongolian",
        "ku" => "Kurdish",
        _ => return code.to_ascii_uppercase(),
    };
    format!("{name} ({lower})")
}

pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0x5B | 0x5C
    )
}

pub fn vk_to_name(vk: u32) -> String {
    let named = match vk {
        0x08 => Some("Backspace"),
        0x09 => Some("Tab"),
        0x0D => Some("Enter"),
        0x10 => Some("Shift"),
        0x11 => Some("Ctrl"),
        0x12 => Some("Alt"),
        0x13 => Some("Pause"),
        0x14 => Some("Caps Lock"),
        0x1B => Some("Esc"),
        0x20 => Some("Space"),
        0x21 => Some("Page Up"),
        0x22 => Some("Page Down"),
        0x23 => Some("End"),
        0x24 => Some("Home"),
        0x25 => Some("Left"),
        0x26 => Some("Up"),
        0x27 => Some("Right"),
        0x28 => Some("Down"),
        0x2C => Some("Print Screen"),
        0x2D => Some("Insert"),
        0x2E => Some("Delete"),
        0x5B => Some("Left Win"),
        0x5C => Some("Right Win"),
        0x5D => Some("Menu"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        0x7C => Some("F13"),
        0x7D => Some("F14"),
        0x7E => Some("F15"),
        0x7F => Some("F16"),
        0x80 => Some("F17"),
        0x81 => Some("F18"),
        0x82 => Some("F19"),
        0x83 => Some("F20"),
        0x84 => Some("F21"),
        0x85 => Some("F22"),
        0x86 => Some("F23"),
        0x87 => Some("F24"),
        0x90 => Some("Num Lock"),
        0x91 => Some("Scroll Lock"),
        0xA0 => Some("Left Shift"),
        0xA1 => Some("Right Shift"),
        0xA2 => Some("Left Ctrl"),
        0xA3 => Some("Right Ctrl"),
        0xA4 => Some("Left Alt"),
        0xA5 => Some("Right Alt"),
        0xC0 => Some("`"),
        _ => None,
    };

    if let Some(s) = named {
        return s.to_string();
    }

    unsafe {
        let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
        if sc != 0 {
            let mut buf = [0u16; 64];
            let lparam = (sc << 16) as i32;
            let len = GetKeyNameTextW(lparam, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                return String::from_utf16_lossy(&buf[..len as usize]);
            }
        }
    }

    format!("VK 0x{vk:02X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talk_and_output_modes_roundtrip() {
        assert_eq!(TalkMode::from_str(TalkMode::Hold.as_str()), TalkMode::Hold);
        assert_eq!(TalkMode::from_str(TalkMode::Toggle.as_str()), TalkMode::Toggle);
        assert_eq!(TalkMode::from_str("press"), TalkMode::Toggle);
        assert_eq!(TalkMode::from_str("unknown"), TalkMode::Hold);

        for mode in [OutputMode::AutoPaste, OutputMode::SendInput, OutputMode::Clipboard] {
            assert_eq!(OutputMode::from_str(mode.as_str()), mode);
            assert_eq!(OutputMode::from_index(mode.to_index()), mode);
        }
        assert_eq!(LauncherBackend::from_str("flow"), LauncherBackend::Flow);
        assert_eq!(LauncherBackend::from_str("native"), LauncherBackend::Native);
        assert!(TtsMode::VoiceOnly.should_speak(true));
        assert!(!TtsMode::VoiceOnly.should_speak(false));
        assert!(TtsMode::Always.should_speak(false));
        assert!(!TtsMode::Off.should_speak(true));
    }

    #[test]
    fn lang_display_names_format_cleanly() {
        assert_eq!(lang_display_name("auto"), "Auto (detect)");
        assert_eq!(lang_display_name("en"), "English (en)");
        assert_eq!(lang_display_name("de"), "German (de)");
        assert_eq!(lang_display_name("hi"), "Hindi (hi)");
        assert_eq!(lang_display_name("ml"), "Malayalam (ml)");
        assert_eq!(lang_display_name("xx"), "XX");
    }

    #[test]
    fn preserves_all_sections_across_parse_and_serialize() {
        let input = "\
            hotkey_vk=0x77\n\
            launcher_backend=native\n\
            tts_mode=voice_only\n\
            tts_confirm_commands=true\n\
            [sites]\n\
            docs = https://docs.rs | https://docs.rs/releases/search?query={q:url}\n\
            [apps]\n\
            vscode = code\n\
            [folders]\n\
            codes = D:\\Codes\n\
            [commands]\n\
            ssh prod = cmd:wt ssh root@prod.example.com\n";
        let cfg = Config::parse_str(input);
        assert_eq!(cfg.launcher_backend, LauncherBackend::Native);
        assert_eq!(cfg.tts_mode, TtsMode::VoiceOnly);
        assert!(cfg.tts_confirm_commands);
        assert!(cfg.raw_sites_section.contains("docs.rs"));
        assert!(cfg.raw_apps_section.contains("vscode = code"));
        assert!(cfg.raw_folders_section.contains("D:\\Codes"));
        assert!(cfg.raw_commands_section.contains("ssh prod"));
        let serialized = cfg.serialize();
        assert!(serialized.contains("tts_confirm_commands=true\n"));
        assert!(serialized.contains("[sites]"));
        assert!(serialized.contains("[apps]"));
        assert!(serialized.contains("[folders]"));
        assert!(serialized.contains("[commands]"));
        assert!(serialized.contains("vscode = code"));
        assert!(serialized.contains("D:\\Codes"));
    }

    #[test]
    fn example_config_template_parses_cleanly() {
        let template = include_str!("../tinyjarvis.example.cfg");
        let cfg = Config::parse_str(template);
        assert_eq!(cfg.hotkey_vk, DEFAULT_HOTKEY_VK);
        assert_eq!(cfg.talk_mode, TalkMode::Hold);
        assert_eq!(cfg.output_mode, OutputMode::AutoPaste);
        assert!(cfg.smart_format);
        assert!(cfg.auto_pause_media);
        assert_eq!(cfg.hands_free_idle_sleep_mins, 25);
        assert!(!cfg.hands_free_strict_speaker_gate);
        assert_eq!(cfg.debug_log, DebugLogLevel::Off);
        assert!(cfg.show_result_pill);
        assert!(cfg.flow_launcher_enabled);
        assert_eq!(cfg.launcher_backend, LauncherBackend::Native);
        assert_eq!(cfg.flow_launcher_hotkey, "Alt+S");
        assert!(cfg.palette_hotkey_enabled);
        assert!(cfg.earcons_enabled);
        assert!(cfg.bookmarks_enabled);
        assert_eq!(cfg.llm_endpoint, DEFAULT_LLM_ENDPOINT);
        assert_eq!(cfg.tts_mode, TtsMode::VoiceOnly);
        assert!(!cfg.tts_confirm_commands);
        assert_eq!(
            cfg.flow_launcher_wake_words,
            vec!["hey jarvis", "hey system", "hey launcher"]
        );
        assert_eq!(cfg.enter_phrases, default_enter_phrases());
        assert_eq!(cfg.escape_phrases, default_escape_phrases());
        assert!(cfg.raw_folders_section.contains("downloads"));
        assert!(cfg.raw_commands_section.contains("vscode here"));
    }

    #[test]
    fn enter_and_escape_phrases_roundtrip_and_allow_disable() {
        let input = "\
            enter_phrases=press enter, send it , GO AHEAD\n\
            escape_phrases=cancel that\n";
        let cfg = Config::parse_str(input);
        assert_eq!(cfg.enter_phrases, vec!["press enter", "send it", "go ahead"]);
        assert_eq!(cfg.escape_phrases, vec!["cancel that"]);
        let serialized = cfg.serialize();
        assert!(serialized.contains("enter_phrases=press enter,send it,go ahead\n"));
        assert!(serialized.contains("escape_phrases=cancel that\n"));

        let disabled = Config::parse_str("enter_phrases=\nescape_phrases=\n");
        assert!(disabled.enter_phrases.is_empty());
        assert!(disabled.escape_phrases.is_empty());
    }

    #[test]
    fn parse_vk_supports_hex_and_decimal() {
        assert_eq!(parse_vk("0x77").unwrap(), 0x77);
        assert_eq!(parse_vk("0X78").unwrap(), 0x78);
        assert_eq!(parse_vk("119").unwrap(), 119);
    }

    #[test]
    fn default_lang_mode_is_auto() {
        let cfg = Config::default();
        assert_eq!(cfg.lang_mode, "auto");
        assert_eq!(cfg.launcher_backend, LauncherBackend::Native);
        assert_eq!(cfg.tts_mode, TtsMode::VoiceOnly);
        assert!(cfg.auto_pause_media);
        assert_eq!(cfg.hands_free_idle_sleep_mins, 25);
        assert!(!cfg.hands_free_strict_speaker_gate);
        assert_eq!(cfg.debug_log, DebugLogLevel::Off);
        assert!(!cfg.collect_audio);
        assert!((cfg.hotwords_score - tinyasr::DEFAULT_CONTEXT_SCORE).abs() < 1e-6);
    }

    #[test]
    fn hotwords_and_collect_audio_roundtrip() {
        let input = "\
            hotwords_score=1.85\n\
            collect_audio=true\n\
            [hotwords]\n\
            # comment line\n\
            TinyASR\n\
            \n\
            Parakeet\n\
            Google Colab\n\
            C#\n";
        let cfg = Config::parse_str(input);
        assert!((cfg.hotwords_score - 1.85).abs() < 1e-5);
        assert!(cfg.collect_audio);
        assert_eq!(
            cfg.hotword_phrases(),
            vec!["TinyASR", "Parakeet", "Google Colab", "C#"]
        );
        let serialized = cfg.serialize();
        assert!(serialized.contains("hotwords_score=1.85\n"));
        assert!(serialized.contains("collect_audio=true\n"));
        assert!(serialized.contains("[hotwords]\n"));
        assert!(serialized.contains("Google Colab"));
        assert!(serialized.contains("C#"));
    }

    #[test]
    fn top_level_settings_work_anywhere_in_cfg_without_section_leaks() {
        let input = "\
            threads=4\n\
            collect_audio=true\n\
            [sites]\n\
            threads = https://threads.net\n\
            [commands]\n\
            open code here = cmd:rscode \"{cwd}\"\n\
            hotwords_score=1.8\n\
            collect_audio=false\n\
            [hotwords]\n\
            TinyASR\n\
            earcons_enabled=false\n\
            Parakeet\n";
        let cfg = Config::parse_str(input);
        assert_eq!(cfg.threads, 4, "site named threads must not overwrite cfg.threads");
        assert!(cfg.raw_sites_section.contains("https://threads.net"));
        assert!((cfg.hotwords_score - 1.8).abs() < 1e-5);
        assert!(!cfg.collect_audio, "later collect_audio=false must win");
        assert!(!cfg.earcons_enabled);
        assert!(cfg.raw_commands_section.contains("open code here"));
        assert!(!cfg.raw_commands_section.contains("hotwords_score"));
        assert!(!cfg.raw_commands_section.contains("collect_audio"));
        assert_eq!(cfg.hotword_phrases(), vec!["TinyASR", "Parakeet"]);
    }

    #[test]
    fn discover_model_packs_prefers_single_lang_en_pack() {
        let dir = std::env::temp_dir().join(format!(
            "tinyjarvis_packs_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("en-ru-uk.tzf"), b"").unwrap();
        fs::write(dir.join("en.tzf"), b"").unwrap();
        fs::write(dir.join("hi-mr-ur.tzf"), b"").unwrap();
        let packs = discover_model_packs(&dir);
        let names: Vec<&str> = packs.iter().map(|p| p.file_name.as_str()).collect();
        assert_eq!(names, vec!["en.tzf", "en-ru-uk.tzf", "hi-mr-ur.tzf"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
