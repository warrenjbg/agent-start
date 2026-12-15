//! Crash recovery's words (beyond Python): when the engine this app started exits while serving and nobody stopped
//! it, the window and a toast say so with the last few lines of the run's own log that tell why. Pure: the app
//! reads the log's tail and decides about restarts.

/// Lines that usually say why a process ended.
const TELLING: [&str; 13] = [
    "error", "exception", "fatal", "traceback", "panic", "failed", "out of memory", "abort", "crash", "killed",
    "access violation", "assert", "cuda",
];
/// The last lines looked at, and the longest line shown.
const LOOK_BACK: usize = 60;
const MAX_CHARS: usize = 160;

/// The last `n` telling lines of a log's tail (in order), else its last `n` non-empty lines; colour codes removed,
/// each cut to one short line.
pub fn relevant_lines(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<String> =
        text.lines().map(|l| strip_ansi(l).trim().to_string()).filter(|l| !l.is_empty()).collect();
    let recent = &lines[lines.len().saturating_sub(LOOK_BACK)..];
    let telling: Vec<&String> =
        recent.iter().filter(|l| TELLING.iter().any(|w| l.to_ascii_lowercase().contains(w))).collect();
    let pick: Vec<&String> = if telling.is_empty() { recent.iter().collect() } else { telling };
    pick[pick.len().saturating_sub(n)..].iter().map(|l| crate::text_util::short(l, MAX_CHARS)).collect()
}

/// "Strata stopped unexpectedly" / "· exit code 3".
pub fn title(engine: &str) -> String {
    format!("{engine} stopped unexpectedly")
}

pub fn code_text(code: i64) -> String {
    // Windows reports NTSTATUS crash codes as large negatives through i32: show them as 0xC0000005
    if code < 0 && code >= i64::from(i32::MIN) {
        format!("exit code 0x{:08X}", code as i32 as u32)
    } else {
        format!("exit code {code}")
    }
}

/// A log line without the " (code N)" that repeats `code` (the status line already says it, in hex).
pub fn without_code(line: &str, code: i64) -> String {
    let mut out = line.to_string();
    let codes = [code.to_string(), (code as i32 as u32).to_string()];
    for c in codes {
        out = out.replace(&format!(" (code {c})"), "").replace(&format!("(code {c})"), "");
    }
    out.trim_end().to_string()
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut it = line.chars().peekable();
    while let Some(ch) = it.next() {
        if ch == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            for c in it.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_telling_lines_win() {
        let log = "INFO: Uvicorn running on http://127.0.0.1:8080\nloading\n\nTraceback (most recent call last):\n  \
                   File \"server.py\", line 1\nRuntimeError: CUDA error: out of memory\nINFO: shutting down\n";
        assert_eq!(relevant_lines(log, 3), vec![
            "Traceback (most recent call last):".to_string(),
            "RuntimeError: CUDA error: out of memory".to_string(),
        ]);
        assert_eq!(relevant_lines("a\n\nb\nc\nd\n", 2), vec!["c".to_string(), "d".to_string()], "else the last lines");
        assert!(relevant_lines("", 3).is_empty());
        assert_eq!(relevant_lines("\x1b[31mfatal: boom\x1b[0m\n", 3), vec!["fatal: boom".to_string()]);
        let long = format!("error {}", "x".repeat(400));
        assert!(relevant_lines(&long, 1)[0].chars().count() <= MAX_CHARS);
    }

    #[test]
    fn codes_read_like_windows_shows_them() {
        assert_eq!(code_text(3), "exit code 3");
        assert_eq!(code_text(-1073741819), "exit code 0xC0000005");
        assert_eq!(title("Strata"), "Strata stopped unexpectedly");
    }
}

#[cfg(test)]
mod without_code_tests {
    #[test]
    fn the_code_said_in_the_status_line_is_not_repeated() {
        let l = "strata serve: the engine process ended (code 3221225477)";
        assert_eq!(super::without_code(l, -1073741819), "strata serve: the engine process ended");
        assert_eq!(super::without_code(l, 3221225477), "strata serve: the engine process ended");
        assert_eq!(super::without_code("ended (code 3)", 4), "ended (code 3)", "another code stays");
    }
}
