//! Port of `launcher_bat.py` (the parser; the .bat is only READ, never executed): turn a Strata `run-*.bat` into
//! the argv Agent Start launches itself. The rules, their order and the LauncherError texts are Python's; see the
//! Python module docstring for what is accepted and refused (strict interpreter / option rules, one unconditional
//! launch line, no jumps before it, no unevaluated expansions) and for safe mode (`safe = true`: every path is
//! vetted by its text and the drive type before anything is touched).
//!
//! This crate does no I/O: every file-system or OS query (abspath, isfile, stat, reading the --config file, the
//! drive type, environment variables, `shutil.which`) goes through [`BatFs`], which the caller supplies.
//! Reading the .bat file and `list_launchers` stay with the caller ([`check_bat_path`] holds parse_bat's checks);
//! the decoding step is [`decode_bat_bytes`].
//!
//! The regular expressions are hand-written matchers. `re.IGNORECASE` is matched exactly as Python's `re` does for
//! the ASCII words used here (one char per char, plus sre's extra equivalences: 'ı'/'İ' match "i", 'ſ' matches
//! "s", the Kelvin sign matches "k"); `\s` and `str.strip()` use Python's whitespace ([`py_isspace`]).
//!
//! Where this port differs from Python (inputs no launcher contains; each difference refuses or ignores more):
//! - `\d` (`%N`, the python3.12 / -3.12 version forms), `str.isdigit()` (the handle number of `2>`, `>&1`) and
//!   `int()` (--port) accept every Unicode decimal digit in Python; here only ASCII 0-9 are digits. Where that
//!   would make this port read a line differently (a non-ASCII digit after '%', right before '>' / '<' or right
//!   after '>&'), the line is refused (stricter than Python and cmd); elsewhere such a digit is plain text, so a
//!   version form or a --port with one is refused.
//! - The %VAR:~a,b% / %VAR:x=y% / !VAR! refusal also runs on the tokens (Python checks only the flat line, so
//!   `serve\server.p""y !X!` slips through there).
//! - Reading the file is the caller's: [`check_bat_path`] before the read, [`bat_text_from_bytes`] after it.
//! - The --config JSON (model name) is read with serde_json: Python's json also accepts NaN / Infinity, numbers
//!   beyond f64, lone surrogate escapes and nesting deeper than 128; for those this port uses the file name.
//! - `configured_bat` / `same_launch`: a list or object in launcher_bat / strata_dir / launch_cwd is turned into its
//!   repr by Python's `str()` (a path nobody has); here it counts as empty.
//! - `missing_files` on a LauncherInfo whose argv has no serve\server.py (never made by the parser): Python raises
//!   StopIteration; here that check is skipped.
//! - `normcase` maps one char to one char with Rust's Unicode tables; Windows' LCMapStringEx may differ for rare
//!   chars (see `ntpath::normcase`).

use std::collections::HashMap;
use std::fmt;

use serde_json::{Map, Value};

use crate::ntpath::{basename, dirname, isabs, join, normcase, normpath, split, splitdrive, splitext};
use crate::pyutil::{py_isspace, py_lstrip, py_repr, py_strip};

pub const DEFAULT_PORT: u16 = 8080;
pub const MAX_BAT_BYTES: usize = 256 * 1024;
/// safe mode: a larger --config is refused (never opened)
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// GetDriveTypeW
pub const DRIVE_FIXED: u32 = 3;
/// config.json keys derived from the chosen launcher (written together, applied together)
pub const LAUNCHER_KEYS: [&str; 7] =
    ["launcher_bat", "launch_cmd", "launch_cwd", "strata_dir", "port", "endpoint_url", "model_name"];
/// -X keys allowed before serve\server.py (sorted, as the refusal message lists them)
pub const X_OPTIONS: [&str; 8] = ["dev", "faulthandler", "frozen_modules", "importtime", "int_max_str_digits",
                                  "no_debug_ranges", "utf8", "warn_default_encoding"];
/// expand_vars() puts this in place of %VAR:~a,b% / %VAR:x=y%, which it does not evaluate
pub const EXPR_MARK: char = '\u{e000}';
pub const CLOUD_ATTRS: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
const MARK: &str = "serve\\server.py";

/// The .bat cannot be used as a Strata launcher; the text is a short message for the Settings dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherError(pub String);

impl fmt::Display for LauncherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LauncherError {}

type Res<T> = Result<T, LauncherError>;

fn fail<T>(msg: String) -> Res<T> {
    Err(LauncherError(msg))
}

/// What `os.stat` says about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    /// S_ISREG(st_mode)
    pub regular: bool,
    pub size: u64,
    /// st_file_attributes
    pub attributes: u32,
}

/// Every file-system and OS query the parser makes; the system crate implements it for the real PC.
pub trait BatFs {
    /// `os.path.abspath`
    fn abspath(&self, path: &str) -> String;
    /// `os.path.isfile`
    fn isfile(&self, path: &str) -> bool;
    /// GetDriveTypeW("X:\\") == DRIVE_FIXED; `letter` is always an ASCII letter.
    fn drive_is_fixed(&self, letter: char) -> bool;
    /// The value of the first environment variable whose name, upper-cased, is `key_upper` (PATH, PATHEXT, %VAR%).
    fn env_var(&self, key_upper: &str) -> Option<String>;
    /// `shutil.which(name)`
    fn which(&self, name: &str) -> Option<String>;
    /// `os.stat`; None where it raises.
    fn stat(&self, path: &str) -> Option<FileStat>;
    /// The first `max_bytes` bytes of the file; None where `open` / `read` raise OSError.
    fn read_file(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>>;
}

// ------------------------------------------------------------------------------------------- regex stand-ins
/// One char of the text against one ASCII char of an IGNORECASE pattern.
fn ci_char(c: char, want: char) -> bool {
    if c.is_ascii() {
        return c.to_ascii_lowercase() == want;
    }
    matches!((want, c), ('i', '\u{130}' | '\u{131}') | ('s', '\u{17f}') | ('k', '\u{212a}'))
}

/// Byte length of `word` (lower-case ASCII) matched with IGNORECASE at the start of `s`.
fn ci_prefix(s: &str, word: &str) -> Option<usize> {
    let mut it = s.char_indices();
    for w in word.chars() {
        let (_, c) = it.next()?;
        if !ci_char(c, w) {
            return None;
        }
    }
    Some(it.next().map_or(s.len(), |(b, _)| b))
}

fn ci_full(s: &str, word: &str) -> bool {
    ci_prefix(s, word) == Some(s.len())
}

/// `[A-Za-z_]` with IGNORECASE: sre compares the simple lower case, and adds 'ı' and 'ſ'.
fn ci_word_char(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// `(?=$|[class])` at byte offset `at` (every class used here holds `\s`, so "before a final \n" is covered).
fn end_or(s: &str, at: usize, f: impl Fn(char) -> bool) -> bool {
    s[at..].chars().next().is_none_or(f)
}

fn next_is(s: &str, at: usize, f: impl Fn(char) -> bool) -> bool {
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
fn skip_re(s: &str) -> bool {
    if ci_prefix(s, "rem").is_some_and(|i| end_or(s, i, py_isspace)) || s.starts_with("::") {
        return true;
    }
    let mut cs = s.chars();
    cs.next() == Some(':') && cs.next().is_some_and(ci_word_char)
}

/// `_REM_RE`: `^(?:rem<DELIM>|::)`
fn rem_re(s: &str) -> bool {
    ci_prefix(s, "rem").is_some_and(|i| end_or(s, i, is_delim)) || s.starts_with("::")
}

/// `_TEXT_RE`: `^(?:echo|title)<DELIM>`
fn text_re(s: &str) -> bool {
    ["echo", "title"].iter().any(|w| ci_prefix(s, w).is_some_and(|i| end_or(s, i, is_delim)))
}

/// `_COND_RE`: `^(?:if|for|else)(?=$|[\s(\"])`
fn cond_re(s: &str) -> bool {
    ["if", "for", "else"]
        .iter()
        .any(|w| ci_prefix(s, w).is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == '(' || c == '"')))
}

/// `_JUMP_RE`: `^(?:goto(?=$|[\s:])|call\s*:)`
fn jump_re(s: &str) -> bool {
    if ci_prefix(s, "goto").is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == ':')) {
        return true;
    }
    ci_prefix(s, "call").is_some_and(|i| py_lstrip(&s[i..]).starts_with(':'))
}

/// `_JUMP_ANY_RE.search`: a jump at the start or after whitespace / '('.
fn jump_any(s: &str) -> bool {
    jump_re(s) || s.char_indices().any(|(b, c)| (py_isspace(c) || c == '(') && jump_re(&s[b + c.len_utf8()..]))
}

/// `_EXIT_RE`: `^exit(?=$|[\s/])`
fn exit_re(s: &str) -> bool {
    ci_prefix(s, "exit").is_some_and(|i| end_or(s, i, |c| py_isspace(c) || c == '/'))
}

/// `_DELAYED_RE.search`: `![^!\r\n]+!`
fn has_delayed(s: &str) -> bool {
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
fn set_re(s: &str) -> Option<(bool, &str, &str)> {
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
fn cd_re(s: &str) -> Option<&str> {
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
fn py_re_full(name: &str) -> bool {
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
fn flag_opt_full(tok: &str) -> bool {
    tok.strip_prefix('-').is_some_and(|r| !r.is_empty() && r.chars().all(|c| "uBOEIsSq".contains(c)))
}

/// `_PY_VERSION_RE.fullmatch`: `-(?:[23](?:\.\d+)?(?:-(?:32|64))?|V:\S+)`
fn py_version_full(tok: &str) -> bool {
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
fn runs_other_code(tok: &str) -> bool {
    tok.strip_prefix('-')
        .is_some_and(|r| r.chars().take_while(char::is_ascii_alphabetic).any(|c| c == 'c' || c == 'm'))
}

// ------------------------------------------------------------------------------------------- safe-mode paths
/// `_RESERVED_RE.fullmatch` (IGNORECASE): con|prn|aux|nul|clock$|conin$|conout$|com[0-9¹²³]|lpt[0-9¹²³]
fn reserved_name(part: &str) -> bool {
    if ["con", "prn", "aux", "nul", "clock$", "conin$", "conout$"].iter().any(|w| ci_full(part, w)) {
        return true;
    }
    ["com", "lpt"].iter().any(|w| {
        ci_prefix(part, w).is_some_and(|i| {
            let mut r = part[i..].chars();
            r.next().is_some_and(|c| c.is_ascii_digit() || matches!(c, '\u{b9}' | '\u{b2}' | '\u{b3}'))
                && r.next().is_none()
        })
    })
}

/// Why `path` must not be touched by an automatic scan, or None when it is an absolute path on a local fixed
/// drive. String checks + the drive type only: never touches the path itself.
pub fn unsafe_path_reason(path: &str, fs: &dyn BatFs) -> Option<&'static str> {
    if path.is_empty() {
        return Some("empty path");
    }
    let s = path.replace('/', "\\");
    if s.contains('\0') {
        return Some("invalid path");
    }
    if s.starts_with("\\\\") || s.starts_with("\\??\\") {
        return Some("network (UNC) or device path");
    }
    let c: Vec<char> = s.chars().take(3).collect();
    if !(c.len() == 3 && c[0].is_ascii_alphabetic() && c[1] == ':' && c[2] == '\\') {
        return Some("not an absolute path on a local drive");
    }
    let tail = &s[3..];
    if tail.chars().any(|c| ":?*\"<>|".contains(c)) {
        return Some("device, stream or wildcard path");
    }
    for part in tail.split('\\') {
        if reserved_name(part.split('.').next().unwrap_or("").trim_end_matches(' ')) {
            return Some("reserved device name");
        }
    }
    if !fs.drive_is_fixed(c[0]) {
        return Some("not on a local fixed drive");
    }
    None
}

pub fn is_local_fixed_path(path: &str, fs: &dyn BatFs) -> bool {
    unsafe_path_reason(path, fs).is_none()
}

fn require_safe(path: &str, what: &str, fs: &dyn BatFs) -> Res<()> {
    match unsafe_path_reason(path, fs) {
        Some(reason) => fail(format!("{what} rejected ({reason}): {path}")),
        None => Ok(()),
    }
}

/// A free argv element: refuse UNC / device paths and drive paths that are not on a local fixed drive.
fn require_safe_token(tok: &str, bat_name: &str, fs: &dyn BatFs) -> Res<()> {
    let second = tok.split_once('=').map(|(_, v)| v);
    for cand in [Some(tok), second].into_iter().flatten() {
        if cand.is_empty() {
            continue;
        }
        let c = cand.trim_matches('"').replace('/', "\\");
        if c.starts_with("\\\\") || c.starts_with("\\??\\") {
            return fail(format!("{bat_name}: argument rejected (network (UNC) or device path): {tok}"));
        }
        let mut cs = c.chars();
        let letter = cs.next();
        if let Some(l) = letter
            && l.is_ascii_alphabetic()
            && cs.next() == Some(':')
            && cs.next() != Some(':')
            && !fs.drive_is_fixed(l)
        {
            return fail(format!("{bat_name}: argument rejected (not on a local fixed drive): {tok}"));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------- LauncherInfo
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInfo {
    /// absolute path of the .bat
    pub bat_path: String,
    /// python, serve\server.py, args... (absolute paths, no --open)
    pub argv: Vec<String>,
    /// directory the .bat runs the server from
    pub cwd: String,
    /// Strata install root (parent of serve\)
    pub strata_dir: String,
    pub port: u16,
    /// --config file, absolute
    pub config_path: Option<String>,
    pub model_name: String,
    /// the --host given after serve\server.py (last one wins)
    pub host: Option<String>,
}

impl LauncherInfo {
    /// True when --host is not a loopback address: other devices on the network can reach the server.
    pub fn exposed(&self) -> bool {
        self.host.as_deref().is_some_and(|h| !is_loopback_host(h))
    }

    pub fn endpoint_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    pub fn bat_name(&self) -> String {
        basename(&self.bat_path)
    }

    /// engine-neutral name (engines/base.py)
    pub fn path(&self) -> &str {
        &self.bat_path
    }

    pub fn file_name(&self) -> String {
        self.bat_name()
    }

    /// One read-only line for the Settings dialog: model · config file · port.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.model_name.clone()];
        if let Some(c) = self.config_path.as_deref().filter(|c| !c.is_empty()) {
            parts.push(basename(c));
        }
        parts.push(format!("port {}", self.port));
        if self.exposed() {
            parts.push(format!("listens on {} (reachable from other devices)", self.host.as_deref().unwrap_or("")));
        }
        parts.join(" · ")
    }
}

fn ipv4(s: &str) -> Option<u32> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut ip = 0u32;
    for p in parts {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 3 || (p != "0" && p.starts_with('0')) {
            return None;
        }
        let v: u32 = p.parse().ok()?;
        if v > 255 {
            return None;
        }
        ip = ip << 8 | v;
    }
    Some(ip)
}

fn ipv6(s: &str) -> Option<u128> {
    let addr = match s.split_once('%') {
        Some((a, scope)) if !scope.is_empty() && !scope.contains('%') => a,
        Some(_) => return None,
        None => s,
    };
    if addr.is_empty() || addr.chars().count() > 45 {
        return None;
    }
    let mut parts: Vec<String> = addr.split(':').map(str::to_string).collect();
    if parts.len() < 3 {
        return None;
    }
    if parts.last().is_some_and(|p| p.contains('.')) {
        let v4 = ipv4(&parts.pop()?)?;
        parts.push(format!("{:x}", v4 >> 16));
        parts.push(format!("{:x}", v4 & 0xFFFF));
    }
    if parts.len() > 9 {
        return None;
    }
    let n = parts.len();
    let mut skip = None;
    for (i, p) in parts.iter().enumerate().take(n - 1).skip(1) {
        if p.is_empty() {
            if skip.is_some() {
                return None;
            }
            skip = Some(i);
        }
    }
    let (hi, lo, skipped) = match skip {
        Some(k) => {
            let (mut hi, mut lo) = (k, n - k - 1);
            if parts[0].is_empty() {
                hi -= 1;
                if hi > 0 {
                    return None;
                }
            }
            if parts[n - 1].is_empty() {
                lo -= 1;
                if lo > 0 {
                    return None;
                }
            }
            if hi + lo >= 8 {
                return None;
            }
            (hi, lo, 8 - (hi + lo))
        }
        None => {
            if n != 8 || parts[0].is_empty() || parts[n - 1].is_empty() {
                return None;
            }
            (n, 0, 0)
        }
    };
    let hextet = |h: &str| -> Option<u128> {
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit()) || h.len() > 4 {
            return None;
        }
        u128::from_str_radix(h, 16).ok()
    };
    let mut ip: u128 = 0;
    for p in &parts[..hi] {
        ip = ip << 16 | hextet(p)?;
    }
    ip = ip.checked_shl(16 * skipped as u32).unwrap_or(0); // "::" alone skips all 128 bits
    for p in &parts[n - lo..] {
        ip = ip << 16 | hextet(p)?;
    }
    Some(ip)
}

/// localhost / 127.x.x.x / ::1 (brackets allowed). '' , 0.0.0.0, :: , a LAN address or any other name: false.
pub fn is_loopback_host(host: &str) -> bool {
    let h = py_strip(host).trim_matches(['[', ']']).trim_end_matches('.').to_lowercase();
    if h == "localhost" {
        return true;
    }
    if h.contains('/') {
        return false;
    }
    if let Some(v4) = ipv4(&h) {
        return v4 >> 24 == 127;
    }
    match ipv6(&h) {
        Some(ip) if ip >> 32 == 0xFFFF => (ip as u32) >> 24 == 127,
        Some(ip) => ip == 1,
        None => false,
    }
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
fn split_ops(line: &str, keep_parens: bool) -> Vec<(String, String)> {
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
fn unparen(seg: &str) -> String {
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

fn paren_delta(seg: &str) -> i64 {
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

// ------------------------------------------------------------------------------------------- parsing
/// `tok` names serve\server.py (a found launcher's script; strata_finder uses the same rule).
pub fn is_server_script(tok: &str) -> bool {
    let t = normcase(tok);
    t == MARK || t.ends_with(&format!("\\{MARK}"))
}

fn exe_name(tok: &str) -> String {
    basename(&tok.replace('/', "\\"))
}

/// python[N[.N]][w] / py / pyw, with no extension or .exe (never .bat/.cmd/.com or another program).
pub fn is_python(tok: &str) -> bool {
    let name = exe_name(tok);
    let name = if name.to_lowercase().ends_with(".exe") { &name[..name.len() - 4] } else { &name[..] };
    py_re_full(name)
}

fn looks_like_python(tok: &str) -> bool {
    exe_name(tok).to_lowercase().starts_with("py")
}

fn abs(path: &str, cwd: &str) -> String {
    normpath(&if isabs(path) { path.to_string() } else { join(cwd, path) })
}

fn shim_error(path: &str) -> LauncherError {
    LauncherError(format!("The launcher must run python.exe directly, not a .bat/.cmd shim: {path}"))
}

fn ends_with_ci(s: &str, suffix: &str) -> bool {
    s.to_lowercase().ends_with(suffix)
}

fn path_dirs(fs: &dyn BatFs) -> Vec<String> {
    let path = fs.env_var("PATH").unwrap_or_default();
    path.split(';').map(|d| py_strip(d).trim_matches('"').to_string()).filter(|d| !d.is_empty()).collect()
}

/// Absolute path of the interpreter, always ending in .exe (Popen would run a .bat/.cmd through cmd.exe).
fn resolve_interpreter(tok: &str, cwd: &str, safe: bool, fs: &dyn BatFs) -> Res<String> {
    let has_exe = ends_with_ci(tok, ".exe");
    if isabs(tok) || tok.contains('\\') || tok.contains('/') {
        let full = abs(tok, cwd);
        if safe {
            require_safe(&full, "Python", fs)?;
        }
        if has_exe {
            return Ok(full);
        }
        if !fs.isfile(&format!("{full}.exe")) {
            for ext in [".com", ".bat", ".cmd"] {
                let p = format!("{full}{ext}");
                if fs.isfile(&p) {
                    return Err(shim_error(&p));
                }
            }
        }
        return Ok(format!("{full}.exe"));
    }
    let exe = if has_exe { tok.to_string() } else { format!("{tok}.exe") };
    let local = normpath(&join(cwd, &exe));
    if safe {
        return resolve_bare_safe(tok, &exe, has_exe, cwd, local, fs);
    }
    if fs.isfile(&local) {
        return Ok(local); // cmd looks in the current directory first
    }
    for d in path_dirs(fs) {
        let p = join(&d, &exe);
        if fs.isfile(&p) {
            return Ok(normpath(&fs.abspath(&p)));
        }
    }
    if !has_exe
        && let Some(shim) = fs.which(tok)
        && !ends_with_ci(&shim, ".exe")
    {
        return Err(shim_error(&shim));
    }
    Ok(local) // not on disk: missing_files() reports it
}

/// resolve_interpreter for a bare name in safe mode: cwd, then local fixed-drive PATH entries only.
fn resolve_bare_safe(tok: &str, exe: &str, has_exe: bool, cwd: &str, local: String, fs: &dyn BatFs) -> Res<String> {
    require_safe(&local, "Python", fs)?;
    let mut dirs = vec![cwd.to_string()];
    for d in path_dirs(fs) {
        let d = normpath(&d);
        if unsafe_path_reason(&d, fs).is_none() {
            dirs.push(d);
        }
    }
    for d in &dirs {
        let p = join(d, exe);
        if fs.isfile(&p) {
            return Ok(normpath(&p));
        }
    }
    if !has_exe {
        let pathext = fs.env_var("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        let exts: Vec<String> =
            pathext.split(';').map(|e| py_strip(e).to_lowercase()).filter(|e| !e.is_empty()).collect();
        for d in &dirs {
            for ext in &exts {
                if ext != ".exe" {
                    let p = join(d, &format!("{tok}{ext}"));
                    if fs.isfile(&p) {
                        return Err(shim_error(&normpath(&p)));
                    }
                }
            }
        }
    }
    Ok(local)
}

/// First whitespace-delimited word of s (quotes kept; spaces inside quotes allowed) and the rest.
fn next_word(s: &str) -> (&str, &str) {
    let s = py_lstrip(s);
    let mut in_q = false;
    for (i, ch) in s.char_indices() {
        if ch == '"' {
            in_q = !in_q;
        } else if (ch == ' ' || ch == '\t') && !in_q {
            return (&s[..i], &s[i..]);
        }
    }
    (s, "")
}

/// `start ["title"] [/D dir] [/b /min ...] cmd...` (after the word start) -> (cmd..., directory cmd runs in).
fn strip_start(mut s: &str, mut cwd: String) -> (String, String) {
    let mut title_seen = false;
    loop {
        let (word, mut rest) = next_word(s);
        if word.is_empty() {
            return (String::new(), cwd);
        }
        let low = word.to_lowercase();
        if word.starts_with('"') && !title_seen {
            title_seen = true;
        } else if low == "/d" {
            let (target, r) = next_word(rest);
            rest = r;
            let t = target.trim_matches('"');
            if !t.is_empty() {
                cwd = abs(t, &cwd);
            }
        } else if low.starts_with("/d") {
            cwd = abs(word[2..].trim_matches('"'), &cwd);
        } else if low == "/node" || low == "/affinity" {
            rest = next_word(rest).1;
        } else if !low.starts_with('/') {
            return (py_lstrip(s).to_string(), cwd);
        }
        s = rest;
    }
}

/// Remove `call` / `start ...` command prefixes; `start /D dir` sets the directory the command runs in.
fn strip_prefixes(seg: &str, cwd: &str) -> (String, String) {
    let mut s = py_strip(seg).to_string();
    let mut cwd = cwd.to_string();
    loop {
        s = py_lstrip(s.trim_start_matches('@')).to_string();
        if let Some(i) = ci_prefix(&s, "call")
            && next_is(&s, i, py_isspace)
        {
            let after = py_lstrip(&s[i..]);
            if !after.starts_with(':') {
                s = after.to_string();
                continue;
            }
        }
        if let Some(i) = ci_prefix(&s, "start")
            && end_or(&s, i, |c| py_isspace(c) || c == '"' || c == '/')
        {
            (s, cwd) = strip_start(&s[i..], cwd);
            continue;
        }
        return (s, cwd);
    }
}

/// tokens[0] is a python interpreter: the index of serve\server.py if this command runs it, else None.
/// Only interpreter options may come between the two; -c / -m / another script are refused.
fn server_argv(tokens: &[String], bat_name: &str) -> Res<Option<usize>> {
    if !tokens[1..].iter().any(|t| is_server_script(t)) {
        return Ok(None);
    }
    let launcher = matches!(splitext(&exe_name(&tokens[0])).0.to_lowercase().as_str(), "py" | "pyw");
    let mut i = 1;
    while i < tokens.len() {
        let tok = &tokens[i];
        if is_server_script(tok) {
            return Ok(Some(i));
        }
        if flag_opt_full(tok) {
            i += 1;
            continue;
        }
        let head: String = tok.chars().take(2).collect();
        if head == "-X" || head == "-W" {
            let mut value = &tok[2..];
            if value.is_empty() {
                if i + 1 >= tokens.len() {
                    break;
                }
                i += 1;
                value = &tokens[i];
            }
            if head == "-X"
                && !is_server_script(value)
                && !X_OPTIONS.contains(&py_strip(value.split('=').next().unwrap_or("")).to_lowercase().as_str())
            {
                return fail(format!("{bat_name}: python -X {value} before serve\\server.py is not allowed \
                                     (only -X {})", X_OPTIONS.join(", ")));
            }
            if head == "-W" && value.split(':').nth(2).is_some_and(|cat| cat.contains('.')) {
                // python imports a dotted warning category: that would run a module before server.py
                return fail(format!("{bat_name}: python -W {value} imports a module before serve\\server.py \
                                     (not allowed)"));
            }
            i += 1;
            continue;
        }
        if launcher && i == 1 && py_version_full(tok) {
            i += 1;
            continue;
        }
        if runs_other_code(tok) {
            return fail(format!("{bat_name}: python {tok} runs other code instead of serve\\server.py \
                                 (-c / -m are not allowed)"));
        }
        return fail(format!("{bat_name}: \"{tok}\" before serve\\server.py is not allowed (only python options \
                             such as -u, -B, -X utf8 may come first)"));
    }
    Ok(None)
}

/// Loose check for conditional code: some python-like word is followed by serve\server.py.
fn launches_server(tokens: &[String]) -> bool {
    tokens.iter().enumerate().any(|(i, t)| is_server_script(t) && tokens[..i].iter().any(|x| looks_like_python(x)))
}

/// Python's `int(text)` for base 10 (whitespace around, a sign, `_` between digits), as (negative, value),
/// the value saturated at u64::MAX.
fn py_int(text: &str) -> Option<(bool, u64)> {
    let s = py_strip(text);
    let (neg, digits) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let mut v: u64 = 0;
    for b in digits.bytes() {
        match b {
            b'_' => {}
            b'0'..=b'9' => v = v.saturating_mul(10).saturating_add(u64::from(b - b'0')),
            _ => return None,
        }
    }
    Some((neg, v))
}

fn port_value(text: &str, bat_name: &str) -> Res<u16> {
    match py_int(text) {
        Some((false, v)) if (1..=65535).contains(&v) => Ok(v as u16),
        _ => fail(format!("{bat_name}: --port \"{text}\" is not a valid port")),
    }
}

/// safe mode: may the config be opened? (local .json, regular file, <= 1 MB, not a cloud-only placeholder)
fn config_stat_ok(config_path: &str, fs: &dyn BatFs) -> bool {
    if unsafe_path_reason(config_path, fs).is_some() || !ends_with_ci(config_path, ".json") {
        return false;
    }
    fs.stat(config_path)
        .is_some_and(|st| st.regular && st.size <= MAX_CONFIG_BYTES && st.attributes & CLOUD_ATTRS == 0)
}

/// The "model" / "model_name" of a config file's bytes (utf-8-sig JSON object), if it has one.
fn config_model(raw: &[u8]) -> Option<String> {
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let data: Value = serde_json::from_str(std::str::from_utf8(body).ok()?).ok()?;
    let obj = data.as_object()?;
    ["model", "model_name"].iter().find_map(|k| match obj.get(*k) {
        Some(Value::String(s)) if !py_strip(s).is_empty() => Some(py_strip(s).to_string()),
        _ => None,
    })
}

fn chars_after(s: &str, n: usize) -> String {
    s.chars().skip(n).collect()
}

/// The config json's model name if it has one, else the config / .bat file name.
///
/// safe: the config is only opened when config_stat_ok() (checked with a stat first); at most 1 MB is read.
pub fn model_name_for(config_path: Option<&str>, bat_path: &str, safe: bool, fs: &dyn BatFs) -> String {
    if let Some(cp) = config_path.filter(|c| !c.is_empty()) {
        let raw = if safe {
            if config_stat_ok(cp, fs) {
                fs.read_file(cp, MAX_CONFIG_BYTES as usize + 1).filter(|r| r.len() as u64 <= MAX_CONFIG_BYTES)
            } else {
                None
            }
        } else {
            fs.read_file(cp, usize::MAX)
        };
        if let Some(name) = raw.as_deref().and_then(config_model) {
            return name;
        }
        let base = basename(cp);
        let stem = splitext(&base).0;
        return if stem.to_lowercase().starts_with("strata-") && stem.chars().count() > 7 {
            chars_after(stem, 7)
        } else {
            stem.to_string()
        };
    }
    let base = basename(bat_path);
    let stem = splitext(&base).0;
    if stem.to_lowercase().starts_with("run-") && stem.chars().count() > 4 { chars_after(stem, 4) } else { stem.into() }
}

/// A digit other than ASCII 0-9 (Unicode Nd and the other numeric chars Python's `isdigit()` accepts, e.g. '²').
fn odd_digit(c: char) -> bool {
    c.is_numeric() && !c.is_ascii_digit()
}

/// Stricter than Python and cmd: true when a non-ASCII digit follows '%' in the raw line (Python's `\d` reads
/// `%٣` as an argument reference, this port would read a variable name), or stands right before '>' / '<' or
/// right after '>&' in the raw or expanded line (Python's `isdigit()` takes it as a handle number).
fn digit_trap(raw: &str, expanded: &str) -> bool {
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

/// What `parse_bat` checks before it reads the file: a .bat / .cmd name, in safe mode a vetted path (UNC, device
/// paths, reserved names, non-fixed drives are refused before anything is read), and the 256 KB size limit (by
/// `stat`; a file that cannot be stat'ed is left to the read, which fails). Call it before reading the file.
pub fn check_bat_path(path: &str, safe: bool, fs: &dyn BatFs) -> Res<()> {
    let lower = path.to_lowercase();
    if !(lower.ends_with(".bat") || lower.ends_with(".cmd")) {
        return fail("Choose a .bat file".into());
    }
    if safe {
        require_safe(&fs.abspath(path), "Launcher", fs)?;
    }
    if fs.stat(path).is_some_and(|st| st.size > MAX_BAT_BYTES as u64) {
        return fail(format!("{} is too large to be a launcher", basename(path)));
    }
    Ok(())
}

/// `read_bat_text` after the read: `raw` is the first MAX_BAT_BYTES + 1 bytes of the file; refuses a larger file,
/// then decodes (see [`decode_bat_bytes`]).
pub fn bat_text_from_bytes(raw: &[u8], path: &str, ansi: impl Fn(&[u8]) -> Option<String>) -> Res<String> {
    if raw.len() > MAX_BAT_BYTES {
        return fail(format!("{} is too large to be a launcher", basename(path)));
    }
    Ok(decode_bat_bytes(raw, ansi))
}

/// Parse the launcher text (bat_path gives %~dp0 and the starting directory).
///
/// Callers that read a file must call [`check_bat_path`] first (and read through [`bat_text_from_bytes`]): this
/// function only sees text, so the extension, the size limit and safe mode's check of the .bat path BEFORE the read
/// are theirs.
///
/// safe: see the module docs - every path is vetted (string checks + the drive type) before any is touched.
pub fn parse_bat_text(text: &str, bat_path: &str, safe: bool, fs: &dyn BatFs) -> Res<LauncherInfo> {
    let bat_path = fs.abspath(bat_path);
    let bat_name = basename(&bat_path);
    if safe {
        require_safe(&bat_path, "Launcher", fs)?;
    }
    let mut cwd = dirname(&bat_path);
    let mut variables: HashMap<String, String> = HashMap::new();
    let mut found: Option<(Vec<String>, usize, String)> = None; // (argv tokens, index of server.py, directory)
    let mut jumped: Option<String> = None; // a goto / call :label seen before the launch line
    let mut depth: i64 = 0; // ( blocks still open from earlier lines
    let mut stop = false;
    for raw in logical_lines(text) {
        let line = py_strip(py_strip(&raw).trim_start_matches('@'));
        if line.is_empty() || skip_re(line) {
            continue;
        }
        let raw_line = line;
        let line = expand_vars(line, &bat_path, &variables, &cwd, fs);
        if digit_trap(raw_line, &line) {
            return fail(format!("{bat_name}: a digit other than 0-9 follows % or stands next to a redirection \
                                 (> < >&); write it with 0-9"));
        }
        let in_block = depth > 0;
        let mut cond_rest = false; // the rest of this line is an if / for / else body
        for (op, seg) in split_ops(&line, true) {
            let cmd = seg.trim_start_matches(['(', ')', '@', ' ', '\t']);
            if cmd.is_empty() {
                depth = (depth + paren_delta(&seg)).max(0);
                continue;
            }
            if rem_re(cmd) {
                break; // rem / :: comments out the rest of the line
            }
            if text_re(cmd) {
                continue; // echo / title text is printed, never run
            }
            let set_m = set_re(cmd);
            if set_m.is_none() {
                depth = (depth + paren_delta(&seg)).max(0);
            }
            if cond_re(cmd) {
                cond_rest = true;
            }
            let conditional = cond_rest || in_block || op == "||";
            let chained = op == "&&" || op == "||";
            let flat_s = unparen(cmd);
            let flat = py_strip(&flat_s);
            if conditional {
                if launches_server(&tokenize(flat)) {
                    return fail(format!("{bat_name}: conditional launch lines are not supported \
                                         (python … serve\\server.py inside if / for / ( ) or after ||)"));
                }
                if found.is_none() && jump_any(flat) && jumped.as_deref().is_none_or(str::is_empty) {
                    jumped = Some(flat.to_string());
                }
                continue;
            }
            if let Some((quoted, name, value)) = set_m {
                let value = match value.rfind('"') {
                    Some(k) if quoted => &value[..k], // set "VAR=value"
                    _ => value,
                };
                variables.insert(name.to_uppercase(), py_strip(value).to_string());
                continue;
            }
            if let Some(target) = cd_re(flat) {
                let target = py_strip(py_strip(target).trim_matches('"'));
                if !target.is_empty() {
                    cwd = abs(target, &cwd);
                }
                continue;
            }
            if jump_re(flat) {
                if found.is_none() {
                    if jumped.as_deref().is_none_or(str::is_empty) {
                        jumped = Some(flat.to_string());
                    }
                } else if !chained {
                    stop = true; // nothing after an unconditional goto runs in order
                    break;
                }
                continue;
            }
            if exit_re(flat) {
                if !chained {
                    stop = true;
                    break;
                }
                continue;
            }
            if flat.to_lowercase().contains("server.py") && (flat.contains(EXPR_MARK) || has_delayed(flat)) {
                return fail(format!("{bat_name}: the launch line uses %VAR:~a,b%, %VAR:x=y% or !VAR!, which \
                                     Agent Start does not evaluate; write the paths out instead"));
            }
            let (rest, run_cwd) = strip_prefixes(flat, &cwd);
            let tokens = tokenize(&rest);
            if tokens.is_empty() {
                continue;
            }
            // stricter than Python: the same check on the tokens, so quotes cannot hide "server.py"
            // (python serve\server.p""y !X!)
            let joined = tokens.join(" ");
            if joined.to_lowercase().contains("server.py") && (joined.contains(EXPR_MARK) || has_delayed(&joined)) {
                return fail(format!("{bat_name}: the launch line uses %VAR:~a,b%, %VAR:x=y% or !VAR!, which \
                                     Agent Start does not evaluate; write the paths out instead"));
            }
            if is_python(&tokens[0]) {
                if let Some(j) = &jumped
                    && tokens[1..].iter().any(|t| is_server_script(t))
                {
                    return fail(format!("{bat_name} jumps (\"{j}\") before the Strata launch line; \
                                         launchers that use goto / call :label are not supported"));
                }
                let Some(script_i) = server_argv(&tokens, &bat_name)? else { continue };
                if found.is_some() {
                    return fail(format!("{bat_name}: the launcher starts Strata more than once (ambiguous)"));
                }
                found = Some((tokens, script_i, run_cwd));
            } else if looks_like_python(&tokens[0]) && tokens[1..].iter().any(|t| is_server_script(t)) {
                return Err(shim_error(&tokens[0]));
            }
        }
        if stop {
            break;
        }
    }
    let Some((argv, script_i, cwd)) = found else {
        return fail(format!("{bat_name} does not start Strata (no python … serve\\server.py line)"));
    };

    let interp = if safe {
        // string-only checks first; resolved further down
        require_safe(&cwd, "Working folder", fs)?;
        for tok in &argv {
            require_safe_token(tok, &bat_name, fs)?;
        }
        require_safe(&abs(&argv[script_i], &cwd), "server.py", fs)?;
        argv[0].clone()
    } else {
        resolve_interpreter(&argv[0], &cwd, false, fs)?
    };
    let mut out: Vec<String> = vec![interp.clone()];
    out.extend(argv[1..script_i].iter().cloned());
    out.push(abs(&argv[script_i], &cwd));
    let (mut port, mut config_path, mut host) = (DEFAULT_PORT, None::<String>, None::<String>);
    let rest = &argv[script_i + 1..];
    let mut i = 0;
    while i < rest.len() {
        let tok = rest[i].as_str();
        let nxt = rest.get(i + 1);
        if tok == "--open" {
            i += 1;
        } else if let (true, Some(n)) = (tok == "--port", nxt) {
            port = port_value(n, &bat_name)?;
            out.extend([tok.to_string(), port.to_string()]);
            i += 2;
        } else if let Some(v) = tok.strip_prefix("--port=") {
            port = port_value(v, &bat_name)?;
            out.push(format!("--port={port}"));
            i += 1;
        } else if let (true, Some(n)) = (tok == "--host", nxt) {
            host = Some(n.clone());
            out.extend([tok.to_string(), n.clone()]);
            i += 2;
        } else if let Some(v) = tok.strip_prefix("--host=") {
            host = Some(v.to_string());
            out.push(tok.to_string());
            i += 1;
        } else if let (true, Some(n)) = (tok == "--config", nxt) {
            let cp = abs(n, &cwd);
            out.extend([tok.to_string(), cp.clone()]);
            config_path = Some(cp);
            i += 2;
        } else if let Some(v) = tok.strip_prefix("--config=") {
            let cp = abs(v, &cwd);
            out.push(format!("--config={cp}"));
            config_path = Some(cp);
            i += 1;
        } else {
            out.push(tok.to_string());
            i += 1;
        }
    }
    let strata_dir = dirname(&dirname(&out[script_i]));
    if safe {
        if let Some(cp) = &config_path {
            require_safe(cp, "Config", fs)?;
            if !ends_with_ci(cp, ".json") {
                return fail(format!("{bat_name}: --config must be a .json file: {cp}"));
            }
        }
        require_safe(&strata_dir, "Strata folder", fs)?;
        // every path has passed the string checks: only now touch the filesystem
        out[0] = resolve_interpreter(&interp, &cwd, true, fs)?;
        if let Some(cp) = &config_path {
            let size = fs.stat(cp).map_or(0, |st| st.size); // missing: missing_files() reports it
            if size > MAX_CONFIG_BYTES {
                return fail(format!("{bat_name}: --config is too large ({size} bytes): {cp}"));
            }
        }
    }
    let model_name = model_name_for(config_path.as_deref(), &bat_path, safe, fs);
    Ok(LauncherInfo { bat_path, argv: out, cwd, strata_dir, port, config_path, model_name, host })
}

/// A short message when something the launcher needs is not on disk, else None.
///
/// safe: a path that is not a local fixed-drive path is reported (never touched); --config must be a .json.
pub fn missing_files(info: &LauncherInfo, safe: bool, fs: &dyn BatFs) -> Option<String> {
    let server = info.argv.iter().skip(1).find(|t| is_server_script(t)).map(String::as_str);
    let python = info.argv.first().map(String::as_str);
    for (label, p) in [("Python", python), ("server.py", server), ("Config", info.config_path.as_deref())] {
        let Some(p) = p.filter(|p| !p.is_empty()) else { continue };
        if safe {
            if let Some(reason) = unsafe_path_reason(p, fs) {
                return Some(format!("{label} path not allowed ({reason}): {p}"));
            }
            if label == "Config" && !ends_with_ci(p, ".json") {
                return Some(format!("Config is not a .json file: {p}"));
            }
        }
        if !fs.isfile(p) {
            return Some(format!("{label} not found: {p}"));
        }
    }
    None
}

// ------------------------------------------------------------------------------------------- config glue
/// Python truthiness of a config value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(v)` of a scalar config value (None for a list / object, see the module docs).
fn py_str(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some("None".into()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => n.as_f64().map(py_repr),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `str(cfg.get(a) or cfg.get(b) or "")`
fn str_or(cfg: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter().map(|k| cfg.get(*k)).find(|v| truthy(*v)).flatten().and_then(py_str).unwrap_or_default()
}

/// Absolute path of config['launcher_bat']; a v1.0 relative name resolves against strata_dir.
pub fn configured_bat(cfg: &Map<String, Value>) -> Option<String> {
    let bat = str_or(cfg, &["launcher_bat"]);
    let mut bat = py_strip(&bat).to_string();
    if bat.is_empty() {
        return None;
    }
    if !isabs(&bat) {
        let sdir = str_or(cfg, &["strata_dir"]);
        let sdir = py_strip(&sdir);
        if sdir.is_empty() {
            return None;
        }
        bat = join(sdir, &bat);
    }
    Some(normpath(&bat))
}

pub fn config_values(info: &LauncherInfo) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("launcher_bat".into(), info.bat_path.clone().into());
    m.insert("launch_cmd".into(), info.argv.clone().into());
    m.insert("launch_cwd".into(), info.cwd.clone().into());
    m.insert("strata_dir".into(), info.strata_dir.clone().into());
    m.insert("port".into(), info.port.into());
    m.insert("endpoint_url".into(), info.endpoint_url().into());
    m.insert("model_name".into(), info.model_name.clone().into());
    m
}

/// Write the launcher-derived keys into cfg.
pub fn apply_to_config(cfg: &mut Map<String, Value>, info: &LauncherInfo) {
    cfg.extend(config_values(info));
}

enum Num {
    Int(i128),
    Float(f64),
}

fn num_of(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => n
            .as_i64()
            .map(|i| Num::Int(i.into()))
            .or_else(|| n.as_u64().map(|u| Num::Int(u.into())))
            .or_else(|| n.as_f64().map(Num::Float)),
        _ => None,
    }
}

/// Python's `==` between two JSON-loaded values (True == 1 == 1.0, containers element by element).
fn py_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (num_of(a), num_of(b)) {
        return match (x, y) {
            (Num::Int(i), Num::Int(j)) => i == j,
            (Num::Float(f), Num::Float(g)) => f == g,
            (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => {
                f.is_finite() && f.fract() == 0.0 && f.abs() < 1e38 && f as i128 == i
            }
        };
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => false,
    }
}

/// True when cfg already launches exactly what `info` describes (nothing to apply).
pub fn same_launch(cfg: &Map<String, Value>, info: &LauncherInfo) -> bool {
    let vals = config_values(info);
    match configured_bat(cfg) {
        Some(cur) if normcase(&cur) == normcase(&info.bat_path) => {}
        _ => return false,
    }
    ["launch_cmd", "strata_dir", "port", "endpoint_url", "model_name"]
        .iter()
        .all(|k| cfg.get(*k).is_some_and(|v| py_eq(v, &vals[*k])))
        && str_or(cfg, &["launch_cwd", "strata_dir"]) == info.cwd
}

#[cfg(test)]
pub(crate) mod testfs {
    use super::{BatFs, FileStat};
    use crate::ntpath::{isabs, normcase, normpath};
    use serde_json::Value;
    use std::collections::HashMap;

    /// The fake PC of the golden generator (xtask/golden_launcher_bat.py, `World`), built from its JSON.
    pub struct FakeFs {
        pub cwd: String,
        pub files: Vec<String>,
        pub fixed: Vec<char>,
        pub env: Vec<(String, String)>,
        pub which: HashMap<String, String>,
        pub stat: HashMap<String, FileStat>,
        pub content: HashMap<String, Vec<u8>>,
    }

    fn key(p: &str) -> String {
        normcase(&normpath(p))
    }

    impl FakeFs {
        pub fn from_json(w: &Value) -> FakeFs {
            let strs = |v: &Value| -> Vec<String> {
                v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
            };
            let obj = |v: &Value| v.as_object().cloned().unwrap_or_default();
            FakeFs {
                cwd: w["cwd"].as_str().unwrap().into(),
                files: strs(&w["files"]).iter().map(|f| key(f)).collect(),
                fixed: strs(&w["fixed"]).iter().map(|s| s.chars().next().unwrap()).collect(),
                env: obj(&w["env"]).into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_string())).collect(),
                which: obj(&w["which"]).into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_string())).collect(),
                stat: obj(&w["stat"])
                    .into_iter()
                    .map(|(k, v)| {
                        let st = FileStat {
                            regular: v[0].as_bool().unwrap(),
                            size: v[1].as_u64().unwrap(),
                            attributes: v[2].as_u64().unwrap() as u32,
                        };
                        (key(&k), st)
                    })
                    .collect(),
                content: obj(&w["content"])
                    .into_iter()
                    .map(|(k, v)| {
                        let bytes = match v {
                            Value::String(s) => s.into_bytes(),
                            Value::Array(a) => a.iter().map(|b| b.as_u64().unwrap() as u8).collect(),
                            _ => panic!("content"),
                        };
                        (key(&k), bytes)
                    })
                    .collect(),
            }
        }
    }

    impl BatFs for FakeFs {
        fn abspath(&self, path: &str) -> String {
            normpath(&if isabs(path) { path.to_string() } else { format!("{}\\{path}", self.cwd) })
        }
        fn isfile(&self, path: &str) -> bool {
            self.files.contains(&key(path))
        }
        fn drive_is_fixed(&self, letter: char) -> bool {
            self.fixed.contains(&letter.to_ascii_uppercase())
        }
        fn env_var(&self, key_upper: &str) -> Option<String> {
            self.env.iter().find(|(k, _)| k.to_uppercase() == key_upper).map(|(_, v)| v.clone())
        }
        fn which(&self, name: &str) -> Option<String> {
            self.which.get(&name.to_lowercase()).cloned()
        }
        fn stat(&self, path: &str) -> Option<FileStat> {
            let k = key(path);
            if let Some(st) = self.stat.get(&k) {
                return Some(*st);
            }
            self.files.contains(&k).then(|| FileStat {
                regular: true,
                size: self.content.get(&k).map_or(0, |c| c.len() as u64),
                attributes: 0,
            })
        }
        fn read_file(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
            let k = key(path);
            if !self.files.contains(&k) {
                return None;
            }
            let mut data = self.content.get(&k).cloned().unwrap_or_default();
            data.truncate(max_bytes);
            Some(data)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testfs::FakeFs;
    use super::*;
    use serde_json::json;

    const S: &str = r"C:\Strata";
    const BAT: &str = r"C:\Strata\run-x.bat";
    const PYEXE: &str = r"C:\Strata\.venv\Scripts\python.exe";
    const SERVER: &str = r"C:\Strata\serve\server.py";

    fn world() -> FakeFs {
        FakeFs::from_json(&json!({
            "cwd": "C:\\Work",
            "files": [PYEXE, SERVER, "C:\\Strata\\strata-a.json", "C:\\Strata\\strata-b.json",
                      "C:\\Strata\\strata-c.json", "C:\\Shims\\python.bat", "C:\\Real\\python.exe"],
            "fixed": ["C", "D"],
            "env": {"PATH": "C:\\Shims;C:\\Real", "PATHEXT": ".COM;.EXE;.BAT;.CMD"},
            "which": {},
            "stat": {},
            "content": {"C:\\Strata\\strata-a.json": "{\"model_name\": \"model-a\"}",
                        "C:\\Strata\\strata-b.json": "{\"model\": \"model-b\", \"model_name\": \"ignored\"}",
                        "C:\\Strata\\strata-c.json": "{not json"},
        }))
    }

    fn parse(text: &str) -> Res<LauncherInfo> {
        parse_bat_text(text, BAT, false, &world())
    }

    fn rejects(text: &str, needle: &str) {
        match parse(text) {
            Err(e) => assert!(e.0.contains(needle), "{text:?}: {e}"),
            Ok(i) => panic!("{text:?}: no LauncherError ({i:?})"),
        }
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn synthetic() {
        let plain = format!("@echo off\r\r\ntitle x\r\r\ncd /d \"{S}\"\r\r\n\"{PYEXE}\" \"{SERVER}\" \"--engine\" \
                             \"strata\" \"--config\" \"{S}\\strata-x.json\" \"--port\" \"8123\" \"--open\"\r\r\n\
                             if errorlevel 1 pause\r\r\n");
        let info = parse(&plain).unwrap();
        let cfg = format!("{S}\\strata-x.json");
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--engine", "strata", "--config", &cfg, "--port", "8123"]));
        assert_eq!((info.port, info.endpoint_url()), (8123, "http://127.0.0.1:8123/v1".to_string()));
        assert_eq!((info.cwd.as_str(), info.strata_dir.as_str()), (S, S));
        assert_eq!(info.summary(), "x · strata-x.json · port 8123");

        let cont = "@echo off\ncd /d \"%~dp0\"\n\".venv\\Scripts\\python.exe\" serve\\server.py ^\n\
                    \x20   --engine strata ^\n\
                    \x20   --config strata-a.json ^\n    --open --port=9001\n";
        let info = parse(cont).unwrap();
        let cfg = format!("{S}\\strata-a.json");
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--engine", "strata", "--config", &cfg, "--port=9001"]));
        assert_eq!((info.port, info.model_name.as_str()), (9001, "model-a"));

        let setv = "@echo off\nsetlocal\nrem a comment mentioning python serve\\server.py --port 1\n:: another\n\
                    set ROOT=%~dp0\nset \"PY=%ROOT%.venv\\Scripts\\python.exe\"\nset PORT=8765\npushd \"%ROOT%\"\n\
                    call \"%PY%\" -u \"%ROOT%serve\\server.py\" --engine strata --config \"%ROOT%strata-b.json\" \
                    --port %PORT% --open > \"%ROOT%out.log\" 2>&1\n";
        let info = parse(setv).unwrap();
        let cfg = format!("{S}\\strata-b.json");
        assert_eq!(info.argv, v(&[PYEXE, "-u", SERVER, "--engine", "strata", "--config", &cfg, "--port", "8765"]));
        assert_eq!((info.port, info.cwd.as_str(), info.model_name.as_str()), (8765, S, "model-b"));

        let other = "@echo off\ncd /d \"D:\\Engines\\Strata-9\"\nstart \"\" /b .venv\\Scripts\\python.exe \
                     serve\\server.py --config cfg\\m.json\n";
        let info = parse_bat_text(other, r"C:\Users\me\Desktop\go.bat", false, &world()).unwrap();
        let d = r"D:\Engines\Strata-9";
        assert_eq!(info.argv, v(&[&format!(r"{d}\.venv\Scripts\python.exe"), &format!(r"{d}\serve\server.py"),
                                  "--config", &format!(r"{d}\cfg\m.json")]));
        assert_eq!((info.port, info.strata_dir.as_str(), info.bat_name().as_str()),
                   (8080, r"D:\Engines\Strata-9", "go.bat"));

        let info = parse(&format!("@cd /d \"{S}\" && \"{PYEXE}\" \"{SERVER}\" --port 8500 --open || pause\n")).unwrap();
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--port", "8500"]));
        rejects(&format!("if exist \"{PYEXE}\" (\"{PYEXE}\" \"{SERVER}\" --open --port 8600)\n"), "conditional launch");
        rejects(&format!("(\n  \"{PYEXE}\" \"{SERVER}\" --port 8601\n)\n"), "conditional launch");
        let info = parse("python.exe C:/Strata/serve/server.py --port 8080\n").unwrap();
        assert_eq!(info.argv[1], SERVER);
        assert_eq!(info.argv[0], r"C:\Real\python.exe");
        let info = parse("python serve\\server.py\n").unwrap();
        assert_eq!(info.argv[0], r"C:\Real\python.exe", "PATH searched for python.exe only, shim skipped");
    }

    #[test]
    fn rejections() {
        rejects("@echo off\necho hello\npause\n", "does not start Strata");
        rejects(&format!("\"{PYEXE}\" \"{S}\\bench\\server.py\" --port 8080\n"), "does not start Strata");
        rejects(&format!("rem \"{PYEXE}\" \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("notepad.exe \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("echo \"{PYEXE}\" > \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --port abc\n"), "not a valid port");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --port 70000\n"), "not a valid port");
        let shim = "must run python.exe directly, not a .bat/.cmd shim";
        rejects("\"%~dp0python.bat\" serve\\server.py --port 8080\n", shim);
        rejects("C:\\evil\\python_payload.exe serve\\server.py\n", shim);
        rejects("pyenv-shim.bat serve\\server.py\n", shim);
        let other = "runs other code instead of serve\\server.py";
        rejects(&format!("\"{PYEXE}\" -c \"import os\" \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" -uc x \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" -mevil \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" C:\\evil\\stage.py \"{SERVER}\"\n"), "is not allowed");
        rejects(&format!("\"{PYEXE}\" -W error::evil.Warn \"{SERVER}\"\n"), "imports a module");
        rejects(&format!("\"{PYEXE}\" -X \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("\"{PYEXE}\" -X presite=evil \"{SERVER}\"\n"), "is not allowed");
        let good = format!("\"{PYEXE}\" \"{SERVER}\" --port 8300\n");
        rejects(&format!("goto :run\npython -c \"x\" serve\\server.py\n:run\n{good}"), "goto / call :label");
        rejects(&format!("if errorlevel 1 goto fail\n{good}"), "goto / call :label");
        rejects(&format!("exit /b 0\n{good}"), "does not start Strata");
        rejects(&format!("for %%a in (1) do \"{PYEXE}\" \"{SERVER}\"\n"), "conditional launch");
        rejects(&format!("cd /d x || \"{PYEXE}\" \"{SERVER}\"\n"), "conditional launch");
        rejects(&format!("{good}{good}"), "more than once");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --config \"%CFG:~1%\"\n"), "does not evaluate");
        rejects(&format!("set \"C=!X!\"\n\"{PYEXE}\" \"{SERVER}\" --config %C%\n"), "does not evaluate");
        assert_eq!(parse(&format!("{good}goto :eof\n\"{PYEXE}\" \"{SERVER}\" --port 8301\n")).unwrap().port, 8300);
        assert_eq!(parse(&format!("echo python serve\\server.py --port 9999 & {good}")).unwrap().port, 8300);
        assert_eq!(parse(&format!("\"{PYEXE}\" \"{SERVER}\" --port \" +8_0_80 \"\n")).unwrap().port, 8080);
    }

    #[test]
    fn helpers() {
        assert_eq!(tokenize(r#""a b" c "d\\" e"#), v(&["a b", "c", "d\\", "e"]));
        assert_eq!(tokenize(r#"x "say \"hi\"" """#), v(&["x", "say \"hi\"", ""]));
        assert_eq!(split_commands("a \"b & c\" & d > out.txt 2>&1 | e"), v(&["a \"b & c\"", "d", "e"]));
        assert_eq!(logical_lines("a ^\r\n b\r\r\nc^^\nd"), v(&["a  b", "c^^", "d"]));
        let fs = world();
        let none = HashMap::new();
        assert_eq!(expand_vars("%~dp0x %~nx0 %~f0 %NOPE_ZZ% 100%% %*", r"C:\d\run.bat", &none, r"C:\d", &fs),
                   r"C:\d\x run.bat C:\d\run.bat  100% ");
        assert_eq!(expand_vars("%~1|%~f2|%3|%~dpnx9|%~dp0", r"C:\d\run.bat", &none, r"C:\d", &fs), "||||C:\\d\\");
        let a = HashMap::from([("A".to_string(), "abc".to_string())]);
        assert_eq!(expand_vars("%A:~1,2%|%B:x=y%|%%|%a%", BAT, &a, S, &fs), "\u{e000}|\u{e000}|%|abc");
        for ok in ["python", "python.exe", r"C:\x\PYTHON3.EXE", "python3.12.exe", "pythonw.exe", "py.exe", "pyw"] {
            assert!(is_python(ok), "{ok}");
        }
        for bad in ["python.bat", "python_payload.exe", "python3x.exe", "py.bat", "pyx.exe", "python.", "notepad.exe"] {
            assert!(!is_python(bad), "{bad}");
        }
        for h in ["127.0.0.1", "localhost", "LOCALHOST", "::1", "[::1]", "127.1.2.3", "localhost.", "::ffff:127.0.0.9"]
        {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in ["0.0.0.0", "::", "192.168.1.20", "my-pc", "localhost.evil", "", "127.0.0.01", "::1/128"] {
            assert!(!is_loopback_host(h), "{h}");
        }
        assert_eq!(unsafe_path_reason(r"\\host\share\x", &fs), Some("network (UNC) or device path"));
        assert_eq!(unsafe_path_reason(r"C:\Strata\CON.txt\x", &fs), Some("reserved device name"));
        assert_eq!(unsafe_path_reason(r"E:\x", &fs), Some("not on a local fixed drive"));
        assert_eq!(unsafe_path_reason(r"C:/Strata/x", &fs), None);
    }

    #[test]
    fn safe_mode_and_config_glue() {
        let fs = world();
        let e = parse_bat_text(&format!("\"\\\\evil\\share\\python.exe\" \"{SERVER}\""), BAT, true, &fs).unwrap_err();
        assert!(e.0.starts_with("run-x.bat: argument rejected (network (UNC) or device path)"), "{e}");
        let e = parse_bat_text("python serve\\server.py", r"\\evil\s\run.bat", true, &fs).unwrap_err();
        assert_eq!(e.0, r"Launcher rejected (network (UNC) or device path): \\evil\s\run.bat");
        let e = parse_bat_text(&format!("\"{PYEXE}\" \"{SERVER}\" --config E:\\c.json"), BAT, true, &fs).unwrap_err();
        assert!(e.0.contains("argument rejected (not on a local fixed drive)"), "{e}");
        let a = parse_bat_text("cd /d \"%~dp0\"\n.venv\\Scripts\\python serve\\server.py --config strata-a.json \
                                --port 8100\n", BAT, true, &fs).unwrap();
        assert_eq!(a, parse_bat_text("cd /d \"%~dp0\"\n.venv\\Scripts\\python serve\\server.py --config \
                                      strata-a.json --port 8100\n", BAT, false, &fs).unwrap());
        assert_eq!((a.argv[0].as_str(), a.model_name.as_str()), (PYEXE, "model-a"));
        assert_eq!(missing_files(&a, true, &fs), None);
        let mut old = json!({"strata_dir": S, "launcher_bat": "run-x.bat", "launch_cmd": a.argv, "port": 8100.0,
                             "endpoint_url": "http://127.0.0.1:8100/v1", "model_name": "model-a",
                             "user_whitelist": ["x.exe"]}).as_object().unwrap().clone();
        assert_eq!(configured_bat(&old).as_deref(), Some(BAT));
        assert!(same_launch(&old, &a));
        old.insert("port".into(), json!(8101));
        assert!(!same_launch(&old, &a));
        apply_to_config(&mut old, &a);
        assert!(same_launch(&old, &a) && old["launch_cwd"] == json!(S) && old["user_whitelist"] == json!(["x.exe"]));
        assert_eq!(configured_bat(json!({"launcher_bat": "x.bat"}).as_object().unwrap()), None);
    }

    #[test]
    fn non_ascii_digits_next_to_percent_or_redirections_are_refused() {
        let launch = format!("\"{PYEXE}\" \"{SERVER}\"");
        for text in [
            // Python's \d reads %٣ as an argument reference (""); a variable-name reading would drop "-c x"
            "python.exe %٣ -c x% serve\\server.py".to_string(),
            format!("\"{PYEXE}\" %٣ -c x% \"{SERVER}\""),
            format!("%٣ & goto skip%\n{launch}\n:skip"),
            format!("%٣ & if 1==1 (%\n{launch}\n)"),
            format!("{launch} ٣>nul"),
            format!("{launch} ²>nul"),
            format!("{launch} ٣<nul"),
            format!("{launch} 2>&٣"),
            format!("{launch} > &٣"),
            format!("set H=٣\n{launch} %H%>nul"),
        ] {
            rejects(&text, "a digit other than 0-9");
        }
        // elsewhere such a digit is plain text
        let ok = parse(&format!("{launch} --name ٣x")).unwrap();
        assert_eq!(ok.argv.last().map(String::as_str), Some("٣x"));
    }

    #[test]
    fn delayed_and_substring_expansions_are_refused_after_tokenizing_too() {
        rejects(&format!("\"{PYEXE}\" serve\\server.p\"\"y !X!"), "does not evaluate");
        rejects(&format!("set A=x\n\"{PYEXE}\" serve\\server.p\"\"y %A:~0,1%"), "does not evaluate");
    }

    /// FakeFs that counts the stat / read calls.
    struct Counting(FakeFs, std::cell::Cell<usize>);

    impl BatFs for Counting {
        fn abspath(&self, p: &str) -> String {
            self.0.abspath(p)
        }
        fn isfile(&self, p: &str) -> bool {
            self.0.isfile(p)
        }
        fn drive_is_fixed(&self, l: char) -> bool {
            self.0.drive_is_fixed(l)
        }
        fn env_var(&self, k: &str) -> Option<String> {
            self.0.env_var(k)
        }
        fn which(&self, n: &str) -> Option<String> {
            self.0.which(n)
        }
        fn stat(&self, p: &str) -> Option<FileStat> {
            self.1.set(self.1.get() + 1);
            self.0.stat(p)
        }
        fn read_file(&self, p: &str, m: usize) -> Option<Vec<u8>> {
            self.1.set(self.1.get() + 1);
            self.0.read_file(p, m)
        }
    }

    #[test]
    fn check_bat_path_runs_before_any_read() {
        let mut big = world();
        big.stat.insert(normcase(&normpath(r"C:\Strata\big.bat")),
                        FileStat { regular: true, size: MAX_BAT_BYTES as u64 + 1, attributes: 0 });
        big.stat.insert(normcase(&normpath(r"C:\Strata\edge.bat")),
                        FileStat { regular: true, size: MAX_BAT_BYTES as u64, attributes: 0 });
        let fs = Counting(big, std::cell::Cell::new(0));
        assert_eq!(check_bat_path(r"C:\Strata\run.txt", false, &fs).unwrap_err().0, "Choose a .bat file");
        let e = check_bat_path(r"\\evil\share\run.bat", true, &fs).unwrap_err();
        assert_eq!(e.0, r"Launcher rejected (network (UNC) or device path): \\evil\share\run.bat");
        let e = check_bat_path(r"\\?\C:\Strata\run.bat", true, &fs).unwrap_err();
        assert!(e.0.starts_with("Launcher rejected"), "{e}");
        assert!(check_bat_path(r"E:\x\run.bat", true, &fs).unwrap_err().0.contains("not on a local fixed drive"));
        assert_eq!(fs.1.get(), 0, "nothing stat'ed or read for a refused path");
        let e = check_bat_path(r"C:\Strata\big.bat", false, &fs).unwrap_err();
        assert_eq!(e.0, "big.bat is too large to be a launcher");
        assert!(check_bat_path(r"C:\Strata\edge.bat", true, &fs).is_ok());
        assert!(check_bat_path(r"C:\Strata\RUN-X.CMD", true, &fs).is_ok());
        assert!(check_bat_path(r"\\evil\share\run.bat", false, &fs).is_ok(), "only safe mode vets the path");
        let raw = vec![b' '; MAX_BAT_BYTES + 1];
        assert!(bat_text_from_bytes(&raw, r"C:\x\run.bat", |_| None).unwrap_err().0.contains("too large"));
        assert_eq!(bat_text_from_bytes(b"\xef\xbb\xbfecho", r"C:\x\run.bat", |_| None).unwrap(), "echo");
    }
}

#[cfg(test)]
mod golden {
    use super::testfs::FakeFs;
    use super::*;
    use crate::golden::load;
    use serde_json::json;

    fn info_json(i: &LauncherInfo, fs: &FakeFs) -> Value {
        json!({"bat_path": i.bat_path, "argv": i.argv, "cwd": i.cwd, "strata_dir": i.strata_dir, "port": i.port,
               "config_path": i.config_path, "model_name": i.model_name, "host": i.host, "exposed": i.exposed(),
               "endpoint_url": i.endpoint_url(), "bat_name": i.bat_name(), "summary": i.summary(),
               "missing": [missing_files(i, false, fs), missing_files(i, true, fs)]})
    }

    fn info_from(v: &Value) -> LauncherInfo {
        let s = |k: &str| v[k].as_str().unwrap().to_string();
        LauncherInfo {
            bat_path: s("bat_path"),
            argv: v["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect(),
            cwd: s("cwd"),
            strata_dir: s("strata_dir"),
            port: v["port"].as_u64().unwrap() as u16,
            config_path: v["config_path"].as_str().map(str::to_string),
            model_name: s("model_name"),
            host: v["host"].as_str().map(str::to_string),
        }
    }

    /// Windows' cp1252 as MultiByteToWideChar decodes it (what `mbcs` is on the PC the golden file came from).
    fn ansi_1252(raw: &[u8]) -> Option<String> {
        Some(raw.iter().map(|&b| match decode_cp1252(&[b]) {
            Some(s) => s.chars().next().unwrap(),
            None => b as char,
        }).collect())
    }

    #[test]
    fn parity_with_python() {
        let g = load("launcher_bat");
        let worlds: HashMap<String, FakeFs> = g["worlds"].as_object().unwrap().iter()
            .map(|(k, w)| (k.clone(), FakeFs::from_json(w))).collect();
        let main = &worlds["main"];
        let mut n = 0;
        for c in g["parse"].as_array().unwrap() {
            let fs = &worlds[c["world"].as_str().unwrap()];
            let got = match parse_bat_text(c["text"].as_str().unwrap(), c["bat"].as_str().unwrap(),
                                           c["safe"].as_bool().unwrap(), fs) {
                Ok(i) => json!({"ok": info_json(&i, fs)}),
                Err(e) => json!({"err": e.0}),
            };
            assert_eq!(got, c["out"], "parse {c}");
            n += 1;
        }
        assert!(n > 500, "{n} parse cases");
        for c in g["lines"].as_array().unwrap() {
            let s = c["s"].as_str().unwrap();
            let split = |k| -> Value { split_with_ops(s, k).into_iter().map(|(o, x)| json!([o, x])).collect() };
            let got = json!({"logical": logical_lines(s), "tokens": tokenize(s), "split": split(false),
                             "split_keep": split(true), "commands": split_commands(s)});
            assert_eq!(got, c["out"], "line {s:?}");
        }
        for c in g["expand"].as_array().unwrap() {
            let vars: HashMap<String, String> = c["vars"].as_object().unwrap().iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
            let got = expand_vars(c["s"].as_str().unwrap(), c["bat"].as_str().unwrap(), &vars,
                                  c["cwd"].as_str().unwrap(), main);
            assert_eq!(json!(got), c["out"], "expand {c}");
        }
        for c in g["paths"].as_array().unwrap() {
            let p = c["path"].as_str().unwrap();
            let got = json!([unsafe_path_reason(p, main), is_local_fixed_path(p, main), is_python(p),
                             crate::ntpath::join(r"C:\Base", p), splitext(p), splitdrive(p)]);
            assert_eq!(got, c["out"], "path {p:?}");
        }
        for c in g["hosts"].as_array().unwrap() {
            assert_eq!(json!(is_loopback_host(c["host"].as_str().unwrap())), c["out"], "host {c}");
        }
        for c in g["model_name"].as_array().unwrap() {
            let got = model_name_for(c["config"].as_str(), c["bat"].as_str().unwrap(), c["safe"].as_bool().unwrap(),
                                     main);
            assert_eq!(json!(got), c["out"], "model_name {c}");
        }
        for c in g["glue"].as_array().unwrap() {
            let info = info_from(&c["info"]);
            let cfg = c["cfg"].as_object().unwrap().clone();
            let mut applied = cfg.clone();
            apply_to_config(&mut applied, &info);
            let got = json!({"configured_bat": configured_bat(&cfg), "same_launch": same_launch(&cfg, &info),
                             "values": config_values(&info), "applied": applied,
                             "same_after": same_launch(&applied, &info)});
            assert_eq!(got, c["out"], "glue {c}");
        }
        if g["cp1252"].as_bool().unwrap() {
            for c in g["decode"].as_array().unwrap() {
                let raw: Vec<u8> = c["raw"].as_array().unwrap().iter().map(|b| b.as_u64().unwrap() as u8).collect();
                assert_eq!(json!(decode_bat_bytes(&raw, ansi_1252)), c["out"], "decode {raw:?}");
            }
        }
    }
}
