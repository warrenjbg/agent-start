//! Where the model in use is right now (VRAM, RAM, SSD) and how fast it replies, for its row on the Models page: read
//! from the log its own start wrote, never asked of the engine. Read-only, on a short-lived worker, one at a time,
//! while the page is shown. A log that cannot be tied to the engine that runs now, or that reads differently than
//! expected, is no answer: the row then says "Can't tell".

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use agent_start_core::fit_answer::{Answer, Loaded, Shown};
use agent_start_core::{basalt_launch as bl, basalt_log, strata_est, strata_tuning};
use agent_start_system::proc_table::{ProcessTable, WinProcessTable};

use crate::fit_read;

/// The log is read again this often while the page is shown: the replies' speed grows with it.
const AGAIN: Duration = Duration::from_secs(30);
/// Basalt's log is made right before its process: at most so many seconds lie between the two.
const LOG_LEAD_S: f64 = 15.0;
/// Basalt writes some 40 KB an hour; the load is at the start.
const LOG_MAX: u64 = 4_000_000;

/// What cannot be read says so.
const UNREADABLE: &str = "The start log could not be read";

/// The engine that runs, as the window knows it.
pub struct Ask {
    pub engine: String,
    /// config.json as it is
    pub cfg: serde_json::Value,
    /// the engine's processes
    pub pids: Vec<u32>,
}

type Work = Box<dyn FnOnce() -> Result<Loaded, String> + Send>;

pub struct RunFit {
    /// the run read about: when it became ready
    run: Option<Option<Instant>>,
    shown: Option<Shown>,
    asked: Option<Instant>,
    busy: bool,
    /// an answer with another number is an earlier run's
    seq: u64,
    tx: Sender<(u64, Result<Loaded, String>)>,
    rx: Receiver<(u64, Result<Loaded, String>)>,
}

impl Default for RunFit {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { run: None, shown: None, asked: None, busy: false, seq: 0, tx, rx }
    }
}

impl RunFit {
    /// None: no engine serves, or its log has not been read yet.
    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    /// The page's timer. `run`: when the engine that serves became ready (None: none serves). True: draw again.
    pub fn follow(&mut self, run: Option<Option<Instant>>, ask: impl FnOnce() -> Ask) -> bool {
        self.follow_with(run, || {
            let ask = ask();
            Box::new(move || read(&ask))
        })
    }

    fn follow_with(&mut self, run: Option<Option<Instant>>, work: impl FnOnce() -> Work) -> bool {
        let mut changed = false;
        if self.run != run {
            changed = self.shown.take().is_some();
            (self.run, self.asked, self.busy) = (run, None, false);
            self.seq += 1;
        }
        while let Ok((seq, res)) = self.rx.try_recv() {
            if seq != self.seq {
                continue;
            }
            self.busy = false;
            let new = Some(res.map_or_else(|why| Answer::unknown(why).shown(), |l| l.shown()));
            changed |= new != self.shown;
            self.shown = new;
        }
        if self.run.is_some() && !self.busy && self.asked.is_none_or(|at| at.elapsed() >= AGAIN) {
            let (tx, seq, work) = (self.tx.clone(), self.seq, work());
            self.asked = Some(Instant::now());
            self.busy = std::thread::Builder::new().name("run-fit".into()).spawn(move || {
                let _ = tx.send((seq, work()));
            }).is_ok();
        }
        changed
    }
}

fn read(ask: &Ask) -> Result<Loaded, String> {
    match ask.engine.as_str() {
        "basalt" => basalt(ask).ok_or(UNREADABLE.to_string()),
        "strata" => strata(&ask.cfg).ok_or(UNREADABLE.to_string()),
        _ => Err("llama.cpp's start log does not say it in a way this app knows".into()),
    }
}

fn basalt(ask: &Ask) -> Option<Loaded> {
    let pack = bl::pack_of(&bl::configured_args(&agent_start_core::pyjson::from_serde(&ask.cfg)))?;
    let table = WinProcessTable.snapshot()?;
    let starts: Vec<f64> =
        table.iter().filter(|p| ask.pids.contains(&p.pid)).filter_map(|p| p.create_time).collect();
    let log = log_of(&logs_in(&agent_start_system::engine_sys::data_dir().join("logs")), &starts)?;
    basalt_log::loaded(&head(&log)?, &pack)
}

/// Basalt's start logs in `dir`, and when each was made (Unix seconds).
fn logs_in(dir: &Path) -> Vec<(PathBuf, f64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("basalt-") && n.ends_with(".log")
        })
        .filter_map(|e| {
            let made = e.metadata().ok().filter(|m| m.is_file())?.created().ok()?;
            Some((e.path(), made.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64()))
        })
        .collect()
}

/// The log made right before one of the engine's processes started: only that one is this run's.
fn log_of(logs: &[(PathBuf, f64)], starts: &[f64]) -> Option<PathBuf> {
    let first = starts.iter().copied().min_by(f64::total_cmp)?;
    logs.iter()
        .filter(|(_, made)| (-1.0..=LOG_LEAD_S).contains(&(first - made)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p.clone())
}

fn head(path: &Path) -> Option<String> {
    head_max(path, LOG_MAX)
}

/// Read up to `max` bytes of a Basalt log; when it grew past that, read the start (its load) and the end (later
/// replies, or an unload). A chunk cut mid-line keeps only its whole lines, so no half line is read as one.
fn head_max(path: &Path, max: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len <= max {
        let mut raw = Vec::new();
        f.read_to_end(&mut raw).ok()?;
        return Some(String::from_utf8_lossy(&raw).into_owned());
    }
    let half = max / 2;
    let mut first = Vec::new();
    f.by_ref().take(half).read_to_end(&mut first).ok()?;
    f.seek(SeekFrom::Start(len - half)).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    // The head chunk ends where the budget ran out, likely mid-line: keep its whole lines only, so no truncated
    // line is passed off as one. CRLF logs keep their pairs (the cut before a newline leaves the CR, and the
    // push below re-adds the LF); a chunk with no line end at all has nothing whole to give.
    let mut out = String::from_utf8_lossy(&first).into_owned();
    match out.rfind('\n') {
        Some(at) => out.truncate(at),
        None => out.clear(),
    }
    out.push('\n');
    let tail = String::from_utf8_lossy(&tail);
    out.push_str(tail.split_once('\n').map_or(&*tail, |(_, rest)| rest));
    Some(out)
}

/// Strata's engine log keeps every run: the latest one is the one that serves.
fn strata(cfg: &serde_json::Value) -> Option<Loaded> {
    let path = agent_start_core::engines::strata::config_path(cfg)?;
    let run = strata_tuning::parse_run_config(&std::fs::read(&path).ok()?)?;
    let model = strata_est::setup_of(&run).map(|s| s.model);
    let bytes = model.and_then(|m| std::fs::metadata(m).ok()).filter(|m| m.is_file()).map(|m| m.len());
    strata_est::loaded(&fit_read::log_tail(&fit_read::strata_log(&path)?)?, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(f: &mut RunFit, run: Option<Option<Instant>>) {
        for _ in 0..200 {
            if f.follow_with(run, || Box::new(|| Err("asked twice".into()))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no answer");
    }

    #[test]
    fn a_run_is_read_once_and_forgotten_with_it() {
        let mut f = RunFit::default();
        assert!(!f.follow_with(None, || panic!("nothing runs: nothing is read")));
        let run = Some(Some(Instant::now()));
        let all = Loaded { vram: Some(4.2), ram: Some(36.2), ssd: Some(9.9), ..Loaded::default() };
        assert!(!f.follow_with(run, || Box::new(move || Ok(all))));
        wait(&mut f, run);
        assert_eq!(f.shown().unwrap().left, "9.9 GB");
        assert!(!f.follow_with(run, || panic!("not again at once")));
        assert!(f.follow_with(None, || panic!("off")) && f.shown().is_none(), "off: nothing is said about it");
        // the answer of a run that ended meanwhile is dropped
        f.follow_with(run, || Box::new(move || Ok(all)));
        let next = Some(Some(Instant::now() + Duration::from_secs(1)));
        f.follow_with(next, || Box::new(|| Err(UNREADABLE.into())));
        wait(&mut f, next);
        assert_eq!((f.shown().unwrap().verdict.as_str(), f.shown().unwrap().note.as_str()), ("Can't tell", UNREADABLE));
    }

    #[test]
    fn only_the_log_made_right_before_the_engine_is_its_own() {
        let log = |n: &str, at: f64| (PathBuf::from(n), at);
        let logs = [log("old", 1000.0), log("this", 5000.0), log("later", 5400.0)];
        // its processes: the launcher first, then the server it starts
        assert_eq!(log_of(&logs, &[5003.0, 5001.5]), Some(PathBuf::from("this")));
        assert_eq!(log_of(&logs, &[5100.0]), None, "started by someone else: no log of this app's is its own");
        assert_eq!(log_of(&logs, &[4990.0]), None, "older than the log");
        assert_eq!(log_of(&logs, &[]), None);
    }

    #[test]
    fn llama_cpp_is_not_guessed_at() {
        let ask = Ask { engine: "llama_cpp".into(), cfg: serde_json::json!({}), pids: vec![] };
        assert!(read(&ask).unwrap_err().starts_with("llama.cpp"));
    }

    #[test]
    fn a_long_basalt_log_keeps_both_its_load_and_its_end() {
        let dir = std::env::temp_dir().join(format!("agentstart-runfit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("basalt.log");
        let start = include_str!("../../../fixtures/fit/basalt_start_nano_replies.log");
        let pad = "[server] filler line\n".repeat(400);
        let unloaded = "[server] model unloaded, the next request loads it\n";
        std::fs::write(&path, format!("{start}{pad}{unloaded}")).unwrap();
        let text = head_max(&path, 2048).unwrap();
        assert!(text.contains("[server] loaded ") && text.contains("model unloaded"));
        assert!(basalt_log::loaded(&text, r"D:\m\Mistral-5-Nano-Preview-MXFP4.basalt").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_mid_line_leaves_no_half_line_behind() {
        let dir = std::env::temp_dir().join(format!("agentstart-runfit-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // the cut (max / 2 = 200) lands inside the marked line: only whole lines of the head chunk may remain
        for (tag, nl) in [("lf", "\n"), ("crlf", "\r\n")] {
            let marker = format!("CUT-ME {}{nl}", "x".repeat(300));
            let filler = format!("[server] filler line{nl}").repeat(20);
            let body = format!("start line{nl}{marker}{filler}END line{nl}");
            let path = dir.join(format!("cut-{tag}.log"));
            std::fs::write(&path, &body).unwrap();
            let text = head_max(&path, 400).unwrap();
            assert!(!text.contains("CUT-ME"), "{tag}: the cut line goes whole or not at all");
            assert!(text.contains(&format!("start line{nl}")), "{tag}: whole lines of the head stay");
            assert!(text.contains("END line"), "{tag}: the end of the log stays");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
