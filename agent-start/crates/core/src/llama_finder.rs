//! The pure half of `llama_finder.py`: what counts as a llama.cpp build, how builds are ranked and labelled, which
//! folders the whole-PC search starts from (read from the environment only), and which folder names it never
//! enters. The walk itself (directory listing, links, cloud-only files, the GGUF magic) is
//! `agent_start_system::llama_finder`; nothing here touches the disk.

use crate::ntpath;

pub const SERVER_EXE: &str = "llama-server.exe";
pub const CORE_DLLS: [&str; 2] = ["llama.dll", "ggml.dll"];
/// label preference when a folder holds several backend DLLs
pub const BACKENDS: [&str; 5] = ["cuda", "hip", "sycl", "vulkan", "opencl"];
const RANK_NVIDIA: [&str; 6] = ["cuda", "vulkan", "opencl", "sycl", "hip", "cpu"];
const RANK_OTHER: [&str; 6] = ["vulkan", "hip", "sycl", "opencl", "cuda", "cpu"];

pub const MIN_MODEL_BYTES: u64 = 100 * 1024 * 1024;
pub const DEFAULT_BUDGET_S: f64 = 8.0;
pub const DEFAULT_MAX_DEPTH: usize = 4;
pub const DEFAULT_MAX_DIRS: usize = 20000;
pub const DRIVE_ROOT_MAX_DEPTH: usize = 3;
/// winget / model caches: HF is hub\models--o--r\snapshots\<hash>\x.gguf
pub const EXPLICIT_DEPTH: usize = 6;
/// extra_dirs: the folder, its subfolders and theirs
pub const EXTRA_DEPTH: usize = 2;
pub const WINGET_PREFIX: &str = "ggml.llamacpp_";

/// strata_finder.SKIP_NAMES plus llama_finder's own (compared lower-case). `.ollama`: blobs without .gguf names;
/// `.lmstudio`: LM Studio's private runtimes (its models folder is an explicit root); `Strata-data`: Strata's own
/// GGUF files that only Strata runs; Steam libraries: games.
pub const SKIP_NAMES: [&str; 26] = [
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "$recycle.bin",
    "system volume information",
    "recovery",
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "site-packages",
    "__pycache__",
    ".cache",
    ".ollama",
    ".lmstudio",
    "strata-data",
    "steamapps",
    "steamlibrary",
    "steam",
    ".svn",
    ".hg",
    ".tox",
    ".mypy_cache",
    ".ruff_cache",
];
pub const PROGRAM_FILES: [&str; 2] = ["program files", "program files (x86)"];

pub fn skip_name(name: &str) -> bool {
    SKIP_NAMES.contains(&name.to_lowercase().as_str())
}

/// Where a build was first seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Folder,
    Winget,
    Path,
}

impl Source {
    fn rank(self) -> u8 {
        match self {
            Source::Folder => 0,
            Source::Winget => 1,
            Source::Path => 2,
        }
    }
}

/// A llama-server.exe next to llama.dll or ggml.dll (llama_finder.Build). The exe is never run.
#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    pub program: String,
    pub folder: String,
    /// every backend DLL found, preferred first; ["cpu"] when none
    pub backends: Vec<&'static str>,
    /// "b12314" or None when unknown
    pub build: Option<String>,
    pub source: Source,
}

impl Build {
    pub fn backend(&self) -> &'static str {
        self.backends.first().copied().unwrap_or("cpu")
    }

    fn build_int(&self) -> i64 {
        self.build.as_deref().and_then(|b| b.get(1..)).and_then(|n| n.parse().ok()).unwrap_or(-1)
    }
}

/// The backends a folder's file names show (ggml-cuda.dll -> "cuda" ...), preferred first; ["cpu"] when none.
pub fn backends_of(lower_names: &[String]) -> Vec<&'static str> {
    let found: Vec<&'static str> =
        BACKENDS.iter().copied().filter(|b| lower_names.iter().any(|n| *n == format!("ggml-{b}.dll"))).collect();
    if found.is_empty() { vec!["cpu"] } else { found }
}

/// True when the folder's (lower-case) file names make it a build: llama-server.exe beside llama.dll or ggml.dll.
pub fn is_build_folder(lower_names: &[String]) -> bool {
    lower_names.iter().any(|n| n == SERVER_EXE) && lower_names.iter().any(|n| CORE_DLLS.contains(&n.as_str()))
}

/// The largest build number in a text: `(?<![a-z0-9])b(\d{3,6})(?![0-9])`, case-insensitive.
pub fn build_number(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    let mut best: Option<u64> = None;
    for i in 0..b.len() {
        if !b[i].eq_ignore_ascii_case(&b'b') || (i > 0 && b[i - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        // (\d{3,6})(?![0-9]): a run of 3 to 6 digits; a longer run does not match at this b
        if (3..=6).contains(&digits) {
            let n: u64 = text[i + 1..i + 1 + digits].parse().unwrap_or(0);
            best = Some(best.map_or(n, |x| x.max(n)));
        }
    }
    best
}

/// The build number of a build folder: its name, its parent's name, then the largest in a .zip name beside it.
pub fn folder_build(folder: &str, lower_names: &[String]) -> Option<String> {
    let num = build_number(&ntpath::basename(folder))
        .or_else(|| build_number(&ntpath::basename(&ntpath::dirname(folder))))
        .or_else(|| lower_names.iter().filter(|n| n.ends_with(".zip")).filter_map(|n| build_number(n)).max());
    num.map(|n| format!("b{n}"))
}

/// Best first: backend (CUDA first on an NVIDIA card, last among GPU backends otherwise; CPU last), then the higher
/// build number, then folder > winget > path. Stable.
pub fn rank_builds(mut builds: Vec<Build>, nvidia: bool) -> Vec<Build> {
    let order = if nvidia { RANK_NVIDIA } else { RANK_OTHER };
    let best = |b: &Build| {
        b.backends.iter().map(|x| order.iter().position(|o| o == x).unwrap_or(order.len())).min().unwrap_or(order.len())
    };
    builds.sort_by_key(|b| (best(b), -b.build_int(), b.source.rank()));
    builds
}

fn backend_name(b: &str) -> String {
    match b {
        "cuda" => "CUDA".into(),
        "hip" => "HIP".into(),
        "sycl" => "SYCL".into(),
        "vulkan" => "Vulkan".into(),
        "opencl" => "OpenCL".into(),
        "cpu" => "CPU".into(),
        other => other.into(),
    }
}

/// "CUDA · b12314 · llama.cpp-cuda-b12314", "Vulkan · winget".
pub fn build_label(b: &Build) -> String {
    let mut parts = vec![backend_name(b.backend())];
    if let Some(n) = &b.build {
        parts.push(n.clone());
    }
    if b.source == Source::Winget {
        parts.push("winget".into());
    } else {
        let base = ntpath::basename(&ntpath::normpath(&b.folder));
        parts.push(if base.is_empty() { b.folder.clone() } else { base });
    }
    parts.join(" · ")
}

/// Build labels made unique the way llama_models::unique_labels does it for models (folder name, full folder,
/// then a number).
pub fn unique_build_labels(builds: &[Build]) -> Vec<String> {
    // reuse the model routine: it needs only a label and a folder
    let as_models: Vec<crate::llama_models::Model> = builds
        .iter()
        .map(|b| crate::llama_models::Model {
            path: b.program.clone(),
            name: build_label(b),
            size_bytes: 0,
            folder: b.folder.clone(),
        })
        .collect();
    let plain: Vec<String> = as_models.iter().map(crate::llama_models::model_label).collect();
    // model_label appends " · <size>" (" · 1 MB" for size 0); that tail is taken back off every label
    let suffix = crate::llama_models::model_label(&crate::llama_models::Model {
        path: String::new(),
        name: String::new(),
        size_bytes: 0,
        folder: String::new(),
    });
    crate::llama_models::unique_labels(&as_models)
        .into_iter()
        .zip(plain)
        .map(|(u, p)| {
            let base = p.strip_suffix(&suffix).unwrap_or(&p).to_string();
            match u.strip_prefix(&p) {
                Some(extra) => base + extra,
                None => u,
            }
        })
        .collect()
}

/// The one-line summary after a search (llama_finder.choose's `why`, shortened for the picker).
pub fn summary(builds: &[Build], models: usize) -> String {
    let m = if models == 1 { "1 model".to_string() } else { format!("{models} models") };
    match builds.first() {
        None if models == 0 => "No llama-server.exe and no .gguf model were found on this PC.".into(),
        None => format!("No llama-server.exe next to llama.dll or ggml.dll was found; {m} found."),
        Some(b) => {
            let more = if builds.len() > 1 { format!(" (best of {} builds)", builds.len()) } else { String::new() };
            format!("Found {m} and {}{more}.", build_label(b))
        }
    }
}

// ------------------------------------------------------------------------------------------- roots (env only)
/// An environment variable as llama_finder._env_get reads it: case-insensitive name, stripped, quotes removed.
pub fn env_get(env: &[(String, String)], name: &str) -> String {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

/// The folders on PATH (absolute, unquoted, deduplicated, in PATH order). Listed only, never walked.
pub fn path_dirs(env: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in env_get(env, "PATH").split(';') {
        let p = p.trim().trim_matches('"');
        if p.is_empty() || !ntpath::isabs(p) {
            continue;
        }
        let n = ntpath::normpath(p);
        if !out.iter().any(|o| ntpath::normcase(o) == ntpath::normcase(&n)) {
            out.push(n);
        }
    }
    out
}

/// The winget Packages folders that may hold ggml.llamacpp_* (user and machine scope); existence is not checked.
pub fn winget_bases(env: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    let lad = env_get(env, "LOCALAPPDATA");
    if !lad.is_empty() {
        out.push(ntpath::join(&lad, r"Microsoft\WinGet\Packages"));
    }
    for var in ["ProgramFiles", "ProgramW6432"] {
        let pf = env_get(env, var);
        if !pf.is_empty() {
            out.push(ntpath::join(&pf, r"WinGet\Packages"));
        }
    }
    out
}

/// (folder, is_hf_cache) for the usual model download places named by `env`; existence is not checked.
pub fn model_cache_dirs(env: &[(String, String)]) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let lad = env_get(env, "LOCALAPPDATA");
    let home = env_get(env, "USERPROFILE");
    let llama_cache = env_get(env, "LLAMA_CACHE");
    if !llama_cache.is_empty() {
        out.push((llama_cache, false));
    }
    if !lad.is_empty() {
        out.push((ntpath::join(&lad, "llama.cpp"), false));
    }
    let hf = env_get(env, "HF_HUB_CACHE");
    if !hf.is_empty() {
        out.push((hf, true));
    }
    let hf_home = env_get(env, "HF_HOME");
    if !hf_home.is_empty() {
        out.push((ntpath::join(&hf_home, "hub"), true));
    }
    if !home.is_empty() {
        out.push((ntpath::join(&home, r".cache\huggingface\hub"), true));
        out.push((ntpath::join(&home, r".lmstudio\models"), false));
        out.push((ntpath::join(&home, r".cache\lm-studio\models"), false));
    }
    out
}

/// True when %SystemRoot%\System32\nvml.dll exists (the NVIDIA driver installs it); only existence is asked.
pub fn has_nvidia(env: &[(String, String)], exists: &dyn Fn(&str) -> bool) -> bool {
    let mut root = env_get(env, "SystemRoot");
    if root.is_empty() {
        root = env_get(env, "windir");
    }
    !root.is_empty() && exists(&ntpath::join(&root, r"System32\nvml.dll"))
}

pub fn is_drive_root(path: &str) -> bool {
    let (drive, tail) = ntpath::splitdrive(path);
    !drive.is_empty() && matches!(tail, "\\" | "/" | "")
}

/// A model name that is never a model: a vision projector or a vocabulary file (lower-case name).
pub fn excluded_name(low: &str) -> bool {
    low.contains("mmproj") || low.starts_with("ggml-vocab")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(backends: &[&'static str], build: Option<&str>, source: Source, folder: &str) -> Build {
        Build {
            program: format!(r"{folder}\llama-server.exe"),
            folder: folder.into(),
            backends: backends.to_vec(),
            build: build.map(str::to_string),
            source,
        }
    }

    #[test]
    fn build_numbers() {
        assert_eq!(build_number("llama-b12314-bin-win-cuda"), Some(12314));
        assert_eq!(build_number("llama.cpp-B4500"), Some(4500));
        assert_eq!(build_number("ab1234"), None, "a letter before b");
        assert_eq!(build_number("b12"), None, "too short");
        assert_eq!(build_number("b1234567"), None, "too long");
        assert_eq!(build_number("b1000 b2000"), Some(2000));
        let names = vec!["llama-b7000-bin.zip".to_string()];
        assert_eq!(folder_build(r"C:\x\bin", &names), Some("b7000".into()));
        assert_eq!(folder_build(r"C:\llama-b6000\bin", &names), Some("b6000".into()));
        assert_eq!(folder_build(r"C:\x\bin", &[]), None);
    }

    #[test]
    fn build_folders_and_backends() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_build_folder(&n(&["llama-server.exe", "ggml.dll"])));
        assert!(!is_build_folder(&n(&["llama-server.exe"])), "a lone exe of that name is not a build");
        assert_eq!(backends_of(&n(&["ggml-vulkan.dll", "ggml-cuda.dll"])), vec!["cuda", "vulkan"]);
        assert_eq!(backends_of(&n(&["ggml.dll"])), vec!["cpu"]);
    }

    #[test]
    fn ranking() {
        let cuda = b(&["cuda"], Some("b100"), Source::Folder, r"C:\a");
        let vk_new = b(&["vulkan"], Some("b200"), Source::Winget, r"C:\b");
        let vk_old = b(&["vulkan"], Some("b150"), Source::Folder, r"C:\c");
        let cpu = b(&["cpu"], Some("b999"), Source::Folder, r"C:\d");
        let all = vec![cpu.clone(), vk_old.clone(), cuda.clone(), vk_new.clone()];
        let nv = rank_builds(all.clone(), true);
        assert_eq!(nv, vec![cuda.clone(), vk_new.clone(), vk_old.clone(), cpu.clone()]);
        let other = rank_builds(all, false);
        assert_eq!(other, vec![vk_new, vk_old, cuda, cpu]);
    }

    #[test]
    fn labels() {
        let a = b(&["cuda"], Some("b12314"), Source::Folder, r"C:\x\llama.cpp-cuda-b12314");
        assert_eq!(build_label(&a), "CUDA · b12314 · llama.cpp-cuda-b12314");
        let w = b(&["vulkan"], None, Source::Winget, r"C:\w");
        assert_eq!(build_label(&w), "Vulkan · winget");
        let same1 = b(&["cpu"], None, Source::Folder, r"C:\one\bin");
        let same2 = b(&["cpu"], None, Source::Folder, r"D:\two\bin");
        let u = unique_build_labels(&[same1, same2, a]);
        assert_eq!(u[0], r"CPU · bin · C:\one\bin");
        assert_eq!(u[1], r"CPU · bin · D:\two\bin");
        assert_eq!(u[2], "CUDA · b12314 · llama.cpp-cuda-b12314");
    }

    #[test]
    fn roots_from_the_environment() {
        let env: Vec<(String, String)> = [
            ("Path", r#"C:\A;"C:\B";relative;C:\a;"#),
            ("localappdata", r"C:\U\AppData\Local"),
            ("USERPROFILE", r"C:\U"),
            ("HF_HOME", r"D:\hf"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(path_dirs(&env), vec![r"C:\A".to_string(), r"C:\B".to_string()]);
        let caches = model_cache_dirs(&env);
        assert_eq!(caches[0], (r"C:\U\AppData\Local\llama.cpp".into(), false));
        assert_eq!(caches[1], (r"D:\hf\hub".into(), true));
        assert!(caches.contains(&(r"C:\U\.lmstudio\models".into(), false)));
        assert_eq!(winget_bases(&env), vec![r"C:\U\AppData\Local\Microsoft\WinGet\Packages".to_string()]);
        assert!(!has_nvidia(&env, &|_| true), "no SystemRoot: no answer but no");
        let env2 = vec![("SystemRoot".to_string(), r"C:\Windows".to_string())];
        assert!(has_nvidia(&env2, &|p| p == r"C:\Windows\System32\nvml.dll"));
        assert!(skip_name("Node_Modules") && skip_name("SteamLibrary") && !skip_name("models"));
        assert!(is_drive_root(r"D:\") && !is_drive_root(r"D:\x"));
        assert!(
            summary(&[], 0).starts_with("No llama-server.exe and no")
                && summary(&[b(&["cuda"], None, Source::Path, r"C:\p")], 1) == "Found 1 model and CUDA · p."
        );
    }
}
