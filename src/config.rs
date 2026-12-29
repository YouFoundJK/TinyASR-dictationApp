use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyNameTextW, MAPVK_VK_TO_VSC, MapVirtualKeyW};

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
pub enum LangMode {
    Auto,
    En,
    Hi,
    Ml,
}

impl LangMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LangMode::Auto => "auto",
            LangMode::En => "en",
            LangMode::Hi => "hi",
            LangMode::Ml => "ml",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "english" => LangMode::En,
            "hi" | "hindi" => LangMode::Hi,
            "ml" | "malayalam" => LangMode::Ml,
            _ => LangMode::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LangMode::Auto => "Auto (EN / HI / ML)",
            LangMode::En => "English",
            LangMode::Hi => "Hindi",
            LangMode::Ml => "Malayalam",
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => LangMode::En,
            2 => LangMode::Hi,
            3 => LangMode::Ml,
            _ => LangMode::Auto,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            LangMode::Auto => 0,
            LangMode::En => 1,
            LangMode::Hi => 2,
            LangMode::Ml => 3,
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
pub struct Config {
    pub hotkey_vk: u32,
    pub talk_mode: TalkMode,
    pub lang_mode: LangMode,
    pub output_mode: OutputMode,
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
            lang_mode: LangMode::Auto,
            output_mode: OutputMode::AutoPaste,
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
        let mut cfg = Self::default();
        for line in contents.lines() {
            let line = line.trim();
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
                    "lang_mode" => cfg.lang_mode = LangMode::from_str(v),
                    "output_mode" => cfg.output_mode = OutputMode::from_str(v),
                    "threads" => {
                        if let Ok(t) = v.parse::<usize>() {
                            cfg.threads = t.clamp(1, 8);
                        }
                    }
                    _ => {}
                }
            }
        }
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        let text = format!(
            "# TinyASR Dictate configuration\n\
             hotkey_vk=0x{:02X}\n\
             talk_mode={}\n\
             lang_mode={}\n\
             output_mode={}\n\
             threads={}\n",
            self.hotkey_vk,
            self.talk_mode.as_str(),
            self.lang_mode.as_str(),
            self.output_mode.as_str(),
            self.threads,
        );
        fs::write(&path, text).map_err(|e| format!("Failed to save {}: {e}", path.display()))
    }
}

fn parse_vk(s: &str) -> Result<u32, std::num::ParseIntError> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        s.parse::<u32>()
    }
}

fn has_required_models(dir: &Path) -> bool {
    dir.join("en-ru-uk.tzf").is_file()
        && dir.join("hi-mr-ur.tzf").is_file()
        && dir.join("ta-te-kn-ml.tzf").is_file()
        && dir.join("silero_vad.onnx").is_file()
        && dir.join("tinylid.bin").is_file()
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
