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

mod lex;
#[cfg(test)]
mod tests;
mod validate;

use std::collections::HashMap;
use std::fmt;

use crate::ntpath::{basename, dirname, isabs, join, normcase, normpath, splitext};
use crate::pyutil::{py_isspace, py_lstrip, py_strip};

use lex::{
    cd_re, ci_prefix, cond_re, digit_trap, end_or, exit_re, flag_opt_full, has_delayed, jump_any, jump_re, next_is,
    paren_delta, py_re_full, py_version_full, rem_re, runs_other_code, set_re, skip_re, split_ops, text_re, unparen,
};
use validate::{require_safe, require_safe_token};

pub use lex::{
    decode_bat_bytes, decode_cp1252, expand_vars, logical_lines, split_commands, split_with_ops, tokenize,
};
pub use validate::{
    LauncherInfo, apply_to_config, bat_text_from_bytes, check_bat_path, config_values, configured_bat,
    is_local_fixed_path, is_loopback_host, missing_files, model_name_for, same_launch, unsafe_path_reason,
};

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
