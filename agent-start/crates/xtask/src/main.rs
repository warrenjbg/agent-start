//! Repository maintenance and release tooling for Agent Start:
//!   cargo run -p xtask -- check-release-keys
//!   cargo run -p xtask -- sync-version [--check | --print]
//!   cargo run -p xtask -- sign-release [INSTALLER --key KEY | --show-key KEY.pub | --new-key-help] [--force]
//!   cargo run -p xtask -- protected-changes [BASE] [--strict]

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use agent_start_core::update_sig::{self, Release};
use agent_start_core::updater::REPO;
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use sha2::{Digest, Sha256};

const OVERRIDE_UNSIGNED: &str = "AGENTSTART_ALLOW_UNSIGNED_BUILD";
const MAX_PUB_BYTES: usize = 16 * 1024;

/// (glob pattern with forward slashes, reason). Kept in sync with `AGENTS.md` by unit test `agents_md_matches`.
const PROTECTED: &[(&str, &str)] = &[
    ("installer/*.iss", "what the installer does on a user's PC"),
    (".github/workflows/*", "what runs on every push"),
    ("agent-start/crates/*/detector.rs", "decides which processes may be closed"),
    (
        "agent-start/crates/system/src/scan.rs",
        "reads the process table, exe paths, command lines, windows and GPU memory for the detector",
    ),
    ("agent-start/crates/*/sweep.rs", "closes apps before a start and starts them again after a turn off"),
    (
        "agent-start/crates/*/server_manager.rs",
        "starts the engine and decides which process is the engine before stopping it",
    ),
    ("agent-start/crates/core/src/engines/*.rs", "each engine's identity check for the stop path, and its launch plan"),
    ("agent-start/crates/system/src/engine_sys.rs", "starts the engine's processes and ends them"),
    ("agent-start/crates/app/src/engine_ctl.rs", "carries out turn on, turn off, switch, reopen and exit"),
    (
        "agent-start/crates/app/src/engine_ctl/flow.rs",
        "decides when a stop or switch may go ahead while the engine is busy",
    ),
    (
        "agent-start/crates/app/src/engine_ctl/crash.rs",
        "decides whether the engine is started again after it stopped by itself",
    ),
    (
        "agent-start/crates/app/src/engine_ctl/config.rs",
        "loads, resets, writes and reloads config.json and state.json for engine_ctl",
    ),
    (
        "agent-start/crates/app/src/engine_ctl/reopen.rs",
        "drives the close-apps sweep, off-state preview and reopening closed apps",
    ),
    (
        "agent-start/crates/app/src/engine_ctl/watch.rs",
        "handles game, memory and idle watchers, toast actions and Hermes alias updates",
    ),
    (
        "agent-start/crates/app/src/engine_ctl/workers.rs",
        "defines the Pc and Supervisor seams, polling workers, GPU-fit probe and usage flush",
    ),
    ("agent-start/crates/*/launcher_bat.rs", "reads a launcher file the user picked; it must be parsed, never run"),
    (
        "agent-start/crates/core/src/launcher_bat/lex.rs",
        "lexes, expands variables and tokenizes a launcher file without running it",
    ),
    (
        "agent-start/crates/core/src/launcher_bat/validate.rs",
        "vets launcher paths, loopback hosts, file limits and config glue",
    ),
    ("agent-start/crates/*/mem_watch.rs", "acts by itself when memory runs low"),
    ("agent-start/crates/*/game_watch.rs", "acts by itself when a game starts or closes"),
    ("agent-start/crates/*/idle_watch.rs", "turns the engine off by itself"),
    ("agent-start/crates/*/watch_controller.rs", "carries out what the watchers decide"),
    ("agent-start/crates/*/updater.rs", "downloads and starts an installer"),
    ("agent-start/crates/*/update_sig.rs", "decides whether a release is signed by the publisher"),
    ("agent-start/crates/*/update_controller.rs", "drives the in-app update"),
    ("agent-start/crates/app/src/update_ctl.rs", "hands the app over to the installer"),
    ("agent-start/crates/system/src/singleton.rs", "lets the installer replace the running app"),
    ("agent-start/crates/*/hf_download.rs", "writes, resumes and deletes files in a folder the user also uses"),
    ("agent-start/crates/*/model_files.rs", "deletes model files the user picked"),
    ("agent-start/crates/*/folder_flow.rs", "decides which file is handed to the model files delete, and when"),
    ("agent-start/crates/*/strata_delete.rs", "decides which files of a Strata launcher may be deleted"),
    ("agent-start/crates/*/hermes_alias.rs", "decides what is written to Hermes' configuration"),
    ("agent-start/crates/system/src/hermes.rs", "the one place that runs hermes.exe"),
    ("agent-start/crates/system/src/hermes_link.rs", "holds a Hermes ticket and talks to Hermes' gateway"),
    ("agent-start/crates/*/hermes_ctx.rs", "decides what is sent to Hermes' gateway and judges the ticket"),
    ("agent-start/crates/*/fit_check.rs", "decides whether a GPU-fit tool may run, and with what arguments"),
    ("agent-start/crates/system/src/fit_run.rs", "runs the GPU-fit tool"),
    ("agent-start/crates/*/basalt_plan.rs", "decides what Basalt's planner is asked, and reads its answer"),
    ("agent-start/crates/core/src/basalt_launch.rs", "builds and edits Basalt's launch command line"),
    ("agent-start/crates/system/src/job.rs", "ends a planner and every process it started"),
    ("agent-start/crates/app/src/fit_ctl.rs", "decides when Check fit may run a planner"),
    ("agent-start/crates/*/strata_trust.rs", "decides whether a Strata install nobody picked may be offered"),
    ("agent-start/crates/system/src/strata_finder.rs", "reads what the Strata trust rules judge"),
    ("agent-start/crates/*/toasts.rs", "builds and shows notifications whose buttons act"),
    ("agent-start/crates/system/src/open_log.rs", "opens a file in another program"),
    ("agent-start/crates/system/src/autostart.rs", "makes the app start with Windows"),
    ("agent-start/crates/app/build.rs", "runs a program while the app is built"),
    ("build_rust.bat", "builds what users install of the Rust app"),
    ("agent-start/crates/xtask/src/main.rs", "signs releases and guards release keys and protected files"),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap_or_else(|_| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("check-release-keys") => cmd_check_release_keys(),
        Some("sync-version") => cmd_sync_version(&args[1..]),
        Some("sign-release") => cmd_sign_release(&args[1..]),
        Some("protected-changes") => cmd_protected_changes(&args[1..]),
        _ => {
            eprintln!(
                "Usage: cargo run -p xtask -- <check-release-keys | sync-version | sign-release | protected-changes>"
            );
            2
        }
    };
    ExitCode::from(code)
}

// ----------------------------------------------------------------------------------------------- check-release-keys

fn cmd_check_release_keys() -> u8 {
    let keys = update_sig::shipped_keys();
    if update_sig::enabled(&keys) {
        println!("release keys: present ({} key(s); updates must carry a valid signature)", keys.len());
        return 0;
    }
    if std::env::var(OVERRIDE_UNSIGNED).as_deref() == Ok("1") {
        println!(
            "WARNING: no release keys in update_sig::PUBLIC_KEYS; {OVERRIDE_UNSIGNED}=1, so this TEST build goes on."
        );
        println!("         Apps built from it check updates by SHA-256 only. Do not publish it.");
        return 0;
    }
    eprintln!("ERROR: no release keys in agent-start/crates/core/src/update_sig.rs PUBLIC_KEYS.");
    eprintln!("       Apps built from this tree would install updates without a signature check.");
    eprintln!("       Add the keys (cargo run -p xtask -- sign-release --show-key KEY.pub), or set");
    eprintln!("       {OVERRIDE_UNSIGNED}=1 for a test build that is not published.");
    1
}

// ----------------------------------------------------------------------------------------------- sync-version

fn valid_semver_triple(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn version_iss_content(ver: &str) -> String {
    format!(
        "; GENERATED from agent-start/Cargo.toml by cargo run -p xtask -- sync-version - do not edit by hand.\r\n\
         #define AppVersion \"{ver}\"\r\n"
    )
}

fn cmd_sync_version(args: &[String]) -> u8 {
    let ver = env!("CARGO_PKG_VERSION");
    if !valid_semver_triple(ver) {
        eprintln!("agent-start/Cargo.toml version {ver:?} is not MAJOR.MINOR.PATCH");
        return 1;
    }
    let check = args.iter().any(|a| a == "--check");
    let print = args.iter().any(|a| a == "--print");
    let iss_path = repo_root().join("installer").join("version.iss");
    let want = version_iss_content(ver);
    let current = fs::read_to_string(&iss_path).ok().map(|s| s.replace("\r\n", "\n"));
    let want_lf = want.replace("\r\n", "\n");
    if current.as_deref() != Some(want_lf.as_str()) {
        if check {
            eprintln!("stale: installer/version.iss (run: cargo run -p xtask -- sync-version)");
            return 1;
        }
        if let Err(e) = fs::write(&iss_path, want.as_bytes()) {
            eprintln!("ERROR: cannot write {}: {e}", iss_path.display());
            return 1;
        }
    }
    if print {
        println!("{ver}");
    }
    0
}

// ----------------------------------------------------------------------------------------------- sign-release

fn openssh_key_blob(pub32: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 11 + 4 + 32);
    out.extend_from_slice(&(11u32).to_be_bytes());
    out.extend_from_slice(b"ssh-ed25519");
    out.extend_from_slice(&(32u32).to_be_bytes());
    out.extend_from_slice(pub32);
    out
}

fn fingerprint(pub32: &[u8; 32]) -> String {
    let digest = Sha256::digest(openssh_key_blob(pub32));
    format!("SHA256:{}", STANDARD_NO_PAD.encode(digest))
}

fn key_literal(pub32: &[u8; 32]) -> String {
    let bytes: Vec<String> = pub32.iter().map(|b| format!("0x{b:02x}")).collect();
    format!(
        "    // {}\n    [\n        {},\n        {},\n    ],",
        fingerprint(pub32),
        bytes[..16].join(", "),
        bytes[16..].join(", "),
    )
}

fn version_from_name(installer: &str) -> Result<String, String> {
    let name = Path::new(installer)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid installer path {installer:?}"))?;
    let ver = name
        .strip_prefix("AgentStart-Setup-")
        .and_then(|s| s.strip_suffix(".exe"))
        .ok_or_else(|| format!("installer name must be AgentStart-Setup-<version>.exe, got {name:?}"))?;
    if !update_sig::version_ok(ver) {
        return Err(format!("installer name {name:?}: invalid version {ver:?}"));
    }
    update_sig::manifest(REPO, ver, name, 1, &"0".repeat(64))
        .map_err(|e| format!("installer name {name:?}: {e}"))?;
    Ok(ver.to_string())
}

fn inside_folder(path: &Path, folder: &Path) -> bool {
    let Ok(p) = path.canonicalize() else { return false };
    let Ok(f) = folder.canonicalize() else { return false };
    let ps = p.to_string_lossy().to_ascii_lowercase();
    let fs = f.to_string_lossy().to_ascii_lowercase();
    ps == fs || ps.starts_with(&format!("{fs}\\")) || ps.starts_with(&format!("{fs}/"))
}

fn read_public_key(pub_path: &Path) -> Result<[u8; 32], String> {
    let mut f = File::open(pub_path).map_err(|e| format!("cannot read public key {}: {e}", pub_path.display()))?;
    let mut data = Vec::new();
    f.by_ref()
        .take((MAX_PUB_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|e| format!("cannot read public key {}: {e}", pub_path.display()))?;
    if data.len() > MAX_PUB_BYTES {
        return Err(format!("{} is too large for a public key file", pub_path.display()));
    }
    let text = String::from_utf8(data).map_err(|e| format!("{} is not ASCII ({e})", pub_path.display()))?;
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() != 1 {
        return Err(format!("{} must contain exactly one public key line", pub_path.display()));
    }
    update_sig::public_key_from_openssh(lines[0])
        .map_err(|e| format!("{} is not an ssh-ed25519 public key ({e})", pub_path.display()))
}

fn size_and_sha256(path: &Path) -> io::Result<(i64, String)> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((i64::try_from(total).unwrap_or(i64::MAX), hex))
}

fn find_ssh_keygen(override_path: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = override_path {
        let pb = PathBuf::from(p);
        return pb.is_file().then_some(pb);
    }
    let sysroot = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .unwrap_or_else(|_| r"C:\Windows".into());
    let win = PathBuf::from(sysroot).join("System32").join("OpenSSH").join("ssh-keygen.exe");
    if win.is_file() {
        return Some(win);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["ssh-keygen.exe", "ssh-keygen"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn new_key_help_text() -> &'static str {
    r#"Create the two release keys yourself; this tool never creates or reads a private key.
Each command asks for a passphrase: use a long one, and a different one for each key.
Commands are for cmd.exe; create the target folder first (ssh-keygen does not create folders).

1) Primary key: on your PC, in a folder OUTSIDE the repository and outside any synced/cloud folder:
   ssh-keygen -t ed25519 -a 100 -C "agent-start release primary" -f "%USERPROFILE%\agent-start-keys\release_primary"

2) Backup key: ideally on an offline machine, written straight to a removable drive (E: is only an example):
   ssh-keygen -t ed25519 -a 100 -C "agent-start release backup" -f "E:\agent-start-backup\release_backup"

Then:
 - Run  cargo run -p xtask -- sign-release --show-key <key>.pub  for BOTH keys and paste the printed lines into
   PUBLIC_KEYS in agent-start/crates/core/src/update_sig.rs (primary first, then backup).
 - Sign each release with the primary key:
   cargo run -p xtask -- sign-release dist\rust\AgentStart-Setup-X.Y.Z.exe --key "%USERPROFILE%\agent-start-keys\release_primary"
   and upload the .sig file next to the installer in the same GitHub release."#
}

fn cmd_sign_release(args: &[String]) -> u8 {
    match run_sign_release(args) {
        Ok(code) => code,
        Err((code, msg)) => {
            eprintln!("{msg}");
            code
        }
    }
}

fn run_sign_release(args: &[String]) -> Result<u8, (u8, String)> {
    let mut installer: Option<String> = None;
    let mut key: Option<String> = None;
    let mut show_key: Option<String> = None;
    let mut ssh_keygen_arg: Option<String> = None;
    let mut new_key_help = false;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--new-key-help" => {
                new_key_help = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--key" if i + 1 < args.len() => {
                key = Some(args[i + 1].clone());
                i += 2;
            }
            "--show-key" if i + 1 < args.len() => {
                show_key = Some(args[i + 1].clone());
                i += 2;
            }
            "--ssh-keygen" if i + 1 < args.len() => {
                ssh_keygen_arg = Some(args[i + 1].clone());
                i += 2;
            }
            s if !s.starts_with('-') && installer.is_none() => {
                installer = Some(s.to_string());
                i += 1;
            }
            other => return Err((2, format!("REFUSED: unknown argument {other:?}"))),
        }
    }
    if new_key_help {
        println!("{}", new_key_help_text());
        return Ok(0);
    }
    if let Some(pub_path) = show_key {
        let pub32 = read_public_key(Path::new(&pub_path)).map_err(|e| (2, format!("REFUSED: {e}")))?;
        println!("Paste these lines inside PUBLIC_KEYS in agent-start/crates/core/src/update_sig.rs:");
        println!("{}", key_literal(&pub32));
        println!("Fingerprint: {}  (compare with: ssh-keygen -l -f {pub_path})", fingerprint(&pub32));
        return Ok(0);
    }
    let (Some(installer), Some(key)) = (installer, key) else {
        return Err((2, "REFUSED: give INSTALLER and --key KEYFILE, or --show-key / --new-key-help".into()));
    };
    let Some(kg) = find_ssh_keygen(ssh_keygen_arg.as_deref()) else {
        return Err((2, "REFUSED: ssh-keygen not found".into()));
    };
    let root = repo_root();
    let key_path = PathBuf::from(&key);
    if inside_folder(&key_path, &root) {
        return Err((
            2,
            format!(
                "REFUSED: the key {key} is inside the repository folder {}. Move it outside the repository.",
                root.display()
            ),
        ));
    }
    if !key_path.is_file() {
        return Err((2, format!("REFUSED: key file not found: {key}")));
    }
    let inst_path = PathBuf::from(&installer);
    if !inst_path.is_file() {
        return Err((2, format!("REFUSED: installer not found: {installer}")));
    }
    let version = version_from_name(&installer).map_err(|e| (2, format!("REFUSED: {e}")))?;
    let name = inst_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let pub_path = if key.to_ascii_lowercase().ends_with(".pub") {
        PathBuf::from(&key)
    } else {
        PathBuf::from(format!("{key}.pub"))
    };
    let pub32 = read_public_key(&pub_path).map_err(|e| (2, format!("REFUSED: {e}")))?;
    let abs_inst = inst_path.canonicalize().unwrap_or(inst_path.clone());
    let target = PathBuf::from(format!("{}{}", abs_inst.display(), update_sig::SIG_SUFFIX));
    if target.exists() && !force {
        return Err((2, format!("REFUSED: {} already exists (use --force to replace it)", target.display())));
    }
    let (size, sha) = size_and_sha256(&inst_path)
        .map_err(|e| (1, format!("FAILED: cannot hash {}: {e}", inst_path.display())))?;
    let msg = update_sig::manifest(REPO, &version, &name, size, &sha)
        .map_err(|e| (2, format!("REFUSED: cannot build the manifest: {e}")))?;
    let tmp = std::env::temp_dir().join(format!("agentstart-sign-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| (1, format!("FAILED: cannot create temp dir: {e}")))?;
    let mf = tmp.join(format!("{name}.manifest"));
    if let Err(e) = fs::write(&mf, &msg) {
        let _ = fs::remove_dir_all(&tmp);
        return Err((1, format!("FAILED: cannot write manifest: {e}")));
    }
    println!("Signing with {} (it asks for the key's passphrase) ...", kg.display());
    let status = Command::new(&kg)
        .args(["-Y", "sign", "-f"])
        .arg(&key_path)
        .args(["-n", update_sig::NAMESPACE])
        .arg(&mf)
        .status();
    let sig_bytes = match status {
        Ok(s) if s.success() => {
            let mf_sig = PathBuf::from(format!("{}.sig", mf.display()));
            fs::read(&mf_sig).map_err(|e| format!("ssh-keygen wrote no signature: {e}"))
        }
        Ok(s) => Err(format!("ssh-keygen exited with code {}", s.code().unwrap_or(-1))),
        Err(e) => Err(format!("ssh-keygen failed to start: {e}")),
    };
    let _ = fs::remove_dir_all(&tmp);
    let sig = sig_bytes.map_err(|e| (1, format!("FAILED: {e}")))?;
    let rel = Release { repo: REPO, version: &version, asset_name: &name, size, sha256: &sha };
    if !update_sig::verify_release(&sig, &rel, &[&pub32[..]]) {
        return Err((
            1,
            format!("FAILED: the new signature does not verify with {}; nothing was written", pub_path.display()),
        ));
    }
    let part = PathBuf::from(format!("{}.part", target.display()));
    if let Err(e) = fs::write(&part, &sig).and_then(|()| fs::rename(&part, &target)) {
        let _ = fs::remove_file(&part);
        return Err((1, format!("FAILED: cannot write {}: {e}", target.display())));
    }
    let written = fs::read(&target).unwrap_or_default();
    if !update_sig::verify_release(&written, &rel, &[&pub32[..]]) {
        let _ = fs::remove_file(&target);
        return Err((1, format!("FAILED: {} does not verify after writing it; removed it", target.display())));
    }
    println!("Signed manifest:");
    print!("{}", String::from_utf8_lossy(&msg));
    println!("Signature file: {}", target.display());
    println!("Signature verifies with {} ({}).", pub_path.display(), fingerprint(&pub32));
    if update_sig::PUBLIC_KEYS.iter().any(|k| k == &pub32) {
        println!("This key is one of update_sig::PUBLIC_KEYS: the app will accept this release.");
        return Ok(0);
    }
    let bar = "!".repeat(100);
    println!(
        "{bar}\nWARNING: this key is NOT in update_sig::PUBLIC_KEYS. The in-app updater would REFUSE this release.\n\
         Sign with a key the app trusts, or add this key first (--show-key {}).\n{bar}",
        pub_path.display()
    );
    Ok(3)
}

// ----------------------------------------------------------------------------------------------- protected-changes

fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut match_i) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            match_i = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_i += 1;
            ti = match_i;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn protected_matches(paths: &[String]) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let p = raw.trim().replace('\\', "/");
        if p.is_empty() || !seen.insert(p.clone()) {
            continue;
        }
        for &(pat, why) in PROTECTED {
            if glob_match(pat, &p) {
                out.push((p, why));
                break;
            }
        }
    }
    out
}

fn git_lines(root: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("git failed to start: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

fn cmd_protected_changes(args: &[String]) -> u8 {
    let mut base = "main".to_string();
    let mut strict = false;
    for a in args {
        if a == "--strict" {
            strict = true;
        } else if !a.starts_with('-') {
            base = a.clone();
        }
    }
    let root = repo_root();
    let mut paths = Vec::new();
    let range = format!("{base}...HEAD");
    for git_args in [
        vec!["diff", "--no-renames", "--name-only", range.as_str()],
        vec!["diff", "--no-renames", "--name-only", "HEAD"],
        vec!["ls-files", "--others", "--exclude-standard"],
    ] {
        match git_lines(&root, &git_args) {
            Ok(mut v) => paths.append(&mut v),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }
    let hits = protected_matches(&paths);
    if hits.is_empty() {
        println!("No protected file changed since {base}.");
        return 0;
    }
    println!(
        "{} protected file(s) changed since {base}; each needs a line-by-line review by a stronger reviewer before \
         it is merged:",
        hits.len()
    );
    for (p, why) in &hits {
        println!("  {p}: {why}");
    }
    u8::from(strict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_expected_paths() {
        assert!(glob_match("agent-start/crates/*/detector.rs", "agent-start/crates/core/src/detector.rs"));
        assert!(glob_match("installer/*.iss", "installer/AgentStartRust.iss"));
        assert!(!glob_match("installer/*.iss", "installer/version.txt"));
        assert!(glob_match(".github/workflows/*", ".github/workflows/ci.yml"));
    }

    #[test]
    fn version_from_installer_name() {
        assert_eq!(version_from_name(r"dist\rust\AgentStart-Setup-2.0.0.exe").unwrap(), "2.0.0");
        assert!(version_from_name("AgentStart.exe").is_err());
        assert!(version_from_name("AgentStart-Setup-01.0.exe").is_err());
    }

    #[test]
    fn shipped_keys_enabled() {
        assert!(update_sig::enabled(&update_sig::shipped_keys()));
        assert!(valid_semver_triple(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn agents_md_protected_table_matches_xtask() {
        let md = fs::read_to_string(repo_root().join("AGENTS.md")).expect("read AGENTS.md");
        let mut table_paths: Vec<String> = Vec::new();
        let mut in_table = false;
        for line in md.lines() {
            if line.trim() == "| File | Why |" {
                in_table = true;
                continue;
            }
            if in_table {
                if line.trim().starts_with("|---") {
                    continue;
                }
                if !line.trim().starts_with('|') {
                    break;
                }
                let cols: Vec<&str> = line.split('|').collect();
                if cols.len() >= 3 {
                    let pat = cols[1].trim().trim_matches('`');
                    table_paths.push(pat.to_string());
                }
            }
        }
        let xtask_paths: Vec<String> = PROTECTED.iter().map(|(p, _)| (*p).to_string()).collect();
        assert_eq!(table_paths, xtask_paths, "AGENTS.md protected table and xtask PROTECTED list must match");
    }

    fn iss_section(iss: &str, header: &str) -> String {
        let Some((_, rest)) = iss.split_once(header) else {
            return String::new();
        };
        rest.split("\n[").next().unwrap_or(rest).to_string()
    }

    fn iss_entries(section: &str) -> Vec<String> {
        section
            .lines()
            .map(str::trim)
            .filter(|ln| !ln.is_empty() && !ln.starts_with(';'))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn installer_stays_per_user() {
        let iss = fs::read_to_string(repo_root().join("installer/AgentStartRust.iss")).expect("read iss");
        let priv_lines: Vec<String> = iss_entries(&iss)
            .into_iter()
            .filter(|ln| ln.to_ascii_lowercase().starts_with("privilegesrequired"))
            .map(|ln| ln.replace(' ', "").to_ascii_lowercase())
            .collect();
        assert_eq!(
            priv_lines,
            vec!["privilegesrequired=lowest"],
            "installer must have only PrivilegesRequired=lowest (no OverridesAllowed)"
        );
    }

    #[test]
    fn installer_opens_app_through_explorer() {
        let iss = fs::read_to_string(repo_root().join("installer/AgentStartRust.iss")).expect("read iss");
        let entries = iss_entries(&iss_section(&iss, "[Run]"));
        let start = r#"Filename: "{win}\explorer.exe"; Parameters: """{app}\{#AppExe}"""; "#;
        let want = vec![
            format!("{start}Flags: nowait; Check: ShouldRelaunch"),
            format!(r#"{start}Description: "Launch {{#AppName}}"; Flags: nowait postinstall skipifsilent"#),
        ];
        assert_eq!(entries, want, "[Run] must start the app only through Explorer");

        let code = iss.split_once("[Code]").map(|(_, c)| c.to_ascii_lowercase()).unwrap_or_default();
        assert!(!code.is_empty(), "[Code] section missing");
        for forbidden in ["exec(", "shellexec(", "execasoriginaluser(", "execandcaptureoutput(", "createprocess"] {
            assert!(!code.contains(forbidden), "[Code] must not start processes (found {forbidden})");
        }
    }

    #[test]
    fn installer_install_delete_is_exact() {
        let iss = fs::read_to_string(repo_root().join("installer/AgentStartRust.iss")).expect("read iss");
        let entries = iss_entries(&iss_section(&iss, "[InstallDelete]"));
        let old = r"{localappdata}\Programs\Hermes Controller";
        let menu = r"{userprograms}\Hermes Controller";
        let want = vec![
            r#"Type: filesandordirs; Name: "{app}\_internal"; Check: IsPythonBuildFolder"#.to_string(),
            format!(r#"Type: files; Name: "{old}\HermesController.exe""#),
            format!(r#"Type: filesandordirs; Name: "{old}\_internal""#),
            format!(r#"Type: files; Name: "{old}\unins???.exe""#),
            format!(r#"Type: files; Name: "{old}\unins???.dat""#),
            format!(r#"Type: dirifempty; Name: "{old}""#),
            format!(r#"Type: files; Name: "{menu}\Hermes Controller.lnk""#),
            format!(r#"Type: files; Name: "{menu}\Uninstall Hermes Controller.lnk""#),
            format!(r#"Type: dirifempty; Name: "{menu}""#),
            r#"Type: files; Name: "{autodesktop}\Hermes Controller.lnk""#.to_string(),
        ];
        assert_eq!(entries, want, "[InstallDelete] must only remove PyInstaller _internal and legacy Hermes files");
        for e in &entries {
            if e.starts_with("Type: filesandordirs") {
                assert!(e.contains(r#"\_internal""#), "unexpected filesandordirs entry: {e}");
            }
        }
    }

    #[test]
    fn inside_folder_catches_repo_and_allows_siblings() {
        let root = repo_root();
        assert!(inside_folder(&root.join("AGENTS.md"), &root));
        assert!(inside_folder(&root.join("agent-start").join("..").join("AGENTS.md"), &root));

        let base = std::env::temp_dir().join(format!("xtask-inside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dir_a = base.join("repo");
        let dir_b = base.join("repo-sibling");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let file_a = dir_a.join("k");
        let file_b = dir_b.join("k");
        fs::write(&file_a, b"a").unwrap();
        fs::write(&file_b, b"b").unwrap();

        assert!(inside_folder(&file_a, &dir_a));
        assert!(inside_folder(&dir_b.join("..").join("repo").join("k"), &dir_a));
        assert!(!inside_folder(&file_b, &dir_a), "sibling folder sharing prefix must not match");
        assert!(!inside_folder(&file_b, &root), "temp folder must be outside repo");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sign_release_refusals_and_e2e() {
        let root = repo_root();
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(cmd_sign_release(&[]), 2);
        assert_eq!(cmd_sign_release(&s(&["--bogus"])), 2);
        assert!(find_ssh_keygen(Some("__no_such_ssh_keygen_binary__.exe")).is_none());

        let base = std::env::temp_dir().join(format!("xtask-sign-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dist = base.join("dist");
        let keys = base.join("keys");
        fs::create_dir_all(&dist).unwrap();
        fs::create_dir_all(&keys).unwrap();
        let inst = dist.join("AgentStart-Setup-0.0.7.exe");
        let inst_bytes = b"MZ fake installer for xtask sign-release test\n".repeat(32);
        fs::write(&inst, &inst_bytes).unwrap();
        let inst_s = inst.to_string_lossy().into_owned();

        // Refuses a key inside the repo with the specific inside-repository error (not missing .pub).
        let repo_file = root.join("AGENTS.md").to_string_lossy().into_owned();
        let (code, msg) = run_sign_release(&s(&[&inst_s, "--key", &repo_file])).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("inside the repository"), "expected inside-repo refusal, got: {msg}");

        // Refuses missing key and missing installer with their specific reasons.
        let missing_key = keys.join("nope").to_string_lossy().into_owned();
        let (code, msg) = run_sign_release(&s(&[&inst_s, "--key", &missing_key])).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("key file not found"), "expected missing-key refusal, got: {msg}");

        let dummy_key = keys.join("dummy");
        fs::write(&dummy_key, b"not a real key").unwrap();
        let dummy_key_s = dummy_key.to_string_lossy().into_owned();
        let missing_inst = dist.join("AgentStart-Setup-0.0.8.exe").to_string_lossy().into_owned();
        let (code, msg) = run_sign_release(&s(&[&missing_inst, "--key", &dummy_key_s])).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("installer not found"), "expected missing-installer refusal, got: {msg}");

        let no_kg = std::env::var("AGENTSTART_TEST_NO_SSHKEYGEN").as_deref() == Ok("1");
        let kg = if no_kg { None } else { find_ssh_keygen(None) };
        if let Some(kg) = kg {
            let key = keys.join("throwaway");
            let st = Command::new(&kg)
                .args(["-t", "ed25519", "-N", "", "-C", "xtask-test", "-f"])
                .arg(&key)
                .status()
                .expect("run ssh-keygen");
            assert!(st.success(), "ssh-keygen failed to create throwaway key");

            let key_s = key.to_string_lossy().into_owned();
            let pub32 = read_public_key(&PathBuf::from(format!("{key_s}.pub"))).expect("read pubkey");

            // Bad installer name refused.
            let bad = dist.join("NotAnInstaller.exe");
            fs::write(&bad, b"x").unwrap();
            let bad_s = bad.to_string_lossy().into_owned();
            let (code, msg) = run_sign_release(&s(&[&bad_s, "--key", &key_s])).unwrap_err();
            assert_eq!(code, 2);
            assert!(msg.contains("AgentStart-Setup-"), "expected bad-name refusal, got: {msg}");

            // Signs with throwaway key -> exit 3 (not in shipped PUBLIC_KEYS), writes valid .sig.
            assert_eq!(run_sign_release(&s(&[&inst_s, "--key", &key_s])), Ok(3));
            let sig_path = PathBuf::from(format!("{inst_s}{}", update_sig::SIG_SUFFIX));
            assert!(sig_path.is_file(), ".sig must be written");
            let sig_bytes = fs::read(&sig_path).unwrap();
            let (size, sha) = size_and_sha256(&inst).unwrap();
            let rel = Release {
                repo: REPO,
                version: "0.0.7",
                asset_name: "AgentStart-Setup-0.0.7.exe",
                size,
                sha256: &sha,
            };
            assert!(update_sig::verify_release(&sig_bytes, &rel, &[&pub32[..]]));

            // Refuses to overwrite existing .sig without --force.
            let (code, msg) = run_sign_release(&s(&[&inst_s, "--key", &key_s])).unwrap_err();
            assert_eq!(code, 2);
            assert!(msg.contains("already exists"), "expected overwrite refusal, got: {msg}");
            // --force replaces it cleanly (still exit 3 for untrusted key).
            assert_eq!(run_sign_release(&s(&[&inst_s, "--key", &key_s, "--force"])), Ok(3));

            // Tampered bytes or renamed installer must fail verification.
            let renamed = Release { asset_name: "AgentStart-Setup-9.9.9.exe", version: "9.9.9", ..rel };
            assert!(!update_sig::verify_release(&sig_bytes, &renamed, &[&pub32[..]]));
            let tampered = Release { size: size + 1, ..rel };
            assert!(!update_sig::verify_release(&sig_bytes, &tampered, &[&pub32[..]]));
        }

        let _ = fs::remove_dir_all(&base);
    }
}
