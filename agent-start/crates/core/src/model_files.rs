//! The .gguf files of the models folder: list them, and delete exactly one file the user picked and confirmed
//! (model_files.py).
//!
//! The models folder is a folder the user also uses, and the files in it were not made by this app, so [`delete`] is
//! the one place that removes such a file (AGENTS.md rule 5). It removes for good (no Recycle Bin) and only after
//! every check below passed, immediately before its one call that removes it:
//!
//!   1. the name ends in .gguf (any case); for a Basalt pack ([`delete_pack`]) in .basalt; for a Strata launcher
//!      whose model files are gone ([`delete_launcher`]) run-*.bat or strata-*.json
//!      (else NotGguf / NotPack / NotLauncher)
//!   2. the file's parent folder IS the models folder (realpath + normcase; no subfolder, no '..',
//!      no other drive)                                                                          else Outside
//!   3. it is still there                                                                        else Missing
//!      and is a plain regular file reached by its own path: not a symlink, not a junction or any
//!      other reparse point, and its realpath is the path itself                                 else Link
//!   4. its size and modification time are the ones the user was shown                          else Changed
//!   5. it is not marked read-only (FILE_ATTRIBUTE_READONLY)                                    else ReadOnly
//!   6. no running llama-server.exe was started with it (command line or LLAMA_ARG_* environment), none
//!      serves the folder holding it (--models-dir) and none fetches its model by itself (-hf)    else Serving
//!      a pack: no running Basalt names it ([`pack_serving`]), and it is not the pack the settings start (else
//!      Selected)
//!   7. Windows lets it go: in use by a program -> InUse, any other error -> Failed
//!
//! Every refusal is a [`ModelFileError`] (kind + one sentence for the user) and leaves every file as it was. Nothing
//! here renames, writes, recurses or expands a pattern; one call removes one file. [`delete`] returns the bytes that
//! removal freed: 0 when the file has other hard links.
//!
//! All file access goes through [`ModelFs`] (the real one is `agent_start_system::model_files::WinModelFs`; the tests
//! pass a fake), and the process facts through [`ServerProc`], so this module has no I/O of its own. `ModelFs::remove`
//! is called from [`delete`] and nowhere else in the workspace.

use std::collections::{BTreeMap, BTreeSet};

use crate::ntpath;

pub const SERVER_EXE: &str = "llama-server.exe";
/// In a serving set: a server fetches its model itself, every file counts as in use.
pub const ANY_FILE: &str = "*";
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// llama-server options whose value is a model file; any other argument that ends in .gguf is taken too.
const PATH_FLAGS: [&str; 6] = ["-m", "--model", "-mm", "--mmproj", "-md", "--model-draft"];
/// router mode: serves any model in that folder
const DIR_FLAGS: [&str; 1] = ["--models-dir"];
/// options that make llama-server download the model itself (besides -hf* and --hf-*)
const FETCH_FLAGS: [&str; 4] = ["-mu", "--model-url", "-dr", "--docker-repo"];
const ENV_FILES: [&str; 3] = ["LLAMA_ARG_MODEL", "LLAMA_ARG_MMPROJ", "LLAMA_ARG_MODEL_DRAFT"];
const ENV_DIRS: [&str; 1] = ["LLAMA_ARG_MODELS_DIR"];
const ENV_FETCH_PREFIX: &str = "LLAMA_ARG_HF";
const ENV_FETCH: [&str; 2] = ["LLAMA_ARG_MODEL_URL", "LLAMA_ARG_DOCKER_REPO"];

/// Why a delete was refused (model_files.KINDS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    NotGguf,
    Outside,
    Link,
    Missing,
    Changed,
    ReadOnly,
    Serving,
    InUse,
    Failed,
    /// Basalt packs only (no Python counterpart): not a .basalt file / the pack Basalt is set to start
    NotPack,
    Selected,
    /// neither a run-*.bat nor a strata-*.json (no Python counterpart either)
    NotLauncher,
}

impl Kind {
    /// model_files.KINDS (NotPack, Selected and NotLauncher are the Rust app's own)
    pub const ALL: [Kind; 9] = [
        Kind::NotGguf,
        Kind::Outside,
        Kind::Link,
        Kind::Missing,
        Kind::Changed,
        Kind::ReadOnly,
        Kind::Serving,
        Kind::InUse,
        Kind::Failed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::NotGguf => "not_gguf",
            Kind::Outside => "outside",
            Kind::Link => "link",
            Kind::Missing => "missing",
            Kind::Changed => "changed",
            Kind::ReadOnly => "read_only",
            Kind::Serving => "serving",
            Kind::InUse => "in_use",
            Kind::Failed => "failed",
            Kind::NotPack => "not_pack",
            Kind::Selected => "selected",
            Kind::NotLauncher => "not_launcher",
        }
    }

    fn message(self, name: &str, detail: &str) -> String {
        match self {
            Kind::NotGguf => {
                format!("{name} is not a .gguf model file from the models folder, so Agent Start did not delete it.")
            }
            Kind::Outside => format!("{name} is not directly in the models folder, so Agent Start did not delete it."),
            Kind::Link => {
                format!("{name} is a link to another place, not a plain file, so Agent Start did not delete it.")
            }
            Kind::Missing => format!("{name} is no longer in the models folder."),
            Kind::Changed => format!(
                "{name} has changed since the list was made, so it was not deleted; refresh the list and try again."
            ),
            Kind::ReadOnly => format!(
                "{name} is marked read-only, so Agent Start did not delete it; clear Read-only in its Properties first \
                 if you want it gone."
            ),
            Kind::Serving => {
                format!(
                    "{name} is the model an engine is running right now; turn the engine off first, then delete it."
                )
            }
            Kind::InUse => format!("{name} is in use by another program; close that program, then try again."),
            Kind::Failed => format!("{name} could not be deleted ({detail})."),
            Kind::NotPack => {
                format!("{name} is not a .basalt pack from the models folder, so Agent Start did not delete it.")
            }
            Kind::NotLauncher => format!("{name} is not a Strata launcher's file, so Agent Start did not delete it."),
            Kind::Selected => {
                format!("{name} is the pack Basalt is set to start; choose another pack first, then delete it.")
            }
        }
    }
}

/// One .gguf file as [`list_folder`] saw it. The confirmation shows it; [`delete`] takes this very value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelFile {
    /// absolute: the models folder's realpath joined with name
    pub path: String,
    pub name: String,
    pub size: u64,
    /// the last-write time when listed, in ns since 1970 (os.lstat st_mtime_ns)
    pub mtime_ns: i128,
}

/// A refusal: `kind`, and one plain sentence for the user that names the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFileError {
    pub kind: Kind,
    pub message: String,
}

impl std::fmt::Display for ModelFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// os.lstat of one path (the link itself is described, never followed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stat {
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    /// FILE_ATTRIBUTE_* bits
    pub attributes: u32,
    pub size: u64,
    pub mtime_ns: i128,
    /// hard links to the file's data (1 when unknown)
    pub nlink: u32,
}

/// Why an lstat failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatError {
    /// FileNotFoundError / NotADirectoryError
    NotFound,
    /// any other error, with its text
    Other(String),
}

/// Why the removal failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveError {
    /// access denied, sharing violation, mapped into a program's memory (5, 32, 1224) or any PermissionError
    InUse,
    /// marked read-only (found so on the delete handle, after the check)
    ReadOnly,
    Other(String),
}

/// The file system as model_files sees it. Paths are Windows paths (str).
pub trait ModelFs {
    /// The names directly in an existing folder (`os.scandir`), None when it cannot be read.
    fn list_dir(&self, folder: &str) -> Option<Vec<String>>;
    /// `os.lstat`
    fn lstat(&self, path: &str) -> Result<Stat, StatError>;
    /// `os.path.realpath`: absolute, every link on the way resolved; a missing tail is kept as it is.
    fn realpath(&self, path: &str) -> Option<String>;
    /// Who a file or folder is (volume serial, file index), a link on the way followed; None when unreadable.
    /// Compared in check 2, so two names that only look alike to `normcase` are never the same folder.
    fn file_id(&self, path: &str) -> Option<(u64, u64)>;
    /// Remove exactly `c.path`. Only [`delete`] can build a [`Checked`], after every check passed; the real one
    /// re-checks on the handle it deletes through (no reparse point, not read-only, the same size, time and file).
    fn remove(&self, c: &Checked) -> Result<(), RemoveError>;
}

/// A file that passed every check of [`delete`]: what the removal must find again on its own handle. Only this
/// module can make one (the private field), so no other code can ask a [`ModelFs`] to remove anything.
// a private field, not #[non_exhaustive]: that would still let the rest of this crate build one
#[allow(clippy::manual_non_exhaustive)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub path: String,
    pub size: u64,
    pub mtime_ns: i128,
    _only_delete: (),
}

/// One running process as the serving scan reads it (psutil's name, cmdline, environ, cwd).
#[derive(Debug, Clone, Default)]
pub struct ServerProc {
    pub name: String,
    /// None: the command line could not be read (the process is skipped)
    pub cmdline: Option<Vec<String>>,
    /// None: the environment could not be read (unknown: nothing added)
    pub env: Option<Vec<(String, String)>>,
    /// None: the working folder could not be read (relative paths are skipped)
    pub cwd: Option<String>,
}

fn is_gguf(name: &str) -> bool {
    name.to_lowercase().ends_with(".gguf")
}

/// What kind of model file a folder is read for; a delete takes only a file of its own kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Gguf,
    /// Basalt's one-file packs
    BasaltPack,
    /// a Strata launcher (run-*.bat) and its run config (strata-*.json)
    Launcher,
}

impl Family {
    fn has(self, name: &str) -> bool {
        match self {
            Family::Gguf => is_gguf(name),
            Family::BasaltPack => {
                let ext = crate::basalt_launch::PACK_EXT;
                name.len() > ext.len() && name.to_lowercase().ends_with(ext)
            }
            Family::Launcher => launcher_stem(name).is_some(),
        }
    }
}

/// "run-a.bat" and "strata-a.json": "a", in lower case. None: neither.
pub fn launcher_stem(name: &str) -> Option<String> {
    let n = name.to_lowercase();
    let stem = n.strip_prefix("run-").and_then(|s| s.strip_suffix(".bat"))
        .or_else(|| n.strip_prefix("strata-").and_then(|s| s.strip_suffix(".json")))?;
    (!stem.is_empty()).then(|| stem.to_string())
}

fn plain_file(st: &Stat) -> bool {
    st.is_file && !st.is_symlink && st.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

fn abs_folder(folder: &str) -> Option<&str> {
    (!folder.is_empty() && ntpath::isabs(folder)).then_some(folder)
}

// ------------------------------------------------------------------------------------------------- listing

/// The regular .gguf files directly in folder, sorted by name (casefold). Subfolders are not read; a symlink, a
/// junction or any reparse point is not listed. Never fails: an unreadable or missing folder gives nothing.
pub fn list_folder(folder: &str, fs: &dyn ModelFs) -> Vec<ModelFile> {
    list_family(Family::Gguf, folder, fs)
}

/// [`list_folder`] for one kind of model file.
pub fn list_family(family: Family, folder: &str, fs: &dyn ModelFs) -> Vec<ModelFile> {
    let Some(f) = abs_folder(folder) else { return Vec::new() };
    let Some(real) = fs.realpath(f) else { return Vec::new() };
    let Some(names) = fs.list_dir(&real) else { return Vec::new() };
    let mut out: Vec<ModelFile> = Vec::new();
    for name in names {
        if !family.has(&name) {
            continue;
        }
        let path = ntpath::join(&real, &name);
        let Ok(st) = fs.lstat(&path) else { continue };
        if plain_file(&st) {
            out.push(ModelFile { path, name, size: st.size, mtime_ns: st.mtime_ns });
        }
    }
    out.sort_by_key(|m| m.name.to_lowercase());
    out
}

// ------------------------------------------------------------------------------------------------- serving

/// -hf, -hff, -hfd, -hfv ... (`-hf[a-z]*`), --hf-*, and the URL / registry options.
fn is_fetch_flag(flag: &str) -> bool {
    FETCH_FLAGS.contains(&flag)
        || flag.starts_with("--hf-")
        || flag.strip_prefix("-hf").is_some_and(|r| r.bytes().all(|b| b.is_ascii_lowercase()))
}

/// (model files, model folders, fetches) of one command line.
pub fn scan_args(cmdline: &[String]) -> (Vec<String>, Vec<String>, bool) {
    let args: Vec<String> =
        cmdline.iter().skip(1).map(|a| crate::pyutil::py_strip(a).trim_matches('"').to_string()).collect();
    let (mut files, mut dirs, mut fetches) = (Vec::new(), Vec::new(), false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let path_flag = PATH_FLAGS.contains(&a);
        let dir_flag = DIR_FLAGS.contains(&a);
        if path_flag || dir_flag || is_fetch_flag(a) {
            if path_flag && i + 1 < args.len() {
                files.push(args[i + 1].clone());
            } else if dir_flag && i + 1 < args.len() {
                dirs.push(args[i + 1].clone());
            } else if is_fetch_flag(a) {
                fetches = true;
            }
            i += 2;
            continue;
        }
        match a.split_once('=') {
            Some((flag, value)) if DIR_FLAGS.contains(&flag) => dirs.push(value.to_string()),
            Some((flag, _)) if is_fetch_flag(flag) => fetches = true,
            Some((flag, value)) if flag.starts_with('-') && (PATH_FLAGS.contains(&flag) || is_gguf(value)) => {
                files.push(value.to_string())
            }
            _ if is_gguf(a) => files.push(a.to_string()),
            _ => {}
        }
        i += 1;
    }
    files.retain(|f| !f.is_empty());
    dirs.retain(|d| !d.is_empty());
    (files, dirs, fetches)
}

/// (model files, model folders, fetches) named by llama-server's LLAMA_ARG_* environment (names upper-cased).
pub fn scan_env(env: &BTreeMap<String, String>) -> (Vec<String>, Vec<String>, bool) {
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let files = ENV_FILES.iter().filter_map(|k| get(k)).collect();
    let dirs = ENV_DIRS.iter().filter_map(|k| get(k)).collect();
    let fetches =
        env.iter().any(|(k, v)| !v.is_empty() && (k.starts_with(ENV_FETCH_PREFIX) || ENV_FETCH.contains(&k.as_str())));
    (files, dirs, fetches)
}

fn file_key(path: &str, fs: &dyn ModelFs) -> String {
    ntpath::normcase(&fs.realpath(path).unwrap_or_else(|| path.to_string()))
}

/// A serving-set entry for 'every file in this folder (and below)': normcase(realpath()) plus a separator.
fn folder_key(path: &str, fs: &dyn ModelFs) -> String {
    format!("{}\\", file_key(path, fs).trim_end_matches(['\\', '/']))
}

/// What every running llama-server.exe may be serving, whoever started it (model_files.serving_paths):
///   * normcase(realpath()) of each model file named by its command line or LLAMA_ARG_MODEL / _MMPROJ /
///     _MODEL_DRAFT in its environment;
///   * normcase(realpath()) + '\' of each folder named by --models-dir or LLAMA_ARG_MODELS_DIR;
///   * [`ANY_FILE`] when it fetches a model by itself (-hf and the like, LLAMA_ARG_HF_*).
///
/// A relative path is resolved against that process's working folder when it was read (else skipped). An
/// environment that could not be read adds nothing; the removal itself is the backstop (error 1224).
pub fn serving_paths(procs: &[ServerProc], fs: &dyn ModelFs) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for p in procs {
        if p.name.to_lowercase() != SERVER_EXE {
            continue;
        }
        let Some(cmd) = &p.cmdline else {
            out.insert(ANY_FILE.to_string()); // a server whose command line cannot be read may serve any file
            continue;
        };
        let (mut files, mut dirs, mut fetches) = scan_args(cmd);
        let env: BTreeMap<String, String> =
            p.env.iter().flatten().map(|(k, v)| (k.to_uppercase(), v.clone())).collect();
        let (ef, ed, efetch) = scan_env(&env);
        files.extend(ef);
        dirs.extend(ed);
        fetches |= efetch;
        let cwd = p.cwd.as_deref().filter(|c| !c.is_empty());
        // What cannot be read is not guessed away (stricter than Python, which skips it): a server whose model is
        // not on its command line takes it from its environment, and a relative path without the server's working
        // folder could be any file of that name - while such a server runs, every file counts as in use.
        let no_source = files.is_empty() && dirs.is_empty() && !fetches;
        let relative_unknown = cwd.is_none() && files.iter().chain(dirs.iter()).any(|f| !ntpath::isabs(f));
        if fetches || (p.env.is_none() && no_source) || relative_unknown {
            out.insert(ANY_FILE.to_string());
        }
        let entries = files.iter().map(|f| (f, false)).chain(dirs.iter().map(|d| (d, true)));
        for (raw, is_dir) in entries {
            let raw = if ntpath::isabs(raw) {
                raw.clone()
            } else {
                let Some(c) = cwd else { continue };
                ntpath::join(c, raw)
            };
            out.insert(if is_dir { folder_key(&raw, fs) } else { file_key(&raw, fs) });
        }
    }
    out
}

/// What every running Basalt may be serving, whoever started it: the .basalt files named on the command line of each
/// basalt*.exe and of each python that runs Basalt's server (`-m serve.server`; it stays while the model is
/// unloaded). One whose command line cannot be read, names no pack, or names it by a relative path may serve any
/// pack: [`ANY_FILE`].
pub fn pack_serving(procs: &[ServerProc], fs: &dyn ModelFs) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for p in procs {
        let name = p.name.to_lowercase();
        let engine = name.starts_with("basalt") && name.ends_with(".exe");
        let Some(cmd) = &p.cmdline else {
            if engine {
                out.insert(ANY_FILE.to_string());
            }
            continue;
        };
        let server = name.starts_with("python") && cmd.iter().any(|a| a == "serve.server");
        if !engine && !server {
            continue;
        }
        let mut named = false;
        for a in cmd {
            let v = if a.starts_with('-') { a.split_once('=').map_or("", |(_, v)| v) } else { a.as_str() };
            let v = v.trim().trim_matches('"');
            if !v.to_lowercase().ends_with(crate::basalt_launch::PACK_EXT) {
                continue;
            }
            named = true;
            out.insert(if ntpath::isabs(v) { file_key(v, fs) } else { ANY_FILE.to_string() });
        }
        if !named {
            out.insert(ANY_FILE.to_string());
        }
    }
    out
}

/// Is path in use according to a serving set (already normcase'd): [`ANY_FILE`], the file itself, or a folder entry
/// (ending in a separator) that holds it. path is compared as given and as realpath.
pub fn is_served(path: &str, keys: &BTreeSet<String>, fs: &dyn ModelFs) -> bool {
    if keys.contains(ANY_FILE) {
        return true;
    }
    let mut cands = vec![ntpath::normcase(path)];
    if let Some(r) = fs.realpath(path) {
        cands.push(ntpath::normcase(&r));
    }
    if cands.iter().any(|c| keys.contains(c)) {
        return true;
    }
    let folders: Vec<&String> = keys.iter().filter(|k| k.ends_with(['\\', '/'])).collect();
    cands.iter().any(|c| folders.iter().any(|f| c.starts_with(f.as_str())))
}

// ------------------------------------------------------------------------------------------------- delete

/// The file's name for a message: printable characters only, at most 200.
pub fn label(file: &ModelFile) -> String {
    let mut name = file.name.clone();
    if name.is_empty() {
        name = ntpath::basename(&file.path).to_string();
    }
    let name: String = name.chars().filter(|&c| printable(c)).take(200).collect();
    if name.is_empty() { "This file".into() } else { name }
}

/// str.isprintable for the characters that matter in a sentence: no controls, no line / paragraph separators and
/// none of the invisible format characters that reorder or hide text (bidi overrides, zero-width, soft hyphen).
fn printable(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E000}'..='\u{F8FF}'
            | '\u{E0000}'..='\u{E007F}' | '\u{F0000}'..='\u{10FFFF}')
        && !(c.is_whitespace() && c != ' ')
}

fn refuse(kind: Kind, name: &str, detail: &str) -> ModelFileError {
    eprintln!("model_files: did not delete {name} ({})", kind.as_str());
    ModelFileError { kind, message: kind.message(name, detail) }
}

/// The serving set as given (already serving_paths format, or plain paths) made into normcase(realpath()) keys.
fn serving_keys(serving: &BTreeSet<String>, fs: &dyn ModelFs) -> BTreeSet<String> {
    serving
        .iter()
        .map(|p| {
            if p == ANY_FILE {
                ANY_FILE.to_string()
            } else if p.ends_with(['\\', '/']) {
                folder_key(p, fs)
            } else {
                file_key(p, fs)
            }
        })
        .collect()
}

/// '.', '..', '?' as path segments: the '..' spellings and the \\?\ and \\.\ device prefixes.
fn has_bad_segment(path: &str) -> bool {
    path.split(['\\', '/']).filter(|s| !s.is_empty()).any(|s| matches!(s, "." | ".." | "?"))
}

/// Delete `file.path` for good and return the bytes freed. `file` is the very ModelFile the confirmation showed;
/// `serving` is [`serving_paths`] taken just before. Refuses, leaving everything as it was, unless every check in the
/// module doc passes; then exactly this one file is removed.
pub fn delete(
    file: &ModelFile,
    folder: &str,
    serving: &BTreeSet<String>,
    fs: &dyn ModelFs,
) -> Result<u64, ModelFileError> {
    delete_family(Family::Gguf, file, folder, serving, &BTreeSet::new(), fs)
}

/// Every check of [`delete`] and nothing else: would it remove `file` now? Nothing is changed; the delete checks all
/// of it again.
pub fn check(
    file: &ModelFile,
    folder: &str,
    serving: &BTreeSet<String>,
    fs: &dyn ModelFs,
) -> Result<(), ModelFileError> {
    check_family(Family::Gguf, file, folder, serving, &BTreeSet::new(), fs).map(|_| ())
}

/// [`delete`] for a Basalt pack: the same checks, with `serving` from [`pack_serving`], and never a pack in
/// `selected` (the paths the settings start Basalt with).
pub fn delete_pack(
    file: &ModelFile,
    folder: &str,
    serving: &BTreeSet<String>,
    selected: &BTreeSet<String>,
    fs: &dyn ModelFs,
) -> Result<u64, ModelFileError> {
    delete_family(Family::BasaltPack, file, folder, serving, selected, fs)
}

/// [`delete`] for a file of a Strata launcher whose model files are gone: the same checks. No engine is asked for by
/// name here: `strata_delete`, the only caller, lets nothing go while a Strata runs.
pub fn delete_launcher(file: &ModelFile, folder: &str, fs: &dyn ModelFs) -> Result<u64, ModelFileError> {
    delete_family(Family::Launcher, file, folder, &BTreeSet::new(), &BTreeSet::new(), fs)
}

/// Every check of [`delete_launcher`] and nothing else.
pub fn check_launcher(file: &ModelFile, folder: &str, fs: &dyn ModelFs) -> Result<(), ModelFileError> {
    check_family(Family::Launcher, file, folder, &BTreeSet::new(), &BTreeSet::new(), fs).map(|_| ())
}

/// Checks 1 to 6 of the module doc: the file as it is on disk when every one passed.
fn check_family(
    family: Family,
    file: &ModelFile,
    folder: &str,
    serving: &BTreeSet<String>,
    selected: &BTreeSet<String>,
    fs: &dyn ModelFs,
) -> Result<Stat, ModelFileError> {
    let name = label(file);
    let path = file.path.as_str();

    // 1. a .gguf (or .basalt) name, and the name the user saw is the file that would go
    if file.name.contains(':') || !family.has(&file.name) || ntpath::basename(path) != file.name {
        let kind = match family {
            Family::Gguf => Kind::NotGguf,
            Family::BasaltPack => Kind::NotPack,
            Family::Launcher => Kind::NotLauncher,
        };
        return Err(refuse(kind, &name, ""));
    }

    // 2. directly in the models folder
    let ok = match abs_folder(folder) {
        Some(f) if ntpath::isabs(path) && !has_bad_segment(path) => {
            let parent = ntpath::dirname(path);
            match (fs.realpath(&parent), fs.realpath(f)) {
                (Some(p), Some(want)) => {
                    // the text AND the identity: normcase is looser than NTFS (U+212A KELVIN SIGN lowers to 'k')
                    ntpath::normcase(&p) == ntpath::normcase(&want)
                        && fs.file_id(&parent).is_some_and(|a| fs.file_id(f) == Some(a))
                }
                _ => false,
            }
        }
        _ => false,
    };
    if !ok {
        return Err(refuse(Kind::Outside, &name, ""));
    }

    // 3. still there, a plain regular file, reached by its own path
    let st = match fs.lstat(path) {
        Ok(st) => st,
        Err(StatError::NotFound) => return Err(refuse(Kind::Missing, &name, "")),
        Err(StatError::Other(e)) => return Err(refuse(Kind::Failed, &name, &e)),
    };
    if !plain_file(&st) {
        return Err(refuse(Kind::Link, &name, ""));
    }
    let same = fs.realpath(path).is_some_and(|r| ntpath::normcase(&r) == ntpath::normcase(path));
    if !same {
        return Err(refuse(Kind::Link, &name, ""));
    }

    // 4. the file the user confirmed, not one put there since
    if st.size != file.size || st.mtime_ns != file.mtime_ns {
        return Err(refuse(Kind::Changed, &name, ""));
    }

    // 5. not marked read-only (Windows would refuse with access denied, which reads like "in use")
    if st.attributes & FILE_ATTRIBUTE_READONLY != 0 {
        return Err(refuse(Kind::ReadOnly, &name, ""));
    }

    // 6. no engine serves it
    if is_served(path, &serving_keys(serving, fs), fs) {
        return Err(refuse(Kind::Serving, &name, ""));
    }
    if is_served(path, &serving_keys(selected, fs), fs) {
        return Err(refuse(Kind::Selected, &name, ""));
    }
    Ok(st)
}

fn delete_family(
    family: Family,
    file: &ModelFile,
    folder: &str,
    serving: &BTreeSet<String>,
    selected: &BTreeSet<String>,
    fs: &dyn ModelFs,
) -> Result<u64, ModelFileError> {
    let st = check_family(family, file, folder, serving, selected, fs)?;
    let (name, path) = (label(file), file.path.as_str());

    // 7. the one removal
    let checked = Checked { path: path.to_string(), size: st.size, mtime_ns: st.mtime_ns, _only_delete: () };
    match fs.remove(&checked) {
        Ok(()) => {}
        Err(RemoveError::InUse) => return Err(refuse(Kind::InUse, &name, "")),
        Err(RemoveError::ReadOnly) => return Err(refuse(Kind::ReadOnly, &name, "")),
        Err(RemoveError::Other(e)) => return Err(refuse(Kind::Failed, &name, &e)),
    }
    if st.nlink > 1 {
        // other names keep the data: nothing was freed
        eprintln!("model_files: deleted {name} ({} bytes, {} other hard links keep the data: 0 bytes freed)", st.size,
            st.nlink - 1);
        return Ok(0);
    }
    eprintln!("model_files: deleted {name} ({} bytes)", st.size);
    Ok(st.size)
}

#[cfg(test)]
pub(crate) mod tests;
