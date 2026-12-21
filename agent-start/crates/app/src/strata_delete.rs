//! Delete on the Strata tab: one question at a time, its reading and its delete on a worker. What may go is decided in
//! core::strata_delete alone; Delete for good hands over the very plan the question showed, which is made again from
//! fresh facts before the first file goes. No second attempt, and never another launcher's plan.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use agent_start_core::config_store;
use agent_start_core::strata_delete::{self as rules, Facts, Outcome, Plan};
use agent_start_system::model_files::WinModelFs;

/// core::strata_delete on some PC. Called on a worker only.
pub trait StrataFiles: Send + Sync {
    fn plan(&self, id: &str) -> Result<Plan, String>;
    fn run(&self, asked: &Plan) -> Outcome;
}

/// This PC, with the settings in config.json at `cfg_path` read anew every time.
pub struct DiskStrata {
    pub cfg_path: PathBuf,
}

/// What this PC and the settings at `cfg_path` (with the state.json beside them) say now
/// (llama.cpp's tab asks too, before its own delete).
pub fn facts_now(cfg_path: &Path) -> Result<Facts, String> {
    let cfg = config_store::load_config(cfg_path)
        .map_err(|_| "The settings could not be read, so nothing was deleted.".to_string())?;
    let with = |engine: &str| crate::picker_ctl::cfg_for(&cfg, engine);
    let home = cfg_path.parent().unwrap_or(Path::new(""));
    let llama = crate::settings_ctl::models_folder_in(home, &with("llama_cpp").to_serde());
    Ok(agent_start_system::strata_delete::facts(&cfg, &with("strata"), &llama))
}

impl StrataFiles for DiskStrata {
    fn plan(&self, id: &str) -> Result<Plan, String> {
        rules::plan(&facts_now(&self.cfg_path)?, id, &WinModelFs)
    }
    fn run(&self, asked: &Plan) -> Outcome {
        rules::run(asked, &|| facts_now(&self.cfg_path), &WinModelFs)
    }
}

enum Phase {
    Idle,
    /// the plan for the question is being made
    Checking,
    Asking(Plan),
    Deleting,
}

enum Answer {
    Planned(u64, Result<Plan, String>),
    Done(Outcome),
}

pub struct StrataDelete {
    files: Arc<dyn StrataFiles>,
    phase: Phase,
    /// the question asked for last: the answer to an older one is dropped
    seq: u64,
    /// (text, 0 plain / 1 warning / 2 error)
    message: (String, i32),
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
}

impl StrataDelete {
    pub fn new(files: Arc<dyn StrataFiles>) -> Self {
        let (tx, rx) = channel();
        StrataDelete { files, phase: Phase::Idle, seq: 0, message: (String::new(), 0), tx, rx }
    }

    pub fn idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    pub fn deleting(&self) -> bool {
        matches!(self.phase, Phase::Deleting)
    }

    /// The question, while it waits for an answer: (the row's id, the text).
    pub fn question(&self) -> Option<(String, String)> {
        if let Phase::Asking(p) = &self.phase { Some((p.id.clone(), rules::question(p))) } else { None }
    }

    /// The question is about a launcher itself: its model files are gone.
    pub fn removes(&self) -> bool {
        matches!(&self.phase, Phase::Asking(p) if !p.own.is_empty())
    }

    pub fn message(&self) -> (&str, i32) {
        (&self.message.0, self.message.1)
    }

    pub fn clear_message(&mut self) {
        self.message = (String::new(), 0);
    }

    fn work(&self, job: impl FnOnce(&dyn StrataFiles) -> Answer + Send + 'static) -> bool {
        let (tx, files) = (self.tx.clone(), self.files.clone());
        std::thread::Builder::new().name("strata-delete".into()).spawn(move || {
            let _ = tx.send(job(files.as_ref()));
        }).is_ok()
    }

    /// Delete on launcher `id`: its files are looked up, then the question comes up.
    pub fn ask(&mut self, id: &str) {
        if !self.idle() {
            return;
        }
        self.seq += 1;
        let (seq, id) = (self.seq, id.to_string());
        if self.work(move |f| Answer::Planned(seq, f.plan(&id))) {
            self.phase = Phase::Checking;
            self.message = ("Looking up the files of this model…".into(), 0);
        } else {
            self.message = ("The files could not be looked up.".into(), 2);
        }
    }

    /// Keep: the question goes (one still being made never comes up). A delete that runs goes on.
    pub fn keep(&mut self) {
        if !self.deleting() {
            self.seq += 1;
            if !self.idle() {
                self.clear_message();
            }
            self.phase = Phase::Idle;
        }
    }

    /// Delete for good, on the question that is up.
    pub fn confirm(&mut self) {
        self.phase = match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Asking(p) => {
                if self.work(move |f| Answer::Done(f.run(&p))) {
                    self.message = ("Deleting…".into(), 0);
                    Phase::Deleting
                } else {
                    self.message = ("Nothing was deleted: the work could not be started.".into(), 2);
                    Phase::Idle
                }
            }
            other => other,
        };
    }

    /// Take the workers' answers: (something changed, a delete ended).
    pub fn poll(&mut self) -> (bool, bool) {
        let (mut changed, mut ended) = (false, false);
        while let Ok(a) = self.rx.try_recv() {
            match a {
                Answer::Planned(seq, r) if seq == self.seq && matches!(self.phase, Phase::Checking) => {
                    self.clear_message();
                    self.phase = match r {
                        Ok(p) => Phase::Asking(p),
                        Err(e) => {
                            self.message = (e, 1);
                            Phase::Idle
                        }
                    };
                }
                Answer::Planned(..) => continue,
                Answer::Done(o) => {
                    self.phase = Phase::Idle;
                    self.message = (rules::outcome_line(&o), if o.stopped.is_some() { 2 } else { 0 });
                    ended = true;
                }
            }
            changed = true;
        }
        (changed, ended)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use agent_start_core::model_files::ModelFile;
    use std::sync::Mutex;

    /// Plans one file for every launcher but "refused"; records what it was told to delete.
    #[derive(Default)]
    pub(crate) struct FakeStrata {
        pub ran: Mutex<Vec<String>>,
    }

    impl StrataFiles for FakeStrata {
        fn plan(&self, id: &str) -> Result<Plan, String> {
            if id == "refused" {
                return Err("Strata is running".into());
            }
            let file = ModelFile { path: format!(r"D:\m\{id}.gguf"), name: format!("{id}.gguf"), size: 1 << 30,
                                   mtime_ns: 1 };
            Ok(Plan { id: id.into(), launcher: id.into(), files: vec![file], own: vec![], linked: vec![false],
                      also: vec![] })
        }
        fn run(&self, asked: &Plan) -> Outcome {
            self.ran.lock().unwrap().push(asked.id.clone());
            Outcome { gone: vec![asked.files[0].name.clone()], freed: 1 << 30, ..Outcome::default() }
        }
    }

    fn until(d: &mut StrataDelete, what: impl Fn(&StrataDelete) -> bool) {
        let t0 = std::time::Instant::now();
        while !what(d) {
            d.poll();
            assert!(t0.elapsed().as_secs() < 20, "no answer");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn only_a_confirmed_question_deletes() {
        let fake = Arc::new(FakeStrata::default());
        let mut d = StrataDelete::new(fake.clone());
        d.confirm(); // nothing asked
        assert!(d.idle());
        d.ask("a");
        d.confirm(); // the question is not up yet
        assert!(!d.deleting());
        until(&mut d, |d| d.question().is_some());
        assert!(d.question().unwrap().1.contains("a.gguf"));
        d.ask("b"); // one question at a time
        assert_eq!(d.question().unwrap().0, "a");
        d.keep();
        d.confirm();
        assert!(d.idle() && fake.ran.lock().unwrap().is_empty(), "Keep deletes nothing");
        d.ask("a");
        until(&mut d, |d| d.question().is_some());
        d.confirm();
        d.keep(); // a running delete is not cancelled, nor started twice
        d.confirm();
        assert!(d.deleting());
        until(&mut d, |d| d.idle());
        assert_eq!(*fake.ran.lock().unwrap(), ["a"]);
        assert_eq!(d.message(), ("Deleted a.gguf. 1.0 GB freed.", 0));
    }

    #[test]
    fn a_question_given_up_on_never_comes_up() {
        let mut d = StrataDelete::new(Arc::new(FakeStrata::default()));
        d.ask("a");
        d.keep();
        d.ask("refused");
        until(&mut d, |d| d.idle());
        assert_eq!(d.message(), ("Strata is running", 1));
        std::thread::sleep(std::time::Duration::from_millis(20));
        d.poll();
        assert!(d.question().is_none());
    }
}
