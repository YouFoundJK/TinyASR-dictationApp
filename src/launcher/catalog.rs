//! Hot-reloaded SSOT catalogs: `[sites]`, `[apps]`, `[folders]`, `[commands]`,
//! Windows `ms-settings:` table, `~/.ssh/config` hosts, lazy Chromium `Bookmarks`, and optional `FlowContext`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::ConfigSections;
use crate::json::{JsonParser, JsonVal};
use crate::win_util::expand_env_vars;

const MAX_BOOKMARK_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BOOKMARKS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteEntry {
    pub name: String,
    pub home_url: String,
    pub search_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedTarget {
    pub name: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRule {
    pub pattern_prefix: String,
    pub placeholder: Option<String>,
    pub url_encode_arg: bool,
    pub template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickAccessLink {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub sites: Vec<SiteEntry>,
    pub apps: Vec<NamedTarget>,
    pub folders: Vec<NamedTarget>,
    pub user_rules: Vec<CommandRule>,
    pub ssh_hosts: Vec<String>,
    pub bookmarks: Vec<NamedTarget>,
    ssh_path: Option<PathBuf>,
    ssh_mtime: Option<SystemTime>,
    bookmark_paths: Vec<(PathBuf, Option<SystemTime>)>,
    bookmarks_loaded_enabled: bool,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::with_builtins(true)
    }
}

impl Catalog {
    pub fn with_builtins(bookmarks_enabled: bool) -> Self {
        let userprofile = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let localappdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let bookmark_paths = if let Some(lad) = localappdata {
            vec![
                (lad.join("Microsoft\\Edge\\User Data\\Default\\Bookmarks"), None),
                (lad.join("Google\\Chrome\\User Data\\Default\\Bookmarks"), None),
                (lad.join("BraveSoftware\\Brave-Browser\\User Data\\Default\\Bookmarks"), None),
            ]
        } else {
            Vec::new()
        };

        let mut cat = Self {
            sites: builtin_sites(),
            apps: Vec::new(),
            folders: builtin_folders(),
            user_rules: Vec::new(),
            ssh_hosts: Vec::new(),
            bookmarks: Vec::new(),
            ssh_path: userprofile.map(|d| d.join(".ssh\\config")),
            ssh_mtime: None,
            bookmark_paths,
            bookmarks_loaded_enabled: false,
        };
        cat.reload_dynamic(bookmarks_enabled);
        cat
    }

    pub fn apply_sections(&mut self, sections: &ConfigSections) {
        self.sites = builtin_sites();
        for (name, rhs) in parse_kv_lines(&sections.sites) {
            let (home, search) = if let Some((h, s)) = rhs.split_once('|') {
                (h.trim().to_string(), Some(s.trim().to_string()).filter(|v| !v.is_empty()))
            } else {
                (rhs.trim().to_string(), None)
            };
            if home.is_empty() {
                continue;
            }
            if let Some(existing) = self.sites.iter_mut().find(|s| s.name.eq_ignore_ascii_case(&name)) {
                existing.home_url = home;
                if search.is_some() {
                    existing.search_url = search;
                }
            } else {
                self.sites.push(SiteEntry {
                    name,
                    home_url: home,
                    search_url: search,
                });
            }
        }

        self.apps = parse_kv_lines(&sections.apps)
            .into_iter()
            .filter_map(|(name, rhs)| {
                let target = expand_env_vars(rhs.trim());
                (!target.is_empty()).then_some(NamedTarget { name, target })
            })
            .collect();

        self.folders = builtin_folders();
        for (name, rhs) in parse_kv_lines(&sections.folders) {
            let target = expand_env_vars(rhs.trim());
            if target.is_empty() {
                continue;
            }
            if let Some(existing) = self.folders.iter_mut().find(|f| f.name.eq_ignore_ascii_case(&name)) {
                existing.target = target;
            } else {
                self.folders.push(NamedTarget { name, target });
            }
        }

        let mut rules = parse_rules_str(&sections.commands);
        sort_rules(&mut rules);
        self.user_rules = rules;
    }

    pub fn reload_dynamic(&mut self, bookmarks_enabled: bool) {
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

        if !bookmarks_enabled {
            if self.bookmarks_loaded_enabled {
                self.bookmarks.clear();
                for (_, m) in &mut self.bookmark_paths {
                    *m = None;
                }
                self.bookmarks_loaded_enabled = false;
            }
            return;
        }

        let mut changed = !self.bookmarks_loaded_enabled;
        for (path, cached) in &self.bookmark_paths {
            if file_mtime(path) != *cached {
                changed = true;
                break;
            }
        }
        if !changed {
            return;
        }

        self.bookmarks_loaded_enabled = true;
        self.bookmarks.clear();
        for (path, cached) in &mut self.bookmark_paths {
            let mtime = file_mtime(&*path);
            *cached = mtime;
            let Ok(meta) = fs::metadata(&*path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_BOOKMARK_FILE_BYTES {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&*path) {
                parse_chromium_bookmarks_into(&text, &mut self.bookmarks, MAX_BOOKMARKS);
            }
        }
    }
}

pub fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn parse_kv_lines(contents: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once('=') {
            let k = lhs.trim().to_ascii_lowercase();
            let v = rhs.trim().to_string();
            if !k.is_empty() && !v.is_empty() {
                out.push((k, v));
            }
        }
    }
    out
}

pub fn parse_rules_str(contents: &str) -> Vec<CommandRule> {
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
            let raw_ph = &pattern[open..=close];
            let url_encode_arg = raw_ph.contains(":url");
            if !prefix.is_empty() && raw_ph.len() > 2 {
                return Some(CommandRule {
                    pattern_prefix: prefix,
                    placeholder: Some(raw_ph.to_string()),
                    url_encode_arg,
                    template,
                });
            }
        }
    }
    Some(CommandRule {
        pattern_prefix: pattern,
        placeholder: None,
        url_encode_arg: false,
        template,
    })
}

pub fn sort_rules(rules: &mut [CommandRule]) {
    rules.sort_by(|a, b| {
        let a_exact = a.placeholder.is_none();
        let b_exact = b.placeholder.is_none();
        b_exact
            .cmp(&a_exact)
            .then_with(|| b.pattern_prefix.len().cmp(&a.pattern_prefix.len()))
    });
}

pub fn builtin_sites() -> Vec<SiteEntry> {
    [
        (
            "youtube",
            "https://www.youtube.com",
            Some("https://www.youtube.com/results?search_query={q:url}"),
        ),
        (
            "google",
            "https://www.google.com",
            Some("https://www.google.com/search?q={q:url}"),
        ),
        (
            "maps",
            "https://www.google.com/maps",
            Some("https://www.google.com/maps/search/{q:url}"),
        ),
        (
            "google maps",
            "https://www.google.com/maps",
            Some("https://www.google.com/maps/search/{q:url}"),
        ),
        (
            "github",
            "https://github.com",
            Some("https://github.com/search?q={q:url}"),
        ),
        (
            "reddit",
            "https://www.reddit.com",
            Some("https://www.reddit.com/search/?q={q:url}"),
        ),
        (
            "wikipedia",
            "https://en.wikipedia.org",
            Some("https://en.wikipedia.org/wiki/Special:Search?search={q:url}"),
        ),
        (
            "wiki",
            "https://en.wikipedia.org",
            Some("https://en.wikipedia.org/wiki/Special:Search?search={q:url}"),
        ),
        (
            "duckduckgo",
            "https://duckduckgo.com",
            Some("https://duckduckgo.com/?q={q:url}"),
        ),
        ("gmail", "https://mail.google.com", None),
        ("calendar", "https://calendar.google.com", None),
        ("chatgpt", "https://chatgpt.com", None),
        ("claude", "https://claude.ai", None),
    ]
    .into_iter()
    .map(|(n, h, s)| SiteEntry {
        name: n.to_string(),
        home_url: h.to_string(),
        search_url: s.map(String::from),
    })
    .collect()
}

pub fn builtin_folders() -> Vec<NamedTarget> {
    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        ("downloads", "Downloads"),
        ("desktop", "Desktop"),
        ("documents", "Documents"),
        ("pictures", "Pictures"),
        ("music", "Music"),
        ("videos", "Videos"),
    ]
    .into_iter()
    .map(|(k, folder)| NamedTarget {
        name: k.to_string(),
        target: profile.join(folder).to_string_lossy().into_owned(),
    })
    .collect()
}

pub fn settings_uri_table() -> &'static [(&'static str, &'static str)] {
    &[
        ("bluetooth", "ms-settings:bluetooth"),
        ("wifi", "ms-settings:network-wifi"),
        ("wi-fi", "ms-settings:network-wifi"),
        ("network", "ms-settings:network-status"),
        ("internet", "ms-settings:network-status"),
        ("sound", "ms-settings:sound"),
        ("audio", "ms-settings:sound"),
        ("volume mixer", "ms-settings:apps-volume"),
        ("display", "ms-settings:display"),
        ("screen", "ms-settings:display"),
        ("night light", "ms-settings:nightlight"),
        ("power", "ms-settings:powersleep"),
        ("battery", "ms-settings:batterysaver"),
        ("storage", "ms-settings:storagesense"),
        ("multitasking", "ms-settings:multitasking"),
        ("notifications", "ms-settings:notifications"),
        ("focus", "ms-settings:quiethours"),
        ("apps", "ms-settings:appsfeatures"),
        ("startup", "ms-settings:startupapps"),
        ("default apps", "ms-settings:defaultapps"),
        ("windows update", "ms-settings:windowsupdate"),
        ("update", "ms-settings:windowsupdate"),
        ("privacy", "ms-settings:privacy"),
        ("microphone", "ms-settings:privacy-microphone"),
        ("camera", "ms-settings:privacy-webcam"),
        ("keyboard", "ms-settings:keyboard"),
        ("mouse", "ms-settings:mousetouchpad"),
        ("time", "ms-settings:dateandtime"),
        ("date", "ms-settings:dateandtime"),
        ("language", "ms-settings:regionlanguage"),
        ("vpn", "ms-settings:network-vpn"),
        ("proxy", "ms-settings:network-proxy"),
        ("about", "ms-settings:about"),
        ("taskbar", "ms-settings:taskbar"),
        ("theme", "ms-settings:themes"),
        ("dark mode", "ms-settings:colors"),
        ("colors", "ms-settings:colors"),
        ("settings", "ms-settings:"),
    ]
}

pub fn parse_chromium_bookmarks_into(text: &str, out: &mut Vec<NamedTarget>, cap: usize) {
    let Some(root) = JsonParser::parse(text) else {
        return;
    };
    let Some(roots) = root.get("roots").and_then(JsonVal::as_obj) else {
        return;
    };
    for node in roots.values() {
        walk_bookmark_node(node, out, cap);
        if out.len() >= cap {
            break;
        }
    }
}

fn walk_bookmark_node(node: &JsonVal, out: &mut Vec<NamedTarget>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let node_type = node.get("type").and_then(JsonVal::as_str).unwrap_or("");
    if node_type == "url" {
        let name = node.get("name").and_then(JsonVal::as_str).unwrap_or("").trim();
        let url = node.get("url").and_then(JsonVal::as_str).unwrap_or("").trim();
        if !name.is_empty()
            && (url.starts_with("http://") || url.starts_with("https://"))
            && !out.iter().any(|b| b.name.eq_ignore_ascii_case(name))
        {
            out.push(NamedTarget {
                name: name.to_string(),
                target: url.to_string(),
            });
        }
        return;
    }
    if let Some(children) = node.get("children").and_then(JsonVal::as_arr) {
        for child in children {
            walk_bookmark_node(child, out, cap);
            if out.len() >= cap {
                break;
            }
        }
    }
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

pub fn parse_explorer_quick_access_json(text: &str) -> Vec<QuickAccessLink> {
    let Some(root) = JsonParser::parse(text) else {
        return Vec::new();
    };
    let Some(arr) = root.get("QuickAccessLinks").and_then(JsonVal::as_arr) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let name = item.get("Name").and_then(JsonVal::as_str).unwrap_or("").trim();
        let path = item.get("Path").and_then(JsonVal::as_str).unwrap_or("").trim();
        if !name.is_empty() && !path.is_empty() {
            out.push(QuickAccessLink {
                name: name.to_string(),
                path: path.to_string(),
            });
        }
    }
    out
}

/// Optional legacy Flow Launcher context — only instantiated when `launcher_backend = flow`.
#[derive(Clone, Debug)]
pub struct FlowContext {
    pub shell_kw: String,
    pub remind_kw: String,
    pub kill_kw: Option<String>,
    pub settings_kw: Option<String>,
    pub sys_kw: Option<String>,
    pub quick_access: Vec<QuickAccessLink>,
    settings_path: Option<PathBuf>,
    settings_mtime: Option<SystemTime>,
    explorer_path: Option<PathBuf>,
    explorer_mtime: Option<SystemTime>,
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
            settings_path: None,
            settings_mtime: None,
            explorer_path: None,
            explorer_mtime: None,
        }
    }
}

impl FlowContext {
    pub fn discover() -> Self {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let mut ctx = Self {
            settings_path: appdata
                .as_ref()
                .map(|d| d.join("FlowLauncher\\Settings\\Settings.json")),
            explorer_path: appdata.as_ref().map(|d| {
                d.join("FlowLauncher\\Settings\\Plugins\\Flow.Launcher.Plugin.Explorer\\Settings.json")
            }),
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
    }

    pub fn apply_flow_settings_json(&mut self, text: &str) {
        let Some(root) = JsonParser::parse(text) else {
            return;
        };
        let Some(plugins) = root
            .get("PluginSettings")
            .and_then(|ps| ps.get("Plugins"))
            .and_then(JsonVal::as_obj)
        else {
            return;
        };

        self.kill_kw = None;
        self.settings_kw = None;
        self.sys_kw = None;

        for plugin in plugins.values() {
            if plugin.get("Disabled").and_then(JsonVal::as_bool) == Some(true) {
                continue;
            }
            let Some(name) = plugin.get("Name").and_then(JsonVal::as_str) else {
                continue;
            };
            let first_kw = plugin
                .get("ActionKeywords")
                .and_then(JsonVal::as_arr)
                .and_then(|arr| arr.first())
                .and_then(JsonVal::as_str)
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
