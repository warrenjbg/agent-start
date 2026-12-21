//! The pure half of the in-app updater (port of `updater.py`): versions, the check schedule's `due()`, the URL
//! policy every request and every redirect hop is held to, the release listing -> "newer" / "unsigned" / "current" /
//! "error", the `.sig` fetch outcome, the names cleanup may touch, and the installer's argv. The HTTP, the files and
//! the installer start are in `agent_start_system::updater`, which calls these.
//!
//! Policy (unchanged from Python):
//!   * HTTPS only, default port only. Plain http only for host 127.0.0.1, and only when [`Policy::allow_local_http`]
//!     is set (tests; never the app).
//!   * The asset URL must be EXACTLY `<download_base>/<repo>/releases/download/<tag>/<asset>`, and the release must
//!     publish a sha256 digest for it. No digest -> no update is offered.
//!   * With release keys in the build, a release is offered only with a valid signature of one of them over
//!     (repo, version, asset, size, sha256); a signature fetch that did not finish is "error" (retried in an hour),
//!     a missing or bad one is "unsigned" (never installed from here).

use serde_json::Value;

use crate::ntpath;
use crate::pyutil::py_strip;
use crate::update_sig::{self, Release, MAX_SIG_BYTES, SIG_SUFFIX};

pub const REPO: &str = "warrenjbg/agent-start";
pub const CHECK_INTERVAL_S: f64 = 24.0 * 3600.0;
pub const RETRY_AFTER_ERROR_S: f64 = 3600.0;
pub const LATEST_API_URL: &str = "https://api.github.com/repos/warrenjbg/agent-start/releases/latest";
pub const DOWNLOAD_BASE: &str = "https://github.com";
pub const DEFAULT_ALLOWED_HOSTS: [&str; 3] =
    ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
pub const API_HOSTS: [&str; 1] = ["api.github.com"];
pub const CHUNK: usize = 64 * 1024;
pub const MAX_API_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_INSTALLER_BYTES: u64 = 500 * 1024 * 1024;
/// Overall cap for one API check (connect + body), on top of the per-operation timeout.
pub const CHECK_DEADLINE_S: f64 = 60.0;
/// A socket wait can end a hair before the same span has passed on the monotonic clock. When the deadline is the
/// nearer limit the socket waits this much past it, so that the deadline check, not the socket, ends the transfer
/// and the message is "timed out".
pub const DEADLINE_SLACK_S: f64 = 0.05;
/// Overall cap for fetching the release's .sig, counted from its own request.
pub const SIG_DEADLINE_S: f64 = 30.0;
/// Redirect hops followed (urllib's limit); each one is checked against the allow-list.
pub const MAX_REDIRECTS: usize = 10;
pub const INSTALLER_ARGS: [&str; 4] = ["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"];

/// What a check found (`updater.check`'s status strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Newer,
    Unsigned,
    Current,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Newer => "newer",
            Status::Unsigned => "unsigned",
            Status::Current => "current",
            Status::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateInfo {
    pub version: String,
    pub tag: String,
    pub asset_name: String,
    pub asset_url: String,
    pub size: u64,
    /// lower-case hex; required (download and launch refuse anything else)
    pub sha256: String,
    pub page_url: String,
    /// the release's .sig (OpenSSH SSHSIG text) when this build carries release keys
    pub signature: String,
}

/// Where the updater may go and what it trusts. [`Policy::app`] is the only one the app uses; tests point
/// `download_base` at a fake server and set `allow_local_http`.
#[derive(Debug, Clone)]
pub struct Policy {
    pub repo: String,
    pub api_url: String,
    pub download_base: String,
    pub allow_local_http: bool,
    pub keys: Vec<[u8; 32]>,
}

impl Policy {
    pub fn app() -> Policy {
        Policy {
            repo: REPO.into(),
            api_url: LATEST_API_URL.into(),
            download_base: DOWNLOAD_BASE.into(),
            allow_local_http: false,
            keys: update_sig::PUBLIC_KEYS.to_vec(),
        }
    }

    pub fn key_refs(&self) -> Vec<&[u8]> {
        self.keys.iter().map(|k| k.as_slice()).collect()
    }

    /// The release keys are in this build: a release needs a valid signature.
    pub fn signed(&self) -> bool {
        update_sig::enabled(&self.key_refs())
    }

    /// The hosts an installer (and its .sig) may come from.
    pub fn download_hosts(&self) -> Vec<String> {
        let mut h: Vec<String> = DEFAULT_ALLOWED_HOSTS.iter().map(|s| s.to_string()).collect();
        if self.allow_local_http {
            h.push("127.0.0.1".into());
        }
        h
    }

    /// The hosts the API answer may come from: api.github.com, plus the host of a non-default api_url (tests).
    pub fn api_hosts(&self) -> Vec<String> {
        let mut h: Vec<String> = API_HOSTS.iter().map(|s| s.to_string()).collect();
        if self.api_url != LATEST_API_URL
            && let Some(u) = split_url(&self.api_url)
        {
            h.push(u.host);
        }
        h
    }

    /// Ok when `sig` is a valid signature of this release's keys over `info`'s values.
    pub fn signature_ok(&self, info: &UpdateInfo) -> bool {
        let Ok(size) = i64::try_from(info.size) else { return false };
        let rel = Release {
            repo: &self.repo,
            version: &info.version,
            asset_name: &info.asset_name,
            size,
            sha256: &info.sha256,
        };
        update_sig::verify_release(info.signature.as_bytes(), &rel, &self.key_refs())
    }
}

// ------------------------------------------------------------------------------------------------ versions

/// Python's `\s` / `str.strip()` for ASCII.
fn py_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c | 0x1c..=0x1f)
}

/// `\d{1,6}(?:\.\d{1,6}){0,3}` (ASCII digits) -> the numbers.
fn version_parts(s: &str) -> Option<Vec<u32>> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() > 4 || parts.iter().any(|p| p.is_empty() || p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some(parts.iter().map(|p| p.parse().expect("digits")).collect())
}

/// 'v1.10.0' -> [1, 10, 0]. None for anything that is not 1-4 dot-separated integers (surrounding whitespace and
/// one leading v/V allowed). ASCII digits only: Python's regex also took other Unicode digits.
pub fn parse_version(s: &str) -> Option<Vec<u32>> {
    let b = s.as_bytes();
    let (mut i, mut j) = (0, b.len());
    while i < j && py_space(b[i]) {
        i += 1;
    }
    while j > i && py_space(b[j - 1]) {
        j -= 1;
    }
    let t = &s[i..j];
    version_parts(t.strip_prefix(['v', 'V']).unwrap_or(t))
}

/// A release tag: one optional v/V, then the version, nothing around it (`updater._TAG_RE`).
pub fn tag_ok(tag: &str) -> bool {
    version_parts(tag.strip_prefix(['v', 'V']).unwrap_or(tag)).is_some()
}

pub fn cmp_versions(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    let n = a.len().max(b.len());
    let pad = |v: &[u32]| (0..n).map(|i| v.get(i).copied().unwrap_or(0)).collect::<Vec<u32>>();
    pad(a).cmp(&pad(b))
}

/// True when version a is strictly newer than b. Unparseable input on either side -> false.
pub fn is_newer(a: &str, b: &str) -> bool {
    match (parse_version(a), parse_version(b)) {
        (Some(a), Some(b)) => cmp_versions(&a, &b).is_gt(),
        _ => false,
    }
}

/// True when a check is due: never checked, last is not a finite number, the clock went backwards, or interval_s
/// has passed.
pub fn due(last_check_epoch: Option<f64>, now: f64, interval_s: f64) -> bool {
    let Some(last) = last_check_epoch.filter(|x| x.is_finite()) else { return true };
    if !now.is_finite() || last > now {
        return true;
    }
    now - last >= interval_s
}

/// The wait handed to the socket: the per-operation limit, or what is left of the deadline plus the slack when that
/// is nearer (`min(timeout, left + DEADLINE_SLACK_S)`).
pub fn socket_wait(timeout_s: f64, left_s: f64) -> f64 {
    timeout_s.min(left_s + DEADLINE_SLACK_S)
}

// ------------------------------------------------------------------------------------------------ url policy

/// The parts of a URL the policy looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub userinfo: bool,
    /// everything after the authority (path, query, fragment)
    pub rest: String,
}

/// A strict URL split. None for anything Python's urlsplit would read loosely: a control, space, non-ASCII or
/// backslash character anywhere, no `scheme://`, a bracketed (IPv6) host, a port that is not 1-5 digits <= 65535.
pub fn split_url(url: &str) -> Option<UrlParts> {
    if url.bytes().any(|b| b <= 0x20 || b >= 0x7f || b == b'\\') {
        return None;
    }
    let (scheme, after) = url.split_once("://")?;
    let sb = scheme.as_bytes();
    if sb.is_empty() || !sb[0].is_ascii_alphabetic()
        || !sb.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (netloc, rest) = after.split_at(end);
    let userinfo = netloc.contains('@');
    let hostport = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    if hostport.starts_with('[') {
        return None;
    }
    let (host, port) = match hostport.rsplit_once(':') {
        None => (hostport, None),
        Some((h, "")) => (h, None),
        Some((h, p)) => {
            if p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (h, Some(u16::try_from(p.parse::<u32>().ok()?).ok()?))
        }
    };
    Some(UrlParts {
        scheme: scheme.to_ascii_lowercase(),
        host: host.to_ascii_lowercase(),
        port,
        userinfo,
        rest: rest.to_string(),
    })
}

/// The scheme / host / port rule every request and every redirect hop must pass.
pub fn url_ok(url: &str, allowed_hosts: &[impl AsRef<str>], allow_local_http: bool) -> bool {
    let Some(u) = split_url(url) else { return false };
    if u.host.is_empty() || u.userinfo {
        return false;
    }
    match u.scheme.as_str() {
        "https" => {
            if !matches!(u.port, None | Some(443)) {
                return false;
            }
        }
        "http" if u.host == "127.0.0.1" && allow_local_http => {}
        _ => return false,
    }
    allowed_hosts.iter().any(|h| h.as_ref().eq_ignore_ascii_case(&u.host))
}

/// Resolve a redirect's Location against the URL that answered: absolute URLs as they are, `/path` on the same
/// origin. Anything else (scheme-relative, relative paths) is refused: GitHub only sends absolute ones.
pub fn redirect_target(current: &str, location: &str) -> Option<String> {
    if location.contains("://") {
        return Some(location.to_string());
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let (scheme, after) = current.split_once("://")?;
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        return Some(format!("{scheme}://{}{location}", &after[..end]));
    }
    None
}

/// The one URL an installer may come from.
pub fn expected_asset_url(policy: &Policy, tag: &str, asset_name: &str) -> Option<String> {
    if !tag_ok(tag) || asset_version(asset_name).is_none() {
        return None;
    }
    Some(format!("{}/{}/releases/download/{tag}/{asset_name}", policy.download_base, policy.repo))
}

/// Lower-case hex SHA-256 of `data` (the form a release listing's "sha256:<hex>" digest takes).
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

// ------------------------------------------------------------------------------------------------ names

/// `AgentStart-Setup-<version>.exe` -> the version text.
pub fn asset_version(name: &str) -> Option<&str> {
    let v = name.strip_prefix("AgentStart-Setup-")?.strip_suffix(".exe")?;
    version_parts(v).map(|_| v)
}

/// `AgentStart-Setup-<version>.exe.part`.
pub fn is_part_name(name: &str) -> bool {
    name.strip_suffix(".part").is_some_and(|n| asset_version(n).is_some())
}

/// An installer name that is safe to join to the download folder.
pub fn safe_name(name: &str) -> bool {
    !name.contains(['/', '\\', ':', '\0']) && !name.contains("..") && asset_version(name).is_some()
}

/// What cleanup does with one entry of the download folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    /// an installer not newer than the running version
    Remove,
    /// an installer newer than the running version (or the running version is unknown)
    Keep,
    /// our partial download: removed unless a download runs
    Part,
    /// not ours
    Ignore,
}

pub fn cleanup_action(name: &str, current: &str) -> Cleanup {
    if let Some(v) = asset_version(name) {
        let newer = match (parse_version(v), parse_version(current)) {
            (Some(v), Some(c)) => cmp_versions(&v, &c).is_gt(),
            _ => true,
        };
        return if newer { Cleanup::Keep } else { Cleanup::Remove };
    }
    if is_part_name(name) { Cleanup::Part } else { Cleanup::Ignore }
}

// ------------------------------------------------------------------------------------------------ the listing

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A JSON integer in 1..=max (Python: an int, not a bool or float).
fn size_in(v: Option<&Value>, max: u64) -> Option<u64> {
    v?.as_u64().filter(|n| (1..=max).contains(n))
}

/// `asset.get("state", "uploaded") == "uploaded"`.
fn uploaded(a: &serde_json::Map<String, Value>) -> bool {
    a.get("state").is_none_or(|s| s.as_str() == Some("uploaded"))
}

/// `digest[7:].strip().lower()` when the digest starts with "sha256:" (any case) and the rest is 64 hex digits.
fn sha_of_digest(digest: Option<&Value>) -> Result<String, String> {
    let Some(d) = digest.and_then(Value::as_str) else { return Err("no sha256 digest".into()) };
    let head: String = d.chars().take(7).collect();
    if head.to_lowercase() != "sha256:" {
        return Err("no sha256 digest".into());
    }
    let rest = &d[head.len()..];
    let sha = py_strip(rest).trim_matches(char::is_whitespace).to_lowercase();
    if update_sig::sha_ok(&sha) { Ok(sha) } else { Err("malformed sha256 digest".into()) }
}

/// Where a release's signature is, as the listing says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigListing {
    /// the build has no release keys: the signature is not looked at
    NotNeeded,
    /// no usable .sig asset listed (missing, wrong URL, size or state): "unsigned"
    Missing,
    /// fetch it here; it must be exactly `size` bytes
    Fetch { url: String, size: usize },
}

/// The release listing, read: "current", or a newer release (with where its signature is), or an error reason.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Listing {
    Current,
    Newer(UpdateInfo, SigListing),
}

/// Read the API answer (`updater._check` after the fetch). `current` must already be a version.
pub fn read_listing(policy: &Policy, body: &[u8], current: &[u32]) -> Result<Listing, String> {
    let text = std::str::from_utf8(body).map_err(|_| "response is not UTF-8")?;
    let data: Value = serde_json::from_str(text).map_err(|e| format!("bad JSON: {e}"))?;
    let Some(data) = data.as_object() else { return Err("response is not an object".into()) };
    if truthy(data.get("draft")) || truthy(data.get("prerelease")) {
        return Err("latest is draft/prerelease".into());
    }
    let Some(tag) = data.get("tag_name").and_then(Value::as_str).filter(|t| tag_ok(t)) else {
        return Err("unparseable tag".into());
    };
    let ver = parse_version(tag).expect("tag_ok");
    let version = ver.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
    if cmp_versions(&ver, current).is_le() {
        return Ok(Listing::Current);
    }
    let want = format!("AgentStart-Setup-{version}.exe");
    let assets = data.get("assets").and_then(Value::as_array);
    let find = |name: &str| {
        assets.into_iter().flatten().filter_map(Value::as_object).find(|a| a.get("name").and_then(Value::as_str) == Some(name))
    };
    let Some(asset) = find(&want) else { return Err(format!("release {tag} has no asset {want}")) };
    let expected = expected_asset_url(policy, tag, &want);
    let asset_url = asset.get("browser_download_url").and_then(Value::as_str);
    let (Some(expected), Some(asset_url)) = (expected, asset_url) else {
        return Err("asset URL is not the expected one".into());
    };
    if asset_url != expected {
        return Err("asset URL is not the expected one".into());
    }
    if !url_ok(asset_url, &policy.download_hosts(), policy.allow_local_http) {
        return Err("asset URL not allowed".into());
    }
    let Some(size) = size_in(asset.get("size"), MAX_INSTALLER_BYTES) else { return Err("bad asset size".into()) };
    if !uploaded(asset) {
        return Err("asset state is not 'uploaded'".into());
    }
    let sha256 = sha_of_digest(asset.get("digest"))?;
    let prefix = format!("https://github.com/{}/", policy.repo);
    let page_url = match data.get("html_url").and_then(Value::as_str) {
        Some(p) if p.starts_with(&prefix) => p.to_string(),
        _ => format!("https://github.com/{}/releases/tag/{tag}", policy.repo),
    };
    let info = UpdateInfo {
        version,
        tag: tag.to_string(),
        asset_name: want.clone(),
        asset_url: asset_url.to_string(),
        size,
        sha256,
        page_url,
        signature: String::new(),
    };
    if !policy.signed() {
        return Ok(Listing::Newer(info, SigListing::NotNeeded));
    }
    let sig = match find(&format!("{want}{SIG_SUFFIX}")) {
        None => SigListing::Missing,
        Some(a) => {
            let url = a.get("browser_download_url").and_then(Value::as_str).unwrap_or("");
            let size = size_in(a.get("size"), MAX_SIG_BYTES as u64);
            if url != format!("{expected}{SIG_SUFFIX}") || !url_ok(url, &policy.download_hosts(), policy.allow_local_http) {
                SigListing::Missing
            } else if let (Some(size), true) = (size, uploaded(a)) {
                SigListing::Fetch { url: url.to_string(), size: size as usize }
            } else {
                SigListing::Missing
            }
        }
    };
    Ok(Listing::Newer(info, sig))
}

/// How the .sig fetch ended (`updater._fetch_signature`'s SIG_OK / SIG_NONE / SIG_FAILED).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigFetch {
    /// the body arrived whole, exactly the listed size, ASCII (whether it verifies is checked after)
    Ok(String),
    /// no usable signature exists (refused by the server, a redirect off the allowed hosts, not what was listed)
    None,
    /// the fetch did not finish (timeout, reset, 5xx / 408 / 425 / 429, ended before its Content-Length)
    Failed,
}

/// An HTTP answer that says "try again later" rather than "there is nothing here".
pub fn transient_http(code: u16) -> bool {
    code >= 500 || matches!(code, 408 | 425 | 429)
}

/// A non-200 answer to the .sig request.
pub fn sig_http_outcome(code: u16) -> SigFetch {
    if transient_http(code) { SigFetch::Failed } else { SigFetch::None }
}

/// A 200 answer whose body was read (at most listed + 1 bytes). `content_length`: the header, when sent.
pub fn sig_body_outcome(body: &[u8], listed: usize, content_length: Option<u64>) -> SigFetch {
    if body.len() < listed && content_length.is_some_and(|n| n > 0) {
        return SigFetch::Failed; // the connection ended before its Content-Length
    }
    if body.len() != listed {
        return SigFetch::None;
    }
    match std::str::from_utf8(body) {
        Ok(s) if s.is_ascii() => SigFetch::Ok(s.to_string()),
        _ => SigFetch::None,
    }
}

/// The check's answer once the signature (if needed) is in. The mapping the schedule depends on: a fetch that did
/// not finish is Error (an hour's back-off, no warning); a missing or bad signature is Unsigned (24 h, one warning).
pub fn conclude(policy: &Policy, mut info: UpdateInfo, sig: SigFetch) -> (Status, Option<UpdateInfo>) {
    match sig {
        SigFetch::Failed => (Status::Error, None),
        SigFetch::None => (Status::Unsigned, Some(info)),
        SigFetch::Ok(text) => {
            info.signature = text;
            if policy.signature_ok(&info) {
                (Status::Newer, Some(info))
            } else {
                info.signature.clear();
                (Status::Unsigned, Some(info))
            }
        }
    }
}

/// The whole check after the API body arrived: `fetch_sig(url, size)` fetches the signature when one is needed.
pub fn evaluate(
    policy: &Policy,
    body: &[u8],
    current: &str,
    fetch_sig: impl FnOnce(&str, usize) -> SigFetch,
) -> (Status, Option<UpdateInfo>) {
    let Some(cur) = parse_version(current) else { return (Status::Error, None) };
    match read_listing(policy, body, &cur) {
        Err(_) => (Status::Error, None),
        Ok(Listing::Current) => (Status::Current, None),
        Ok(Listing::Newer(info, SigListing::NotNeeded)) => (Status::Newer, Some(info)),
        Ok(Listing::Newer(info, SigListing::Missing)) => (Status::Unsigned, Some(info)),
        Ok(Listing::Newer(info, SigListing::Fetch { url, size })) => {
            let sig = fetch_sig(&url, size);
            conclude(policy, info, sig)
        }
    }
}

// ------------------------------------------------------------------------------------------------ download checks

/// The checks `download()` makes on an UpdateInfo before any request, on the very values the download and the
/// installer start will use. Ok: (the expected sha256, lower-case).
pub fn download_precheck(policy: &Policy, info: &UpdateInfo, hosts: &[impl AsRef<str>]) -> Result<String, String> {
    if !safe_name(&info.asset_name) {
        return Err(format!("refusing unsafe asset name: {:?}", info.asset_name));
    }
    if !(1..=MAX_INSTALLER_BYTES).contains(&info.size) {
        return Err(format!("bad expected size: {}", info.size));
    }
    if info.sha256.is_empty() {
        return Err("refusing download without a published sha256".into());
    }
    let want = info.sha256.to_ascii_lowercase();
    if !update_sig::sha_ok(&want) {
        return Err("malformed sha256".into());
    }
    if policy.signed() && !policy.signature_ok(&UpdateInfo { sha256: want.clone(), ..info.clone() }) {
        return Err("refusing an update without a valid signature".into());
    }
    if expected_asset_url(policy, &info.tag, &info.asset_name).as_deref() != Some(info.asset_url.as_str()) {
        return Err(format!("refusing unexpected download URL: {:?}", info.asset_url));
    }
    if !url_ok(&info.asset_url, hosts, policy.allow_local_http) {
        return Err(format!("refusing download URL: {}", info.asset_url));
    }
    Ok(want)
}

// ------------------------------------------------------------------------------------------------ installer argv

/// `/DIR=` and `/LOG=` values: absolute, no quote, no control character; normalised. A trailing separator after a
/// space is refused (Inno would read `"C:\a b\"` as an escaped quote).
pub fn check_cmd_path(label: &str, v: &str) -> Result<String, String> {
    if v.is_empty() || !ntpath::isabs(v) || v.contains('"') || v.chars().any(|c| (c as u32) < 32) {
        return Err(format!("refusing {label}: {v:?}"));
    }
    let n = ntpath::normpath(v);
    if (n.ends_with('\\') || n.ends_with('/')) && n.contains(' ') {
        return Err(format!("refusing {label}: {v:?}"));
    }
    Ok(n)
}

/// `[exe, /SILENT, /SUPPRESSMSGBOXES, /NORESTART, /RELAUNCH=1, (/WAITPID=n), (/DIR=..), (/LOG=..)]`: a list, never a
/// command line.
pub fn installer_argv(
    exe: &str,
    wait_pid: Option<u32>,
    install_dir: Option<&str>,
    log_path: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut argv = vec![exe.to_string()];
    argv.extend(INSTALLER_ARGS.iter().map(|s| s.to_string()));
    if let Some(p) = wait_pid {
        if p == 0 {
            return Err("bad wait_pid: 0".into());
        }
        argv.push(format!("/WAITPID={p}"));
    }
    if let Some(d) = install_dir {
        argv.push(format!("/DIR={}", check_cmd_path("install_dir", d)?));
    }
    if let Some(l) = log_path {
        argv.push(format!("/LOG={}", check_cmd_path("log_path", l)?));
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;

    fn hexv(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn sha256_hex_known_digests() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    fn strs(v: &Value) -> Vec<String> {
        v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
    }

    /// Inputs where the Rust port is stricter than Python on purpose (non-ASCII digits / whitespace).
    fn non_ascii(s: &str) -> bool {
        !s.is_ascii()
    }

    #[test]
    fn golden_versions() {
        let g = golden::load("updater");
        for c in g["versions"].as_array().unwrap() {
            let s = c[0].as_str().unwrap();
            let want: Option<Vec<u32>> =
                c[1].as_array().map(|a| a.iter().map(|x| x.as_u64().unwrap() as u32).collect());
            if non_ascii(s) {
                assert_eq!(parse_version(s), None, "{s:?}: ASCII digits only (stricter than Python)");
            } else {
                assert_eq!(parse_version(s), want, "{s:?}");
            }
        }
        for c in g["newer"].as_array().unwrap() {
            assert_eq!(is_newer(c[0].as_str().unwrap(), c[1].as_str().unwrap()), c[2].as_bool().unwrap(), "{c}");
        }
    }

    #[test]
    fn golden_due() {
        let g = golden::load("updater");
        let num = |v: &Value| match v {
            Value::Null => None,
            Value::String(s) => Some(s.parse::<f64>().unwrap()),
            v => v.as_f64(),
        };
        for c in g["due"].as_array().unwrap() {
            let now = num(&c[1]).unwrap();
            assert_eq!(due(num(&c[0]), now, c[2].as_f64().unwrap()), c[3].as_bool().unwrap(), "{c}");
        }
    }

    #[test]
    fn golden_url_ok() {
        let g = golden::load("updater");
        // stricter on purpose: an empty user name ("https://@host") is refused; Python only refused a non-empty one
        for c in g["url_ok"].as_array().unwrap() {
            let (u, local, hosts) = (c[0].as_str().unwrap(), c[1].as_bool().unwrap(), strs(&c[2]));
            assert_eq!(url_ok(u, &hosts, local), c[3].as_bool().unwrap(), "{c}");
        }
        let gh = ["github.com"];
        assert!(!url_ok("https://@github.com/a", &gh, false));
        assert!(!url_ok("https://github.com/a\tb", &gh, false), "Python strips the tab; refused here");
        assert!(!url_ok("https://github.com\\@evil.com/a", &gh, false));
    }

    #[test]
    fn golden_expected_url_and_names() {
        let g = golden::load("updater");
        let p = Policy::app();
        for c in g["expected_url"].as_array().unwrap() {
            let got = expected_asset_url(&p, c[0].as_str().unwrap(), c[1].as_str().unwrap());
            assert_eq!(got.as_deref(), c[2].as_str(), "{c}");
        }
        for c in g["cleanup"].as_array().unwrap() {
            let want = match c[2].as_str().unwrap() {
                "keep" => Cleanup::Keep,
                "remove" => Cleanup::Remove,
                "part" => Cleanup::Part,
                _ => Cleanup::Ignore,
            };
            assert_eq!(cleanup_action(c[0].as_str().unwrap(), c[1].as_str().unwrap()), want, "{c}");
        }
        for c in g["safe_name"].as_array().unwrap() {
            assert_eq!(safe_name(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "{c}");
        }
        for c in g["cmd_path"].as_array().unwrap() {
            let got = check_cmd_path("x", c[0].as_str().unwrap()).ok();
            assert_eq!(got.as_deref(), c[1].as_str(), "{c}");
        }
        for c in g["transient"].as_array().unwrap() {
            assert_eq!(transient_http(c[0].as_u64().unwrap() as u16), c[1].as_bool().unwrap(), "{c}");
        }
    }

    #[test]
    fn golden_check() {
        let g = golden::load("updater");
        let cases = g["check"].as_array().unwrap();
        assert!(cases.len() > 60, "{}", cases.len());
        for c in cases {
            let label = c["label"].as_str().unwrap();
            let body = match c.get("body_hex") {
                Some(h) => hexv(h.as_str().unwrap()),
                None => c["body"].as_str().unwrap().as_bytes().to_vec(),
            };
            let keys: Vec<[u8; 32]> = strs(&c["keys"]).iter().map(|k| hexv(k).try_into().unwrap()).collect();
            let policy = Policy { keys, ..Policy::app() };
            let routes = c["sig_routes"].as_object().unwrap();
            let fetch = |url: &str, size: usize| {
                let Some(r) = routes.get(url) else { return sig_http_outcome(404) };
                if r.get("reset").is_some() {
                    return SigFetch::Failed;
                }
                if let Some(st) = r.get("status") {
                    return sig_http_outcome(st.as_u64().unwrap() as u16);
                }
                let b: Vec<u8> = r["body"].as_str().unwrap().chars().map(|ch| ch as u32 as u8).collect();
                let clen = r.get("clen").map_or(b.len() as u64, |v| v.as_u64().unwrap());
                let read = &b[..b.len().min(size + 1)];
                sig_body_outcome(read, size, Some(clen))
            };
            let (st, info) = evaluate(&policy, &body, c["current"].as_str().unwrap(), fetch);
            assert_eq!(st.as_str(), c["status"].as_str().unwrap(), "{label}");
            match c["info"].as_object() {
                None => assert!(info.is_none(), "{label}"),
                Some(o) => {
                    let i = info.unwrap_or_else(|| panic!("{label}: no info"));
                    let s = |k: &str| o[k].as_str().unwrap().to_string();
                    assert_eq!(
                        (i.version, i.tag, i.asset_name, i.asset_url, i.size, i.sha256, i.page_url, i.signature),
                        (s("version"), s("tag"), s("asset_name"), s("asset_url"), o["size"].as_u64().unwrap(),
                         s("sha256"), s("page_url"), s("signature")),
                        "{label}"
                    );
                }
            }
        }
    }

    // ---------------------------------------------------------------------------------------- checks by name

    #[test]
    fn versions_and_due() {
        assert_eq!(parse_version("v1.10.0"), Some(vec![1, 10, 0]));
        assert!(is_newer("1.10.0", "1.9.0") && !is_newer("1.6", "1.6.0") && !is_newer("1.6.0", "1.6"));
        assert!(is_newer("1.6.0.1", "1.6"));
        assert!(!is_newer("banana", "1.0") && !is_newer("9.0", "banana"));
        let now = 1e9;
        assert!(due(None, now, CHECK_INTERVAL_S));
        assert!(!due(Some(now - 23.0 * 3600.0), now, CHECK_INTERVAL_S));
        assert!(due(Some(now - 24.0 * 3600.0), now, CHECK_INTERVAL_S));
        assert!(due(Some(now + 3600.0), now, CHECK_INTERVAL_S), "clock went backwards");
        assert!(due(Some(f64::NAN), now, CHECK_INTERVAL_S) && due(Some(now), f64::NAN, CHECK_INTERVAL_S));
        assert_eq!((CHECK_INTERVAL_S, RETRY_AFTER_ERROR_S), (86400.0, 3600.0));
    }

    #[test]
    fn deadline_slack() {
        assert_eq!(socket_wait(30.0, 7.0), 7.0 + DEADLINE_SLACK_S);
        assert_eq!(socket_wait(2.0, 7.0), 2.0);
        assert!(socket_wait(30.0, 7.0) > 7.0 && socket_wait(30.0, 7.0) <= 7.2);
    }

    #[test]
    fn url_policy() {
        let gh = ["github.com"];
        assert!(url_ok("https://github.com/a", &gh, false));
        assert!(!url_ok("https://github.com:8443/a", &gh, false), "port");
        assert!(!url_ok("http://github.com/a", &gh, true), "http only for 127.0.0.1");
        assert!(!url_ok("http://127.0.0.1:5/a", &["127.0.0.1"], false), "http only with the test flag");
        assert!(url_ok("http://127.0.0.1:5/a", &["127.0.0.1"], true));
        assert!(!url_ok("https://user:pw@github.com/a", &gh, false), "userinfo");
        assert!(!url_ok("https://github.com.evil.com/a", &gh, false), "host");
        assert!(!url_ok("ftp://github.com/a", &gh, false), "scheme");
    }

    #[test]
    fn redirects_resolved() {
        let cur = "http://127.0.0.1:5/x/y";
        assert_eq!(redirect_target(cur, "/a").as_deref(), Some("http://127.0.0.1:5/a"));
        assert_eq!(redirect_target(cur, "https://evil.com/a").as_deref(), Some("https://evil.com/a"));
        assert_eq!(redirect_target(cur, "//evil.com/a"), None);
        assert_eq!(redirect_target(cur, "a"), None);
    }

    #[test]
    fn sig_outcomes() {
        assert_eq!(sig_http_outcome(404), SigFetch::None);
        assert_eq!(sig_http_outcome(403), SigFetch::None);
        for c in [500, 503, 429, 408, 425] {
            assert_eq!(sig_http_outcome(c), SigFetch::Failed, "{c}");
        }
        assert_eq!(sig_body_outcome(b"abc", 5, Some(5)), SigFetch::Failed, "ended early");
        assert_eq!(sig_body_outcome(b"abc", 5, None), SigFetch::None, "short, no length");
        assert_eq!(sig_body_outcome(b"abcdef", 5, Some(6)), SigFetch::None, "longer than listed");
        assert_eq!(sig_body_outcome(b"ab\xffde", 5, Some(5)), SigFetch::None, "not ASCII");
        assert_eq!(sig_body_outcome(b"abcde", 5, Some(5)), SigFetch::Ok("abcde".into()));
        let p = Policy::app();
        let info = UpdateInfo { version: "9.9.0".into(), ..Default::default() };
        assert_eq!(conclude(&p, info.clone(), SigFetch::Failed), (Status::Error, None));
        assert_eq!(conclude(&p, info.clone(), SigFetch::None).0, Status::Unsigned);
        let (st, i) = conclude(&p, info, SigFetch::Ok("junk".into()));
        assert_eq!((st, i.unwrap().signature), (Status::Unsigned, String::new()));
    }

    #[test]
    fn precheck_refusals() {
        let p = Policy { keys: vec![], download_base: "http://127.0.0.1:5".into(), allow_local_http: true, ..Policy::app() };
        let hosts = ["127.0.0.1"];
        let name = "AgentStart-Setup-9.9.0.exe";
        let ok = UpdateInfo {
            version: "9.9.0".into(),
            tag: "v9.9.0".into(),
            asset_name: name.into(),
            asset_url: format!("http://127.0.0.1:5/{REPO}/releases/download/v9.9.0/{name}"),
            size: 10,
            sha256: "AB".repeat(32),
            ..Default::default()
        };
        assert_eq!(download_precheck(&p, &ok, &hosts), Ok("ab".repeat(32)));
        let bad = |f: &dyn Fn(&mut UpdateInfo)| {
            let mut i = ok.clone();
            f(&mut i);
            download_precheck(&p, &i, &hosts).is_err()
        };
        assert!(bad(&|i| i.asset_name = "../AgentStart-Setup-9.9.0.exe".into()), "name");
        assert!(bad(&|i| i.size = 0), "size 0");
        assert!(bad(&|i| i.size = MAX_INSTALLER_BYTES + 1), "size max");
        assert!(bad(&|i| i.sha256 = String::new()), "no sha");
        assert!(bad(&|i| i.sha256 = "zz".repeat(32)), "bad sha");
        assert!(bad(&|i| i.tag = "v9.9.1".into()), "tag");
        assert!(bad(&|i| i.asset_url.push_str("?x=1")), "url");
        assert!(download_precheck(&p, &ok, &["github.com"]).is_err(), "host");
        let signed = Policy { keys: vec![[1u8; 32]], ..p.clone() };
        let mut key = [0u8; 32];
        key[0] = 1; // identity point: a valid key, so the build counts as signed
        let signed = Policy { keys: vec![key], ..signed };
        assert!(signed.signed());
        assert!(download_precheck(&signed, &ok, &hosts).unwrap_err().contains("signature"));
    }

    #[test]
    fn argv() {
        let a = installer_argv("C:\\u\\AgentStart-Setup-9.exe", Some(77), Some("C:\\A b\\"), Some("C:\\l b\\x.log"))
            .unwrap();
        assert_eq!(a, ["C:\\u\\AgentStart-Setup-9.exe", "/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1",
                       "/WAITPID=77", "/DIR=C:\\A b", "/LOG=C:\\l b\\x.log"]);
        assert!(installer_argv("x", Some(0), None, None).is_err());
        assert!(installer_argv("x", None, Some("Programs\\A"), None).is_err(), "relative");
        assert!(installer_argv("x", None, Some("C:\\a\" /LOG=C:\\x"), None).is_err(), "quote");
        assert!(installer_argv("x", None, None, Some("C:\\a\nb")).is_err(), "newline");
        assert!(installer_argv("x", None, None, Some("")).is_err(), "empty");
    }
}
