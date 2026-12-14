//! The updater's side effects (port of `updater.py`'s network, file and process parts). The rules come from
//! `agent_start_core::updater`; this file only does what they allow:
//!   * HTTPS through ureq + rustls (ring). Redirects are never followed by ureq: every hop's Location is resolved and
//!     checked against the allow-list here before the next request.
//!   * Each request has the per-operation timeout and an overall deadline (60 s for the check, 30 s for the .sig,
//!     `deadline_s` for the installer); a transfer that runs out of time ends with exactly "timed out".
//!   * The installer is written only as `<dest_dir>/<asset>.part`, created exclusively (no other opener shares it),
//!     then its size and SHA-256 are checked, then it is renamed. One download at a time per process.
//!   * [`launch_installer`] holds a handle that denies writes and deletes while it re-hashes the file and starts it
//!     with an argument list (never a command line). Inno Setup's stub reopens the file by path after that; this is
//!     acceptable only because the installer is per-user and dest_dir is in the user's own profile (see
//!     `updater.launch_installer`'s docstring, unchanged).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_start_core::updater::{
    self as core, Cleanup, Policy, SigFetch, Status, UpdateInfo, CHECK_DEADLINE_S, CHUNK, MAX_API_BYTES,
    MAX_REDIRECTS, SIG_DEADLINE_S,
};
use sha2::{Digest, Sha256};

/// An updater refusal or failure; the text is what the window shows after "Update failed".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError(pub String);

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UpdateError {}

fn fail<T>(msg: impl Into<String>) -> Result<T, UpdateError> {
    Err(UpdateError(msg.into()))
}

static DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// True while a download runs in this process (cleanup leaves `.part` files alone then).
pub fn download_running() -> bool {
    DOWNLOADING.load(Ordering::SeqCst)
}

// ------------------------------------------------------------------------------------------------ HTTP

enum GetError {
    /// a redirect to a URL the policy does not allow (the host is named)
    Redirect(String),
    /// an answer other than 200
    Http(u16),
    /// timeout, reset, DNS, TLS, a broken answer...
    Net(String),
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s.max(0.001))
}

fn left(deadline: Instant) -> f64 {
    deadline.saturating_duration_since(Instant::now()).as_secs_f64()
}

fn agent(policy: &Policy, timeout_s: f64, deadline: Instant) -> ureq::Agent {
    let wait = secs(core::socket_wait(timeout_s, left(deadline)));
    // ring: much smaller than aws-lc. Its provider is marked deprecated only for lacking post-quantum key exchange,
    // which a release check does not need.
    #[allow(deprecated)]
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    let mut cfg = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(tls)
        .timeout_connect(Some(wait))
        .timeout_recv_response(Some(wait))
        .timeout_per_read(Some(secs(timeout_s)))
        .timeout_global(Some(secs(left(deadline) + core::DEADLINE_SLACK_S)));
    if policy.allow_local_http {
        cfg = cfg.proxy(None); // tests talk to 127.0.0.1 only, never through a proxy from the environment
    }
    cfg.build().new_agent()
}

/// GET `url`, following redirects by hand: every URL (the first and each hop) must pass the policy's allow-list.
fn get(
    policy: &Policy,
    url: &str,
    hosts: &[String],
    headers: &[(&str, &str)],
    timeout_s: f64,
    deadline: Instant,
) -> Result<ureq::http::Response<ureq::Body>, GetError> {
    let mut url = url.to_string();
    for _hop in 0..=MAX_REDIRECTS {
        if !core::url_ok(&url, hosts, policy.allow_local_http) {
            let host = core::split_url(&url).map(|u| u.host).unwrap_or_default();
            return Err(GetError::Redirect(host));
        }
        let mut req = agent(policy, timeout_s, deadline).get(&url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.call().map_err(|e| GetError::Net(e.to_string()))?;
        let code = resp.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("");
            match core::redirect_target(&url, loc) {
                Some(next) => {
                    url = next;
                    continue;
                }
                None => return Err(GetError::Redirect(String::new())),
            }
        }
        if code != 200 {
            return Err(GetError::Http(code));
        }
        return Ok(resp);
    }
    Err(GetError::Net("too many redirects".into()))
}

fn content_length(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers().get("content-length")?.to_str().ok()?.trim().parse().ok()
}

/// Read at most `max` bytes (stops at max + 1 so "too long" can be told).
fn read_capped(resp: &mut ureq::http::Response<ureq::Body>, max: usize, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut r = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    while buf.len() <= max {
        if left(deadline) <= 0.0 {
            return Err("timed out".into());
        }
        let want = (max + 1 - buf.len()).min(CHUNK);
        match r.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(buf)
}

// ------------------------------------------------------------------------------------------------ check

/// One GitHub check (`updater.check`): Newer (with the info, and its verified signature when the build carries
/// release keys), Unsigned (a newer release without a usable valid signature: never installed from here), Current,
/// or Error (network, HTTP, JSON trouble, an odd listing, a signature fetch that did not finish). Never panics on
/// network input.
pub fn check(policy: &Policy, current: &str, timeout_s: f64) -> (Status, Option<UpdateInfo>) {
    check_with(policy, current, timeout_s, CHECK_DEADLINE_S, SIG_DEADLINE_S)
}

/// [`check`] with its two overall deadlines given (tests shorten them).
pub(crate) fn check_with(
    policy: &Policy,
    current: &str,
    timeout_s: f64,
    check_deadline_s: f64,
    sig_deadline_s: f64,
) -> (Status, Option<UpdateInfo>) {
    if core::parse_version(current).is_none() {
        return (Status::Error, None);
    }
    let deadline = Instant::now() + secs(check_deadline_s);
    let ua = format!("AgentStart/{current}");
    let headers = [
        ("User-Agent", ua.as_str()),
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let Ok(mut resp) = get(policy, &policy.api_url, &policy.api_hosts(), &headers, timeout_s, deadline) else {
        return (Status::Error, None);
    };
    let body = match read_capped(&mut resp, MAX_API_BYTES, deadline) {
        Ok(b) if b.len() <= MAX_API_BYTES => b,
        _ => return (Status::Error, None),
    };
    drop(resp);
    core::evaluate(policy, &body, current, |url, size| fetch_signature(policy, url, size, &ua, timeout_s, sig_deadline_s))
}

/// The release's .sig, with its own deadline (SIG_DEADLINE_S from now, not what the API answer left over).
fn fetch_signature(policy: &Policy, url: &str, size: usize, ua: &str, timeout_s: f64, sig_deadline_s: f64) -> SigFetch {
    let deadline = Instant::now() + secs(sig_deadline_s);
    let headers = [("User-Agent", ua), ("Accept", "application/octet-stream")];
    let mut resp = match get(policy, url, &policy.download_hosts(), &headers, timeout_s.min(sig_deadline_s), deadline)
    {
        Ok(r) => r,
        Err(GetError::Redirect(_)) => return SigFetch::None,
        Err(GetError::Http(code)) => return core::sig_http_outcome(code),
        Err(GetError::Net(_)) => return SigFetch::Failed,
    };
    let clen = content_length(&resp);
    match read_capped(&mut resp, size, deadline) {
        Ok(body) => core::sig_body_outcome(&body, size, clen),
        Err(_) => SigFetch::Failed, // timed out, reset, ended before its Content-Length
    }
}

// ------------------------------------------------------------------------------------------------ download

/// `%LOCALAPPDATA%\AgentStart\updates` (created): a folder in the user's own profile.
pub fn default_download_dir() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("AppData").join("Local")))
        .ok_or_else(|| std::io::Error::other("no LOCALAPPDATA"))?;
    download_dir_in(&base)
}

/// `<base>\AgentStart\updates`, created.
pub fn download_dir_in(base: &Path) -> std::io::Result<PathBuf> {
    let d = base.join("AgentStart").join("updates");
    fs::create_dir_all(&d)?;
    Ok(d)
}

/// `\\?\C:\x` -> `C:\x` (what Python's realpath gives; the installer gets this form).
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        Some(rest) => PathBuf::from(format!(r"\\{}", &rest[4..])),
        None => p.to_path_buf(),
    }
}

/// Released when the download ends, however it ends.
struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        DOWNLOADING.store(false, Ordering::SeqCst);
    }
}

/// What [`download`] needs besides the info and the folder.
pub struct DownloadOpts<'a> {
    pub current: &'a str,
    pub timeout_s: f64,
    pub deadline_s: f64,
    /// None: the default GitHub hosts
    pub allowed_hosts: Option<Vec<String>>,
    pub stop: Option<&'a AtomicBool>,
}

impl Default for DownloadOpts<'_> {
    fn default() -> Self {
        DownloadOpts { current: "unknown", timeout_s: 30.0, deadline_s: 900.0, allowed_hosts: None, stop: None }
    }
}

/// Stream info.asset_url to `<dest_dir>/<asset>.part`, verify size and sha256 (both required), rename to
/// `<dest_dir>/<asset>` and return that path. Errors: "cancelled" (exactly) for `stop`, "timed out" (exactly) when the
/// deadline passes, "another download is running" while one runs in this process.
pub fn download(
    policy: &Policy,
    info: &UpdateInfo,
    dest_dir: &Path,
    progress: &mut dyn FnMut(u64, u64),
    opts: &DownloadOpts,
) -> Result<PathBuf, UpdateError> {
    if DOWNLOADING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return fail("another download is running");
    }
    let _busy = Busy;
    let deadline = Instant::now() + secs(opts.deadline_s);
    let hosts: Vec<String> = opts
        .allowed_hosts
        .clone()
        .unwrap_or_else(|| core::DEFAULT_ALLOWED_HOSTS.iter().map(|s| s.to_string()).collect())
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let want_sha = core::download_precheck(policy, info, &hosts).map_err(UpdateError)?;
    let cancelled = || opts.stop.is_some_and(|s| s.load(Ordering::SeqCst));
    if cancelled() {
        return fail("cancelled");
    }
    fs::create_dir_all(dest_dir).map_err(|e| UpdateError(format!("download failed: {e}")))?;
    let dest_real = plain(&fs::canonicalize(dest_dir).map_err(|e| UpdateError(format!("download failed: {e}")))?);
    let final_path = dest_real.join(&info.asset_name);
    let part = dest_real.join(format!("{}.part", info.asset_name));
    if final_path.parent() != Some(dest_real.as_path()) {
        return fail("refusing to write outside dest_dir");
    }
    let _ = fs::remove_file(&part); // a stale .part of ours; one held open elsewhere stays (and the create fails)
    let file = open_part(&part)?;
    let result = (|| {
        let mut file = file;
        let (done, digest) = stream(policy, info, &hosts, opts, deadline, &mut file, progress)?;
        file.sync_all().map_err(|e| UpdateError(format!("download failed: {e}")))?;
        drop(file);
        if done != info.size {
            return fail(format!("size mismatch: got {done}, expected {}", info.size));
        }
        if digest != want_sha {
            return fail("sha256 mismatch");
        }
        fs::rename(&part, &final_path).map_err(|e| UpdateError(format!("could not finalise download: {e}")))?;
        Ok(final_path.clone())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part); // ours: created exclusively above
    }
    result
}

/// Create the `.part` exclusively: it must not exist, and nobody else may open it while we write.
fn open_part(part: &Path) -> Result<File, UpdateError> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(part).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            UpdateError("download file is in use (another download is running?)".into())
        } else {
            UpdateError(format!("download failed: {e}"))
        }
    })
}

fn stream(
    policy: &Policy,
    info: &UpdateInfo,
    hosts: &[String],
    opts: &DownloadOpts,
    deadline: Instant,
    f: &mut File,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(u64, String), UpdateError> {
    let timed_out = || left(deadline) <= 0.0;
    let cancelled = || opts.stop.is_some_and(|s| s.load(Ordering::SeqCst));
    let ua = format!("AgentStart/{}", opts.current);
    let headers = [("User-Agent", ua.as_str()), ("Accept", "application/octet-stream")];
    let mut resp = match get(policy, &info.asset_url, hosts, &headers, opts.timeout_s, deadline) {
        Ok(r) => r,
        Err(GetError::Redirect(h)) => return fail(format!("redirect to disallowed URL refused: {h}")),
        Err(GetError::Http(c)) => return fail(format!("download failed: HTTP {c}")),
        Err(GetError::Net(_)) if timed_out() => return fail("timed out"),
        Err(GetError::Net(e)) => return fail(format!("download failed: {e}")),
    };
    if let Some(cl) = content_length(&resp)
        && cl != info.size
    {
        return fail(format!("size mismatch: server reports {cl}, expected {}", info.size));
    }
    let mut r = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut h = Sha256::new();
    let mut done: u64 = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancelled() {
            return fail("cancelled");
        }
        if timed_out() {
            return fail("timed out");
        }
        let n = match r.read(&mut buf) {
            Ok(n) => n,
            Err(_) if timed_out() => return fail("timed out"),
            Err(e) => return fail(format!("download failed: {e}")),
        };
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > info.size {
            return fail(format!("size mismatch: more than {} bytes", info.size));
        }
        f.write_all(&buf[..n]).map_err(|e| UpdateError(format!("download failed: {e}")))?;
        h.update(&buf[..n]);
        progress(done, info.size);
    }
    if cancelled() {
        return fail("cancelled");
    }
    if timed_out() {
        return fail("timed out");
    }
    Ok((done, h.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

// ------------------------------------------------------------------------------------------------ cleanup

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

fn is_reparse(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = (m, FILE_ATTRIBUTE_REPARSE_POINT);
        false
    }
}

/// Delete `AgentStart-Setup-<v>.exe` with v <= current and our `.part` files directly inside `dest_dir` (no recursion,
/// links / reparse points skipped, `.part` left alone while a download runs). Returns how many were removed. Never
/// fails.
pub fn cleanup_old(dest_dir: &Path, current: &str) -> usize {
    let Ok(meta) = fs::symlink_metadata(dest_dir) else { return 0 };
    if !meta.is_dir() || is_reparse(&meta) {
        return 0;
    }
    let busy = download_running();
    let Ok(entries) = fs::read_dir(dest_dir) else { return 0 };
    let mut removed = 0;
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(String::from) else { continue };
        match core::cleanup_action(&name, current) {
            Cleanup::Remove => {}
            Cleanup::Part if !busy => {}
            _ => continue,
        }
        let p = dest_dir.join(&name);
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if !m.is_file() || m.file_type().is_symlink() || is_reparse(&m) {
            continue;
        }
        if fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

// ------------------------------------------------------------------------------------------------ launch

/// Starts the installer from an argument list. The real one is [`spawn_detached`]; tests pass a recorder.
pub type Spawner<'a> = &'a dyn Fn(&[String]) -> std::io::Result<()>;

/// The real spawner: argv only (no shell, no command-line string), detached, in its own process group.
pub fn spawn_detached(argv: &[String]) -> std::io::Result<()> {
    let mut c = std::process::Command::new(&argv[0]);
    c.args(&argv[1..]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    c.spawn().map(|_| ())
}

/// What [`launch_installer`] passes on besides the file.
#[derive(Default)]
pub struct LaunchOpts<'a> {
    pub install_dir: Option<&'a str>,
    pub log_path: Option<&'a str>,
    pub wait_pid: Option<u32>,
}

/// Start the downloaded installer (`updater.launch_installer`). Refuses anything that is not
/// `<dest_dir>/AgentStart-Setup-<ver>.exe`, opens it denying writes and deletes, re-hashes it through that handle
/// against `sha256` (required) and starts it while the handle is still held.
pub fn launch_installer(
    path: &Path,
    sha256: &str,
    dest_dir: &Path,
    opts: &LaunchOpts,
    spawn: Spawner,
) -> Result<(), UpdateError> {
    let want = sha256.to_ascii_lowercase();
    if !agent_start_core::update_sig::sha_ok(&want) {
        return fail("launch_installer needs the expected sha256");
    }
    if opts.wait_pid == Some(0) {
        return fail("bad wait_pid: 0");
    }
    let d = fs::canonicalize(dest_dir).map_err(|e| UpdateError(format!("bad installer path: {e}")))?;
    let Ok(p) = fs::canonicalize(path) else { return fail(format!("installer not found: {}", path.display())) };
    if p.parent() != Some(d.as_path()) {
        return fail(format!("refusing installer outside {}: {}", plain(&d).display(), path.display()));
    }
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !core::safe_name(name) {
        return fail(format!("refusing unexpected installer name: {name}"));
    }
    if !p.is_file() {
        return fail(format!("installer not found: {}", plain(&p).display()));
    }
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        o.share_mode(FILE_SHARE_READ); // others may read (the installer reads itself), nobody writes or deletes
    }
    let mut f = o.open(&p).map_err(|e| UpdateError(format!("could not open installer exclusively ({e})")))?;
    if !same_path(&final_path(&f)?, &p) {
        return fail("installer path changed while opening it");
    }
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| UpdateError(format!("could not verify installer: {e}")))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return fail("installer sha256 mismatch; refusing to run it");
    }
    let exe = plain(&p).to_string_lossy().into_owned();
    let argv = core::installer_argv(&exe, opts.wait_pid, opts.install_dir, opts.log_path).map_err(UpdateError)?;
    let r = spawn(&argv).map_err(|e| UpdateError(format!("could not start installer: {e}")));
    drop(f); // held until the installer process exists
    r
}

fn same_path(a: &Path, b: &Path) -> bool {
    plain(a).to_string_lossy().to_lowercase() == plain(b).to_string_lossy().to_lowercase()
}

#[cfg(windows)]
fn final_path(f: &File) -> Result<PathBuf, UpdateError> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};
    let mut buf = vec![0u16; 1024];
    // SAFETY: the handle belongs to `f`, which outlives this call; buf is a writable buffer of the given length.
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return fail("could not resolve the installer path");
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
}

#[cfg(not(windows))]
fn final_path(_f: &File) -> Result<PathBuf, UpdateError> {
    fail("could not resolve the installer path")
}

#[cfg(test)]
mod tests;
