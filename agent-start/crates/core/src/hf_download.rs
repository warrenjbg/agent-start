//! The pure half of `hf_download.py`: Hugging Face repo input, the host policy, the listing's validation, the
//! sidecar ("this .part is ours") rules, the HTTP answer checks and every message. The network and the disk are in
//! `agent_start_system::hf_download`, which calls these.
//!
//! Policy (as the Python module):
//!   * Repo ids come only through [`parse_repo`]. File paths come only from the API listing and are validated before
//!     they are offered ([`valid_gguf_path`]).
//!   * HTTPS only, default port only, no userinfo. The first request of every call goes to exactly huggingface.co;
//!     redirects are walked by hand, every hop checked by [`url_allowed`]. Plain http only to 127.0.0.1 and only
//!     with [`Hub::allow_local_http`] (tests; never in the app).
//!   * Anonymous only. Gated and private repos are refused.
//!   * Downloads are pinned to the listed commit; the huggingface.co answer must carry that commit and the listed
//!     size / sha256 ([`check_hub`]).
//!   * A `<name>.part` is this app's only when its sidecar carries the app mark AND the part's identity recorded
//!     right after the app created it ([`proven_identity`]).
//!
//! Deliberate differences from Python (stricter or equal): a non-ASCII character in a file path is allowed only when
//! it is a letter or digit (Python allows any assigned printable character; Rust has no Unicode category tables
//! here); local names are compared with to_lowercase instead of NFC + casefold; a redirect's Location must be
//! absolute or start with one '/' (as the updater's).

use serde_json::{Map, Value};

pub const HUB_HOST: &str = "huggingface.co";
pub const MAX_HOPS: usize = 5;
pub const MAX_API_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 500 * 1024 * 1024 * 1024;
pub const SPACE_MARGIN_BYTES: u64 = 1024 * 1024 * 1024;
pub const LIST_DEADLINE_S: f64 = 60.0;
pub const NET_CHUNK: usize = 256 * 1024;
pub const HASH_CHUNK: usize = 1024 * 1024;
pub const PROGRESS_INTERVAL_S: f64 = 0.1;
pub const CANCEL_POLL_S: f64 = 0.25;
pub const DEADLINE_BASE_S: f64 = 6.0 * 3600.0;
pub const DEADLINE_MIN_RATE_BPS: f64 = 512.0 * 1024.0;
pub const MAX_INPUT_CHARS: usize = 2048;
pub const MAX_PATH_CHARS: usize = 512;
pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_SIDECAR_BYTES: u64 = 4096;
pub const MAX_SIBLINGS: usize = 50000;
pub const SIDECAR_APP: &str = "agent-start";
pub const SIDECAR_TMP_SUFFIX: &str = ".agentstart-tmp";
pub const KEPT: &str = " The partial file is kept; start the download again to resume.";

const URL_HOSTS: [&str; 3] = ["huggingface.co", "www.huggingface.co", "hf.co"];
const RESERVED_FIRST: [&str; 24] = [
    "datasets", "spaces", "api", "models", "docs", "collections", "papers", "organizations", "settings", "blog",
    "join", "login", "logout", "new", "pricing", "search", "tasks", "learn", "chat", "enterprise", "posts",
    "notifications", "billing", "storage",
];
pub const REDIRECT_CODES: [u16; 5] = [301, 302, 303, 307, 308];

/// Where the requests go. The app uses [`Hub::default`] (huggingface.co, no plain http); the tests a local hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hub {
    /// listing URL = `{api_base}/api/models/<owner>/<name>?blobs=true`
    pub api_base: String,
    /// download URL = `{resolve_base}/<owner>/<name>/resolve/<commit>/<path>`
    pub resolve_base: String,
    /// plain http to 127.0.0.1 (any port) passes the host policy: tests only
    pub allow_local_http: bool,
}

impl Default for Hub {
    fn default() -> Self {
        Hub { api_base: "https://huggingface.co".into(), resolve_base: "https://huggingface.co".into(),
              allow_local_http: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    BadRepo,
    NotFound,
    Gated,
    NoGguf,
    Network,
    RateLimited,
    Refused,
    Disk,
    Exists,
    Cancelled,
    Timeout,
    Mismatch,
    Busy,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::BadRepo => "bad_repo",
            Kind::NotFound => "not_found",
            Kind::Gated => "gated",
            Kind::NoGguf => "no_gguf",
            Kind::Network => "network",
            Kind::RateLimited => "rate_limited",
            Kind::Refused => "refused",
            Kind::Disk => "disk",
            Kind::Exists => "exists",
            Kind::Cancelled => "cancelled",
            Kind::Timeout => "timeout",
            Kind::Mismatch => "mismatch",
            Kind::Busy => "busy",
        }
    }

    pub fn default_message(self) -> &'static str {
        match self {
            Kind::BadRepo => {
                "That does not look like a Hugging Face model. Paste owner/name or a huggingface.co link to a model."
            }
            Kind::NotFound => {
                "This repo does not exist or is private. Private repos need a Hugging Face login, which Agent Start \
                 does not support."
            }
            Kind::Gated => "This repo is gated: it needs a Hugging Face login, which Agent Start does not support.",
            Kind::NoGguf => "This repo has no .gguf model files that Agent Start can download.",
            Kind::Network => "Could not reach Hugging Face. Check the internet connection and try again.",
            Kind::RateLimited => "Hugging Face is limiting requests from this connection. Try again in a few minutes.",
            Kind::Refused => "The request was stopped for safety.",
            Kind::Disk => "Could not write the file to the models folder.",
            Kind::Exists => {
                "A file with this name already exists in the models folder. Agent Start never overwrites a file."
            }
            Kind::Cancelled => "Download cancelled. The partial file is kept so the download can resume later.",
            Kind::Timeout => {
                "The download took too long and was stopped. The partial file is kept so it can resume later."
            }
            Kind::Mismatch => "The file on Hugging Face does not match the list. Refresh the list and try again.",
            Kind::Busy => "Another model download is already running. Wait for it to finish or cancel it first.",
        }
    }
}

/// A refusal or failure: `kind` and a plain sentence for the user. `retry_after_s`: the server's hint for
/// RateLimited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HfError {
    pub kind: Kind,
    pub message: String,
    pub retry_after_s: Option<u64>,
}

impl HfError {
    pub fn new(kind: Kind) -> Self {
        HfError { kind, message: kind.default_message().into(), retry_after_s: None }
    }
    pub fn msg(kind: Kind, message: impl Into<String>) -> Self {
        HfError { kind, message: message.into(), retry_after_s: None }
    }
}

impl std::fmt::Display for HfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Model,
    Vision,
    Split,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HfFile {
    /// repo-relative, forward slashes
    pub path: String,
    /// basename (the local file name)
    pub name: String,
    /// bytes (for a split set: the sum of its parts)
    pub size: u64,
    /// 64 lower-case hex (for a split set: the first listed part's)
    pub sha256: String,
    pub kind: FileKind,
    pub supported: bool,
    /// why it is not supported, or ''
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoListing {
    /// as the API returned it (canonical case / after a rename)
    pub repo_id: String,
    /// 40 hex; every download is pinned to it
    pub commit: String,
    /// .gguf only, supported first, then by name
    pub files: Vec<HfFile>,
}

// ------------------------------------------------------------------------------------------- small helpers

fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `[0-9]{1,20}` as a number (None beyond u64).
fn int_text(s: &str) -> Option<u64> {
    (!s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

/// `[A-Za-z0-9_](?:[A-Za-z0-9_.\-]{0,94}[A-Za-z0-9_])?`
fn repo_part_ok(p: &str) -> bool {
    let b = p.as_bytes();
    let end_ok = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    !b.is_empty()
        && b.len() <= 96
        && end_ok(b[0])
        && end_ok(b[b.len() - 1])
        && b.iter().all(|&c| end_ok(c) || c == b'.' || c == b'-')
}

pub fn valid_repo_id(s: &str) -> bool {
    if s.len() > 193 {
        return false;
    }
    let Some((owner, name)) = s.split_once('/') else { return false };
    [owner, name].iter().all(|p| {
        repo_part_ok(p) && !p.contains("--") && !p.contains("..") && !p.to_lowercase().ends_with(".git")
    })
}

/// A character Python's `_odd_char` refuses, or one this port cannot classify (see the module doc).
fn odd_char(c: char) -> bool {
    if c.is_ascii() {
        return (c as u32) < 0x20 || c == '\u{7f}';
    }
    !c.is_alphanumeric()
}

/// Windows device names: con prn aux nul clock$ conin$ conout$ com0-9¹²³ lpt0-9¹²³ (any case).
fn reserved_device(stem: &str) -> bool {
    let l = stem.to_lowercase();
    if ["con", "prn", "aux", "nul", "clock$", "conin$", "conout$"].contains(&l.as_str()) {
        return true;
    }
    for p in ["com", "lpt"] {
        if let Some(rest) = l.strip_prefix(p) {
            let mut cs = rest.chars();
            if cs.next().is_some_and(|c| c.is_ascii_digit() || matches!(c, '\u{b9}' | '\u{b2}' | '\u{b3}'))
                && cs.next().is_none()
            {
                return true;
            }
        }
    }
    false
}

/// A repo-relative path from the API that may be offered and saved under its basename.
pub fn valid_gguf_path(p: &str) -> bool {
    if p.is_empty() || p.chars().count() > MAX_PATH_CHARS {
        return false;
    }
    if !p.to_lowercase().ends_with(".gguf") || p.starts_with('/') {
        return false;
    }
    if p.chars().any(|c| "\\:<>\"|?*".contains(c) || odd_char(c)) {
        return false;
    }
    for seg in p.split('/') {
        if matches!(seg, "" | "." | "..") || seg.chars().count() > MAX_NAME_CHARS {
            return false;
        }
        // Windows silently drops trailing dots / spaces (str.strip: any whitespace at either end)
        if seg != crate::pyutil::py_strip(seg) || seg.ends_with('.') {
            return false;
        }
    }
    let name = p.rsplit('/').next().unwrap_or("");
    if name.chars().count() <= ".gguf".len() {
        return false;
    }
    !reserved_device(name.split('.').next().unwrap_or("").trim_end_matches(' '))
}

/// urllib.parse.quote(seg, safe='') per segment: everything but A-Z a-z 0-9 _ . - ~ is %XX (UTF-8).
pub fn quote_path(path: &str) -> String {
    path.split('/').map(quote).collect::<Vec<_>>().join("/")
}

pub fn quote(seg: &str) -> String {
    let mut out = String::new();
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// (scheme, host, port) with the default port filled in; None for a URL that does not split.
pub fn origin(url: &str) -> Option<(String, String, u16)> {
    let u = crate::updater::split_url(url)?;
    let port = u.port.unwrap_or(if u.scheme == "https" { 443 } else { 80 });
    Some((u.scheme, u.host, port))
}

/// The host of a URL for a message: ASCII letters, digits, '.' and '-' only, at most 80.
pub fn host_for_msg(url: &str) -> String {
    let host = crate::updater::split_url(url).map(|u| u.host).unwrap_or_default();
    let h: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).take(80).collect();
    if h.is_empty() { "an unknown server".into() } else { h }
}

/// `RateLimit: ...;t=<s>` or `Retry-After: <s>`, capped at a day.
pub fn retry_after(get: &dyn Fn(&str) -> Option<String>) -> Option<u64> {
    if let Some(rl) = get("RateLimit") {
        // (?:^|;)\s*t=([0-9]{1,9})(?:\s*(?:;|,|$))
        for (i, part) in rl.split(';').enumerate() {
            let p = part.trim_start();
            let _ = i;
            if let Some(v) = p.strip_prefix("t=") {
                let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
                let rest = v[digits.len()..].trim_start();
                if (1..=9).contains(&digits.len()) && (rest.is_empty() || rest.starts_with(',')) {
                    return Some(digits.parse::<u64>().unwrap_or(0).min(86400));
                }
            }
        }
    }
    let ra = get("Retry-After")?;
    int_text(ra.trim()).map(|n| n.min(86400))
}

/// A non-2xx answer as the user's error. what: "repo" or "file".
pub fn http_error(code: u16, get: &dyn Fn(&str) -> Option<String>, what: &str) -> HfError {
    let err_code = get("X-Error-Code").map(|s| s.trim().to_string()).unwrap_or_default();
    if code == 429 {
        let t = retry_after(get);
        let msg = match t {
            Some(t) => format!("Hugging Face is limiting requests from this connection. Try again in {t} seconds."),
            None => Kind::RateLimited.default_message().into(),
        };
        return HfError { kind: Kind::RateLimited, message: msg, retry_after_s: t };
    }
    if err_code == "GatedRepo" && matches!(code, 401 | 403) {
        return HfError::new(Kind::Gated);
    }
    match code {
        401 => HfError::new(Kind::NotFound),
        404 if what == "file" => HfError::msg(
            Kind::NotFound,
            "This file is no longer available at the listed version. Refresh the list and try again.",
        ),
        404 => HfError::msg(Kind::NotFound, "This repo does not exist on Hugging Face. Check the name."),
        403 => HfError::msg(Kind::Network, "Hugging Face refused the request (HTTP 403). Try again later."),
        500..=599 => {
            HfError::msg(Kind::Network, format!("Hugging Face had a server problem (HTTP {code}). Try again later."))
        }
        _ => HfError::msg(Kind::Network, format!("Hugging Face answered with an unexpected status (HTTP {code}).")),
    }
}

// ------------------------------------------------------------------------------------------- repo input

/// 'owner/name' or a pasted huggingface.co / hf.co model link -> canonical 'owner/name'. BadRepo for anything else
/// (datasets, spaces, other hosts, userinfo, ports, odd ids).
pub fn parse_repo(text: &str) -> Result<String, HfError> {
    let bad = || HfError::new(Kind::BadRepo);
    let s = crate::pyutil::py_strip(text);
    if s.is_empty() || s.chars().count() > MAX_INPUT_CHARS || s.chars().any(|c| !('\u{21}'..='\u{7e}').contains(&c)) {
        return Err(bad());
    }
    let low = s.to_lowercase();
    let host_first = URL_HOSTS.iter().any(|h| low.starts_with(&format!("{h}/")));
    if !s.contains("://") && !host_first {
        let owner = s.split('/').next().unwrap_or("");
        if RESERVED_FIRST.contains(&owner.to_lowercase().as_str()) || !valid_repo_id(s) {
            return Err(bad());
        }
        return Ok(s.to_string());
    }
    let full = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let (scheme, after) = full.split_once("://").ok_or_else(bad)?;
    if !matches!(scheme.to_lowercase().as_str(), "http" | "https") {
        return Err(bad());
    }
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (netloc, rest) = after.split_at(end);
    // no userinfo, no port, no other host: the netloc is one of the hosts, nothing more
    if !URL_HOSTS.contains(&netloc.to_lowercase().as_str()) {
        return Err(bad());
    }
    let path = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let segs: Vec<&str> = path.split('/').collect();
    if segs.len() < 3 || !segs[0].is_empty() {
        return Err(bad());
    }
    let mut segs = &segs[1..];
    if segs.last() == Some(&"") {
        segs = &segs[..segs.len() - 1];
    }
    if segs.len() < 2 || RESERVED_FIRST.contains(&segs[0].to_lowercase().as_str()) {
        return Err(bad());
    }
    let more = &segs[2..];
    if !more.is_empty() {
        let ok = match more[0] {
            "tree" => more.len() >= 2,
            "blob" | "resolve" => more.len() >= 3,
            _ => false,
        };
        if !ok || more.iter().any(|x| x.is_empty()) {
            return Err(bad());
        }
    }
    let repo = format!("{}/{}", segs[0], segs[1]);
    if !valid_repo_id(&repo) {
        return Err(bad());
    }
    Ok(repo)
}

// ------------------------------------------------------------------------------------------- host policy

fn label_ok(l: &str) -> bool {
    let b = l.as_bytes();
    let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 63 && edge(b[0]) && edge(b[b.len() - 1])
        && b.iter().all(|&c| edge(c) || c == b'-')
}

/// The host policy for one request. HTTPS, default port, no userinfo, ASCII only. first_hop: the host must be
/// exactly huggingface.co. Later hops: huggingface.co, or a dot-anchored *.hf.co subdomain that does not start
/// with cas-server. or transfer. Plain http to 127.0.0.1 only with `allow_local_http`.
pub fn url_allowed(url: &str, first_hop: bool, allow_local_http: bool) -> bool {
    if url.is_empty() || url.len() > 16384 || url.chars().any(|c| !('\u{21}'..='\u{7e}').contains(&c)) {
        return false;
    }
    let Some(u) = crate::updater::split_url(url) else { return false };
    if u.host.is_empty() || u.userinfo {
        return false;
    }
    if u.scheme == "http" && u.host == "127.0.0.1" && allow_local_http {
        return true;
    }
    if u.scheme != "https" || !matches!(u.port, None | Some(443)) {
        return false;
    }
    if u.host == HUB_HOST {
        return true;
    }
    if first_hop {
        return false;
    }
    let labels: Vec<&str> = u.host.split('.').collect();
    if labels.len() < 3 || labels[labels.len() - 2..] != ["hf", "co"] {
        return false;
    }
    if !labels.iter().all(|l| label_ok(l)) {
        return false;
    }
    !u.host.starts_with("cas-server.") && !u.host.starts_with("transfer.")
}

// ------------------------------------------------------------------------------------------- listing

fn json_int(v: Option<&Value>) -> Option<u64> {
    v.filter(|x| x.is_u64() || x.is_i64()).and_then(Value::as_u64)
}

/// (path, size, sha256) for a usable .gguf sibling.
fn sibling(s: &Value) -> Option<(String, u64, String)> {
    let o = s.as_object()?;
    let path = o.get("rfilename")?.as_str()?;
    if !valid_gguf_path(path) {
        return None;
    }
    let lfs = o.get("lfs")?.as_object()?;
    let sha = lfs.get("sha256")?.as_str()?.to_lowercase();
    if !is_hex(&sha, 64) {
        return None;
    }
    // a bool or a float is not a size (a negative one is not usable either)
    let size = lfs.get("size").filter(|x| x.is_u64() || x.is_i64())?;
    let size = size.as_u64().filter(|&n| n > 0 && n <= MAX_FILE_BYTES)?;
    match o.get("size") {
        None | Some(Value::Null) => {}
        top => {
            if json_int(top) != Some(size) {
                return None;
            }
        }
    }
    Some((path.to_string(), size, sha))
}

/// `(?P<stem>.+)-(?P<i>[0-9]{5})-of-(?P<n>[0-9]{5})\.gguf` (any case): (stem, i, n).
fn split_name(name: &str) -> Option<(&str, u32, u32)> {
    let b = name.as_bytes();
    if b.len() < 21 {
        return None;
    }
    if !name.is_char_boundary(name.len() - 20) {
        return None;
    }
    let tail = &name[name.len() - 20..]; // -00001-of-00003.gguf
    let t = tail.as_bytes();
    let digits = |r: &[u8]| r.iter().all(u8::is_ascii_digit);
    if t[0] != b'-' || !digits(&t[1..6]) || !t[6..10].eq_ignore_ascii_case(b"-of-") || !digits(&t[10..15])
        || !t[15..].eq_ignore_ascii_case(b".gguf")
    {
        return None;
    }
    let stem = &name[..name.len() - 20];
    if stem.is_empty() {
        return None;
    }
    Some((stem, tail[1..6].parse().ok()?, tail[10..15].parse().ok()?))
}

/// The API's model info -> the validated .gguf files pinned to the commit it reports.
pub fn parse_listing(data: &Value) -> Result<RepoListing, HfError> {
    let bad = || HfError::msg(Kind::Network, "Hugging Face sent an answer Agent Start could not read.");
    let o = data.as_object().ok_or_else(bad)?;
    match o.get("gated") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => return Err(HfError::new(Kind::Gated)),
    }
    if o.get("private") == Some(&Value::Bool(true)) {
        return Err(HfError::new(Kind::NotFound));
    }
    if o.get("disabled") == Some(&Value::Bool(true)) {
        return Err(HfError::msg(Kind::NotFound, "This repo has been disabled on Hugging Face."));
    }
    let rid = o.get("id").and_then(Value::as_str).filter(|r| valid_repo_id(r)).ok_or_else(bad)?;
    let commit = o.get("sha").and_then(Value::as_str).ok_or_else(bad)?.to_lowercase();
    let siblings = o.get("siblings").and_then(Value::as_array).ok_or_else(bad)?;
    if !is_hex(&commit, 40) {
        return Err(bad());
    }
    let mut singles: Vec<HfFile> = Vec::new();
    // (folder lower, stem lower, n) -> [(i, path, name, size, sha)] in listing order, first of each i kept
    type Part = (u32, String, String, u64, String);
    let mut groups: Vec<((String, String, u32), Vec<Part>)> = Vec::new();
    for s in siblings.iter().take(MAX_SIBLINGS) {
        let Some((path, size, sha)) = sibling(s) else { continue };
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        if let Some((stem, i, n)) = split_name(&name) {
            let folder = path[..path.len() - name.len()].to_lowercase();
            let key = (folder, stem.to_lowercase(), n);
            let pos = match groups.iter().position(|(k, _)| *k == key) {
                Some(p) => p,
                None => {
                    groups.push((key, Vec::new()));
                    groups.len() - 1
                }
            };
            let parts = &mut groups[pos].1;
            if !parts.iter().any(|p| p.0 == i) {
                parts.push((i, path.clone(), name, size, sha));
            }
            continue;
        }
        if !singles.iter().any(|f| f.path == path) {
            let kind = if name.to_lowercase().contains("mmproj") { FileKind::Vision } else { FileKind::Model };
            singles.push(HfFile { path, name, size, sha256: sha, kind, supported: true, note: String::new() });
        }
    }
    let mut files = singles;
    for ((_, _, n), parts) in groups {
        let first = parts.iter().min_by_key(|p| p.0).expect("a group has a part");
        let total: u64 = parts.iter().map(|p| p.3).sum();
        files.push(HfFile {
            path: first.1.clone(),
            name: first.2.clone(),
            size: total,
            sha256: first.4.clone(),
            kind: FileKind::Split,
            supported: false,
            note: format!("Split into {n} parts ({} listed); split models are not supported.", parts.len()),
        });
    }
    if files.is_empty() {
        return Err(HfError::new(Kind::NoGguf));
    }
    files.sort_by(|a, b| {
        (!a.supported, a.name.to_lowercase(), &a.path).cmp(&(!b.supported, b.name.to_lowercase(), &b.path))
    });
    Ok(RepoListing { repo_id: rid.to_string(), commit, files })
}

// ------------------------------------------------------------------------------------------- selections

pub fn check_file(f: &HfFile) -> Result<(), HfError> {
    if !valid_gguf_path(&f.path) || f.path.rsplit('/').next() != Some(f.name.as_str()) {
        return Err(HfError::msg(Kind::Refused, "This file name is not safe to save."));
    }
    if !is_hex(&f.sha256, 64) {
        return Err(HfError::msg(Kind::Refused, "This file has no valid checksum."));
    }
    if f.size == 0 {
        return Err(HfError::msg(Kind::Refused, "This file has an invalid size."));
    }
    Ok(())
}

/// The file is one of the listing's, downloadable, with a sane listing around it.
pub fn check_inputs(listing: &RepoListing, f: &HfFile) -> Result<(), HfError> {
    check_file(f)?;
    if !valid_repo_id(&listing.repo_id) || !is_hex(&listing.commit, 40) || !listing.files.contains(f) {
        return Err(HfError::msg(Kind::Refused, "Invalid file selection. Refresh the list and try again."));
    }
    if f.kind == FileKind::Split || !f.supported {
        let note = if f.note.is_empty() { "This file cannot be downloaded by Agent Start." } else { f.note.as_str() };
        return Err(HfError::msg(Kind::Refused, note));
    }
    if f.size > MAX_FILE_BYTES {
        return Err(HfError::msg(Kind::Refused, "This file has an invalid size."));
    }
    Ok(())
}

/// Two names that are one file in a Windows folder (letter case does not count).
pub fn local_key(name: &str) -> String {
    crate::ntpath::normcase(name).to_lowercase()
}

/// Refuse a batch in which two files would be saved under the same local name (Q4/model.gguf and Q8/model.gguf).
pub fn check_batch(files: &[HfFile]) -> Result<(), HfError> {
    let mut seen: Vec<(String, &HfFile)> = Vec::new();
    for f in files {
        check_file(f)?;
        let k = local_key(&f.name);
        if let Some((_, first)) = seen.iter().find(|(sk, _)| *sk == k) {
            if first.path != f.path {
                return Err(HfError::msg(Kind::Refused, format!(
                    "Two of the chosen files would both be saved as {} ({} and {}), and a models folder holds only \
                     one file by that name. Choose one of them.", f.name, first.path, f.path)));
            }
            continue;
        }
        seen.push((k, f));
    }
    Ok(())
}

/// DEADLINE_BASE_S plus the file's time at DEADLINE_MIN_RATE_BPS.
pub fn deadline_for(size: u64) -> f64 {
    DEADLINE_BASE_S + size as f64 / DEADLINE_MIN_RATE_BPS
}

pub fn gib(n: Option<u64>) -> String {
    n.map_or_else(|| "?".into(), |n| format!("{:.1} GB", n as f64 / (1024.0 * 1024.0 * 1024.0)))
}

// ------------------------------------------------------------------------------------------- sidecar

/// Who a file is: its file index, its volume and its creation time (ns since 1970).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub ino: u64,
    pub dev: u64,
    pub birth_ns: Option<i64>,
}

impl Identity {
    pub fn to_json(self) -> Value {
        serde_json::json!({"ino": self.ino, "dev": self.dev, "birth_ns": self.birth_ns})
    }
}

/// The note's fields for this file (without the part's identity), in Python's key order.
pub fn sidecar_expected(listing: &RepoListing, f: &HfFile) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("app".into(), SIDECAR_APP.into());
    m.insert("repo".into(), listing.repo_id.clone().into());
    m.insert("commit".into(), listing.commit.clone().into());
    m.insert("path".into(), f.path.clone().into());
    m.insert("size".into(), f.size.into());
    m.insert("sha256".into(), f.sha256.clone().into());
    m
}

/// The note text: sidecar_expected, plus the part's identity when given (compact JSON; only parsed, never compared
/// as text).
pub fn sidecar_text(listing: &RepoListing, f: &HfFile, part: Option<Identity>) -> String {
    let mut m = sidecar_expected(listing, f);
    if let Some(id) = part {
        m.insert("part".into(), id.to_json());
    }
    Value::Object(m).to_string()
}

/// A parsed note of this app's (the app mark), else None. Bytes beyond MAX_SIDECAR_BYTES are not a note.
pub fn parse_sidecar(bytes: &[u8]) -> Option<Map<String, Value>> {
    if bytes.len() as u64 > MAX_SIDECAR_BYTES {
        return None;
    }
    let v: Value = serde_json::from_str(std::str::from_utf8(bytes).ok()?).ok()?;
    let Value::Object(m) = v else { return None };
    (m.get("app").and_then(Value::as_str) == Some(SIDECAR_APP)).then_some(m)
}

/// The note names exactly this file at this commit (its recorded identity aside).
pub fn sidecar_matches(note: Option<&Map<String, Value>>, listing: &RepoListing, f: &HfFile) -> bool {
    let Some(note) = note else { return false };
    if json_int(note.get("size")).is_none() {
        return false;
    }
    let mut n = note.clone();
    n.remove("part");
    n == sidecar_expected(listing, f)
}

/// The part identity the note recorded, when it is well formed (exactly ino, dev, birth_ns; ino an int > 0, dev an
/// int, birth_ns null or an int). None proves nothing.
pub fn proven_identity(note: Option<&Map<String, Value>>) -> Option<Identity> {
    let want = note?.get("part")?.as_object()?;
    if want.len() != 3 || !["ino", "dev", "birth_ns"].iter().all(|k| want.contains_key(*k)) {
        return None;
    }
    let ino = json_int(want.get("ino")).filter(|&i| i != 0)?;
    let dev = json_int(want.get("dev"))?;
    let birth_ns = match want.get("birth_ns")? {
        Value::Null => None,
        v if v.is_i64() || v.is_u64() => Some(v.as_i64()?),
        _ => return None,
    };
    Some(Identity { ino, dev, birth_ns })
}

/// Exists when this app's kept `<name>.part` belongs to a DIFFERENT file (another repo folder or another repo with
/// the same file name): it is that download's progress, neither resumed into nor deleted for this one.
pub fn other_job(note: Option<&Map<String, Value>>, f: &HfFile, listing: Option<&RepoListing>) -> Option<HfError> {
    let note = note?;
    let repo = note.get("repo").and_then(Value::as_str);
    let path = note.get("path").and_then(Value::as_str);
    let same_path = path == Some(f.path.as_str());
    let same_repo = listing.is_none_or(|l| repo.is_some_and(|r| r.to_lowercase() == l.repo_id.to_lowercase()));
    if same_path && same_repo {
        return None;
    }
    let what = match (repo, path) {
        (Some(r), Some(p)) if valid_repo_id(r) && valid_gguf_path(p) => format!("{p} from {r}"),
        _ => "another file".into(),
    };
    Some(HfError::msg(Kind::Exists, format!(
        "{}.part in the models folder is the kept partial download of {what}, not of {}. Finish or discard that \
         download first; Agent Start never mixes two files.", f.name, f.path)))
}

pub fn not_ours(name: &str) -> HfError {
    HfError::msg(Kind::Exists, format!(
        "{name} is already in the models folder and Agent Start cannot confirm it made it (another program's \
         download?). It was left alone; move or delete it first."))
}

// ------------------------------------------------------------------------------------------- answers

/// A header lookup by name (any case).
pub type Headers<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The huggingface.co answer's headers, checked before the download server is contacted: the listed commit, size
/// and sha256 (when those headers are present).
pub fn check_hub(hub: Option<Headers>, listing: &RepoListing, f: &HfFile) -> Result<(), HfError> {
    let stale = || HfError::msg(Kind::Mismatch,
        "Hugging Face reports a different version of this file than the list shows. Refresh the list and try again.");
    let Some(get) = hub else { return Err(stale()) };
    let commit = get("X-Repo-Commit").unwrap_or_default().trim().to_lowercase();
    if commit != listing.commit {
        return Err(stale());
    }
    if let Some(ls) = get("X-Linked-Size")
        && int_text(ls.trim()) != Some(f.size)
    {
        return Err(stale());
    }
    if let Some(le) = get("X-Linked-ETag")
        && le.trim().trim_matches('"').to_lowercase() != f.sha256
    {
        return Err(stale());
    }
    Ok(())
}

/// What a download answer must carry. Ok(bytes expected in the body); Err(None) = the resume was not accepted
/// (start from zero); Err(Some(e)) = refuse.
pub fn check_response(status: u16, content_range: Option<&str>, content_length: Option<&str>, offset: u64, size: u64)
    -> Result<u64, Option<HfError>> {
    let expect = if offset > 0 && status == 206 {
        // bytes\s+(\d{1,20})-(\d{1,20})/(\d{1,20}) (any case), exactly from the offset to the end of the full size
        let cr = content_range.unwrap_or("").trim();
        let ok = cr.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("bytes"))
            && cr[5..].starts_with(|c: char| c.is_whitespace())
            && {
                let r = cr[5..].trim_start();
                let parse = || -> Option<(u64, u64, u64)> {
                    let (range, total) = r.split_once('/')?;
                    let (a, b) = range.split_once('-')?;
                    Some((int_text(a)?, int_text(b)?, int_text(total)?))
                };
                parse() == Some((offset, size - 1, size))
            };
        if !ok {
            return Err(None);
        }
        size - offset
    } else if status == 200 {
        size
    } else {
        return Err(Some(HfError::msg(Kind::Network,
            format!("The download server answered with an unexpected status (HTTP {status}).")) ));
    };
    if let Some(cl) = content_length
        && int_text(cl.trim()) != Some(expect)
    {
        return Err(Some(HfError::msg(Kind::Mismatch,
            "The download server reports a different file size than the list shows. Refresh the list and try again.")));
    }
    Ok(expect)
}

#[cfg(test)]
mod tests;
