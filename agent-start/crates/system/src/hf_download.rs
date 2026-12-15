//! The network and disk half of `hf_download.py` (the pure rules are `agent_start_core::hf_download`): list a
//! public repo's .gguf files, download one into the models folder with its SHA-256 verified, resume a kept part,
//! and discard this app's own part.
//!
//! Call [`list_files`], [`download`] and [`discard_part`] from a worker thread (they block). Files are written only
//! inside the models folder (an existing folder on a local fixed drive, reached through no link to elsewhere) as
//! `<name>.part` plus a small `<name>.part.json` note, hashed while streaming, and renamed to `<name>` only after
//! size and sha256 match the listing; an existing `<name>` is never replaced. One download at a time per process.
//!
//! Ownership (AGENTS.md rule 5): browsers also name unfinished downloads NAME.part, so a `<name>.part` is this
//! app's only when its note carries the app mark AND the identity (file index, volume, creation time) recorded right
//! after the app created it, and the file there now has that identity. Only such a part is resumed, emptied or
//! deleted; anything else by that name is left alone and the download refused ('exists').
//!
//! While a file is held open here it is shared for reading and writing only: nobody can delete or rename it
//! meanwhile, so the part that was proven is the part written to.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use agent_start_core::hf_download::{
    self as core, CANCEL_POLL_S, HASH_CHUNK, HfError, HfFile, Hub, Identity, KEPT, Kind, LIST_DEADLINE_S,
    MAX_API_BYTES, MAX_HOPS, MAX_SIDECAR_BYTES, NET_CHUNK, PROGRESS_INTERVAL_S, REDIRECT_CODES, RepoListing,
    SIDECAR_TMP_SUFFIX, SPACE_MARGIN_BYTES,
};
use agent_start_core::ntpath;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const MAX_LINK_DEPTH: u32 = 8;
/// read | write, no delete: a file held here cannot be deleted or renamed by anyone meanwhile
const SHARE_RW: u32 = 1 | 2;

// ------------------------------------------------------------------------------------------- one at a time

static DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// Held while a download (or a discard) runs; released on drop.
struct Lock;

impl Lock {
    fn take() -> Result<Lock, HfError> {
        DOWNLOADING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).map(|_| Lock)
            .map_err(|_| HfError::new(Kind::Busy))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        DOWNLOADING.store(false, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------------------------------- local drives

#[cfg(windows)]
fn drive_is_fixed(letter: char) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
    // SAFETY: root is a NUL-terminated wide string that outlives the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == 3 } // DRIVE_FIXED
}

/// launcher_bat's "local fixed drive" rule, asked of the real PC. Only drive_is_fixed is consulted by that rule.
struct Drives;

impl agent_start_core::launcher_bat::BatFs for Drives {
    fn abspath(&self, path: &str) -> String {
        ntpath::normpath(path)
    }
    fn isfile(&self, _: &str) -> bool {
        false
    }
    fn drive_is_fixed(&self, letter: char) -> bool {
        drive_is_fixed(letter)
    }
    fn env_var(&self, _: &str) -> Option<String> {
        None
    }
    fn which(&self, _: &str) -> Option<String> {
        None
    }
    fn stat(&self, _: &str) -> Option<agent_start_core::launcher_bat::FileStat> {
        None
    }
    fn read_file(&self, _: &str, _: usize) -> Option<Vec<u8>> {
        None
    }
}

pub fn is_local_fixed_path(path: &str) -> bool {
    agent_start_core::launcher_bat::is_local_fixed_path(path, &Drives)
}

/// True when path, and every folder on the way to it, stays on a local fixed drive. Walking from the drive root,
/// each part is lstat'ed (a link is not followed by that); a link is read as text and its target checked the same
/// way, at most MAX_LINK_DEPTH links deep, before anything walks through it. A part that does not exist ends the
/// walk. Never fails.
pub fn path_stays_local(path: &str) -> bool {
    stays_local(path, 0)
}

fn stays_local(path: &str, depth: u32) -> bool {
    if depth > MAX_LINK_DEPTH || path.is_empty() || !ntpath::isabs(path) {
        return false;
    }
    let p = ntpath::normpath(path);
    if !is_local_fixed_path(&p) {
        return false;
    }
    let (drive, rest) = ntpath::splitdrive(&p);
    let mut cur = format!("{drive}\\");
    for seg in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
        cur = ntpath::join(&cur, seg);
        let m = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        };
        if m.file_type().is_symlink() {
            // a symlink or a junction: its target, as text, must stay local too
            let Ok(t) = fs::read_link(&cur) else { return false };
            let mut t = t.to_string_lossy().into_owned();
            if let Some(r) = t.strip_prefix(r"\\?\")
                && r.as_bytes().get(1) == Some(&b':')
                && r.as_bytes()[0].is_ascii_alphabetic()
            {
                t = r.to_string();
            }
            if !ntpath::isabs(&t) {
                t = ntpath::join(&ntpath::dirname(&cur), &t);
            }
            if !stays_local(&ntpath::normpath(&t), depth + 1) {
                return false;
            }
        }
    }
    true
}

/// (dest_real, final, part, sidecar): all directly inside the models folder after realpath.
fn targets(dest_dir: &str, f: &HfFile) -> Result<(String, String, String, String), HfError> {
    let local = "Models can only be saved to a folder on a local drive of this PC.";
    if dest_dir.is_empty() || !is_local_fixed_path(dest_dir) {
        return Err(HfError::msg(Kind::Refused, local));
    }
    if !path_stays_local(dest_dir) {
        return Err(HfError::msg(Kind::Refused, format!(
            "{} (the folder is reached through a link to another place).", local.trim_end_matches('.'))));
    }
    let dest_real = crate::model_files::realpath(dest_dir)
        .ok_or_else(|| HfError::msg(Kind::Disk, "The models folder could not be found."))?;
    if !is_local_fixed_path(&dest_real) {
        return Err(HfError::msg(Kind::Refused, local));
    }
    if !fs::metadata(&dest_real).is_ok_and(|m| m.is_dir()) {
        return Err(HfError::msg(Kind::Disk, "The models folder does not exist."));
    }
    let fin = ntpath::join(&dest_real, &f.name);
    let part = format!("{fin}.part");
    let side = format!("{part}.json");
    let want = ntpath::normcase(&dest_real);
    for p in [&fin, &part, &side] {
        let inside = path_stays_local(p)
            && crate::model_files::realpath(p).is_some_and(|r| ntpath::normcase(&ntpath::dirname(&r)) == want);
        if !inside {
            return Err(HfError::msg(Kind::Refused, "Refusing to write outside the models folder."));
        }
    }
    Ok((dest_real, fin, part, side))
}

fn exists(p: &str) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn base(p: &str) -> String {
    ntpath::basename(p)
}

/// Size of a regular file at p, None when absent; Disk when something else is in the way.
fn plain_size(p: &str) -> Result<Option<u64>, HfError> {
    let m = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(HfError::msg(Kind::Disk, format!("Could not read {} in the models folder.", base(p)))),
    };
    use std::os::windows::fs::MetadataExt;
    let ft = m.file_type();
    if ft.is_symlink() || !ft.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(HfError::msg(Kind::Disk,
            format!("{} in the models folder is not a plain file; remove it first.", base(p))));
    }
    Ok(Some(m.len()))
}

/// Remove p when it is a plain file (this app's own part or note); errors are only logged.
fn unlink(p: &str) {
    if matches!(plain_size(p), Ok(Some(_))) && let Err(e) = fs::remove_file(p) {
        eprintln!("hf: could not remove {}: {e}", base(p));
    }
}

// ------------------------------------------------------------------------------------------- identity, notes

/// The identity and the hard-link count of an open file.
#[cfg(windows)]
fn identity_and_links(f: &File) -> Option<(Identity, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle belongs to `f`, which outlives the call; `info` is a writable struct.
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
    let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let ft = (u64::from(info.ftCreationTime.dwHighDateTime) << 32) | u64::from(info.ftCreationTime.dwLowDateTime);
    let birth = (i128::from(ft) - 116_444_736_000_000_000) * 100;
    let id = Identity { ino, dev: u64::from(info.dwVolumeSerialNumber), birth_ns: i64::try_from(birth).ok() };
    Some((id, info.nNumberOfLinks))
}

/// The file's identity as Python 3.12+ records it (os.stat on Windows reads FILE_ID_INFO: the 128-bit file id and
/// the 64-bit volume serial; hf_download._identity), so a .part the Python app left can be proven exactly as Python
/// proves it. None when the drive does not answer, or when the id needs more than 64 bits (such a note proves
/// nothing here: stricter).
fn python_identity(f: &File, classic: Identity) -> Option<Identity> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};
    let mut info = FILE_ID_INFO::default();
    let size = std::mem::size_of::<FILE_ID_INFO>() as u32;
    // SAFETY: the handle belongs to `f`, which outlives the call; `info` is a writable FILE_ID_INFO of `size` bytes.
    unsafe { GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileIdInfo, &mut info as *mut _ as *mut _, size) }
        .ok()?;
    let id = u128::from_le_bytes(info.FileId.Identifier);
    let ino = u64::try_from(id).ok().filter(|&i| i != 0)?;
    Some(Identity { ino, dev: info.VolumeSerialNumber, birth_ns: classic.birth_ns })
}

/// Every form this file's identity is recorded in: Python's (written by this app too, so either app can resume the
/// other's part) first, then the classic one this app wrote before. A note proves the file when it names one of them.
fn identities_and_links(f: &File) -> Option<(Vec<Identity>, u32)> {
    let (classic, links) = identity_and_links(f)?;
    let mut out: Vec<Identity> = python_identity(f, classic).into_iter().collect();
    if !out.contains(&classic) {
        out.push(classic);
    }
    Some((out, links))
}

/// The identity this app records for a part it just created (Python's form when the drive gives it).
fn identity_of(f: &File) -> Option<Identity> {
    identities_and_links(f).and_then(|(ids, _)| ids.first().copied())
}

/// The identities of `<name>.part` when it is a plain file with a usable index; empty otherwise.
fn part_identities(part: &str) -> Vec<Identity> {
    if !matches!(plain_size(part), Ok(Some(_))) {
        return Vec::new();
    }
    // attributes only, a link not followed, every sharing mode (this does not hold the file for anyone)
    let Ok(f) = OpenOptions::new().access_mode(0).share_mode(7).custom_flags(0x0020_0000 | 0x0200_0000).open(part)
    else {
        return Vec::new();
    };
    identities_and_links(&f).map(|(ids, _)| ids.into_iter().filter(|i| i.ino != 0).collect()).unwrap_or_default()
}

/// The note `<name>.part.json` when it is a small plain file of this app's (the app mark).
fn read_sidecar(side: &str) -> Option<Map<String, Value>> {
    let n = plain_size(side).ok()??;
    if n > MAX_SIDECAR_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    File::open(side).ok()?.take(MAX_SIDECAR_BYTES + 1).read_to_end(&mut buf).ok()?;
    core::parse_sidecar(&buf)
}

/// Is `<name>.part` the very file this app created (the note's recorded identity is the file's now)?
fn proven(part: &str, note: Option<&Map<String, Value>>) -> bool {
    match core::proven_identity(note) {
        Some(want) => part_identities(part).contains(&want),
        None => false,
    }
}

/// MoveFileExW without REPLACE_EXISTING: never replaces a file (AlreadyExists when one is there).
fn rename_no_replace(from: &str, to: &str) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    use windows::core::PCWSTR;
    let a: Vec<u16> = from.encode_utf16().chain([0]).collect();
    let b: Vec<u16> = to.encode_utf16().chain([0]).collect();
    // SAFETY: both are NUL-terminated wide strings that outlive the call.
    unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVEFILE_WRITE_THROUGH) }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write the note so that a crash never leaves a half-written one: a temp file next to it (created new: never anyone
/// else's file), flushed to disk, then renamed onto the note's name. exclusive: the note must not exist yet (never
/// replaced: AlreadyExists); otherwise it is replaced. The temp file is removed when anything fails.
fn write_sidecar(side: &str, text: &str, exclusive: bool) -> io::Result<()> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let tag = format!("{:08x}", nanos ^ (TMP_SEQ.fetch_add(1, Ordering::SeqCst) as u32).rotate_left(16));
    let tmp = format!("{side}.{}-{tag}{SIDECAR_TMP_SUFFIX}", std::process::id());
    let mut f = OpenOptions::new().write(true).create_new(true).share_mode(SHARE_RW).open(&tmp)?;
    let r = (|| {
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        if exclusive { rename_no_replace(&tmp, side) } else { fs::rename(&tmp, side) }
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp); // our own temp file, made new above
    }
    r
}

/// Delete this app's `<name>.part` (only when its note proves it) and then the note. A part that is not proven keeps
/// its note too, so it stays "not ours" and is never touched later.
fn discard_ours(part: &str, side: &str) {
    let Some(note) = read_sidecar(side) else { return };
    if exists(part) {
        if !proven(part, Some(&note)) {
            return;
        }
        unlink(part);
        if exists(part) {
            return;
        }
    }
    unlink(side);
}

/// Make room for a fresh `<name>.part`: an old part of this app's (proven by its note) is deleted, and a note of
/// this app's without a part; anything else by that name is left alone and the download refused.
fn clear_stale(part: &str, side: &str) -> Result<(), HfError> {
    let (part_there, side_there) = (exists(part), exists(side));
    if !part_there && !side_there {
        return Ok(());
    }
    let note = read_sidecar(side);
    if part_there && !proven(part, note.as_ref()) {
        return Err(core::not_ours(&base(part)));
    }
    if !part_there && note.is_none() {
        return Err(core::not_ours(&base(side)));
    }
    discard_ours(part, side);
    if exists(part) || exists(side) {
        return Err(HfError::msg(Kind::Disk, "An old partial download could not be deleted."));
    }
    Ok(())
}

/// Bytes of a kept `<name>.part` that may be resumed: its note names this file and commit and proves the part.
fn resumable(part: &str, side: &str, listing: &RepoListing, f: &HfFile) -> u64 {
    let Ok(Some(n)) = plain_size(part) else { return 0 };
    let note = read_sidecar(side);
    if n == 0 || n > f.size || !core::sidecar_matches(note.as_ref(), listing, f) || !proven(part, note.as_ref()) {
        return 0;
    }
    n
}

// ------------------------------------------------------------------------------------------- free space

pub fn free_space(dest_dir: &str) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let w: Vec<u16> = dest_dir.encode_utf16().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: w is NUL-terminated and outlives the call; free is a writable u64.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Disk unless the drive has room for nbytes plus SPACE_MARGIN_BYTES.
fn need_space(dest: &str, nbytes: u64) -> Result<(), HfError> {
    let free = free_space(dest);
    if free.is_some_and(|f| f >= nbytes.saturating_add(SPACE_MARGIN_BYTES)) {
        return Ok(());
    }
    let Some(free) = free else {
        return Err(HfError::msg(Kind::Disk, "Could not check the free space on the models drive."));
    };
    Err(HfError::msg(Kind::Disk, format!(
        "Not enough free space for this model. It needs {} free (including a 1 GB margin), the drive has {}.",
        core::gib(Some(nbytes + SPACE_MARGIN_BYTES)), core::gib(Some(free)))))
}

fn disk_error(what: &str, e: &io::Error) -> HfError {
    if matches!(e.raw_os_error(), Some(39 | 112)) {
        return HfError::msg(Kind::Disk, format!("The drive is full.{KEPT}"));
    }
    HfError::msg(Kind::Disk, format!("Could not {what} in the models folder ({e})."))
}

// ------------------------------------------------------------------------------------------- HTTP

type Resp = ureq::http::Response<ureq::Body>;

struct Deadline {
    end: Instant,
    message: String,
}

impl Deadline {
    fn new(secs: f64, message: &str) -> Self {
        Deadline { end: Instant::now() + Duration::from_secs_f64(secs.max(0.0)), message: message.into() }
    }
    /// Seconds left, or the timeout error.
    fn left(&self) -> Result<f64, HfError> {
        let r = self.end.saturating_duration_since(Instant::now()).as_secs_f64();
        if r <= 0.0 { Err(HfError::msg(Kind::Timeout, self.message.clone())) } else { Ok(r) }
    }
}

fn agent(hub: &Hub, timeout_s: f64, left: f64) -> ureq::Agent {
    let wait = Duration::from_secs_f64(timeout_s.min(left).max(0.05));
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
        .timeout_per_read(Some(Duration::from_secs_f64(timeout_s.max(0.05))))
        .timeout_global(Some(Duration::from_secs_f64(left + 1.0)));
    if hub.allow_local_http {
        cfg = cfg.proxy(None); // tests talk to 127.0.0.1 only, never through a proxy from the environment
    }
    cfg.build().new_agent()
}

fn header(h: &ureq::http::HeaderMap, k: &str) -> Option<String> {
    h.get(k).and_then(|v| v.to_str().ok()).map(str::to_string)
}

enum WalkError {
    Hf(HfError),
    /// a 416 on a ranged request: the kept part cannot be resumed
    Restart,
    Net(ureq::Error),
}

impl From<HfError> for WalkError {
    fn from(e: HfError) -> Self {
        WalkError::Hf(e)
    }
}

type HubCheck<'a> = &'a dyn Fn(Option<&ureq::http::HeaderMap>) -> Result<(), HfError>;

/// GET url, following redirects by hand under the host policy. check_hub runs on the headers of the last answer
/// from the first hop's origin before the first request that leaves that origin (or on the final answer).
#[allow(clippy::too_many_arguments)]
fn walk(hub: &Hub, url: &str, headers: &[(&str, String)], timeout_s: f64, dl: &Deadline, what: &str,
        same_origin: bool, ranged: bool, check_hub: Option<HubCheck>, stop: Option<&AtomicBool>)
        -> Result<Resp, WalkError> {
    let first = core::origin(url);
    let mut url = url.to_string();
    let mut hub_headers: Option<ureq::http::HeaderMap> = None;
    let mut checked = false;
    for hop in 0..=MAX_HOPS {
        stop_check(stop)?; // Cancel is seen before every hop (a hop itself waits at most timeout_s)
        let here = core::origin(&url);
        if !core::url_allowed(&url, hop == 0, hub.allow_local_http) || (same_origin && hop > 0 && here != first) {
            eprintln!("hf {what}: refused request to {} (hop {hop})", core::host_for_msg(&url));
            return Err(HfError::msg(Kind::Refused, format!(
                "Hugging Face redirected to an unexpected server ({}). The request was stopped for safety.",
                core::host_for_msg(&url))).into());
        }
        if let Some(c) = check_hub
            && !checked
            && hop > 0
            && here != first
        {
            c(hub_headers.as_ref())?;
            checked = true;
        }
        let mut req = agent(hub, timeout_s, dl.left()?).get(&url);
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        let resp = req.call().map_err(WalkError::Net)?;
        if here == first {
            hub_headers = Some(resp.headers().clone());
        }
        let code = resp.status().as_u16();
        if REDIRECT_CODES.contains(&code) {
            let loc = header(resp.headers(), "location").unwrap_or_default();
            let loc = loc.trim();
            if loc.is_empty() {
                return Err(HfError::msg(Kind::Network, "Hugging Face sent a redirect without a target.").into());
            }
            // an absolute Location or one on the same origin ('/path'); anything else is refused by the next hop
            url = agent_start_core::updater::redirect_target(&url, loc).unwrap_or_else(|| loc.to_string());
            continue;
        }
        if !(200..300).contains(&code) {
            if code == 416 && ranged {
                return Err(WalkError::Restart);
            }
            let h = resp.headers().clone();
            return Err(core::http_error(code, &|k| header(&h, k), what).into());
        }
        if let Some(c) = check_hub
            && !checked
        {
            c(hub_headers.as_ref())?;
        }
        return Ok(resp);
    }
    eprintln!("hf {what}: more than {MAX_HOPS} redirects");
    let msg = "Hugging Face redirected too many times. The request was stopped for safety.";
    Err(HfError::msg(Kind::Refused, msg).into())
}

fn timed_out(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Timeout(_) => true,
        ureq::Error::Io(io) => io.kind() == io::ErrorKind::TimedOut,
        _ => false,
    }
}

/// A read error from a ureq body reader is a timeout: ureq hands its own per-read timeout back as an
/// `ErrorKind::Other` wrapping `ureq::Error::Timeout`, not as `TimedOut`.
fn io_timed_out(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::TimedOut
        || e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()).is_some_and(timed_out)
}

/// A network failure (no answer at all) as the user's error.
fn net_error(e: &ureq::Error, what: &str) -> HfError {
    let text = e.to_string();
    if text.contains("certificate") || text.contains("UnknownIssuer") || text.contains("InvalidCertificate") {
        return HfError::msg(Kind::Network, "The secure connection to Hugging Face could not be verified.");
    }
    if timed_out(e) {
        if what == "file" {
            return HfError::msg(Kind::Network, format!("The download server stopped answering.{KEPT}"));
        }
        return HfError::msg(Kind::Timeout, "Hugging Face did not answer in time. Try again later.");
    }
    if what == "file" {
        return HfError::msg(Kind::Network, format!("The connection to Hugging Face was lost.{KEPT}"));
    }
    HfError::new(Kind::Network)
}

fn base_headers(ua: &str, accept: &str) -> Vec<(&'static str, String)> {
    vec![("User-Agent", ua.to_string()), ("Accept", accept.to_string()), ("Accept-Encoding", "identity".into())]
}

// ------------------------------------------------------------------------------------------- listing

/// One GET of /api/models/<owner>/<name>?blobs=true: the validated .gguf files pinned to the commit the API reported.
/// `ua`: the User-Agent ("AgentStart/<version>").
pub fn list_files(hub: &Hub, repo: &str, ua: &str, timeout_s: f64) -> Result<RepoListing, HfError> {
    let repo_id = core::parse_repo(repo)?;
    if !(timeout_s.is_finite() && timeout_s > 0.0) {
        return Err(HfError::msg(Kind::Refused, "Invalid timeout."));
    }
    let dl = Deadline::new(LIST_DEADLINE_S, "Hugging Face did not answer in time. Try again later.");
    let (owner, name) = repo_id.split_once('/').expect("parse_repo gives owner/name");
    let url = format!("{}/api/models/{}/{}?blobs=true", hub.api_base, core::quote(owner), core::quote(name));
    let headers = base_headers(ua, "application/json");
    let mut resp = match walk(hub, &url, &headers, timeout_s, &dl, "repo", true, false, None, None) {
        Ok(r) => r,
        Err(WalkError::Hf(e)) => return Err(e),
        Err(WalkError::Restart) => return Err(HfError::new(Kind::Network)),
        Err(WalkError::Net(e)) => {
            dl.left()?;
            return Err(net_error(&e, "repo"));
        }
    };
    if resp.status().as_u16() != 200 {
        return Err(HfError::msg(Kind::Network,
            format!("Hugging Face answered with an unexpected status (HTTP {}).", resp.status().as_u16())));
    }
    let large = || HfError::msg(Kind::Network, "Hugging Face sent an unexpectedly large answer.");
    if header(resp.headers(), "content-length").and_then(|c| c.trim().parse::<u64>().ok())
        .is_some_and(|n| n > MAX_API_BYTES as u64)
    {
        return Err(large());
    }
    let mut buf = Vec::new();
    let mut r = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        dl.left()?;
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => {
                dl.left()?;
                let te = io_timed_out(&e);
                return Err(if te {
                    HfError::msg(Kind::Timeout, "Hugging Face did not answer in time. Try again later.")
                } else {
                    HfError::new(Kind::Network)
                });
            }
        }
        if buf.len() > MAX_API_BYTES {
            return Err(large());
        }
    }
    let unreadable = || HfError::msg(Kind::Network, "Hugging Face sent an answer Agent Start could not read.");
    let text = std::str::from_utf8(&buf).map_err(|_| unreadable())?;
    let data: Value = serde_json::from_str(text).map_err(|_| unreadable())?;
    let listing = core::parse_listing(&data)?;
    eprintln!("hf: listed {} at {}: {} .gguf entries", listing.repo_id, &listing.commit[..12], listing.files.len());
    Ok(listing)
}

// ------------------------------------------------------------------------------------------- parts

/// Bytes of a kept, resumable `<name>.part` for this exact file and commit (0 when none). Never fails.
pub fn pending_part(dest_dir: &str, f: &HfFile, listing: &RepoListing) -> u64 {
    if core::check_inputs(listing, f).is_err() {
        return 0;
    }
    match targets(dest_dir, f) {
        Ok((_, _, part, side)) => resumable(&part, &side, listing, f),
        Err(_) => 0,
    }
}

/// Remove this app's `<name>.part` and its note (nothing when there is none). Busy while a download runs; Exists for
/// a NAME.part this app did not make (left alone) or one that is the kept download of another file.
pub fn discard_part(dest_dir: &str, f: &HfFile, listing: Option<&RepoListing>) -> Result<(), HfError> {
    core::check_file(f)?;
    let _lock = Lock::take()?;
    let (_, _, part, side) = targets(dest_dir, f)?;
    // a note whose .part is gone holds nobody's progress: clear_stale removes it (the app's own note)
    if exists(&part)
        && let Some(e) = core::other_job(read_sidecar(&side).as_ref(), f, listing)
    {
        return Err(e);
    }
    clear_stale(&part, &side)
}

// ------------------------------------------------------------------------------------------- download

/// What a download reports and how it is stopped.
pub struct DownloadOpts<'a> {
    /// progress(done_bytes, total_bytes), at most ~10 times a second (also while a kept part is re-hashed)
    pub progress: Option<&'a mut dyn FnMut(u64, u64)>,
    /// set to cancel: between chunks, and within about CANCEL_POLL_S while a read waits on a stalled line
    pub stop: Option<&'a AtomicBool>,
    /// the stall limit: no byte for this long
    pub timeout_s: f64,
    /// the overall limit; None = deadline_for(size)
    pub deadline_s: Option<f64>,
    /// "AgentStart/<version>"
    pub user_agent: &'a str,
}

struct Progress<'a> {
    cb: Option<&'a mut dyn FnMut(u64, u64)>,
    total: u64,
    last: Option<Instant>,
}

impl Progress<'_> {
    fn rep(&mut self, done: u64, force: bool) {
        let Some(cb) = self.cb.as_mut() else { return };
        if !force && self.last.is_some_and(|t| t.elapsed().as_secs_f64() < PROGRESS_INTERVAL_S) {
            return;
        }
        self.last = Some(Instant::now());
        cb(done, self.total);
    }
}

/// Download `f` of `listing` (pinned to listing.commit) into dest_dir and return the final path. On cancelled,
/// timeout and network errors the part and its note are kept for a resume; on a size or sha256 mismatch they are
/// deleted.
pub fn download(hub: &Hub, listing: &RepoListing, f: &HfFile, dest_dir: &str, opts: DownloadOpts)
    -> Result<String, HfError> {
    let _lock = Lock::take()?;
    let r = download_locked(hub, listing, f, dest_dir, opts);
    if let Err(e) = &r {
        eprintln!("hf download stopped ({}): {}", e.kind.as_str(), e.message);
    }
    r
}

fn stop_check(stop: Option<&AtomicBool>) -> Result<(), HfError> {
    if stop.is_some_and(|s| s.load(Ordering::SeqCst)) { Err(HfError::new(Kind::Cancelled)) } else { Ok(()) }
}

fn download_locked(hub: &Hub, listing: &RepoListing, f: &HfFile, dest_dir: &str, opts: DownloadOpts)
    -> Result<String, HfError> {
    core::check_inputs(listing, f)?;
    let t = opts.timeout_s;
    let d = opts.deadline_s.unwrap_or_else(|| core::deadline_for(f.size));
    if !(t.is_finite() && t > 0.0 && d.is_finite() && d > 0.0) {
        return Err(HfError::msg(Kind::Refused, "Invalid timeout."));
    }
    let dl = Deadline::new(d, &format!("The download took too long and was stopped.{KEPT}"));
    let (dest_real, fin, part, side) = targets(dest_dir, f)?;
    if exists(&fin) {
        return Err(HfError::msg(Kind::Exists, format!(
            "{} already exists in the models folder. Agent Start never overwrites a file; delete or rename it first.",
            f.name)));
    }
    stop_check(opts.stop)?;
    // same local name, another file's kept progress - only while that .part exists
    if exists(&part)
        && let Some(e) = core::other_job(read_sidecar(&side).as_ref(), f, Some(listing))
    {
        return Err(e);
    }
    let offset = resumable(&part, &side, listing, f);
    if offset == 0 {
        clear_stale(&part, &side)?;
    }
    need_space(&dest_real, f.size - offset)?;
    let (owner, name) = listing.repo_id.split_once('/').expect("a valid repo id");
    let url = format!("{}/{}/{}/resolve/{}/{}", hub.resolve_base, core::quote(owner), core::quote(name),
                      listing.commit, core::quote_path(&f.path));
    eprintln!("hf download: {}/{} @ {} -> {dest_real} ({} bytes, resume at {offset})", listing.repo_id, f.path,
              &listing.commit[..12], f.size);
    let mut job = Job {
        hub, listing, f, part: &part, side: &side, url, timeout_s: t, dl: &dl, stop: opts.stop,
        rep: Progress { cb: opts.progress, total: f.size, last: None }, dest: &dest_real, ua: opts.user_agent,
        fh: None,
    };
    let r = job.run(offset);
    job.fh = None;
    let (done, digest) = match r {
        Ok(x) => x,
        Err(JobError::Bad(e)) => {
            discard_ours(&part, &side);
            return Err(e);
        }
        Err(JobError::Keep(e)) => return Err(e),
    };
    if done != f.size {
        discard_ours(&part, &side);
        return Err(HfError::msg(Kind::Mismatch, "The downloaded file has the wrong size and was deleted. Try again."));
    }
    if digest != f.sha256 {
        discard_ours(&part, &side);
        eprintln!("hf download: sha256 mismatch for {}", f.name);
        return Err(HfError::msg(Kind::Mismatch, "The downloaded file did not match the checksum published on \
            Hugging Face and was deleted. Try again."));
    }
    finish(&part, &side, &fin, &f.name)?;
    job.rep.rep(done, true);
    eprintln!("hf download: {fin} saved ({done} bytes, sha256 verified)");
    Ok(fin)
}

/// The verified part becomes the model file: only when no file of that name appeared meanwhile, the part is still
/// the very file this app wrote and hashed, and the rename never replaces anything. Then the note goes.
fn finish(part: &str, side: &str, fin: &str, name: &str) -> Result<(), HfError> {
    if exists(fin) {
        return Err(HfError::msg(Kind::Exists,
            format!("{} appeared in the models folder during the download; it was not overwritten.", name)));
    }
    if !proven(part, read_sidecar(side).as_ref()) {
        // still the very file this app wrote and hashed
        return Err(core::not_ours(&base(part)));
    }
    match rename_no_replace(part, fin) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists || matches!(e.raw_os_error(), Some(80 | 183)) => {
            return Err(HfError::msg(Kind::Exists,
                format!("{} already exists in the models folder; it was not overwritten.", name)));
        }
        Err(e) => return Err(disk_error("finish the file", &e)),
    }
    unlink(side);
    Ok(())
}

enum JobError {
    /// the bytes received are wrong: the part and its note are deleted
    Bad(HfError),
    /// anything else: the part is kept for a resume
    Keep(HfError),
}

impl From<HfError> for JobError {
    fn from(e: HfError) -> Self {
        JobError::Keep(e)
    }
}

struct Job<'a, 'p> {
    hub: &'a Hub,
    listing: &'a RepoListing,
    f: &'a HfFile,
    part: &'a str,
    side: &'a str,
    url: String,
    timeout_s: f64,
    dl: &'a Deadline,
    stop: Option<&'a AtomicBool>,
    rep: Progress<'p>,
    dest: &'a str,
    ua: &'a str,
    fh: Option<File>,
}

/// The kept part cannot be resumed: start from zero.
struct Restart;

impl Job<'_, '_> {
    /// Start the kept part over from zero: emptied through the handle this job holds (the same proven file; its note
    /// stays valid), never deleted and made again by name. The space check is made again for the whole file.
    fn restart(&mut self) -> Result<(), HfError> {
        match self.fh.as_mut() {
            None => {
                discard_ours(self.part, self.side);
                if plain_size(self.part)?.is_some() {
                    return Err(HfError::msg(Kind::Disk, "An old partial download could not be deleted."));
                }
            }
            Some(fh) => {
                fh.seek(SeekFrom::Start(0)).and_then(|_| fh.set_len(0))
                    .map_err(|e| disk_error("start the partial download over", &e))?;
            }
        }
        need_space(self.dest, self.f.size)
    }

    fn run(&mut self, mut offset: u64) -> Result<(u64, String), JobError> {
        let mut hasher = Sha256::new();
        if offset > 0 {
            // a link is not followed; while open nobody can delete or rename it
            let fh = OpenOptions::new().read(true).write(true).share_mode(SHARE_RW)
                .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
                .open(self.part).map_err(|e| disk_error("open the partial download", &e))?;
            // proven on this very handle: the note's identity, a plain file, and no other name for its data (a hard
            // link elsewhere would be emptied and written through too)
            let want = core::proven_identity(read_sidecar(self.side).as_ref());
            let plain = fh.metadata().is_ok_and(|m| {
                use std::os::windows::fs::MetadataExt;
                m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            });
            let here = identities_and_links(&fh);
            let same = here.as_ref().is_some_and(|(ids, _)| want.is_some_and(|w| ids.contains(&w)));
            if want.is_none() || !plain || !same || here.map(|(_, n)| n) != Some(1) {
                drop(fh);
                return Err(core::not_ours(&base(self.part)).into());
            }
            self.fh = Some(fh);
            match self.rehash(offset)? {
                Some(h) => hasher = h,
                None => {
                    self.restart()?;
                    offset = 0;
                }
            }
            if offset > 0 && offset == self.f.size {
                let digest = hex(hasher.clone().finalize().as_slice());
                if digest == self.f.sha256 {
                    // complete and right (a crash before the rename): nothing to fetch
                    self.fh = None;
                    return Ok((offset, digest));
                }
                self.restart()?;
                offset = 0;
                hasher = Sha256::new();
            }
        }
        let mut resp = None;
        for _ in 0..2 {
            match self.request(offset)? {
                Ok(r) => {
                    resp = Some(r);
                    break;
                }
                Err(Restart) => {
                    eprintln!("hf download: resume not accepted by the server; starting from zero");
                    self.restart()?;
                    offset = 0;
                    hasher = Sha256::new();
                }
            }
        }
        let Some(resp) = resp else {
            return Err(HfError::msg(Kind::Network, "The download could not be started.").into());
        };
        if offset > 0 && resp.status().as_u16() == 200 {
            eprintln!("hf download: server ignored the range request; starting from zero");
            self.restart()?;
            offset = 0;
            hasher = Sha256::new();
        }
        if self.fh.is_none() {
            self.create()?;
        } else if let Some(fh) = self.fh.as_mut() {
            fh.seek(SeekFrom::Start(offset)).and_then(|_| fh.set_len(offset))
                .map_err(|e| disk_error("continue the partial download", &e))?;
        }
        let done = self.stream(resp, offset, &mut hasher)?;
        let fh = self.fh.take().expect("the part is open");
        fh.sync_all().map_err(|e| disk_error("write the file", &e))?;
        drop(fh);
        Ok((done, hex(hasher.finalize().as_slice())))
    }

    /// The hash of the kept part's first `length` bytes; None when it is shorter than that (start over).
    fn rehash(&mut self, length: u64) -> Result<Option<Sha256>, HfError> {
        let fh = self.fh.as_mut().expect("the part is open");
        fh.seek(SeekFrom::Start(0)).map_err(|e| disk_error("read the partial download", &e))?;
        let mut h = Sha256::new();
        let mut done = 0u64;
        let mut buf = vec![0u8; HASH_CHUNK];
        while done < length {
            stop_check(self.stop)?;
            self.dl.left()?;
            let want = (length - done).min(HASH_CHUNK as u64) as usize;
            let n = fh.read(&mut buf[..want]).map_err(|e| disk_error("read the partial download", &e))?;
            if n == 0 {
                return Ok(None);
            }
            h.update(&buf[..n]);
            done += n as u64;
            self.rep.rep(done, false);
        }
        Ok(Some(h))
    }

    /// The answer to the download request (Ok(Err(Restart)): the range was not accepted).
    fn request(&mut self, offset: u64) -> Result<Result<Resp, Restart>, HfError> {
        let mut headers = base_headers(self.ua, "*/*");
        if offset > 0 {
            headers.push(("Range", format!("bytes={offset}-")));
        }
        let (listing, f) = (self.listing, self.f);
        let check = move |h: Option<&ureq::http::HeaderMap>| match h {
            Some(h) => core::check_hub(Some(&|k: &str| header(h, k)), listing, f),
            None => core::check_hub(None, listing, f),
        };
        let resp = match walk(self.hub, &self.url, &headers, self.timeout_s, self.dl, "file", false, offset > 0,
                              Some(&check), self.stop) {
            Ok(r) => r,
            Err(WalkError::Hf(e)) => return Err(e),
            Err(WalkError::Restart) => return Ok(Err(Restart)),
            Err(WalkError::Net(e)) => {
                self.dl.left()?;
                return Err(net_error(&e, "file"));
            }
        };
        let cr = header(resp.headers(), "content-range");
        let cl = header(resp.headers(), "content-length");
        match core::check_response(resp.status().as_u16(), cr.as_deref(), cl.as_deref(), offset, self.f.size) {
            Ok(_) => Ok(Ok(resp)),
            Err(None) => Ok(Err(Restart)),
            Err(Some(e)) => Err(e),
        }
    }

    /// A new part: the note first (a part never exists without it), then the part (created new), then its identity
    /// recorded in the note.
    fn create(&mut self) -> Result<(), HfError> {
        let busy = || HfError::msg(Kind::Disk, "The partial download file is in use.");
        match write_sidecar(self.side, &core::sidecar_text(self.listing, self.f, None), true) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists || matches!(e.raw_os_error(), Some(80 | 183)) => {
                return Err(busy());
            }
            Err(e) => return Err(disk_error("write the download notes", &e)),
        }
        let fh = match OpenOptions::new().read(true).write(true).create_new(true).share_mode(SHARE_RW).open(self.part) {
            Ok(fh) => fh,
            Err(e) => {
                unlink(self.side); // only the note goes: the part that appeared is not ours
                return Err(if e.kind() == io::ErrorKind::AlreadyExists { busy() } else {
                    disk_error("create the file", &e)
                });
            }
        };
        // ours (created new) and open (nobody can delete it meanwhile): record who it is in the note
        let ident = identity_of(&fh).filter(|i| i.ino != 0);
        self.fh = Some(fh);
        let r = match ident {
            None => Err(io::Error::other("the drive reports no file index for the partial download")),
            Some(id) => write_sidecar(self.side, &core::sidecar_text(self.listing, self.f, Some(id)), false),
        };
        if let Err(e) = r {
            self.fh = None;
            // made by the create_new open above, a moment ago (removed by name: Python leaves the same short window)
            unlink(self.part);
            unlink(self.side);
            return Err(disk_error("write the download notes", &e));
        }
        Ok(())
    }

    /// Stream the body into the part. The socket is read on a helper thread so that Cancel and the stall limit are
    /// seen within CANCEL_POLL_S even while no byte arrives; that thread ends at its next read once this returns
    /// (within the stall limit). It owns only the body, never the file, so the download lock may be released while
    /// it still holds its socket.
    fn stream(&mut self, resp: Resp, offset: u64, hasher: &mut Sha256) -> Result<u64, JobError> {
        let size = self.f.size;
        let mut done = offset;
        self.rep.rep(done, false);
        let (tx, rx) = sync_channel::<io::Result<Vec<u8>>>(4);
        let mut body = resp.into_body().into_with_config().limit(u64::MAX).reader();
        std::thread::Builder::new()
            .name("hf-download-read".into())
            .spawn(move || {
                loop {
                    let mut buf = vec![0u8; NET_CHUNK];
                    let r = body.read(&mut buf).map(|n| {
                        buf.truncate(n);
                        buf
                    });
                    let end = !matches!(&r, Ok(b) if !b.is_empty());
                    if tx.send(r).is_err() || end {
                        return;
                    }
                }
            })
            .map_err(|e| HfError::msg(Kind::Network, format!("The download could not be started ({e}).")))?;
        let lost = |stalled: bool| {
            let m = if stalled {
                "The download server stopped answering."
            } else {
                "The connection to Hugging Face was lost."
            };
            HfError::msg(Kind::Network, format!("{m}{KEPT}"))
        };
        let mut stall_end = Instant::now() + Duration::from_secs_f64(self.timeout_s);
        loop {
            stop_check(self.stop)?;
            let left = self.dl.left()?;
            let to_stall = stall_end.saturating_duration_since(Instant::now()).as_secs_f64();
            if to_stall <= 0.0 {
                return Err(lost(true).into());
            }
            let wait = CANCEL_POLL_S.min(left).min(to_stall);
            let chunk = match rx.recv_timeout(Duration::from_secs_f64(wait.max(0.001))) {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => {
                    stop_check(self.stop)?;
                    self.dl.left()?;
                    return Err(lost(io_timed_out(&e)).into());
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(lost(false).into()),
            };
            if chunk.is_empty() {
                break;
            }
            stall_end = Instant::now() + Duration::from_secs_f64(self.timeout_s);
            if done + chunk.len() as u64 > size {
                return Err(JobError::Bad(HfError::msg(Kind::Mismatch,
                    "The download server sent more data than the file size; the partial file was deleted. \
                     Try again.")));
            }
            let fh = self.fh.as_mut().expect("the part is open");
            fh.write_all(&chunk).map_err(|e| disk_error("write the file", &e))?;
            hasher.update(&chunk);
            done += chunk.len() as u64;
            self.rep.rep(done, false);
        }
        stop_check(self.stop)?;
        self.dl.left()?;
        if done < size {
            return Err(HfError::msg(Kind::Network, format!("The connection ended before the whole file arrived.{KEPT}"))
                .into());
        }
        Ok(done)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests;
