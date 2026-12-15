//! Port of `text_util.py`: small text helpers for the window, the tray tooltip and notes.

/// `gb(4608.0, 1)` -> "4.5 GB" (MB in, GiB-based GB out, like the Python app).
pub fn gb(mb: Option<f64>, digits: usize) -> String {
    format!("{:.*} GB", digits, mb.unwrap_or(0.0) / 1024.0)
}

/// The end of a path, the informative part: "…\\Strata-main\\Strata-launchers".
pub fn tail(path: &str, n: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= n {
        path.to_string()
    } else {
        let keep = n.saturating_sub(1);
        format!("…{}", chars[chars.len() - keep..].iter().collect::<String>())
    }
}

/// A program name for a short line: ".exe" dropped, long names cut with an ellipsis.
pub fn short(name: &str, limit: usize) -> String {
    let name = if name.to_lowercase().ends_with(".exe") { &name[..name.len() - 4] } else { name };
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= limit {
        name.to_string()
    } else {
        format!("{}…", chars[..limit.saturating_sub(1)].iter().collect::<String>())
    }
}

pub const CONTEXT_AMBER: f64 = 0.60;
pub const CONTEXT_RED: f64 = 0.80;

/// Token counts in K/M of 1024, the way context windows are named: 524288 -> "512K", 1048576 -> "1M".
pub fn fmt_tokens(n: Option<f64>) -> String {
    let Some(n) = n else { return "?".into() };
    if n >= 1024.0 * 1024.0 {
        let s = format!("{:.1}", n / (1024.0 * 1024.0));
        let s = s.strip_suffix(".0").map(str::to_string).unwrap_or(s);
        return s + "M";
    }
    if n >= 1024.0 {
        return format!("{:.0}K", n / 1024.0);
    }
    format!("{n:.0}")
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ContextLevel {
    Normal,
    Amber,
    Red,
}

pub fn context_level(frac: Option<f64>) -> ContextLevel {
    match frac {
        Some(f) if f > CONTEXT_RED => ContextLevel::Red,
        Some(f) if f >= CONTEXT_AMBER => ContextLevel::Amber,
        _ => ContextLevel::Normal,
    }
}

/// "Context: 501K / 1M (49%)", or None when either figure is missing.
pub fn context_readout(used: Option<f64>, window: Option<f64>) -> Option<String> {
    let (u, w) = (used?, window?);
    if w <= 0.0 {
        return None;
    }
    Some(format!("Context: {} / {} ({:.0}%)", fmt_tokens(Some(u)), fmt_tokens(Some(w)), 100.0 * u / w))
}

/// `f"{n:,}"`: 26112 -> "26,112".
pub fn thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 { format!("-{out}") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb_matches_python() {
        assert_eq!(gb(Some(4608.0), 1), "4.5 GB");
        assert_eq!(gb(None, 1), "0.0 GB");
        assert_eq!(gb(Some(65536.0), 0), "64 GB");
    }

    #[test]
    fn tokens_use_powers_of_1024() {
        // the examples from text_util.fmt_tokens' docstring
        assert_eq!(fmt_tokens(Some(524288.0)), "512K");
        assert_eq!(fmt_tokens(Some(1048576.0)), "1M");
        assert_eq!(fmt_tokens(Some(196608.0)), "192K");
        assert_eq!(fmt_tokens(Some(512920.0)), "501K");
        assert_eq!(fmt_tokens(Some(1500000.0)), "1.4M");
        assert_eq!(fmt_tokens(Some(999.0)), "999");
        assert_eq!(fmt_tokens(None), "?");
    }

    #[test]
    fn context_levels_and_readout() {
        assert_eq!(context_level(Some(0.59)), ContextLevel::Normal);
        assert_eq!(context_level(Some(0.60)), ContextLevel::Amber);
        assert_eq!(context_level(Some(0.80)), ContextLevel::Amber);
        assert_eq!(context_level(Some(0.81)), ContextLevel::Red);
        assert_eq!(context_level(None), ContextLevel::Normal);
        assert_eq!(context_readout(Some(512920.0), Some(1048576.0)).as_deref(), Some("Context: 501K / 1M (49%)"));
        assert_eq!(context_readout(Some(1.0), Some(0.0)), None);
        assert_eq!(context_readout(None, Some(1.0)), None);
    }

    #[test]
    fn short_and_tail() {
        assert_eq!(short("EOSOverlayRenderer-Win64-Shipping.exe", 22), "EOSOverlayRenderer-Wi…");
        assert_eq!(short("chrome.exe", 22), "chrome");
        assert_eq!(tail(r"C:\Users\x\Downloads\Strata-main\Strata-launchers", 20), "…in\\Strata-launchers");
        assert_eq!(tail("short", 20), "short");
    }
}
