//! Zero-RAM, instant (<0.1 ms) rule-based post-processor for dictated text.
//!
//! Handles chainable voice commands (bullets, numbered/auto-incremented lists,
//! checklists, line/paragraph breaks, punctuation overrides, quotes/parens),
//! standalone filler removal, duplicate-word collapse, and "scratch that".
//!
//! Intentionally avoids common everyday words like "task" to prevent false triggers.

#[cfg(test)]
pub fn format_text(input: &str) -> String {
    format_text_with_context(input, true)
}

pub fn format_text_with_context(input: &str, capitalize_start: bool) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let cleaned = cleanup_fillers_and_stutters(trimmed);
    let applied = apply_voice_commands(&cleaned);
    let cased = polish_spacing_and_casing(&applied, capitalize_start);
    cased.trim_matches([' ', '\t', '\r']).to_string()
}

/// Lowercases a single-initial-capital leading word when continuing an open mid-sentence clause,
/// while preserving `"I"` / `"I'm"` / `"I've"` / `"I'll"` / `"I'd"` and multi-uppercase acronyms.
pub fn lowercase_continuation_lead(s: &mut String) {
    let trimmed_len = s.len() - s.trim_start().len();
    let rest = &s[trimmed_len..];
    let first_token = rest
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | ';' | ':' | '!' | '?'))
        .next()
        .unwrap_or("");
    if first_token.is_empty() {
        return;
    }
    let mut chars = first_token.chars();
    let Some(first) = chars.next() else {
        return;
    };
    if !first.is_ascii_uppercase() {
        return;
    }
    let bare = first_token.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '\'');
    if matches!(bare, "I" | "I'm" | "I've" | "I'll" | "I'd") {
        return;
    }
    if chars.any(|c| c.is_ascii_uppercase()) {
        return;
    }
    let lower = first.to_ascii_lowercase();
    s.replace_range(trimmed_len..trimmed_len + first.len_utf8(), &lower.to_string());
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\''
}

fn cleanup_fillers_and_stutters(input: &str) -> String {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::with_capacity(tokens.len());
    let mut prev_bare: Option<String> = None;

    for tok in tokens {
        let bare = tok
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();

        // Skip standalone filler words.
        if matches!(bare.as_str(), "um" | "uh" | "erm" | "hmm") {
            continue;
        }

        // Collapse immediate stutter duplicates (e.g. "the the", "I I"), except "dot" (for "dot dot dot").
        if !bare.is_empty()
            && bare != "dot"
            && bare.chars().all(|c| c.is_ascii_alphabetic())
            && prev_bare.as_deref() == Some(bare.as_str())
        {
            // Keep trailing punctuation from the second token if the first had none.
            if let Some(last) = out.last_mut()
                && !last.ends_with(['.', ',', '?', '!', ':', ';'])
                && tok.ends_with(['.', ',', '?', '!', ':', ';'])
            {
                *last = tok;
            }
            continue;
        }

        prev_bare = if tok.ends_with(['.', '?', '!']) {
            None
        } else if !bare.is_empty() {
            Some(bare)
        } else {
            None
        };
        out.push(tok);
    }

    out.join(" ")
}

fn parse_number_word(w: &str) -> Option<u32> {
    match w {
        "one" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        "eleven" => Some(11),
        "twelve" => Some(12),
        "thirteen" => Some(13),
        "fourteen" => Some(14),
        "fifteen" => Some(15),
        "sixteen" => Some(16),
        "seventeen" => Some(17),
        "eighteen" => Some(18),
        "nineteen" => Some(19),
        "twenty" => Some(20),
        other => other.parse::<u32>().ok().filter(|&n| (1..=99).contains(&n)),
    }
}

/// Tries to match `phrase` (case-insensitive, ASCII words) at the start of `s`,
/// ensuring a word boundary at the end. Returns the byte length consumed, including
/// any single trailing punctuation mark (`,`, `.`, `:`, `;`) and horizontal whitespace.
fn match_phrase<'a>(s: &'a str, phrase: &str) -> Option<usize> {
    if s.len() < phrase.len() {
        return None;
    }
    let slice = s.get(..phrase.len())?;
    if !slice.eq_ignore_ascii_case(phrase) {
        return None;
    }
    let rest = &s[phrase.len()..];
    if let Some(next_ch) = rest.chars().next()
        && is_word_char(next_ch)
    {
        return None;
    }

    let mut consumed = phrase.len();
    let mut after = &s[consumed..];
    if let Some(ch) = after.chars().next()
        && matches!(ch, ',' | '.' | ':' | ';')
    {
        consumed += ch.len_utf8();
        after = &s[consumed..];
    }
    while let Some(ch) = after.chars().next() {
        if ch == ' ' || ch == '\t' {
            consumed += ch.len_utf8();
            after = &s[consumed..];
        } else {
            break;
        }
    }
    Some(consumed)
}

/// Matches numbered list commands like "number one", "number, one", "number-1",
/// "item 2", "point three", "no. 1", "#1".
fn match_numbered_item(s: &str) -> Option<(u32, usize)> {
    for prefix in ["number", "item", "point", "no.", "no", "#"] {
        if s.len() <= prefix.len() {
            continue;
        }
        let Some(head) = s.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        // Require a separator after the prefix (space, comma, colon, hyphen, etc.).
        let after_prefix = &s[prefix.len()..];
        let mut sep_len = 0usize;
        if prefix == "#" {
            for ch in after_prefix.chars() {
                if ch == ' ' || ch == '\t' {
                    sep_len += ch.len_utf8();
                } else {
                    break;
                }
            }
        } else {
            let Some(first_sep) = after_prefix.chars().next() else {
                continue;
            };
            if is_word_char(first_sep) {
                continue;
            }
            for ch in after_prefix.chars() {
                if matches!(ch, ' ' | '\t' | ',' | '.' | ':' | ';' | '-') {
                    sep_len += ch.len_utf8();
                } else {
                    break;
                }
            }
            if sep_len == 0 {
                continue;
            }
        }

        let rest = &after_prefix[sep_len..];
        let word_end = rest
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(rest.len());
        if word_end == 0 {
            continue;
        }
        let num_word = rest[..word_end].to_ascii_lowercase();
        let Some(n) = parse_number_word(&num_word) else {
            continue;
        };

        let mut consumed = prefix.len() + sep_len + word_end;
        let mut after = &s[consumed..];
        while let Some(ch) = after.chars().next() {
            if matches!(ch, ',' | '.' | ':' | ';') {
                consumed += ch.len_utf8();
                after = &s[consumed..];
            } else {
                break;
            }
        }
        while let Some(ch) = after.chars().next() {
            if ch == ' ' || ch == '\t' {
                consumed += ch.len_utf8();
                after = &s[consumed..];
            } else {
                break;
            }
        }
        return Some((n, consumed));
    }
    None
}

fn trim_trailing_separator_for_break(out: &mut String) {
    while out.ends_with([' ', '\t', ',']) {
        out.pop();
    }
}

fn drop_last_phrase(out: &mut String) {
    // Trim trailing spaces and commas before "scratch that".
    while out.ends_with([' ', '\t', ',']) {
        out.pop();
    }
    // Find the nearest sentence/line boundary and cut after it.
    let cut = out
        .char_indices()
        .rev()
        .find(|&(_, c)| matches!(c, '\n' | '.' | '?' | '!'))
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    out.truncate(cut);
    if out.ends_with(['.', '?', '!']) {
        out.push(' ');
    }
}

fn apply_voice_commands(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut list_counter: u32 = 0;

    while i < input.len() {
        let rest = &input[i..];

        // Only evaluate commands at the start of the string or after a non-word character.
        let at_boundary = i == 0
            || input[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !is_word_char(c));

        if at_boundary {
            if let Some(len) = match_phrase(rest, "scratch that") {
                drop_last_phrase(&mut out);
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "new paragraph")
                .or_else(|| match_phrase(rest, "newparagraph"))
                .or_else(|| match_phrase(rest, "paragraph break"))
            {
                trim_trailing_separator_for_break(&mut out);
                if !out.ends_with("\n\n") {
                    if out.ends_with('\n') {
                        out.push('\n');
                    } else {
                        out.push_str("\n\n");
                    }
                }
                list_counter = 0;
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "new line")
                .or_else(|| match_phrase(rest, "newline"))
                .or_else(|| match_phrase(rest, "new-line"))
                .or_else(|| match_phrase(rest, "next line"))
                .or_else(|| match_phrase(rest, "line break"))
                .or_else(|| match_phrase(rest, "linebreak"))
            {
                trim_trailing_separator_for_break(&mut out);
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "bullet point")
                .or_else(|| match_phrase(rest, "bulletpoint"))
                .or_else(|| match_phrase(rest, "bullet-point"))
                .or_else(|| match_phrase(rest, "new bullet"))
            {
                trim_trailing_separator_for_break(&mut out);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("- ");
                list_counter = 0;
                i += len;
                continue;
            }
            // Deliberately excludes everyday words like "task" and "to do" / "todo".
            if let Some(len) = match_phrase(rest, "checkbox")
                .or_else(|| match_phrase(rest, "checklist"))
            {
                trim_trailing_separator_for_break(&mut out);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("- [ ] ");
                list_counter = 0;
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "next item")
                .or_else(|| match_phrase(rest, "next point"))
                .or_else(|| match_phrase(rest, "next number"))
            {
                trim_trailing_separator_for_break(&mut out);
                list_counter += 1;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&format!("{list_counter}. "));
                i += len;
                continue;
            }
            if let Some((n, len)) = match_numbered_item(rest) {
                trim_trailing_separator_for_break(&mut out);
                list_counter = n;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&format!("{n}. "));
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "question mark") {
                trim_trailing_separator_for_break(&mut out);
                out.push('?');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "exclamation mark")
                .or_else(|| match_phrase(rest, "exclamation point"))
            {
                trim_trailing_separator_for_break(&mut out);
                out.push('!');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "dot dot dot")
                .or_else(|| match_phrase(rest, "ellipsis"))
            {
                trim_trailing_separator_for_break(&mut out);
                out.push_str("...");
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "semicolon") {
                trim_trailing_separator_for_break(&mut out);
                out.push(';');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "colon") {
                trim_trailing_separator_for_break(&mut out);
                out.push(':');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "open quote") {
                out.push('"');
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "close quote") {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('"');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "open parenthesis")
                .or_else(|| match_phrase(rest, "open paren"))
            {
                out.push('(');
                i += len;
                continue;
            }
            if let Some(len) = match_phrase(rest, "close parenthesis")
                .or_else(|| match_phrase(rest, "close paren"))
            {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push(')');
                if i + len < input.len() {
                    out.push(' ');
                }
                i += len;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn polish_spacing_and_casing(input: &str, capitalize_start: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (line_idx, line) in input.split('\n').enumerate() {
        let mut s = String::with_capacity(line.len());
        let mut prev_space = false;
        for ch in line.trim().chars() {
            if matches!(ch, '.' | ',' | '?' | '!' | ':' | ';') {
                while s.ends_with(' ') {
                    s.pop();
                }
                s.push(ch);
                prev_space = false;
            } else if ch == ' ' || ch == '\t' {
                if !prev_space && !s.is_empty() && !s.ends_with('(') {
                    s.push(' ');
                    prev_space = true;
                }
            } else {
                s.push(ch);
                prev_space = false;
            }
        }

        // Auto-capitalize the first ASCII letter of a line or right after `- `, `- [ ] `, `1. `.
        let is_list_item = s.starts_with("- [ ] ")
            || s.starts_with("- ")
            || s.find(". ")
                .is_some_and(|dp| dp > 0 && s[..dp].chars().all(|c| c.is_ascii_digit()));
        if line_idx == 0 && !capitalize_start && !is_list_item {
            lowercase_continuation_lead(&mut s);
            lines.push(s);
            continue;
        }
        let cap_idx = if s.starts_with("- [ ] ") {
            Some(6)
        } else if s.starts_with("- ") {
            Some(2)
        } else if let Some(dot_pos) = s.find(". ")
            && dot_pos > 0
            && s[..dot_pos].chars().all(|c| c.is_ascii_digit())
        {
            Some(dot_pos + 2)
        } else {
            Some(0)
        };

        if let Some(idx) = cap_idx
            && let Some(first_ch) = s.get(idx..).and_then(|t| t.chars().next())
            && first_ch.is_ascii_lowercase()
        {
            let upper = first_ch.to_ascii_uppercase();
            s.replace_range(idx..idx + first_ch.len_utf8(), &upper.to_string());
        }

        lines.push(s);
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_chained_bullets_and_paragraphs() {
        let raw = "Meeting notes. New paragraph. Bullet point fix login. Bullet point update docs. New paragraph. Checkbox ship release.";
        let expected = "Meeting notes.\n\n- Fix login.\n- Update docs.\n\n- [ ] Ship release.";
        assert_eq!(format_text(raw), expected);
    }

    #[test]
    fn formats_numbered_and_auto_incremented_lists() {
        let raw = "Number one, buy milk. Next item, call mom. Next item, send email.";
        let expected = "1. Buy milk.\n2. Call mom.\n3. Send email.";
        assert_eq!(format_text(raw), expected);

        let raw_q = "Number one, what is happening? Number two, it's all good.";
        assert_eq!(format_text(raw_q), "1. What is happening?\n2. It's all good.");

        let raw_comma = "Number, one. What is happening? Number-two, it's all good.";
        assert_eq!(format_text(raw_comma), "1. What is happening?\n2. It's all good.");

        let raw_abbr = "No. 1, what is happening? No. 2, it's all good.";
        assert_eq!(format_text(raw_abbr), "1. What is happening?\n2. It's all good.");

        let raw_hash = "#1 what is happening? #2 it's all good.";
        assert_eq!(format_text(raw_hash), "1. What is happening?\n2. It's all good.");

        assert_eq!(format_text("Number. One, hello"), "1. Hello");
        assert_eq!(format_text("Number two... yes"), "2. Yes");
    }

    #[test]
    fn does_not_trigger_on_common_word_task() {
        let raw = "We need to finish this task before Friday.";
        assert_eq!(format_text(raw), "We need to finish this task before Friday.");
    }

    #[test]
    fn supports_checkbox_and_checklist_and_ignores_todo() {
        assert_eq!(format_text("checkbox review PR"), "- [ ] Review PR");
        assert_eq!(format_text("checklist write tests"), "- [ ] Write tests");
        assert_eq!(
            format_text("I have things to do that are urgent"),
            "I have things to do that are urgent"
        );
        assert_eq!(format_text("todo list"), "Todo list");
        assert_eq!(format_text("to-do write tests"), "To-do write tests");
    }

    #[test]
    fn removes_fillers_and_stutters() {
        assert_eq!(
            format_text("Um I I think we should uh ship the the build."),
            "I think we should ship the build."
        );
    }

    #[test]
    fn handles_scratch_that_and_punctuation_overrides() {
        assert_eq!(
            format_text("First sentence. Meet at three PM, scratch that, Meet at four PM."),
            "First sentence. Meet at four PM."
        );
        assert_eq!(
            format_text("Are you ready question mark"),
            "Are you ready?"
        );
    }

    #[test]
    fn supports_standalone_new_line_and_new_paragraph() {
        assert_eq!(format_text("new line"), "\n");
        assert_eq!(format_text("New line."), "\n");
        assert_eq!(format_text("new paragraph"), "\n\n");
        assert_eq!(format_text("New paragraph."), "\n\n");
        assert_eq!(format_text("new line hello"), "\nHello");
        assert_eq!(format_text("next line, hello world."), "\nHello world.");
        assert_eq!(format_text("line break, hello world."), "\nHello world.");
        assert_eq!(format_text("new paragraph starting fresh"), "\n\nStarting fresh");
        assert_eq!(format_text("paragraph break starting fresh"), "\n\nStarting fresh");
    }

    #[test]
    fn handles_quotes_and_parens() {
        assert_eq!(
            format_text("He said open quote hello world close quote open paren quietly close paren"),
            "He said \"hello world\" (quietly)"
        );
    }

    #[test]
    fn mid_sentence_continuation_lowercases_lead_but_keeps_i_and_acronyms() {
        assert_eq!(
            format_text_with_context("Transcribing it.", false),
            "transcribing it."
        );
        assert_eq!(
            format_text_with_context("I think CPU is fast.", false),
            "I think CPU is fast."
        );
        assert_eq!(
            format_text_with_context("CPU is fast.", false),
            "CPU is fast."
        );
        assert_eq!(format_text("Wait dot dot dot yes"), "Wait... yes");
    }
}
