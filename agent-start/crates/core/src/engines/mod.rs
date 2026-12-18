//! The engine interface (port of `engines/base.py` and the registry in `engines/__init__.py`): everything that
//! differs between inference engines lives behind an [`Engine`].
//!
//! SAFETY CONTRACT (the stop path), unchanged from Python: the supervisor only ever ends (a) a root process the
//! engine positively identified AND verified, (b) descendants of that root the engine claims with `owns_child` or
//! `is_server_process`, and (c) the root's direct, older parent if `launcher_process` accepts it. The supervisor
//! enforces the tree / parent bounds itself (an engine only answers yes or no about one process it is shown), so an
//! engine cannot widen a kill. Every identity method returns true ONLY on positive proof.
//!
//! Pure: file-system facts (the working folder, links, whether a file exists) come from a [`Host`].

#[cfg(test)]
mod golden_tests;
pub mod basalt;
pub mod llama_cpp;
pub mod llama_fit;
pub mod llama_poller;
pub mod strata;

use std::collections::HashMap;

use serde_json::Value;

use crate::ntpath;
use crate::pyutil::py_repr_value;

pub use basalt::BasaltEngine;
pub use llama_cpp::LlamaCppEngine;
pub use strata::StrataEngine;

// ------------------------------------------------------------------------------------------------ host facts
/// What the path rules need from the PC. The real one lives in the system crate; tests use a fake.
pub trait Host: Send + Sync {
    /// The working folder a relative path is read against (os.getcwd()).
    fn cwd(&self) -> String;
    /// An environment variable (wide_dir reads the profile and system folders).
    fn env(&self, key: &str) -> Option<String>;
    /// GetFullPathNameW of an absolute path (what os.path.abspath ends in): normalised, and trailing dots and
    /// spaces trimmed from the last component. The default does both by text; the real host asks Windows.
    fn full_path(&self, joined: &str) -> String {
        let n = ntpath::normpath(joined);
        // a folder name ending in ONE dot loses it ("a.\\x" -> "a\\x"; "a..\\x" stays)
        let (drive, root, rest) = ntpath::splitroot(&n);
        let parts: Vec<&str> = rest.split('\\').collect();
        let last = parts.len().saturating_sub(1);
        let fixed: Vec<&str> = parts
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if i < last && c.len() > 1 && c.ends_with('.') && !c.ends_with("..") { &c[..c.len() - 1] } else { c }
            })
            .collect();
        let n = format!("{drive}{root}{}", fixed.join("\\"));
        let (head, tail) = ntpath::split(&n);
        let t = tail.trim_end_matches(['.', ' ']);
        if t.len() == tail.len() {
            n
        } else if t.is_empty() {
            if head.ends_with('\\') { head } else { format!("{head}\\") }
        } else {
            ntpath::join(&head, t)
        }
    }
    /// os.path.realpath of an absolute, normalised path: links resolved. Default: no links.
    fn realpath(&self, abs: &str) -> String {
        abs.to_string()
    }
    fn is_file(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
    /// Agent Start's own data folder (where the app keeps files it made), if known.
    fn data_dir(&self) -> Option<String> {
        None
    }
    /// A file's bytes (only ever a file the user's settings name, read, never changed).
    fn read_file(&self, _path: &str) -> Option<Vec<u8>> {
        None
    }
    /// Write `text` to `target` inside `dir` (created if needed) through a temp file in the same folder, replacing
    /// an older copy. Only for files the app makes itself in its data folder.
    fn write_replace(&self, _dir: &str, _target: &str, _text: &str) -> Result<(), String> {
        Err("no file system".into())
    }
}

/// os.path.abspath: normpath(join(cwd, p)) for a relative path. Empty stays empty only for the callers that check
/// first (Python's abspath('') is the cwd).
pub fn abspath(h: &dyn Host, p: &str) -> String {
    if ntpath::isabs(p) { h.full_path(p) } else { h.full_path(&ntpath::join(&h.cwd(), p)) }
}

/// Python's str.casefold() as far as names and paths need it (to_lowercase, plus the long s).
pub fn casefold(s: &str) -> String {
    s.to_lowercase().replace('\u{17f}', "s")
}

/// os.path.realpath (abspath first, then the host resolves links).
pub fn realpath(h: &dyn Host, p: &str) -> String {
    h.realpath(&abspath(h, p))
}

/// Python `s.strip('"')`.
pub fn strip_quotes(s: &str) -> &str {
    s.trim_matches('"')
}

/// `str(cfg.get(key) or "")` for a config value.
pub fn cfg_str(cfg: &Value, key: &str) -> String {
    match cfg.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(a)) if a.is_empty() => String::new(),
        Some(Value::Object(o)) if o.is_empty() => String::new(),
        Some(v) => py_repr_value(v),
    }
}

/// `[str(x) for x in (cfg.get(key) or [])]` for a list value (anything else: empty).
pub fn cfg_list(cfg: &Value, key: &str) -> Vec<String> {
    match cfg.get(key) {
        Some(Value::Array(a)) => {
            a.iter().map(|v| if let Value::String(s) = v { s.clone() } else { py_repr_value(v) }).collect()
        }
        _ => Vec::new(),
    }
}

/// Python `int(text)` for text: surrounding whitespace, a sign, digits with single underscores between them. A
/// number too large for i64 is i64::MAX and one written in non-ASCII digits (Python reads those too) is -1: present,
/// but never a port, so a rule that treats "no number" as "no --port" cannot claim on it.
pub fn py_int(text: &str) -> Option<i64> {
    let t = crate::pyutil::py_strip(text);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'+') => (false, &t[1..]),
        Some(b'-') => (true, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return digits.chars().all(|c| c.is_numeric() || c == '_').then_some(-1);
    }
    let Ok(n) = digits.replace('_', "").parse::<i64>() else { return Some(i64::MAX) };
    Some(if neg { -n } else { n })
}

// ------------------------------------------------------------------------------------------------ path helpers
/// casefold + strip ONE trailing '.exe'.
pub fn norm_name(name: &str) -> String {
    crate::detector::norm(name)
}

/// normcase(abspath(d)) + sep, or '' when d is empty - for whole-segment `starts_with` checks.
pub fn dir_prefix(h: &dyn Host, d: &str) -> String {
    let d = crate::pyutil::py_strip(d);
    if d.is_empty() {
        return String::new();
    }
    format!("{}\\", ntpath::normcase(&abspath(h, d)).trim_end_matches('\\'))
}

const WIDE_ENV: [&str; 10] = [
    "SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "USERPROFILE",
    "PUBLIC", "APPDATA", "LOCALAPPDATA",
];
const WIDE_PROFILE_DIRS: [&str; 3] = ["Desktop", "Documents", "Downloads"];

/// True for a folder too wide to prove anything by "this exe lies under it": empty, a drive or share root, the
/// Windows folder, Program Files, ProgramData, the user profile (and AppData), the profile's Desktop / Documents /
/// Downloads - or any folder that CONTAINS one of those (C:\Users). A folder inside one of them is fine.
pub fn wide_dir(h: &dyn Host, d: &str) -> bool {
    let d = strip_quotes(crate::pyutil::py_strip(d));
    let dc: Vec<char> = d.chars().collect();
    if d.is_empty() || (dc.len() >= 2 && dc[1] == ':' && dc[2..].iter().all(|&c| c == '\\' || c == '/')) {
        return true; // empty, "C:" (abspath would make it the cwd), "C:\"
    }
    let forms: Vec<String> = [abspath(h, d), realpath(h, d)]
        .iter()
        .map(|p| ntpath::normcase(p).trim_end_matches(['\\', '/']).to_string())
        .collect();
    for f in &forms {
        if ntpath::splitdrive(f).1.trim_matches(['\\', '/']).is_empty() {
            return true; // C:\ or \\server\share
        }
    }
    let mut wide: Vec<String> = WIDE_ENV.iter().map(|k| h.env(k).unwrap_or_default()).collect();
    let prof = h.env("USERPROFILE").unwrap_or_default();
    if !prof.is_empty() {
        wide.extend(WIDE_PROFILE_DIRS.iter().map(|s| ntpath::join(&prof, s)));
    }
    for w in wide {
        if crate::pyutil::py_strip(&w).is_empty() {
            continue;
        }
        let nw = ntpath::normcase(&abspath(h, &w)).trim_end_matches(['\\', '/']).to_string();
        if forms.iter().any(|f| nw == *f || nw.starts_with(&format!("{f}\\"))) {
            return true;
        }
    }
    false
}

/// True iff `path` (also after resolving links) lies under `prefix` (a dir_prefix() result).
pub fn path_under(h: &dyn Host, path: Option<&str>, prefix: &str) -> bool {
    let Some(path) = path.filter(|p| !p.is_empty()) else { return false };
    if prefix.is_empty() {
        return false;
    }
    let p = strip_quotes(path);
    let full = ntpath::normcase(&realpath(h, p));
    let plain = ntpath::normcase(&abspath(h, p));
    let real_prefix = dir_prefix(h, &realpath(h, prefix.trim_end_matches('\\')));
    [&full, &plain]
        .iter()
        .any(|x| [prefix, real_prefix.as_str()].iter().any(|pre| !pre.is_empty() && x.starts_with(pre)))
}

/// `--port N` / `--port=N` if present, else None (no default - used where a guess could end a process).
pub fn explicit_port(cmd: &[String], flag: &str) -> Option<i64> {
    let eq = format!("{flag}=");
    for (i, tok) in cmd.iter().enumerate() {
        if tok == flag && i + 1 < cmd.len() {
            return py_int(&cmd[i + 1]);
        }
        if let Some(v) = tok.strip_prefix(&eq) {
            return py_int(v);
        }
    }
    None
}

// ------------------------------------------------------------------------------------------------ plain data
/// One HTTP answer from the engine's port. code None = no answer at all. Header names are lower case.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HttpReply {
    pub code: Option<u16>,
    pub json: Value,
    pub headers: HashMap<String, String>,
}

impl HttpReply {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(&name.to_ascii_lowercase()).map_or("", String::as_str)
    }
}

/// http(method, path, timeout_s): one request to the engine's own loopback port, nothing else is reachable.
pub type Http<'a> = &'a dyn Fn(&str, &str, f64) -> HttpReply;

/// What one probe of the port says (see engines/base.py ServiceState).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServiceState {
    pub answered: bool,
    pub is_engine: bool,
    pub loaded: Option<bool>,
    pub model: Option<String>,
}

pub const NO_ANSWER: ServiceState = ServiceState { answered: false, is_engine: false, loaded: None, model: None };

/// A validated command line. cmd[0] is an existing .exe; never a script (CreateProcess would run it via cmd.exe).
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    pub cmd: Vec<String>,
    pub cwd: String,
    /// added to the child's environment
    pub env: Vec<(String, String)>,
}

/// The settings cannot be turned into a launch; the text is shown to the user.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchError(pub String);

/// What a process looks like to the identity rules. None = that fact could not be read (no proof).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcFacts {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub create_time: Option<f64>,
    pub name: Option<String>,
    pub exe: Option<String>,
    pub cmdline: Option<Vec<String>>,
    pub cwd: Option<String>,
    /// working set, bytes
    pub rss: u64,
}

pub const UNLOAD_OK: &str = "ok";
pub const UNLOAD_BUSY: &str = "busy";
pub const UNLOAD_UNAVAILABLE: &str = "unavailable";
pub const UNLOAD_UNSUPPORTED: &str = "unsupported";

// ------------------------------------------------------------------------------------------------ the interface
/// One inference engine. Only the parts the supervisor and the sweep need are here; the UI extras follow later.
pub trait Engine: Send + Sync {
    /// the `backend` value in config.json
    fn id(&self) -> &'static str;
    /// shown to the user: "<name> stopped", "port held by X, not <name>"
    fn name(&self) -> &'static str;
    fn default_port(&self) -> u16;
    /// server log files are <log_prefix>-<timestamp>.log
    fn log_prefix(&self) -> &'static str;
    /// Does probe()'s is_engine prove WHICH server answers? False when other programs ship the same server.
    fn probe_proves_identity(&self) -> bool {
        true
    }
    /// How long the model must be idle before a "when it's done" stop runs (None = the app's IDLE_GRACE_S). Engines
    /// that cannot see an agent's tool calls wait longer.
    fn idle_grace_s(&self) -> Option<f64> {
        None
    }
    fn can_unload(&self) -> bool {
        false
    }
    fn can_nudge_load(&self) -> bool {
        false
    }
    fn has_launcher_files(&self) -> bool {
        false
    }
    fn unverified_text(&self) -> String {
        format!("not {}", self.name())
    }

    /// STRICT: this process is the engine's server (exact argv tokens / exe names, never a substring).
    fn is_server_process(&self, name: Option<&str>, cmdline: Option<&[String]>) -> bool;
    /// Kill-grade proof from process facts alone that `proc` (matched by is_server_process) is the user's engine.
    fn verified_by_process(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool;
    /// Fallback when the listener's pid is hidden: does this server process serve OUR port, by its command line?
    fn claims_port(&self, cmdline: &[String], port: u16, cfg: &Value, h: &dyn Host) -> bool;
    /// Ask the port what it is and whether it is ready. Must not panic.
    fn probe(&self, http: Http, timeout: f64) -> ServiceState;
    /// Validate the user's settings and return the command to run.
    fn plan_launch(&self, cfg: &Value, h: &dyn Host) -> Result<LaunchPlan, LaunchError>;
    /// Right before a REAL start: may adjust the plan (cmd[0] must stay the same) or refuse.
    fn before_launch(&self, _cfg: &Value, plan: LaunchPlan, _h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        Ok(plan)
    }
    /// LOOSE: should the sweep leave this process (and its tree) alone because it belongs to the engine?
    fn protects_process(&self, cmdline: Option<&[String]>, exe: Option<&str>, cfg: &Value, h: &dyn Host) -> bool;
    /// A descendant of the verified root that is not itself a server process: may a stop end it?
    fn owns_child(&self, _proc: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool {
        false
    }
    /// STRICT: the process listening on the port is not a server process itself: is it the helper this engine's
    /// server starts to hold its port (Basalt's python under `basalt.exe serve`)? If so, the server is looked for
    /// among its ancestors; the found root still has to be verified before any unload or kill. Default: no (the
    /// listener must be the server itself).
    fn listener_helper(&self, _proc: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool {
        false
    }
    /// Is `parent` (root's direct parent, already checked to be older) the wrapper that started root and should
    /// end with it? Default: no.
    fn launcher_process(&self, _root: &ProcFacts, _parent: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool {
        false
    }
    /// The served model's id. Default: OpenAI-style GET /v1/models, else what the probe said.
    fn fetch_model_id(&self, http: Http, state: &ServiceState) -> Option<String> {
        let r = http("GET", "/v1/models", 2.0);
        if r.code == Some(200) {
            if let Some(id) = r.json.get("data").and_then(|d| d.get(0)).and_then(|m| m.get("id")) {
                if !id.is_null() && id != &Value::Bool(false) && id != "" {
                    return Some(id.as_str().map_or_else(|| py_repr_value(id), str::to_string));
                }
            }
        }
        state.model.clone()
    }
    fn nudge_load(&self, _http: Http) -> Option<u16> {
        None
    }
    fn is_busy(&self, _http: Http) -> Option<bool> {
        None
    }
    fn unload(&self, _http: Http, _force: bool) -> &'static str {
        UNLOAD_UNSUPPORTED
    }
    /// Headers for requests AFTER the port identified itself (an API key). Never sent with the identity probe.
    fn request_headers(&self, _cfg: &Value) -> Vec<(String, String)> {
        Vec::new()
    }
    fn is_configured(&self, cfg: &Value) -> bool {
        !cfg_list(cfg, "launch_cmd").is_empty()
    }
}

/// The default backend.
pub const DEFAULT_BACKEND: &str = "strata";

/// The configured backend id; a missing, empty or non-text value means the default.
pub fn backend_of(cfg: &Value) -> String {
    match cfg.get("backend") {
        Some(Value::String(s)) if !crate::pyutil::py_strip(s).is_empty() => crate::pyutil::py_strip(s).to_lowercase(),
        _ => DEFAULT_BACKEND.to_string(),
    }
}

/// The engine for this config; an unknown backend falls back to Strata (the app must still open).
pub fn get_engine(cfg: &Value) -> Box<dyn Engine> {
    match backend_of(cfg).as_str() {
        "llama_cpp" => Box::new(LlamaCppEngine),
        "basalt" => Box::new(BasaltEngine),
        _ => Box::new(StrataEngine),
    }
}

/// The detector's engine rule for this engine and config (ProcessDetector._engine_protects).
pub fn sweep_rule<'a>(
    engine: &'a dyn Engine,
    cfg: &'a Value,
    h: &'a dyn Host,
) -> impl Fn(&crate::detector::ProcInfo) -> bool + 'a {
    move |info| engine.protects_process(info.cmdline.as_deref(), info.exe.as_deref(), cfg, h)
}

#[cfg(test)]
pub(crate) mod testhost {
    use super::Host;
    use std::collections::{HashMap, HashSet};

    /// A fixed working folder and environment, the files that "exist", and links (prefix -> target).
    #[derive(Default)]
    pub struct FakeHost {
        pub cwd: String,
        pub env: HashMap<String, String>,
        pub files: HashSet<String>,
        pub dirs: HashSet<String>,
        pub links: Vec<(String, String)>,
        pub data: Option<String>,
        pub contents: HashMap<String, Vec<u8>>,
        pub written: std::sync::Mutex<Vec<(String, String, String)>>,
    }

    impl Host for FakeHost {
        fn cwd(&self) -> String {
            self.cwd.clone()
        }
        fn env(&self, key: &str) -> Option<String> {
            self.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.clone())
        }
        fn realpath(&self, abs: &str) -> String {
            for (from, to) in &self.links {
                // normcase maps one char to one char, so char counts line up
                let n = crate::ntpath::normcase(abs);
                if let Some(rest) = n.strip_prefix(&crate::ntpath::normcase(from)) {
                    if rest.is_empty() || rest.starts_with('\\') {
                        let tail: String = abs.chars().skip(from.chars().count()).collect();
                        return format!("{to}{tail}");
                    }
                }
            }
            abs.to_string()
        }
        fn is_file(&self, path: &str) -> bool {
            self.files.contains(path)
        }
        fn is_dir(&self, path: &str) -> bool {
            self.dirs.contains(path)
        }
        fn data_dir(&self) -> Option<String> {
            self.data.clone()
        }
        fn read_file(&self, path: &str) -> Option<Vec<u8>> {
            self.contents.get(path).cloned()
        }
        fn write_replace(&self, dir: &str, target: &str, text: &str) -> Result<(), String> {
            self.written.lock().unwrap().push((dir.into(), target.into(), text.into()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testhost::FakeHost;
    use super::*;

    fn env_host() -> FakeHost {
        let mut h = FakeHost { cwd: r"C:\cwd".into(), ..Default::default() };
        for (k, v) in [
            ("USERPROFILE", r"C:\Users\me"),
            ("SystemRoot", r"C:\Windows"),
            ("ProgramFiles", r"C:\Program Files"),
            ("LOCALAPPDATA", r"C:\Users\me\AppData\Local"),
        ] {
            h.env.insert(k.into(), v.into());
        }
        h
    }

    #[test]
    fn wide_dir_cases() {
        // tests/test_engines.py t_strata_wide_dir, case by case
        let h = env_host();
        for (d, want) in [
            ("", true), ("C:\\", true), ("C:", true), ("D:\\", true), (r"\\nas\share", true), (r"C:\Users\me", true),
            (r"C:\Users", true), (r"C:\Users\me\Downloads", true), (r"C:\Users\me\Desktop\\", true),
            (r"C:\Windows", true), (r"C:\Program Files", true), (r"C:\Users\me\AppData\Local", true),
            (r"C:\Users\me\Strata", false), (r"C:\Users\me\Downloads\Strata", false),
            (r"C:\Program Files\Strata", false), (r"C:\AI\Strata", false), (r"C:\Strata", false),
        ] {
            assert_eq!(wide_dir(&h, d), want, "wide_dir({d:?})");
        }
    }

    #[test]
    fn path_under_follows_links_and_whole_segments() {
        let mut h = env_host();
        assert!(path_under(&h, Some(r"C:\AI\Strata\x.exe"), &dir_prefix(&h, r"C:\AI\Strata")));
        assert!(!path_under(&h, Some(r"C:\AI\StrataX\x.exe"), &dir_prefix(&h, r"C:\AI\Strata")));
        assert!(!path_under(&h, None, &dir_prefix(&h, r"C:\AI")) && !path_under(&h, Some("C:\\x"), ""));
        h.links.push((r"C:\Link".into(), r"C:\AI\Strata".into()));
        assert!(path_under(&h, Some(r"C:\Link\x.exe"), &dir_prefix(&h, r"C:\AI\Strata")), "a link into the folder");
        assert!(path_under(&h, Some(r"C:\AI\Strata\x.exe"), &dir_prefix(&h, r"C:\Link")), "a link as the folder");
    }

    #[test]
    fn py_int_like_python() {
        for (t, want) in [("8080", Some(8080)), (" 12 ", Some(12)), ("+7", Some(7)), ("-3", Some(-3)),
                          ("1_000", Some(1000)), ("99999999999999999999", Some(i64::MAX)),
                          ("\u{ff19}\u{ff10}\u{ff10}\u{ff10}", Some(-1)),
                          ("1__0", None), ("_1", None), ("", None), ("x", None), ("1.0", None), ("0x10", None)] {
            assert_eq!(py_int(t), want, "{t:?}");
        }
    }

    #[test]
    fn registry_defaults_to_strata() {
        assert_eq!(get_engine(&serde_json::json!({})).id(), "strata");
        assert_eq!(get_engine(&serde_json::json!({"backend": " LLAMA_CPP "})).id(), "llama_cpp");
        assert_eq!(get_engine(&serde_json::json!({"backend": "nope"})).id(), "strata");
        assert_eq!(get_engine(&serde_json::json!({"backend": 5})).id(), "strata");
    }
}
