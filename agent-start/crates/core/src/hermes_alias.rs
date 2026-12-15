//! `hermes_alias.py`: keeps Hermes' `llama` model alias in step with the app's llama.cpp server - the ONLY place
//! that decides to run `hermes`. The entry is changed only through Hermes' own command, never by touching its files:
//!
//!   SET  [hermes.exe, "config", "set", "--", "model_aliases.llama", JSON]   (the whole entry as ONE argument)
//!   GET  [hermes.exe, "config", "get", "model_aliases.llama"]               (read-back; prints the entry as YAML)
//!
//! Rules checked here at run time, whatever the caller passed: the model name and base_url pass validate_model /
//! validate_base_url (a model name never holds a character cmd.exe acts on: CMD_META), the program is an absolute
//! path (with a drive or UNC share) to an existing file named exactly hermes.exe. The argv is a list and goes to a
//! [`Runner`]: the real one (system crate) starts it with no shell, stdin closed, output captured, no window, the
//! program's folder as cwd, the app's environment minus LLAMA_* / AGENTSTART_*, and a time limit. Never raises:
//! every refusal is an [`AliasResult`] with its reason.

use std::collections::{HashMap, HashSet};

use crate::ntpath;
use crate::pyjson::{self, PyValue};
use crate::pyutil::{py_repr, py_strip};

pub const ALIAS: &str = "llama";
pub const KEY: &str = "model_aliases.llama";
pub const PROVIDER: &str = "custom";
pub const TIMEOUT_S: f64 = 20.0;
pub const MAX_TIMEOUT_S: f64 = 60.0;
pub const EXE_NAME: &str = "hermes.exe";
pub const MAX_MODEL_LEN: usize = 200;
pub const MAX_OUTPUT_BYTES: usize = 8192;
pub const MAX_STDERR_NOTE: usize = 200;
/// what a "may be wrong" note tells the user to run
pub const CHECK_COMMAND: &str = "hermes config get model_aliases.llama";
/// the keys the app writes; any other is the user's
pub const ENTRY_KEYS: [&str; 3] = ["model", "provider", "base_url"];
/// `hermes config get` on an absent key: this on stderr, exit code 1
pub const NOT_SET_MARK: &str = "config key not set";
/// never in a model name (validate_model says why)
pub const CMD_META: &str = "\"&|%^<>!";
/// environment variables never handed to hermes
pub const ENV_DROP_PREFIXES: [&str; 2] = ["LLAMA_", "AGENTSTART_"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasResult {
    /// the alias is confirmed to hold what was asked
    pub ok: bool,
    /// a set command was run and the read-back confirmed it
    pub changed: bool,
    /// one plain sentence for the user
    pub note: String,
}

// ------------------------------------------------------------------------------------------------ validation

/// None when `model` may be written as the alias' model name, else a short reason. Refused: empty, more than 200
/// characters, NUL and control characters (C0, DEL, C1), U+2028 / U+2029, U+FEFF / U+FFFE / U+FFFF, the characters
/// cmd.exe acts on (hermes.exe may be a shim that hands its command line to a .cmd), and space at either end.
pub fn validate_model(model: &str) -> Option<String> {
    if model.is_empty() {
        return Some("the model name is empty".into());
    }
    if model.chars().count() > MAX_MODEL_LEN {
        return Some(format!("the model name is longer than {MAX_MODEL_LEN} characters"));
    }
    for ch in model.chars() {
        let o = ch as u32;
        if o == 0 {
            return Some("the model name contains a NUL character".into());
        }
        if o < 32 || o == 127 || (0x80..=0x9F).contains(&o) {
            return Some("the model name contains a control character".into());
        }
        if ch == '\u{2028}' || ch == '\u{2029}' {
            return Some("the model name contains a line break".into());
        }
        if matches!(o, 0xFEFF | 0xFFFE | 0xFFFF) {
            return Some("the model name contains a character Hermes cannot store".into());
        }
    }
    if py_strip(model).is_empty() {
        return Some("the model name is empty".into());
    }
    let mut bad: Vec<char> = CMD_META.chars().filter(|c| model.contains(*c)).collect();
    if !bad.is_empty() {
        bad.sort_unstable();
        let shown: Vec<String> = bad.iter().map(char::to_string).collect();
        return Some(format!("the model name contains {}, which Windows' command prompt would act on", shown.join(" ")));
    }
    if model != py_strip(model) {
        return Some("the model name starts or ends with a space".into());
    }
    None
}

/// None for exactly http://127.0.0.1:PORT/v1 (PORT 1-65535 in plain ASCII digits, no leading zero), else a reason.
pub fn validate_base_url(url: &str) -> Option<String> {
    let port = url.strip_prefix("http://127.0.0.1:").and_then(|r| r.strip_suffix("/v1"));
    let Some(port) = port.filter(|p| {
        (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) && !p.starts_with('0')
    }) else {
        return Some("the server address is not of the form http://127.0.0.1:PORT/v1".into());
    };
    let n: u32 = port.parse().unwrap_or(0);
    if !(1..=65535).contains(&n) {
        return Some("the server port is out of range".into());
    }
    None
}

/// The whole alias entry as JSON text, keys in the order model, provider, base_url, Python's default separators,
/// non-ASCII kept literal. Err for a value validate_model / validate_base_url refuse.
pub fn entry_json(model: &str, base_url: &str) -> Result<String, String> {
    if let Some(why) = validate_model(model).or_else(|| validate_base_url(base_url)) {
        return Err(why);
    }
    let js = |s: &str| serde_json::to_string(s).expect("a str always serialises");
    Ok(format!("{{\"model\": {}, \"provider\": \"{PROVIDER}\", \"base_url\": {}}}", js(model), js(base_url)))
}

/// False only when the parsed entry already holds exactly `model`, provider custom and `base_url`.
pub fn needs_update(current: Option<&HashMap<String, String>>, model: &str, base_url: &str) -> bool {
    let Some(c) = current else { return true };
    !(c.get("model").map(String::as_str) == Some(model)
        && c.get("base_url").map(String::as_str) == Some(base_url)
        && c.get("provider").map(String::as_str) == Some(PROVIDER))
}

// ------------------------------------------------------------------------------------------------ locating hermes.exe

/// env[name], else the first key equal to it ignoring case (Windows variable names are case-insensitive).
fn env_get<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k == name)
        .or_else(|| env.iter().find(|(k, _)| k.to_uppercase() == name))
        .map(|(_, v)| v.as_str())
}

/// A PATH entry without surrounding whitespace and double quotes; '' for one that still holds a quote or NUL.
fn unquote(entry: &str) -> String {
    let mut s = py_strip(entry);
    if s.chars().count() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = py_strip(&s[1..s.len() - 1]);
    }
    if s.contains('"') || s.contains('\0') {
        return String::new();
    }
    s.to_string()
}

/// None when `exe` may be run as hermes, else the reason.
pub fn exe_problem(exe: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    if exe.is_empty() || exe.contains('\0') {
        return Some("no hermes program was given".into());
    }
    if !ntpath::isabs(exe) || ntpath::splitdrive(exe).0.is_empty() {
        return Some("the hermes program path is not absolute".into());
    }
    if ntpath::basename(exe).to_lowercase() != EXE_NAME {
        return Some(format!("the program is not {EXE_NAME}"));
    }
    if !exists(exe) {
        return Some(format!("{EXE_NAME} was not found"));
    }
    None
}

/// Absolute path of hermes.exe: LOCALAPPDATA\hermes\bin\hermes.exe first, then each absolute PATH folder that holds
/// a file named exactly hermes.exe. Relative entries are skipped; a .cmd / .bat / .ps1 is never returned.
pub fn find_hermes(env: &[(String, String)], exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let mut candidates = Vec::new();
    let local = unquote(env_get(env, "LOCALAPPDATA").unwrap_or(""));
    if !local.is_empty() {
        candidates.push(ntpath::join(&ntpath::join(&ntpath::join(&local, "hermes"), "bin"), EXE_NAME));
    }
    if let Some(path) = env_get(env, "PATH") {
        for entry in path.split(';') {
            let folder = unquote(entry);
            if !folder.is_empty() {
                candidates.push(ntpath::join(&folder, EXE_NAME));
            }
        }
    }
    candidates.into_iter().find(|c| exe_problem(c, exists).is_none())
}

/// Is this environment variable handed to hermes? Not LLAMA_* / AGENTSTART_* (case ignored).
pub fn env_kept(key: &str) -> bool {
    let up = key.to_uppercase();
    !ENV_DROP_PREFIXES.iter().any(|p| up.starts_with(p))
}

/// The app's environment minus LLAMA_* and AGENTSTART_* variables; nothing added or overridden.
pub fn hermes_env(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter().filter(|(k, _)| env_kept(k)).cloned().collect()
}

// ------------------------------------------------------------------------------------------------ running hermes

/// What one run gave back (output as captured; the runner caps nothing, the parser does).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunOut {
    pub code: Option<i64>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunErr {
    /// the time limit ran out (the runner ended the child it started)
    Timeout,
    /// the program could not be started; the name of the error kind
    Start(String),
}

/// Runs one argv list (no shell) in `cwd`, at most `timeout_s`. The real one lives in the system crate.
pub trait Runner {
    fn run(&self, argv: &[String], cwd: &str, timeout_s: f64) -> Result<RunOut, RunErr>;
}

/// What a set / sync / read needs besides the values.
pub struct Ctx<'a> {
    pub runner: &'a dyn Runner,
    pub exists: &'a dyn Fn(&str) -> bool,
    /// the app's environment (find_hermes reads LOCALAPPDATA and PATH from it)
    pub env: &'a [(String, String)],
    pub timeout_s: f64,
    /// the working folder a relative path is read against (abspath)
    pub cwd: &'a str,
}

fn time_limit(t: f64) -> Option<f64> {
    (t.is_finite() && t > 0.0).then(|| t.min(MAX_TIMEOUT_S))
}

/// Captured output as text: at most 8 KB, UTF-8 with undecodable bytes replaced.
fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(&data[..data.len().min(MAX_OUTPUT_BYTES)]).into_owned()
}

/// Python's str.splitlines().
fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
                it.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// ANSI colour codes removed: \x1b[ [0-9;?]* [ -/]* [@-~].
fn strip_ansi(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\x1b' && c.get(i + 1) == Some(&'[') {
            let mut j = i + 2;
            while j < c.len() && (c[j].is_ascii_digit() || c[j] == ';' || c[j] == '?') {
                j += 1;
            }
            while j < c.len() && (' '..='/').contains(&c[j]) {
                j += 1;
            }
            if j < c.len() && ('@'..='~').contains(&c[j]) {
                i = j + 1;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// The first non-blank line, colour codes and control characters removed, at most 200 characters.
fn first_line(t: &str) -> String {
    for line in py_splitlines(&strip_ansi(t)) {
        let keep = |ch: &char| {
            let o = *ch as u32;
            o >= 32 && o != 127 && !(0x80..=0x9F).contains(&o)
        };
        let clean: String = line.chars().filter(keep).collect();
        let clean = py_strip(&clean);
        if !clean.is_empty() {
            return clean.chars().take(MAX_STDERR_NOTE).collect();
        }
    }
    String::new()
}

fn code_text(code: Option<i64>) -> String {
    code.map_or_else(|| "None".into(), |c| c.to_string())
}

fn with_line(base: String, stderr: &[u8]) -> String {
    let line = first_line(&text(stderr));
    if line.is_empty() { base } else { format!("{base} ({line})") }
}

fn run(ctx: &Ctx, exe: &str, args: &[&str], timeout: f64) -> Result<RunOut, RunErr> {
    let mut argv = vec![exe.to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    let full = if ntpath::isabs(exe) || ctx.cwd.is_empty() { exe.to_string() } else { ntpath::join(ctx.cwd, exe) };
    let cwd = ntpath::dirname(&ntpath::normpath(&full));
    ctx.runner.run(&argv, &cwd, timeout)
}

fn resolve(ctx: &Ctx, exe: Option<&str>) -> Result<String, String> {
    let path = match exe {
        Some(p) => p.to_string(),
        None => find_hermes(ctx.env, ctx.exists).ok_or_else(|| format!("{EXE_NAME} was not found"))?,
    };
    match exe_problem(&path, ctx.exists) {
        Some(why) => Err(why),
        None => Ok(path),
    }
}

/// Run the GET: (parsed entry, '') or (None, why).
fn get(ctx: &Ctx, exe: &str, timeout: f64) -> Result<Result<HashMap<String, String>, String>, RunErr> {
    let res = run(ctx, exe, &["config", "get", KEY], timeout)?;
    if res.code != Some(0) {
        return Ok(Err(with_line(format!("reading it back gave exit code {}", code_text(res.code)), &res.stderr)));
    }
    Ok(parse_get_output(&text(&res.stdout)).ok_or_else(|| "Hermes' answer could not be read".to_string()))
}

fn refused(why: &str) -> AliasResult {
    AliasResult { ok: false, changed: false, note: format!("Hermes alias not updated: {why}") }
}

fn maybe_wrong(why: &str) -> AliasResult {
    AliasResult { ok: false, changed: false, note: format!("Hermes alias {ALIAS} may be wrong: {why}; check it with: \
                                                           {CHECK_COMMAND}") }
}

fn start_failed(e: &RunErr) -> String {
    match e {
        RunErr::Start(kind) => format!("hermes could not be started ({kind})"),
        RunErr::Timeout => "hermes could not be started (TimeoutExpired)".into(),
    }
}

/// Point Hermes' `llama` alias at `model` on `base_url`: one SET of the whole entry, then a GET that must show
/// exactly the strings sent. BLOCKING (two hermes runs): call from a worker thread.
pub fn set_alias(model: &str, base_url: &str, exe: Option<&str>, ctx: &Ctx) -> AliasResult {
    if let Some(why) = validate_model(model).or_else(|| validate_base_url(base_url)) {
        return refused(&why);
    }
    let Some(timeout) = time_limit(ctx.timeout_s) else {
        return refused(&format!("bad time limit {}", py_repr(ctx.timeout_s)));
    };
    let path = match resolve(ctx, exe) {
        Ok(p) => p,
        Err(why) => return refused(&why),
    };
    let entry = entry_json(model, base_url).expect("validated above");
    let res = match run(ctx, &path, &["config", "set", "--", KEY, &entry], timeout) {
        Ok(r) => r,
        Err(RunErr::Timeout) => return maybe_wrong(&format!("hermes did not finish within {timeout:.0} s")),
        Err(e) => return refused(&start_failed(&e)),
    };
    if res.code != Some(0) {
        return refused(&with_line(format!("hermes exited with code {}", code_text(res.code)), &res.stderr));
    }
    let current = match get(ctx, &path, timeout) {
        Ok(Ok(c)) => c,
        Ok(Err(why)) => return maybe_wrong(&why),
        Err(RunErr::Timeout) => return maybe_wrong(&format!("reading it back did not finish within {timeout:.0} s")),
        Err(RunErr::Start(kind)) => return maybe_wrong(&format!("reading it back failed ({kind})")),
    };
    if needs_update(Some(&current), model, base_url) {
        return maybe_wrong("Hermes does not show the values that were sent");
    }
    AliasResult { ok: true, changed: true, note: format!("Hermes alias {ALIAS} now points at {model}") }
}

/// Bring the alias in step, changing as little as possible. One GET first: already right -> nothing more runs;
/// the entry holds a key the app did not write -> NOT written (the whole-entry write would remove it); "not set" ->
/// created; any other failure or an unreadable answer -> NOT written; otherwise set_alias.
pub fn sync_alias(model: &str, base_url: &str, exe: Option<&str>, ctx: &Ctx) -> AliasResult {
    if let Some(why) = validate_model(model).or_else(|| validate_base_url(base_url)) {
        return refused(&why);
    }
    let Some(timeout) = time_limit(ctx.timeout_s) else {
        return refused(&format!("bad time limit {}", py_repr(ctx.timeout_s)));
    };
    let path = match resolve(ctx, exe) {
        Ok(p) => p,
        Err(why) => return refused(&why),
    };
    let res = match run(ctx, &path, &["config", "get", KEY], timeout) {
        Ok(r) => r,
        Err(RunErr::Timeout) => return refused(&format!("hermes did not answer within {timeout:.0} s")),
        Err(e) => return refused(&start_failed(&e)),
    };
    if res.code == Some(0) {
        let Some((current, keys)) = parse_full(&text(&res.stdout)) else {
            return refused("the current entry could not be read");
        };
        let mut extra: Vec<&String> = keys.iter().filter(|k| !ENTRY_KEYS.contains(&k.as_str())).collect();
        if !extra.is_empty() {
            extra.sort();
            let shown: Vec<&str> = extra.iter().take(4).filter(|k| shown_key(k)).map(|k| k.as_str()).collect();
            let shown = if shown.is_empty() { "another key".to_string() } else { shown.join(", ") };
            return refused(&format!("its entry has other settings ({shown}) that an update would remove"));
        }
        if !needs_update(Some(&current), model, base_url) {
            return AliasResult { ok: true, changed: false, note: String::new() };
        }
    } else if !(res.code == Some(1) && text(&res.stderr).to_lowercase().contains(NOT_SET_MARK)) {
        return refused(&with_line(format!("reading the current entry gave exit code {}", code_text(res.code)),
                                  &res.stderr));
    }
    set_alias(model, base_url, Some(&path), ctx)
}

/// The current `llama` entry (GET only), or None when it is not set, cannot be read or hermes cannot be run.
pub fn read_alias(exe: Option<&str>, ctx: &Ctx) -> Option<HashMap<String, String>> {
    let timeout = time_limit(ctx.timeout_s)?;
    let path = resolve(ctx, exe).ok()?;
    get(ctx, &path, timeout).ok()?.ok()
}

/// [A-Za-z_][A-Za-z0-9_-]{0,40}
fn shown_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 41
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

// ------------------------------------------------------------------------------------------------ parsing the GET
// `hermes config get model_aliases.llama` prints a mapping with PyYAML's safe_dump (block style), e.g.
//     model: Qwen3.8-27B-UD-IQ4_XS
//     provider: custom
//     base_url: http://127.0.0.1:9931/v1
// This reads exactly that subset of YAML (and a JSON object). A value it cannot read as a string is left out of the
// result, so a comparison with what was sent fails safe.

/// Regex-like matching over chars: every end position a pattern can reach from `at` (exact, with backtracking).
type Pat = Box<dyn Fn(&[char], usize) -> Vec<usize>>;

fn lit(s: &'static str) -> Pat {
    let w: Vec<char> = s.chars().collect();
    Box::new(move |c, at| if c.get(at..at + w.len()) == Some(&w[..]) { vec![at + w.len()] } else { vec![] })
}
fn class(f: fn(char) -> bool) -> Pat {
    Box::new(move |c, at| if c.get(at).is_some_and(|&x| f(x)) { vec![at + 1] } else { vec![] })
}
fn seq(ps: Vec<Pat>) -> Pat {
    Box::new(move |c, at| {
        let mut cur = vec![at];
        for p in &ps {
            let mut next: Vec<usize> = cur.iter().flat_map(|&i| p(c, i)).collect();
            next.sort_unstable();
            next.dedup();
            if next.is_empty() {
                return next;
            }
            cur = next;
        }
        cur
    })
}
fn alt(ps: Vec<Pat>) -> Pat {
    Box::new(move |c, at| {
        let mut out: Vec<usize> = ps.iter().flat_map(|p| p(c, at)).collect();
        out.sort_unstable();
        out.dedup();
        out
    })
}
fn opt(p: Pat) -> Pat {
    Box::new(move |c, at| {
        let mut out = p(c, at);
        out.push(at);
        out
    })
}
fn star(p: Pat) -> Pat {
    Box::new(move |c, at| {
        let mut seen = vec![at];
        let mut frontier = vec![at];
        while let Some(i) = frontier.pop() {
            for j in p(c, i) {
                if !seen.contains(&j) {
                    seen.push(j);
                    frontier.push(j);
                }
            }
        }
        seen
    })
}
fn plus(p: fn() -> Pat) -> Pat {
    seq(vec![p(), star(p())])
}
fn full(p: &Pat, s: &[char]) -> bool {
    p(s, 0).contains(&s.len())
}

fn digit(c: char) -> bool {
    c.is_ascii_digit()
}
fn digit_(c: char) -> bool {
    c.is_ascii_digit() || c == '_'
}
fn sign() -> Pat {
    opt(class(|c| c == '+' || c == '-'))
}
fn exp() -> Pat {
    opt(seq(vec![class(|c| c == 'e' || c == 'E'), class(|c| c == '+' || c == '-'), plus(|| class(digit))]))
}
fn sexa() -> Pat {
    // (?::[0-5]?[0-9])+
    plus(|| seq(vec![lit(":"), opt(class(|c| ('0'..='5').contains(&c))), class(digit)]))
}

/// PyYAML's implicit resolvers (YAML 1.1): a plain scalar matching one of these is NOT a string.
fn non_str_patterns() -> Vec<Pat> {
    let words = |ws: &'static [&'static str]| alt(ws.iter().map(|w| lit(w)).collect());
    let bools = words(&["yes", "Yes", "YES", "no", "No", "NO", "true", "True", "TRUE", "false", "False", "FALSE", "on",
                        "On", "ON", "off", "Off", "OFF"]);
    let float = alt(vec![
        seq(vec![sign(), class(digit), star(class(digit_)), lit("."), star(class(digit_)), exp()]),
        seq(vec![lit("."), plus(|| class(digit_)), exp()]),
        seq(vec![sign(), class(digit), star(class(digit_)), sexa(), lit("."), star(class(digit_))]),
        seq(vec![sign(), lit("."), words(&["inf", "Inf", "INF"])]),
        seq(vec![lit("."), words(&["nan", "NaN", "NAN"])]),
    ]);
    let int = alt(vec![
        seq(vec![sign(), lit("0b"), plus(|| class(|c| c == '0' || c == '1' || c == '_'))]),
        seq(vec![sign(), lit("0"), plus(|| class(|c| ('0'..='7').contains(&c) || c == '_'))]),
        seq(vec![sign(), alt(vec![lit("0"), seq(vec![class(|c| ('1'..='9').contains(&c)), star(class(digit_))])])]),
        seq(vec![sign(), lit("0x"), plus(|| class(|c| c.is_ascii_hexdigit() || c == '_'))]),
        seq(vec![sign(), class(|c| ('1'..='9').contains(&c)), star(class(digit_)), sexa()]),
    ]);
    let d = || class(digit);
    let ts = alt(vec![
        seq(vec![d(), d(), d(), d(), lit("-"), d(), d(), lit("-"), d(), d()]),
        seq(vec![
            d(), d(), d(), d(), lit("-"), d(), opt(d()), lit("-"), d(), opt(d()),
            alt(vec![class(|c| c == 'T' || c == 't'), plus(|| class(|c| c == ' ' || c == '\t'))]),
            d(), opt(d()), lit(":"), d(), d(), lit(":"), d(), d(),
            opt(seq(vec![lit("."), star(class(digit))])),
            opt(seq(vec![
                star(class(|c| c == ' ' || c == '\t')),
                alt(vec![lit("Z"), seq(vec![class(|c| c == '+' || c == '-'), d(), opt(d()),
                                             opt(seq(vec![lit(":"), d(), d()]))])]),
            ])),
        ]),
    ]);
    vec![bools, float, int, lit("<<"), alt(vec![lit("~"), lit("null"), lit("Null"), lit("NULL"), lit("")]), ts,
         lit("=")]
}

fn escape_of(c: char) -> Option<char> {
    Some(match c {
        '0' => '\0',
        'a' => '\x07',
        'b' => '\x08',
        't' | '\t' => '\t',
        'n' => '\n',
        'v' => '\x0b',
        'f' => '\x0c',
        'r' => '\r',
        'e' => '\x1b',
        ' ' => ' ',
        '"' => '"',
        '/' => '/',
        '\\' => '\\',
        'N' => '\u{85}',
        '_' => '\u{a0}',
        'L' => '\u{2028}',
        'P' => '\u{2029}',
        _ => return None,
    })
}

/// At s[i] == '\n' inside a flow scalar: drop unprotected trailing blanks, skip the break, blank lines and the next
/// line's indentation, and append one space (or one newline per blank line). Returns the new index.
fn fold_break(s: &[char], mut i: usize, out: &mut Vec<char>, protected: usize) -> usize {
    while out.len() > protected && matches!(out.last(), Some(' ' | '\t')) {
        out.pop();
    }
    i += 1;
    let mut breaks = 0;
    loop {
        while i < s.len() && matches!(s[i], ' ' | '\t') {
            i += 1;
        }
        if i < s.len() && s[i] == '\n' {
            breaks += 1;
            i += 1;
            continue;
        }
        break;
    }
    if breaks > 0 {
        out.extend(std::iter::repeat_n('\n', breaks));
    } else {
        out.push(' ');
    }
    i
}

/// After a closing quote only blanks or a comment may follow.
fn end_ok(rest: &[char]) -> bool {
    let r: String = rest.iter().collect();
    let r = py_strip(&r);
    r.is_empty() || r.starts_with('#')
}

fn single_quoted(s: &[char]) -> Option<String> {
    let mut out = Vec::new();
    let mut i = 1;
    while i < s.len() {
        let ch = s[i];
        if ch == '\'' {
            if s.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            return end_ok(&s[i + 1..]).then(|| out.iter().collect());
        }
        if ch == '\n' {
            i = fold_break(s, i, &mut out, 0);
            continue;
        }
        out.push(ch);
        i += 1;
    }
    None // unterminated
}

fn double_quoted(s: &[char]) -> Option<String> {
    let mut out: Vec<char> = Vec::new();
    let mut protected = 0;
    let mut i = 1;
    while i < s.len() {
        let ch = s[i];
        if ch == '\\' {
            let nxt = s.get(i + 1).copied();
            if nxt == Some('\n') {
                i += 2;
                while i < s.len() && matches!(s[i], ' ' | '\t') {
                    i += 1;
                }
                continue;
            }
            if let Some(e) = nxt.and_then(escape_of) {
                out.push(e);
                i += 2;
            } else if let Some(n) = match nxt {
                Some('x') => Some(2),
                Some('u') => Some(4),
                Some('U') => Some(8),
                _ => None,
            } {
                let digits: String = s.get(i + 2..i + 2 + n)?.iter().collect();
                if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                let v = u32::from_str_radix(&digits, 16).ok()?;
                // Python's chr() accepts surrogates; a Rust string cannot hold one: such a value is not readable
                out.push(char::from_u32(v)?);
                i += 2 + n;
            } else {
                return None;
            }
            protected = out.len();
            continue;
        }
        if ch == '"' {
            return end_ok(&s[i + 1..]).then(|| out.iter().collect());
        }
        if ch == '\n' {
            i = fold_break(s, i, &mut out, protected);
            continue;
        }
        out.push(ch);
        i += 1;
    }
    None // unterminated
}

fn plain(lines: &[String], non_str: &[Pat]) -> Option<String> {
    let words: Vec<String> = lines
        .iter()
        .map(|l| {
            let cut = l.find(" #").map_or(l.as_str(), |c| &l[..c]);
            py_strip(cut).to_string()
        })
        .collect();
    let mut value = words[0].clone();
    let mut breaks = 0;
    for w in &words[1..] {
        if w.is_empty() {
            breaks += 1;
            continue;
        }
        if breaks > 0 {
            value.push_str(&"\n".repeat(breaks));
        } else {
            value.push(' ');
        }
        value.push_str(w);
        breaks = 0;
    }
    let v: Vec<char> = value.chars().collect();
    if v.is_empty() || ",[]{}#&*!|>'\"%@`".contains(v[0]) {
        return None; // not a valid plain scalar
    }
    if "-?:".contains(v[0]) && (v.len() == 1 || matches!(v[1], ' ' | '\t' | '\n')) {
        return None; // a list item / complex key / value indicator
    }
    if value.contains(": ") || value.contains(":\t") || value.ends_with(':') {
        return None; // a nested mapping, not a string
    }
    if non_str.iter().any(|p| full(p, &v)) {
        return None; // YAML reads it as a number / bool / null, not a string
    }
    Some(value)
}

/// The string value of one `key: ...` entry (its first-line text plus indented continuation lines), or None.
fn scalar(lines: &[String], non_str: &[Pat]) -> Option<String> {
    let first = py_strip(&lines[0]).to_string();
    if first.is_empty() {
        return None; // null, or a nested block: not a string
    }
    let mut joined = first.clone();
    for l in &lines[1..] {
        joined.push('\n');
        joined.push_str(l);
    }
    let chars: Vec<char> = joined.chars().collect();
    let mut all = vec![first.clone()];
    all.extend(lines[1..].iter().cloned());
    match chars[0] {
        '"' => double_quoted(&chars),
        '\'' => single_quoted(&chars),
        _ => plain(&all, non_str),
    }
}

fn key_char(c: char, first: bool) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!first && (c.is_ascii_digit() || c == '-'))
}

/// `key: value` at the left margin: (key, value text) - the key bare, "double" or 'single' quoted.
fn key_line(line: &str) -> Option<(String, String)> {
    let c: Vec<char> = line.chars().collect();
    let (key, mut i) = match c.first()? {
        q @ ('"' | '\'') => {
            let mut j = 1;
            while j < c.len() && key_char(c[j], j == 1) {
                j += 1;
            }
            if j == 1 || c.get(j) != Some(q) {
                return None;
            }
            (c[1..j].iter().collect::<String>(), j + 1)
        }
        _ => {
            let mut j = 0;
            while j < c.len() && key_char(c[j], j == 0) {
                j += 1;
            }
            if j == 0 {
                return None;
            }
            (c[..j].iter().collect::<String>(), j)
        }
    };
    if c.get(i) != Some(&':') {
        return None;
    }
    i += 1;
    if i == c.len() {
        return Some((key, String::new()));
    }
    if !matches!(c[i], ' ' | '\t') {
        return None;
    }
    while i < c.len() && matches!(c[i], ' ' | '\t') {
        i += 1;
    }
    Some((key, c[i..].iter().collect()))
}

/// The string-valued keys of the mapping `hermes config get model_aliases.llama` printed. None for empty output, a
/// line at the left margin that is not `key: value`, an indented line before any key, a duplicate key, or JSON that
/// is not an object.
pub fn parse_get_output(text: &str) -> Option<HashMap<String, String>> {
    parse_full(text).map(|f| f.0)
}

/// (the string-valued entries, EVERY key of the mapping - also those whose value is not a string), or None.
pub fn parse_full(text: &str) -> Option<(HashMap<String, String>, HashSet<String>)> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_start_matches('\u{feff}');
    if py_strip(text).is_empty() {
        return None;
    }
    if py_strip(text).starts_with('{') {
        let PyValue::Dict(items) = pyjson::loads(text).ok()? else { return None };
        let mut strs = HashMap::new();
        let mut keys = HashSet::new();
        for (k, v) in items {
            if let PyValue::Str(s) = &v {
                strs.insert(k.clone(), s.clone());
            } else {
                strs.remove(&k); // a later duplicate that is not text replaces the earlier value
            }
            keys.insert(k);
        }
        return Some((strs, keys));
    }
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.split('\n') {
        if py_strip(line).is_empty() {
            if let Some(e) = entries.last_mut() {
                e.1.push(String::new());
            }
            continue;
        }
        let c: Vec<char> = line.chars().collect();
        let item = c[0] == '-'
            && matches!(c.get(1), None | Some(' ' | '\t'))
            && entries.last().is_some_and(|e| py_strip(&e.1[0]).is_empty());
        if matches!(c[0], ' ' | '\t') || item {
            let e = entries.last_mut()?; // an indented line, or a block-sequence item of a key with no value
            e.1.push(line.to_string());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let (k, v) = key_line(line)?;
        entries.push((k, vec![v]));
    }
    let non_str = non_str_patterns();
    let mut result = HashMap::new();
    let mut seen = HashSet::new();
    for (key, mut lines) in entries {
        if !seen.insert(key.clone()) {
            return None;
        }
        while lines.len() > 1 && py_strip(lines.last().unwrap()).is_empty() {
            lines.pop();
        }
        if let Some(v) = scalar(&lines, &non_str) {
            result.insert(key, v);
        }
    }
    (!seen.is_empty()).then_some((result, seen))
}

// ------------------------------------------------------------------------------------------- Hermes' default model
// Strata Control 0.1.80 refuses a request whose model names a Strata model that is not loaded, so Hermes' own
// default model (`model.default`, with `model.provider` / `model.base_url`) is kept in step with the served model.
// The same rules as the alias: an argv list (`config set -- KEY VALUE`), only keys whose value differs, each read
// back with `config get KEY` (one key at a time: `model` as a whole may hold an api_key, which is never read), and
// nothing else is touched. Hermes is changed only while it already uses a local custom server (provider `custom` or
// none, base_url on 127.0.0.1 / localhost or none): a cloud provider the user chose is left alone.

pub const DEFAULT_KEY: &str = "model.default";
pub const DEFAULT_PROVIDER_KEY: &str = "model.provider";
pub const DEFAULT_URL_KEY: &str = "model.base_url";
pub const DEFAULT_CHECK_COMMAND: &str = "hermes config get model.default";

fn d_refused(why: &str) -> AliasResult {
    AliasResult { ok: false, changed: false, note: format!("Hermes' default model not changed: {why}") }
}

fn d_maybe_wrong(why: &str) -> AliasResult {
    AliasResult {
        ok: false,
        changed: false,
        note: format!("Hermes' default model may be wrong: {why}; check it with: {DEFAULT_CHECK_COMMAND}"),
    }
}

/// One plain key's value as `hermes config get KEY` prints it (`str(value)` and a line end): Ok(None) when it is not
/// set (exit code 1 with "config key not set"), Err(why) for anything else.
fn get_value(ctx: &Ctx, exe: &str, key: &str, timeout: f64) -> Result<Option<String>, String> {
    let res = match run(ctx, exe, &["config", "get", key], timeout) {
        Ok(r) => r,
        Err(RunErr::Timeout) => return Err(format!("hermes did not answer within {timeout:.0} s")),
        Err(e) => return Err(start_failed(&e)),
    };
    if res.code == Some(1) && text(&res.stderr).to_lowercase().contains(NOT_SET_MARK) {
        return Ok(None);
    }
    if res.code != Some(0) {
        return Err(with_line(format!("reading {key} gave exit code {}", code_text(res.code)), &res.stderr));
    }
    let out = text(&res.stdout);
    let out = out.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = py_splitlines(out).into_iter().filter(|l| !l.trim().is_empty()).collect();
    match lines.as_slice() {
        [one] => Ok(Some(one.trim_end().to_string())),
        _ => Err(format!("Hermes' answer for {key} could not be read")),
    }
}

/// The port of an http URL on this PC itself (127.0.0.1 / localhost, compared exactly; no user info), else None.
/// No port: 80.
fn local_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (authority, 80),
    };
    (host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")).then_some(port)
}

/// Ports Agent Start's engines serve on (Strata's 8080, llama.cpp's 9931) besides the configured one: a local
/// server on another port (Ollama, LM Studio, ...) is the user's choice and is left alone.
pub const ENGINE_PORTS: [u16; 2] = [8080, 9931];

/// Bring Hermes' default model in step with `model` served at `base_url`: three GETs; nothing more runs when all
/// match; refused when Hermes uses another provider or a server elsewhere; else one SET per differing key, then
/// each read back. BLOCKING (up to 9 hermes runs): call from a worker thread.
pub fn sync_default(model: &str, base_url: &str, exe: Option<&str>, ctx: &Ctx) -> AliasResult {
    if let Some(why) = validate_model(model).or_else(|| validate_base_url(base_url)) {
        return d_refused(&why);
    }
    let Some(timeout) = time_limit(ctx.timeout_s) else {
        return d_refused(&format!("bad time limit {}", py_repr(ctx.timeout_s)));
    };
    let path = match resolve(ctx, exe) {
        Ok(p) => p,
        Err(why) => return d_refused(&why),
    };
    let mut now = Vec::new();
    for key in [DEFAULT_PROVIDER_KEY, DEFAULT_URL_KEY, DEFAULT_KEY] {
        match get_value(ctx, &path, key, timeout) {
            Ok(v) => now.push(v),
            Err(why) => return d_refused(&why),
        }
    }
    let (provider, url) = (now[0].as_deref(), now[1].as_deref());
    if let Some(p) = provider.filter(|p| *p != PROVIDER) {
        let shown = if p.chars().count() <= 40 { p } else { "another" };
        return d_refused(&format!("Hermes uses the {shown} provider, not this PC's server"));
    }
    if provider.is_none() && url.is_none() {
        // Hermes' own default provider (perhaps a cloud one) is in use: not switched to this PC
        return d_refused("Hermes is not set up for this PC's server");
    }
    let ours = local_port(base_url);
    match url.map(local_port) {
        Some(None) => return d_refused("Hermes uses a server elsewhere, not this PC's"),
        Some(Some(p)) if Some(p) != ours && !ENGINE_PORTS.contains(&p) => {
            return d_refused(&format!("Hermes uses another local server (port {p})"));
        }
        _ => {}
    }
    let wanted = [(DEFAULT_PROVIDER_KEY, PROVIDER), (DEFAULT_URL_KEY, base_url), (DEFAULT_KEY, model)];
    let differing: Vec<(&str, &str)> =
        wanted.iter().zip(&now).filter(|((_, want), cur)| cur.as_deref() != Some(*want)).map(|(w, _)| *w).collect();
    if differing.is_empty() {
        return AliasResult { ok: true, changed: false, note: String::new() };
    }
    for (key, value) in &differing {
        match run(ctx, &path, &["config", "set", "--", key, value], timeout) {
            Ok(r) if r.code == Some(0) => {}
            Ok(r) => {
                return d_refused(&with_line(format!("hermes exited with code {}", code_text(r.code)), &r.stderr));
            }
            Err(RunErr::Timeout) => return d_maybe_wrong(&format!("hermes did not finish within {timeout:.0} s")),
            Err(e) => return d_refused(&start_failed(&e)),
        }
    }
    for (key, value) in &differing {
        match get_value(ctx, &path, key, timeout) {
            Ok(Some(v)) if v == *value => {}
            Ok(_) => return d_maybe_wrong(&format!("Hermes does not show the {key} that was sent")),
            Err(why) => return d_maybe_wrong(&why),
        }
    }
    AliasResult { ok: true, changed: true, note: format!("Hermes now uses {model}") }
}

#[cfg(test)]
mod tests {
    //! tests/test_hermes_alias.py, with a fake runner (nothing is ever started).
    use super::*;
    use std::cell::RefCell;

    const EXE: &str = r"C:\Users\me\AppData\Local\hermes\bin\hermes.exe";
    const URL: &str = "http://127.0.0.1:9931/v1";
    const REAL_GET: &str = "model: Qwen3.8-27B-UD-IQ4_XS\r\nprovider: custom\r\nbase_url: http://127.0.0.1:9931/v1\r\n";

    fn yes(_: &str) -> bool {
        true
    }

    /// Answers runs from a script; records every argv / cwd / time limit.
    #[derive(Default)]
    struct Fake {
        answers: RefCell<Vec<Result<RunOut, RunErr>>>,
        calls: RefCell<Vec<(Vec<String>, String, f64)>>,
    }
    impl Fake {
        fn new(answers: Vec<Result<RunOut, RunErr>>) -> Self {
            Self { answers: RefCell::new(answers), calls: RefCell::default() }
        }
    }
    impl Runner for Fake {
        fn run(&self, argv: &[String], cwd: &str, t: f64) -> Result<RunOut, RunErr> {
            self.calls.borrow_mut().push((argv.to_vec(), cwd.to_string(), t));
            let mut a = self.answers.borrow_mut();
            if a.is_empty() { Ok(RunOut { code: Some(0), ..Default::default() }) } else { a.remove(0) }
        }
    }

    fn ok(out: &str) -> Result<RunOut, RunErr> {
        Ok(RunOut { code: Some(0), stdout: out.as_bytes().to_vec(), stderr: vec![] })
    }
    fn fail(code: i64, err: &[u8]) -> Result<RunOut, RunErr> {
        Ok(RunOut { code: Some(code), stdout: vec![], stderr: err.to_vec() })
    }
    fn get_text(model: &str) -> String {
        format!("model: {model}\r\nprovider: custom\r\nbase_url: {URL}\r\n")
    }

    fn ctx<'a>(f: &'a Fake, exists: &'a dyn Fn(&str) -> bool) -> Ctx<'a> {
        Ctx { runner: f, exists, env: &[], timeout_s: TIMEOUT_S, cwd: "" }
    }

    #[test]
    fn find_hermes_rules() {
        let env = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let la = r"C:\Users\me\AppData\Local";
        let la_exe = format!(r"{la}\hermes\bin\hermes.exe");
        let tools_exe = r"C:\Tools\hermes.exe";
        let e = env(&[("LOCALAPPDATA", la), ("PATH", r"C:\Windows;C:\Tools")]);
        assert_eq!(find_hermes(&e, &|p| p == la_exe || p == tools_exe), Some(la_exe.clone()), "LOCALAPPDATA wins");
        assert_eq!(find_hermes(&e, &|p| p == tools_exe).as_deref(), Some(tools_exe), "a PATH folder");
        let probes = RefCell::new(vec![]);
        assert!(find_hermes(&e, &|p| {
            probes.borrow_mut().push(p.to_string());
            false
        })
        .is_none());
        assert!(probes.borrow().iter().all(|p| ntpath::basename(p) == "hermes.exe"), "only hermes.exe is probed");
        assert!(find_hermes(&env(&[("PATH", r"bin;.\tools;..\x;C:tools;\rooted")]), &yes).is_none(), "relative");
        assert!(find_hermes(&env(&[("LOCALAPPDATA", r"AppData\Local"), ("PATH", "")]), &yes).is_none());
        assert_eq!(find_hermes(&env(&[("PATH", r#""C:\Program Files\Hermes\bin";C:\Windows"#)]), &yes).as_deref(),
                   Some(r"C:\Program Files\Hermes\bin\hermes.exe"), "a quoted PATH entry");
        assert!(find_hermes(&env(&[("PATH", r#"C:\Pro"gram\bin"#)]), &yes).is_none(), "a stray quote is skipped");
        let e = env(&[("PATH", r#" ; ;"";C:\Tools"#)]);
        assert_eq!(find_hermes(&e, &|p| p == tools_exe).as_deref(), Some(tools_exe));
        assert_eq!(find_hermes(&env(&[("LocalAppData", la), ("Path", r"C:\Tools")]), &|p| p == la_exe), Some(la_exe));
        assert!(find_hermes(&[], &yes).is_none());
        assert_eq!(hermes_env(&env(&[("PATH", "x"), ("llama_arg", "1"), ("AGENTSTART_X", "2"), ("LLAMAX", "3")])),
                   env(&[("PATH", "x"), ("LLAMAX", "3")]), "LLAMA_* / AGENTSTART_* dropped, nothing added");
    }

    #[test]
    fn validators_and_entry() {
        for bad in ["", " ", "a\0b", "a\nb", "a\u{85}b", "a\u{2028}", "a\u{feff}", " a", "a ", "a&calc", "a\"b", "x|y",
                    "50%", "a^b", "<a", "a>", "hi!"] {
            assert!(validate_model(bad).is_some(), "{bad:?} refused");
        }
        assert!(validate_model(&"x".repeat(201)).is_some() && validate_model(&"x".repeat(200)).is_none());
        for good in ["Qwen3.8-27B-UD-IQ4_XS", "--profile=x", "123", "true", "[a]", "{b}", "it's", r"C:\m\x.gguf",
                     "a b", "émoji 😀", "null"] {
            assert_eq!(validate_model(good), None, "{good:?} accepted");
        }
        assert_eq!(validate_model("a&b|c").unwrap(),
                   "the model name contains & |, which Windows' command prompt would act on");
        assert!(validate_model("a\0b").unwrap().contains("NUL"));
        for bad in ["http://127.0.0.1:0/v1", "http://127.0.0.1:09931/v1", "http://127.0.0.1:65536/v1",
                    "http://localhost:9931/v1", "http://127.0.0.1:9931/v1/", "https://127.0.0.1:9931/v1",
                    "http://127.0.0.1:９９３１/v1", "http://127.0.0.1:123456/v1"] {
            assert!(validate_base_url(bad).is_some(), "{bad}");
        }
        assert_eq!(validate_base_url(URL), None);
        assert_eq!(validate_base_url("http://127.0.0.1:65536/v1").unwrap(), "the server port is out of range");
        let want = format!("{{\"model\": \"m\", \"provider\": \"custom\", \"base_url\": \"{URL}\"}}");
        assert_eq!(entry_json("m", URL).unwrap(), want);
        let t = entry_json("a\\b 😀", URL).unwrap();
        assert!(t.contains("😀") && t.contains("a\\\\b") && !t.contains('\n'));
        assert!(entry_json("a&b", URL).is_err());
        let cur: HashMap<String, String> =
            [("model", "m"), ("provider", "custom"), ("base_url", URL)].map(|(k, v)| (k.into(), v.into())).into();
        assert!(!needs_update(Some(&cur), "m", URL) && needs_update(Some(&cur), "n", URL));
        assert!(needs_update(None, "m", URL));
    }

    #[test]
    fn set_and_readback() {
        let f = Fake::new(vec![ok(""), ok(&get_text("m1"))]);
        let r = set_alias("m1", URL, Some(EXE), &ctx(&f, &yes));
        assert_eq!(r, AliasResult { ok: true, changed: true, note: "Hermes alias llama now points at m1".into() });
        let calls = f.calls.borrow();
        let set = format!("{{\"model\": \"m1\", \"provider\": \"custom\", \"base_url\": \"{URL}\"}}");
        assert_eq!(calls[0].0, [EXE, "config", "set", "--", KEY, set.as_str()], "the whole entry as ONE argument");
        assert_eq!(calls[1].0, [EXE, "config", "get", KEY]);
        assert_eq!(calls[0].1, r"C:\Users\me\AppData\Local\hermes\bin", "cwd: the program's folder");
        assert_eq!(calls[0].2, TIMEOUT_S);
        // a read-back that shows the old model is not success
        let f = Fake::new(vec![ok(""), ok(&get_text("old"))]);
        let r = set_alias("m1", URL, Some(EXE), &ctx(&f, &yes));
        assert!(!r.ok && r.note.contains("may be wrong") && r.note.ends_with(CHECK_COMMAND));
        // upper-case HERMES.EXE accepted; the existence check is made on the program itself
        let seen = RefCell::new(vec![]);
        let f = Fake::new(vec![ok(""), ok(&get_text("m1"))]);
        let ex = |p: &str| {
            seen.borrow_mut().push(p.to_string());
            true
        };
        let up = r"C:\H\HERMES.EXE";
        assert!(set_alias("m1", URL, Some(up), &ctx(&f, &ex)).ok);
        assert_eq!(*seen.borrow(), [up]);
        // the time limit is capped at 60 s
        let f = Fake::new(vec![ok(""), ok(&get_text("m1"))]);
        let c = Ctx { timeout_s: 1e9, ..ctx(&f, &yes) };
        set_alias("m1", URL, Some(EXE), &c);
        assert_eq!(f.calls.borrow()[0].2, MAX_TIMEOUT_S);
    }

    #[test]
    fn refusals_run_nothing() {
        let no = |_: &str| false;
        for (model, url, exe, exists, want) in [
            ("a&calc", URL, Some(EXE), &yes as &dyn Fn(&str) -> bool, "Windows' command prompt"),
            ("m", "http://10.0.0.1:9931/v1", Some(EXE), &yes, "not of the form"),
            ("m", URL, Some(r"C:\H\hermes.cmd"), &yes, "the program is not hermes.exe"),
            ("m", URL, Some(r"C:\H\hermes.bat"), &yes, "the program is not hermes.exe"),
            ("m", URL, Some("hermes.exe"), &yes, "not absolute"),
            ("m", URL, Some(r"\H\hermes.exe"), &yes, "not absolute"),
            ("m", URL, Some(""), &yes, "no hermes program"),
            ("m", URL, Some(EXE), &no, "hermes.exe was not found"),
            ("m", URL, None, &no, "hermes.exe was not found"),
        ] {
            let f = Fake::default();
            let r = set_alias(model, url, exe, &ctx(&f, exists));
            assert!(!r.ok && f.calls.borrow().is_empty() && r.note.contains(want), "{model} {exe:?}: {}", r.note);
            let r = sync_alias(model, url, exe, &ctx(&f, exists));
            assert!(!r.ok && f.calls.borrow().is_empty() && r.note.contains(want), "sync {model} {exe:?}");
        }
        let f = Fake::default();
        for t in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let r = set_alias("m", URL, Some(EXE), &Ctx { timeout_s: t, ..ctx(&f, &yes) });
            assert!(r.note.starts_with("Hermes alias not updated: bad time limit"), "{}", r.note);
        }
        assert!(f.calls.borrow().is_empty());
    }

    #[test]
    fn set_failures() {
        let mut long = b"E".repeat(500);
        long.extend_from_slice(b"\nsecond");
        let f = Fake::new(vec![fail(1, &long)]);
        let r = set_alias("m", URL, Some(EXE), &ctx(&f, &yes));
        assert_eq!(r.note.matches('E').count(), 200, "at most 200 characters of stderr");
        let f = Fake::new(vec![fail(1, b"\xff\xfebad")]);
        let r = set_alias("m", URL, Some(EXE), &ctx(&f, &yes));
        assert!(r.note.contains("code 1") && r.note.contains("bad"), "{}", r.note);
        let f = Fake::new(vec![fail(1, b"")]);
        assert_eq!(set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note,
                   "Hermes alias not updated: hermes exited with code 1");
        let f = Fake::new(vec![fail(2, b"\x1b[31merror:\x1b[0m bad\x07 thing\r\nmore")]);
        assert_eq!(set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note,
                   "Hermes alias not updated: hermes exited with code 2 (error: bad thing)");
        let f = Fake::new(vec![Err(RunErr::Timeout)]);
        assert!(set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note.contains("did not finish within 20 s"));
        let f = Fake::new(vec![Err(RunErr::Start("FileNotFoundError".into()))]);
        assert_eq!(set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note,
                   "Hermes alias not updated: hermes could not be started (FileNotFoundError)");
        let f = Fake::new(vec![ok(""), Err(RunErr::Timeout)]);
        assert!(set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note.contains("reading it back did not finish"));
        let f = Fake::new(vec![ok(""), fail(3, b"nope")]);
        let note = set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note;
        assert!(note.contains("reading it back gave exit code 3 (nope)"));
        let f = Fake::new(vec![ok(""), ok("not yaml at all: [")]);
        assert!(!set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).ok);
        let f = Fake::new(vec![Ok(RunOut { code: None, ..Default::default() })]);
        assert!(!set_alias("m", URL, Some(EXE), &ctx(&f, &yes)).ok, "no exit code: not success");
    }

    #[test]
    fn sync_cases() {
        let f = Fake::new(vec![ok(&get_text("m"))]);
        let same = AliasResult { ok: true, changed: false, note: "".into() };
        assert_eq!(sync_alias("m", URL, Some(EXE), &ctx(&f, &yes)), same);
        assert_eq!(f.calls.borrow().len(), 1, "already in step: only the GET ran");
        let f = Fake::new(vec![ok(&format!("{}api_key: secret\r\n", get_text("old")))]);
        let r = sync_alias("m", URL, Some(EXE), &ctx(&f, &yes));
        assert!(!r.ok && r.note.contains("(api_key)") && f.calls.borrow().len() == 1, "{}", r.note);
        let f = Fake::new(vec![ok(&format!("{}\"bad key!\": x\r\n", get_text("old")))]);
        assert!(!sync_alias("m", URL, Some(EXE), &ctx(&f, &yes)).ok);
        let f = Fake::new(vec![fail(1, b"Config key not set: model_aliases.llama"), ok(""), ok(&get_text("m"))]);
        let r = sync_alias("m", URL, Some(EXE), &ctx(&f, &yes));
        assert!(r.ok && r.changed && f.calls.borrow().len() == 3, "not set: created");
        let f = Fake::new(vec![fail(2, b"boom")]);
        let r = sync_alias("m", URL, Some(EXE), &ctx(&f, &yes));
        assert_eq!(r.note, "Hermes alias not updated: reading the current entry gave exit code 2 (boom)");
        let f = Fake::new(vec![ok("not a key line")]);
        assert_eq!(sync_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note,
                   "Hermes alias not updated: the current entry could not be read");
        let f = Fake::new(vec![ok(&get_text("old")), ok(""), ok(&get_text("m"))]);
        assert!(sync_alias("m", URL, Some(EXE), &ctx(&f, &yes)).changed);
        let f = Fake::new(vec![Err(RunErr::Timeout)]);
        assert!(sync_alias("m", URL, Some(EXE), &ctx(&f, &yes)).note.contains("did not answer within 20 s"));
        let f = Fake::new(vec![ok(REAL_GET)]);
        let got = read_alias(Some(EXE), &ctx(&f, &yes)).unwrap();
        assert_eq!(got["model"], "Qwen3.8-27B-UD-IQ4_XS");
        assert_eq!(f.calls.borrow()[0].0, [EXE, "config", "get", KEY]);
    }

    #[test]
    fn parse_cases() {
        let m = |pairs: &[(&str, &str)]| -> Option<HashMap<String, String>> {
            Some(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
        };
        let want = m(&[("model", "Qwen3.8-27B-UD-IQ4_XS"), ("provider", "custom"), ("base_url", URL)]);
        assert_eq!(parse_get_output(REAL_GET), want);
        assert_eq!(parse_get_output(&REAL_GET.replace("\r\n", "\n")), want);
        assert_eq!(parse_get_output(&format!("\u{feff}{REAL_GET}")), want);
        assert_eq!(parse_get_output("model: \"a\\x41\\u00e9\\U0001F600\\t\\\"\\\\\\/\\ b\"\nprovider: custom"),
                   m(&[("model", "aAé😀\t\"\\/ b"), ("provider", "custom")]));
        let want = m(&[("model", "it's"), ("provider", "custom")]);
        assert_eq!(parse_get_output("model: 'it''s'\nprovider: custom"), want);
        assert_eq!(parse_get_output("model: a\n  b\n\n  c\nprovider: custom"),
                   m(&[("model", "a b\nc"), ("provider", "custom")]));
        assert_eq!(parse_get_output("model: ''\nprovider: custom"), m(&[("model", ""), ("provider", "custom")]));
        assert_eq!(parse_get_output("{\"model\": 123, \"provider\": \"custom\"}"), m(&[("provider", "custom")]));
        for non in ["123", "true", "null", "~", "1.5", "0x1F", "2024-01-02", "yes", ".inf", "1:30", "0o7", "=", "<<"] {
            let got = parse_get_output(&format!("model: {non}\nprovider: custom"));
            let is_str = got.as_ref().and_then(|g| g.get("model")).is_some();
            assert_eq!(is_str, non == "0o7", "{non}: a plain scalar YAML resolves to another type is left out");
        }
        for bad in ["", "  \n", "  indented: x", "model: a\nmodel: b", "[1, 2]", "{\"a\": 1", "not a key line"] {
            assert_eq!(parse_get_output(bad), None, "{bad:?}");
        }
        assert_eq!(parse_get_output("model:\n- a\n- b\nprovider: custom"), m(&[("provider", "custom")]));
        assert_eq!(parse_get_output("model: \"unterminated\nprovider: custom"), m(&[("provider", "custom")]));
    }
}

#[cfg(test)]
mod golden {
    //! Parity with hermes_alias.py (xtask/golden_hermes_alias.py).
    use super::*;
    use serde_json::{Value, json};

    fn opt(v: Option<String>) -> Value {
        v.map_or(Value::Null, Value::from)
    }

    #[test]
    fn parity_with_python() {
        let g = crate::golden::load("hermes_alias");
        let s = |v: &Value| v.as_str().unwrap().to_string();
        let mut bad = Vec::new();
        let mut n = 0;
        let mut chk = |ok: bool, what: String| {
            n += 1;
            if !ok && bad.len() < 20 {
                bad.push(what);
            }
        };
        for r in g["models"].as_array().unwrap() {
            chk(opt(validate_model(&s(&r[0]))) == r[1], format!("validate_model {}", r[0]));
        }
        for r in g["urls"].as_array().unwrap() {
            chk(opt(validate_base_url(&s(&r[0]))) == r[1], format!("validate_base_url {}", r[0]));
        }
        for r in g["entries"].as_array().unwrap() {
            chk(json!(entry_json(&s(&r[0]), "http://127.0.0.1:9931/v1").unwrap()) == r[1], format!("entry {}", r[0]));
        }
        let files: Vec<&str> = vec![
            r"C:\Users\me\AppData\Local\hermes\bin\hermes.exe", r"C:\Tools\hermes.exe",
            r"C:\Program Files\Hermes\bin\hermes.exe", r"\\nas\share\hermes.exe", r"C:\T\HERMES.EXE",
        ];
        let exists = |p: &str| files.contains(&p);
        for r in g["find"].as_array().unwrap() {
            let env: Vec<(String, String)> =
                r[0].as_array().unwrap().iter().map(|kv| (s(&kv[0]), s(&kv[1]))).collect();
            chk(opt(find_hermes(&env, &exists)) == r[1], format!("find_hermes {}", r[0]));
        }
        for r in g["exe"].as_array().unwrap() {
            chk(opt(exe_problem(&s(&r[0]), &exists)) == r[1], format!("exe_problem {}", r[0]));
        }
        for r in g["first_line"].as_array().unwrap() {
            chk(json!(first_line(&s(&r[0]))) == r[1], format!("first_line {}", r[0]));
        }
        for r in g["parse"].as_array().unwrap() {
            let got = match parse_full(&s(&r[0])) {
                None => Value::Null,
                Some((strs, keys)) => {
                    let mut k: Vec<String> = keys.into_iter().collect();
                    k.sort();
                    json!({"strs": strs, "keys": k})
                }
            };
            chk(got == r[1], format!("parse {} -> {got} (want {})", r[0], r[1]));
        }
        assert!(bad.is_empty(), "{} of {n} differ:\n{}", bad.len(), bad.join("\n"));
        assert!(n > 6000, "{n} checks");
    }
}

#[cfg(test)]
mod default_tests {
    use super::*;
    use std::cell::RefCell;

    /// A recorder in place of hermes.exe: answers by argv, records every call (nothing is run).
    struct Hermes {
        values: RefCell<HashMap<String, String>>,
        calls: RefCell<Vec<Vec<String>>>,
        /// a SET that is accepted but not stored (the read-back must catch it)
        ignore_sets: bool,
    }
    impl Runner for Hermes {
        fn run(&self, argv: &[String], _cwd: &str, _t: f64) -> Result<RunOut, RunErr> {
            self.calls.borrow_mut().push(argv.to_vec());
            let a: Vec<&str> = argv.iter().map(String::as_str).collect();
            match &a[1..] {
                ["config", "get", key] => Ok(match self.values.borrow().get(*key) {
                    Some(v) => RunOut { code: Some(0), stdout: format!("{v}\r\n").into_bytes(), stderr: vec![] },
                    None => {
                        let err = format!("Config key not set: {key}").into_bytes();
                        RunOut { code: Some(1), stdout: vec![], stderr: err }
                    }
                }),
                ["config", "set", "--", key, value] => {
                    if !self.ignore_sets {
                        self.values.borrow_mut().insert(key.to_string(), value.to_string());
                    }
                    Ok(RunOut { code: Some(0), ..Default::default() })
                }
                _ => Ok(RunOut { code: Some(2), ..Default::default() }),
            }
        }
    }
    const EXE: &str = r"C:\h\hermes.exe";
    const URL: &str = "http://127.0.0.1:8080/v1";
    fn hermes(pairs: &[(&str, &str)]) -> Hermes {
        let values = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Hermes { values: RefCell::new(values), calls: RefCell::default(), ignore_sets: false }
    }
    fn sync(h: &Hermes, model: &str) -> AliasResult {
        let exists = |p: &str| p == EXE;
        sync_default(model, URL, Some(EXE), &Ctx { runner: h, exists: &exists, env: &[], timeout_s: TIMEOUT_S, cwd: "" })
    }
    fn sets(h: &Hermes) -> Vec<String> {
        h.calls.borrow().iter().filter(|c| c[2] == "set").map(|c| format!("{}={}", c[4], c[5])).collect()
    }

    #[test]
    fn only_the_keys_that_differ_are_set_then_read_back() {
        let h = hermes(&[("model.default", "swift-1.5-iq3_s"), ("model.provider", "custom"), ("model.base_url", URL)]);
        let r = sync(&h, "qwen4-35b-a3b-ud-q4_k_xl");
        assert!(r.ok && r.changed && r.note == "Hermes now uses qwen4-35b-a3b-ud-q4_k_xl", "{r:?}");
        assert_eq!(sets(&h), vec!["model.default=qwen4-35b-a3b-ud-q4_k_xl".to_string()], "nothing else touched");
        let calls = h.calls.borrow();
        assert!(calls.iter().all(|c| c[0] == EXE && c[1] == "config"), "an argv list, hermes.exe only");
        assert_eq!(calls.last().unwrap()[2..], ["get".to_string(), "model.default".to_string()], "read back");
        assert!(!calls.iter().any(|c| c.len() == 4 && c[3] == "model"), "the whole model section is never read");
        drop(calls);
        // in step already: three GETs, no SET
        let n = h.calls.borrow().len();
        let r = sync(&h, "qwen4-35b-a3b-ud-q4_k_xl");
        assert!(r.ok && !r.changed && r.note.is_empty());
        assert_eq!(h.calls.borrow().len(), n + 3);
    }

    #[test]
    fn an_unset_provider_and_address_is_left_alone_but_custom_gets_the_local_server() {
        let h = hermes(&[]);
        let r = sync(&h, "m1");
        assert!(!r.ok && sets(&h).is_empty(), "Hermes' own default provider is not switched: {r:?}");
        let h = hermes(&[("model.provider", "custom")]);
        let r = sync(&h, "m1");
        assert!(r.ok && r.changed);
        assert_eq!(sets(&h), ["model.base_url=http://127.0.0.1:8080/v1", "model.default=m1"]);
    }

    #[test]
    fn local_ports_are_read_exactly() {
        assert_eq!(local_port("http://127.0.0.1:8080/v1"), Some(8080));
        assert_eq!(local_port("http://LOCALHOST/v1"), Some(80));
        assert_eq!(local_port("http://127.0.0.1:1@evil.com/v1"), None, "user info");
        assert_eq!(local_port("http://127.0.0.1.evil.com:8080/v1"), None);
        assert_eq!(local_port("https://127.0.0.1:8080/v1"), None);
    }

    #[test]
    fn another_provider_or_server_is_left_alone() {
        let h = hermes(&[("model.default", "gpt-x"), ("model.provider", "openrouter")]);
        let r = sync(&h, "m1");
        assert!(!r.ok && !r.changed && r.note.contains("openrouter provider"), "{r:?}");
        assert!(sets(&h).is_empty());
        let h = hermes(&[("model.provider", "custom"), ("model.base_url", "https://api.example.com/v1")]);
        assert!(!sync(&h, "m1").ok && sets(&h).is_empty());
        let h = hermes(&[("model.provider", "custom"), ("model.base_url", "http://127.0.0.1:9931/v1")]);
        assert!(sync(&h, "m1").changed, "llama.cpp's port is brought to Strata's");
        assert_eq!(sets(&h), vec!["model.base_url=http://127.0.0.1:8080/v1", "model.default=m1"]);
        let h = hermes(&[("model.provider", "custom"), ("model.base_url", "http://localhost:11434/v1")]);
        let r = sync(&h, "m1");
        assert!(!r.ok && r.note.contains("port 11434") && sets(&h).is_empty(), "Ollama stays: {r:?}");
    }

    #[test]
    fn a_set_that_did_not_stick_is_reported() {
        let mut h = hermes(&[("model.default", "old"), ("model.provider", "custom"), ("model.base_url", URL)]);
        h.ignore_sets = true;
        let r = sync(&h, "new");
        assert!(!r.ok && r.note.contains("may be wrong") && r.note.contains(DEFAULT_CHECK_COMMAND), "{r:?}");
    }

    #[test]
    fn odd_values_and_answers_are_refused() {
        let h = hermes(&[]);
        assert!(!sync(&h, "").ok && h.calls.borrow().is_empty(), "an empty model: nothing runs");
        let h = hermes(&[("model.default", "a\r\nb")]);
        let r = sync(&h, "m1");
        assert!(!r.ok && sets(&h).is_empty(), "a two-line answer is not read as a value: {r:?}");
    }
}
