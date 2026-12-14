//! Small helpers that reproduce Python behaviour the ported modules rely on (rounding, `[\d.]+`, `\b`).

/// Python's `round(x, n)` for n >= 0: correctly rounded, ties to even on the exact binary value.
pub fn py_round(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// Length in bytes of the run of `[0-9.]` at the start of `s`.
pub fn digits_dots(s: &[u8]) -> usize {
    s.iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count()
}

/// Length in bytes of the run of `[0-9]` at the start of `s`.
pub fn digits(s: &[u8]) -> usize {
    s.iter().take_while(|b| b.is_ascii_digit()).count()
}

/// Python's `\w` for one char: alphanumeric or underscore.
pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `\b` before byte offset `i` of `s`, when the char at `i` is a word char: the char before is not one.
pub fn word_start(s: &str, i: usize) -> bool {
    s[..i].chars().next_back().is_none_or(|c| !is_word(c))
}

/// Python's `float(s)` for a `[\d.]+` match; None where Python would raise (e.g. "1.2.3", ".").
pub fn py_float(s: &str) -> Option<f64> {
    if s.matches('.').count() > 1 || !s.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Every byte offset where `needle` occurs in `hay`, left to right, non-overlapping from `from`.
pub fn find_from(hay: &str, needle: &str, from: usize) -> Option<usize> {
    hay.get(from..)?.find(needle).map(|i| i + from)
}

/// Python's `repr(float)`: shortest round-trip digits, exponent form below 1e-4 and from 1e16.
pub fn py_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let e = format!("{x:e}");
    let (mant, exp) = e.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("exponent digits");
    if !(-4..16).contains(&exp) {
        return format!("{mant}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let s = format!("{x}");
    if s.contains('.') { s } else { s + ".0" }
}

/// Python's `str.isspace()` for one char (also `\s` in a str pattern): Unicode White_Space plus U+001C..U+001F.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `s.strip()` (no argument).
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_isspace)
}

/// Python's `s.lstrip()` (no argument).
pub fn py_lstrip(s: &str) -> &str {
    s.trim_start_matches(py_isspace)
}

/// A watcher's `_num(cfg, key)`: cfg[key] as a finite float clamped to [lo, hi]; `dflt` for a missing key, a cfg
/// that is not an object, or a value that is not a number (bool, text, null ...).
pub fn cfg_num(cfg: &serde_json::Value, key: &str, dflt: f64, lo: f64, hi: f64) -> f64 {
    match cfg.get(key).and_then(serde_json::Value::as_f64) {
        Some(v) if v.is_finite() => hi.min(lo.max(v)),
        _ => dflt,
    }
}

/// Python's `repr(s)` for a str: single quotes unless the text has a ' and no ", escapes for \\, the quote,
/// \t \n \r and other control characters.
pub fn py_repr_str(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if ('\u{80}'..='\u{a0}').contains(&c) || c == '\u{ad}' => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Python's `repr()` of a value as `json.loads` returns it (None, True, 1, 1.5, 'x', [...], {...}). Object keys
/// come out in serde_json's order (sorted), where Python keeps the document's order.
pub fn py_repr_value(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (_, Some(u)) => u.to_string(),
            _ => py_repr(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => py_repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr_value).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter().map(|(k, v)| format!("{}: {}", py_repr_str(k), py_repr_value(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_like_python() {
        assert_eq!(py_round(46.84 - 39.31, 2), 7.53);
        assert_eq!(py_round(0.125, 2), 0.12); // exact tie -> even
        assert_eq!(py_round(0.375, 2), 0.38);
        assert_eq!(py_round(2.675, 2), 2.67); // 2.675 is below the tie in binary
        assert_eq!(py_round(-1.005, 2), -1.0);
    }

    #[test]
    fn floats_and_words() {
        assert_eq!(py_float("46.84"), Some(46.84));
        assert_eq!(py_float("1.2.3"), None);
        assert_eq!(py_float("."), None);
        assert_eq!(py_float("5."), Some(5.0));
        assert!(word_start("x loaded", 2) && !word_start("unloaded", 2));
        let reprs = [(0.0, "0.0"), (-5.0, "-5.0"), (1e16, "1e+16"), (1e15, "1000000000000000.0"), (-1e-5, "-1e-05"),
                     (0.0001, "0.0001"), (1.5e20, "1.5e+20"), (0.1, "0.1"), (2.5e-300, "2.5e-300")];
        for (x, want) in reprs {
            assert_eq!(py_repr(x), want);
        }
    }
}
