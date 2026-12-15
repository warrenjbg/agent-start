//! How the window words things (no Python counterpart): the notice under the engine block (a short first line, a
//! quieter line with the fix), paths cut in the middle, and the one set of number, token and duration formats every
//! view uses. Pure text in, text out.

/// One notice under the engine block: the first line (coloured by the caller: warn / danger / plain) and the muted
/// line under it (empty: none).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notice {
    pub head: String,
    pub body: String,
}

/// Splits a message into a notice. The first line ends at the first line break, " · " or " — "; what follows
/// becomes sentences in the body ("choose the launcher again in Settings" -> "Choose the launcher again in
/// Settings."). The head loses an exception's class ("RuntimeError: ") and shows a path by its file name only; the
/// body keeps paths, cut in the middle.
pub fn notice(message: &str) -> Notice {
    let message = message.trim();
    if message.is_empty() {
        return Notice::default();
    }
    let mut parts: Vec<String> = Vec::new();
    for line in message.lines() {
        for clause in line.split(" · ").flat_map(|c| c.split(" — ")) {
            let c = clause.trim();
            if !c.is_empty() {
                parts.push(c.to_string());
            }
        }
    }
    let mut it = parts.into_iter();
    let head = it.next().map(|h| head_words(&h)).unwrap_or_default();
    let body: Vec<String> = it.map(|c| sentence(&paths_cut(&c, 36))).collect();
    Notice { head, body: body.join(" ") }
}

/// The head's words: no exception class in front, paths by their file name, no full stop at the end.
fn head_words(s: &str) -> String {
    let mut s = s.trim();
    // "RuntimeError: CUDA error: ..." -> "CUDA error: ..." (one class name, no spaces, ending in Error / Exception)
    if let Some((first, rest)) = s.split_once(": ")
        && !first.contains(' ')
        && (first.ends_with("Error") || first.ends_with("Exception"))
        && !rest.is_empty()
    {
        s = rest;
    }
    let words: Vec<String> = s.split(' ').map(|w| if is_path(w) { file_name(w) } else { w.to_string() }).collect();
    let out = words.join(" ");
    let out = out.strip_suffix('.').unwrap_or(&out).to_string();
    capitalise(&out)
}

fn is_path(w: &str) -> bool {
    let b = w.as_bytes();
    (b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || w.starts_with("\\\\")
}

fn file_name(w: &str) -> String {
    let trail: String = w.chars().rev().take_while(|c| matches!(c, ',' | ';' | ')' | '.')).collect();
    let core = &w[..w.len() - trail.len()];
    let name = core.rsplit(['\\', '/']).find(|p| !p.is_empty()).unwrap_or(core);
    format!("{name}{}", trail.chars().rev().collect::<String>())
}

/// Each path in `s` cut in the middle to `max` characters (keeping the drive and the last folder or file).
fn paths_cut(s: &str, max: usize) -> String {
    s.split(' ').map(|w| if is_path(w) { mid_path(w, max) } else { w.to_string() }).collect::<Vec<_>>().join(" ")
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn sentence(s: &str) -> String {
    let s = capitalise(s.trim());
    if s.ends_with(['.', '?', '!', '…']) { s } else { format!("{s}.") }
}

/// A path cut in the middle so its end stays: "C:\Users\me\Downloads\llama-models" at 24 -> "C:\…\llama-models".
/// The drive (or the first part) and the last part are kept whole; folders before the last are added back from the
/// end while they fit. A path that fits is returned as it is; a last part longer than the room is cut at its end.
pub fn mid_path(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max {
        return path.to_string();
    }
    let sep = if path.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = path.split(sep).collect();
    if parts.len() < 3 {
        return end_cut(path, max);
    }
    let first = parts[0];
    let last = parts[parts.len() - 1];
    let mut tail = vec![last];
    let len = |t: &[&str]| first.chars().count() + 3 + t.iter().map(|p| p.chars().count() + 1).sum::<usize>() - 1;
    if len(&tail) > max {
        return end_cut(&format!("{first}{sep}…{sep}{last}"), max);
    }
    for p in parts[1..parts.len() - 1].iter().rev() {
        let mut more = vec![*p];
        more.extend(tail.iter());
        if len(&more) > max {
            break;
        }
        tail = more;
    }
    format!("{first}{sep}…{sep}{}", tail.join(&sep.to_string()))
}

fn end_cut(s: &str, max: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= max { s.to_string() } else { format!("{}…", c[..max.saturating_sub(1)].iter().collect::<String>()) }
}

/// Thousands separators: 3204 -> "3,204".
pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// A count (tokens written, requests): "3,204" below 10,000, then compact with no space - one decimal under 100
/// ("14.2K"), none from 100 ("418K"), then "1.2M", "3.4B". Not finite or below 0: "0".
pub fn count(n: f64) -> String {
    if !n.is_finite() || n <= 0.0 {
        return "0".into();
    }
    let n = n.round();
    if n < 10_000.0 {
        return thousands(n as i64);
    }
    let units = [(1e3, "K"), (1e6, "M"), (1e9, "B")];
    let mut i = 0;
    while i + 1 < units.len() && n >= units[i + 1].0 {
        i += 1;
    }
    loop {
        let x = n / units[i].0;
        let text = if x >= 99.95 { format!("{x:.0}") } else { format!("{x:.1}") };
        if text.parse::<f64>().unwrap_or(0.0) >= 1000.0 && i + 1 < units.len() {
            i += 1;
            continue;
        }
        let text = text.strip_suffix(".0").map(str::to_string).unwrap_or(text);
        return format!("{text}{}", units[i].1);
    }
}

/// A context size in tokens, K and M of 1024 as context windows are named: 131072 -> "128K", 240845 -> "235.2K",
/// 1048576 -> "1M"; under 1024 as it is.
pub fn tokens(n: f64) -> String {
    let n = if n.is_finite() { n.max(0.0) } else { 0.0 };
    let trim = |s: String| s.strip_suffix(".0").map(str::to_string).unwrap_or(s);
    if n >= 1024.0 * 1024.0 {
        trim(format!("{:.1}", n / (1024.0 * 1024.0))) + "M"
    } else if n >= 1024.0 {
        trim(format!("{:.1}", n / 1024.0)) + "K"
    } else {
        format!("{n:.0}")
    }
}

/// "used of whole" for one unit, the way every section says a share: ("96K", "128K") -> "96K of 128K".
pub fn of(used: &str, whole: &str) -> String {
    format!("{used} of {whole}")
}

/// A duration from whole minutes: "<1m", "45m", "2h 14m", "61h 5m".
pub fn duration_min(minutes: u64) -> String {
    match minutes {
        0 => "<1m".into(),
        m if m < 60 => format!("{m}m"),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{}h {}m", m / 60, m % 60),
    }
}

/// A duration from seconds, rounded to the minute: none or not finite -> None.
pub fn duration_s(seconds: f64) -> Option<String> {
    (seconds.is_finite() && seconds > 0.0).then(|| duration_min((seconds / 60.0 + 0.5) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_set_of_number_token_and_time_formats() {
        assert_eq!(count(1013.0), "1,013");
        assert_eq!(count(3204.0), "3,204");
        assert_eq!(count(9999.0), "9,999");
        assert_eq!(count(14_200.0), "14.2K");
        assert_eq!(count(11_000.0), "11K");
        assert_eq!(count(418_000.0), "418K");
        assert_eq!(count(999_960.0), "1M", "rounds up into the next unit");
        assert_eq!(count(1_230_000.0), "1.2M");
        assert_eq!(count(3.4e9), "3.4B");
        assert_eq!(count(-5.0), "0");
        assert_eq!(count(f64::NAN), "0");
        assert_eq!(tokens(131_072.0), "128K");
        assert_eq!(tokens(240_845.0), "235.2K");
        assert_eq!(tokens(1_048_576.0), "1M");
        assert_eq!(tokens(800.0), "800");
        assert_eq!(of(&tokens(98_304.0), &tokens(131_072.0)), "96K of 128K");
        assert_eq!(duration_min(0), "<1m");
        assert_eq!(duration_min(45), "45m");
        assert_eq!(duration_min(134), "2h 14m");
        assert_eq!(duration_min(120), "2h");
        assert_eq!(duration_min(3665), "61h 5m");
        assert_eq!(duration_s(29.0), Some("<1m".into()));
        assert_eq!(duration_s(8040.0), Some("2h 14m".into()));
        assert_eq!(duration_s(0.0), None);
        assert_eq!(thousands(-1234567), "-1,234,567");
    }

    #[test]
    fn a_notice_has_a_short_first_line_and_the_fix_under_it() {
        let n = notice("The launcher C:\\Strata\\run-qwen.bat names a Python that is not there any more · choose the \
                        launcher again in Settings");
        assert_eq!(n.head, "The launcher run-qwen.bat names a Python that is not there any more");
        assert_eq!(n.body, "Choose the launcher again in Settings.");
        let n = notice("RuntimeError: CUDA error: an illegal memory access was encountered\nstrata serve: the engine \
                        process ended");
        assert_eq!(n.head, "CUDA error: an illegal memory access was encountered");
        assert_eq!(n.body, "Strata serve: the engine process ended.");
        let n = notice(r"llama-server exited (code 1) — see C:\Users\me\AppData\Roaming\AgentStart\logs\llama-1.log");
        assert_eq!(n.head, "Llama-server exited (code 1)");
        assert_eq!(n.body, r"See C:\…\AgentStart\logs\llama-1.log.");
        assert_eq!(notice("Fits in RAM"), Notice { head: "Fits in RAM".into(), body: String::new() });
        assert_eq!(notice("  "), Notice::default());
    }

    #[test]
    fn a_path_is_cut_in_the_middle_and_keeps_its_last_folder() {
        let p = r"C:\Users\me\Downloads\llama-models";
        assert_eq!(mid_path(p, 60), p, "fits: as it is");
        assert_eq!(mid_path(p, 28), r"C:\…\Downloads\llama-models");
        assert_eq!(mid_path(p, 20), r"C:\…\llama-models");
        assert_eq!(mid_path(r"C:\a\averyveryverylongfoldername", 16), r"C:\…\averyveryv…");
        assert!(mid_path(p, 20).chars().count() <= 20);
        assert_eq!(mid_path("/home/me/models/x", 12), "/…/models/x");
    }
}
