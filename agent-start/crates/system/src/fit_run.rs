//! The one runner of an engine's GPU-fit tool (fit_check.py's `run`): llama-fit-params.exe from the configured
//! llama-server.exe's own folder, only after core::fit_check::gate said yes at run time. An argv LIST, never a
//! shell; stdin closed; stdout read (4 KB kept), stderr discarded; no window; the tool's folder as cwd; the app's
//! environment minus what would make a check download, contact another machine or write a file; a time limit
//! (60 s at most) after which the child this call started is ended through its own handle, never by name or pid.
//! The tool is a read-only calculator: it starts no server and loads no weights.
//!
//! Basalt's own planner (`basalt.exe … --gpu-plan`) runs the same way, behind its own rule
//! (core::fit_check::gate_basalt), only on a click and only while no engine runs: it opens the card.

use std::io::{BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_start_core::basalt_plan::{self, PlanCall};
use agent_start_core::engines::llama_fit::{self, FitFs, Largest};
use agent_start_core::fit_answer::Answer;
use agent_start_core::fit_check::{self, FitCheck, Paths, RunPlan};
use agent_start_core::llama_check::Found;
use agent_start_core::llama_finder;
use agent_start_core::llama_models;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;

use crate::job::{CREATE_SUSPENDED, Job};
use crate::proc_table::{ProcessTable, WinProcessTable};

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

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// by itself: its exit code, and the first bytes it wrote
    Exit(Option<i64>, Vec<u8>),
    TimedOut,
    Cancelled,
    /// nothing was started, or it was ended before it ran
    NotStarted,
}

/// Run a plan a gate of core::fit_check made, and nothing else: an argv LIST, never a shell; no window; stdin closed,
/// stderr discarded; at most `keep` bytes of stdout kept (the rest is drained). The child is put into a job object
/// before it runs its first instruction, so that a cancel or the time limit also ends whatever it started itself.
/// `stop(pid)` is asked about once a second with the child's pid: true ends the run as a cancel does (an engine
/// started beside it).
pub(crate) fn execute(plan: &RunPlan, keep: usize, cancel: &AtomicBool, stop: &dyn Fn(u32) -> bool) -> End {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some((prog, args)) = plan.argv.split_first() else { return End::NotStarted };
    let Some(job) = Job::new() else { return End::NotStarted };
    if cancel.load(Ordering::SeqCst) {
        return End::Cancelled;
    }
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(&plan.cwd).env_clear().envs(plan.env.iter().map(|(k, v)| (k, v)));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    let Ok(mut child) = cmd.spawn() else { return End::NotStarted };
    let out = child.stdout.take();
    let (true, Some(mut out)) = (job.adopt(&child), out) else {
        let _ = child.kill(); // the child this call started, through its own handle
        let _ = child.wait();
        return End::NotStarted;
    };
    let pid = child.id();
    // read on a thread (the rest is drained so the tool never blocks on a full pipe)
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let _reader = std::thread::spawn(move || {
        let (mut kept, mut buf) = (Vec::new(), [0u8; 4096]);
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = keep.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        let _ = done_tx.send(kept);
    });
    let deadline = Instant::now() + Duration::from_secs_f64(plan.timeout_s);
    let mut asked = Instant::now();
    let end = loop {
        if cancel.load(Ordering::SeqCst) {
            break End::Cancelled;
        }
        if asked.elapsed() >= Duration::from_secs(1) {
            asked = Instant::now();
            if stop(pid) {
                break End::Cancelled;
            }
        }
        match child.try_wait() {
            Ok(Some(s)) => break End::Exit(s.code().map(i64::from), Vec::new()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break End::TimedOut,
        }
    };
    job.end(); // the child, when it still runs, and anything it left behind (which could hold the pipe open)
    let _ = child.wait();
    // the pipe ends with the job's processes; one held open by another program is not waited for long
    match (end, done_rx.recv_timeout(Duration::from_secs(2))) {
        (End::Exit(code, _), Ok(stdout)) => End::Exit(code, stdout),
        (End::Exit(..), Err(_)) => End::NotStarted,
        (end, _) => end,
    }
}

/// Run `check` if the gate lets it; its stdout (<= 4 KB) after exit code 0, else None. Never fails.
pub fn run(check: &FitCheck, engine_program: &str) -> Option<String> {
    // the start's own pre-check runs while its engine starts: nothing stops it but its time limit
    run_until(check, engine_program, &AtomicBool::new(false), &|_| false)
}

fn run_until(check: &FitCheck, engine_program: &str, cancel: &AtomicBool, stop: &dyn Fn(u32) -> bool)
    -> Option<String> {
    // refused: nothing runs
    let plan = fit_check::gate(check, Some(engine_program), &WinPaths).ok()?;
    match execute(&plan, fit_check::MAX_STDOUT_BYTES, cancel, stop) {
        End::Exit(code, out) => fit_check::read_output(code, Some(&out)),
        _ => None,
    }
}

/// Why no planner may run now: an engine runs on this PC, whoever started it, or that cannot be told. Read from the
/// process table; no port is asked.
pub fn engine_on() -> Option<String> {
    engine_on_besides(None)
}

/// [`engine_on`], leaving out the planner this app runs (`own`: its pid).
fn engine_on_besides(own: Option<u32>) -> Option<String> {
    let Some(rows) = WinProcessTable.snapshot() else {
        return Some("The list of programs could not be read".into());
    };
    if let Some(name) = rows.iter().filter(|p| Some(p.pid) != own).find_map(|p| engine_name(&p.name)) {
        return Some(format!("{name} is running"));
    }
    crate::strata_delete::running()
}

fn engine_name(exe: &str) -> Option<&'static str> {
    match exe.to_lowercase().as_str() {
        "basalt.exe" => Some("Basalt"),
        "llama-server.exe" => Some("llama.cpp"),
        _ => None,
    }
}

/// What a planner run needs from the PC; the tests hand in recorders that start nothing.
pub struct Planner<'a> {
    pub paths: &'a dyn Paths,
    /// why none may run now ([`engine_on`])
    pub engine_on: &'a dyn Fn() -> Option<String>,
    pub start: &'a dyn Fn(&RunPlan) -> End,
    /// whether that basalt.exe knows `--gpu-plan` (read from the file, never by running it)
    pub knows_plan: &'a dyn Fn(&str) -> bool,
}

/// Does the program's file hold the flag as one of its own (`\0--gpu-plan\0` in its table of flags)? A Basalt
/// that does not know it would take the plan for a start, or refuse it; it is not asked. Read in pieces, never run.
pub fn knows_flag(program: &str, flag: &str) -> bool {
    let want = [&b"\0"[..], flag.as_bytes(), b"\0"].concat();
    let Ok(mut f) = std::fs::File::open(program) else { return false };
    let (mut buf, mut tail) = (vec![0u8; 1 << 20], Vec::new());
    loop {
        let Ok(n) = f.read(&mut buf) else { return false };
        if n == 0 {
            return false;
        }
        tail.extend_from_slice(&buf[..n]);
        if tail.windows(want.len()).any(|w| w == want.as_slice()) {
            return true;
        }
        let keep = tail.len().saturating_sub(want.len());
        tail.drain(..keep);
    }
}

/// Ask Basalt's planner. `program`: the row's basalt.exe; `configured`: the one in the settings. Err: why there is no
/// answer ("" when it was cancelled).
pub fn ask_basalt(call: &PlanCall, program: &str, configured: Option<&str>, pc: &Planner) -> Result<Answer, String> {
    let plan = fit_check::gate_basalt(program, &call.args, configured, pc.paths)
        .map_err(|why| format!("Basalt was not asked: {why}"))?;
    if !(pc.knows_plan)(program) {
        return Err("This Basalt has no --gpu-plan: update Basalt to check".into());
    }
    // the last thing before the start
    if let Some(why) = (pc.engine_on)() {
        return Err(format!("{why} · turn the engine off to check"));
    }
    match (pc.start)(&plan) {
        End::Exit(code, out) => match fit_check::read_plan_output(code, &out) {
            Some(text) if code == Some(0) => Ok(basalt_plan::read_plan(&text, call)),
            Some(text) => Ok(basalt_plan::read_refusal(&text)),
            None => Err("Basalt gave no plan".into()),
        },
        End::TimedOut => Err(format!("Basalt gave no plan within {:.0} seconds", plan.timeout_s)),
        // stopped: by the user, or by an engine that started beside it
        End::Cancelled => Err((pc.engine_on)().map(|why| format!("{why} · turn the engine off to check"))
            .unwrap_or_default()),
        End::NotStarted => Err("Basalt could not be started".into()),
    }
}

/// [`ask_basalt`] on this PC. Blocking (60 s at most): on a worker. `cancel` ends it at once.
pub fn basalt_plan_now(call: &PlanCall, program: &str, configured: Option<&str>, cancel: &AtomicBool)
    -> Result<Answer, String> {
    // one byte more than is read: a longer answer is seen to be longer
    let stop = |own: u32| engine_on_besides(Some(own)).is_some();
    let start = |p: &RunPlan| execute(p, fit_check::MAX_PLAN_BYTES + 1, cancel, &stop);
    let knows = |p: &str| knows_flag(p, basalt_plan::PLAN_FLAG);
    ask_basalt(call, program, configured, &Planner { paths: &WinPaths, engine_on: &engine_on, start: &start,
                                                     knows_plan: &knows })
}

/// llama.cpp's fit tool for a Check fit of `cfg` (the row's settings, not saved): whether every layer goes on the
/// card, then the largest context for which they would. Each run goes through `run` (fit_check's gate and runner on
/// this PC), and only while no engine runs; `found.need` is the caller's. Err: why there is no answer ("": cancelled).
pub fn ask_llama(
    cfg: &PyValue,
    mut found: Found,
    fs: &dyn FitFs,
    nvidia: bool,
    engine_on: &dyn Fn() -> Option<String>,
    run: &mut dyn FnMut(&FitCheck) -> Option<String>,
    cancel: &AtomicBool,
) -> Result<Found, String> {
    let Some(chk) = llama_fit::fit_check(cfg, fs) else {
        found.no_tool = llama_fit::fit_block_reason(cfg, fs).unwrap_or_else(|| "no llama-fit-params.exe".into());
        return Ok(found);
    };
    let mut guarded = |c: &FitCheck| -> Option<String> {
        // the last thing before each start
        if cancel.load(Ordering::SeqCst) || engine_on().is_some() {
            return None;
        }
        run(c)
    };
    let stopped = |cancel: &AtomicBool| -> Option<String> {
        if cancel.load(Ordering::SeqCst) {
            return Some(String::new());
        }
        engine_on().map(|why| format!("{why} · turn the engine off to check"))
    };
    if let Some(why) = stopped(cancel) {
        return Err(why);
    }
    let out = guarded(&chk);
    if let Some(why) = stopped(cancel) {
        return Err(why);
    }
    found.tool = Some(llama_fit::parse_fit(out.as_deref().unwrap_or(""), cfg, fs));
    if llama_fit::fit_largest_reason(cfg, nvidia, fs).is_none() {
        let largest = llama_fit::largest_context(cfg, nvidia, fs, &mut guarded);
        if let Some(why) = stopped(cancel) {
            return Err(why);
        }
        found.largest = Some(largest);
    }
    Ok(found)
}

/// [`ask_llama`] on this PC. Blocking (up to three runs of 20 s): on a worker. `cancel` ends a run at once.
pub fn llama_check_now(cfg: &PyValue, found: Found, cancel: &AtomicBool) -> Result<Found, String> {
    let Some(prog) = llama_models::configured_program(cfg) else {
        return Ok(Found { no_tool: "choose a build first".into(), ..found });
    };
    let stop = |own: u32| engine_on_besides(Some(own)).is_some();
    let mut run = |c: &FitCheck| run_until(c, &prog, cancel, &stop);
    ask_llama(cfg, found, &WinFitFs, has_nvidia(), &engine_on, &mut run, cancel)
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

    /// What the fake programs below are told by: this test program itself, started again.
    const FAKE: &str = "AS_FIT_FAKE";

    /// Not a test of its own: the fake planner and the child it starts (they do nothing unless FAKE is set).
    #[test]
    fn fake_program() {
        let Ok(what) = std::env::var(FAKE) else { return };
        if what == "answer" {
            println!("\n{{\"error\": \"from the fake\"}}");
            return;
        }
        if what == "flood" {
            print!("{}", "x".repeat(300_000));
            return;
        }
        if what != "child" {
            // a planner that starts a program of its own, says which one, and then hangs (or ends before it)
            #[allow(clippy::zombie_processes)] // left running on purpose: the job has to end it
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "fit_run::tests::fake_program", "--nocapture"])
                .env(FAKE, "child")
                .spawn()
                .unwrap();
            std::fs::write(std::env::var("AS_FIT_PID").unwrap(), child.id().to_string()).unwrap();
            if what == "leave" {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(40));
    }

    fn fake(what: &str, timeout_s: f64) -> (RunPlan, std::path::PathBuf) {
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let pid = std::env::temp_dir().join(format!("as-fit-{}-{what}-{timeout_s}", std::process::id()));
        let _ = std::fs::remove_file(&pid);
        let mut env = WinPaths.env_vars();
        env.push((FAKE.into(), what.into()));
        env.push(("AS_FIT_PID".into(), pid.to_string_lossy().into_owned()));
        let argv = [exe.as_str(), "--exact", "fit_run::tests::fake_program", "--nocapture"].map(String::from).to_vec();
        (RunPlan { argv, cwd: std::env::temp_dir().to_string_lossy().into_owned(), timeout_s, env }, pid)
    }

    /// The fake's own child is gone (its pid names no program, or another one).
    fn assert_gone(pid_file: &std::path::Path) {
        let pid: u32 = std::fs::read_to_string(pid_file).expect("the fake started its child").parse().unwrap();
        let me = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        let there = || WinProcessTable.snapshot().unwrap().iter().any(|p| p.pid == pid && p.name == me);
        let until = Instant::now() + Duration::from_secs(5);
        while there() {
            assert!(Instant::now() < until, "the child of the fake was left behind");
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_file(pid_file);
    }

    #[test]
    fn a_run_that_takes_too_long_leaves_nothing_behind() {
        let (plan, pid) = fake("hang", 3.0);
        let t = Instant::now();
        assert_eq!(execute(&plan, 100, &AtomicBool::new(false), &|_| false), End::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(15));
        assert_gone(&pid);
    }

    #[test]
    fn a_cancel_ends_the_run_and_what_it_started() {
        let (plan, pid) = fake("hang", 30.0);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let (c, file) = (cancel.clone(), pid.clone());
        let stopper = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(15);
            while std::fs::read_to_string(&file).unwrap_or_default().is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            c.store(true, Ordering::SeqCst);
        });
        assert_eq!(execute(&plan, 100, &cancel, &|_| false), End::Cancelled);
        stopper.join().unwrap();
        assert_gone(&pid);
        // cancelled before it began: nothing starts
        let (plan, pid) = fake("hang", 31.0);
        assert_eq!(execute(&plan, 100, &cancel, &|_| false), End::Cancelled);
        assert!(!pid.exists());
    }

    #[test]
    fn a_child_left_by_a_run_that_ended_is_ended_too() {
        let (plan, pid) = fake("leave", 20.0);
        let t = Instant::now();
        assert!(matches!(execute(&plan, 100, &AtomicBool::new(false), &|_| false), End::Exit(Some(0), _)));
        assert!(t.elapsed() < Duration::from_secs(15), "its child holds the pipe: it was waited for");
        assert_gone(&pid);
    }

    #[test]
    fn the_answer_comes_back_and_a_long_one_is_cut() {
        let off = AtomicBool::new(false);
        let End::Exit(Some(0), out) = execute(&fake("answer", 20.0).0, 4096, &off, &|_| false) else { panic!() };
        assert!(String::from_utf8(out).unwrap().contains("from the fake"));
        let End::Exit(Some(0), out) = execute(&fake("flood", 20.0).0, 1000, &off, &|_| false) else { panic!() };
        assert_eq!(out.len(), 1000);
    }

    struct Fs;

    impl Paths for Fs {
        fn abspath(&self, p: &str) -> String {
            ntpath::normpath(p)
        }
        fn realpath(&self, p: &str) -> String {
            ntpath::normpath(p)
        }
        fn exists(&self, _p: &str) -> bool {
            true
        }
        fn env_vars(&self) -> Vec<(String, String)> {
            Vec::new()
        }
    }

    const EXE: &str = r"D:\b\bin\basalt.exe";

    /// ask_basalt with a recorder in place of the start: (the answer, how many times it started)
    fn ask(program: &str, on: Option<&str>, end: End) -> (Result<Answer, String>, usize) {
        ask_with(program, on, end, true)
    }

    fn ask_with(program: &str, on: Option<&str>, end: End, knows: bool) -> (Result<Answer, String>, usize) {
        let launch: Vec<String> = ["serve", r"D:\m\a.basalt", "--kv", "int8"].map(String::from).to_vec();
        let call = basalt_plan::plan_call(&launch).unwrap();
        let started = std::cell::Cell::new(0);
        let start = |p: &RunPlan| {
            assert_eq!(p.argv.last().map(String::as_str), Some("--gpu-plan"));
            started.set(started.get() + 1);
            end.clone()
        };
        let before = std::cell::Cell::new(false);
        let engine_on = || {
            before.set(before.get() || started.get() == 0);
            on.map(str::to_string)
        };
        let knows = |p: &str| {
            assert_eq!(p, EXE);
            knows
        };
        let pc = Planner { paths: &Fs, engine_on: &engine_on, start: &start, knows_plan: &knows };
        let res = ask_basalt(&call, program, Some(EXE), &pc);
        assert!(before.get() || started.get() == 0, "asked before the start");
        (res, started.get())
    }

    #[test]
    fn a_basalt_without_the_plan_flag_is_not_asked() {
        let (a, n) = ask_with(EXE, None, End::NotStarted, false);
        assert_eq!((a.unwrap_err().as_str(), n), ("This Basalt has no --gpu-plan: update Basalt to check", 0));
    }

    #[test]
    fn the_flag_is_read_from_the_programs_file() {
        let d = std::env::temp_dir().join(format!("as-fit-flag-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let file = |name: &str, tail: &[u8]| {
            // across the reader's 1 MiB pieces
            let mut b = vec![b'x'; (1 << 20) - 4];
            b.extend_from_slice(tail);
            let p = d.join(name);
            std::fs::write(&p, b).unwrap();
            p.to_string_lossy().into_owned()
        };
        assert!(knows_flag(&file("a.exe", b"\0--gpu-plan\0rest"), "--gpu-plan"));
        assert!(!knows_flag(&file("b.exe", b"\0--gpu-plans\0"), "--gpu-plan"), "another flag");
        assert!(!knows_flag(&file("c.exe", b"only with --gpu-plan."), "--gpu-plan"), "a sentence, not its table");
        assert!(!knows_flag(&d.join("none.exe").to_string_lossy(), "--gpu-plan"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_engine_that_starts_beside_the_planner_ends_it() {
        let (plan, pid) = fake("hang", 32.0);
        let t = Instant::now();
        let seen = std::sync::Mutex::new(None);
        let stop = |own: u32| {
            *seen.lock().unwrap() = Some(own);
            std::fs::read_to_string(&pid).is_ok_and(|p| !p.is_empty())
        };
        assert_eq!(execute(&plan, 100, &AtomicBool::new(false), &stop), End::Cancelled);
        assert!(t.elapsed() < Duration::from_secs(20) && seen.lock().unwrap().is_some(), "asked with its pid");
        assert_gone(&pid);
    }

    #[test]
    fn basalt_is_asked_only_while_no_engine_runs() {
        let docs = include_str!("../../../../tests/fixtures/fit/basalt_plan_docs.json");
        let good = || End::Exit(Some(0), docs.as_bytes().to_vec());
        let (a, n) = ask(EXE, None, good());
        assert_eq!((a.unwrap().largest, n), (Some(977_920), 1));
        let (a, n) = ask(EXE, Some("Strata is running"), good());
        assert_eq!((a.unwrap_err().as_str(), n), ("Strata is running · turn the engine off to check", 0));
        let (a, n) = ask(r"D:\other\basalt.exe", None, good());
        assert!(a.is_err() && n == 0, "refused by the gate: nothing starts");
    }

    #[test]
    fn a_run_without_an_answer_says_why() {
        let why = |end| ask(EXE, None, end).0.unwrap_err();
        assert_eq!(why(End::TimedOut), "Basalt gave no plan within 60 seconds");
        assert_eq!(why(End::Exit(Some(1), b"{}".to_vec())), "Basalt gave no plan");
        // it failed (2): only its error counts, never the figures beside it
        let docs = include_str!("../../../../tests/fixtures/fit/basalt_plan_docs.json");
        let (a, _) = ask(EXE, None, End::Exit(Some(2), docs.as_bytes().to_vec()));
        assert_eq!(a.unwrap().verdict, agent_start_core::fit_answer::Verdict::Unknown);
        assert_eq!(why(End::Exit(Some(0), vec![b'x'; fit_check::MAX_PLAN_BYTES + 1])), "Basalt gave no plan");
        assert_eq!(why(End::NotStarted), "Basalt could not be started");
        assert_eq!(why(End::Cancelled), "", "the user stopped it: nothing to say");
        let (a, _) = ask(EXE, None, End::Cancelled);
        assert_eq!(a.unwrap_err(), "", "no engine: it was the user");
    }

    struct LlamaFs;
    impl FitFs for LlamaFs {
        fn isfile(&self, _: &str) -> bool {
            true
        }
        fn isdir(&self, _: &str) -> bool {
            false
        }
        fn block_count(&self, _: &str) -> Option<i64> {
            Some(32)
        }
    }

    /// ask_llama with a recorder in place of the tool: (the answer, the runs it made)
    fn llama(on: Option<&str>, answers: &[&str], cancel_after: Option<usize>) -> (Result<Found, String>, usize) {
        llama_on_after(on, 0, answers, cancel_after)
    }

    /// ... with the engine on once `after` runs were made
    fn llama_on_after(on: Option<&str>, after: usize, answers: &[&str], cancel_after: Option<usize>)
        -> (Result<Found, String>, usize) {
        let cfg = agent_start_core::pyjson::from_serde(&serde_json::json!({
            "launch_cmd": [r"C:\l\llama-server.exe", "-m", r"C:\m\x.gguf", "-c", "8192"]}));
        let (cancel, runs) = (AtomicBool::new(false), std::cell::Cell::new(0));
        let mut run = |c: &FitCheck| {
            assert!(c.program.ends_with("llama-fit-params.exe"), "{c:?}");
            runs.set(runs.get() + 1);
            if cancel_after == Some(runs.get()) {
                cancel.store(true, Ordering::SeqCst);
            }
            answers.get(runs.get() - 1).map(|a| a.to_string())
        };
        let engine_on = || on.filter(|_| runs.get() >= after).map(str::to_string);
        let found = Found { need: Some(5.0), ..Found::default() };
        (ask_llama(&cfg, found, &LlamaFs, true, &engine_on, &mut run, &cancel), runs.get())
    }

    #[test]
    fn an_engine_that_starts_between_the_tools_runs_gets_no_more() {
        let answers = ["-c 8192 -ngl -1", "-c 32768 -ngl -1", "-c 32768 -ngl -1"];
        let (f, n) = llama_on_after(Some("llama.cpp is running"), 2, &answers, None);
        assert_eq!((f.unwrap_err().as_str(), n), ("llama.cpp is running · turn the engine off to check", 2));
    }

    #[test]
    fn llamas_tool_is_asked_only_while_no_engine_runs() {
        let (f, n) = llama(None, &["-c 8192 -ngl -1", "-c 32768 -ngl -1", "-c 32768 -ngl -1"], None);
        let f = f.unwrap();
        assert_eq!((f.tool.and_then(|t| t.fits), f.largest, f.need, n), (Some(true), Some(Largest::Ok(32768)),
                   Some(5.0), 3));
        let (f, n) = llama(Some("Basalt is running"), &[], None);
        assert_eq!((f.unwrap_err().as_str(), n), ("Basalt is running · turn the engine off to check", 0));
        let (f, n) = llama(None, &["-c 8192 -ngl 20"], Some(1));
        assert_eq!((f.unwrap_err().as_str(), n), ("", 1), "cancelled: no second run, nothing to say");
        let (f, _) = llama(None, &["what"], None);
        assert_eq!(f.unwrap().tool.and_then(|t| t.fits), None, "an answer it cannot read is no answer");
    }

    #[test]
    fn the_engines_are_known_by_their_programs() {
        assert_eq!(engine_name("Basalt.exe"), Some("Basalt"));
        assert_eq!(engine_name("llama-server.exe"), Some("llama.cpp"));
        assert_eq!(engine_name("basalt-bench.exe"), None);
    }
}
