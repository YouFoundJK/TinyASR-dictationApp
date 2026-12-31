//! Zero-RAM deterministic spoken and typed arithmetic evaluator.

/// Attempts to evaluate a spoken or typed arithmetic expression.
/// Returns `Some((normalized_expr, formatted_value))` only when the entire expression is
/// strictly mathematical AND contains at least one binary operator (`+`, `-`, `*`, `/`, `%`).
pub fn try_eval_spoken_math(input: &str) -> Option<(String, String)> {
    let mut s = input
        .trim()
        .trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ','))
        .trim()
        .to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }

    for prefix in [
        "calculate ",
        "compute ",
        "evaluate ",
        "math ",
        "what is ",
        "what's ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
            break;
        }
    }

    if s.is_empty() {
        return None;
    }

    // Rewrite "<A> percent of <B>" -> "((<A> / 100) * <B>)" before tokenizing.
    let s = rewrite_percent_of(&s);
    let expr = normalize_math_tokens(&s)?;

    let has_op = expr
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '%'));
    if !has_op {
        return None;
    }
    if !expr
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | '*' | '/' | '%' | '(' | ')' | ' '))
    {
        return None;
    }

    let mut parser = MathParser::new(&expr);
    let value = parser.parse_expr()?;
    parser.skip_ws();
    if !parser.is_eof() || !value.is_finite() {
        return None;
    }

    Some((expr.trim().to_string(), format_number(value)))
}

fn rewrite_percent_of(s: &str) -> String {
    let normalized = s.replace('%', " percent ");
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    if let Some(pos) = tokens.iter().position(|&t| t == "percent")
        && pos > 0
        && pos + 2 < tokens.len()
        && tokens[pos + 1] == "of"
    {
        let left = tokens[..pos].join(" ");
        let right = tokens[pos + 2..].join(" ");
        return format!("(({left}) / 100) * ({right})");
    }
    s.to_string()
}

fn word_to_digit(w: &str) -> Option<f64> {
    Some(match w {
        "zero" => 0.0,
        "one" => 1.0,
        "two" => 2.0,
        "three" => 3.0,
        "four" => 4.0,
        "five" => 5.0,
        "six" => 6.0,
        "seven" => 7.0,
        "eight" => 8.0,
        "nine" => 9.0,
        "ten" => 10.0,
        "eleven" => 11.0,
        "twelve" => 12.0,
        "thirteen" => 13.0,
        "fourteen" => 14.0,
        "fifteen" => 15.0,
        "sixteen" => 16.0,
        "seventeen" => 17.0,
        "eighteen" => 18.0,
        "nineteen" => 19.0,
        "twenty" => 20.0,
        "thirty" => 30.0,
        "forty" => 40.0,
        "fifty" => 50.0,
        "sixty" => 60.0,
        "seventy" => 70.0,
        "eighty" => 80.0,
        "ninety" => 90.0,
        _ => return None,
    })
}

fn normalize_math_tokens(raw: &str) -> Option<String> {
    let pre = raw
        .replace("multiplied by", " * ")
        .replace("divided by", " / ")
        .replace("open paren", " ( ")
        .replace("close paren", " ) ")
        .replace('×', " * ")
        .replace('÷', " / ")
        .replace('−', " - ");

    // Insert spaces around single-character math symbols so glued forms like "2+2" or "12*(3+4)" parse.
    let mut spaced = String::with_capacity(pre.len() + 16);
    for ch in pre.chars() {
        if matches!(ch, '+' | '-' | '*' | '/' | '%' | '(' | ')') {
            spaced.push(' ');
            spaced.push(ch);
            spaced.push(' ');
        } else if ch == ',' {
            // Drop thousands separators like "1,000"
        } else {
            spaced.push(ch);
        }
    }

    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        let t = tokens[i];
        match t {
            "plus" | "add" => {
                out.push("+".to_string());
                i += 1;
                continue;
            }
            "minus" | "subtract" => {
                out.push("-".to_string());
                i += 1;
                continue;
            }
            "times" => {
                out.push("*".to_string());
                i += 1;
                continue;
            }
            "over" => {
                out.push("/".to_string());
                i += 1;
                continue;
            }
            "modulo" | "mod" => {
                out.push("%".to_string());
                i += 1;
                continue;
            }
            _ => {}
        }
        if t == "x" {
            // Treat "x" as multiply only when flanked by numbers/parens.
            if !out.is_empty() && i + 1 < tokens.len() {
                out.push("*".to_string());
                i += 1;
                continue;
            }
            return None;
        }
        if matches!(t, "+" | "-" | "*" | "/" | "%" | "(" | ")") {
            out.push(t.to_string());
            i += 1;
            continue;
        }
        if is_number_literal(t) {
            out.push(t.to_string());
            i += 1;
            continue;
        }
        if let Some(first) = word_to_digit(t) {
            let mut total = 0.0f64;
            let mut current = first;
            i += 1;
            while i < tokens.len() {
                match tokens[i] {
                    "hundred" => {
                        current *= 100.0;
                        i += 1;
                    }
                    "thousand" => {
                        total += current * 1000.0;
                        current = 0.0;
                        i += 1;
                    }
                    next if word_to_digit(next).is_some() => {
                        current += word_to_digit(next).unwrap();
                        i += 1;
                    }
                    _ => break,
                }
            }
            let val = total + current;
            out.push(format_number(val));
            continue;
        }
        if t == "point" && !out.is_empty() && i + 1 < tokens.len() {
            let mut frac = String::new();
            i += 1;
            while i < tokens.len() {
                if let Some(d) = word_to_digit(tokens[i])
                    && (0.0..=9.0).contains(&d)
                {
                    frac.push((b'0' + d as u8) as char);
                    i += 1;
                } else if tokens[i].chars().all(|c| c.is_ascii_digit()) {
                    frac.push_str(tokens[i]);
                    i += 1;
                } else {
                    break;
                }
            }
            if !frac.is_empty()
                && let Some(last) = out.last_mut()
                && last.chars().all(|c| c.is_ascii_digit())
            {
                last.push('.');
                last.push_str(&frac);
                continue;
            }
            return None;
        }
        return None;
    }

    Some(out.join(" "))
}

fn is_number_literal(s: &str) -> bool {
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            seen_digit = true;
        } else if ch == '.' && !seen_dot {
            seen_dot = true;
        } else {
            return false;
        }
    }
    seen_digit
}

fn format_number(val: f64) -> String {
    let clean = if val.abs() < 1e-12 { 0.0 } else { val };
    if (clean - clean.round()).abs() < 1e-9 && clean.abs() < 1e15 {
        format!("{:.0}", clean.round())
    } else {
        let s = format!("{clean:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

struct MathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> MathParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    lhs += self.parse_term()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    lhs -= self.parse_term()?;
                }
                _ => return Some(lhs),
            }
        }
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    lhs *= self.parse_unary()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if rhs.abs() < 1e-15 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Some(b'%') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if rhs.abs() < 1e-15 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => return Some(lhs),
            }
        }
    }

    fn parse_unary(&mut self) -> Option<f64> {
        self.skip_ws();
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                self.parse_unary().map(|v| -v)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f64> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        s.parse::<f64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_typed_and_spoken_arithmetic() {
        assert_eq!(try_eval_spoken_math("145 * 18").unwrap().1, "2610");
        assert_eq!(try_eval_spoken_math("(2 + 3) * 4").unwrap().1, "20");
        assert_eq!(
            try_eval_spoken_math("what is twenty five times four?").unwrap().1,
            "100"
        );
        assert_eq!(
            try_eval_spoken_math("calculate 15 percent of 200").unwrap().1,
            "30"
        );
        assert_eq!(
            try_eval_spoken_math("10 divided by 4").unwrap().1,
            "2.5"
        );
        assert_eq!(try_eval_spoken_math("7 mod 3").unwrap().1, "1");
        assert_eq!(try_eval_spoken_math("2 x 9").unwrap().1, "18");
    }

    #[test]
    fn rejects_prose_and_degenerate_inputs() {
        assert!(try_eval_spoken_math("what is a closure").is_none());
        assert!(try_eval_spoken_math("what is 42").is_none());
        assert!(try_eval_spoken_math("what time is it").is_none());
        assert!(try_eval_spoken_math("10 / 0").is_none());
        assert!(try_eval_spoken_math("hello world").is_none());
    }
}
