//! Find Strata install folders on this PC (strata_finder.py; PROTECTED: the trust checks decide what may be offered).
//! A bounded, read-only, breadth-first directory walk. A folder qualifies when it holds serve\server.py (a plain
//! file in a plain folder) AND at least one run-*.bat that launcher_bat accepts in its safe mode, that runs this very
//! folder's server.py, whose files all exist, and that passes [`launcher_trust_problem`]: the .bat, the install
//! folder, serve\, server.py, the interpreter (which must look like a real Python install), its folder, the venv root
//! and its base Python, and the --config file are each owned by this user / Administrators / SYSTEM /
//! TrustedInstaller and writable by nobody else (core::strata_trust::judge).
//!
//! Strata's own installer uses another layout, in a folder the walk never enters (AppData): `%LOCALAPPDATA%\Strata`
//! holds the launchers in `install\` and each version's server in `terminal\<version>\`. That one folder is looked at
//! directly ([`managed_install`]); a launcher there must run a server right below its own `terminal\`, and on top of
//! the checks above [`split_layout_paths`] has the folders that tie the two together checked too. The one link allowed
//! is the interpreter's folder right below `terminal\` (`current`), straight to a version beside it.
//!
//! Nothing found here was picked by the user: whoever adopts a found launcher asks the user first and calls
//! [`vet_launcher`] again right before (the files may have changed since the search).
//!
//! Cost and safety: only directory listings are used to walk; the only files read are candidate run-*.bat files (and
//! their --config .json, through launcher_bat) in folders that already hold serve\server.py, a venv's pyvenv.cfg, and
//! the launchers of the managed install. Links, junctions, hidden / system / cloud-only folders and the skip list are
//! never entered; roots must be on a local fixed drive; the walk is bounded by depth, a time budget and a stop flag,
//! and runs on a thread of its own so one blocking call cannot hold the caller past the budget.

use std::collections::VecDeque;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::launcher_bat::{self, BatFs, LauncherInfo};
use agent_start_core::llama_finder as lf;
use agent_start_core::ntpath;
use agent_start_core::strata_trust;

use crate::launchers::RealFs;
use crate::llama_finder::{default_roots, local_root};

/// The managed install's folder of launchers, and the one that holds a folder per Strata version.
const MANAGED_LAUNCHERS: &str = "install";
const MANAGED_VERSIONS: &str = "terminal";

/// strata_finder.SKIP_NAMES
pub const SKIP_NAMES: [&str; 15] = [
    "windows", "program files", "program files (x86)", "programdata", "appdata", "$recycle.bin",
    "system volume information", "recovery", "node_modules", ".git", ".venv", "venv", "site-packages",
    "__pycache__", ".cache",
];
pub const DRIVE_ROOT_MAX_DEPTH: usize = 3;
pub const DEFAULT_BUDGET_S: f64 = 8.0;
pub const DEFAULT_MAX_DEPTH: usize = 4;
const GRACE: Duration = Duration::from_millis(250);

const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const REPARSE: u32 = 0x400;
const CLOUD_ONLY: u32 = 0x1000 | 0x40000 | 0x400000;

/// A Strata install the search found by itself (never picked by the user).
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// the folder of the install (a managed one: the folder that holds install\ and terminal\)
    pub strata_dir: String,
    /// usable run-*.bat paths, by name
    pub launchers: Vec<String>,
    /// the newest launcher's modification time (seconds since 1970)
    pub newest_mtime: f64,
}

/// Why a path may not be trusted (None: trusted). The real one reads Windows' owner and permission list.
pub type TrustFn = dyn Fn(&str) -> Option<String> + Send + Sync;

// ------------------------------------------------------------------------------------------- trust (reads)
#[cfg(windows)]
mod sec {
    use agent_start_core::strata_trust::Ace;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Foundation::{CloseHandle, ERROR_NONE_MAPPED, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
        LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{PCWSTR, PWSTR};

    fn sid_text(sid: PSID) -> Option<String> {
        let mut out = PWSTR::null();
        // SAFETY: sid points into a buffer the caller keeps alive; the returned string is freed with LocalFree
        unsafe {
            ConvertSidToStringSidW(sid, &mut out).ok()?;
            let s = out.to_string().ok();
            let _ = LocalFree(Some(HLOCAL(out.0 as *mut _)));
            s
        }
    }

    /// This user's SID as text (read once).
    pub fn current_user_sid() -> Option<String> {
        static ME: OnceLock<Option<String>> = OnceLock::new();
        ME.get_or_init(|| {
            // SAFETY: the token is closed below; the buffer outlives the reads of the SID it holds
            unsafe {
                let mut tok = HANDLE::default();
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
                let mut need = 0u32;
                let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut need);
                // u64s: TOKEN_USER is read in place and needs pointer alignment
                let mut buf = vec![0u64; (need.max(64) as usize).div_ceil(8)];
                let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32,
                                             &mut need);
                let _ = CloseHandle(tok);
                ok.ok()?;
                let user = &*(buf.as_ptr() as *const TOKEN_USER);
                sid_text(user.User.Sid)
            }
        })
        .clone()
    }

    /// (owner SID, the permission list; None = a NULL DACL) of a file or folder; Err when it cannot be read.
    /// Of a link, Windows gives the link's own (a test holds it to that), never those of what it points to.
    pub fn security(path: &str) -> Result<(String, Option<Vec<Ace>>), String> {
        let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: w is NUL-terminated; owner / dacl point into sd, which is freed with LocalFree after the reads
        unsafe {
            let err = GetNamedSecurityInfoW(PCWSTR(w.as_ptr()), SE_FILE_OBJECT,
                                            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                                            Some(&mut owner), None, Some(&mut dacl), None, &mut sd);
            if err.0 != 0 {
                return Err(format!("error {}", err.0));
            }
            let read = || -> Result<(String, Option<Vec<Ace>>), String> {
                let owner = sid_text(owner).ok_or("the owner could not be read")?;
                if dacl.is_null() {
                    return Ok((owner, None));
                }
                let count = (*dacl).AceCount as u32;
                let mut aces = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
                    GetAce(dacl, i, &mut p).map_err(|e| e.to_string())?;
                    let h = &*(p as *const ACE_HEADER);
                    // the allow types share ACCESS_ALLOWED_ACE's layout (header, mask, SID); any other entry is
                    // skipped by the judge whatever it holds, so its SID is not read
                    // header (4 bytes), mask (4), then the SID, which runs past ACCESS_ALLOWED_ACE's own size: read
                    // through raw pointers from the ACE's start, the mask unaligned
                    let base = p as *const u8;
                    let mask = std::ptr::read_unaligned(base.add(4) as *const u32);
                    let sid = if strata_judge_reads(h.AceType) && h.AceSize as usize >= 8 + 8 {
                        sid_text(PSID(base.add(8) as *mut _)).unwrap_or_else(|| "?".into())
                    } else {
                        "?".to_string()
                    };
                    aces.push(Ace { kind: h.AceType, flags: h.AceFlags, mask, sid });
                }
                Ok((owner, Some(aces)))
            };
            let out = read();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            out
        }
    }

    fn strata_judge_reads(kind: u8) -> bool {
        agent_start_core::strata_trust::ALLOW_ACE_TYPES.contains(&kind)
    }

    /// False only when Windows says no account has this SID (ERROR_NONE_MAPPED); any other answer, or an error,
    /// counts as an account (stricter). Cached.
    pub fn account_exists(sid: &str) -> bool {
        static CACHE: OnceLock<Mutex<std::collections::HashMap<String, bool>>> = OnceLock::new();
        let cache = CACHE.get_or_init(Default::default);
        if let Some(v) = cache.lock().unwrap().get(sid) {
            return *v;
        }
        let w: Vec<u16> = sid.encode_utf16().chain([0]).collect();
        let mut p = PSID::default();
        // SAFETY: p is allocated by ConvertStringSidToSidW and freed with LocalFree; the name buffers are sized
        // by the first call
        let exists = unsafe {
            if ConvertStringSidToSidW(PCWSTR(w.as_ptr()), &mut p).is_err() {
                true
            } else {
                let (mut n, mut d) = (256u32, 256u32);
                let mut name = vec![0u16; 256];
                let mut dom = vec![0u16; 256];
                let mut use_ = SID_NAME_USE::default();
                let r = LookupAccountSidW(PCWSTR::null(), p, Some(PWSTR(name.as_mut_ptr())), &mut n,
                                          Some(PWSTR(dom.as_mut_ptr())), &mut d, &mut use_);
                let _ = LocalFree(Some(HLOCAL(p.0)));
                match r {
                    Ok(()) => true,
                    Err(e) => e.code() != ERROR_NONE_MAPPED.to_hresult(),
                }
            }
        };
        cache.lock().unwrap().insert(sid.to_string(), exists);
        exists
    }
}

/// strata_finder.trust_problem: why the file or folder `path` must not be trusted for a found install, or None.
/// Only for local fixed-drive paths; an unreadable owner or permission list is a problem. Of a link, only
/// the link itself is judged, not what it points to.
pub fn trust_problem(path: &str) -> Option<String> {
    if launcher_bat::unsafe_path_reason(path, &RealFs).is_some() {
        return Some(format!("not a local path: {path}"));
    }
    #[cfg(windows)]
    {
        let Some(me) = sec::current_user_sid() else { return Some("this user's account could not be read".into()) };
        match sec::security(path) {
            Ok((owner, aces)) => strata_trust::judge(path, &owner, aces.as_deref(), &me, &sec::account_exists),
            Err(e) => Some(format!("its owner and permissions could not be read ({e}): {path}")),
        }
    }
    #[cfg(not(windows))]
    Some(format!("its owner and permissions could not be read: {path}"))
}

fn plain_file(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && attrs(&m) & (REPARSE | CLOUD_ONLY) == 0)
}

/// A real folder at `path`: no link / junction / reparse point, not cloud-only.
fn plain_folder(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir() && attrs(&m) & (REPARSE | CLOUD_ONLY) == 0)
}

fn same_path(a: &str, b: &str) -> bool {
    ntpath::normcase(&ntpath::normpath(a)) == ntpath::normcase(&ntpath::normpath(b))
}

fn attrs(m: &fs::Metadata) -> u32 {
    #[cfg(windows)]
    {
        std::os::windows::fs::MetadataExt::file_attributes(m)
    }
    #[cfg(not(windows))]
    {
        let _ = m;
        0
    }
}

/// A local fixed-drive folder that exists (never a network path: is_dir would touch it).
fn local_dir(p: &str) -> bool {
    launcher_bat::is_local_fixed_path(p, &RealFs) && std::path::Path::new(p).is_dir()
}

/// A pyvenv.cfg that exists but is a link / reparse point / cloud-only (python.exe would follow it; the checks
/// below only read plain files): a problem, never silently skipped.
fn linked_cfg(here: &str, up: &str) -> Option<String> {
    [ntpath::join(here, "pyvenv.cfg"), ntpath::join(up, "pyvenv.cfg")]
        .into_iter()
        .find(|c| fs::symlink_metadata(c).is_ok() && !plain_file(c))
        .map(|c| format!("the venv's pyvenv.cfg is a link or not a plain file: {c}"))
}

/// strata_finder.python_install_problem: None when `exe` sits where a real Python install puts it (pyvenv.cfg
/// beside it or one folder up, or a python3*.dll beside it).
pub fn python_install_problem(exe: &str) -> Option<String> {
    let here = ntpath::dirname(&ntpath::normpath(exe));
    let up = ntpath::dirname(&here);
    if let Some(why) = linked_cfg(&here, &up) {
        return Some(why);
    }
    if plain_file(&ntpath::join(&here, "pyvenv.cfg")) || plain_file(&ntpath::join(&up, "pyvenv.cfg")) {
        return None;
    }
    let Ok(rd) = fs::read_dir(&here) else {
        return Some(format!("the interpreter's folder could not be read: {exe}"));
    };
    let dll = rd.flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.starts_with("python3") && n.ends_with(".dll")
    });
    if dll {
        return None;
    }
    Some(format!("the interpreter does not look like a Python install (no pyvenv.cfg, no python3*.dll): {exe}"))
}

/// The folders from `path`'s own up to (not including) `top`, nearest first; None when `path` is not below `top`.
fn folders_below(path: &str, top: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut at = ntpath::dirname(&ntpath::normpath(path));
    while !same_path(&at, top) {
        let up = ntpath::dirname(&at);
        if up == at {
            return None; // the drive's root
        }
        out.push(std::mem::replace(&mut at, up));
    }
    Some(out)
}

/// What a launcher outside its server's folder needs on top: it must have the shape of the managed install (else
/// Err), and these paths checked. Used by the search and by the check right before a launcher is adopted.
///
/// The shape: `<home>\install\<launcher>`, `<home>\terminal\<version>\serve\server.py`, and the interpreter in a
/// folder right below `terminal\`: a version, or a link (`current`) straight to one. Everything else is a plain file or
/// folder. The paths: the folders that tie these together, the link and the folders and file behind it, and what
/// python.exe loads from beside it (its DLLs, Lib\, Lib\site-packages, DLLs\: a full Python, no venv).
fn split_layout_paths(info: &LauncherInfo, exe: &str) -> Result<Vec<String>, String> {
    let launchers = ntpath::dirname(&ntpath::normpath(&info.bat_path));
    let home = ntpath::dirname(&launchers);
    let versions = ntpath::join(&home, MANAGED_VERSIONS);
    let version = ntpath::normpath(&info.strata_dir);
    let serve = ntpath::join(&version, "serve");
    if !same_path(&ntpath::dirname(&version), &versions) {
        return Err(format!("its server is not part of the same Strata install: {version}"));
    }
    if let Some(p) = [&home, &launchers, &versions, &version, &serve].into_iter().find(|p| !plain_folder(p)) {
        return Err(format!("a link or not a plain folder: {p}"));
    }
    let server = ntpath::join(&serve, "server.py");
    let exe = ntpath::normpath(exe);
    let files = [Some(&info.bat_path), info.config_path.as_ref(), Some(&server), Some(&exe)];
    if let Some(p) = files.into_iter().flatten().find(|p| !plain_file(p)) {
        return Err(format!("a link or not a plain file: {p}"));
    }
    let Some(mut folders) = folders_below(&exe, &versions) else {
        return Err(format!("the interpreter is not part of this Strata install: {exe}"));
    };
    let mut paths = vec![home, launchers, versions.clone()];
    let Some(top) = folders.pop() else {
        return Err(format!("the interpreter is not in a version's folder: {exe}"));
    };
    if let Some(p) = folders.iter().find(|p| !plain_folder(p)) {
        return Err(format!("a link or not a plain folder: {p}"));
    }
    if !plain_folder(&top) {
        let target = linked_version(&top, &versions)?;
        for p in folders.iter().chain([&exe]) {
            paths.push(format!("{target}{}", &p[top.len()..])); // each is spelled from `top` on (folders_below)
        }
        paths.push(target);
    }
    paths.push(top);
    paths.extend(folders);
    let here = ntpath::dirname(&exe);
    let lib = ntpath::join(&here, "Lib");
    for dir in [ntpath::join(&lib, "site-packages"), lib, ntpath::join(&here, "DLLs")] {
        if fs::symlink_metadata(&dir).is_err() {
            continue;
        }
        if !plain_folder(&dir) {
            return Err(format!("a link or not a plain folder: {dir}"));
        }
        paths.push(dir);
    }
    let beside = fs::read_dir(&here).map_err(|_| format!("the interpreter's folder could not be read: {exe}"))?;
    for e in beside {
        let e = e.map_err(|_| format!("the interpreter's folder could not be read: {exe}"))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.to_lowercase().ends_with(".dll") {
            let dll = ntpath::join(&here, &name);
            if !plain_file(&dll) {
                return Err(format!("a link or not a plain file: {dll}"));
            }
            paths.push(dll);
        }
    }
    Ok(paths)
}

/// The version folder the link `link` (terminal\current) names: a plain folder right below `versions`, in one step
/// (a link in between could be pointed elsewhere by whoever owns it).
fn linked_version(link: &str, versions: &str) -> Result<String, String> {
    let target = fs::read_link(link).map_err(|_| format!("the link could not be read: {link}"))?;
    let target = target.to_string_lossy().into_owned();
    let target = ntpath::normpath(target.strip_prefix(r"\\?\").unwrap_or(&target));
    let parent = ntpath::dirname(&target);
    // the link may name the folder in full where `versions` has a short 8.3 name. The link's own text is never
    // resolved: that would also follow a link inside it
    let beside = same_path(&parent, versions) || real_path(versions).is_some_and(|v| same_path(&parent, &v));
    if !beside || !plain_folder(&target) {
        return Err(format!("a link leads the interpreter out of this Strata install: {link}"));
    }
    Ok(target)
}

/// `path` with every link followed, without the \\?\ prefix.
fn real_path(path: &str) -> Option<String> {
    let real = fs::canonicalize(path).ok()?.to_string_lossy().into_owned();
    Some(real.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(real))
}

/// strata_finder.launcher_trust_problem: `trust` for everything a found launcher would run or read. The first
/// problem, or None.
pub fn launcher_trust_problem(info: &LauncherInfo, trust: &TrustFn) -> Option<String> {
    let Some(exe) = info.argv.first() else { return Some("the launcher could not be checked".into()) };
    if let Some(why) = python_install_problem(exe) {
        return Some(why);
    }
    let Some(script) = info.argv[1..].iter().find(|t| launcher_bat::is_server_script(t)) else {
        return Some("the launcher could not be checked".into());
    };
    let here = ntpath::dirname(exe);
    let up = ntpath::dirname(&here);
    let mut paths = vec![info.bat_path.clone(), info.strata_dir.clone(), ntpath::dirname(script), script.clone(),
                         exe.clone(), here.clone()];
    if plain_file(&ntpath::join(&up, "pyvenv.cfg")) {
        paths.push(up.clone()); // Scripts\ -> the venv root
    }
    let cfg = [ntpath::join(&here, "pyvenv.cfg"), ntpath::join(&up, "pyvenv.cfg")].into_iter().find(|c| plain_file(c));
    if let Some(cfg) = cfg {
        // a venv's python.exe only redirects: the code that runs is the base Python named by `home` and its Lib\,
        // plus the venv's own site-packages - all of it must pass the same check
        let text = read_head(&cfg, 16384).map(|b| {
            let b = &b[..];
            String::from_utf8_lossy(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)).into_owned()
        });
        let Some(home) = text.and_then(|t| strata_trust::venv_home(&t, &local_dir)) else {
            return Some(format!("the venv's base Python (home in {cfg}) could not be found"));
        };
        paths.push(cfg.clone());
        paths.push(home.clone());
        for extra in [ntpath::join(&home, "python.exe"), ntpath::join(&home, "Lib"),
                      ntpath::join(&ntpath::join(&ntpath::dirname(&cfg), "Lib"), "site-packages")] {
            if fs::symlink_metadata(&extra).is_ok() {
                paths.push(extra);
            }
        }
    }
    if let Some(c) = &info.config_path {
        paths.push(c.clone());
    }
    if !same_path(&ntpath::dirname(&info.bat_path), &info.strata_dir) {
        match split_layout_paths(info, exe) {
            Ok(more) => paths.extend(more),
            Err(why) => return Some(why),
        }
    }
    paths.iter().find_map(|p| trust(p))
}

/// At most `max` bytes of a file (a huge or planted file is never read in full).
fn read_head(path: &str, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    fs::File::open(path).ok()?.take(max).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// A run-*.bat parsed in launcher_bat's safe mode (UNC / device / non-fixed paths refused before anything is
/// touched), with its files checked.
fn parse_safe(path: &str) -> Result<LauncherInfo, String> {
    let fs = RealFs;
    launcher_bat::check_bat_path(path, true, &fs).map_err(|e| e.0)?;
    let raw = fs.read_file(path, launcher_bat::MAX_BAT_BYTES + 1).ok_or_else(|| format!("Can't read {path}"))?;
    let text = launcher_bat::bat_text_from_bytes(&raw, path, launcher_bat::decode_cp1252).map_err(|e| e.0)?;
    let info = launcher_bat::parse_bat_text(&text, path, true, &fs).map_err(|e| e.0)?;
    match launcher_bat::missing_files(&info, true, &fs) {
        Some(miss) => Err(miss),
        None => Ok(info),
    }
}

/// strata_finder.vet_launcher with a given trust check (tests pass a seam).
pub fn vet_launcher_with(path: &str, trust: &TrustFn) -> Result<LauncherInfo, String> {
    let info = parse_safe(path)?;
    if let Some(why) = launcher_trust_problem(&info, trust) {
        return Err(format!("{} is not used automatically: {why}", info.bat_name()));
    }
    Ok(info)
}

/// strata_finder.vet_launcher: everything the search requires of one found run-*.bat, as one call. Called again
/// right before a found launcher is adopted (after the user agreed).
pub fn vet_launcher(path: &str) -> Result<LauncherInfo, String> {
    vet_launcher_with(path, &trust_problem)
}

// ------------------------------------------------------------------------------------------- the walk
/// What to search and how long.
#[derive(Clone)]
pub struct Search {
    /// None: default_roots() (Downloads, Desktop, Documents, home, every fixed drive root), read on the walker.
    pub roots: Option<Vec<String>>,
    /// The folder Strata's own installer uses, looked at directly (None: not looked for).
    pub managed: Option<String>,
    pub budget: Duration,
    pub max_depth: usize,
    pub trust: Arc<TrustFn>,
}

impl Search {
    /// The app's search: the default roots, Python's limits, the real trust check.
    pub fn whole_pc() -> Self {
        Self {
            roots: None,
            managed: managed_home(),
            budget: Duration::from_secs_f64(DEFAULT_BUDGET_S),
            max_depth: DEFAULT_MAX_DEPTH,
            trust: Arc::new(trust_problem),
        }
    }
}

/// %LOCALAPPDATA%\Strata, where Strata's own installer puts everything.
fn managed_home() -> Option<String> {
    #[cfg(windows)]
    {
        let local = crate::llama_finder::known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData)?;
        Some(ntpath::join(&local, "Strata"))
    }
    #[cfg(not(windows))]
    None
}

fn key_of(path: &str) -> String {
    ntpath::normcase(&ntpath::normpath(&real_path(path).unwrap_or_else(|| path.into())))
}

/// find_strata: installs under the roots, newest launcher first. Never fails; returns what was found within the
/// budget (the walker thread notices the end after its current step; its later finds are dropped).
pub fn find_strata(search: &Search, stop: &Arc<AtomicBool>) -> Vec<Found> {
    let results: Arc<Mutex<Vec<(String, Found)>>> = Arc::default();
    let abort = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + search.budget;
    let worker = {
        let (results, abort, stop, s) = (results.clone(), abort.clone(), stop.clone(), search.clone());
        std::thread::Builder::new().name("strata-finder".into()).spawn(move || {
            let out_of_time =
                || Instant::now() >= deadline || abort.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst);
            if let Some(f) = s.managed.as_deref().and_then(|m| managed_install(m, s.trust.as_ref(), &out_of_time)) {
                let mut r = results.lock().unwrap();
                if !abort.load(Ordering::SeqCst) {
                    r.push((key_of(&f.strata_dir), f));
                }
            }
            let roots = s.roots.clone().unwrap_or_else(default_roots);
            walk(&roots, &s, &results, &abort, &out_of_time);
        })
    };
    if let Ok(handle) = worker {
        let hard_stop = deadline + GRACE;
        while !handle.is_finished() && Instant::now() < hard_stop && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    abort.store(true, Ordering::SeqCst);
    let mut found: Vec<Found> = results.lock().map(|r| r.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default();
    found.sort_by(|a, b| {
        b.newest_mtime.total_cmp(&a.newest_mtime).then_with(|| a.strata_dir.to_lowercase().cmp(&b.strata_dir.to_lowercase()))
    });
    found
}

/// The install Strata's own installer made in `home`: its usable launchers (install\run-*.bat), or None. Only these
/// two fixed folders are looked at, none of them through a link.
fn managed_install(home: &str, trust: &TrustFn, out_of_time: &dyn Fn() -> bool) -> Option<Found> {
    let home = ntpath::normpath(home);
    let (launchers, versions) = (ntpath::join(&home, MANAGED_LAUNCHERS), ntpath::join(&home, MANAGED_VERSIONS));
    if out_of_time() || !local_root(&home) || ![&home, &launchers, &versions].into_iter().all(|d| plain_folder(d)) {
        return None;
    }
    let mut bats: Vec<String> = Vec::new();
    for e in fs::read_dir(&launchers).ok()?.flatten() {
        if out_of_time() {
            return None;
        }
        let low = e.file_name().to_string_lossy().to_lowercase();
        let path = e.path().to_string_lossy().into_owned();
        if low.starts_with("run-") && low.ends_with(".bat") && plain_file(&path) {
            bats.push(path);
        }
    }
    bats.sort_by_key(|b| b.to_lowercase());
    let mut usable = Vec::new();
    for bat in bats {
        if out_of_time() {
            break;
        }
        // a server in install\ itself would count as the other layout there, which has no shape check
        let here = |info: &LauncherInfo| !same_path(&info.strata_dir, &launchers);
        if parse_safe(&bat).is_ok_and(|info| here(&info) && launcher_trust_problem(&info, trust).is_none()) {
            usable.push(bat);
        }
    }
    let newest_mtime = usable.iter().map(|p| mtime(p)).fold(0.0, f64::max);
    (!usable.is_empty()).then_some(Found { strata_dir: home, launchers: usable, newest_mtime })
}

fn walk(roots: &[String], s: &Search, results: &Mutex<Vec<(String, Found)>>, abort: &AtomicBool,
        out_of_time: &dyn Fn() -> bool) {
    let mut visited: Vec<String> = Vec::new();
    let mut queues: Vec<VecDeque<(String, usize)>> = Vec::new();
    let mut limits: Vec<usize> = Vec::new();
    let mut spent: Vec<Duration> = Vec::new();
    let mut seeded: Vec<String> = Vec::new();
    for root in roots {
        if out_of_time() {
            return;
        }
        if root.is_empty() || !local_root(root) || !std::path::Path::new(root).is_dir() {
            continue;
        }
        let drive = lf::is_drive_root(root);
        let start = if drive { root.clone() } else { ntpath::normpath(root) };
        let key = ntpath::normcase(&ntpath::normpath(&start));
        if seeded.contains(&key) {
            continue;
        }
        seeded.push(key);
        queues.push(VecDeque::from([(start, 0)]));
        limits.push(if drive { s.max_depth.min(DRIVE_ROOT_MAX_DEPTH) } else { s.max_depth });
        spent.push(Duration::ZERO);
    }
    loop {
        if out_of_time() {
            return;
        }
        // every root's own top first, then the root that used the least walk time (BFS within each root)
        let Some(i) = (0..queues.len()).filter(|&j| !queues[j].is_empty()).min_by_key(|&j| (queues[j][0].1 > 0,
                                                                                             spent[j], j))
        else {
            return;
        };
        let t0 = Instant::now();
        if let Some((path, depth)) = queues[i].pop_front() {
            let subs = list_dir(&path, depth, limits[i], &mut visited, s, results, abort, out_of_time);
            queues[i].extend(subs.into_iter().map(|p| (p, depth + 1)));
        }
        spent[i] += t0.elapsed();
    }
}

fn skip_entry(e: &fs::DirEntry) -> bool {
    let low = e.file_name().to_string_lossy().to_lowercase();
    if SKIP_NAMES.contains(&low.as_str()) {
        return true;
    }
    let Ok(ft) = e.file_type() else { return true };
    if ft.is_symlink() || !ft.is_dir() {
        return true; // every name-surrogate reparse point (symlinks, junctions, mount points)
    }
    let Ok(m) = e.metadata() else { return true };
    // hidden / system, or a cloud-only folder that listing would fetch; a hydrated placeholder is walked
    attrs(&m) & (HIDDEN | SYSTEM | CLOUD_ONLY) != 0
}

/// A real folder: no link / junction / reparse point, not cloud-only.
fn plain_dir(e: &fs::DirEntry) -> bool {
    let Ok(ft) = e.file_type() else { return false };
    if ft.is_symlink() || !ft.is_dir() {
        return false;
    }
    e.metadata().is_ok_and(|m| attrs(&m) & (REPARSE | CLOUD_ONLY) == 0)
}

fn mtime(path: &str) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

/// (bat path, mtime) for each run-*.bat in `dir` that parses (safe mode), runs `dir`'s own server.py, has no
/// missing files and passes the trust check. `out_of_time` is checked before every .bat.
fn usable_launchers(dir: &str, bats: &[String], trust: &TrustFn, out_of_time: &dyn Fn() -> bool) -> Vec<(String, f64)> {
    let here = ntpath::normcase(&ntpath::normpath(dir));
    let mut out = Vec::new();
    for name in bats {
        if out_of_time() {
            break;
        }
        let path = ntpath::join(dir, name);
        let Ok(info) = parse_safe(&path) else { continue };
        if ntpath::normcase(&ntpath::normpath(&info.strata_dir)) != here {
            continue; // launches another folder's server
        }
        if launcher_trust_problem(&info, trust).is_some() {
            continue;
        }
        out.push((ntpath::normpath(&path), mtime(&path)));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn list_dir(path: &str, depth: usize, limit: usize, visited: &mut Vec<String>, s: &Search,
            results: &Mutex<Vec<(String, Found)>>, abort: &AtomicBool, out_of_time: &dyn Fn() -> bool)
    -> Vec<String> {
    let key = ntpath::normcase(&ntpath::normpath(path));
    if visited.contains(&key) {
        return Vec::new();
    }
    visited.push(key);
    let Ok(rd) = fs::read_dir(path) else { return Vec::new() };
    let mut subdirs: Vec<String> = Vec::new();
    let mut bats: Vec<String> = Vec::new();
    let mut has_serve = false;
    for (n, entry) in rd.enumerate() {
        if n & 255 == 255 && out_of_time() {
            return Vec::new();
        }
        let Ok(e) = entry else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let low = name.to_lowercase();
        if low.starts_with("run-") && low.ends_with(".bat") {
            if let Ok(ft) = e.file_type()
                && ft.is_file()
                && !ft.is_symlink()
            {
                // an online-only .bat would be downloaded when read
                if e.metadata().is_ok_and(|m| attrs(&m) & CLOUD_ONLY == 0) {
                    bats.push(name);
                }
                continue;
            }
        }
        if low == "serve" && plain_dir(&e) {
            has_serve = true; // a link / junction named serve is never followed
        }
        if depth < limit && !skip_entry(&e) {
            subdirs.push(e.path().to_string_lossy().into_owned());
        }
    }
    if has_serve && !bats.is_empty() && !out_of_time() && plain_file(&ntpath::join(&ntpath::join(path, "serve"),
                                                                                    "server.py")) {
        bats.sort_by_key(|b| b.to_lowercase());
        let usable = usable_launchers(path, &bats, s.trust.as_ref(), out_of_time);
        if !usable.is_empty() {
            let k = key_of(path);
            let mut r = results.lock().unwrap();
            if !abort.load(Ordering::SeqCst) && !r.iter().any(|(rk, _)| *rk == k) {
                let newest = usable.iter().map(|(_, m)| *m).fold(0.0, f64::max);
                r.push((k, Found { strata_dir: ntpath::normpath(path),
                                   launchers: usable.into_iter().map(|(p, _)| p).collect(),
                                   newest_mtime: newest }));
            }
            return Vec::new(); // never descend into a qualifying folder
        }
    }
    subdirs.sort_by_key(|p| p.to_lowercase());
    subdirs
}

/// strata_finder.best_launcher: the most recently changed launcher (ties by name, A to Z); "" when none.
pub fn best_launcher(found: &Found) -> String {
    found
        .launchers
        .iter()
        .map(|p| (mtime(p), p))
        .min_by(|a, b| b.0.total_cmp(&a.0).then_with(|| {
            ntpath::basename(a.1).to_lowercase().cmp(&ntpath::basename(b.1).to_lowercase())
        }))
        .map(|(_, p)| p.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
