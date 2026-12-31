//! Model-agnostic phonetic and fuzzy phrase matching for voice commands and closed-set entities.
//!
//! Pure Rust, zero external crates, zero persistent RAM overhead.
//! Used strictly inside wake-word commands, closed-set entity lookup (SSH hosts / Quick Access Links),
//! and silence-isolated standalone voice control commands.

pub const DEFAULT_ENTITY_THRESHOLD: f32 = 0.72;
pub const STRICT_CMD_THRESHOLD: f32 = 0.85;

pub fn normalize_entity_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for word in input.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let mapped = match lower.as_str() {
            "zero" => "0",
            "one" => "1",
            "two" => "2",
            "three" => "3",
            "four" => "4",
            "five" => "5",
            "six" => "6",
            "seven" => "7",
            "eight" => "8",
            "nine" => "9",
            _ => lower.as_str(),
        };
        out.push_str(mapped);
    }
    out
}

/// Computes a lightweight phonetic skeleton for English/technical words:
/// - `ch` / `c` / `q` -> `k`
/// - `ph` -> `f`
/// - `x` -> `ks`
/// - `z` -> `s`
/// - `d` -> `t` (handles ASR dental voicing swaps like `"ender"` / `"endar"` == `"enter"`)
/// - Collapses consecutive duplicate letters and drops interior vowels while keeping the leading char.
pub fn phonetic_key(input: &str) -> String {
    let norm = normalize_entity_text(input);
    let mut step = String::with_capacity(norm.len());
    let chars: Vec<char> = norm.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match (c, next) {
            ('c', Some('h')) => {
                step.push('k');
                i += 2;
            }
            ('p', Some('h')) => {
                step.push('f');
                i += 2;
            }
            ('c', _) | ('q', _) => {
                step.push('k');
                i += 1;
            }
            ('x', _) => {
                step.push('k');
                step.push('s');
                i += 1;
            }
            ('z', _) => {
                step.push('s');
                i += 1;
            }
            ('d', _) => {
                step.push('t');
                i += 1;
            }
            _ => {
                step.push(c);
                i += 1;
            }
        }
    }

    let mut out = String::with_capacity(step.len());
    let mut prev: Option<char> = None;
    for (idx, ch) in step.chars().enumerate() {
        if prev == Some(ch) {
            continue;
        }
        prev = Some(ch);
        if idx > 0 && matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u' | 'y') {
            continue;
        }
        out.push(ch);
    }
    out
}

pub fn levenshtein_sim(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let max_len = ac.len().max(bc.len());
    if max_len == 0 {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0usize; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bc.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    1.0 - (prev[bc.len()] as f32 / max_len as f32)
}

pub fn best_fuzzy_match<'a>(
    query: &str,
    candidates: &'a [String],
    threshold: f32,
) -> Option<&'a str> {
    let q_norm = normalize_entity_text(query);
    if q_norm.is_empty() {
        return None;
    }
    let q_phon = phonetic_key(query);

    let mut best: Option<(&'a str, f32, f32)> = None;
    for cand in candidates {
        let c_norm = normalize_entity_text(cand);
        if c_norm.is_empty() {
            continue;
        }
        if q_norm == c_norm {
            return Some(cand.as_str());
        }
        let text_sim = levenshtein_sim(&q_norm, &c_norm);
        let c_phon = phonetic_key(cand);
        let phon_sim = if !q_phon.is_empty() && !c_phon.is_empty() {
            levenshtein_sim(&q_phon, &c_phon)
        } else {
            0.0
        };
        let score = text_sim.max(phon_sim);
        if score >= threshold {
            let replace = match best {
                None => true,
                Some((_, best_score, best_text)) => {
                    score > best_score + 0.001
                        || ((score - best_score).abs() <= 0.001 && text_sim > best_text)
                }
            };
            if replace {
                best = Some((cand.as_str(), score, text_sim));
            }
        }
    }
    best.map(|(c, _, _)| c)
}

/// Returns `true` if `norm_utterance` matches any canonical phrase either exactly or
/// word-for-word phonetically (same word count, per-phrase phonetic similarity >= `threshold`).
pub fn matches_standalone_phrase<S: AsRef<str>>(
    norm_utterance: &str,
    canonical_phrases: &[S],
    threshold: f32,
) -> bool {
    let utt_words: Vec<&str> = norm_utterance.split_whitespace().collect();
    if utt_words.is_empty() {
        return false;
    }
    let utt_joined = utt_words.join(" ");
    let utt_phon = phonetic_key(&utt_joined);

    for phrase in canonical_phrases {
        let phrase = phrase.as_ref();
        if utt_joined == phrase {
            return true;
        }
        let cand_words: Vec<&str> = phrase.split_whitespace().collect();
        if utt_words.len() != cand_words.len() {
            continue;
        }
        let mut all_close = true;
        for (uw, cw) in utt_words.iter().zip(cand_words.iter()) {
            let text_sim = levenshtein_sim(uw, cw);
            let p_u = phonetic_key(uw);
            let p_c = phonetic_key(cw);
            let phon_sim = if !p_u.is_empty() && !p_c.is_empty() {
                levenshtein_sim(&p_u, &p_c)
            } else {
                0.0
            };
            if text_sim.max(phon_sim) < threshold {
                all_close = false;
                break;
            }
        }
        if all_close {
            return true;
        }
        // Also allow exact whole-phrase phonetic match when word counts match.
        let cand_phon = phonetic_key(phrase);
        if !utt_phon.is_empty() && utt_phon == cand_phon {
            return true;
        }
    }
    false
}

/// Returns `true` if two individual tokens are phonetically equivalent.
pub fn words_phonetically_equal(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let pa = phonetic_key(a);
    let pb = phonetic_key(b);
    !pa.is_empty() && pa == pb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_real_user_asr_variants_for_enter() {
        let enter_phrases = &["press enter", "hit enter", "send prompt", "submit now"];
        assert!(matches_standalone_phrase("press enter", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("press ender", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("press endar", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("hit enter", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("heat ender", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("send prompt", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(matches_standalone_phrase("submit now", enter_phrases, STRICT_CMD_THRESHOLD));

        // Negative cases must NOT match
        assert!(!matches_standalone_phrase("press play", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(!matches_standalone_phrase("send email", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(!matches_standalone_phrase("enter", enter_phrases, STRICT_CMD_THRESHOLD));
        assert!(!matches_standalone_phrase(
            "then press enter to continue",
            enter_phrases,
            STRICT_CMD_THRESHOLD
        ));
    }

    #[test]
    fn matches_closed_set_entities() {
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
    fn wake_word_phonetic_equivalence() {
        assert!(words_phonetically_equal("hay", "hey"));
        assert!(words_phonetically_equal("system", "system"));
        assert!(!words_phonetically_equal("stephen", "system"));
    }
}
