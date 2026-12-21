//! Restart on the Models page: the model in use gets another context or other sampling values, which its engine reads
//! only when it starts. Asked first ("Don't ask again": state.json), then followed on the row itself until the engine
//! serves again or it is clear that it will not. It only reads the engine's state: the stop and the start are
//! engine_ctl's own. Also the Overview's words for a "switch" that stays on the same model.

use std::path::PathBuf;
use std::time::Instant;

use agent_start_core::config_store;
use agent_start_core::pyjson::PyValue;
use agent_start_core::ram_plan::format_gb;

use crate::engine_ctl::{EngineCtl, StopAct, SweepChoice, Ui};

/// state.json: a restart is asked about first (on by default).
const KEY: &str = "ask_before_restart";

fn asks_of(state: &PyValue) -> bool {
    state.get(KEY) != Some(&PyValue::Bool(false))
}

/// What the row in use says about its restart.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// a headline ("Didn't restart"), or the question its `answers` are for
    pub text: String,
    /// the reason, opened from the headline ("": none)
    pub note: String,
    /// 0 info, 1 warn, 2 error
    pub tone: i32,
    /// how far the model has loaded (below 0: no bar)
    pub frac: f32,
    /// its buttons ("": not there): when the reply is done, now, not at all
    pub answers: [&'static str; 3],
    /// the apps to close first are being chosen (on its row, or on the Overview)
    pub choosing: bool,
}

impl Line {
    fn new(text: impl Into<String>, tone: i32) -> Line {
        Line { text: text.into(), note: String::new(), tone, frac: -1.0, answers: [""; 3], choosing: false }
    }

    /// It ended without the restart.
    fn failed(why: impl Into<String>, tone: i32) -> Line {
        Line { note: sentence(&why.into()), ..Line::new("Didn't restart", tone) }
    }

    /// It waits for an answer, or for a reply to end: its question stands in the place of the row's controls.
    pub fn asks(&self) -> bool {
        self.answers.iter().any(|a| !a.is_empty())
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
        let (label, line) = (label.to_string(), Line::new("Turning the engine off", 0));
        self.run = Some(Run { label, old, stopping: false, starting: false, over: false, line });
    }

    /// It is under way: not asked for a second time.
    pub fn active(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.over)
    }

    /// The engine is on its way down or up again: nothing is asked and nothing waits.
    pub fn under_way(&self) -> bool {
        self.active() && self.line().is_some_and(|l| !l.asks())
    }

    pub fn line(&self) -> Option<&Line> {
        self.run.as_ref().map(|r| &r.line)
    }

    /// It ended well: nothing to read once something else is changed.
    #[cfg(test)]
    pub fn done(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.over && r.line.tone == 0)
    }

    /// The page is left: an outcome has been read by then, a restart under way is still there on coming back.
    pub fn leave(&mut self) {
        if !self.active() {
            self.run = None;
        }
    }

    /// Another model was picked (tray or model switcher): this restart is no longer what is under way.
    pub fn switched_to(&mut self, label: &str) {
        if self.run.as_ref().is_some_and(|r| !same_model(label, Some(&r.label))) {
            self.run = None;
        }
    }

    /// Another engine was picked: drop any restart in progress or finished.
    pub fn forget(&mut self) {
        self.run = None;
    }

    /// A Use went through on the engine in use. `restarts`: the picked model is the one in use, which starts
    /// again with its changed settings and is followed from here; else another model of the same engine took the
    /// row over, and any line an earlier restart left behind is not this pick's to show: dropped.
    pub fn used(&mut self, restarts: bool, label: &str, old: Option<Instant>) {
        if restarts {
            self.begin(label, old);
        } else {
            self.forget();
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
        // another model queued while preparing replaces this start: no longer our restart
        if ctl.ui == Ui::Preparing
            && let Some((_, l)) = &ctl.queued_switch
            && self.run.as_ref().is_some_and(|r| !same_model(l, Some(&r.label)))
        {
            self.run = None;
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
                (Line::new("Restarted", 0), true)
            }
            Ui::Serving if s.asked => {
                r.stopping = false; // a stop the engine refused as busy
                let text = if s.agent {
                    "An agent is at work. Restarting now interrupts it.".to_string()
                } else {
                    format!("{name} is working on a reply. Restarting now cuts it off.")
                };
                (Line { answers: ["When it's done", "Restart now", "Not now"], ..Line::new(text, 0) }, false)
            }
            Ui::Serving if s.waits => {
                r.stopping = false; // a waiting stop the engine refused as busy
                let text = format!("{}.", waits_text(s.agent));
                (Line { answers: ["", "Restart now", "Cancel"], ..Line::new(text, 0) }, false)
            }
            Ui::Serving if r.stopping => {
                let why = s.note.unwrap_or("the engine did not stop");
                (Line::failed(why, 2), true)
            }
            // answered with "Not now", here or on the Overview
            Ui::Serving => {
                self.run = None;
                return;
            }
            Ui::Stopping => {
                r.stopping = true;
                (Line::new(format!("Turning {name} off"), 0), false)
            }
            Ui::Preparing => {
                r.starting = true;
                if s.choosing {
                    (Line { choosing: true, ..Line::new("Choose apps to close", 1) }, false)
                } else {
                    (Line::new("Checking open apps", 0), false)
                }
            }
            Ui::Starting(_) => {
                r.starting = true;
                let (what, frac) = loading(s.load.as_ref());
                (Line { frac, ..Line::new(what, 0) }, false)
            }
            Ui::Idle => {
                let unsaved = s.note.filter(|n| n.starts_with("Save failed") || n.starts_with("Not changed"));
                let line = match (s.failed, unsaved) {
                    (Some(why), _) => Line::failed(why, 2),
                    (None, _) if r.starting => {
                        Line::failed(format!("{name} is off. Your changes are used the next time it starts."), 1)
                    }
                    (None, Some(why)) => {
                        Line::failed(format!("{name} is off and your changes are not in place. {why}"), 2)
                    }
                    (None, None) => Line::failed(format!("{name} is off now."), 1),
                };
                (line, true)
            }
        };
        (r.line, r.over) = (line, over);
    }
}

/// The list of apps to close, in the words of the row that restarts.
#[derive(Clone, Debug, PartialEq)]
pub struct Apps {
    /// the total under the apps' sizes ("": the model's need is not known), its figure, and its tone: 0 plain,
    /// 1 warn, 2 enough
    pub total: &'static str,
    pub figure: String,
    pub tone: i32,
    pub go: String,
    pub can_go: bool,
}

pub fn apps(sw: &SweepChoice) -> Apps {
    let ticked = sw.rows.iter().filter(|r| r.4);
    let (n, freed) = ticked.fold((0, 0.0), |(n, mb), r| (n + 1, mb + r.3));
    let (total, figure, tone) = match &sw.plan {
        None => ("", String::new(), 0),
        Some(p) => {
            let short = p.need_mb - p.available_mb - freed;
            if short > 0.0 {
                ("RAM still needed", format_gb(Some(short)), 0)
            } else if !sw.sure {
                ("Might not all fit", String::new(), 1) // its need was never measured: no promise
            } else {
                ("Enough RAM", String::new(), 2)
            }
        }
    };
    let go = if n == 0 { "Close & restart".to_string() } else { format!("Close {n} & restart") };
    Apps { total, figure, tone, go, can_go: n > 0 }
}

/// The load's phase and how far it is; before the engine's log says anything, only that it loads.
fn loading(load: Option<&(String, f32)>) -> (String, f32) {
    let (label, frac) = load.map_or(("Loading the model", -1.0), |(l, f)| (l.as_str(), *f));
    // Low-RAM mode is the Overview's to say (or not: low_ram.rs)
    let label = if label == "Low-RAM mode" { "Loading the model" } else { label };
    (label.to_string(), frac)
}

/// "out of memory" → "Out of memory."
fn sentence(why: &str) -> String {
    let mut c = why.trim().chars();
    let s: String = c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect());
    if s.is_empty() || s.ends_with(['.', '!', '?', '…']) { s } else { format!("{s}.") }
}

/// Why the model has to be started again: asked before it is.
pub fn question(name: &str) -> String {
    format!("Restart to use your changes? {name} can't answer until the model has loaded again.")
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

    fn note_of(r: &Restart) -> &str {
        r.line().map_or("", |l| l.note.as_str())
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
        assert_eq!(text(&r), "Turning Strata off");
        assert!(r.under_way());
        r.leave();
        assert!(r.active(), "still there when the page is opened again");
        r.see(&Seen { choosing: true, ..seen(Ui::Preparing) });
        assert!(r.line().unwrap().choosing);
        r.see(&Seen { load: Some(("Loading experts".into(), 0.4)), ..seen(Ui::Starting(old)) });
        assert_eq!((text(&r), r.line().unwrap().frac), ("Loading experts", 0.4));
        r.see(&Seen { ready_at: Some(old + Duration::from_secs(9)), ..seen(Ui::Serving) });
        assert!(r.done() && !r.active() && !r.under_way());
        assert_eq!(text(&r), "Restarted");
        r.leave();
        assert!(r.line().is_none(), "an outcome goes with the page");
        // up again before anyone looked
        let mut r = begun(Some(old));
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { ready_at: Some(old + Duration::from_secs(1)), ..seen(Ui::Serving) });
        assert!(r.done());
    }

    #[test]
    fn the_apps_to_close_add_up_to_what_is_still_needed() {
        use agent_start_core::ram_plan::RamPlan;
        let gb = 1024.0;
        let plan = RamPlan { need_mb: 52.8 * gb, available_mb: 44.3 * gb, short_mb: 8.5 * gb, preticked_pids: vec![],
                             freed_mb: 0.0, reachable: true, enough_now: false, summary: String::new(),
                             detail: String::new() };
        let row = |pid, n: &str, g: f64| (pid, 1.0, n.to_string(), g * gb, false);
        let mut sw = SweepChoice { seen: Default::default(), extras: Vec::new(), plan: Some(plan), sure: true,
                                   rows: vec![row(1, "Brave", 7.6), row(2, "Steam", 1.2)] };
        let said = |s: &SweepChoice| { let a = apps(s); (a.total, a.figure, a.go, a.can_go) };
        assert_eq!(said(&sw), ("RAM still needed", "8.5 GB".into(), "Close & restart".into(), false));
        sw.rows[1].4 = true;
        assert_eq!(said(&sw), ("RAM still needed", "7.3 GB".into(), "Close 1 & restart".into(), true));
        sw.rows[0].4 = true;
        assert_eq!((said(&sw).0, apps(&sw).tone), ("Enough RAM", 2));
        sw.sure = false;
        assert_eq!((said(&sw).0, apps(&sw).tone), ("Might not all fit", 1), "never measured: no promise");
        sw.plan = None;
        assert_eq!(said(&sw), ("", String::new(), "Close 2 & restart".into(), true));
    }

    #[test]
    fn a_running_reply_is_asked_about_and_not_now_ends_it() {
        let old = Some(Instant::now());
        let serving = || Seen { ready_at: old, ..seen(Ui::Serving) };
        let mut r = begun(old);
        r.see(&Seen { asked: true, ..serving() });
        assert_eq!(r.line().unwrap().answers, ["When it's done", "Restart now", "Not now"]);
        assert_eq!(text(&r), "Strata is working on a reply. Restarting now cuts it off.");
        assert!(r.active() && !r.under_way(), "a question: the row still says it is in use");
        r.see(&Seen { asked: true, agent: true, ..serving() });
        assert_eq!(text(&r), "An agent is at work. Restarting now interrupts it.");
        r.see(&Seen { waits: true, ..serving() });
        assert_eq!((text(&r), r.line().unwrap().answers),
                   ("Restarts after this reply.", ["", "Restart now", "Cancel"]));
        assert!(r.active());
        r.see(&serving());
        assert!(r.line().is_none(), "kept running");
        // a waiting stop tried, refused as busy, then cancelled: still not an error
        let mut r = begun(old);
        r.see(&Seen { waits: true, ..serving() });
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { waits: true, ..serving() });
        r.see(&serving());
        assert!(r.line().is_none(), "cancelled after a busy retry: no false error");
    }

    #[test]
    fn switching_to_another_model_drops_the_restart() {
        let mut r = begun(Some(Instant::now()));
        r.switched_to("Qwen4 · 256K");
        assert!(r.active(), "same model keeps the restart");
        r.switched_to("Gemma · 128K");
        assert!(r.line().is_none(), "another model drops it");
        let mut r = begun(Some(Instant::now()));
        r.forget();
        assert!(r.line().is_none());
    }

    #[test]
    fn a_use_on_another_model_drops_the_line_an_earlier_restart_left() {
        let old = Instant::now();
        // an earlier restart of this model ended well; its line is still up on the row
        let mut r = begun(Some(old));
        r.see(&Seen { ready_at: Some(old + Duration::from_secs(9)), ..seen(Ui::Serving) });
        assert_eq!(text(&r), "Restarted");
        // a Use of another model on the same engine goes through: that line is not this pick's to show
        r.used(false, "Gemma", None);
        assert!(r.line().is_none(), "a stale finished line does not stay on the newly selected row");
        // and a Use of the model in use still begins its own follow
        let mut fresh = Restart { ask: true, state_path: PathBuf::new(), run: None };
        fresh.used(true, "Qwen4", Some(old));
        assert!(fresh.active() && text(&fresh) == "Turning the engine off");
    }

    #[test]
    fn a_restart_that_fails_says_so() {
        let old = Some(Instant::now());
        let mut r = begun(old);
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { ready_at: old, note: Some("it would not stop"), ..seen(Ui::Serving) });
        assert_eq!((text(&r), note_of(&r), r.line().unwrap().tone), ("Didn't restart", "It would not stop.", 2));
        assert!(!r.active() && !r.done());
        let mut r = begun(old);
        r.see(&seen(Ui::Starting(Instant::now())));
        r.see(&Seen { failed: Some("out of memory"), ..seen(Ui::Idle) });
        assert_eq!((text(&r), note_of(&r)), ("Didn't restart", "Out of memory."));
        let mut r = begun(old);
        r.see(&seen(Ui::Stopping));
        r.see(&Seen { note: Some("Save failed: Locked"), ..seen(Ui::Idle) });
        assert!(note_of(&r).contains("not in place"), "nothing was saved: it does not say it was");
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
