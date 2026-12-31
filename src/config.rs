use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyNameTextW, MAPVK_VK_TO_VSC, MapVirtualKeyW};

use crate::debug_log::DebugLogLevel;

pub const DEFAULT_HOTKEY_VK: u32 = 0x77; // VK_F8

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

#[derive(Clone, Debug)]
pub struct Config {
    pub hotkey_vk: u32,
    pub talk_mode: TalkMode,
    /// `"en"` by default, `"auto"` (when `tinylid.bin` is present), or any language code found in `models/*.tzf`.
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
    pub flow_launcher_hotkey: String,
    pub flow_launcher_wake_words: Vec<String>,
    pub enter_phrases: Vec<String>,
    pub escape_phrases: Vec<String>,
    pub raw_commands_section: String,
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
            flow_launcher_hotkey: crate::launcher::DEFAULT_FLOW_HOTKEY.to_string(),
            flow_launcher_wake_words: crate::launcher::default_wake_words(),
            enter_phrases: default_enter_phrases(),
            escape_phrases: default_escape_phrases(),
            raw_commands_section: String::new(),
            threads,
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            return dir.join("tinyasr-dictate.cfg");
        }
        PathBuf::from("tinyasr-dictate.cfg")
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
        let mut in_commands = false;
        let mut commands_lines = Vec::new();
        for raw_line in contents.lines() {
            let line = raw_line.trim();
            if line.eq_ignore_ascii_case("[commands]") {
                in_commands = true;
                continue;
            }
            if in_commands {
                commands_lines.push(raw_line);
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim();
                match k.as_str() {
                    "hotkey_vk" => {
                        if let Ok(vk) = parse_vk(v)
                            && vk != 0
                        {
                            cfg.hotkey_vk = vk;
                        }
                    }
                    "talk_mode" => cfg.talk_mode = TalkMode::from_str(v),
                    "lang_mode" => {
                        let normalized = v.to_ascii_lowercase();
                        if !normalized.is_empty() {
                            cfg.lang_mode = normalized;
                        }
                    }
                    "lid_langs" => {
                        cfg.lid_langs = v
                            .split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "output_mode" => cfg.output_mode = OutputMode::from_str(v),
                    "smart_format" => {
                        if let Some(b) = parse_bool(v) {
                            cfg.smart_format = b;
                        }
                    }
                    "auto_pause_media" => {
                        if let Some(b) = parse_bool(v) {
                            cfg.auto_pause_media = b;
                        }
                    }
                    "hands_free_idle_sleep_mins" => {
                        if let Ok(m) = v.parse::<u32>() {
                            cfg.hands_free_idle_sleep_mins = m.min(1440);
                        }
                    }
                    "hands_free_strict_speaker_gate" => {
                        if let Some(b) = parse_bool(v) {
                            cfg.hands_free_strict_speaker_gate = b;
                        }
                    }
                    "debug_log" => {
                        if let Some(lvl) = DebugLogLevel::from_str(v) {
                            cfg.debug_log = lvl;
                        }
                    }
                    "show_result_pill" => {
                        if let Some(b) = parse_bool(v) {
                            cfg.show_result_pill = b;
                        }
                    }
                    "flow_launcher_enabled" => {
                        if let Some(b) = parse_bool(v) {
                            cfg.flow_launcher_enabled = b;
                        }
                    }
                    "flow_launcher_hotkey" => {
                        if !v.is_empty() {
                            cfg.flow_launcher_hotkey = v.to_string();
                        }
                    }
                    "flow_launcher_wake_words" => {
                        let words: Vec<String> = v
                            .split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !words.is_empty() {
                            cfg.flow_launcher_wake_words = words;
                        }
                    }
                    "enter_phrases" => {
                        cfg.enter_phrases = v
                            .split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "escape_phrases" => {
                        cfg.escape_phrases = v
                            .split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "threads" => {
                        if let Ok(t) = v.parse::<usize>() {
                            cfg.threads = t.clamp(1, 8);
                        }
                    }
                    _ => {}
                }
            }
        }
        if in_commands {
            cfg.raw_commands_section = commands_lines.join("\n").trim_end().to_string();
        }
        cfg
    }

    pub fn read_commands_section(contents: &str) -> String {
        let mut in_commands = false;
        let mut lines = Vec::new();
        for raw_line in contents.lines() {
            if raw_line.trim().eq_ignore_ascii_case("[commands]") {
                in_commands = true;
                continue;
            }
            if in_commands {
                lines.push(raw_line);
            }
        }
        lines.join("\n")
    }

    pub fn ensure_config_file(&self) -> Result<PathBuf, String> {
        let path = Self::config_path();
        if !path.exists() {
            self.save()?;
        }
        Ok(path)
    }

    pub fn serialize(&self, existing_commands_section: Option<&str>) -> String {
        let lid_line = if self.lid_langs.is_empty() {
            "# lid_langs=en,hi,ml\n".to_string()
        } else {
            format!("lid_langs={}\n", self.lid_langs.join(","))
        };
        let commands_body = existing_commands_section
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!self.raw_commands_section.trim().is_empty())
                    .then_some(self.raw_commands_section.as_str())
            })
            .unwrap_or(
                "# Custom Flow Launcher command overrides (spoken phrase = Flow Launcher query)\n\
                 # Changes in this section hot-reload immediately on save — no restart needed.\n\
                 # Exact alias examples:\n\
                 # ssh prod = > ssh root@prod.example.com\n\
                 # open notes = obsidian\n\
                 # Parameterized {arg} examples:\n\
                 # google {q} = g {q}\n\
                 # youtube {q} = yt {q}\n\
                 # Active File Explorer {cwd} examples:\n\
                 # vscode here = > code \"{cwd}\"\n\
                 # terminal here = > wt -d \"{cwd}\"\n\
                 # git status here = > wt -d \"{cwd}\" cmd /k git status",
            );
        format!(
            "# TinyASR Dictate configuration\n\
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
             flow_launcher_hotkey={}\n\
             flow_launcher_wake_words={}\n\
             enter_phrases={}\n\
             escape_phrases={}\n\
             threads={}\n\
             \n\
             [commands]\n\
             {commands_body}\n",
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
            self.flow_launcher_hotkey,
            self.flow_launcher_wake_words.join(","),
            self.enter_phrases.join(","),
            self.escape_phrases.join(","),
            self.threads,
        )
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        let disk_text = fs::read_to_string(&path).ok();
        let disk_commands = disk_text.as_deref().map(Self::read_commands_section);
        // Preserve hand-edited enter_phrases / escape_phrases on disk since the GUI has no fields for them.
        let mut to_save = self.clone();
        if let Some(raw) = disk_text.as_deref() {
            let mut has_enter = false;
            let mut has_escape = false;
            for line in raw.lines() {
                let t = line.trim();
                if t.eq_ignore_ascii_case("[commands]") {
                    break;
                }
                if let Some((k, _)) = t.split_once('=') {
                    let k = k.trim();
                    if k == "enter_phrases" {
                        has_enter = true;
                    } else if k == "escape_phrases" {
                        has_escape = true;
                    }
                }
            }
            if has_enter || has_escape {
                let disk_cfg = Self::parse_str(raw);
                if has_enter {
                    to_save.enter_phrases = disk_cfg.enter_phrases;
                }
                if has_escape {
                    to_save.escape_phrases = disk_cfg.escape_phrases;
                }
            }
        }
        let text = to_save.serialize(disk_commands.as_deref());
        let tmp_path = path.with_extension("cfg.tmp");
        fs::write(&tmp_path, text)
            .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("Failed to replace {}: {e}", path.display())
        })
    }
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

    // Sort alphabetically, placing English packs (`en` or `en-*`) first.
    packs.sort_by(|a, b| {
        let a_en = a.langs.iter().any(|l| l == "en");
        let b_en = b.langs.iter().any(|l| l == "en");
        match (a_en, b_en) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.file_name.cmp(&b.file_name),
        }
    });
    packs
}

fn has_required_models(dir: &Path) -> bool {
    dir.join("silero_vad.onnx").is_file() && !discover_model_packs(dir).is_empty()
}

pub fn resolve_models_dir() -> Option<PathBuf> {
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

    candidates.into_iter().find(|p| has_required_models(p))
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
    fn preserves_commands_section_across_parse_and_serialize() {
        let input = "\
            hotkey_vk=0x77\n\
            flow_launcher_enabled=true\n\
            flow_launcher_wake_words=hey system,hey launcher\n\
            \n\
            [commands]\n\
            ssh prod = > ssh root@prod.example.com\n\
            open notes = obsidian\n";
        let cfg = Config::parse_str(input);
        assert_eq!(cfg.flow_launcher_wake_words, vec!["hey system", "hey launcher"]);
        assert!(cfg.raw_commands_section.contains("ssh prod = > ssh root@prod.example.com"));
        let serialized = cfg.serialize(None);
        assert!(serialized.contains("[commands]"));
        assert!(serialized.contains("ssh prod = > ssh root@prod.example.com"));
        assert!(serialized.contains("open notes = obsidian"));
    }

    #[test]
    fn example_config_template_parses_cleanly() {
        let template = include_str!("../tinyasr-dictate.example.cfg");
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
        assert_eq!(cfg.flow_launcher_hotkey, "Alt+S");
        assert_eq!(cfg.flow_launcher_wake_words, vec!["hey system", "hey launcher"]);
        assert_eq!(cfg.enter_phrases, default_enter_phrases());
        assert_eq!(cfg.escape_phrases, default_escape_phrases());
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
        let serialized = cfg.serialize(None);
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
        assert!(cfg.auto_pause_media);
        assert_eq!(cfg.hands_free_idle_sleep_mins, 25);
        assert!(!cfg.hands_free_strict_speaker_gate);
        assert_eq!(cfg.debug_log, DebugLogLevel::Off);
    }
}
