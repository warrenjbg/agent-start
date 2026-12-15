//! The one runner of an engine's GPU-fit tool (fit_check.py's `run`): llama-fit-params.exe from the configured
//! llama-server.exe's own folder, only after core::fit_check::gate said yes at run time. An argv LIST, never a
//! shell; stdin closed; stdout read (4 KB kept), stderr discarded; no window; the tool's folder as cwd; the app's
//! environment minus what would make a check download, contact another machine or write a file; a time limit
//! (60 s at most) after which the child this call started is ended through its own handle, never by name or pid.
//! The tool is a read-only calculator: it starts no server and loads no weights.

use std::io::{BufReader, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_start_core::engines::llama_fit::{self, FitFs, Largest};
use agent_start_core::fit_check::{self, FitCheck, Paths};
use agent_start_core::llama_finder;
use agent_start_core::llama_models;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;

/// The PC behind the gate's path questions.
pub struct WinPaths;

impl Paths for WinPaths {
    fn abspath(&self, p: &str) -> String {
        if ntpath::isabs(p) {
            return ntpath::normpath(p);
        }
        let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        ntpath::normpath(&ntpath::join(&cwd, p))
    }
    fn realpath(&self, p: &str) -> String {
        crate::model_files::realpath(p).unwrap_or_else(|| self.abspath(p))
    }
    fn exists(&self, p: &str) -> bool {
        std::path::Path::new(p).is_file()
    }
    fn env_vars(&self) -> Vec<(String, String)> {
        std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
    }
}

/// The PC behind the fit rules: two existence checks and the model's GGUF header (metadata only, bounded).
pub struct WinFitFs;

impl FitFs for WinFitFs {
    fn isfile(&self, p: &str) -> bool {
        std::path::Path::new(p).is_file()
    }
    fn isdir(&self, p: &str) -> bool {
        std::path::Path::new(p).is_dir()
    }
    fn block_count(&self, p: &str) -> Option<i64> {
        llama_fit::gguf_block_count(BufReader::new(std::fs::File::open(p).ok()?))
    }
}

/// Run `check` if the gate lets it; its stdout (<= 4 KB) after exit code 0, else None. Never fails.
pub fn run(check: &FitCheck, engine_program: &str) -> Option<String> {
    let plan = match fit_check::gate(check, Some(engine_program), &WinPaths) {
        Ok(p) => p,
        Err(_why) => return None, // refused: nothing runs
    };
    let (prog, args) = plan.argv.split_first()?;
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(&plan.cwd).env_clear().envs(plan.env.iter().map(|(k, v)| (k, v)));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    // read on a thread, keeping the first 4 KB (the rest is drained so the tool never blocks on a full pipe)
    let reader = std::thread::spawn(move || {
        let (mut kept, mut buf) = (Vec::new(), [0u8; 4096]);
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = fit_check::MAX_STDOUT_BYTES.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    });
    let deadline = Instant::now() + Duration::from_secs_f64(plan.timeout_s);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break None,
        }
    };
    let Some(status) = status else {
        let _ = child.kill(); // the child this call started, through its own handle
        let _ = child.wait();
        return None;
    };
    let stdout = reader.join().ok()?;
    fit_check::read_output(status.code().map(i64::from), Some(&stdout))
}

/// app_workers.FIT_PRECHECK_WAIT_S: a start waits at most this long for the GPU-fit pre-check.
pub const FIT_PRECHECK_WAIT_S: f64 = 6.0;

/// The engine's GPU-fit pre-check for this start (app_workers._fit_check_worker): Some(false) = it will not fully
/// fit on the GPU, Some(true) = it fits, None = no answer (no check for this config, the tool refused or silent, or
/// no answer within FIT_PRECHECK_WAIT_S). The tool runs only through run() (beside the saved llama-server.exe). A
/// start never depends on it. Blocking up to FIT_PRECHECK_WAIT_S: call it from a worker thread.
pub fn precheck(cfg: &PyValue) -> Option<bool> {
    let prog = llama_models::configured_program(cfg)?;
    let mut chk = llama_fit::fit_check(cfg, &WinFitFs)?;
    // as Python: `min(timeout or WAIT, WAIT - 1)` (0, NaN or junk get the full wait)
    let t = if chk.timeout_s.is_finite() && chk.timeout_s > 0.0 { chk.timeout_s } else { FIT_PRECHECK_WAIT_S };
    chk.timeout_s = t.min(FIT_PRECHECK_WAIT_S - 1.0);
    let cfg = cfg.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("fit-run".into())
        .spawn(move || {
            let out = run(&chk, &prog).unwrap_or_default();
            let _ = tx.send(llama_fit::parse_fit(&out, &cfg, &WinFitFs).fits);
        })
        .ok()?;
    // the tool's own limit ends it; an answer later than this is not waited for
    rx.recv_timeout(Duration::from_secs_f64(FIT_PRECHECK_WAIT_S)).ok().flatten()
}

/// True when the NVIDIA driver is installed (its nvml.dll exists; it is not loaded).
pub fn has_nvidia() -> bool {
    let env: Vec<(String, String)> = std::env::vars().collect();
    llama_finder::has_nvidia(&env, &|p| std::path::Path::new(p).is_file())
}

/// Why the largest context cannot be measured for this config, or None.
pub fn largest_reason(cfg: &PyValue) -> Option<String> {
    llama_fit::fit_largest_reason(cfg, has_nvidia(), &WinFitFs)
}

/// The largest context that fits the GPU for this config: up to two runs of the tool. Blocking (up to 2 x 20 s):
/// call it from a worker thread.
pub fn largest(cfg: &PyValue) -> Largest {
    let Some(prog) = llama_models::configured_program(cfg) else { return Largest::Failed };
    llama_fit::largest_context(cfg, has_nvidia(), &WinFitFs, &mut |chk| run(chk, &prog))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_refuses_before_anything_starts() {
        // none of these can start a process: the gate refuses each, and no such file exists anyway
        let chk = |program: &str| FitCheck { program: program.into(), args: vec![], timeout_s: 5.0 };
        let engine = r"C:\definitely\not\here\llama-server.exe";
        assert_eq!(run(&chk(r"C:\definitely\not\here\llama-fit-params.exe"), engine), None, "no such file");
        assert_eq!(run(&chk(r"C:\definitely\not\here\other.exe"), engine), None, "not the fit tool");
        assert_eq!(run(&chk(r"C:\elsewhere\llama-fit-params.exe"), engine), None, "not beside the server");
        assert_eq!(run(&chk(engine), engine), None, "the server itself");
    }

    #[test]
    fn the_header_is_read_from_a_file() {
        let d = std::env::temp_dir().join(format!("as-fit-run-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("m.gguf");
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        for (k, t) in [("general.architecture", 8u32), ("llama.block_count", 4u32)] {
            b.extend((k.len() as u64).to_le_bytes());
            b.extend(k.as_bytes());
            b.extend(t.to_le_bytes());
            if t == 8 {
                b.extend(5u64.to_le_bytes());
                b.extend(b"llama");
            } else {
                b.extend(32u32.to_le_bytes());
            }
        }
        std::fs::write(&p, b).unwrap();
        assert_eq!(WinFitFs.block_count(&p.to_string_lossy()), Some(32));
        assert_eq!(WinFitFs.block_count(&d.join("none.gguf").to_string_lossy()), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
