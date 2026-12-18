//! Restart on the Models page: the model in use gets another context or other sampling values, which its engine reads
//! only when it starts. Asked first ("Don't ask again": state.json), then followed on the row itself until the engine
//! serves again or it is clear that it will not. It only reads the engine's state: the stop and the start are
//! engine_ctl's own. Also the Overview's words for a "switch" that stays on the same model.

use std::path::PathBuf;
use std::time::Instant;

use agent_start_core::config_store;
use agent_start_core::pyjson::PyValue;

use crate::engine_ctl::{EngineCtl, StopAct, Ui};

/// state.json: a restart is asked about first (on by default).
const KEY: &str = "ask_before_restart";

fn asks_of(state: &PyValue) -> bool {
    state.get(KEY) != Some(&PyValue::Bool(false))
}

/// What the row in use says about its restart.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    /// 0 info, 1 warn, 2 error
    pub tone: i32,
    /// how far the model has loaded (below 0: no bar)
    pub frac: f32,
    /// its buttons ("": not there): when the reply is done, now, not at all
    pub answers: [&'static str; 3],
    /// the apps to close are chosen on the Overview
    pub overview: bool,
}

impl Line {
    fn new(text: impl Into<String>, tone: i32) -> Line {
        Line { text: text.into(), tone, frac: -1.0, answers: [""; 3], overview: false }
    }
}

/// The engine as a restart sees it.
struct Seen<'a> {
    name: &'a str,
    ui: Ui,
    /// this restart waits for an answer (a reply runs), or for that reply to end
    asked: bool,
    waits: bool,
    /// an agent is between two requests
    agent: bool,
    /// the list of apps to close is open
    choosing: bool,
    load: Option<(String, f32)>,
    ready_at: Option<Instant>,
    failed: Option<&'a str>,
    note: Option<&'a str>,
}

struct Run {
    label: String,
    /// when the run it restarts became ready: a later one is the new run
    old: Option<Instant>,
    /// it has begun to stop; it was on its way up again
    stopping: bool,
    starting: bool,
    over: bool,
    line: Line,
}

pub struct Restart {
    pub ask: bool,
    state_path: PathBuf,
    run: Option<Run>,
}

impl Restart {
    pub fn new(state_path: PathBuf) -> Restart {
        Restart { ask: asks_of(&config_store::load_state(&state_path)), state_path, run: None }
    }

    /// "Don't ask again", and the switch in Settings that takes it back.
    pub fn set_ask(&mut self, on: bool) {
        self.ask = on;
        if let Err(e) = config_store::save_state(&self.state_path, &[(KEY, PyValue::Bool(on))]) {
            eprintln!("state.json: could not save {KEY}: {e}");
        }
    }

    /// The engine took the restart of `label`; `old`: when the run it ends became ready.
    pub fn begin(&mut self, label: &str, old: Option<Instant>) {
        let (label, line) = (label.to_string(), Line::new("Restarting…", 0));
        self.run = Some(Run { label, old, stopping: false, starting: false, over: false, line });
    }

    /// It is under way: not asked for a second time.
    pub fn active(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.over)
    }

    pub fn line(&self) -> Option<&Line> {
        self.run.as_ref().map(|r| &r.line)
    }

    /// It ended well: nothing to read once something else is changed.
    pub fn done(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.over && r.line.tone == 0)
    }

    /// The page is left: an outcome has been read by then, a restart under way is still there on coming back.
    pub fn leave(&mut self) {
        if !self.active() {
            self.run = None;
        }
    }

    fn is_mine(&self, act: Option<&StopAct>) -> bool {
        matches!((act, &self.run), (Some(StopAct::Switch(_, l)), Some(r)) if !r.over && *l == r.label)
    }

    /// The question or the waiting stop is this restart's, not another one asked for meanwhile.
    pub fn asked(&self, ctl: &EngineCtl) -> bool {
        self.is_mine(ctl.busy_ask.as_ref())
    }

    pub fn waits(&self, ctl: &EngineCtl) -> bool {
        self.is_mine(ctl.stop_pending.as_ref())
    }

    pub fn follow(&mut self, ctl: &mut EngineCtl) {
        if !self.active() {
            return;
        }
        let load = ctl.load_view().map(|l| (l.label, l.frac));
        let failed = ctl.setup_error.as_deref().or(ctl.failed.as_ref().map(|f| f.0.as_str()));
        self.see(&Seen {
            name: &ctl.name,
            ui: ctl.ui,
            asked: self.asked(ctl),
            waits: self.waits(ctl),
            agent: ctl.tool_running().is_some(),
            choosing: ctl.sweep.is_some(),
            load,
            ready_at: ctl.ready_at,
            failed,
            note: ctl.note.as_deref(),
        });
    }

    fn see(&mut self, s: &Seen) {
        let Some(r) = self.run.as_mut() else { return };
        let name = s.name;
        let (line, over) = match s.ui {
            Ui::Serving if r.starting || (s.ready_at.is_some() && s.ready_at != r.old) => {
                (Line::new("Restarted. Your changes are in use.", 0), true)
            }
            Ui::Serving if s.asked => {
                r.stopping = false; // a stop the engine refused as busy
                let cut = if s.agent {
                    "An agent is at work: restarting now interrupts it."
                } else {
                    "It is working on a reply: restarting now cuts it off."
                };
                let text = format!("{name} has to restart to use your changes. {cut}");
                (Line { answers: ["When it's done", "Restart now", "Not now"], ..Line::new(text, 0) }, false)
            }
            Ui::Serving if s.waits => {
                let text = format!("{}.", waits_text(s.agent));
                (Line { answers: ["", "Restart now", "Cancel"], ..Line::new(text, 0) }, false)
            }
            Ui::Serving if r.stopping => {
                let why = s.note.unwrap_or("the engine did not stop");
                (Line::new(format!("Not restarted: {why}"), 2), true)
            }
            // answered with "Not now", here or on the Overview
            Ui::Serving => {
                self.run = None;
                return;
            }
            Ui::Stopping => {
                r.stopping = true;
                (Line::new(format!("Restarting · turning {name} off…"), 0), false)
            }
            Ui::Preparing => {
                r.starting = true;
                if s.choosing {
                    let text = "Restarting · choose which apps to close on the Overview.";
                    (Line { overview: true, ..Line::new(text, 1) }, false)
                } else {
                    (Line::new("Restarting · checking open apps…", 0), false)
                }
            }
            Ui::Starting(_) => {
                r.starting = true;
                let (what, frac) = loading(s.load.as_ref());
                (Line { frac, ..Line::new(format!("Restarting · {what}"), 0) }, false)
            }
            Ui::Idle => {
                let unsaved = s.note.filter(|n| n.starts_with("Save failed") || n.starts_with("Not changed"));
                let line = match (s.failed, unsaved) {
                    (Some(why), _) => Line::new(format!("{name} did not start again: {why}"), 2),
                    (None, _) if r.starting => {
                        Line::new(format!("{name} is off. Your changes are used the next time it starts."), 1)
                    }
                    (None, Some(why)) => {
                        Line::new(format!("{name} is off and your changes are not in place. {why}"), 2)
                    }
                    (None, None) => Line::new(format!("Not restarted: {name} is off now."), 1),
                };
                (line, true)
            }
        };
        (r.line, r.over) = (line, over);
    }
}

/// The load's phase and how far it is; before the engine's log says anything, only that it loads.
fn loading(load: Option<&(String, f32)>) -> (String, f32) {
    let (label, frac) = load.map_or(("Loading the model", -1.0), |(l, f)| (l.as_str(), *f));
    // "Loading experts" goes on after "Restarting · ". Low-RAM mode is the Overview's to say (or not: low_ram.rs)
    let label = if label == "Low-RAM mode" { "Loading the model" } else { label };
    let mut c = label.chars();
    let label: String = c.next().map_or_else(String::new, |f| f.to_lowercase().chain(c).collect());
    (format!("{label}…"), frac)
}

/// Why the model has to be started again: asked before it is.
pub fn question(name: &str) -> String {
    format!("Restart {name}? It reads these settings only when it starts, so your changes need a restart. It can't \
             answer until the model has loaded again.")
}

fn title(label: &str) -> &str {
    label.split(" · ").next().unwrap_or(label).trim()
}

/// A "switch" to the model in use: only its settings change.
pub fn same_model(label: &str, current: Option<&str>) -> bool {
    current.is_some_and(|c| title(c) == title(label))
}

fn waits_text(agent: bool) -> &'static str {
    if agent { "Restarts after the agent's reply" } else { "Restarts after this reply" }
}

/// The Overview's line while a stop waits for the reply, and its main button: a restart is not called a switch.
pub fn pending(ctl: &EngineCtl, current: Option<&str>) -> Option<(String, &'static str)> {
    let said = ctl.pending_texts()?;
    Some(match &ctl.stop_pending {
        Some(StopAct::Switch(_, l)) if same_model(l, current) => {
            (waits_text(ctl.tool_running().is_some()).to_string(), "Restart now")
        }
        _ => said,
    })
}

/// … and the line while it stops ("Switching to X…").
pub fn note(note: String, current: Option<&str>) -> String {
    let to = note.strip_prefix("Switching to ").and_then(|n| n.strip_suffix('…'));
    if to.is_some_and(|l| same_model(l, current)) { "Restarting with your changes…".into() } else { note }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;
    use std::time::Duration;

    fn seen(ui: Ui) -> Seen<'static> {
        Seen { name: "Strata", ui, asked: false, waits: false, agent: false, choosing: false, load: None,
               ready_at: None, failed: None, note: None }
    }

    fn begun(old: Option<Instant>) -> Restart {
        let mut r = Restart { ask: true, state_path: PathBuf::new(), run: None };
        r.begin("Qwen4", old);
        r
    }

    fn text(r: &Restart) -> &str {
        r.line().map_or("", |l| l.text.as_str())
    }

    #[test]
    fn it_asks_until_told_not_to() {
        assert!(asks_of(&loads("{}").unwrap()) && asks_of(&loads(r#"{"ask_before_restart": "no"}"#).unwrap()));
        assert!(!asks_of(&loads(r#"{"ask_before_restart": false}"#).unwrap()));
        let dir = std::env::temp_dir().join(format!("agentstart-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        Restart::new(path.clone()).set_ask(false);
        assert!(!Restart::new(path.clone()).ask, "kept for the next run");
        Restart::new(path.clone()).set_ask(true);
        assert!(Restart::new(path).ask);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_row_follows_it_until_it_serves_again() {
        let old = Instant::now();
        let mut r = begun(Some(old));
        r.see(&seen(Ui::Stopping));
        assert_eq!(text(&r), "Restarting · turning Strata off…");
        r.leave();
        assert!(r.active(), "still there when the page is opened again");
        r.see(&Seen { choosing: true, ..seen(Ui::Preparing) });
        assert!(r.line().unwrap().overview);
        r.see(&Seen { load: Some(("Loading experts".into(), 0.4)), ..seen(Ui::Starting(old)) });
        assert_eq!((text(&r), r.line().unwrap().frac), ("Restarting · loading experts…", 0.4));
        r.see(&Seen { ready_at: Some(old + Duration::from_secs(9)), ..seen(Ui::Serving) });
        assert!(r.done() && !r.active());
        r.leave();
        assert!(r.line().is_none(), "an outcome goes with the page");
        // up again before anyone looked
        let mut r = begun(Some(old));
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { ready_at: Some(old + Duration::from_secs(1)), ..seen(Ui::Serving) });
        assert!(r.done());
    }

    #[test]
    fn a_running_reply_is_asked_about_and_not_now_ends_it() {
        let old = Some(Instant::now());
        let serving = || Seen { ready_at: old, ..seen(Ui::Serving) };
        let mut r = begun(old);
        r.see(&Seen { asked: true, ..serving() });
        assert_eq!(r.line().unwrap().answers, ["When it's done", "Restart now", "Not now"]);
        r.see(&Seen { waits: true, ..serving() });
        assert_eq!((text(&r), r.line().unwrap().answers),
                   ("Restarts after this reply.", ["", "Restart now", "Cancel"]));
        assert!(r.active());
        r.see(&serving());
        assert!(r.line().is_none(), "kept running");
    }

    #[test]
    fn a_restart_that_fails_says_so() {
        let old = Some(Instant::now());
        let mut r = begun(old);
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { ready_at: old, note: Some("it would not stop"), ..seen(Ui::Serving) });
        assert_eq!((text(&r), r.line().unwrap().tone), ("Not restarted: it would not stop", 2));
        assert!(!r.active() && !r.done());
        let mut r = begun(old);
        r.see(&seen(Ui::Starting(Instant::now())));
        r.see(&Seen { failed: Some("out of memory"), ..seen(Ui::Idle) });
        assert_eq!(text(&r), "Strata did not start again: out of memory");
        let mut r = begun(old);
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { note: Some("Save failed: Locked"), ..seen(Ui::Idle) });
        assert!(text(&r).contains("not in place"), "nothing was saved: it does not say it was");
    }

    #[test]
    fn the_same_model_is_restarted_and_another_one_switched_to() {
        let now = Some("Qwen4 35B · 256K");
        assert_eq!(note("Switching to Qwen4 35B…".into(), now), "Restarting with your changes…");
        for other in ["Switching to Gemma…", "Closed Brave"] {
            assert_eq!(note(other.into(), now), other);
        }
        assert!(!same_model("Qwen4 35B", None) && !same_model("Qwen4", now));
    }
}
