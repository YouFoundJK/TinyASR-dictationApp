//! Modular, zero-LLM deterministic command engine for voice (`Hey Jarvis`) and `Alt+S` palette.

pub mod catalog;
pub mod exec;
pub mod intent;

use std::path::PathBuf;
use std::time::SystemTime;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_F1, VK_F2, VK_F3,
    VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_LWIN, VK_MENU, VK_SHIFT,
    VK_SPACE, VK_TAB,
};

use crate::config::Config;
use crate::phonetic::words_phonetically_equal;

pub use catalog::{Catalog, FlowContext};
pub use exec::{
    capture_active_explorer_dir, execute_direct_action, execute_native_action,
    inspect_explorer_hwnd, query_explorer_dir_for_window, send_to_flow_launcher,
    spoken_confirmation_for,
};
pub use intent::{detect_direct_action, resolve_action};

pub const DEFAULT_FLOW_HOTKEY: &str = "Alt+S";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherHotkey {
    pub modifiers: Vec<u16>,
    pub key_vk: u16,
}

impl Default for LauncherHotkey {
    fn default() -> Self {
        Self {
            modifiers: vec![VK_MENU],
            key_vk: b'S' as u16,
        }
    }
}

impl LauncherHotkey {
    /// Parses hotkey specs such as `"Alt+S"`, `"Ctrl+Shift+Space"`, `"Win+F9"`, or `"Alt+0x53"`.
    pub fn parse(spec: &str) -> Option<Self> {
        let mut modifiers = Vec::new();
        let mut key_vk = None;

        for raw_part in spec.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                continue;
            }
            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "alt" | "menu" => {
                    if !modifiers.contains(&VK_MENU) {
                        modifiers.push(VK_MENU);
                    }
                }
                "ctrl" | "control" => {
                    if !modifiers.contains(&VK_CONTROL) {
                        modifiers.push(VK_CONTROL);
                    }
                }
                "shift" => {
                    if !modifiers.contains(&VK_SHIFT) {
                        modifiers.push(VK_SHIFT);
                    }
                }
                "win" | "super" | "meta" | "lwin" => {
                    if !modifiers.contains(&VK_LWIN) {
                        modifiers.push(VK_LWIN);
                    }
                }
                _ => {
                    let vk = parse_key_token(part)?;
                    if key_vk.is_some() {
                        return None;
                    }
                    key_vk = Some(vk);
                }
            }
        }

        Some(Self {
            modifiers,
            key_vk: key_vk?,
        })
    }

    pub fn to_win32_register_mods(&self) -> u32 {
        let mut mask = MOD_NOREPEAT;
        for &m in &self.modifiers {
            match m {
                VK_MENU => mask |= MOD_ALT,
                VK_CONTROL => mask |= MOD_CONTROL,
                VK_SHIFT => mask |= MOD_SHIFT,
                VK_LWIN => mask |= MOD_WIN,
                _ => {}
            }
        }
        mask
    }
}

fn parse_key_token(token: &str) -> Option<u16> {
    if let Some(hex) = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X")) {
        let vk = u16::from_str_radix(hex, 16).ok()?;
        return (vk != 0).then_some(vk);
    }

    let upper = token.to_ascii_uppercase();
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b as u16);
        }
        return None;
    }

    match upper.as_str() {
        "SPACE" | "VK_SPACE" => Some(VK_SPACE),
        "TAB" | "VK_TAB" => Some(VK_TAB),
        "F1" => Some(VK_F1),
        "F2" => Some(VK_F2),
        "F3" => Some(VK_F3),
        "F4" => Some(VK_F4),
        "F5" => Some(VK_F5),
        "F6" => Some(VK_F6),
        "F7" => Some(VK_F7),
        "F8" => Some(VK_F8),
        "F9" => Some(VK_F9),
        "F10" => Some(VK_F10),
        "F11" => Some(VK_F11),
        "F12" => Some(VK_F12),
        _ => None,
    }
}

pub fn default_wake_words() -> Vec<String> {
    vec![
        "hey jarvis".to_string(),
        "hey system".to_string(),
        "hey launcher".to_string(),
    ]
}

/// Strictly matches configured wake phrases word-for-word (with exact or phonetic equality)
/// at the start of `raw_text`, allowing punctuation/whitespace between words and after the phrase.
pub fn extract_launcher_query(raw_text: &str, wake_words: &[String]) -> Option<String> {
    let trimmed = raw_text.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '.' | '!' | '?')
    });
    if trimmed.is_empty() {
        return None;
    }

    for wake in wake_words {
        let wake_tokens: Vec<&str> = wake
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '.' | '!' | '?'))
            .filter(|s| !s.is_empty())
            .collect();
        if wake_tokens.is_empty() {
            continue;
        }
        if let Some(rest) = strip_prefix_phrase_phonetic(trimmed, &wake_tokens) {
            let cleaned = rest
                .trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '.' | '!' | '?')
                })
                .trim_end_matches(|c: char| {
                    c.is_whitespace() || matches!(c, '.' | ',' | '!' | '?')
                });
            if cleaned.is_empty() {
                return None;
            }
            return Some(cleaned.to_string());
        }
    }

    None
}

fn strip_prefix_phrase_phonetic<'a>(text: &'a str, tokens: &[&str]) -> Option<&'a str> {
    let mut rest = text;
    for (idx, token) in tokens.iter().enumerate() {
        let sep_idx = rest.find(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '.' | '!' | '?')
        })?;
        let head = &rest[..sep_idx];
        if !words_phonetically_equal(head, token) {
            return None;
        }
        let next = rest[sep_idx..].trim_start_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, ',' | ':' | ';' | '-' | '.' | '!' | '?')
        });
        if idx + 1 == tokens.len() {
            return Some(next);
        }
        rest = next;
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskTier {
    Safe,
    Confirm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectAction {
    VolumeUp(u32),
    VolumeDown(u32),
    VolumeMute,
    MediaPlayPause,
    MediaNext,
    MediaPrev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemPowerOp {
    Lock,
    Sleep,
    Hibernate,
    Shutdown,
    Restart,
    Logoff,
    EmptyRecycleBin,
}

impl SystemPowerOp {
    pub fn display_label(self) -> &'static str {
        match self {
            SystemPowerOp::Lock => "Lock PC",
            SystemPowerOp::Sleep => "Sleep PC",
            SystemPowerOp::Hibernate => "Hibernate PC",
            SystemPowerOp::Shutdown => "Shut down PC",
            SystemPowerOp::Restart => "Restart PC",
            SystemPowerOp::Logoff => "Sign out",
            SystemPowerOp::EmptyRecycleBin => "Empty Recycle Bin",
        }
    }

    pub fn flow_keyword(self) -> &'static str {
        match self {
            SystemPowerOp::Lock => "lock",
            SystemPowerOp::Sleep => "sleep",
            SystemPowerOp::Hibernate => "hibernate",
            SystemPowerOp::Shutdown => "shutdown",
            SystemPowerOp::Restart => "restart",
            SystemPowerOp::Logoff => "logoff",
            SystemPowerOp::EmptyRecycleBin => "empty recycle bin",
        }
    }

    pub fn risk_tier(self) -> RiskTier {
        match self {
            SystemPowerOp::Lock => RiskTier::Safe,
            _ => RiskTier::Confirm,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlarmTime {
    RelativeSecs(u64),
    LocalClock { hour: u16, minute: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlarmSpec {
    pub time: AlarmTime,
    pub is_alarm: bool,
    pub task: String,
    pub summary_time: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeAction {
    DirectMedia(DirectAction),
    StopTts,
    OpenUrl { url: String },
    OpenPath { path: String },
    OpenSsh { host: String },
    SpawnTool {
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    RunShell { cmd: String },
    AlarmSchedule(AlarmSpec),
    AlarmList,
    AlarmCancel { filter: Option<String> },
    OpenClockApp,
    ReadClock,
    CopyMath { expr: String, value: String },
    KillProcess { target: String },
    SystemPower(SystemPowerOp),
    LlmAsk { prompt: String },
    LlmTransformSelection { instruction: String },
    FlowOnly { query: String },
    Unmatched { query: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPlan {
    pub label: String,
    pub tier: RiskTier,
    pub action: NativeAction,
    pub flow_query: String,
    pub rule_matched: bool,
}

pub struct CommandTable {
    cfg_path: PathBuf,
    last_cfg_mtime: Option<SystemTime>,
    pub catalog: Catalog,
    pub flow_ctx: Option<FlowContext>,
}

impl Default for CommandTable {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CommandTable {
    pub fn new(bookmarks_enabled: bool) -> Self {
        let mut table = Self {
            cfg_path: Config::config_path(),
            last_cfg_mtime: None,
            catalog: Catalog::with_builtins(bookmarks_enabled),
            flow_ctx: None,
        };
        table.reload_if_changed(bookmarks_enabled, false);
        table
    }

    pub fn reload_if_changed(&mut self, bookmarks_enabled: bool, need_flow_ctx: bool) {
        let mtime = catalog::file_mtime(&self.cfg_path);
        if mtime != self.last_cfg_mtime {
            self.last_cfg_mtime = mtime;
            if let Ok(contents) = std::fs::read_to_string(&self.cfg_path) {
                let sections = Config::read_sections(&contents);
                self.catalog.apply_sections(&sections);
            } else {
                self.catalog.apply_sections(&crate::config::ConfigSections::default());
            }
        }
        self.catalog.reload_dynamic(bookmarks_enabled);
        if need_flow_ctx {
            self.flow_ctx
                .get_or_insert_with(FlowContext::discover)
                .reload_if_changed();
        }
    }

    pub fn resolve(
        &mut self,
        spoken_cmd: &str,
        bookmarks_enabled: bool,
        need_flow_ctx: bool,
    ) -> Result<ActionPlan, String> {
        self.reload_if_changed(bookmarks_enabled, need_flow_ctx);
        let mut cwd_fn = capture_active_explorer_dir;
        resolve_action(spoken_cmd, &self.catalog, self.flow_ctx.as_ref(), &mut cwd_fn)
    }
}
