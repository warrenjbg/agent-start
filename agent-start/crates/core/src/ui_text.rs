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

#[cfg(test)]
mod tests {
    use super::*;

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
