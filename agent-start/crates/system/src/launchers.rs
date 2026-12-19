//! What the model menu reads from the PC: the Strata launcher files (run-*.bat, parsed by core::launcher_bat, never
//! run), the run config a launcher names (for its context / vision controls), and the .gguf models of the models
//! folder for llama.cpp. Read only: nothing here writes, starts or ends anything.

use std::io::Read;
use std::path::Path;

use agent_start_core::launcher_bat::{self, BatFs, FileStat, LauncherInfo};
use agent_start_core::llama_models::{self, Model};
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_defaults;
use agent_start_core::strata_tuning::{self, Tuning};

/// The real PC behind launcher_bat's questions.
pub struct RealFs;

#[cfg(windows)]
fn drive_is_fixed(letter: char) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
    // SAFETY: root is a NUL-terminated wide string that outlives the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == 3 } // DRIVE_FIXED
}

#[cfg(not(windows))]
fn drive_is_fixed(_letter: char) -> bool {
    false
}

fn cwd() -> String {
    std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

impl BatFs for RealFs {
    fn abspath(&self, path: &str) -> String {
        if ntpath::isabs(path) { ntpath::normpath(path) } else { ntpath::normpath(&ntpath::join(&cwd(), path)) }
    }
    fn isfile(&self, path: &str) -> bool {
        Path::new(path).is_file()
    }
    fn drive_is_fixed(&self, letter: char) -> bool {
        drive_is_fixed(letter)
    }
    fn env_var(&self, key_upper: &str) -> Option<String> {
        std::env::vars_os()
            .find(|(k, _)| k.to_string_lossy().to_uppercase() == key_upper)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    }
    /// shutil.which on Windows, as far as a launcher needs it: a name with a folder is checked as it is; a bare
    /// name is looked up in the current folder, then on PATH, with PATHEXT's extensions when it has none of them.
    fn which(&self, name: &str) -> Option<String> {
        let exts: Vec<String> = self
            .env_var("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_lowercase)
            .collect();
        let has_ext = exts.iter().any(|e| name.to_lowercase().ends_with(e));
        let cands = |base: &str| -> Vec<String> {
            let mut v = Vec::new();
            if has_ext {
                v.push(base.to_string());
            }
            v.extend(exts.iter().map(|e| format!("{base}{e}")));
            v
        };
        if name.contains('\\') || name.contains('/') {
            return cands(name).into_iter().find(|c| self.isfile(c));
        }
        let mut dirs = vec![cwd()];
        dirs.extend(self.env_var("PATH").unwrap_or_default().split(';').filter(|d| !d.is_empty()).map(String::from));
        dirs.iter().flat_map(|d| cands(&ntpath::join(d, name))).find(|c| self.isfile(c))
    }
    fn stat(&self, path: &str) -> Option<FileStat> {
        let m = std::fs::metadata(path).ok()?;
        #[cfg(windows)]
        let attributes = std::os::windows::fs::MetadataExt::file_attributes(&m);
        #[cfg(not(windows))]
        let attributes = 0;
        Some(FileStat { regular: m.is_file(), size: m.len(), attributes })
    }
    fn read_file(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let f = std::fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
        Some(buf)
    }
}

/// StrataEngine.read_launcher: parse one launcher file (read, never run); Err is a message for the user. The
/// ANSI fallback for a .bat that is not UTF-8 is cp1252 (Python's "mbcs" on a western Windows).
pub fn read_launcher(path: &str) -> Result<LauncherInfo, String> {
    let info = parse_launcher(path)?;
    match launcher_bat::missing_files(&info, false, &RealFs) {
        Some(missing) => Err(missing),
        None => Ok(info),
    }
}

/// [`read_launcher`] without asking whether what the launcher names is there.
pub(crate) fn parse_launcher(path: &str) -> Result<LauncherInfo, String> {
    let fs = RealFs;
    launcher_bat::check_bat_path(path, false, &fs).map_err(|e| e.0)?;
    let raw = fs.read_file(path, launcher_bat::MAX_BAT_BYTES + 1).ok_or_else(|| format!("Can't read {path}"))?;
    let text = launcher_bat::bat_text_from_bytes(&raw, path, launcher_bat::decode_cp1252).map_err(|e| e.0)?;
    launcher_bat::parse_bat_text(&text, path, false, &fs).map_err(|e| e.0)
}

/// Where a folder really is: every link in its path followed (Strata's `terminal\current` is one, to a version beside
/// it). Only for telling whether two paths are the same place; the path as it is when it is not a local folder that
/// can be read.
pub fn real_folder(path: &str) -> String {
    let real = launcher_bat::is_local_fixed_path(path, &RealFs).then(|| std::fs::canonicalize(path).ok()).flatten();
    let Some(real) = real.map(|p| p.to_string_lossy().into_owned()) else { return path.to_string() };
    match real.strip_prefix(r"\\?\") {
        Some(r) if !r.starts_with(r"UNC\") => r.to_string(),
        _ => real,
    }
}

/// The .gguf files a run config names, every part of a split one. None: it cannot be read.
pub fn strata_model_files(config_path: &str) -> Option<Vec<String>> {
    if std::fs::metadata(config_path).ok()?.len() > launcher_bat::MAX_CONFIG_BYTES {
        return None;
    }
    Some(strata_tuning::model_parts(&strata_tuning::parse_run_config(&std::fs::read(config_path).ok()?)?).1)
}

/// Are the .gguf files a run config names there: (one is missing, one is there)? None: the config names none or
/// cannot be read.
pub fn strata_model_there(config_path: &str) -> Option<(bool, bool)> {
    let files = strata_model_files(config_path)?;
    let there = files.iter().filter(|f| Path::new(f).exists()).count();
    (!files.is_empty()).then_some((there < files.len(), there > 0))
}

fn file_names(folder: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(folder) else { return Vec::new() };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// StrataEngine.list_launchers: the run-*.bat files of strata_dir and of the folder of the launcher in use.
pub fn list_launchers(cfg: &PyValue) -> Vec<String> {
    let mut all = Vec::new();
    for folder in model_menu::strata_folders(cfg) {
        if !Path::new(&folder).is_dir() {
            continue;
        }
        let names = model_menu::launcher_names(&file_names(&folder));
        all.extend(names.iter().map(|n| ntpath::normpath(&ntpath::join(&folder, n))));
    }
    model_menu::dedupe(all)
}

/// The context / vision a run config file sets (None when it cannot be read).
pub fn run_config_tuning(path: &str) -> Option<Tuning> {
    strata_tuning::tuning_of(run_config(path).as_ref())
}

/// A Strata run config, read (None: not there, too large, or not one).
pub fn run_config(path: &str) -> Option<PyValue> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > launcher_bat::MAX_CONFIG_BYTES {
        return None;
    }
    strata_tuning::parse_run_config(&std::fs::read(path).ok()?)
}

/// The sampling defaults a Strata install gives its models, from its server's own code (read as text, never run).
/// None: not a local folder, not there, too large, or written in a way core::strata_defaults does not know.
pub fn strata_defaults(strata_dir: &str) -> Option<strata_defaults::Table> {
    const MAX_BYTES: u64 = 2 << 20; // 57 KB in 0.1.83
    if !launcher_bat::is_local_fixed_path(strata_dir, &RealFs) {
        return None;
    }
    let path = Path::new(strata_dir).join("serve").join("server_parts").join("http_api.py");
    let mut text = String::new();
    std::fs::File::open(path).ok()?.take(MAX_BYTES + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX_BYTES { None } else { strata_defaults::parse(&text) }
}

/// The size on disk of the model a Strata run config starts: its pack folder and .gguf files, each once. None when
/// the config names none, or one of them cannot be read (no size rather than one too small).
pub fn strata_model_size(config_path: &str) -> Option<u64> {
    let meta = std::fs::metadata(config_path).ok()?;
    if meta.len() > launcher_bat::MAX_CONFIG_BYTES {
        return None;
    }
    let run = strata_tuning::parse_run_config(&std::fs::read(config_path).ok()?)?;
    let (packs, files) = strata_tuning::model_parts(&run);
    if packs.is_empty() && files.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for p in packs.iter().chain(&files) {
        total += size_of(Path::new(p))?;
    }
    Some(total)
}

/// A file's size, or the sum of a folder's files (links are not followed; at most 5000 entries).
fn size_of(path: &Path) -> Option<u64> {
    let m = std::fs::metadata(path).ok()?;
    if m.is_file() {
        return Some(m.len());
    }
    let (mut total, mut left) = (0u64, 5000usize);
    let mut todo = vec![path.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).ok()? {
            let e = e.ok()?;
            left = left.checked_sub(1)?;
            let m = e.metadata().ok()?;
            if m.is_dir() {
                todo.push(e.path());
            } else if m.is_file() {
                total += m.len();
            }
        }
    }
    Some(total)
}

const MIN_MODEL_BYTES: u64 = 100 * 1024 * 1024;
/// FILE_ATTRIBUTE_RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS | OFFLINE: a cloud placeholder, not on this PC.
const CLOUD_ONLY: u32 = 0x40000 | 0x400000 | 0x1000;

fn has_magic(path: &str) -> bool {
    RealFs.read_file(path, 4).is_some_and(|b| b == b"GGUF")
}

/// The .gguf models directly in one folder, as llama_finder records them: no mmproj / ggml-vocab file, a split
/// model once (its first part, size of the parts found), at least 100 MB, GGUF magic, not a cloud placeholder.
/// Sorted by name, size, path (llama_finder.sort_models). Links are not followed.
pub fn list_models(folder: &str) -> Vec<Model> {
    let Ok(rd) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut files: Vec<(String, u64)> = Vec::new();
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue }; // DirEntry::metadata does not follow a link
        if !m.is_file() {
            continue;
        }
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&m) & CLOUD_ONLY != 0 {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let low = name.to_lowercase();
        if low.ends_with(".gguf") && !low.contains("mmproj") && !low.starts_with("ggml-vocab") {
            files.push((name, m.len()));
        }
    }
    let folder = ntpath::normpath(folder);
    let mut out: Vec<Model> = Vec::new();
    for (name, size) in &files {
        let (stem, part) = llama_models::model_name(name);
        if part.is_some_and(|p| p != 1) {
            continue;
        }
        // a split model: the first part stands for the whole model (size = the parts of the same count found here)
        let split_key = |n: &str| -> Option<(String, String)> {
            let (s, p) = llama_models::model_name(n);
            p.map(|_| (s.to_lowercase(), n[n.len() - 10..n.len() - 5].to_string()))
        };
        let size = match split_key(name) {
            Some(k) => files.iter().filter(|(n, _)| split_key(n).as_ref() == Some(&k)).map(|(_, s)| *s).sum(),
            None => *size,
        };
        if size < MIN_MODEL_BYTES {
            continue;
        }
        let path = ntpath::join(&folder, name);
        if !has_magic(&path) {
            continue;
        }
        out.push(Model { path, name: stem, size_bytes: size, folder: folder.clone() });
    }
    out.sort_by_key(|m| (m.name.to_lowercase(), m.size_bytes, m.path.to_lowercase()));
    out
}

/// The Basalt packs (*.basalt files) directly in one folder, full paths sorted by name. Only names and kinds are
/// read: a pack is never opened (a NemoChonk pack is ~59 GiB), cloud placeholders and links are left out.
pub fn list_basalt_packs(folder: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(folder) else { return Vec::new() };
    let folder = ntpath::normpath(folder);
    let mut out: Vec<String> = Vec::new();
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue }; // DirEntry::metadata does not follow a link
        if !m.is_file() {
            continue;
        }
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&m) & CLOUD_ONLY != 0 {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let low = name.to_lowercase();
        if low.ends_with(agent_start_core::basalt_launch::PACK_EXT) && low.len() > ".basalt".len() {
            out.push(ntpath::join(&folder, &name));
        }
    }
    out.sort_by_key(|p| p.to_lowercase());
    out
}

/// Whether a Basalt pack can read pictures: only its first 64 KiB are read, and nothing of a cloud placeholder.
/// None: it cannot be read, or is not a layout known here.
pub fn basalt_has_vision(pack: &str) -> Option<bool> {
    use agent_start_core::basalt_launch as bl;
    let m = std::fs::metadata(pack).ok()?;
    if !m.is_file() {
        return None;
    }
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&m) & CLOUD_ONLY != 0 {
        return None;
    }
    let mut head = Vec::new();
    std::fs::File::open(pack).ok()?.take(bl::PACK_HEAD_BYTES as u64).read_to_end(&mut head).ok()?;
    bl::pack_has_vision(&head)
}

/// The vision projector files beside a model (llama_finder.vision_files).
pub fn vision_files(model_path: &str) -> Vec<(String, String)> {
    llama_models::vision_files(model_path, &file_names(&ntpath::dirname(&ntpath::normpath(model_path))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("as-launchers-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_strata_models_size_is_its_pack_and_ggufs_each_once() {
        let d = tmp("strata-size");
        std::fs::create_dir_all(d.join("pack").join("sub")).unwrap();
        std::fs::write(d.join("pack").join("a.bin"), [0u8; 10]).unwrap();
        std::fs::write(d.join("pack").join("sub").join("b.bin"), [0u8; 5]).unwrap();
        std::fs::write(d.join("m.gguf"), [0u8; 100]).unwrap();
        let p = |n: &str| d.join(n).to_string_lossy().into_owned();
        let cfg = |args: serde_json::Value| {
            std::fs::write(d.join("run.json"), serde_json::json!({ "args": args }).to_string()).unwrap();
            strata_model_size(&p("run.json"))
        };
        let both = serde_json::json!(["--pack", p("pack"), "--native", p("m.gguf"), "--ple-gguf", p("m.gguf")]);
        assert_eq!(cfg(both), Some(115));
        let gone = serde_json::json!(["--native", p("m.gguf"), "--ple-gguf", p("gone.gguf")]);
        assert_eq!(cfg(gone), None, "a part is gone: no size");
        assert_eq!(cfg(serde_json::json!(["--max-context", "8"])), None);
        assert_eq!(strata_model_size(&p("no.json")), None);
        let there = |args: serde_json::Value| {
            cfg(args);
            strata_model_there(&p("run.json"))
        };
        assert_eq!(there(serde_json::json!(["--native", p("m.gguf")])), Some((false, true)));
        assert_eq!(there(serde_json::json!(["--native", p("m.gguf"), "--ple-gguf", p("x.gguf")])), Some((true, true)));
        assert_eq!(there(serde_json::json!(["--native", p("x.gguf")])), Some((true, false)));
        assert_eq!((there(serde_json::json!(["--pack", p("pack")])), strata_model_there(&p("no.json"))), (None, None));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn basalt_packs_of_a_folder() {
        let d = tmp("packs");
        for n in ["B.basalt", "a.BASALT", ".basalt", "notes.txt", "x.basalt.part"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        std::fs::create_dir_all(d.join("dir.basalt")).unwrap();
        let folder = d.to_string_lossy().into_owned();
        let names: Vec<String> = list_basalt_packs(&folder).iter().map(|p| ntpath::basename(p)).collect();
        assert_eq!(names, ["a.BASALT", "B.basalt"]);
        assert!(list_basalt_packs(&format!("{folder}\\missing")).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn models_of_a_folder() {
        let d = tmp("models");
        let big = |name: &str, n: u64| {
            use std::io::Write;
            let mut f = std::fs::File::create(d.join(name)).unwrap();
            f.write_all(b"GGUF").unwrap();
            f.set_len(n).unwrap(); // sparse: no 150 MB is written
        };
        big("b.gguf", 150 * 1024 * 1024);
        big("A-00001-of-00002.gguf", 60 * 1024 * 1024);
        big("A-00002-of-00002.gguf", 60 * 1024 * 1024);
        big("mmproj-b.gguf", 150 * 1024 * 1024);
        big("small.gguf", 1024);
        std::fs::write(d.join("nomagic.gguf"), vec![0u8; 8]).unwrap();
        let ms = list_models(&d.to_string_lossy());
        let names: Vec<&str> = ms.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["A", "b"]);
        assert_eq!(ms[0].size_bytes, 120 * 1024 * 1024);
        let v = vision_files(&ms[1].path);
        assert_eq!(v.len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn launchers_are_listed_and_parsed_not_run() {
        let d = tmp("bats");
        std::fs::write(d.join("run-a.bat"), "@echo off\r\nexit /b 0\r\n").unwrap();
        std::fs::write(d.join("other.bat"), "x").unwrap();
        let mut cfg = PyValue::Dict(Vec::new());
        cfg.set("strata_dir", PyValue::Str(d.to_string_lossy().into_owned()));
        let list = list_launchers(&cfg);
        assert_eq!(list.len(), 1);
        assert!(list[0].ends_with("run-a.bat"));
        // a launcher without a python server line is refused with a message; it is never executed
        assert!(read_launcher(&list[0]).is_err());
        assert!(read_launcher(&d.join("other.txt").to_string_lossy()).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
