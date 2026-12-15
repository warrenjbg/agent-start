//! The safe stop while the model is busy (busy_dialog.py + main.request_stop / _stop_pending): Turn off, a model
//! switch or an engine switch asked for while a reply runs (or an agent runs a tool between two requests) asks first,
//! in the window, "when it's done / now / keep running". "When it's done" waits for the model to be idle for the
//! engine's grace time (the game stop's rule), then runs the normal, unforced stop; a reply that starts meanwhile
//! keeps it waiting. Nothing here ends a process: every stop is the supervisor's stop_endpoint.

use std::time::Instant;

use agent_start_core::metrics_store::RequestEnd;

use super::{ConfigWrite, EngineCtl, Ev, GAME_STOP_RETRY_S, IDLE_GRACE_S, Ui};

/// main.TOOL_WAIT_S: after a request that ended in a tool call the agent comes back with the tool's result; after
/// this long without it, it is not coming (config.json "tool_wait_s" overrides).
const TOOL_WAIT_S: f64 = 600.0;

/// What a stop is for: Turn off, a model switch (the change and its label), an engine switch (the change, the name).
#[derive(Clone)]
pub enum StopAct {
    Off,
    Switch(ConfigWrite, String),
    Engine(ConfigWrite, String),
}

impl StopAct {
    pub fn is_off(&self) -> bool {
        matches!(self, StopAct::Off)
    }
}

/// The busy question's answers (busy_dialog.DECISIONS).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Busy {
    WhenDone,
    Now,
    Keep,
}

/// One line for what the model is doing (busy_dialog.describe). The window's busy question no longer shows it (the
/// status line above says the same); the tests still read it to follow what the model is doing.
#[cfg(test)]
pub fn describe(act: Option<&agent_start_core::metrics_store::Activity>, tool: Option<&str>, name: &str) -> String {
    if let Some(tool) = tool.filter(|_| act.is_none()) {
        return format!("Agent is running {}", agent_start_core::text_util::short(tool, 24));
    }
    let Some(act) = act else { return format!("{name} is working on a request.") };
    let queued = if act.queued > 0 { format!(" · {} more waiting", act.queued) } else { String::new() };
    let n = |v: f64| agent_start_core::text_util::thousands(v.round() as i64);
    match act.kind {
        "reading" => match (act.frac, act.total) {
            (Some(f), Some(t)) if t > 0.0 => format!("Reading a prompt · {:.0}% of {} tokens{queued}", 100.0 * f, n(t)),
            _ => format!("Reading a prompt{queued}"),
        },
        "generating" => {
            let mut parts = vec!["Writing a reply".to_string()];
            if let Some(t) = act.tokens {
                parts.push(format!("{} tokens", n(t)));
            }
            if let Some(r) = act.rate.filter(|r| *r > 0.0) {
                parts.push(format!("{r:.0} tok/s"));
            }
            parts.join(" · ") + &queued
        }
        _ => format!("{} request{} waiting", act.queued, if act.queued == 1 { "" } else { "s" }),
    }
}

impl EngineCtl {
    /// What makes stopping now cut something off: a running request, or an agent between tool calls. Only while
    /// the polls answer (main.request_stop: unknown is not asked about) and only while serving.
    pub fn busy_now(&self) -> bool {
        self.ui == Ui::Serving
            && self.polled
            && self.metrics_fails == 0
            && (self.metrics.activity().is_some() || self.tool_wait.is_some())
    }

    /// The busy question's activity line (it follows the model while the question is open); tests only.
    #[cfg(test)]
    pub fn busy_line(&self) -> String {
        let act = self.metrics.activity();
        describe(act.as_ref(), self.tool_wait.as_ref().map(|t| t.0.as_str()), &self.name)
    }

    /// "Agent running <tool>": the agent's tool between two requests (the model itself is idle).
    pub fn tool_running(&self) -> Option<&str> {
        self.tool_wait.as_ref().filter(|_| self.metrics.activity().is_none()).map(|t| t.0.as_str())
    }

    /// Turn off / a switch while serving: straight away when the model is idle, else the question.
    pub(super) fn request_stop(&mut self, act: StopAct) -> Result<(), String> {
        if self.busy_now() {
            self.busy_ask = Some(act);
            self.show_window_req = true;
            return Ok(());
        }
        if self.execute(act, false) { Ok(()) } else { Err(format!("{} could not be turned off now", self.name)) }
    }

    /// The stop itself (main._execute): the supervisor's stop, the switch kept for when it has stopped.
    pub(super) fn execute(&mut self, act: StopAct, force: bool) -> bool {
        let Some(m) = self.mgr.clone() else { return false };
        self.stop_asked_at = Some(Instant::now()); // an exit right after this is never restarted automatically
        let tx = self.tx.clone();
        if !m.stop_endpoint(
            Box::new(move |r| {
                let _ = tx.send(Ev::Stopped(r));
            }),
            force,
        ) {
            return false;
        }
        (self.busy_ask, self.stop_pending, self.pending_idle_since) = (None, None, None);
        self.note = match act {
            StopAct::Off => None,
            StopAct::Switch(write, label) => {
                let n = format!("Switching to {label}…");
                self.pending_switch = Some((write, label));
                Some(n)
            }
            StopAct::Engine(write, name) => {
                let n = format!("Turning {} off · then switching to {name}…", self.name);
                self.pending_engine = Some((write, name));
                Some(n)
            }
        };
        self.ui = Ui::Stopping;
        true
    }

    /// The busy question's answer. Now: the forced stop; when it's done: wait for the model to be idle; keep
    /// running: nothing (an exit waiting on this stop is dropped too).
    pub fn busy_decide(&mut self, d: Busy) {
        let Some(act) = self.busy_ask.take() else { return };
        if self.ui != Ui::Serving {
            return; // it stopped meanwhile
        }
        if self.update_installing.get() {
            self.note = Some(super::INSTALLING_NOTE.into());
            return; // the installer runs and the app exits in a moment
        }
        match d {
            Busy::Now => {
                if !self.execute(act, true) {
                    self.note = Some(format!("{} could not be turned off now", self.name));
                }
            }
            Busy::WhenDone => {
                self.stop_pending = Some(act);
                self.pending_idle_since = None;
            }
            Busy::Keep => self.exit_pending = false,
        }
    }

    /// "Cancel" on the pending line: the engine keeps running.
    pub fn cancel_pending_stop(&mut self) {
        if self.stop_pending.take().is_some() {
            self.pending_idle_since = None;
            self.exit_pending = false;
        }
    }

    /// The pending line and the main button while a stop waits: ("Turns off after this reply · ", "Stop now").
    pub fn pending_texts(&self) -> Option<(String, &'static str)> {
        let act = self.stop_pending.as_ref().filter(|_| self.ui == Ui::Serving)?;
        let what = match act {
            StopAct::Off if self.exit_pending => "Turns off and exits",
            StopAct::Off => "Turns off",
            StopAct::Switch(..) => "Switches model",
            StopAct::Engine(..) => "Switches engine",
        };
        let whose = if self.tool_running().is_some() { "the agent's reply" } else { "this reply" };
        Some((format!("{what} after {whose}"), if act.is_off() { "Stop now" } else { "Switch now" }))
    }

    /// Every poll while a stop waits (main._check_pending_stop): run it once the model has been idle for the
    /// engine's grace time; without polls (no idle signal) it is tried every GAME_STOP_RETRY_S. A game stop wins.
    pub(super) fn check_pending_stop(&mut self) {
        if self.stop_pending.is_none() || self.ui != Ui::Serving || self.game_stop.is_some() {
            return;
        }
        if !self.polled {
            if self.pending_idle_since.is_none_or(|t| t.elapsed().as_secs_f64() >= GAME_STOP_RETRY_S) {
                self.pending_idle_since = Some(Instant::now());
                self.run_pending();
            }
            return;
        }
        if self.metrics_fails > 0 {
            return; // unknown is not idle
        }
        if self.metrics.activity().is_some() || self.tool_wait.is_some() {
            self.pending_idle_since = None; // busy (again), or the agent runs a tool: keep waiting
            return;
        }
        let grace = self.mgr.as_ref().map_or(IDLE_GRACE_S, |m| m.engine().idle_grace_s().unwrap_or(IDLE_GRACE_S));
        match self.pending_idle_since {
            None => self.pending_idle_since = Some(Instant::now()),
            Some(t) if t.elapsed().as_secs_f64() >= grace => self.run_pending(),
            Some(_) => {}
        }
    }

    /// The waiting stop, unforced: a reply that slipped in makes the engine refuse it, and it waits again.
    fn run_pending(&mut self) {
        let Some(act) = self.stop_pending.take() else { return };
        if self.update_installing.get() {
            return; // the installer runs and the app exits in a moment
        }
        let off = act.is_off();
        if off && let Some(m) = &self.mgr {
            // the toast says why it stopped now (the window may be hidden in the tray)
            m.set_next_toast(&format!("{} turned off", self.name), "Turned off after the reply finished · freed {freed}.");
        }
        self.pending_retry = true;
        if !self.execute(act.clone(), false) {
            self.pending_retry = false;
            self.clear_stop_toast();
            self.stop_pending = Some(act);
        }
    }

    /// How the last request ended (main._track_request_end): one that ended in a tool call means the agent sends
    /// another once its tool ran, so the model is not done yet.
    pub(super) fn track_request_end(&mut self, last_end: Option<&RequestEnd>) {
        if let Some(act) = self.metrics.activity() {
            if act.kind == "reading" {
                self.req_end = None; // a new request: the previous one's sample says nothing about it
            } else if act.kind == "generating" && (act.phase.is_some() || act.tool_call) {
                self.req_end = Some(RequestEnd { tool_call: act.tool_call, tool: act.tool.clone() });
            }
            self.was_busy = true;
            let generated = act.tokens.filter(|_| act.kind == "generating");
            self.reply.busy(self.t0.elapsed().as_secs_f64(), generated);
            return;
        }
        if last_end.is_some() || self.was_busy {
            let end = last_end.cloned().or_else(|| self.req_end.clone()).unwrap_or_default();
            // a long reply finished (not a tool call the agent comes back from): told when the window is not in front
            let now = self.t0.elapsed().as_secs_f64();
            if let Some(f) = self.reply.ended(now, self.reply_tokens.take(), end.tool_call) {
                self.reply_finished(&f);
            }
            self.tool_wait = if end.tool_call {
                let sampled = self.req_end.as_ref().filter(|s| s.tool_call).and_then(|s| s.tool.clone());
                Some((end.tool.or(sampled).unwrap_or_else(|| "a tool".into()), Instant::now()))
            } else {
                None
            };
            (self.req_end, self.was_busy) = (None, false);
        }
        let wait = self.cfg.get("tool_wait_s").and_then(serde_json::Value::as_f64).filter(|w| *w > 0.0);
        if self.tool_wait.as_ref().is_some_and(|(_, at)| at.elapsed().as_secs_f64() > wait.unwrap_or(TOOL_WAIT_S)) {
            self.tool_wait = None; // the agent never came back
        }
    }

    /// Not serving any more: nothing of the busy question, a waiting stop or an agent's tool outlives the run.
    pub(super) fn clear_busy_state(&mut self) {
        (self.busy_ask, self.stop_pending, self.pending_idle_since) = (None, None, None);
        (self.tool_wait, self.req_end, self.was_busy) = (None, None, false);
        self.reply.reset();
        self.reply_tokens = None;
    }

    /// "Reply finished · 1,234 tokens in 42 s" while the window is hidden or another window is in front (Settings
    /// can turn it off). The toast itself opens the window.
    fn reply_finished(&mut self, f: &agent_start_core::reply_notice::Finished) {
        if !self.reply_toast || self.window_front {
            return;
        }
        let model = self.model.clone().or_else(|| self.metrics.model.clone()).unwrap_or_else(|| self.name.clone());
        let tx = self.toast_tx.clone();
        let on_action: agent_start_system::toasts::OnAction = std::sync::Arc::new(move |a| {
            let _ = tx.send(a); // the app has exited: nothing receives it
        });
        self.pc.toast(&agent_start_core::reply_notice::text(f), &model, &[], on_action);
    }
}

/// The exit question's answers (main.quit_app's Yes / No / Cancel).
/// What the exit question asked about (the state it was drawn in).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ExitKind {
    Off,
    Loading,
    Serving,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Exit {
    /// Serving: turn the engine off (the safe stop), then exit. Loading: cancel the start, then exit.
    Stop,
    /// Serving: exit and leave the engine running.
    Leave,
    Cancel,
}

impl EngineCtl {
    /// Exit (the tray's Exit, or closing the window with the tray off), as main.quit_app: off, at once; serving,
    /// "Stop Strata before exit?"; loading, "Cancel start and exit?"; while it stops, not yet. Nothing quits while
    /// the update installs (the installer ends the app itself).
    pub fn request_exit(&mut self) {
        self.show_window_req = true;
        if self.update_installing.get() || self.exit_pending {
            return;
        }
        match self.ui {
            Ui::Idle if !self.exit_ask => self.quit_when_idle(),
            Ui::Stopping => self.note = Some("Stopping · please wait before closing…".into()),
            _ => self.exit_ask = true,
        }
    }

    /// Off: quit now, or once the apps being reopened are all started again.
    fn quit_when_idle(&mut self) {
        if self.reopening > 0 {
            self.exit_pending = true; // the end of drain quits once the reopen worker is done
        } else {
            self.quit_req = true;
        }
    }

    /// What the exit question asks about now.
    pub fn exit_kind(&self) -> ExitKind {
        match self.ui {
            Ui::Serving | Ui::Stopping => ExitKind::Serving,
            Ui::Starting(_) | Ui::Preparing => ExitKind::Loading,
            Ui::Idle => ExitKind::Off,
        }
    }

    /// The exit question's answer. The question belongs to the state it was asked in: when that changed meanwhile,
    /// it is asked again (main.quit_app's "state changed under the modal box").
    pub fn exit_decide(&mut self, d: Exit, asked: ExitKind) {
        if !std::mem::take(&mut self.exit_ask) || d == Exit::Cancel {
            return;
        }
        if self.update_installing.get() {
            self.note = Some(super::INSTALLING_NOTE.into());
            return;
        }
        self.abandon_queued_switch(); // the app is leaving: no switch afterwards
        if asked != self.exit_kind() {
            self.exit_ask = true; // the state changed under the question: it is asked again, in its new words
            return;
        }
        match self.ui {
            Ui::Idle => self.quit_when_idle(),
            Ui::Serving if d == Exit::Leave => self.quit_req = true, // the engine keeps running
            Ui::Serving => {
                self.exit_pending = true;
                // the busy question and a waiting stop give way to the exit's own Turn off (which asks again
                // while a reply runs)
                (self.stop_pending, self.pending_idle_since) = (None, None);
                if let Err(e) = self.request_stop(StopAct::Off) {
                    self.exit_pending = false;
                    self.note = Some(e);
                }
            }
            Ui::Starting(_) if self.fit_pending.take().is_some() => {
                // still in the GPU-fit pre-check: nothing was launched; the apps closed for it come back first
                self.ui = Ui::Idle;
                self.exit_pending = true;
                self.reopen(); // the app quits once they were started again
            }
            Ui::Starting(_) => {
                let Some(m) = self.mgr.clone() else {
                    self.quit_req = true;
                    return;
                };
                let tx = self.tx.clone();
                if m.stop_endpoint(Box::new(move |r| {
                    let _ = tx.send(Ev::Stopped(r));
                }), false)
                {
                    (self.ui, self.exit_pending) = (Ui::Stopping, true);
                } else {
                    self.note = Some(format!("{} could not be stopped now", self.name));
                }
            }
            Ui::Preparing if self.sweep.is_some() => {
                self.exit_pending = true;
                self.sweep_cancel(); // nothing started, nothing closed (the kept apps of a switch come back)
            }
            Ui::Preparing => {
                // the scan or the closing of the ticked apps runs: it ends first, then nothing starts
                self.exit_pending = true;
                self.note = Some("Finishing the app sweep, then exiting…".into());
            }
            Ui::Stopping => self.exit_pending = true,
        }
    }
}

impl EngineCtl {
    /// "Switch when ready": a model picked while the engine starts is kept (a second pick replaces it) and the
    /// engine block says "Switching to <label> when ready". Nothing is written and nothing stops now: the start
    /// that runs is left alone.
    pub(super) fn queue_switch(&mut self, write: ConfigWrite, label: String) {
        self.queued_switch = Some((write, label));
    }

    /// The engine block's line while a switch waits for the start: "When ready, switches to <label>" (the verb
    /// first, so a long name is what gets cut). Before the launch (the scan or the closing of the ticked apps still
    /// runs) it is not waiting for a start: "Switching to <label>…".
    pub fn queued_line(&self) -> Option<String> {
        let name = |l: &str| agent_start_core::text_util::short(l.split(" · ").next().unwrap_or(l).trim(), 32);
        self.queued_switch.as_ref().map(|(_, l)| {
            if self.ui == Ui::Preparing {
                format!("Switching to {}…", name(l))
            } else {
                format!("When ready, switches to {}", name(l))
            }
        })
    }

    /// A pick while the start is still being prepared (the scan, the close-apps list, or the closing of the ticked
    /// apps: nothing launched): the old model's turn-on is dropped and the new model's begins now, with its own scan
    /// and close-apps step. Apps already closed for the old one stay closed and are kept for the reopen, as across a
    /// switch while serving. When the choice cannot be written the old turn-on ends as a cancelled one does and the
    /// note says why. True when the old turn-on was replaced or ended (the caller goes no further with it); false
    /// when there is no such pick or an exit waits.
    pub(super) fn switch_before_launch(&mut self) -> bool {
        if self.ui != Ui::Preparing || self.exit_pending {
            return false;
        }
        let Some((write, label)) = self.queued_switch.take() else { return false };
        // the apps closed for this start, taken first: a start the rebuild's watcher report may make (new_start)
        // would drop them, and they are this switch's apps
        let kept = std::mem::take(&mut self.records);
        let keep = self.keep_records || !kept.is_empty();
        // write_config rebuilds the supervisor, which it does only while off: nothing of this start was launched
        self.sweep = None;
        self.ui = Ui::Idle;
        if !self.write_config(&write, &label) {
            let why = self.note.take().unwrap_or_default();
            let why = why.strip_prefix("Not changed: ").unwrap_or(&why).to_string();
            (self.records, self.keep_records) = (kept, false);
            self.reopen(); // as a cancelled start: what was closed for it comes back
            self.note = Some(format!("Not switched to {label}: {why}"));
            return true;
        }
        if self.ui != Ui::Idle || self.reload_when_idle {
            // the rebuild did not happen now: a report the old watchers still held acted on the moment the engine
            // read as off (it may have started it), or the old supervisor kept its port. No turn-on over that: the
            // closed apps stay kept for the reopen, and the new settings apply at the next start.
            let mut records = std::mem::take(&mut self.records);
            records.extend(kept);
            (self.records, self.keep_records) = (records, keep);
            self.note = Some(format!("{label} is saved · applies at the next start"));
            return true;
        }
        self.begin_turn_on();
        (self.records, self.keep_records) = (kept, keep);
        true
    }

    /// The start a pick waits for is being cancelled (the main button, the list's Cancel, Exit, a game): the pick
    /// goes now, and why is said once the engine is off.
    pub(super) fn abandon_queued_switch(&mut self) {
        if let Some((_, l)) = self.queued_switch.take() {
            self.queued_dropped = Some(l);
        }
    }

    /// The line's Cancel: the start goes on, the switch is forgotten.
    pub fn cancel_queued_switch(&mut self) {
        if let Some((_, l)) = self.queued_switch.take() {
            self.note = Some(format!("Not switching to {l}"));
        }
    }

    /// After every drain: the start reached Serving: the normal switch now (a running reply asks first, as any
    /// switch does); the start ended without serving (failed, crashed, stopped): the switch is dropped and the
    /// reason said once it is off. While it starts or stops: kept. A pick a cancel dropped is said once off.
    pub(super) fn settle_queued_switch(&mut self) {
        if self.ui == Ui::Idle
            && let Some(l) = self.queued_dropped.take()
        {
            self.note = Some(format!("Not switched to {l}: the start was cancelled"));
        }
        if self.ui == Ui::Serving {
            // the stop that would have cancelled the start did not happen and it serves: nothing to say later
            self.queued_dropped = None;
        }
        if self.queued_switch.is_none() || matches!(self.ui, Ui::Starting(_) | Ui::Preparing | Ui::Stopping) {
            return;
        }
        let Some((write, label)) = self.queued_switch.take() else { return };
        match self.ui {
            Ui::Serving => {
                if let Err(e) = self.apply_config(write, label) {
                    self.note = Some(e);
                }
            }
            _ => {
                let why = if self.failed.is_some() { "the start failed" } else { "the start ended" };
                let words = format!("Not switched to {label}: {why}");
                match self.failed.as_mut() {
                    // the failure's own message is what the window shows: the dropped switch goes under it
                    Some((e, _)) => *e = format!("{e}\n{words}"),
                    None => self.note = Some(words),
                }
            }
        }
    }
}

/// The engine block's load line while a start runs: the phase, how far, what it says, and whether it warns.
pub struct LoadView {
    pub label: String,
    pub frac: f32,
    pub elapsed: String,
    pub line: String,
    pub warn: bool,
}

impl EngineCtl {
    /// The load progress (main._progress_tick): the run log's phase and a bar that never goes back; the engine
    /// log's verdict wins (waiting for RAM, Low-RAM mode); the usual load time beside it. None: not loading (or the
    /// GPU-fit pre-check still runs: nothing was launched).
    pub fn load_view(&mut self) -> Option<LoadView> {
        let Ui::Starting(_) = self.ui else { return None };
        let at = self.launched_at.filter(|_| self.fit_pending.is_none())?;
        let elapsed = at.elapsed().as_secs_f64();
        let expected = (self.expected_s > 0.0).then_some(self.expected_s);
        let id = self.mgr.as_ref().map_or("", |m| m.engine().id());
        let p = self.load.progress(id, elapsed, expected);
        let (mut label, mut detail, mut warn) = (p.label, p.detail, false);
        let report = self.load.report();
        match report.as_ref().map(|r| r.mode) {
            Some(agent_start_core::engine_log::Mode::WaitingForRam) => {
                label = "Waiting for RAM".into();
                warn = true;
                if let (Some(need), Some(free)) = (report.as_ref().and_then(|r| r.arena_gib),
                                                   report.as_ref().and_then(|r| r.available_gib))
                {
                    detail = Some(format!("needs {need:.0} GB, {free:.0} GB free"));
                }
            }
            Some(agent_start_core::engine_log::Mode::LowRam) => {
                label = "Low-RAM mode".into();
                detail = Some("reading experts from SSD · slower".into());
                warn = true;
            }
            _ => {}
        }
        let usual = crate::load_watch::usually(expected);
        let line = [detail.unwrap_or_default(), if warn { String::new() } else { usual }]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Some(LoadView {
            label,
            frac: p.frac as f32,
            elapsed: agent_start_core::load_progress::fmt_elapsed(elapsed),
            line,
            warn,
        })
    }

    /// Serving in Strata's slower Low-RAM mode (the engine log said so): "Reading from SSD (slower) · ~3.2 GB short".
    pub fn low_ram_line(&self) -> Option<String> {
        if self.ui != Ui::Serving || self.loaded == Some(false) {
            return None;
        }
        let r = self.load.report().filter(|r| r.mode == agent_start_core::engine_log::Mode::LowRam)?;
        let short = r.short_gib.filter(|s| *s > 0.0).map(|s| format!(" · ~{s:.1} GB short")).unwrap_or_default();
        Some(format!("Reading from SSD (slower){short}"))
    }

    /// Serving, but the supervisor says the model is not loaded yet (adopted mid-load, or unloaded).
    pub fn still_loading(&self) -> bool {
        self.ui == Ui::Serving && self.loaded == Some(false)
    }
}

#[cfg(test)]
impl EngineCtl {
    /// A game stop as the watch controller asks for it.
    pub fn request_stop_for_test(&mut self, title: &str) {
        agent_start_core::watch_controller::WatchHost::request_stop(self, title, "game");
    }
}
