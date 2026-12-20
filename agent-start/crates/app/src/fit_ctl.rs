//! "Check fit" on the Models page: will a model load with the settings its row would start with (a Context or
//! Pictures choice not used yet included), how much VRAM and RAM it needs, how much is free, and where the answer
//! comes from. One check at a time, only on a click, on a worker; a cancel, another setting or an engine that starts
//! drops it, and an answer that comes after that is never shown.
//!
//! A check changes no setting, starts or switches no model and closes no app: it reads files, and for Basalt and
//! llama.cpp it may run the engine's own planner (system::fit_run, behind core::fit_check's gates) while no engine
//! runs. The answers themselves are core's: basalt_plan and basalt_log, strata_est, llama_check.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_start_core::basalt_launch as bl;
use agent_start_core::fit_answer::{Answer, Day, Shown, Source, Verdict};
use agent_start_core::llama_check::{self, Found};
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_est::{self, Facts, Pc};
use agent_start_core::{basalt_log, basalt_plan, strata_tuning};
use agent_start_system::{Memory, WinMemory, fit_run};

use crate::fit_read;

/// What the row is set to, as far as memory goes: another value clears the answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub engine: &'static str,
    pub id: String,
    pub ctx: Option<i64>,
    pub vision: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Idle,
    Checking,
    /// cancelled, or no longer wanted: its worker has not ended yet
    Stopping,
    Done(Shown),
    Failed(String),
}

/// The check itself: run on the worker, `cancel` set when it is no longer wanted. Err("") = cancelled.
pub type Work = Box<dyn FnOnce(&AtomicBool) -> Result<Answer, String> + Send>;

/// What an engine that is on says instead of a check.
pub const ENGINE_ON: &str = "Turn the engine off to check";
/// What a file-only answer says once an engine has started since.
pub const BEFORE_START: &str = "Free memory as it was before the engine started";

pub struct FitCtl {
    key: Option<Key>,
    state: State,
    /// the answer comes from a planner (Basalt's or llama.cpp's): it goes once an engine starts
    planned: bool,
    cancel: Arc<AtomicBool>,
    /// the worker that runs now has this number; an answer with another one is dropped
    seq: u64,
    tx: Sender<(u64, Result<Answer, String>)>,
    rx: Receiver<(u64, Result<Answer, String>)>,
}

impl Default for FitCtl {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { key: None, state: State::Idle, planned: false, cancel: Arc::default(), seq: 0, tx, rx }
    }
}

impl FitCtl {
    /// The row the check is about, and what it shows.
    pub fn shown(&self) -> Option<(&Key, &State)> {
        self.key.as_ref().map(|k| (k, &self.state))
    }

    /// A worker runs (a check, or one that was stopped and has not ended yet).
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Checking | State::Stopping)
    }

    /// Check `key` with `work`. Refused (false) while another check runs or is being stopped.
    pub fn start(&mut self, key: Key, work: Work) -> bool {
        if self.busy() {
            return false;
        }
        self.seq += 1;
        self.cancel = Arc::new(AtomicBool::new(false));
        let (tx, seq, cancel) = (self.tx.clone(), self.seq, self.cancel.clone());
        let spawned = std::thread::Builder::new().name("check-fit".into()).spawn(move || {
            let _ = tx.send((seq, work(&cancel)));
        });
        self.key = Some(key);
        (self.state, self.planned) = match spawned {
            Ok(_) => (State::Checking, false),
            Err(_) => (State::Failed("The check could not be started".into()), false),
        };
        true
    }

    /// The check under way stops; nothing it finds is shown.
    pub fn cancel(&mut self) {
        if self.state == State::Checking {
            self.cancel.store(true, Ordering::SeqCst);
            self.state = State::Stopping;
        }
    }

    /// The row's settings now (None: the row is gone, or another tab is shown): anything else than what was
    /// checked clears the answer, and stops a check under way.
    pub fn follow(&mut self, now: Option<&Key>) -> bool {
        if self.key.is_none() || self.key.as_ref() == now {
            return false;
        }
        self.cancel();
        if self.state != State::Stopping {
            self.state = State::Idle;
            self.key = None;
        }
        true
    }

    /// An engine is on (`on`), or starting or stopping: no planner may run, and a planner's answer, measured on the
    /// card without the engine, goes. A file-only answer stays, said to be from before.
    pub fn engine(&mut self, on: bool) -> bool {
        if !on {
            return false;
        }
        match &mut self.state {
            State::Checking => {
                self.cancel();
                true
            }
            State::Done(_) if self.planned => {
                (self.state, self.key) = (State::Idle, None);
                true
            }
            State::Done(s) if !s.note.contains(BEFORE_START) => {
                s.note = [s.note.as_str(), BEFORE_START].iter().filter(|t| !t.is_empty()).cloned()
                    .collect::<Vec<_>>().join("\n");
                true
            }
            _ => false,
        }
    }

    /// Take the worker's answer. True: something to redraw.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((seq, res)) = self.rx.try_recv() {
            if seq != self.seq {
                continue; // an older check's
            }
            changed = true;
            self.state = match (&self.state, res) {
                (State::Checking, Ok(a)) => {
                    self.planned = matches!(a.source, Source::Basalt | Source::LlamaTool);
                    State::Done(a.shown())
                }
                (State::Checking, Err(why)) if !why.is_empty() => State::Failed(why),
                _ => {
                    self.key = None;
                    State::Idle
                }
            };
        }
        changed
    }
}

// ---- the work on this PC

/// What a check needs, taken on the UI thread.
pub struct Ask {
    pub engine: &'static str,
    /// config.json as it would be with this row's model and settings in use (never saved)
    pub cfg: PyValue,
    /// the basalt.exe the settings name
    pub configured: Option<String>,
    /// the VRAM reading: (when, used MB, total MB)
    pub vram: Arc<Mutex<Option<(Instant, f64, f64)>>>,
}

/// A VRAM reading older than this is not used.
const VRAM_FRESH_S: f64 = 10.0;
/// So many of Basalt's newest start logs are read, the first bytes of each.
const BASALT_LOGS: usize = 20;
const BASALT_LOG_HEAD: u64 = 512 * 1024;

fn pc_now(vram: &Mutex<Option<(Instant, f64, f64)>>) -> Option<Pc> {
    let m = WinMemory.status()?;
    let card = vram.lock().ok().and_then(|v| *v).filter(|(at, ..)| at.elapsed().as_secs_f64() < VRAM_FRESH_S);
    Some(Pc {
        ram_free: m.avail_mb / 1024.0,
        ram_total: m.total_mb / 1024.0,
        vram_free: card.map(|(_, used, total)| (total - used).max(0.0) / 1024.0),
        vram_total: card.map(|(.., total)| total / 1024.0),
    })
}

/// The check for `ask`, run on the worker.
pub fn work(ask: Ask) -> Work {
    Box::new(move |cancel: &AtomicBool| {
        // free memory with an engine on counts its own as missing, and no planner may run beside it
        if let Some(why) = fit_run::engine_on() {
            return Err(format!("{why} · {}", ENGINE_ON.to_lowercase()));
        }
        let pc = pc_now(&ask.vram).ok_or("The free memory could not be read")?;
        match ask.engine {
            "basalt" => basalt(&ask, &pc, cancel),
            "strata" => Ok(strata(&ask.cfg, &pc)),
            "llama_cpp" => llama(&ask.cfg, &pc, cancel),
            _ => Err("Not known for this engine".into()),
        }
    })
}

/// Basalt's own planner; its start logs when the planner cannot say.
fn basalt(ask: &Ask, pc: &Pc, cancel: &AtomicBool) -> Result<Answer, String> {
    let launch = bl::configured_args(&ask.cfg);
    let program = bl::configured_program(&ask.cfg).ok_or("Basalt is not set up yet")?;
    let logs = || {
        let pack = bl::pack_of(&launch)?;
        let dir = agent_start_system::engine_sys::data_dir().join("logs");
        basalt_log::measured(&basalt_logs(&dir, &pack), &launch, pc.ram_free, pc.vram_free)
    };
    let call = match basalt_plan::plan_call(&launch) {
        Ok(call) => call,
        Err(why) => return Ok(logs().unwrap_or_else(|| Answer::unknown(why))),
    };
    match fit_run::basalt_plan_now(&call, &program, ask.configured.as_deref(), cancel) {
        // "memory": null: Basalt cannot estimate this model; what its past starts took, else its reason
        Ok(a) if a.verdict == Verdict::Unknown => Ok(logs().map_or(a.clone(), |mut m| {
            m.notes.extend(a.notes);
            m
        })),
        Ok(a) => Ok(a),
        Err(e) if e.is_empty() => Err(e),
        // an engine on is a refusal, not a reason to answer from old starts
        Err(e) if fit_run::engine_on().is_some() => Err(e),
        Err(e) => logs().map(|mut m| {
            m.notes.push(e.clone());
            m
        }).ok_or(e),
    }
}

/// "basalt-20261220-213000.log" → 20 Dec 2026.
fn day_of(name: &str) -> Option<Day> {
    let d = name.strip_prefix("basalt-")?.get(..8)?;
    d.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
    Some(Day { year: d[..4].parse().ok()?, month: d[4..6].parse().ok()?, day: d[6..].parse().ok()? })
}

/// Basalt's start logs in `dir` written after the pack was (an older start was of another file), the newest first.
pub fn basalt_logs(dir: &std::path::Path, pack: &str) -> Vec<(Day, String)> {
    use std::io::Read;
    let since = std::fs::metadata(pack).and_then(|m| m.modified()).ok();
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut logs: Vec<(String, std::path::PathBuf)> = rd
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, _)| n.ends_with(".log") && day_of(n).is_some())
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    logs.into_iter()
        .filter(|(_, p)| {
            let m = std::fs::metadata(p).ok();
            m.as_ref().is_some_and(|m| m.is_file()) && since.is_none_or(|s| m.and_then(|m| m.modified().ok()) >= Some(s))
        })
        .take(BASALT_LOGS)
        .filter_map(|(n, p)| {
            let mut raw = Vec::new();
            std::fs::File::open(p).ok()?.take(BASALT_LOG_HEAD).read_to_end(&mut raw).ok()?;
            Some((day_of(&n)?, String::from_utf8_lossy(&raw).into_owned()))
        })
        .collect()
}

/// The Strata Control in use (its active.json).
fn strata_version() -> Option<String> {
    let base = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Strata/components/control");
    let raw = std::fs::read(base.join("active.json")).ok().filter(|r| r.len() < 64 * 1024)?;
    let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    v.get("version")?.as_str().map(str::to_string)
}

/// Strata: the run config as the next start would use it, its engine's log, and the rules.
fn strata(cfg: &PyValue, pc: &Pc) -> Answer {
    let serde = cfg.to_serde();
    let Some(path) = agent_start_core::engines::strata::config_path(&serde) else {
        return Answer::unknown("No launcher is set for this model");
    };
    let read = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.len() <= agent_start_core::launcher_bat::MAX_CONFIG_BYTES)
        .and_then(|_| std::fs::read(&path).ok());
    let Some(run) = read.as_deref().and_then(strata_tuning::parse_run_config) else {
        return Answer::unknown("The launcher's settings could not be read");
    };
    let choice = strata_tuning::stored(&serde, Some(&path));
    let run = strata_tuning::tuned(&run, choice.context, choice.vision);
    let Some(setup) = strata_est::setup_of(&run) else {
        return Answer::unknown("The launcher names no model");
    };
    let size = |p: &str| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len());
    let log = fit_read::strata_log(&path).and_then(|l| fit_read::log_tail(&l)).unwrap_or_default();
    let installed = strata_version();
    let facts = Facts {
        log: &log,
        model_bytes: size(&setup.model),
        vision_bytes: setup.vision_file.as_deref().and_then(size),
        keep: fit_read::strata_keep(&path),
        installed: installed.as_deref(),
    };
    strata_est::check(&setup, &facts, pc)
}

/// llama.cpp: the file's figures, then its fit tool.
fn llama(cfg: &PyValue, pc: &Pc, cancel: &AtomicBool) -> Result<Answer, String> {
    let Some(src @ fit_read::Source::Llama { .. }) = fit_read::source_of(&cfg.to_serde()) else {
        return Ok(Answer::unknown("No model file is set"));
    };
    let fit_read::Need::Llama(need) = fit_read::read(&src) else { return Ok(Answer::unknown("No model file")) };
    let found = fit_run::llama_check_now(cfg, Found { need, ..Found::default() }, cancel)?;
    Ok(llama_check::answer(&found, pc.ram_free, pc.vram_free))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::fit_answer::Amount;
    use std::time::Duration;

    fn key(ctx: Option<i64>) -> Key {
        Key { engine: "basalt", id: r"d:\m\a.basalt".into(), ctx, vision: false }
    }

    fn fits(source: Source) -> Answer {
        let some = Amount { need: Some(4.0), free: Some(8.0), about: true };
        Answer { verdict: Verdict::Vram, vram: some, ram: some, largest: None, source, notes: Vec::new() }
    }

    /// poll until the worker answered (at most 5 s)
    fn settle(c: &mut FitCtl) {
        let t = Instant::now();
        while c.busy() && t.elapsed() < Duration::from_secs(5) {
            c.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_check_answers_and_another_setting_clears_it() {
        let mut c = FitCtl::default();
        assert!(c.start(key(None), Box::new(|_| Ok(fits(Source::Basalt)))));
        settle(&mut c);
        assert!(matches!(c.shown(), Some((_, State::Done(s))) if s.verdict == "Fits in VRAM"));
        assert!(!c.follow(Some(&key(None))), "the same settings keep it");
        assert!(c.follow(Some(&key(Some(8192)))));
        assert_eq!(c.shown(), None);
        // the row went (another tab)
        c.start(key(None), Box::new(|_| Ok(fits(Source::Basalt))));
        settle(&mut c);
        assert!(c.follow(None) && c.shown().is_none());
    }

    #[test]
    fn one_check_at_a_time_and_a_cancelled_one_says_nothing() {
        let mut c = FitCtl::default();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        assert!(c.start(key(None), Box::new(move |cancel| {
            let _ = go_rx.lock().unwrap().recv();
            assert!(cancel.load(Ordering::SeqCst), "the worker was told");
            Ok(fits(Source::Basalt)) // a late answer of a cancelled check
        })));
        assert!(!c.start(key(None), Box::new(|_| panic!("never runs"))), "one at a time");
        c.cancel();
        assert_eq!(c.shown().map(|s| s.1), Some(&State::Stopping));
        assert!(!c.start(key(None), Box::new(|_| panic!("never runs"))), "not before the last one ended");
        go_tx.send(()).unwrap();
        settle(&mut c);
        assert_eq!(c.shown(), None, "its answer is dropped");
        assert!(c.start(key(None), Box::new(|_| Err("Basalt gave no plan".into()))));
        settle(&mut c);
        assert_eq!(c.shown().map(|s| s.1.clone()), Some(State::Failed("Basalt gave no plan".into())));
    }

    #[test]
    fn a_late_answer_for_an_older_choice_is_dropped() {
        let mut c = FitCtl::default();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        c.start(key(None), Box::new(move |_| {
            let _ = go_rx.lock().unwrap().recv();
            Ok(fits(Source::Basalt))
        }));
        assert!(c.follow(Some(&key(Some(4096)))), "the Context changed while it ran");
        go_tx.send(()).unwrap();
        settle(&mut c);
        assert_eq!(c.shown(), None);
    }

    #[test]
    fn an_engine_that_starts_drops_a_planners_answer_and_dates_a_files() {
        let mut c = FitCtl::default();
        c.start(key(None), Box::new(|_| Ok(fits(Source::Basalt))));
        settle(&mut c);
        assert!(!c.engine(false));
        assert!(c.engine(true) && c.shown().is_none(), "measured on a card the engine now holds");
        c.start(key(None), Box::new(|_| Ok(fits(Source::Strata { older: false }))));
        settle(&mut c);
        assert!(c.engine(true));
        assert!(matches!(c.shown(), Some((_, State::Done(s))) if s.note == BEFORE_START));
        assert!(!c.engine(true), "said once");
        // a check under way stops
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        c.follow(None);
        c.start(key(None), Box::new(move |_| {
            let _ = go_rx.lock().unwrap().recv();
            Ok(fits(Source::File))
        }));
        assert!(c.engine(true));
        go_tx.send(()).unwrap();
        settle(&mut c);
        assert_eq!(c.shown(), None);
    }

    #[test]
    fn basalts_logs_are_its_starts_after_the_pack_was_written() {
        let dir = std::env::temp_dir().join(format!("as-fit-ctl-{}", std::process::id()));
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let old = logs.join("basalt-20261201-100000.log");
        std::fs::write(&old, "older").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let pack = dir.join("a.basalt");
        std::fs::write(&pack, "pack").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        for (n, t) in [("basalt-20261220-213000.log", "new"), ("basalt-20261221-080000.log", "newest"),
                       ("strata-20261221-080000.log", "other"), ("basalt-x.log", "odd")] {
            std::fs::write(logs.join(n), t).unwrap();
        }
        let got = basalt_logs(&logs, &pack.to_string_lossy());
        let want = [(Day { year: 2026, month: 12, day: 21 }, "newest".to_string()),
                    (Day { year: 2026, month: 12, day: 20 }, "new".to_string())];
        assert_eq!(got, want);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
