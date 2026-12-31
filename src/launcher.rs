use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11,
    VK_F12, VK_LWIN, VK_MENU, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use crate::config::{Config, OutputMode};
use crate::output;
use crate::phonetic::{DEFAULT_ENTITY_THRESHOLD, best_fuzzy_match, words_phonetically_equal};

pub const DEFAULT_FLOW_HOTKEY: &str = "Alt+S";
const FLOW_POLL_INTERVAL: Duration = Duration::from_millis(20);
const FLOW_POLL_TIMEOUT: Duration = Duration::from_millis(500);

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
    vec!["hey system".to_string(), "hey launcher".to_string()]
}

/// Strictly matches configured wake phrases word-for-word (with exact or phonetic equality)
/// at the start of `raw_text`, allowing punctuation/whitespace between words and after the phrase.
/// Bare `"System, ..."` will NOT match when the configured wake phrase is `"hey system"`.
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

fn strip_prefix_phrase<'a>(text: &'a str, tokens: &[&str]) -> Option<&'a str> {
    let mut rest = text;
    for (idx, token) in tokens.iter().enumerate() {
        let next = strip_prefix_word(rest, token)?;
        if idx + 1 == tokens.len() {
            return Some(next);
        }
        rest = next;
    }
    None
}

fn strip_prefix_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    if word.is_empty() {
        return None;
    }
    let word_chars = word.chars().count();
    let mut chars = text.char_indices();
    let mut matched_end = 0usize;
    let mut word_iter = word.chars();

    for _ in 0..word_chars {
        let (_, tc) = chars.next()?;
        let wc = word_iter.next()?;
        if !tc.eq_ignore_ascii_case(&wc) {
            return None;
        }
        matched_end += tc.len_utf8();
    }

    let rest = &text[matched_end..];
    match rest.chars().next() {
        Some(c) if c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '.' | '!' | '?') => {
            Some(rest.trim_start_matches(|ch: char| {
                ch.is_whitespace() || matches!(ch, ',' | ':' | ';' | '-' | '.' | '!' | '?')
            }))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser for Flow Launcher Settings.json files
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(HashMap<String, JsonVal>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    fn as_obj(&self) -> Option<&HashMap<String, JsonVal>> {
        match self {
            JsonVal::Obj(o) => Some(o),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonVal> {
        self.as_obj()?.get(key)
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Option<JsonVal> {
        let mut p = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let v = p.parse_value()?;
        Some(v)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_string().map(JsonVal::Str),
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b't' => self.consume_lit(b"true", JsonVal::Bool(true)),
            b'f' => self.consume_lit(b"false", JsonVal::Bool(false)),
            b'n' => self.consume_lit(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    fn consume_lit(&mut self, lit: &[u8], val: JsonVal) -> Option<JsonVal> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Some(val)
        } else {
            None
        }
    }

    fn parse_number(&mut self) -> Option<JsonVal> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let n = s.parse::<f64>().ok()?;
        Some(JsonVal::Num(n))
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' {
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                            .ok()?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                let start = self.pos - 1;
                let rest = std::str::from_utf8(&self.bytes[start..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        None
    }

    fn parse_array(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Some(JsonVal::Arr(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Some(JsonVal::Obj(map));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(JsonVal::Obj(map));
                }
                _ => return None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic Context Discovery (cached by file mtime, zero hardcoding)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickAccessLink {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct FlowContext {
    pub shell_kw: String,
    pub remind_kw: String,
    pub kill_kw: Option<String>,
    pub settings_kw: Option<String>,
    pub sys_kw: Option<String>,
    pub quick_access: Vec<QuickAccessLink>,
    pub ssh_hosts: Vec<String>,
    pub known_folders: Vec<(String, String)>,
    settings_path: Option<PathBuf>,
    settings_mtime: Option<SystemTime>,
    explorer_path: Option<PathBuf>,
    explorer_mtime: Option<SystemTime>,
    ssh_path: Option<PathBuf>,
    ssh_mtime: Option<SystemTime>,
}

impl Default for FlowContext {
    fn default() -> Self {
        Self {
            shell_kw: ">".to_string(),
            remind_kw: "remind".to_string(),
            kill_kw: None,
            settings_kw: None,
            sys_kw: None,
            quick_access: Vec::new(),
            ssh_hosts: Vec::new(),
            known_folders: discover_known_folders(),
            settings_path: None,
            settings_mtime: None,
            explorer_path: None,
            explorer_mtime: None,
            ssh_path: None,
            ssh_mtime: None,
        }
    }
}

impl FlowContext {
    pub fn discover() -> Self {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let userprofile = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let mut ctx = Self {
            settings_path: appdata
                .as_ref()
                .map(|d| d.join("FlowLauncher\\Settings\\Settings.json")),
            explorer_path: appdata.as_ref().map(|d| {
                d.join("FlowLauncher\\Settings\\Plugins\\Flow.Launcher.Plugin.Explorer\\Settings.json")
            }),
            ssh_path: userprofile.as_ref().map(|d| d.join(".ssh\\config")),
            ..Self::default()
        };
        ctx.reload_if_changed();
        ctx
    }

    pub fn reload_if_changed(&mut self) {
        if let Some(path) = self.settings_path.clone() {
            let mtime = file_mtime(&path);
            if mtime != self.settings_mtime {
                self.settings_mtime = mtime;
                if let Ok(text) = fs::read_to_string(&path) {
                    self.apply_flow_settings_json(&text);
                }
            }
        }
        if let Some(path) = self.explorer_path.clone() {
            let mtime = file_mtime(&path);
            if mtime != self.explorer_mtime {
                self.explorer_mtime = mtime;
                if let Ok(text) = fs::read_to_string(&path) {
                    self.quick_access = parse_explorer_quick_access_json(&text);
                } else {
                    self.quick_access.clear();
                }
            }
        }
        if let Some(path) = self.ssh_path.clone() {
            let mtime = file_mtime(&path);
            if mtime != self.ssh_mtime {
                self.ssh_mtime = mtime;
                if let Ok(text) = fs::read_to_string(&path) {
                    self.ssh_hosts = parse_ssh_config_hosts(&text);
                } else {
                    self.ssh_hosts.clear();
                }
            }
        }
    }

    fn apply_flow_settings_json(&mut self, text: &str) {
        let Some(root) = JsonParser::parse(text) else {
            return;
        };
        let Some(plugins) = root
            .get("PluginSettings")
            .and_then(|ps| ps.get("Plugins"))
            .and_then(|p| p.as_obj())
        else {
            return;
        };

        self.kill_kw = None;
        self.settings_kw = None;
        self.sys_kw = None;

        for plugin in plugins.values() {
            if plugin.get("Disabled").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            let Some(name) = plugin.get("Name").and_then(|v| v.as_str()) else {
                continue;
            };
            let first_kw = plugin
                .get("ActionKeywords")
                .and_then(|v| v.as_arr())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let Some(kw) = first_kw else {
                continue;
            };
            match name {
                "Shell" => self.shell_kw = kw.to_string(),
                "Remind Me" => self.remind_kw = kw.to_string(),
                "Process Killer" => self.kill_kw = Some(kw.to_string()),
                "Windows Settings" => self.settings_kw = Some(kw.to_string()),
                "System Commands" if kw != "*" => self.sys_kw = Some(kw.to_string()),
                _ => {}
            }
        }
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn parse_explorer_quick_access_json(text: &str) -> Vec<QuickAccessLink> {
    let Some(root) = JsonParser::parse(text) else {
        return Vec::new();
    };
    let Some(arr) = root.get("QuickAccessLinks").and_then(|v| v.as_arr()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let name = item.get("Name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let path = item.get("Path").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !name.is_empty() && !path.is_empty() {
            out.push(QuickAccessLink {
                name: name.to_string(),
                path: path.to_string(),
            });
        }
    }
    out
}

pub fn parse_ssh_config_hosts(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.len() < 5 {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(keyword) = parts.next() else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        for alias in parts {
            if alias.contains('*') || alias.contains('?') || alias.starts_with('!') {
                continue;
            }
            if !hosts.iter().any(|h: &String| h.eq_ignore_ascii_case(alias)) {
                hosts.push(alias.to_string());
            }
        }
    }
    hosts
}

fn discover_known_folders() -> Vec<(String, String)> {
    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return Vec::new();
    };
    let names = [
        ("downloads", "Downloads"),
        ("desktop", "Desktop"),
        ("documents", "Documents"),
        ("pictures", "Pictures"),
        ("music", "Music"),
        ("videos", "Videos"),
    ];
    names
        .into_iter()
        .map(|(k, folder)| (k.to_string(), profile.join(folder).to_string_lossy().into_owned()))
        .collect()
}

// ---------------------------------------------------------------------------
// Natural-Language Remind Me Rewriter
// ---------------------------------------------------------------------------

fn normalize_spoken_time_text(input: &str) -> String {
    let mut s = input
        .trim()
        .to_ascii_lowercase()
        .replace("p.m.", "pm")
        .replace("a.m.", "am")
        .replace("p. m.", "pm")
        .replace("a. m.", "am")
        .replace("o'clock", "");

    // Fix clock punctuation like "6.30 am" -> "6:30 am"
    let bytes: Vec<char> = s.chars().collect();
    let mut fixed = String::with_capacity(s.len());
    for i in 0..bytes.len() {
        let c = bytes[i];
        if c == '.'
            && i > 0
            && i + 2 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
        {
            fixed.push(':');
        } else {
            fixed.push(c);
        }
    }
    s = fixed;

    for (from, to) in [
        ("half an hour", "30 minutes"),
        ("half hour", "30 minutes"),
        ("a quarter hour", "15 minutes"),
        ("quarter of an hour", "15 minutes"),
        ("forty five", "45"),
        ("forty-five", "45"),
        ("thirty five", "35"),
        ("twenty five", "25"),
        ("an hour", "1 hour"),
        ("a minute", "1 minute"),
        ("a second", "1 second"),
        ("a day", "1 day"),
    ] {
        s = s.replace(from, to);
    }

    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out = Vec::with_capacity(words.len());
    for (idx, &w) in words.iter().enumerate() {
        let next = words.get(idx + 1).copied().unwrap_or("");
        let num = match w {
            "one" => Some("1"),
            "two" => Some("2"),
            "three" => Some("3"),
            "four" => Some("4"),
            "five" => Some("5"),
            "six" => Some("6"),
            "seven" => Some("7"),
            "eight" => Some("8"),
            "nine" => Some("9"),
            "ten" => Some("10"),
            "eleven" => Some("11"),
            "twelve" => Some("12"),
            "thirteen" => Some("13"),
            "fourteen" => Some("14"),
            "fifteen" => Some("15"),
            "sixteen" => Some("16"),
            "seventeen" => Some("17"),
            "eighteen" => Some("18"),
            "nineteen" => Some("19"),
            "twenty" => Some("20"),
            "thirty" => Some("30"),
            "forty" => Some("40"),
            "fifty" => Some("50"),
            "sixty" => Some("60"),
            _ => None,
        };
        if let Some(n) = num {
            out.push(n.to_string());
        } else if matches!(w, "a" | "an")
            && matches!(
                next,
                "second" | "seconds" | "minute" | "minutes" | "hour" | "hours" | "day" | "days"
            )
        {
            out.push("1".to_string());
        } else {
            out.push(w.to_string());
        }
    }
    out.join(" ")
}

// ---------------------------------------------------------------------------
// Tier 2 Natural-Language Intent + Slot Extraction for Remind Me
// ---------------------------------------------------------------------------

fn parse_unit_to_seconds(unit: &str) -> Option<u64> {
    match unit {
        "second" | "seconds" | "sec" | "secs" => Some(1),
        "minute" | "minutes" | "min" | "mins" => Some(60),
        "hour" | "hours" | "hr" | "hrs" => Some(3600),
        "day" | "days" => Some(86_400),
        "week" | "weeks" => Some(604_800),
        _ => None,
    }
}

fn is_time_unit(word: &str) -> bool {
    parse_unit_to_seconds(word).is_some()
}

fn is_remind_intent_word(word: &str) -> bool {
    matches!(
        word,
        "remind" | "reminder" | "reminders" | "alarm" | "alarms" | "timer" | "timers"
    )
}

fn default_noun_for_intent(words: &[&str]) -> &'static str {
    for &w in words {
        if matches!(w, "alarm" | "alarms") {
            return "alarm";
        }
        if matches!(w, "timer" | "timers") {
            return "timer";
        }
    }
    "reminder"
}

fn is_clock_token_standalone(tok: &str) -> bool {
    if let Some(base) = tok.strip_suffix("am").or_else(|| tok.strip_suffix("pm")) {
        return !base.is_empty() && base.chars().all(|c| c.is_ascii_digit() || c == ':');
    }
    if let Some((h, m)) = tok.split_once(':') {
        return !h.is_empty()
            && m.len() == 2
            && h.chars().all(|c| c.is_ascii_digit())
            && m.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// Scans the normalized token list from left to right for the first relative or clock time span.
/// Returns `(start_idx, end_idx_exclusive, formatted_time)`.
fn find_time_span(words: &[&str]) -> Option<(usize, usize, String)> {
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let lead_prep = matches!(w, "in" | "after" | "for" | "at" | "by");
        let n_idx = if lead_prep { i + 1 } else { i };
        if n_idx >= words.len() {
            break;
        }

        // 1. Relative time: [in|after|for] <N> <unit> [and <M> <unit2>] [from now]
        if matches!(w, "in" | "after" | "for") || !lead_prep {
            let num_tok = words[n_idx];
            if num_tok.chars().all(|c| c.is_ascii_digit())
                && n_idx + 1 < words.len()
                && is_time_unit(words[n_idx + 1])
                && let Ok(n1) = num_tok.parse::<u64>()
            {
                let unit1 = words[n_idx + 1];
                let mut end = n_idx + 2;
                let mut formatted = format!("in {n1} {unit1}");

                // Compound duration: e.g. "1 hour and 30 minutes" -> "in 90 minutes"
                if end + 2 < words.len()
                    && words[end] == "and"
                    && words[end + 1].chars().all(|c| c.is_ascii_digit())
                    && is_time_unit(words[end + 2])
                    && let (Some(u1), Some(u2), Ok(n2)) = (
                        parse_unit_to_seconds(unit1),
                        parse_unit_to_seconds(words[end + 2]),
                        words[end + 1].parse::<u64>(),
                    )
                {
                    let total_secs = n1 * u1 + n2 * u2;
                    if total_secs % 3600 == 0 {
                        let hrs = total_secs / 3600;
                        formatted = format!(
                            "in {hrs} {}",
                            if hrs == 1 { "hour" } else { "hours" }
                        );
                    } else if total_secs % 60 == 0 {
                        let mins = total_secs / 60;
                        formatted = format!(
                            "in {mins} {}",
                            if mins == 1 { "minute" } else { "minutes" }
                        );
                    } else {
                        formatted = format!("in {total_secs} seconds");
                    }
                    end += 3;
                }

                // Trailing "from now"
                if end + 1 < words.len() && words[end] == "from" && words[end + 1] == "now" {
                    end += 2;
                }

                let start = if matches!(w, "in" | "after" | "for") {
                    i
                } else {
                    n_idx
                };
                return Some((start, end, formatted));
            }
        }

        // 2. Clock time: [at|for|by] <H>[:MM] (am|pm)
        if matches!(w, "at" | "for" | "by") || !lead_prep {
            let t_tok = words[n_idx];
            let has_digit = t_tok.chars().any(|c| c.is_ascii_digit());
            if has_digit
                && n_idx + 1 < words.len()
                && matches!(words[n_idx + 1], "am" | "pm")
                && t_tok.chars().all(|c| c.is_ascii_digit() || c == ':')
            {
                let start = if matches!(w, "at" | "for" | "by") {
                    i
                } else {
                    n_idx
                };
                return Some((start, n_idx + 2, format!("{t_tok} {}", words[n_idx + 1])));
            }
            if is_clock_token_standalone(t_tok) {
                let start = if matches!(w, "at" | "for" | "by") {
                    i
                } else {
                    n_idx
                };
                return Some((start, n_idx + 1, t_tok.to_string()));
            }
        }

        i += 1;
    }
    None
}

fn strip_scaffolding_and_extract_task(tokens: &[&str], fallback: &str) -> String {
    let mut kept = Vec::with_capacity(tokens.len());
    let mut i = 0;

    // Strip leading polite fillers
    while i < tokens.len() {
        if tokens[i] == "please" || tokens[i] == "just" {
            i += 1;
            continue;
        }
        if i + 1 < tokens.len()
            && matches!(tokens[i], "can" | "could" | "would")
            && tokens[i + 1] == "you"
        {
            i += 2;
            continue;
        }
        break;
    }

    let rest = &tokens[i..];
    let mut skip = vec![false; rest.len()];
    for idx in 0..rest.len() {
        let w = rest[idx];
        if is_remind_intent_word(w) {
            skip[idx] = true;
            // Remove "me" immediately after "remind"
            if w == "remind" && idx + 1 < rest.len() && rest[idx + 1] == "me" {
                skip[idx + 1] = true;
            }
            // Remove determiners/verbs immediately preceding the intent word
            let mut back = idx;
            while back > 0 {
                back -= 1;
                let prev = rest[back];
                if matches!(
                    prev,
                    "set" | "add" | "create" | "make" | "put" | "start" | "schedule" | "a" | "an"
                        | "me" | "my" | "the"
                ) {
                    skip[back] = true;
                } else {
                    break;
                }
            }
        }
    }

    for (idx, &w) in rest.iter().enumerate() {
        if !skip[idx] {
            kept.push(w);
        }
    }

    let is_dangling = |w: &str| {
        matches!(
            w,
            "to" | "for" | "about" | "that" | "called" | "named" | "please" | "in" | "at" | "by"
                | "after" | "on"
        )
    };
    while kept.first().is_some_and(|w| is_dangling(w)) {
        kept.remove(0);
    }
    while kept.last().is_some_and(|w| is_dangling(w)) {
        kept.pop();
    }

    if kept.is_empty() {
        fallback.to_string()
    } else {
        kept.join(" ")
    }
}

fn try_rewrite_remind_me(spoken: &str, remind_kw: &str) -> Option<String> {
    let norm = normalize_spoken_time_text(spoken);
    let words: Vec<&str> = norm
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '!' | '?'))
        .map(|s| s.trim_matches('.'))
        .filter(|s| !s.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }

    // Strictly unambiguous intent signals only (NO "wake me up").
    if !words.iter().any(|w| is_remind_intent_word(w)) {
        return None;
    }

    let default_noun = default_noun_for_intent(&words);

    if let Some((start, end, time_str)) = find_time_span(&words) {
        let mut remaining = Vec::with_capacity(words.len());
        remaining.extend_from_slice(&words[..start]);
        remaining.extend_from_slice(&words[end..]);
        let task = strip_scaffolding_and_extract_task(&remaining, default_noun);
        return Some(format!("{remind_kw} add {time_str} to {task}"));
    }

    // No time expression found: check for list/view sub-intent
    let has_list_cue = words.iter().any(|w| {
        matches!(
            *w,
            "show" | "list" | "view" | "my" | "all" | "check" | "what"
        )
    }) || (words.len() == 1 && matches!(words[0], "reminders" | "alarms" | "timers"));
    if has_list_cue {
        return Some(format!("{remind_kw} list"));
    }

    let task = strip_scaffolding_and_extract_task(&words, default_noun);
    Some(format!("{remind_kw} add {task}"))
}

// ---------------------------------------------------------------------------
// Active File Explorer Directory Capture ({cwd})
// ---------------------------------------------------------------------------

pub fn parse_explorer_tab_title(title: &str) -> Option<String> {
    let base = title
        .trim()
        .strip_suffix(" - File Explorer")
        .unwrap_or(title.trim())
        .trim();
    if base.is_empty() {
        return None;
    }
    // Windows 11 tabbed Explorer format: "<ActiveTab> and <N> more tab(s)"
    if let Some(pos) = base.rfind(" and ") {
        let tail = base[pos + 5..].trim();
        let mut parts = tail.split_whitespace();
        if let (Some(num), Some(more), Some(tabs)) = (parts.next(), parts.next(), parts.next())
            && num.chars().all(|c| c.is_ascii_digit())
            && more.eq_ignore_ascii_case("more")
            && matches!(tabs.to_ascii_lowercase().as_str(), "tab" | "tabs")
            && parts.next().is_none()
        {
            let tab_name = base[..pos].trim();
            if !tab_name.is_empty() {
                return Some(tab_name.to_string());
            }
        }
    }
    Some(base.to_string())
}

pub fn capture_active_explorer_dir() -> Option<String> {
    let (hwnd_val, active_tab) = unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut cls = [0u16; 64];
        let cls_len = GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32);
        if cls_len <= 0 {
            return None;
        }
        let class_name = String::from_utf16_lossy(&cls[..cls_len as usize]);
        if class_name != "CabinetWClass" {
            return None;
        }
        let mut title = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let tab = if title_len > 0 {
            parse_explorer_tab_title(&String::from_utf16_lossy(&title[..title_len as usize]))
        } else {
            None
        };
        (hwnd as isize, tab)
    };

    let ps_cmd = format!(
        "$s = New-Object -ComObject Shell.Application; \
         foreach ($w in $s.Windows()) {{ \
             try {{ \
                 if ($w.HWND -eq {hwnd_val}) {{ \
                     Write-Output (\"$($w.Document.Folder.Self.Name)`t$($w.Document.Folder.Self.Path)\") \
                 }} \
             }} catch {{}} \
         }}"
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut first_path: Option<String> = None;
    for line in stdout.lines() {
        let Some((name, path)) = line.split_once('\t') else {
            continue;
        };
        let path = path.trim();
        if path.is_empty() {
            continue;
        }
        if first_path.is_none() {
            first_path = Some(path.to_string());
        }
        if let Some(ref target_name) = active_tab
            && name.trim().eq_ignore_ascii_case(target_name)
        {
            return Some(path.to_string());
        }
    }
    first_path
}

fn strip_here_suffix(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [" in this folder", " in current folder", " here"] {
        if lower.ends_with(suffix) {
            let cut = trimmed.len() - suffix.len();
            let prefix = trimmed[..cut].trim();
            if !prefix.is_empty() {
                return Some(prefix);
            }
        }
    }
    None
}

fn try_rewrite_system_command(cleaned: &str, sys_kw: Option<&str>) -> Option<String> {
    let trimmed = cleaned
        .trim()
        .trim_end_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ';' | ':'))
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let cmd = match norm.as_str() {
        "shutdown"
        | "shut down"
        | "shut down pc"
        | "shut down computer"
        | "shut down laptop"
        | "power off"
        | "turn off pc"
        | "turn off computer"
        | "turn off laptop" => "shutdown",
        "restart"
        | "reboot"
        | "restart pc"
        | "restart computer"
        | "restart laptop"
        | "reboot pc"
        | "reboot computer"
        | "reboot laptop" => "restart",
        "sleep"
        | "sleep pc"
        | "sleep computer"
        | "sleep laptop"
        | "put to sleep"
        | "put pc to sleep"
        | "put computer to sleep"
        | "put laptop to sleep"
        | "go to sleep" => "sleep",
        "hibernate" | "hibernate pc" | "hibernate computer" | "hibernate laptop" => "hibernate",
        "lock" | "lock screen" | "lock pc" | "lock computer" | "lock laptop" => "lock",
        "logoff" | "log off" | "log out" | "logout" | "sign out" | "sign off" => "logoff",
        "empty recycle bin" | "empty trash" | "clear recycle bin" => "empty recycle bin",
        _ => return None,
    };
    Some(match sys_kw {
        Some(kw) if !kw.is_empty() => format!("{kw} {cmd}"),
        _ => cmd.to_string(),
    })
}

fn is_safe_tool_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

// ---------------------------------------------------------------------------
// Command Table (single tinyasr-dictate.cfg [commands] + dynamic context)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandRule {
    pattern_prefix: String,
    placeholder: Option<String>,
    template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedCommand {
    pub query: String,
    pub rule_matched: bool,
}

fn parse_rule(pattern: &str, template: &str) -> Option<CommandRule> {
    let pattern = pattern.trim().to_ascii_lowercase();
    let template = template.trim().to_string();
    if pattern.is_empty() || template.is_empty() {
        return None;
    }

    if let Some(open) = pattern.find('{')
        && let Some(rel_close) = pattern[open + 1..].find('}')
    {
        let close = open + 1 + rel_close;
        if close + 1 == pattern.len() {
            let prefix = pattern[..open].trim_end().to_string();
            let placeholder = pattern[open..=close].to_string();
            if !prefix.is_empty() && placeholder.len() > 2 {
                return Some(CommandRule {
                    pattern_prefix: prefix,
                    placeholder: Some(placeholder),
                    template,
                });
            }
        }
    }

    Some(CommandRule {
        pattern_prefix: pattern,
        placeholder: None,
        template,
    })
}

fn parse_rules_str(contents: &str) -> Vec<CommandRule> {
    let mut rules = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once('=')
            && let Some(rule) = parse_rule(lhs, rhs)
        {
            rules.push(rule);
        }
    }
    rules
}

fn sort_rules(rules: &mut [CommandRule]) {
    rules.sort_by(|a, b| {
        let a_exact = a.placeholder.is_none();
        let b_exact = b.placeholder.is_none();
        b_exact
            .cmp(&a_exact)
            .then_with(|| b.pattern_prefix.len().cmp(&a.pattern_prefix.len()))
    });
}

fn match_rules_exact_or_param(rules: &[CommandRule], cleaned: &str) -> Option<String> {
    if cleaned.is_empty() {
        return None;
    }
    for rule in rules.iter().filter(|r| r.placeholder.is_none()) {
        if cleaned.eq_ignore_ascii_case(&rule.pattern_prefix) {
            return Some(rule.template.clone());
        }
    }
    for rule in rules.iter().filter(|r| r.placeholder.is_some()) {
        if let Some(arg) = strip_prefix_word(cleaned, &rule.pattern_prefix) {
            let arg = arg.trim();
            if !arg.is_empty()
                && let Some(ph) = &rule.placeholder
            {
                return Some(rule.template.replace(ph.as_str(), arg));
            }
        }
    }
    None
}

fn match_rules(rules: &[CommandRule], spoken: &str) -> Option<String> {
    let cleaned = spoken.trim();
    if let Some(res) = match_rules_exact_or_param(rules, cleaned) {
        return Some(res);
    }
    // Allow rules like `code here = ...` to match `"open code here"` or `"launch code here"` too.
    if let Some(rest) =
        strip_prefix_word(cleaned, "open").or_else(|| strip_prefix_word(cleaned, "launch"))
    {
        return match_rules_exact_or_param(rules, rest.trim());
    }
    None
}

fn resolve_with_context(
    spoken_cmd: &str,
    user_rules: &[CommandRule],
    ctx: &FlowContext,
    cwd_provider: &mut dyn FnMut() -> Option<String>,
) -> Result<ResolvedCommand, String> {
    let cleaned = spoken_cmd.trim();
    if cleaned.is_empty() {
        return Ok(ResolvedCommand {
            query: String::new(),
            rule_matched: false,
        });
    }

    // 1. User overrides from [commands] section in tinyasr-dictate.cfg
    if let Some(mut query) = match_rules(user_rules, cleaned) {
        if query.contains("{cwd}") {
            let cwd = cwd_provider()
                .ok_or_else(|| "No active File Explorer folder found for {cwd} command.".to_string())?;
            query = query.replace("{cwd}", &cwd);
        }
        return Ok(ResolvedCommand {
            query,
            rule_matched: true,
        });
    }

    // 2. Tier 2 natural-language Remind Me / Alarm / Timer intent + slot extraction
    if let Some(query) = try_rewrite_remind_me(cleaned, &ctx.remind_kw) {
        return Ok(ResolvedCommand {
            query,
            rule_matched: true,
        });
    }

    // 3. Active File Explorer "here" intent (e.g. "open vscode here", "rscode here", "terminal here")
    if let Some(tool_raw) = strip_here_suffix(cleaned) {
        let stripped = strip_prefix_word(tool_raw, "open")
            .or_else(|| strip_prefix_word(tool_raw, "launch"))
            .unwrap_or(tool_raw)
            .trim();
        let lower = stripped.to_ascii_lowercase();
        let cmd_for_cwd = match lower.as_str() {
            "vscode" | "vs code" => Some("code".to_string()),
            "terminal" | "powershell" | "cmd" | "windows terminal" => Some("__WT__".to_string()),
            _ if is_safe_tool_token(&lower) => Some(lower),
            _ => None,
        };
        if let Some(tool) = cmd_for_cwd {
            let cwd = cwd_provider()
                .ok_or_else(|| "No active File Explorer folder found for 'here' command.".to_string())?;
            let query = if tool == "__WT__" {
                format!("{} wt -d \"{cwd}\"", ctx.shell_kw)
            } else {
                format!("{} {tool} \"{cwd}\"", ctx.shell_kw)
            };
            return Ok(ResolvedCommand {
                query,
                rule_matched: true,
            });
        }
    }

    // 4. SSH intent: phonetic/fuzzy match ~/.ssh/config hosts -> `<shell_kw> ssh <host>`
    if let Some(target) = strip_prefix_word(cleaned, "ssh") {
        let target = target.trim();
        if !target.is_empty() {
            let matched = best_fuzzy_match(target, &ctx.ssh_hosts, DEFAULT_ENTITY_THRESHOLD)
                .map(|s| s.to_string())
                .unwrap_or_else(|| target.to_ascii_lowercase());
            return Ok(ResolvedCommand {
                query: format!("{} ssh {matched}", ctx.shell_kw),
                rule_matched: true,
            });
        }
    }

    // 5. Explicit Explorer/Folder intent: phonetic match Quick Access Links + Known Folders
    let explicit_folder = strip_prefix_phrase(cleaned, &["open", "folder"])
        .or_else(|| strip_prefix_phrase(cleaned, &["go", "to"]))
        .or_else(|| strip_prefix_word(cleaned, "folder"))
        .or_else(|| strip_prefix_word(cleaned, "explorer"));
    if let Some(target) = explicit_folder {
        let target = target.trim();
        if !target.is_empty() {
            let mut candidates: Vec<String> =
                ctx.quick_access.iter().map(|q| q.name.clone()).collect();
            for (k, _) in &ctx.known_folders {
                candidates.push(k.clone());
            }
            if let Some(matched) = best_fuzzy_match(target, &candidates, DEFAULT_ENTITY_THRESHOLD) {
                if let Some((_, path)) = ctx
                    .known_folders
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(matched))
                {
                    return Ok(ResolvedCommand {
                        query: path.clone(),
                        rule_matched: true,
                    });
                }
                return Ok(ResolvedCommand {
                    query: matched.to_string(),
                    rule_matched: true,
                });
            }
            return Ok(ResolvedCommand {
                query: target.to_string(),
                rule_matched: false,
            });
        }
    }

    // 6. Generic `open <target>` / `launch <target>`: ONLY exact Known Folders or exact Quick Access names
    if let Some(target) =
        strip_prefix_word(cleaned, "open").or_else(|| strip_prefix_word(cleaned, "launch"))
    {
        let target = target.trim();
        if !target.is_empty() {
            if let Some((_, path)) = ctx
                .known_folders
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(target))
            {
                return Ok(ResolvedCommand {
                    query: path.clone(),
                    rule_matched: true,
                });
            }
            if let Some(qa) = ctx
                .quick_access
                .iter()
                .find(|q| q.name.eq_ignore_ascii_case(target))
            {
                return Ok(ResolvedCommand {
                    query: qa.name.clone(),
                    rule_matched: true,
                });
            }
            return Ok(ResolvedCommand {
                query: target.to_string(),
                rule_matched: true,
            });
        }
    }

    // 7. Shell & bonus installed Flow Launcher plugins
    if let Some(cmd) =
        strip_prefix_word(cleaned, "run").or_else(|| strip_prefix_word(cleaned, "shell"))
    {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            return Ok(ResolvedCommand {
                query: format!("{} {cmd}", ctx.shell_kw),
                rule_matched: true,
            });
        }
    }
    if let Some(cmd) = strip_prefix_word(cleaned, "terminal") {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            return Ok(ResolvedCommand {
                query: format!("{} wt {cmd}", ctx.shell_kw),
                rule_matched: true,
            });
        }
    }
    if let Some(kill_kw) = &ctx.kill_kw
        && let Some(app) =
            strip_prefix_phrase(cleaned, &["force", "close"]).or_else(|| strip_prefix_word(cleaned, "kill"))
    {
        let app = app.trim();
        if !app.is_empty() {
            return Ok(ResolvedCommand {
                query: format!("{kill_kw} {app}"),
                rule_matched: true,
            });
        }
    }
    if let Some(settings_kw) = &ctx.settings_kw
        && let Some(q) = strip_prefix_word(cleaned, "settings")
    {
        let q = q.trim();
        if !q.is_empty() {
            return Ok(ResolvedCommand {
                query: format!("{settings_kw} {q}"),
                rule_matched: true,
            });
        }
    }
    if let Some(query) = try_rewrite_system_command(cleaned, ctx.sys_kw.as_deref()) {
        return Ok(ResolvedCommand {
            query,
            rule_matched: true,
        });
    }

    // 8. Fallback: pass directly to Flow Launcher fuzzy search
    Ok(ResolvedCommand {
        query: cleaned.to_string(),
        rule_matched: false,
    })
}

pub struct CommandTable {
    cfg_path: PathBuf,
    last_cfg_mtime: Option<SystemTime>,
    user_rules: Vec<CommandRule>,
    ctx: FlowContext,
}

impl CommandTable {
    pub fn new() -> Self {
        let mut table = Self {
            cfg_path: Config::config_path(),
            last_cfg_mtime: None,
            user_rules: Vec::new(),
            ctx: FlowContext::discover(),
        };
        table.reload_if_changed();
        table
    }

    fn reload_if_changed(&mut self) {
        let mtime = file_mtime(&self.cfg_path);
        if mtime != self.last_cfg_mtime {
            self.last_cfg_mtime = mtime;
            if let Ok(contents) = fs::read_to_string(&self.cfg_path) {
                let sec = Config::read_commands_section(&contents);
                let mut rules = parse_rules_str(&sec);
                sort_rules(&mut rules);
                self.user_rules = rules;
            } else {
                self.user_rules.clear();
            }
        }
        self.ctx.reload_if_changed();
    }

    pub fn resolve(&mut self, spoken_cmd: &str) -> Result<ResolvedCommand, String> {
        self.reload_if_changed();
        let mut cwd_fn = capture_active_explorer_dir;
        resolve_with_context(spoken_cmd, &self.user_rules, &self.ctx, &mut cwd_fn)
    }
}

// ---------------------------------------------------------------------------
// Direct OS / Media Actions (instant Win32 keys, no Flow Launcher needed)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectAction {
    VolumeUp(u32),
    VolumeDown(u32),
    VolumeMute,
    MediaPlayPause,
}

fn parse_volume_percent(s: &str) -> Option<u32> {
    let cleaned = s
        .trim()
        .trim_end_matches('%')
        .trim_end_matches("percent")
        .trim()
        .trim_start_matches("by ")
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    let mapped = match cleaned {
        "two" => "2",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "eight" => "8",
        "ten" => "10",
        "fifteen" => "15",
        "twenty" | "tendy" => "20",
        "twenty five" | "twenty-five" => "25",
        "thirty" => "30",
        "forty" => "40",
        "fifty" => "50",
        other => other,
    };
    let n = mapped.parse::<u32>().ok()?;
    Some((n / 2).clamp(1, 50))
}

pub fn detect_direct_action(spoken_cmd: &str) -> Option<DirectAction> {
    let norm = spoken_cmd
        .trim()
        .to_ascii_lowercase()
        .trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?'))
        .trim()
        .to_string();
    match norm.as_str() {
        "mute" | "unmute" | "mute volume" | "unmute volume" | "toggle mute" => {
            return Some(DirectAction::VolumeMute);
        }
        "play" | "pause" | "resume" | "play media" | "pause media" | "resume media" => {
            return Some(DirectAction::MediaPlayPause);
        }
        _ => {}
    }

    for prefix in [
        "turn volume up",
        "increase volume",
        "volume up",
        "sound up",
        "audio up",
        "louder",
    ] {
        if norm == prefix {
            return Some(DirectAction::VolumeUp(5));
        }
        if let Some(rest) = norm.strip_prefix(prefix)
            && rest.starts_with(char::is_whitespace)
            && let Some(steps) = parse_volume_percent(rest)
        {
            return Some(DirectAction::VolumeUp(steps));
        }
    }

    for prefix in [
        "turn volume down",
        "decrease volume",
        "volume down",
        "sound down",
        "audio down",
        "quieter",
    ] {
        if norm == prefix {
            return Some(DirectAction::VolumeDown(5));
        }
        if let Some(rest) = norm.strip_prefix(prefix)
            && rest.starts_with(char::is_whitespace)
            && let Some(steps) = parse_volume_percent(rest)
        {
            return Some(DirectAction::VolumeDown(steps));
        }
    }

    None
}

pub fn execute_direct_action(action: &DirectAction) -> Result<String, String> {
    match *action {
        DirectAction::VolumeUp(steps) => {
            output::send_volume_steps(true, steps)?;
            Ok(format!("Volume +{}%", steps * 2))
        }
        DirectAction::VolumeDown(steps) => {
            output::send_volume_steps(false, steps)?;
            Ok(format!("Volume -{}%", steps * 2))
        }
        DirectAction::VolumeMute => {
            output::send_volume_mute()?;
            Ok("Mute / Unmute".to_string())
        }
        DirectAction::MediaPlayPause => {
            output::send_media_play_pause()?;
            Ok("Play / Pause".to_string())
        }
    }
}

pub fn is_flow_launcher_foreground() -> bool {
    let Some(path) = foreground_process_path() else {
        return false;
    };
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("flow.launcher.exe"))
}

fn foreground_process_path() -> Option<PathBuf> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(proc);
        if ok == 0 || len == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..len as usize]);
        Some(PathBuf::from(s))
    }
}

/// Opens Flow Launcher (if not already foreground), waits for foreground verification, clears any
/// existing query, and pastes `query` without pressing Enter.
pub fn send_to_flow_launcher(query: &str, hotkey: &LauncherHotkey) -> Result<(), String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(());
    }

    if !is_flow_launcher_foreground() {
        output::send_hotkey(&hotkey.modifiers, hotkey.key_vk)?;
        let deadline = Instant::now() + FLOW_POLL_TIMEOUT;
        while Instant::now() < deadline {
            if is_flow_launcher_foreground() {
                break;
            }
            thread::sleep(FLOW_POLL_INTERVAL);
        }
        if !is_flow_launcher_foreground() {
            return Err(
                "Flow Launcher did not come to the foreground; aborted pasting query.".to_string(),
            );
        }
    }

    // Give Flow Launcher's WPF search box a moment to focus before Ctrl+A and Ctrl+V.
    thread::sleep(Duration::from_millis(35));
    output::send_ctrl_a()?;
    thread::sleep(Duration::from_millis(15));
    // AutoPaste restores the user's previous clipboard and never sends VK_RETURN.
    output::deliver_text_ex(query, OutputMode::AutoPaste, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> FlowContext {
        FlowContext {
            shell_kw: ">".to_string(),
            remind_kw: "remind".to_string(),
            kill_kw: Some("kill".to_string()),
            settings_kw: Some("s".to_string()),
            quick_access: vec![
                QuickAccessLink {
                    name: "Chimera".to_string(),
                    path: "\\\\wsl.localhost\\Ubuntu\\mnt\\Chimera".to_string(),
                },
                QuickAccessLink {
                    name: "CuniCluster".to_string(),
                    path: "\\\\wsl.localhost\\Ubuntu\\mnt\\CuniCluster\\CODES\\WM2016".to_string(),
                },
                QuickAccessLink {
                    name: "oracle mount".to_string(),
                    path: "\\\\wsl.localhost\\Ubuntu\\mnt\\AWS_clawdbot\\home\\ubuntu".to_string(),
                },
            ],
            ssh_hosts: vec![
                "chimera".to_string(),
                "chimera-compute".to_string(),
                "oracle".to_string(),
                "g1".to_string(),
                "work".to_string(),
            ],
            known_folders: vec![
                ("downloads".to_string(), "C:\\Users\\test\\Downloads".to_string()),
                ("desktop".to_string(), "C:\\Users\\test\\Desktop".to_string()),
                ("documents".to_string(), "C:\\Users\\test\\Documents".to_string()),
            ],
            ..FlowContext::default()
        }
    }

    #[test]
    fn parses_launcher_hotkeys() {
        assert_eq!(
            LauncherHotkey::parse("Alt+S"),
            Some(LauncherHotkey {
                modifiers: vec![VK_MENU],
                key_vk: b'S' as u16,
            })
        );
        assert_eq!(
            LauncherHotkey::parse("ctrl + shift + space"),
            Some(LauncherHotkey {
                modifiers: vec![VK_CONTROL, VK_SHIFT],
                key_vk: VK_SPACE,
            })
        );
        assert_eq!(
            LauncherHotkey::parse("Win+F9"),
            Some(LauncherHotkey {
                modifiers: vec![VK_LWIN],
                key_vk: VK_F9,
            })
        );
        assert_eq!(
            LauncherHotkey::parse("Alt+0x53"),
            Some(LauncherHotkey {
                modifiers: vec![VK_MENU],
                key_vk: 0x53,
            })
        );
        assert!(LauncherHotkey::parse("").is_none());
        assert!(LauncherHotkey::parse("Alt+").is_none());
        assert!(LauncherHotkey::parse("Alt+A+B").is_none());
    }

    #[test]
    fn extracts_exact_multi_word_wake_phrases_only() {
        let wakes = default_wake_words();
        assert_eq!(
            extract_launcher_query("Hey System, ssh chimera.", &wakes),
            Some("ssh chimera".to_string())
        );
        assert_eq!(
            extract_launcher_query("Hay system, sound up twenty!", &wakes),
            Some("sound up twenty".to_string())
        );
        assert_eq!(
            extract_launcher_query("Hey launcher, run ipconfig", &wakes),
            Some("run ipconfig".to_string())
        );
        // Bare "System" must NOT match when configured wake phrase is "hey system".
        assert_eq!(extract_launcher_query("System, ssh chimera.", &wakes), None);
        assert_eq!(extract_launcher_query("Hey Stephen, open Spotify.", &wakes), None);
        assert_eq!(extract_launcher_query("Hey System.", &wakes), None);
        assert_eq!(
            extract_launcher_query("I watched a movie and hey system was funny", &wakes),
            None
        );
    }

    #[test]
    fn phonetic_fuzzy_matcher_handles_closed_sets_safely() {
        let hosts = vec![
            "chimera".to_string(),
            "oracle".to_string(),
            "work".to_string(),
            "g1".to_string(),
            "CuniCluster".to_string(),
        ];
        assert_eq!(
            best_fuzzy_match("camera", &hosts, DEFAULT_ENTITY_THRESHOLD),
            Some("chimera")
        );
        assert_eq!(
            best_fuzzy_match("kimera", &hosts, DEFAULT_ENTITY_THRESHOLD),
            Some("chimera")
        );
        assert_eq!(
            best_fuzzy_match("cuny cluster", &hosts, DEFAULT_ENTITY_THRESHOLD),
            Some("CuniCluster")
        );
        assert_eq!(
            best_fuzzy_match("g one", &hosts, DEFAULT_ENTITY_THRESHOLD),
            Some("g1")
        );
        assert_eq!(
            best_fuzzy_match("spotify", &hosts, DEFAULT_ENTITY_THRESHOLD),
            None
        );
    }

    #[test]
    fn rewrites_natural_language_remind_me_queries() {
        // Exact user screenshot failure case + varied natural phrasings
        assert_eq!(
            try_rewrite_remind_me("set reminder in three minutes", "remind"),
            Some("remind add in 3 minutes to reminder".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("set a reminder after three minutes to check the build", "remind"),
            Some("remind add in 3 minutes to check the build".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("please add a reminder for five minutes about tea", "remind"),
            Some("remind add in 5 minutes to tea".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("in 10 minutes remind me to check the oven", "remind"),
            Some("remind add in 10 minutes to check the oven".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("remind me to check the oven in ten minutes", "remind"),
            Some("remind add in 10 minutes to check the oven".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("check the oven reminder in 3 minutes", "remind"),
            Some("remind add in 3 minutes to check the oven".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("remind me to call mom at 7 p.m.", "remind"),
            Some("remind add 7 pm to call mom".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("remind me at 7:30 pm to call mom", "remind"),
            Some("remind add 7:30 pm to call mom".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("can you set an alarm for 6.30 am", "remind"),
            Some("remind add 6:30 am to alarm".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("set a timer for 1 hour and 30 minutes", "remind"),
            Some("remind add in 90 minutes to timer".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("set a timer for half an hour", "remind"),
            Some("remind add in 30 minutes to timer".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("set a timer for five minutes for tea", "remind"),
            Some("remind add in 5 minutes to tea".to_string())
        );
        assert_eq!(
            try_rewrite_remind_me("show my reminders", "remind"),
            Some("remind list".to_string())
        );
        // Ambiguous phrase explicitly excluded
        assert_eq!(try_rewrite_remind_me("wake me up in 5 minutes", "remind"), None);
    }

    #[test]
    fn routes_ssh_folders_disambiguation_and_user_overrides() {
        let ctx = test_ctx();
        let mut user_rules = parse_rules_str(
            "ssh prod = > ssh root@prod.example.com\ncursor here = > cursor \"{cwd}\"\n",
        );
        sort_rules(&mut user_rules);
        let mut no_cwd = || None;
        let mut fake_cwd = || Some("D:\\Codes\\tinyASR".to_string());

        // User override wins
        assert_eq!(
            resolve_with_context("ssh prod", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "> ssh root@prod.example.com".to_string(),
                rule_matched: true,
            })
        );
        // Fuzzy SSH host resolution -> `> ssh <host>`
        assert_eq!(
            resolve_with_context("ssh camera", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "> ssh chimera".to_string(),
                rule_matched: true,
            })
        );
        // Explicit folder verb uses phonetic Quick Access match
        assert_eq!(
            resolve_with_context("open folder camera", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "Chimera".to_string(),
                rule_matched: true,
            })
        );
        // Generic `open` does NOT hijack apps with fuzzy Quick Access matching
        assert_eq!(
            resolve_with_context("open camera", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "camera".to_string(),
                rule_matched: true,
            })
        );
        // Exact known folder works cleanly
        assert_eq!(
            resolve_with_context("open downloads", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "C:\\Users\\test\\Downloads".to_string(),
                rule_matched: true,
            })
        );
        // Active File Explorer {cwd} intents
        assert_eq!(
            resolve_with_context("open vscode here", &user_rules, &ctx, &mut fake_cwd),
            Ok(ResolvedCommand {
                query: "> code \"D:\\Codes\\tinyASR\"".to_string(),
                rule_matched: true,
            })
        );
        assert_eq!(
            resolve_with_context("rscode here", &user_rules, &ctx, &mut fake_cwd),
            Ok(ResolvedCommand {
                query: "> rscode \"D:\\Codes\\tinyASR\"".to_string(),
                rule_matched: true,
            })
        );
        assert_eq!(
            resolve_with_context("terminal here", &user_rules, &ctx, &mut fake_cwd),
            Ok(ResolvedCommand {
                query: "> wt -d \"D:\\Codes\\tinyASR\"".to_string(),
                rule_matched: true,
            })
        );
        assert_eq!(
            resolve_with_context("cursor here", &user_rules, &ctx, &mut fake_cwd),
            Ok(ResolvedCommand {
                query: "> cursor \"D:\\Codes\\tinyASR\"".to_string(),
                rule_matched: true,
            })
        );
        // Optional leading "open " / "launch " also matches custom [commands] rules
        assert_eq!(
            resolve_with_context("open cursor here", &user_rules, &ctx, &mut fake_cwd),
            Ok(ResolvedCommand {
                query: "> cursor \"D:\\Codes\\tinyASR\"".to_string(),
                rule_matched: true,
            })
        );
        assert!(resolve_with_context("open vscode here", &user_rules, &ctx, &mut no_cwd).is_err());
        // Bonus plugins discovered from Flow Launcher Settings.json
        assert_eq!(
            resolve_with_context("kill chrome", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "kill chrome".to_string(),
                rule_matched: true,
            })
        );
        assert_eq!(
            resolve_with_context("settings bluetooth", &user_rules, &ctx, &mut no_cwd),
            Ok(ResolvedCommand {
                query: "s bluetooth".to_string(),
                rule_matched: true,
            })
        );
    }

    #[test]
    fn parses_explorer_tab_titles() {
        assert_eq!(
            parse_explorer_tab_title("TinyASR and 3 more tabs - File Explorer"),
            Some("TinyASR".to_string())
        );
        assert_eq!(
            parse_explorer_tab_title("Downloads and 1 more tab - File Explorer"),
            Some("Downloads".to_string())
        );
        assert_eq!(
            parse_explorer_tab_title("Codes - File Explorer"),
            Some("Codes".to_string())
        );
    }

    #[test]
    fn detects_direct_volume_and_media_actions() {
        assert_eq!(
            detect_direct_action("volume up"),
            Some(DirectAction::VolumeUp(5))
        );
        assert_eq!(
            detect_direct_action("volume up 20"),
            Some(DirectAction::VolumeUp(10))
        );
        assert_eq!(
            detect_direct_action("sound up twenty"),
            Some(DirectAction::VolumeUp(10))
        );
        assert_eq!(
            detect_direct_action("sound up tendy"),
            Some(DirectAction::VolumeUp(10))
        );
        assert_eq!(
            detect_direct_action("sound down 20"),
            Some(DirectAction::VolumeDown(10))
        );
        assert_eq!(
            detect_direct_action("louder twenty"),
            Some(DirectAction::VolumeUp(10))
        );
        assert_eq!(
            detect_direct_action("volume down ten"),
            Some(DirectAction::VolumeDown(5))
        );
        assert_eq!(
            detect_direct_action("turn volume down by 30%"),
            Some(DirectAction::VolumeDown(15))
        );
        assert_eq!(
            detect_direct_action("mute"),
            Some(DirectAction::VolumeMute)
        );
        assert_eq!(
            detect_direct_action("unmute"),
            Some(DirectAction::VolumeMute)
        );
        assert_eq!(
            detect_direct_action("pause"),
            Some(DirectAction::MediaPlayPause)
        );
        assert_eq!(
            detect_direct_action("resume"),
            Some(DirectAction::MediaPlayPause)
        );
        assert_eq!(detect_direct_action("play spotify"), None);
        assert_eq!(detect_direct_action("open volume mixer"), None);
    }

    #[test]
    fn parses_flow_launcher_json_and_ssh_config() {
        let settings_json = r#"{
            "PluginSettings": {
                "Plugins": {
                    "shell": { "Name": "Shell", "Disabled": false, "ActionKeywords": [">"] },
                    "remind": { "Name": "Remind Me", "Disabled": false, "ActionKeywords": ["rm"] },
                    "pk": { "Name": "Process Killer", "Disabled": true, "ActionKeywords": ["kill"] },
                    "ws": { "Name": "Windows Settings", "Disabled": false, "ActionKeywords": ["s"] }
                }
            }
        }"#;
        let mut ctx = FlowContext::default();
        ctx.apply_flow_settings_json(settings_json);
        assert_eq!(ctx.shell_kw, ">");
        assert_eq!(ctx.remind_kw, "rm");
        assert_eq!(ctx.kill_kw, None);
        assert_eq!(ctx.settings_kw.as_deref(), Some("s"));

        let explorer_json = r#"{
            "QuickAccessLinks": [
                { "Path": "\\\\wsl.localhost\\Ubuntu\\mnt\\Chimera", "Type": 1, "Name": "Chimera" }
            ]
        }"#;
        let links = parse_explorer_quick_access_json(explorer_json);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].name, "Chimera");
        assert_eq!(links[0].path, "\\\\wsl.localhost\\Ubuntu\\mnt\\Chimera");

        let ssh_cfg = "\
            Host *\n\
            Host github.com\n\
            Host chimera chimera-compute # cluster\n\
            Host !bad\n\
        ";
        assert_eq!(
            parse_ssh_config_hosts(ssh_cfg),
            vec!["github.com", "chimera", "chimera-compute"]
        );
    }

    #[test]
    fn routes_flow_system_commands() {
        let mut ctx = FlowContext::default();
        let mut no_cwd = || None;

        for (spoken, expected) in [
            ("shut down", "shutdown"),
            ("shut down computer.", "shutdown"),
            ("sleep", "sleep"),
            ("put computer to sleep", "sleep"),
            ("reboot", "restart"),
            ("lock screen", "lock"),
            ("log out", "logoff"),
            ("empty trash", "empty recycle bin"),
            ("hibernate", "hibernate"),
        ] {
            let res = resolve_with_context(spoken, &[], &ctx, &mut no_cwd).unwrap();
            assert_eq!(res.query, expected, "spoken={spoken:?}");
            assert!(res.rule_matched, "spoken={spoken:?}");
        }

        // Remind Me still takes priority over system command keywords.
        let rem = resolve_with_context(
            "remind me to shut down the server in 5 minutes",
            &[],
            &ctx,
            &mut no_cwd,
        )
        .unwrap();
        assert_eq!(rem.query, "remind add in 5 minutes to shut down the server");
        assert!(rem.rule_matched);

        // Respects custom non-* ActionKeyword for System Commands in Flow Launcher settings.
        let settings_json = r#"{
            "PluginSettings": {
                "Plugins": {
                    "sys": { "Name": "System Commands", "Disabled": false, "ActionKeywords": ["sys"] }
                }
            }
        }"#;
        ctx.apply_flow_settings_json(settings_json);
        assert_eq!(ctx.sys_kw.as_deref(), Some("sys"));
        let res = resolve_with_context("shut down", &[], &ctx, &mut no_cwd).unwrap();
        assert_eq!(res.query, "sys shutdown");
        assert!(res.rule_matched);
    }
}
