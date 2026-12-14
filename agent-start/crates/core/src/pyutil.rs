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
    }
}
