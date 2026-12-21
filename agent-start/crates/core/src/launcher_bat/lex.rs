//! Batch-file lexical helpers, hand-written cmd/python regex stand-ins, CP1252/UTF-8 decoding, variable expansion,
//! command splitting, and CRT command-line tokenization for [`super`].

use std::collections::HashMap;

use crate::ntpath::{split, splitdrive, splitext};
use crate::pyutil::{py_isspace, py_lstrip, py_strip};

use super::{BatFs, EXPR_MARK};

// ------------------------------------------------------------------------------------------- regex stand-ins
/// One char of the text against one ASCII char of an IGNORECASE pattern.
pub(super) fn ci_char(c: char, want: char) -> bool {
    if c.is_ascii() {
        return c.to_ascii_lowercase() == want;
    }
    matches!((want, c), ('i', '\u{130}' | '\u{131}') | ('s', '\u{17f}') | ('k', '\u{212a}'))
}

/// Byte length of `word` (lower-case ASCII) matched with IGNORECASE at the start of `s`.
pub(super) fn ci_prefix(s: &str, word: &str) -> Option<usize> {
    let mut it = s.char_indices();
    for w in word.chars() {
        let (_, c) = it.next()?;
        if !ci_char(c, w) {
            return None;
        }
    }
    Some(it.next().map_or(s.len(), |(b, _)| b))
}

pub(super) fn ci_full(s: &str, word: &str) -> bool {
    ci_prefix(s, word) == Some(s.len())
}

/// `[A-Za-z_]` with IGNORECASE: sre compares the simple lower case, and adds 'ı' and 'ſ'.
fn ci_word_char(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// `(?=$|[class])` at byte offset `at` (every class used here holds `\s`, so "before a final \n" is covered).
pub(super) fn end_or(s: &str, at: usize, f: impl Fn(char) -> bool) -> bool {
    s[at..].chars().next().is_none_or(f)
}

pub(super) fn next_is(s: &str, at: usize, f: impl Fn(char) -> bool) -> bool {
    s[at..].chars().next().is_some_and(f)
}

/// `(.*)$` from the start of `s`: `.` stops at '\n', `$` is the end or just before a final '\n'.
fn dot_star_end(s: &str) -> Option<&str> {
    let k = s.find('\n').unwrap_or(s.len());
    (k + 1 >= s.len()).then(|| &s[..k])
}

/// `_DELIM`: what may follow an internal command name.
fn is_delim(c: char) -> bool {
    py_isspace(c) || ".:;,=/+[]\\(".contains(c)
}

/// `_SKIP_RE`: `^(?:rem(?:\s|$)|::|:[A-Za-z_])`
pub(super) fn skip_re(s: &str) -> bool {
    if ci_prefix(s, "rem").is_some_and(|i| end_or(s, i, py_isspace)) || s.starts_with("::") {
        return true;
    }
    let mut cs = s.chars();
    cs.next() == Some(':') && cs.next().is_some_and(ci_word_char)
}

/// `_REM_RE`: `^(?:rem<DELIM>|::)`
pub(super) fn rem_re(s: &str) -> bool {
    ci_prefix(s, "rem").is_some_and(|i| end_or(s, i, is_delim)) || s.starts_with("::")
}

/// `_TEXT_RE`: `^(?:echo|title)<DELIM>`
pub(super) fn text_re(s: &str) -> bool {
    ["echo", "title"].iter().any(|w| ci_prefix(s, w).is_some_and(|i| end_or(s, i, is_delim)))
}

/// `_COND_RE`: `^(?:if|for|else)(?=$|[\s(\"])`
pub(super) fn cond_re(s: &str) -> bool {
    ["if", "for", "else"]
        .iter()
        .any(|w| ci_prefix(s, w).is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == '(' || c == '"')))
}

/// `_JUMP_RE`: `^(?:goto(?=$|[\s:])|call\s*:)`
pub(super) fn jump_re(s: &str) -> bool {
    if ci_prefix(s, "goto").is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == ':')) {
        return true;
    }
    ci_prefix(s, "call").is_some_and(|i| py_lstrip(&s[i..]).starts_with(':'))
}

/// `_JUMP_ANY_RE.search`: a jump at the start or after whitespace / '('.
pub(super) fn jump_any(s: &str) -> bool {
    jump_re(s) || s.char_indices().any(|(b, c)| (py_isspace(c) || c == '(') && jump_re(&s[b + c.len_utf8()..]))
}

/// `_EXIT_RE`: `^exit(?=$|[\s/])`
pub(super) fn exit_re(s: &str) -> bool {
    ci_prefix(s, "exit").is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == '/'))
}

/// `_DELAYED_RE.search`: `![^!\r\n]+!`
pub(super) fn has_delayed(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    (0..c.len()).any(|i| {
        if c[i] != '!' {
            return false;
        }
        let mut j = i + 1;
        while j < c.len() && !matches!(c[j], '!' | '\r' | '\n') {
            j += 1;
        }
        j > i + 1 && j < c.len() && c[j] == '!'
    })
}

/// `_SET_RE`: `^set\s+(?!/)(")?([^=\s"]+)=(.*)$` -> (quoted, name, value).
pub(super) fn set_re(s: &str) -> Option<(bool, &str, &str)> {
    let i = ci_prefix(s, "set")?;
    let rest = &s[i..];
    let after = py_lstrip(rest);
    if after.len() == rest.len() || after.starts_with('/') {
        return None;
    }
    let (quoted, after) = match after.strip_prefix('"') {
        Some(a) => (true, a),
        None => (false, after),
    };
    let end = after.find(|c: char| c == '=' || c == '"' || py_isspace(c)).unwrap_or(after.len());
    if end == 0 || !after[end..].starts_with('=') {
        return None;
    }
    Some((quoted, &after[..end], dot_star_end(&after[end + 1..])?))
}

/// `_CD_RE`: `^(?:cd|chdir|pushd)(?=[\s\"/])(?:\s*/d)?\s*(.*)$` -> the target text.
pub(super) fn cd_re(s: &str) -> Option<&str> {
    let i = ["cd", "chdir", "pushd"].iter().find_map(|w| ci_prefix(s, w))?;
    if !next_is(s, i, |c| py_isspace(c) || c == '"' || c == '/') {
        return None;
    }
    let mut rest = &s[i..];
    let ws = py_lstrip(rest);
    if let Some(after) = ws.strip_prefix('/')
        && after.chars().next().is_some_and(|c| ci_char(c, 'd'))
    {
        rest = &after[1..];
    }
    dot_star_end(py_lstrip(rest))
}

/// `_PY_RE.fullmatch`: `python(?:\d+(?:\.\d+)*)?w?|pyw?` with IGNORECASE.
pub(super) fn py_re_full(name: &str) -> bool {
    let w_end = |r: &str| r.is_empty() || (r.chars().count() == 1 && r.chars().all(|c| ci_char(c, 'w')));
    if let Some(i) = ci_prefix(name, "python") {
        let mut r = &name[i..];
        let d = r.bytes().take_while(u8::is_ascii_digit).count();
        if d > 0 {
            r = &r[d..];
            while let Some(after) = r.strip_prefix('.') {
                let d = after.bytes().take_while(u8::is_ascii_digit).count();
                if d == 0 {
                    break;
                }
                r = &after[d..];
            }
        }
        if w_end(r) {
            return true;
        }
    }
    ci_prefix(name, "py").is_some_and(|i| w_end(&name[i..]))
}

/// `_FLAG_OPT_RE.fullmatch`: `-[uBOEIsSq]+`
pub(super) fn flag_opt_full(tok: &str) -> bool {
    tok.strip_prefix('-').is_some_and(|r| !r.is_empty() && r.chars().all(|c| "uBOEIsSq".contains(c)))
}

/// `_PY_VERSION_RE.fullmatch`: `-(?:[23](?:\.\d+)?(?:-(?:32|64))?|V:\S+)`
pub(super) fn py_version_full(tok: &str) -> bool {
    let Some(r) = tok.strip_prefix('-') else { return false };
    if let Some(v) = r.strip_prefix("V:") {
        return !v.is_empty() && !v.chars().any(py_isspace);
    }
    let Some(mut r) = r.strip_prefix(['2', '3']) else { return false };
    if let Some(after) = r.strip_prefix('.') {
        let d = after.bytes().take_while(u8::is_ascii_digit).count();
        if d > 0 {
            r = &after[d..];
        }
    }
    matches!(r, "" | "-32" | "-64")
}

/// `re.match(r"-[A-Za-z]*[cm]", tok)`: a c or m in the run of letters after the dash.
pub(super) fn runs_other_code(tok: &str) -> bool {
    tok.strip_prefix('-')
        .is_some_and(|r| r.chars().take_while(char::is_ascii_alphabetic).any(|c| c == 'c' || c == 'm'))
}

// ------------------------------------------------------------------------------------------- text helpers
const CP1252_HIGH: [Option<char>; 32] = {
    const fn c(u: u32) -> Option<char> {
        char::from_u32(u)
    }
    [c(0x20AC), None, c(0x201A), c(0x0192), c(0x201E), c(0x2026), c(0x2020), c(0x2021), c(0x02C6), c(0x2030),
     c(0x0160), c(0x2039), c(0x0152), None, c(0x017D), None, None, c(0x2018), c(0x2019), c(0x201C), c(0x201D),
     c(0x2022), c(0x2013), c(0x2014), c(0x02DC), c(0x2122), c(0x0161), c(0x203A), c(0x0153), None, c(0x017E),
     c(0x0178)]
};

/// Python's strict cp1252 codec (0x81, 0x8D, 0x8F, 0x90, 0x9D are undefined).
pub fn decode_cp1252(raw: &[u8]) -> Option<String> {
    raw.iter()
        .map(|&b| if (0x80..0xA0).contains(&b) { CP1252_HIGH[(b - 0x80) as usize] } else { Some(b as char) })
        .collect()
}

/// read_bat_text's decoding of the bytes read: utf-8-sig, then the ANSI code page (`mbcs`, which the caller
/// supplies as `ansi`; None where it fails), then cp1252, then UTF-8 with U+FFFD for bad bytes.
pub fn decode_bat_bytes(raw: &[u8], ansi: impl Fn(&[u8]) -> Option<String>) -> String {
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    if let Ok(s) = std::str::from_utf8(body) {
        return s.to_string();
    }
    if let Some(s) = ansi(raw) {
        return s;
    }
    if let Some(s) = decode_cp1252(raw) {
        return s;
    }
    String::from_utf8_lossy(raw).into_owned()
}

/// Physical lines joined across `^` continuations (handles \r\r\n, which some launchers contain).
pub fn logical_lines(text: &str) -> Vec<String> {
    let mut norm = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\r' {
            while it.peek() == Some(&'\r') {
                it.next();
            }
            if it.peek() == Some(&'\n') {
                it.next();
            }
            norm.push('\n');
        } else {
            norm.push(c);
        }
    }
    let lines: Vec<&str> = norm.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let mut line = lines[i].to_string();
        while line.ends_with('^') && !line.ends_with("^^") && i + 1 < lines.len() {
            i += 1;
            line.pop();
            line.push_str(lines[i]);
        }
        out.push(line);
        i += 1;
    }
    out
}

/// %~dp0 and friends, %VAR% (bat-local `set` first, then the environment; unknown -> empty), %% -> %.
///
/// Batch arguments (%1..%9, %~1..%~9, %*) are empty: Agent Start launches the server without any.
/// %VAR:~a,b% / %VAR:x=y% are not evaluated: they become EXPR_MARK, and a launch line holding it is refused.
pub fn expand_vars(s: &str, bat_path: &str, variables: &HashMap<String, String>, cwd: &str, fs: &dyn BatFs)
                   -> String {
    let (drive, tail) = splitdrive(bat_path);
    let (mut folder, base) = split(tail);
    let (stem, ext) = splitext(&base);
    if !folder.ends_with(['\\', '/']) {
        folder.push('\\');
    }
    let c: Vec<char> = s.chars().collect();
    let n = c.len();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < n {
        if c[i] != '%' || i + 1 >= n {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let nx = c[i + 1];
        if nx == '~' {
            let mut j = i + 2;
            while j < n && c[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j < n && c[j] == '0' {
                let mods: String = c[i + 2..j].iter().collect::<String>().to_lowercase();
                if mods.is_empty() || mods.contains('f') {
                    out.push_str(bat_path);
                } else {
                    for (flag, part) in [('d', drive), ('p', folder.as_str()), ('n', stem), ('x', ext)] {
                        if mods.contains(flag) {
                            out.push_str(part);
                        }
                    }
                }
                i = j + 1;
                continue;
            }
            if j < n && ('1'..='9').contains(&c[j]) {
                i = j + 1;
                continue;
            }
        }
        if nx == '*' {
            i += 2;
            continue;
        }
        if nx.is_ascii_digit() {
            if nx == '0' {
                out.push_str(bat_path);
            }
            i += 2;
            continue;
        }
        if nx == '%' {
            out.push('%');
            i += 2;
            continue;
        }
        let mut j = i + 1;
        while j < n && !matches!(c[j], '%' | '\r' | '\n') {
            j += 1;
        }
        if j < n && c[j] == '%' {
            let name: String = c[i + 1..j].iter().collect();
            if name.contains(':') {
                out.push(EXPR_MARK);
            } else {
                let key = name.to_uppercase();
                if key == "CD" {
                    out.push_str(cwd);
                } else if let Some(v) = variables.get(&key) {
                    out.push_str(v);
                } else if let Some(v) = fs.env_var(&key) {
                    out.push_str(&v);
                }
            }
            i = j + 1;
            continue;
        }
        out.push('%');
        i += 1;
    }
    out
}

/// (operator, segment) pairs: the line split at unquoted & && | ||, with redirections removed (see Python).
pub(super) fn split_ops(line: &str, keep_parens: bool) -> Vec<(String, String)> {
    let c: Vec<char> = line.chars().collect();
    let n = c.len();
    let mut segs: Vec<(String, String)> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    let mut op = String::new();
    let mut in_q = false;
    let mut i = 0;
    while i < n {
        let ch = c[i];
        if ch == '"' {
            in_q = !in_q;
            cur.push(ch);
        } else if in_q {
            cur.push(ch);
        } else if ch == '^' && i + 1 < n {
            i += 1;
            cur.push(c[i]);
        } else if ch == '&' || ch == '|' {
            let mut nxt = ch.to_string();
            if i + 1 < n && c[i + 1] == ch {
                nxt.push(ch);
                i += 1;
            }
            segs.push((std::mem::replace(&mut op, nxt), cur.drain(..).collect()));
        } else if ch == '<' || ch == '>' {
            if cur.last().is_some_and(char::is_ascii_digit) && (cur.len() == 1 || py_isspace(cur[cur.len() - 2])) {
                cur.pop(); // the handle number of "2>"
            }
            i += 1;
            if ch == '>' && i < n && c[i] == '>' {
                i += 1;
            }
            while i < n && (c[i] == ' ' || c[i] == '\t') {
                i += 1;
            }
            if i < n && c[i] == '&' {
                // >&1 / 2>&1: a handle duplication
                i += 1;
                while i < n && c[i].is_ascii_digit() {
                    i += 1;
                }
            } else {
                // exactly one target word
                let mut q = false;
                while i < n {
                    let cc = c[i];
                    if cc == '"' {
                        q = !q;
                    } else if !q && " \t&|<>)".contains(cc) {
                        break;
                    } else if !q && cc == '^' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            cur.push(' ');
            continue;
        } else if (ch == '(' || ch == ')') && !keep_parens {
            cur.push(' ');
        } else {
            cur.push(ch);
        }
        i += 1;
    }
    segs.push((op, cur.into_iter().collect()));
    segs.into_iter()
        .filter_map(|(o, s)| {
            let t = py_strip(&s);
            (!t.is_empty()).then(|| (o, t.to_string()))
        })
        .collect()
}

/// `_split(line, keep_parens)`: public for the golden checks.
pub fn split_with_ops(line: &str, keep_parens: bool) -> Vec<(String, String)> {
    split_ops(line, keep_parens)
}

/// Split one logical line at unquoted & | and drop redirections; unquoted ( ) and ^ escapes are removed.
pub fn split_commands(line: &str) -> Vec<String> {
    split_ops(line, false).into_iter().map(|(_, s)| s).collect()
}

/// Unquoted ( ) -> spaces (block / if-body punctuation, not arguments).
pub(super) fn unparen(seg: &str) -> String {
    let mut in_q = false;
    seg.chars()
        .map(|ch| {
            if ch == '"' {
                in_q = !in_q;
            }
            if (ch == '(' || ch == ')') && !in_q { ' ' } else { ch }
        })
        .collect()
}

pub(super) fn paren_delta(seg: &str) -> i64 {
    let (mut depth, mut in_q) = (0, false);
    for ch in seg.chars() {
        if ch == '"' {
            in_q = !in_q;
        } else if !in_q && ch == '(' {
            depth += 1;
        } else if !in_q && ch == ')' {
            depth -= 1;
        }
    }
    depth
}

/// Split a command line the way the Microsoft C runtime (and so python.exe) does.
pub fn tokenize(cmdline: &str) -> Vec<String> {
    let c: Vec<char> = cmdline.chars().collect();
    let n = c.len();
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut in_q, mut have) = (false, false);
    let mut i = 0;
    while i < n {
        let ch = c[i];
        if ch == '\\' {
            let mut j = i;
            while j < n && c[j] == '\\' {
                j += 1;
            }
            let count = j - i;
            if j < n && c[j] == '"' {
                cur.push_str(&"\\".repeat(count / 2));
                if count % 2 == 1 {
                    cur.push('"');
                    i = j + 1;
                } else {
                    i = j;
                }
            } else {
                cur.push_str(&"\\".repeat(count));
                i = j;
            }
            have = true;
            continue;
        }
        if ch == '"' {
            in_q = !in_q;
            have = true;
        } else if (ch == ' ' || ch == '\t') && !in_q {
            if have {
                args.push(std::mem::take(&mut cur));
                have = false;
            }
        } else {
            cur.push(ch);
            have = true;
        }
        i += 1;
    }
    if have {
        args.push(cur);
    }
    args
}

/// A digit other than ASCII 0-9 (Unicode Nd and the other numeric chars Python's `isdigit()` accepts, e.g. '²').
fn odd_digit(c: char) -> bool {
    c.is_numeric() && !c.is_ascii_digit()
}

/// Stricter than Python and cmd: true when a non-ASCII digit follows '%' in the raw line (Python's `\d` reads
/// `%٣` as an argument reference, this port would read a variable name), or stands right before '>' / '<' or
/// right after '>&' in the raw or expanded line (Python's `isdigit()` takes it as a handle number).
pub(super) fn digit_trap(raw: &str, expanded: &str) -> bool {
    let pct = |s: &str| s.chars().zip(s.chars().skip(1)).any(|(a, b)| a == '%' && odd_digit(b));
    let redir = |s: &str| {
        let c: Vec<char> = s.chars().collect();
        (0..c.len()).any(|i| {
            if matches!(c[i], '>' | '<') && i > 0 && odd_digit(c[i - 1]) {
                return true;
            }
            if c[i] == '&' && c.get(i + 1).is_some_and(|n| odd_digit(*n)) {
                let mut k = i;
                while k > 0 && matches!(c[k - 1], ' ' | '\t') {
                    k -= 1;
                }
                return k > 0 && c[k - 1] == '>';
            }
            false
        })
    };
    pct(raw) || redir(raw) || redir(expanded)
}
