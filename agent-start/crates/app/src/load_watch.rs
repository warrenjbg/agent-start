//! The load progress while the engine starts (main._progress_tick / _log_reader) and the engine log's verdict on
//! how the model loaded (main._check_engine_log: full-RAM, Low-RAM, waiting for RAM). Read-only: the run's own log
//! (the one this app made in its data folder) and, for Strata, the engine log its run config names. A worker reads
//! them once a second while a start runs (and a little after); the window only parses the text it was handed.

use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::engine_log::{self, EngineLoad, Mode};
use agent_start_core::load_progress::{self, PhaseTracker, TAIL_BYTES};

/// The engine log is read at most this much past the start (the load verdict is written early in a run).
const ENGINE_LOG_MAX: u64 = 1024 * 1024;
/// After the model is ready, the engine log is read a little longer: its verdict may come with the last lines.
pub const AFTER_READY_S: f64 = 15.0;

/// What the worker hands the window: the run log's tail and the engine log's verdict.
#[derive(Default)]
struct Shared {
    run_log: Option<String>,
    text: String,
    report: Option<EngineLoad>,
}

/// One start's (or one adopted run's) reading.
#[derive(Default)]
pub struct LoadWatch {
    shared: Arc<Mutex<Shared>>,
    token: Arc<AtomicU64>,
    tracker: PhaseTracker,
    /// the best progress shown so far: a phase line that scrolled out of the tail never moves the bar back
    best: f64,
    /// a report this run already has (kept once the worker ended)
    pub report: Option<EngineLoad>,
}

/// The run's progress for the window: phase label, 0..1, detail ("about 45 GB").
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub label: String,
    pub frac: f64,
    pub detail: Option<String>,
}

impl LoadWatch {
    /// A new start (`own`: this app's launch, the engine log read from where it ends now; else an adopted run, its
    /// latest run). `engine_log`: Strata's engine log (None for other engines).
    pub fn start(&mut self, engine_log: Option<String>, own: bool) {
        let mine = self.token.fetch_add(1, Ordering::SeqCst) + 1;
        *self.shared.lock().unwrap() = Shared::default();
        (self.tracker, self.best, self.report) = (PhaseTracker::new(), 0.0, None);
        let (shared, token) = (self.shared.clone(), self.token.clone());
        let from = if own { engine_log.as_deref().map(|p| file_len(p).unwrap_or(0)) } else { None };
        let _ = std::thread::Builder::new().name("load-watch".into()).spawn(move || {
            while token.load(Ordering::SeqCst) == mine {
                let run_log = shared.lock().unwrap().run_log.clone();
                let text = run_log.as_deref().map(read_tail).unwrap_or_default();
                let report = engine_log.as_deref().and_then(|p| read_report(p, from));
                {
                    let mut s = shared.lock().unwrap();
                    s.text = text;
                    if report.is_some() {
                        s.report = report;
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    /// The reading ends (the run serves for a while now, stopped, or another start began).
    pub fn stop(&mut self) {
        self.report = self.report();
        self.token.fetch_add(1, Ordering::SeqCst);
    }

    /// The run's own log (the supervisor's status names it once the launch made it).
    pub fn set_run_log(&self, path: Option<&str>) {
        let mut s = self.shared.lock().unwrap();
        if s.run_log.as_deref() != path {
            s.run_log = path.map(String::from);
        }
    }

    /// The run's own log, as the supervisor named it.
    pub fn run_log(&self) -> Option<String> {
        self.shared.lock().unwrap().run_log.clone()
    }

    /// The engine log's verdict so far (None: unknown, or the engine has none).
    pub fn report(&self) -> Option<EngineLoad> {
        self.shared.lock().unwrap().report.clone().or_else(|| self.report.clone())
    }

    /// The progress after `elapsed_s` of loading, against the usual load time.
    pub fn progress(&mut self, engine_id: &str, elapsed_s: f64, expected_s: Option<f64>) -> Progress {
        let text = self.shared.lock().unwrap().text.clone();
        let p = if engine_id == "strata" {
            let p = self.tracker.parse(&text, elapsed_s, expected_s);
            Progress { label: p.label.to_string(), frac: p.frac, detail: p.detail }
        } else {
            // llama.cpp reports no percentage in single-model mode: a phase label, a time-based bar
            let frac = expected_s.filter(|e| *e > 0.0).map_or(0.0, |e| (elapsed_s / e).min(0.95)).max(0.0);
            Progress { label: llama_phase(&text).to_string(), frac, detail: None }
        };
        self.best = self.best.max(p.frac);
        Progress { frac: self.best, ..p }
    }
}

/// llama-server's start-up phases (engines/llama_cpp._PHASES), furthest first.
pub fn llama_phase(text: &str) -> &'static str {
    let lines = || text.lines().map(strip_ansi);
    let srv = |l: &str, tail: &str| l.trim_start().starts_with("srv") && l.contains(':') && l.contains(tail);
    if lines().any(|l| srv(&l, "model loaded") && l.trim_end().ends_with("model loaded")) {
        "Model loaded"
    } else if lines().any(|l| l.contains("KV buffer size") && l.contains('=')) {
        "Setting up the context"
    } else if text.contains("loading model tensors, this can take a while") {
        "Loading model weights"
    } else if lines().any(|l| srv(&l, "loading model '")) {
        "Loading model"
    } else {
        "Starting llama-server"
    }
}

/// A log line without its colour codes (ESC [ … letter).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut it = line.chars().peekable();
    while let Some(ch) = it.next() {
        if ch == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            for c in it.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn file_len(path: &str) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// The last 64 KB of a log ('' if unreadable): load_progress.read_tail.
fn read_tail(path: &str) -> String {
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let Ok(size) = f.seek(SeekFrom::End(0)) else { return String::new() };
    let _ = f.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES as u64)));
    let mut raw = Vec::new();
    let _ = f.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).into_owned()
}

/// The verdict of the run in Strata's engine log: written since byte `from` (this app's start), else the latest
/// run in its last MB. None while the run has not said anything yet.
fn read_report(path: &str, from: Option<u64>) -> Option<EngineLoad> {
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    let start = match from {
        Some(at) if at <= size => at,
        Some(_) => 0, // the log was replaced since the launch: all of it is this run's
        None => size.saturating_sub(ENGINE_LOG_MAX),
    };
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut raw = Vec::new();
    f.by_ref().take(ENGINE_LOG_MAX).read_to_end(&mut raw).ok()?;
    let text = engine_log::tail_text(&raw, from.is_none() && start > 0);
    let (run, _) = engine_log::last_run(&text)?;
    let load = engine_log::parse(run);
    (load.mode != Mode::Unknown).then_some(load)
}

/// The engine log Strata's run config names (its "log"), for the configured launcher. None for other engines.
pub fn strata_engine_log(cfg: &serde_json::Value) -> Option<String> {
    if agent_start_core::engines::backend_of(cfg) != "strata" {
        return None;
    }
    let run_cfg = agent_start_core::engines::strata::config_path(cfg)?;
    let parsed = agent_start_core::strata_tuning::parse_run_config(&std::fs::read(run_cfg).ok()?)?;
    match parsed.get("log")? {
        agent_start_core::pyjson::PyValue::Str(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// "1:05" for the usual load time.
pub fn usually(expected_s: Option<f64>) -> String {
    expected_s.filter(|e| *e > 0.0).map(|e| format!("usually {}", load_progress::fmt_elapsed(e))).unwrap_or_default()
}

/// main._on_ready: the usual load time after a cold load of `elapsed` s (adopting a running server is ~instant).
pub fn learn_expected(old: f64, elapsed: f64) -> Option<f64> {
    (elapsed > 15.0).then(|| if old <= 0.0 { elapsed } else { elapsed.max(0.5 * old + 0.5 * elapsed) })
}

/// How long the run has been ready: the reading goes on until AFTER_READY_S.
pub fn reading_done(ready_at: Option<Instant>) -> bool {
    ready_at.is_some_and(|t| t.elapsed().as_secs_f64() >= AFTER_READY_S)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llama_phases_like_python() {
        assert_eq!(llama_phase(""), "Starting llama-server");
        assert_eq!(llama_phase("srv    load_model: loading model 'C:\\m\\a.gguf'\n"), "Loading model");
        let t = "srv    load_model: loading model 'a'\nllama_model_load: loading model tensors, this can take a while";
        assert_eq!(llama_phase(t), "Loading model weights");
        assert_eq!(llama_phase(&format!("{t}\nllama_kv_cache: KV buffer size =  1024 MiB")), "Setting up the context");
        let done = format!("{t}\n\x1b[32msrv  load_model: model loaded\x1b[0m  \n");
        assert_eq!(llama_phase(&done), "Model loaded");
        assert_eq!(llama_phase("srv  x: model loaded later on\n"), "Starting llama-server", "not at the line's end");
    }

    #[test]
    fn the_usual_load_time_learns_from_cold_loads_only() {
        assert_eq!(learn_expected(0.0, 10.0), None, "an adopted / warm start teaches nothing");
        assert_eq!(learn_expected(0.0, 40.0), Some(40.0));
        assert_eq!(learn_expected(60.0, 40.0), Some(50.0), "halfway");
        assert_eq!(learn_expected(30.0, 90.0), Some(90.0), "a slower load counts in full");
        assert_eq!(usually(Some(65.0)), "usually 1:05");
        assert_eq!(usually(None), "");
    }

    #[test]
    fn the_bar_never_goes_back() {
        let mut w = LoadWatch::default();
        w.shared.lock().unwrap().text = "Loading the experts into RAM (about 45 GB)".into();
        let p = w.progress("strata", 30.0, Some(60.0));
        assert_eq!((p.label.as_str(), p.detail.as_deref()), ("Loading experts into RAM", Some("about 45 GB")));
        let before = p.frac;
        w.shared.lock().unwrap().text = String::new(); // the phase line scrolled out of the tail
        assert!(w.progress("strata", 31.0, Some(60.0)).frac >= before);
    }

    #[test]
    fn the_engine_log_verdict_is_this_runs() {
        let dir = std::env::temp_dir().join(format!("agent-start-loadwatch-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("engine.log");
        let fixture = |raw: &[u8]| String::from_utf8_lossy(raw).replace("\r\n", "\n");
        let old = fixture(include_bytes!("../../../../tests/fixtures/engine_logs/low_ram_iq3_s.log"));
        std::fs::write(&log, &old).unwrap();
        let p = log.to_string_lossy().into_owned();
        assert_eq!(read_report(&p, None).map(|l| l.mode), Some(Mode::LowRam), "adopted: the latest run");
        let at = file_len(&p).unwrap();
        assert_eq!(read_report(&p, Some(at)), None, "our start: the last run's verdict says nothing about it");
        let mut both = old.clone();
        both.push_str(&fixture(include_bytes!("../../../../tests/fixtures/engine_logs/full_ram_iq3_s.log")));
        std::fs::write(&log, both).unwrap();
        assert_eq!(read_report(&p, Some(at)).map(|l| l.mode), Some(Mode::FullRam));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
