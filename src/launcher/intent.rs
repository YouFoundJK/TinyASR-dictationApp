//! Deterministic 4-stage natural-language intent & slot resolution (zero LLM, < 0.05 ms).

use crate::math::try_eval_spoken_math;
use crate::phonetic::{DEFAULT_ENTITY_THRESHOLD, best_fuzzy_match};
use crate::win_util::{expand_env_vars, percent_encode_url};

use super::catalog::{Catalog, CommandRule, FlowContext, NamedTarget, SiteEntry, settings_uri_table};
use super::{ActionPlan, AlarmSpec, AlarmTime, DirectAction, NativeAction, RiskTier, SystemPowerOp};

// ---------------------------------------------------------------------------
// Stage 1: Global Conversational Filler Stripper
// ---------------------------------------------------------------------------

pub fn strip_conversational_fillers(input: &str) -> String {
    let mut s = input
        .trim()
        .trim_end_matches(|c: char| matches!(c, '.' | '!' | ',' | ';' | ':'))
        .trim()
        .to_string();

    loop {
        let lower = s.to_ascii_lowercase();
        let mut stripped = None;
        for lead in [
            "can you please ",
            "could you please ",
            "would you please ",
            "will you please ",
            "go ahead and ",
            "can you ",
            "could you ",
            "would you ",
            "will you ",
            "please ",
            "kindly ",
            "just ",
        ] {
            if lower.starts_with(lead) {
                stripped = Some(s[lead.len()..].trim().to_string());
                break;
            }
        }
        if let Some(next) = stripped {
            s = next;
        } else {
            break;
        }
    }

    loop {
        let lower = s.to_ascii_lowercase();
        let mut stripped = None;
        for tail in [" please", " for me", " right now"] {
            if lower.ends_with(tail) {
                let cut = s.len() - tail.len();
                let next = s[..cut].trim().to_string();
                if !next.is_empty() {
                    stripped = Some(next);
                    break;
                }
            }
        }
        if let Some(next) = stripped {
            s = next;
        } else {
            break;
        }
    }

    s
}

// ---------------------------------------------------------------------------
// Prefix Matching Helpers
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Direct Media & Volume Controls
// ---------------------------------------------------------------------------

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
        "next song" | "next track" | "skip song" | "skip track" => {
            return Some(DirectAction::MediaNext);
        }
        "previous song" | "previous track" | "prev track" | "last song" => {
            return Some(DirectAction::MediaPrev);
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

// ---------------------------------------------------------------------------
// Structured Alarm / Reminder / Timer Slot Parser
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
    let chars: Vec<char> = s.chars().collect();
    let mut fixed = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c == '.'
            && i > 0
            && i + 2 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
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

fn is_remind_intent_word(word: &str) -> bool {
    matches!(
        word,
        "remind" | "reminder" | "reminders" | "alarm" | "alarms" | "timer" | "timers"
    )
}

fn parse_clock_hm(tok: &str, am_pm: Option<&str>) -> Option<(u16, u16)> {
    let (base, suffix) = if let Some(b) = tok.strip_suffix("am") {
        (b, Some("am"))
    } else if let Some(b) = tok.strip_suffix("pm") {
        (b, Some("pm"))
    } else {
        (tok, am_pm)
    };
    let (h_str, m_str) = if let Some((h, m)) = base.split_once(':') {
        (h, m)
    } else if suffix.is_some() {
        (base, "0")
    } else {
        return None;
    };
    if h_str.is_empty()
        || !h_str.chars().all(|c| c.is_ascii_digit())
        || m_str.is_empty()
        || !m_str.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut h = h_str.parse::<u16>().ok()?;
    let m = m_str.parse::<u16>().ok()?;
    if m > 59 {
        return None;
    }
    match suffix {
        Some("am") => {
            if h < 1 || h > 12 {
                return None;
            }
            if h == 12 {
                h = 0;
            }
        }
        Some("pm") => {
            if h < 1 || h > 12 {
                return None;
            }
            if h != 12 {
                h += 12;
            }
        }
        _ => {
            if h > 23 {
                return None;
            }
        }
    }
    Some((h, m))
}

fn format_relative_summary(total_secs: u64) -> String {
    if total_secs >= 3600 && total_secs % 3600 == 0 {
        let hrs = total_secs / 3600;
        format!("in {hrs} {}", if hrs == 1 { "hour" } else { "hours" })
    } else if total_secs >= 60 && total_secs % 60 == 0 {
        let mins = total_secs / 60;
        format!("in {mins} {}", if mins == 1 { "minute" } else { "minutes" })
    } else {
        format!(
            "in {total_secs} {}",
            if total_secs == 1 { "second" } else { "seconds" }
        )
    }
}

fn find_alarm_time_span(words: &[&str]) -> Option<(usize, usize, AlarmTime, String)> {
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let lead_prep = matches!(w, "in" | "after" | "for" | "at" | "by");
        let n_idx = if lead_prep { i + 1 } else { i };
        if n_idx >= words.len() {
            break;
        }

        // Relative duration
        if matches!(w, "in" | "after" | "for") || !lead_prep {
            let num_tok = words[n_idx];
            if num_tok.chars().all(|c| c.is_ascii_digit())
                && n_idx + 1 < words.len()
                && let (Ok(n1), Some(u1)) = (num_tok.parse::<u64>(), parse_unit_to_seconds(words[n_idx + 1]))
            {
                let mut total_secs = n1.saturating_mul(u1);
                let mut end = n_idx + 2;
                if end + 2 < words.len()
                    && words[end] == "and"
                    && words[end + 1].chars().all(|c| c.is_ascii_digit())
                    && let (Ok(n2), Some(u2)) = (words[end + 1].parse::<u64>(), parse_unit_to_seconds(words[end + 2]))
                {
                    total_secs = total_secs.saturating_add(n2.saturating_mul(u2));
                    end += 3;
                }
                if end + 1 < words.len() && words[end] == "from" && words[end + 1] == "now" {
                    end += 2;
                }
                if total_secs > 0 {
                    let start = if matches!(w, "in" | "after" | "for") { i } else { n_idx };
                    return Some((
                        start,
                        end,
                        AlarmTime::RelativeSecs(total_secs),
                        format_relative_summary(total_secs),
                    ));
                }
            }
        }

        // Clock time
        if matches!(w, "at" | "for" | "by") || !lead_prep {
            let t_tok = words[n_idx];
            if n_idx + 1 < words.len()
                && matches!(words[n_idx + 1], "am" | "pm")
                && let Some((hour, minute)) = parse_clock_hm(t_tok, Some(words[n_idx + 1]))
            {
                let start = if matches!(w, "at" | "for" | "by") { i } else { n_idx };
                return Some((
                    start,
                    n_idx + 2,
                    AlarmTime::LocalClock { hour, minute },
                    format!("{t_tok} {}", words[n_idx + 1]),
                ));
            }
            if let Some((hour, minute)) = parse_clock_hm(t_tok, None) {
                let start = if matches!(w, "at" | "for" | "by") { i } else { n_idx };
                return Some((
                    start,
                    n_idx + 1,
                    AlarmTime::LocalClock { hour, minute },
                    t_tok.to_string(),
                ));
            }
        }

        i += 1;
    }
    None
}

fn strip_alarm_scaffolding(tokens: &[&str], fallback: &str) -> String {
    let mut skip = vec![false; tokens.len()];
    for idx in 0..tokens.len() {
        let w = tokens[idx];
        if is_remind_intent_word(w) {
            skip[idx] = true;
            if w == "remind" && idx + 1 < tokens.len() && tokens[idx + 1] == "me" {
                skip[idx + 1] = true;
            }
            let mut back = idx;
            while back > 0 {
                back -= 1;
                let prev = tokens[back];
                if matches!(
                    prev,
                    "set" | "add" | "create" | "make" | "put" | "start" | "schedule" | "a" | "an"
                        | "me" | "my" | "the"
                ) || (prev == "up" && back > 0 && tokens[back - 1] == "set")
                {
                    skip[back] = true;
                } else {
                    break;
                }
            }
        }
    }
    let mut kept: Vec<&str> = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| (!skip[i]).then_some(w))
        .collect();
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

pub fn parse_alarm_intent(spoken: &str) -> Option<(NativeAction, String)> {
    let norm = normalize_spoken_time_text(spoken);
    let words: Vec<&str> = norm
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '!' | '?'))
        .map(|s| s.trim_matches('.'))
        .filter(|s| !s.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }

    // Open Clock GUI app explicitly
    let joined = words.join(" ");
    if matches!(joined.as_str(), "open clock" | "launch clock" | "clock" | "open alarms") {
        return Some((NativeAction::OpenClockApp, "clock".to_string()));
    }

    // Strictly unambiguous intent words only (never "wake me up").
    if !words.iter().any(|w| is_remind_intent_word(w)) {
        return None;
    }

    let is_alarm = words
        .iter()
        .any(|w| matches!(*w, "alarm" | "alarms" | "timer" | "timers"));
    let default_noun = if words.iter().any(|w| matches!(*w, "alarm" | "alarms")) {
        "alarm"
    } else if words.iter().any(|w| matches!(*w, "timer" | "timers")) {
        "timer"
    } else {
        "reminder"
    };

    // Cancel / delete / clear intent
    if words
        .iter()
        .any(|w| matches!(*w, "cancel" | "delete" | "remove" | "clear" | "stop"))
        && find_alarm_time_span(&words).is_none()
    {
        let filter = if words.iter().any(|w| matches!(*w, "all" | "every")) {
            Some("all".to_string())
        } else {
            let task = strip_alarm_scaffolding(
                &words
                    .iter()
                    .copied()
                    .filter(|w| {
                        !matches!(*w, "cancel" | "delete" | "remove" | "clear" | "stop" | "my")
                    })
                    .collect::<Vec<_>>(),
                "",
            );
            (!task.is_empty()).then_some(task)
        };
        return Some((NativeAction::AlarmCancel { filter }, "remind list".to_string()));
    }

    // Schedule intent with explicit time span
    if let Some((start, end, time, summary_time)) = find_alarm_time_span(&words) {
        let mut remaining = Vec::with_capacity(words.len());
        remaining.extend_from_slice(&words[..start]);
        remaining.extend_from_slice(&words[end..]);
        let task = strip_alarm_scaffolding(&remaining, default_noun);
        let flow_query = format!("add {summary_time} to {task}");
        return Some((
            NativeAction::AlarmSchedule(AlarmSpec {
                time,
                is_alarm,
                task,
                summary_time,
            }),
            flow_query,
        ));
    }

    // List / view intent
    let has_list_cue = words.iter().any(|w| {
        matches!(
            *w,
            "show" | "list" | "view" | "my" | "all" | "check" | "what"
        )
    }) || (words.len() == 1 && matches!(words[0], "reminders" | "alarms" | "timers"));
    if has_list_cue {
        return Some((NativeAction::AlarmList, "list".to_string()));
    }

    None
}

pub(crate) fn sanitize_cwd_for_quotes(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.ends_with('\\') {
        format!("{trimmed}.")
    } else {
        trimmed.to_string()
    }
}

// ---------------------------------------------------------------------------
// Custom `[commands]` Rules
// ---------------------------------------------------------------------------

fn match_user_rules(rules: &[CommandRule], cleaned: &str) -> Option<(String, bool)> {
    if let Some(res) = match_rules_exact_or_param(rules, cleaned) {
        return Some(res);
    }
    if let Some(rest) =
        strip_prefix_word(cleaned, "open").or_else(|| strip_prefix_word(cleaned, "launch"))
    {
        return match_rules_exact_or_param(rules, rest.trim());
    }
    None
}

fn match_rules_exact_or_param(rules: &[CommandRule], cleaned: &str) -> Option<(String, bool)> {
    for rule in rules.iter().filter(|r| r.placeholder.is_none()) {
        if cleaned.eq_ignore_ascii_case(&rule.pattern_prefix) {
            return Some((rule.template.clone(), false));
        }
    }
    for rule in rules.iter().filter(|r| r.placeholder.is_some()) {
        if let Some(arg) = strip_prefix_word(cleaned, &rule.pattern_prefix) {
            let arg = arg.trim();
            if !arg.is_empty()
                && let Some(ph) = &rule.placeholder
            {
                let sub = if rule.url_encode_arg {
                    percent_encode_url(arg)
                } else {
                    arg.to_string()
                };
                return Some((rule.template.replace(ph.as_str(), &sub), false));
            }
        }
    }
    None
}

fn parse_template_to_plan(template: &str, flow_shell_kw: &str) -> ActionPlan {
    let t = template.trim();
    let (tier, body) = if let Some(rest) = t.strip_prefix("confirm:") {
        (RiskTier::Confirm, rest.trim())
    } else {
        (RiskTier::Safe, t)
    };

    if let Some(url) = body.strip_prefix("url:") {
        let url = url.trim().to_string();
        return ActionPlan {
            label: format!("Open {url}"),
            tier,
            action: NativeAction::OpenUrl { url: url.clone() },
            flow_query: url,
            rule_matched: true,
        };
    }
    if let Some(target) = body.strip_prefix("folder:").or_else(|| body.strip_prefix("path:")) {
        let path = expand_env_vars(target.trim());
        return ActionPlan {
            label: format!("Open {path}"),
            tier,
            action: NativeAction::OpenPath { path: path.clone() },
            flow_query: path,
            rule_matched: true,
        };
    }
    if let Some(app) = body.strip_prefix("app:") {
        let path = expand_env_vars(app.trim());
        return ActionPlan {
            label: format!("Launch {path}"),
            tier,
            action: NativeAction::OpenPath { path: path.clone() },
            flow_query: path,
            rule_matched: true,
        };
    }
    if let Some(target) = body.strip_prefix("kill:") {
        let target = target.trim().to_string();
        return ActionPlan {
            label: format!("Kill {target}"),
            tier: RiskTier::Confirm,
            action: NativeAction::KillProcess {
                target: target.clone(),
            },
            flow_query: format!("kill {target}"),
            rule_matched: true,
        };
    }
    if let Some(cmd) = body.strip_prefix("cmd:") {
        let cmd = cmd.trim().to_string();
        return ActionPlan {
            label: format!("Run {cmd}"),
            tier,
            action: NativeAction::RunShell { cmd: cmd.clone() },
            flow_query: format!("{flow_shell_kw} {cmd}"),
            rule_matched: true,
        };
    }
    if let Some(rest) = body.strip_prefix(flow_shell_kw) {
        let cmd = rest.trim().to_string();
        if !cmd.is_empty() {
            return ActionPlan {
                label: format!("Run {cmd}"),
                tier,
                action: NativeAction::RunShell { cmd: cmd.clone() },
                flow_query: body.to_string(),
                rule_matched: true,
            };
        }
    }
    ActionPlan {
        label: body.to_string(),
        tier,
        action: NativeAction::FlowOnly {
            query: body.to_string(),
        },
        flow_query: body.to_string(),
        rule_matched: true,
    }
}

// ---------------------------------------------------------------------------
// Bidirectional Web Search & Catalog Matching Helpers
// ---------------------------------------------------------------------------

fn find_site_fuzzy<'a>(sites: &'a [SiteEntry], query: &str, searchable_only: bool) -> Option<&'a SiteEntry> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if let Some(s) = sites.iter().find(|s| {
        (!searchable_only || s.search_url.is_some()) && s.name.eq_ignore_ascii_case(q)
    }) {
        return Some(s);
    }
    let names: Vec<String> = sites
        .iter()
        .filter(|s| !searchable_only || s.search_url.is_some())
        .map(|s| s.name.clone())
        .collect();
    let matched = best_fuzzy_match(q, &names, DEFAULT_ENTITY_THRESHOLD)?;
    sites
        .iter()
        .find(|s| (!searchable_only || s.search_url.is_some()) && s.name.eq_ignore_ascii_case(matched))
}

fn find_named_target<'a>(items: &'a [NamedTarget], query: &str, exact_only: bool) -> Option<&'a NamedTarget> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if let Some(hit) = items.iter().find(|t| t.name.eq_ignore_ascii_case(q)) {
        return Some(hit);
    }
    if exact_only {
        return None;
    }
    let names: Vec<String> = items.iter().map(|t| t.name.clone()).collect();
    let matched = best_fuzzy_match(q, &names, DEFAULT_ENTITY_THRESHOLD)?;
    items.iter().find(|t| t.name.eq_ignore_ascii_case(matched))
}

fn build_site_search_plan(site: &SiteEntry, query: &str) -> ActionPlan {
    let encoded = percent_encode_url(query);
    let url = site
        .search_url
        .as_deref()
        .unwrap_or(&site.home_url)
        .replace("{q:url}", &encoded)
        .replace("{q}", &encoded);
    ActionPlan {
        label: format!("Search {} for \"{}\"", site.name, query),
        tier: RiskTier::Safe,
        action: NativeAction::OpenUrl { url },
        flow_query: format!("{} {query}", site.name),
        rule_matched: true,
    }
}

fn try_parse_web_search(cleaned: &str, catalog: &Catalog) -> Option<ActionPlan> {
    let mut sorted_sites: Vec<&SiteEntry> =
        catalog.sites.iter().filter(|s| s.search_url.is_some()).collect();
    sorted_sites.sort_by_key(|s| std::cmp::Reverse(s.name.len()));

    // Pattern A (Query-first): `(search|look up|find) [for] <query> (on|in) <site>`
    let search_tail = strip_prefix_phrase(cleaned, &["search", "for"])
        .or_else(|| strip_prefix_word(cleaned, "search"))
        .or_else(|| strip_prefix_phrase(cleaned, &["look", "up"]))
        .or_else(|| strip_prefix_phrase(cleaned, &["find", "for"]))
        .or_else(|| strip_prefix_word(cleaned, "find"));

    if let Some(tail) = search_tail {
        let lower = tail.to_ascii_lowercase();
        for sep in [" on ", " in "] {
            if let Some(pos) = lower.rfind(sep) {
                let q = tail[..pos].trim();
                let site_raw = tail[pos + sep.len()..].trim();
                if !q.is_empty()
                    && !site_raw.is_empty()
                    && let Some(site) = find_site_fuzzy(&catalog.sites, site_raw, true)
                {
                    return Some(build_site_search_plan(site, q));
                }
            }
        }

        // Pattern B (Site-first with verb): `(search|look up|find) <site> [for] <query>`
        for site in &sorted_sites {
            if let Some(after_site) = strip_prefix_word(tail, &site.name) {
                let q = strip_prefix_word(after_site, "for")
                    .unwrap_or(after_site)
                    .trim();
                if !q.is_empty() {
                    return Some(build_site_search_plan(site, q));
                }
            }
        }

        // Generic default search: `(search|look up|search for) <query>`
        let q = strip_prefix_phrase(tail, &["the", "web", "for"])
            .or_else(|| strip_prefix_phrase(tail, &["web", "for"]))
            .unwrap_or(tail)
            .trim();
        if !q.is_empty()
            && let Some(google) = find_site_fuzzy(&catalog.sites, "google", true)
        {
            return Some(build_site_search_plan(google, q));
        }
    }

    // Pattern C (Site-first shorthand): `<exact_searchable_site> <query>`
    for site in &sorted_sites {
        if let Some(after_site) = strip_prefix_word(cleaned, &site.name) {
            let q = after_site.trim();
            if !q.is_empty() {
                return Some(build_site_search_plan(site, q));
            }
        }
    }

    None
}

fn try_parse_system_power(cleaned: &str, sys_kw: Option<&str>) -> Option<ActionPlan> {
    let norm = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let op = match norm.as_str() {
        "shutdown"
        | "shut down"
        | "shut down pc"
        | "shut down computer"
        | "shut down laptop"
        | "power off"
        | "turn off pc"
        | "turn off computer"
        | "turn off laptop" => SystemPowerOp::Shutdown,
        "restart"
        | "reboot"
        | "restart pc"
        | "restart computer"
        | "restart laptop"
        | "reboot pc"
        | "reboot computer"
        | "reboot laptop" => SystemPowerOp::Restart,
        "sleep"
        | "sleep pc"
        | "sleep computer"
        | "sleep laptop"
        | "put to sleep"
        | "put pc to sleep"
        | "put computer to sleep"
        | "put laptop to sleep"
        | "go to sleep" => SystemPowerOp::Sleep,
        "hibernate" | "hibernate pc" | "hibernate computer" | "hibernate laptop" => {
            SystemPowerOp::Hibernate
        }
        "lock" | "lock screen" | "lock pc" | "lock computer" | "lock laptop" => {
            SystemPowerOp::Lock
        }
        "logoff" | "log off" | "log out" | "logout" | "sign out" | "sign off" => {
            SystemPowerOp::Logoff
        }
        "empty recycle bin" | "empty trash" | "clear recycle bin" => {
            SystemPowerOp::EmptyRecycleBin
        }
        _ => return None,
    };
    let flow_query = match sys_kw {
        Some(kw) if !kw.is_empty() => format!("{kw} {}", op.flow_keyword()),
        _ => op.flow_keyword().to_string(),
    };
    Some(ActionPlan {
        label: op.display_label().to_string(),
        tier: op.risk_tier(),
        action: NativeAction::SystemPower(op),
        flow_query,
        rule_matched: true,
    })
}

fn try_parse_windows_settings(cleaned: &str, flow_settings_kw: Option<&str>) -> Option<ActionPlan> {
    let raw_topic = strip_prefix_word(cleaned, "settings").or_else(|| {
        let lower = cleaned.to_ascii_lowercase();
        if let Some(prefix) = lower.strip_suffix(" settings") {
            let trimmed = cleaned[..prefix.len()].trim();
            let stripped = strip_prefix_word(trimmed, "open")
                .or_else(|| strip_prefix_word(trimmed, "launch"))
                .unwrap_or(trimmed);
            (!stripped.is_empty()).then_some(stripped)
        } else {
            None
        }
    })?;
    let topic = raw_topic.trim();
    if topic.is_empty() {
        return None;
    }
    let table = settings_uri_table();
    let names: Vec<String> = table.iter().map(|(k, _)| (*k).to_string()).collect();
    let matched_key = best_fuzzy_match(topic, &names, DEFAULT_ENTITY_THRESHOLD)?;
    let (_, uri) = table.iter().find(|(k, _)| k.eq_ignore_ascii_case(matched_key))?;
    let flow_query = match flow_settings_kw {
        Some(kw) if !kw.is_empty() => format!("{kw} {matched_key}"),
        _ => format!("settings {matched_key}"),
    };
    Some(ActionPlan {
        label: format!("Settings: {matched_key}"),
        tier: RiskTier::Safe,
        action: NativeAction::OpenUrl {
            url: (*uri).to_string(),
        },
        flow_query,
        rule_matched: true,
    })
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

fn is_safe_tool_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

// ---------------------------------------------------------------------------
// Stage 2: Main Unified Resolver
// ---------------------------------------------------------------------------

pub fn resolve_action(
    spoken_cmd: &str,
    catalog: &Catalog,
    flow_ctx: Option<&FlowContext>,
    cwd_provider: &mut dyn FnMut() -> Option<String>,
) -> Result<ActionPlan, String> {
    let cleaned = strip_conversational_fillers(spoken_cmd);
    if cleaned.is_empty() {
        return Ok(ActionPlan {
            label: String::new(),
            tier: RiskTier::Safe,
            action: NativeAction::Unmatched {
                query: String::new(),
            },
            flow_query: String::new(),
            rule_matched: false,
        });
    }

    let flow_shell_kw = flow_ctx.map_or(">", |c| c.shell_kw.as_str());
    let flow_remind_kw = flow_ctx.map_or("remind", |c| c.remind_kw.as_str());
    let lower = cleaned.to_ascii_lowercase();

    // 1. TTS stop
    if matches!(
        lower.as_str(),
        "stop" | "stop talking" | "stop speaking" | "be quiet" | "quiet" | "shut up"
    ) {
        return Ok(ActionPlan {
            label: "Stop speaking".to_string(),
            tier: RiskTier::Safe,
            action: NativeAction::StopTts,
            flow_query: String::new(),
            rule_matched: true,
        });
    }

    // 2. Direct media & volume
    if let Some(da) = detect_direct_action(&cleaned) {
        return Ok(ActionPlan {
            label: match da {
                DirectAction::VolumeUp(s) => format!("Volume +{}%", s * 2),
                DirectAction::VolumeDown(s) => format!("Volume -{}%", s * 2),
                DirectAction::VolumeMute => "Mute / Unmute".to_string(),
                DirectAction::MediaPlayPause => "Play / Pause".to_string(),
                DirectAction::MediaNext => "Next track".to_string(),
                DirectAction::MediaPrev => "Previous track".to_string(),
            },
            tier: RiskTier::Safe,
            action: NativeAction::DirectMedia(da),
            flow_query: String::new(),
            rule_matched: true,
        });
    }

    // 3. User `[commands]` rules (highest priority after instant media/TTS stop)
    if let Some((mut template, _)) = match_user_rules(&catalog.user_rules, &cleaned) {
        if template.contains("{cwd}") {
            let cwd = cwd_provider().ok_or_else(|| {
                "No active File Explorer folder found for {cwd} command.".to_string()
            })?;
            template = template.replace("{cwd}", &sanitize_cwd_for_quotes(&cwd));
        }
        return Ok(parse_template_to_plan(&template, flow_shell_kw));
    }

    // 4. Local LLM intents (on-demand HTTP to localhost:39090)
    if let Some(prompt) =
        strip_prefix_word(&cleaned, "ask").or_else(|| strip_prefix_word(&cleaned, "question"))
    {
        let prompt = prompt.trim();
        if !prompt.is_empty() {
            return Ok(ActionPlan {
                label: format!("Ask: {prompt}"),
                tier: RiskTier::Safe,
                action: NativeAction::LlmAsk {
                    prompt: prompt.to_string(),
                },
                flow_query: String::new(),
                rule_matched: true,
            });
        }
    }
    let transform_instruction = match lower.as_str() {
        "fix grammar" | "fix spelling" | "proofread" => {
            Some("Fix grammar, spelling, and punctuation. Preserve meaning and tone. Return only the rewritten text.")
        }
        "make concise" | "shorten selection" | "tighten this" => {
            Some("Rewrite the text to be concise and clear. Return only the rewritten text.")
        }
        "summarize selection" | "summarize this" => {
            Some("Summarize the text clearly in 1 to 2 sentences. Return only the summary.")
        }
        _ => None,
    };
    if let Some(inst) = transform_instruction {
        return Ok(ActionPlan {
            label: "Rewrite selection".to_string(),
            tier: RiskTier::Safe,
            action: NativeAction::LlmTransformSelection {
                instruction: inst.to_string(),
            },
            flow_query: String::new(),
            rule_matched: true,
        });
    }
    if let Some(custom) = strip_prefix_phrase(&cleaned, &["rewrite", "selection"]) {
        let inst = if custom.trim().is_empty() {
            "Improve clarity and grammar. Return only the rewritten text."
        } else {
            custom.trim()
        };
        return Ok(ActionPlan {
            label: "Rewrite selection".to_string(),
            tier: RiskTier::Safe,
            action: NativeAction::LlmTransformSelection {
                instruction: inst.to_string(),
            },
            flow_query: String::new(),
            rule_matched: true,
        });
    }

    // 5. Alarms / Reminders / Timers
    if let Some((action, flow_suffix)) = parse_alarm_intent(&cleaned) {
        let label = match &action {
            NativeAction::AlarmSchedule(s) => {
                let kind = if s.is_alarm { "Alarm" } else { "Reminder" };
                format!("{kind} {} — {}", s.summary_time, s.task)
            }
            NativeAction::AlarmList => "List alarms & reminders".to_string(),
            NativeAction::AlarmCancel { filter: Some(f) } => format!("Cancel alarm ({f})"),
            NativeAction::AlarmCancel { filter: None } => "Cancel latest alarm".to_string(),
            NativeAction::OpenClockApp => "Open Clock".to_string(),
            _ => "Alarm".to_string(),
        };
        let flow_query = if matches!(action, NativeAction::OpenClockApp) {
            "clock".to_string()
        } else {
            format!("{flow_remind_kw} {flow_suffix}")
        };
        return Ok(ActionPlan {
            label,
            tier: RiskTier::Safe,
            action,
            flow_query,
            rule_matched: true,
        });
    }

    // 6. Local clock query & quick arithmetic
    if matches!(
        lower.as_str(),
        "what time is it" | "what's the time" | "tell me the time" | "current time" | "time"
    ) {
        return Ok(ActionPlan {
            label: "Current time".to_string(),
            tier: RiskTier::Safe,
            action: NativeAction::ReadClock,
            flow_query: String::new(),
            rule_matched: true,
        });
    }
    if let Some((expr, value)) = try_eval_spoken_math(&cleaned) {
        return Ok(ActionPlan {
            label: format!("{expr} = {value}"),
            tier: RiskTier::Safe,
            action: NativeAction::CopyMath { expr, value },
            flow_query: String::new(),
            rule_matched: true,
        });
    }

    // 7. Active File Explorer `{cwd}` `"here"` intent
    if let Some(tool_raw) = strip_here_suffix(&cleaned) {
        let stripped = strip_prefix_word(tool_raw, "open")
            .or_else(|| strip_prefix_word(tool_raw, "launch"))
            .unwrap_or(tool_raw)
            .trim();
        let tool_lower = stripped.to_ascii_lowercase();
        let cmd_for_cwd = match tool_lower.as_str() {
            "vscode" | "vs code" => Some("code".to_string()),
            "terminal" | "powershell" | "cmd" | "windows terminal" => Some("__WT__".to_string()),
            _ if is_safe_tool_token(&tool_lower) => Some(tool_lower),
            _ => None,
        };
        if let Some(tool) = cmd_for_cwd {
            let raw_cwd = cwd_provider().ok_or_else(|| {
                "No active File Explorer folder found for 'here' command.".to_string()
            })?;
            let cwd = sanitize_cwd_for_quotes(&raw_cwd);
            let (program, args, flow_query, label) = if tool == "__WT__" {
                (
                    "wt.exe".to_string(),
                    vec!["-d".to_string(), cwd.clone()],
                    format!("{flow_shell_kw} wt -d \"{cwd}\""),
                    format!("Terminal in {cwd}"),
                )
            } else {
                (
                    tool.clone(),
                    vec![cwd.clone()],
                    format!("{flow_shell_kw} {tool} \"{cwd}\""),
                    format!("{tool} in {cwd}"),
                )
            };
            return Ok(ActionPlan {
                label,
                tier: RiskTier::Safe,
                action: NativeAction::SpawnTool {
                    program,
                    args,
                    cwd: Some(cwd),
                },
                flow_query,
                rule_matched: true,
            });
        }
    }

    // 8. SSH host intent
    if let Some(target) = strip_prefix_word(&cleaned, "ssh") {
        let target = target.trim();
        if !target.is_empty() {
            let matched = best_fuzzy_match(target, &catalog.ssh_hosts, DEFAULT_ENTITY_THRESHOLD)
                .map(String::from)
                .unwrap_or_else(|| target.to_ascii_lowercase());
            return Ok(ActionPlan {
                label: format!("SSH {matched}"),
                tier: RiskTier::Safe,
                action: NativeAction::OpenSsh {
                    host: matched.clone(),
                },
                flow_query: format!("{flow_shell_kw} ssh {matched}"),
                rule_matched: true,
            });
        }
    }

    // 9. Explicit folder / app intent
    if let Some(target) = strip_prefix_phrase(&cleaned, &["open", "folder"])
        .or_else(|| strip_prefix_phrase(&cleaned, &["launch", "folder"]))
        .or_else(|| strip_prefix_word(&cleaned, "folder"))
        .or_else(|| strip_prefix_word(&cleaned, "explorer"))
    {
        if let Some(f) = find_named_target(&catalog.folders, target, false) {
            return Ok(ActionPlan {
                label: format!("Folder: {}", f.name),
                tier: RiskTier::Safe,
                action: NativeAction::OpenPath {
                    path: f.target.clone(),
                },
                flow_query: f.target.clone(),
                rule_matched: true,
            });
        }
        if let Some(fc) = flow_ctx {
            let qa_names: Vec<String> = fc.quick_access.iter().map(|q| q.name.clone()).collect();
            if let Some(m) = best_fuzzy_match(target, &qa_names, DEFAULT_ENTITY_THRESHOLD)
                && let Some(qa) = fc.quick_access.iter().find(|q| q.name.eq_ignore_ascii_case(m))
            {
                return Ok(ActionPlan {
                    label: format!("Folder: {}", qa.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenPath {
                        path: qa.path.clone(),
                    },
                    flow_query: qa.name.clone(),
                    rule_matched: true,
                });
            }
        }
    }
    if let Some(target) = strip_prefix_phrase(&cleaned, &["open", "app"])
        .or_else(|| strip_prefix_phrase(&cleaned, &["launch", "app"]))
        && let Some(app) = find_named_target(&catalog.apps, target, false)
    {
        return Ok(ActionPlan {
            label: format!("Launch {}", app.name),
            tier: RiskTier::Safe,
            action: NativeAction::OpenPath {
                path: app.target.clone(),
            },
            flow_query: app.name.clone(),
            rule_matched: true,
        });
    }

    // 10. Windows Settings (check before generic `open <target>` so "open bluetooth settings" works)
    if let Some(plan) = try_parse_windows_settings(
        &cleaned,
        flow_ctx.and_then(|c| c.settings_kw.as_deref()),
    ) {
        return Ok(plan);
    }

    // 11. Bidirectional Web Search
    if let Some(plan) = try_parse_web_search(&cleaned, catalog) {
        return Ok(plan);
    }

    // 12. Direct Open / Launch / Go To across `[apps]`, `[folders]`, `[sites]`, `bookmarks`
    let open_target = strip_prefix_word(&cleaned, "open")
        .or_else(|| strip_prefix_word(&cleaned, "launch"))
        .or_else(|| strip_prefix_phrase(&cleaned, &["go", "to"]));
    if let Some(raw_target) = open_target {
        let target = raw_target.trim();
        if !target.is_empty() {
            // Exact pass first across all catalogs
            if let Some(app) = find_named_target(&catalog.apps, target, true) {
                return Ok(ActionPlan {
                    label: format!("Launch {}", app.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenPath {
                        path: app.target.clone(),
                    },
                    flow_query: app.name.clone(),
                    rule_matched: true,
                });
            }
            if let Some(folder) = find_named_target(&catalog.folders, target, true) {
                return Ok(ActionPlan {
                    label: format!("Folder: {}", folder.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenPath {
                        path: folder.target.clone(),
                    },
                    flow_query: folder.target.clone(),
                    rule_matched: true,
                });
            }
            if let Some(site) = catalog
                .sites
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(target))
            {
                return Ok(ActionPlan {
                    label: format!("Open {}", site.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenUrl {
                        url: site.home_url.clone(),
                    },
                    flow_query: site.home_url.clone(),
                    rule_matched: true,
                });
            }
            if let Some(bm) = find_named_target(&catalog.bookmarks, target, true) {
                return Ok(ActionPlan {
                    label: format!("Bookmark: {}", bm.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenUrl {
                        url: bm.target.clone(),
                    },
                    flow_query: bm.target.clone(),
                    rule_matched: true,
                });
            }

            // Fuzzy pass (closed explicit catalogs only!)
            if let Some(app) = find_named_target(&catalog.apps, target, false) {
                return Ok(ActionPlan {
                    label: format!("Launch {}", app.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenPath {
                        path: app.target.clone(),
                    },
                    flow_query: app.name.clone(),
                    rule_matched: true,
                });
            }
            if let Some(site) = find_site_fuzzy(&catalog.sites, target, false) {
                return Ok(ActionPlan {
                    label: format!("Open {}", site.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenUrl {
                        url: site.home_url.clone(),
                    },
                    flow_query: site.home_url.clone(),
                    rule_matched: true,
                });
            }
            if let Some(bm) = find_named_target(&catalog.bookmarks, target, false) {
                return Ok(ActionPlan {
                    label: format!("Bookmark: {}", bm.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenUrl {
                        url: bm.target.clone(),
                    },
                    flow_query: bm.target.clone(),
                    rule_matched: true,
                });
            }
            if let Some(folder) = find_named_target(&catalog.folders, target, false) {
                return Ok(ActionPlan {
                    label: format!("Folder: {}", folder.name),
                    tier: RiskTier::Safe,
                    action: NativeAction::OpenPath {
                        path: folder.target.clone(),
                    },
                    flow_query: folder.target.clone(),
                    rule_matched: true,
                });
            }
        }
    }

    // Bare exact site/app name (super handy in Alt+S keyboard palette!)
    if let Some(site) = catalog
        .sites
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&cleaned))
    {
        return Ok(ActionPlan {
            label: format!("Open {}", site.name),
            tier: RiskTier::Safe,
            action: NativeAction::OpenUrl {
                url: site.home_url.clone(),
            },
            flow_query: site.home_url.clone(),
            rule_matched: true,
        });
    }
    if let Some(app) = find_named_target(&catalog.apps, &cleaned, true) {
        return Ok(ActionPlan {
            label: format!("Launch {}", app.name),
            tier: RiskTier::Safe,
            action: NativeAction::OpenPath {
                path: app.target.clone(),
            },
            flow_query: app.name.clone(),
            rule_matched: true,
        });
    }

    // 13. Process Killer (Tier B — always requires confirmation)
    if let Some(app) = strip_prefix_phrase(&cleaned, &["force", "close"])
        .or_else(|| strip_prefix_word(&cleaned, "kill"))
    {
        let app = app.trim();
        if !app.is_empty() {
            let kill_kw = flow_ctx
                .and_then(|c| c.kill_kw.as_deref())
                .unwrap_or("kill");
            return Ok(ActionPlan {
                label: format!("Kill {app}"),
                tier: RiskTier::Confirm,
                action: NativeAction::KillProcess {
                    target: app.to_string(),
                },
                flow_query: format!("{kill_kw} {app}"),
                rule_matched: true,
            });
        }
    }

    // 14. System Power / Session commands
    if let Some(plan) = try_parse_system_power(
        &cleaned,
        flow_ctx.and_then(|c| c.sys_kw.as_deref()),
    ) {
        return Ok(plan);
    }

    // 15. Raw shell commands (Tier B — always requires confirmation)
    if let Some(cmd) =
        strip_prefix_word(&cleaned, "run").or_else(|| strip_prefix_word(&cleaned, "shell"))
    {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            return Ok(ActionPlan {
                label: format!("Run {cmd}"),
                tier: RiskTier::Confirm,
                action: NativeAction::RunShell {
                    cmd: cmd.to_string(),
                },
                flow_query: format!("{flow_shell_kw} {cmd}"),
                rule_matched: true,
            });
        }
    }
    if let Some(cmd) = strip_prefix_word(&cleaned, "terminal") {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            return Ok(ActionPlan {
                label: format!("Terminal: {cmd}"),
                tier: RiskTier::Confirm,
                action: NativeAction::RunShell {
                    cmd: format!("wt.exe {cmd}"),
                },
                flow_query: format!("{flow_shell_kw} wt {cmd}"),
                rule_matched: true,
            });
        }
    }

    // 16. Unmatched (Flow backend forwards to Flow search; Native backend reports clean error)
    Ok(ActionPlan {
        label: cleaned.clone(),
        tier: RiskTier::Safe,
        action: NativeAction::Unmatched {
            query: cleaned.clone(),
        },
        flow_query: cleaned,
        rule_matched: false,
    })
}
