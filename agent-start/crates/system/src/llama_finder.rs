//! The whole-PC search of `llama_finder.py`: llama-server.exe builds and .gguf models. Bounded, read-only, never
//! fails. What counts and how builds are ranked is `agent_start_core::llama_finder`; this is the walk.
//!
//! The safety rules, as Python's:
//! * Folders are listed only (read_dir). Never follows symlinks, junctions or other name-surrogate reparse points;
//!   skips hidden / system and cloud-only (online-only OneDrive) folders, and the noisy trees of
//!   core::llama_finder::SKIP_NAMES. "Program Files" is entered only to reach direct children named "*llama*".
//! * Inside a Hugging Face cache (snapshots\<hash>\x.gguf are file links into blobs\) - and only there - a file
//!   link is resolved: its target is read as text first (a link to a share is dropped before anything could reach
//!   that server), must stay on a local fixed drive (hf_download::path_stays_local) and is reported once.
//! * Roots off a local fixed drive (UNC, mapped or redirected folders) are dropped without being touched.
//! * The only file ever opened is a .gguf candidate, for its first 4 bytes (the GGUF magic). Nothing is run.
//! * Bounded by depth, by a number of folders listed, by a time budget and by a stop flag. All roots share the
//!   walk fairly (the next listing goes to the root that used the least time). The walk runs on its own thread:
//!   one blocking call cannot hold the caller past the budget (+0.25 s); what was found so far is returned.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::llama_finder::{self as lf, Build, Source};
use agent_start_core::llama_models::{self, Model};
use agent_start_core::ntpath;

use crate::hf_download::{is_local_fixed_path, path_stays_local};

const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const REPARSE: u32 = 0x400;
const CLOUD_ONLY: u32 = 0x1000 | 0x40000 | 0x400000;
const GRACE: Duration = Duration::from_millis(250);

/// What to search and how long.
#[derive(Clone)]
pub struct Search {
    /// None: default_roots() (Downloads, Desktop, Documents, home, every fixed drive root).
    pub roots: Option<Vec<String>>,
    /// folders the user already used (the models folder): searched first, two levels deep
    pub extra_dirs: Vec<String>,
    /// the environment the explicit roots (winget, PATH, model caches) and has_nvidia are read from
    pub env: Vec<(String, String)>,
    pub budget: Duration,
    pub max_depth: usize,
    pub max_dirs: usize,
    pub min_bytes: u64,
}

impl Search {
    /// The app's search: this process's environment, the default roots, Python's limits.
    pub fn whole_pc(extra_dirs: Vec<String>) -> Self {
        Self {
            roots: None,
            extra_dirs,
            env: std::env::vars().collect(),
            budget: Duration::from_secs_f64(lf::DEFAULT_BUDGET_S),
            max_depth: lf::DEFAULT_MAX_DEPTH,
            max_dirs: lf::DEFAULT_MAX_DIRS,
            min_bytes: lf::MIN_MODEL_BYTES,
        }
    }
}

/// What was found: builds best first, models by name.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub builds: Vec<Build>,
    pub models: Vec<Model>,
}

#[derive(Clone)]
struct Root {
    path: String,
    depth: usize,
    source: Source,
    hf: bool,
}

#[derive(Default)]
struct Shared {
    builds: Vec<(String, Build)>,
    models: Vec<(String, Model)>,
}

/// find_all: builds and models in ONE walk. Never fails; returns what was found within the budget.
pub fn find_all(search: &Search, stop: &Arc<AtomicBool>) -> Found {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let abort = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + search.budget;
    let worker = {
        let (shared, abort, stop, s) = (shared.clone(), abort.clone(), stop.clone(), search.clone());
        std::thread::Builder::new().name("llama-finder".into()).spawn(move || {
            let out_of_time =
                || Instant::now() >= deadline || abort.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst);
            let mut plan = model_plan(&s);
            plan.extend(build_plan(&s.env));
            let user_roots = s.roots.clone().unwrap_or_else(default_roots);
            for r in user_roots {
                let depth = if lf::is_drive_root(&r) { s.max_depth.min(lf::DRIVE_ROOT_MAX_DEPTH) } else { s.max_depth };
                plan.push(Root { path: r, depth, source: Source::Folder, hf: false });
            }
            walk(plan, &s, &shared, &out_of_time);
        })
    };
    if let Ok(handle) = worker {
        let hard_stop = deadline + GRACE;
        while !handle.is_finished() && Instant::now() < hard_stop && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // a worker still blocked in one call is left to notice the abort; its later finds are dropped
    }
    abort.store(true, Ordering::SeqCst);
    let got = shared.lock().map(|g| (g.builds.clone(), g.models.clone())).unwrap_or_default();
    // a build first seen from a model root is attributed by what it is, not by that root
    let winget: Vec<String> = winget_dirs(&search.env).iter().map(|d| key_of(d)).collect();
    let path: Vec<String> = lf::path_dirs(&search.env).iter().map(|d| ntpath::normcase(d)).collect();
    let mut builds: Vec<Build> = got
        .0
        .into_iter()
        .map(|(_, mut b)| {
            if winget.contains(&key_of(&b.folder)) {
                b.source = Source::Winget;
            } else if path.contains(&ntpath::normcase(&b.folder)) {
                b.source = Source::Path;
            }
            b
        })
        .collect();
    builds.sort_by_key(|b| b.program.to_lowercase());
    let nvidia = lf::has_nvidia(&search.env, &|p| std::path::Path::new(p).is_file());
    let mut models: Vec<Model> = got.1.into_iter().map(|(_, m)| m).collect();
    models.sort_by_key(|m| (m.name.to_lowercase(), m.size_bytes, m.path.to_lowercase()));
    Found { builds: lf::rank_builds(builds, nvidia), models }
}

fn key_of(path: &str) -> String {
    ntpath::normcase(&crate::model_files::realpath(path).unwrap_or_else(|| ntpath::normpath(path)))
}

fn is_file_link(ft: &fs::FileType) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::FileTypeExt::is_symlink_file(ft)
    }
    #[cfg(not(windows))]
    {
        ft.is_symlink()
    }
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

// ------------------------------------------------------------------------------------------- roots
fn build_plan(env: &[(String, String)]) -> Vec<Root> {
    let mut plan: Vec<Root> = winget_dirs(env)
        .into_iter()
        .map(|d| Root { path: d, depth: lf::EXPLICIT_DEPTH, source: Source::Winget, hf: false })
        .collect();
    plan.extend(lf::path_dirs(env).into_iter().map(|d| Root { path: d, depth: 0, source: Source::Path, hf: false }));
    plan
}

fn model_plan(s: &Search) -> Vec<Root> {
    let mut plan: Vec<Root> = s
        .extra_dirs
        .iter()
        .map(|d| Root { path: d.clone(), depth: lf::EXTRA_DEPTH, source: Source::Folder, hf: false })
        .collect();
    plan.extend(
        lf::model_cache_dirs(&s.env)
            .into_iter()
            .map(|(d, hf)| Root { path: d, depth: lf::EXPLICIT_DEPTH, source: Source::Folder, hf }),
    );
    plan
}

/// The ggml.llamacpp_* package folders of winget. Lists only the Packages folders.
fn winget_dirs(env: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for base in lf::winget_bases(env) {
        if !local_root(&base) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&base) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with(lf::WINGET_PREFIX) && walkable(&e, false) {
                let p = ntpath::normpath(&e.path().to_string_lossy());
                if !out.iter().any(|o| ntpath::normcase(o) == ntpath::normcase(&p)) {
                    out.push(p);
                }
            }
        }
    }
    out.sort_by_key(|p| p.to_lowercase());
    out
}

/// May `path` be walked? Absolute, on a local fixed drive (string check + GetDriveTypeW), and - when it is itself a
/// link - pointing at a local fixed-drive path (the link is read as text; its target is never opened).
pub fn local_root(path: &str) -> bool {
    if path.is_empty() || !ntpath::isabs(path) {
        return false;
    }
    let p = ntpath::normpath(path);
    // the path itself and every link on the way to it (and theirs) stay on a local fixed drive
    if !is_local_fixed_path(&p) || !path_stays_local(&p) {
        return false;
    }
    let Ok(m) = fs::symlink_metadata(&p) else { return false };
    if m.file_type().is_symlink() {
        return link_target(&p).is_some_and(|t| is_local_fixed_path(&t));
    }
    true
}

/// A link's target as text, \\?\ removed, made absolute against the link's folder.
fn link_target(path: &str) -> Option<String> {
    let t = fs::read_link(path).ok()?.to_string_lossy().into_owned();
    let t = match t.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') && rest.as_bytes()[0].is_ascii_alphabetic() => rest.into(),
        _ => t,
    };
    let t = if ntpath::isabs(&t) { t } else { ntpath::join(&ntpath::dirname(path), &t) };
    Some(ntpath::normpath(&t))
}

#[cfg(windows)]
pub(crate) fn known_folder(id: &windows::core::GUID) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: SHGetKnownFolderPath allocates the returned string; it is copied, then freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

#[cfg(windows)]
fn fixed_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows::core::PCWSTR;
    // SAFETY: plain Win32 calls; the root strings are NUL-terminated and outlive each call.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|root| {
            let w: Vec<u16> = root.encode_utf16().chain([0]).collect();
            unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) == 3 }
        })
        .collect()
}

/// Downloads, Desktop, Documents (their real locations), home, every fixed drive root: deduplicated, existing
/// folders on local fixed drives only, in that order.
pub fn default_roots() -> Vec<String> {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let mut cands: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads};
        let known =
            [("Downloads", FOLDERID_Downloads), ("Desktop", FOLDERID_Desktop), ("Documents", FOLDERID_Documents)];
        for (name, id) in known {
            cands.push(known_folder(&id).unwrap_or_else(|| ntpath::join(&home, name)));
        }
    }
    cands.push(home);
    #[cfg(windows)]
    cands.extend(fixed_drives());
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for p in cands {
        if p.is_empty() || !local_root(&p) || !std::path::Path::new(&p).is_dir() {
            continue;
        }
        let k = key_of(&p);
        if !seen.contains(&k) {
            seen.push(k);
            out.push(if lf::is_drive_root(&p) { p } else { ntpath::normpath(&p) });
        }
    }
    out
}

// ------------------------------------------------------------------------------------------- the walk
fn walk(plan: Vec<Root>, s: &Search, shared: &Mutex<Shared>, out_of_time: &dyn Fn() -> bool) {
    let mut visited: HashMap<String, usize> = HashMap::new();
    let mut queues: Vec<VecDeque<(String, usize, bool)>> = Vec::new();
    let mut owners: Vec<Root> = Vec::new();
    let mut spent: Vec<Duration> = Vec::new();
    for root in plan {
        if out_of_time() {
            return;
        }
        if !local_root(&root.path) || !std::path::Path::new(&root.path).is_dir() {
            continue;
        }
        let start = if lf::is_drive_root(&root.path) { root.path.clone() } else { ntpath::normpath(&root.path) };
        queues.push(VecDeque::from([(start.clone(), 0, false)]));
        owners.push(Root { path: start, ..root });
        spent.push(Duration::ZERO);
    }
    let mut dirs = 0usize;
    loop {
        if out_of_time() || dirs >= s.max_dirs {
            return;
        }
        // the root whose next folder is its own top (not yet started) goes first, then the least time used
        let Some(i) = (0..queues.len())
            .filter(|&j| !queues[j].is_empty())
            .min_by_key(|&j| (queues[j][0].1 > 0, spent[j], j))
        else {
            return;
        };
        let t0 = Instant::now();
        if let Some((path, d, llama_only)) = queues[i].pop_front() {
            let subs = list_dir(&path, d, &owners[i], llama_only, &mut visited, &mut dirs, s, shared, out_of_time);
            queues[i].extend(subs.into_iter().map(|(p, lo)| (p, d + 1, lo)));
        }
        spent[i] += t0.elapsed();
    }
}

/// A folder that may be entered: a real folder (no link, junction or other name-surrogate), not hidden / system /
/// cloud-only, not a skip-list name. `program_files`: the "Program Files" step, where the name rule is not applied
/// but every reparse point is refused.
fn walkable(e: &fs::DirEntry, program_files: bool) -> bool {
    let name = e.file_name().to_string_lossy().into_owned();
    if !program_files && lf::skip_name(&name) {
        return false;
    }
    let Ok(ft) = e.file_type() else { return false };
    if ft.is_symlink() || !ft.is_dir() {
        return false; // is_symlink: every name-surrogate reparse point (symlinks, junctions, mount points)
    }
    let Ok(m) = e.metadata() else { return false }; // from the listing: no link followed
    let a = attrs(&m);
    if program_files {
        return a & (SYSTEM | CLOUD_ONLY | REPARSE) == 0;
    }
    // a hydrated cloud placeholder (a reparse point that is no name surrogate) is walked, as in Python
    a & (HIDDEN | SYSTEM | CLOUD_ONLY) == 0
}

#[allow(clippy::too_many_arguments)]
fn list_dir(
    path: &str,
    depth: usize,
    root: &Root,
    llama_only: bool,
    visited: &mut HashMap<String, usize>,
    dirs: &mut usize,
    s: &Search,
    shared: &Mutex<Shared>,
    out_of_time: &dyn Fn() -> bool,
) -> Vec<(String, bool)> {
    let key = ntpath::normcase(&ntpath::normpath(path));
    let remaining = root.depth.saturating_sub(depth);
    if visited.get(&key).is_some_and(|r| *r >= remaining) {
        return Vec::new();
    }
    let first_visit = !visited.contains_key(&key);
    visited.insert(key, remaining);
    *dirs += 1;
    let Ok(rd) = fs::read_dir(path) else { return Vec::new() };
    let mut subdirs: Vec<(String, bool)> = Vec::new();
    let mut files: Vec<(String, fs::DirEntry)> = Vec::new();
    let mut links: Vec<(String, fs::DirEntry)> = Vec::new();
    for (n, entry) in rd.enumerate() {
        if n & 255 == 255 && out_of_time() {
            return Vec::new();
        }
        let Ok(e) = entry else { continue };
        let low = e.file_name().to_string_lossy().to_lowercase();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            if root.hf && low.ends_with(".gguf") && !llama_only && is_file_link(&ft) {
                links.push((low, e));
            }
            continue;
        }
        if ft.is_file() {
            if !llama_only {
                files.push((low, e));
            }
            continue;
        }
        if depth >= root.depth || (llama_only && !low.contains("llama")) {
            continue;
        }
        if lf::PROGRAM_FILES.contains(&low.as_str()) && !llama_only {
            if walkable(&e, true) {
                subdirs.push((e.path().to_string_lossy().into_owned(), true));
            }
            continue;
        }
        if walkable(&e, false) {
            subdirs.push((e.path().to_string_lossy().into_owned(), false));
        }
    }
    if first_visit {
        let names: Vec<String> = files.iter().map(|(n, _)| n.clone()).collect();
        if lf::is_build_folder(&names) {
            record_build(path, &names, &files, root, shared);
        }
        if !files.is_empty() || !links.is_empty() {
            record_models(&files, &links, s, shared, out_of_time);
        }
    }
    subdirs.sort_by_key(|(p, _)| p.to_lowercase());
    subdirs
}

fn record_build(path: &str, names: &[String], files: &[(String, fs::DirEntry)], root: &Root, shared: &Mutex<Shared>) {
    let Some((_, exe)) = files.iter().find(|(n, _)| n == lf::SERVER_EXE) else { return };
    if exe.metadata().map_or(true, |m| attrs(&m) & CLOUD_ONLY != 0) {
        return;
    }
    let folder = ntpath::normpath(path);
    let program = ntpath::normpath(&exe.path().to_string_lossy());
    let b = Build {
        program: program.clone(),
        folder: folder.clone(),
        backends: lf::backends_of(names),
        build: lf::folder_build(&folder, names),
        source: root.source,
    };
    let k = key_of(&program);
    if let Ok(mut g) = shared.lock()
        && !g.builds.iter().any(|(x, _)| *x == k)
    {
        g.builds.push((k, b));
    }
}

/// The first 4 bytes are b"GGUF" (the only read of a model file).
fn has_magic(path: &str) -> bool {
    let mut buf = [0u8; 4];
    fs::File::open(path).and_then(|mut f| f.read_exact(&mut buf)).is_ok() && &buf == b"GGUF"
}

/// The real file a Hugging Face snapshot link names, when it and every link on the way stay on a local fixed drive
/// and it is a plain file one hop away.
fn hf_link_file(link: &str) -> Option<String> {
    let target = link_target(link)?;
    if !is_local_fixed_path(&target) || !path_stays_local(&target) {
        return None;
    }
    if fs::symlink_metadata(&target).ok()?.file_type().is_symlink() {
        return None;
    }
    let real = crate::model_files::realpath(&target)?;
    if !is_local_fixed_path(&real) || fs::symlink_metadata(&real).ok()?.file_type().is_symlink() {
        return None;
    }
    Some(real)
}

fn split_key(low: &str) -> Option<(String, String)> {
    let (stem, part) = llama_models::model_name(low);
    // the "-of-NNNNN" count: the last 5 characters before ".gguf"
    part.map(|_| (stem, low[low.len() - 10..low.len() - 5].to_string()))
}

fn record_models(
    files: &[(String, fs::DirEntry)],
    links: &[(String, fs::DirEntry)],
    s: &Search,
    shared: &Mutex<Shared>,
    out_of_time: &dyn Fn() -> bool,
) {
    // candidates: (low name, path shown, real file, size)
    let mut cands: Vec<(String, String, String, u64)> = Vec::new();
    for (low, e) in files {
        if !low.ends_with(".gguf") || lf::excluded_name(low) {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        if attrs(&m) & CLOUD_ONLY != 0 {
            continue;
        }
        let p = ntpath::normpath(&e.path().to_string_lossy());
        cands.push((low.clone(), p.clone(), p, m.len()));
    }
    for (low, e) in links {
        if lf::excluded_name(low) || cands.iter().any(|c| c.0 == *low) {
            continue;
        }
        let shown = ntpath::normpath(&e.path().to_string_lossy());
        let Some(real) = hf_link_file(&shown) else { continue };
        let Ok(m) = fs::metadata(&real) else { continue };
        if !m.is_file() || attrs(&m) & CLOUD_ONLY != 0 {
            continue;
        }
        cands.push((low.clone(), shown, real, m.len()));
    }
    for (low, shown, real, size) in &cands {
        if out_of_time() {
            return;
        }
        let (name, part) = llama_models::model_name(&ntpath::basename(shown));
        if part.is_some_and(|p| p != 1) {
            continue;
        }
        // a split model: the first part stands for the whole model (size = the parts of the same count here)
        let size = match split_key(low) {
            Some(k) => cands.iter().filter(|c| split_key(&c.0).as_ref() == Some(&k)).map(|c| c.3).sum(),
            None => *size,
        };
        if size < s.min_bytes {
            continue;
        }
        let k = key_of(real);
        if shared.lock().map_or(true, |g| g.models.iter().any(|(x, _)| *x == k)) {
            continue;
        }
        if !has_magic(real) {
            continue;
        }
        let model = Model { path: shown.clone(), name, size_bytes: size, folder: ntpath::dirname(shown) };
        if let Ok(mut g) = shared.lock()
            && !g.models.iter().any(|(x, _)| *x == k)
        {
            g.models.push((k, model));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp tree only: the real disk, the real PATH and the real model caches are never searched here.
    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("as-llama-finder-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn gguf(path: &std::path::Path, n: u64) {
        use std::io::Write;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::File::create(path).unwrap();
        f.write_all(b"GGUF").unwrap();
        f.set_len(n).unwrap(); // sparse: nothing large is written
    }

    fn touch(path: &std::path::Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    fn search(root: &std::path::Path, env: Vec<(String, String)>) -> Search {
        Search {
            roots: Some(vec![root.to_string_lossy().into_owned()]),
            extra_dirs: Vec::new(),
            env,
            budget: Duration::from_secs(5),
            max_depth: 4,
            max_dirs: 1000,
            min_bytes: lf::MIN_MODEL_BYTES,
        }
    }

    const BIG: u64 = 150 * 1024 * 1024;

    #[test]
    fn finds_builds_and_models_in_a_temp_tree() {
        let d = tmp("tree");
        // a CUDA build and a Vulkan one; a lone llama-server.exe is not a build
        touch(&d.join(r"tools\llama-b5000-cuda\llama-server.exe"));
        touch(&d.join(r"tools\llama-b5000-cuda\ggml.dll"));
        touch(&d.join(r"tools\llama-b5000-cuda\ggml-cuda.dll"));
        touch(&d.join(r"tools\vk\llama-server.exe"));
        touch(&d.join(r"tools\vk\llama.dll"));
        touch(&d.join(r"tools\vk\ggml-vulkan.dll"));
        touch(&d.join(r"tools\fake\llama-server.exe"));
        // models: one plain, one split in two, a projector, a small one, one without the magic
        gguf(&d.join(r"models\Big-Q4.gguf"), BIG);
        gguf(&d.join(r"models\split\S-00001-of-00002.gguf"), 60 << 20);
        gguf(&d.join(r"models\split\S-00002-of-00002.gguf"), 60 << 20);
        gguf(&d.join(r"models\mmproj-Big.gguf"), BIG);
        gguf(&d.join(r"models\tiny.gguf"), 1024);
        fs::write(d.join(r"models\nomagic.gguf"), vec![0u8; 16]).unwrap();
        // skipped trees: node_modules and a .git folder are never entered
        gguf(&d.join(r"node_modules\hidden.gguf"), BIG);
        gguf(&d.join(r".git\x.gguf"), BIG);
        // too deep for max_depth 4: the folder e is at depth 5 and is never listed
        gguf(&d.join(r"a\b\c\d\e\deep.gguf"), BIG);
        gguf(&d.join(r"a\b\c\d\Ok-deep.gguf"), BIG);
        let stop = Arc::new(AtomicBool::new(false));
        let found = find_all(&search(&d, Vec::new()), &stop);
        let names: Vec<&str> = found.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["Big-Q4", "Ok-deep", "S"]);
        assert_eq!(found.models[2].size_bytes, 120 << 20);
        assert_eq!(found.builds.len(), 2, "{:?}", found.builds);
        // no SystemRoot in this env: not an NVIDIA PC, so Vulkan ranks first
        assert_eq!(found.builds[0].backend(), "vulkan");
        assert_eq!(found.builds[1].build.as_deref(), Some("b5000"));
        assert!(found.builds.iter().all(|b| b.source == Source::Folder));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn program_files_only_reaches_llama_folders() {
        let d = tmp("pf");
        touch(&d.join(r"Program Files\llama.cpp\llama-server.exe"));
        touch(&d.join(r"Program Files\llama.cpp\ggml.dll"));
        touch(&d.join(r"Program Files\Other\llama-server.exe"));
        touch(&d.join(r"Program Files\Other\ggml.dll"));
        gguf(&d.join(r"Program Files\model.gguf"), BIG);
        let found = find_all(&search(&d, Vec::new()), &Arc::new(AtomicBool::new(false)));
        assert_eq!(found.builds.len(), 1);
        assert!(found.builds[0].folder.ends_with(r"Program Files\llama.cpp"));
        assert!(found.models.is_empty(), "files directly in Program Files are not looked at");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn explicit_roots_come_from_the_environment() {
        let d = tmp("env");
        let walked = d.join("walked");
        fs::create_dir_all(&walked).unwrap();
        // a PATH folder is listed, not walked: its subfolder's build is not found
        touch(&d.join(r"onpath\llama-server.exe"));
        touch(&d.join(r"onpath\ggml.dll"));
        touch(&d.join(r"onpath\sub\llama-server.exe"));
        touch(&d.join(r"onpath\sub\ggml.dll"));
        // winget package folder, and an LM Studio models folder under USERPROFILE
        touch(&d.join(r"lad\Microsoft\WinGet\Packages\ggml.llamacpp_x\llama-server.exe"));
        touch(&d.join(r"lad\Microsoft\WinGet\Packages\ggml.llamacpp_x\ggml.dll"));
        gguf(&d.join(r"home\.lmstudio\models\o\r\M.gguf"), BIG);
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let env = vec![
            ("PATH".to_string(), s(&d.join("onpath"))),
            ("LOCALAPPDATA".to_string(), s(&d.join("lad"))),
            ("USERPROFILE".to_string(), s(&d.join("home"))),
        ];
        let found = find_all(&search(&walked, env), &Arc::new(AtomicBool::new(false)));
        let srcs: Vec<Source> = found.builds.iter().map(|b| b.source).collect();
        assert_eq!(found.builds.len(), 2, "{:?}", found.builds);
        assert!(srcs.contains(&Source::Winget) && srcs.contains(&Source::Path));
        assert_eq!(found.models.len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_set_stop_flag_returns_at_once() {
        let d = tmp("stop");
        gguf(&d.join("m.gguf"), BIG);
        let t0 = Instant::now();
        let found = find_all(&search(&d, Vec::new()), &Arc::new(AtomicBool::new(true)));
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert!(found.models.len() <= 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn roots_off_a_local_drive_are_dropped_untouched() {
        assert!(!local_root(r"\\server\share\models"));
        assert!(!local_root("relative"));
        assert!(!local_root(""));
    }
}
