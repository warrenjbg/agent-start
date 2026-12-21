//! `watch_controller.py`: what the app does about OTHER apps while the engine serves.
//!
//!   * a game starts            -> turn the engine off safely / ask / nothing   ("When a game starts")
//!   * an app takes the memory  -> the same, with its own setting               ("When memory runs low")
//!   * that game / app closes   -> offer or do the turn-on                      ("When that app closes")
//!
//! No window and no threads here: the app is reached only through [`WatchHost`], the watchers only through
//! [`WatcherPort`]. This controller never stops or starts the engine itself and never touches a process: it asks
//! the host (request_stop / cancel_start / turn_on), which owns the stop state machine.

use serde_json::Value;

use crate::game_watch::{GameStart, Source};
use crate::mem_watch::MemReport;
use crate::resume_watch::{ResumeTarget, target_for_app, target_for_game};

pub const GAME_ACTIONS: [&str; 3] = ["off", "ask", "none"];
/// the "Turn off" button of a game / memory toast works this long after it
pub const GAME_ALERT_VALID_S: f64 = 1800.0;
pub const RESUME_ACTIONS: [&str; 3] = ["ask", "on", "none"];
/// the "Turn on" button of the "closed" toast works this long
pub const RESUME_ALERT_VALID_S: f64 = 1800.0;
/// remembered causes (game / app) of this session's alerts
pub const RESUME_TARGETS_MAX: usize = 8;
/// one automatic turn-on per app in this time; a repeat asks instead
pub const RESUME_AUTO_GAP_S: f64 = 1800.0;
/// a held-back game / memory alert whose cause cannot be re-checked is dropped after this long (a memory alert
/// always: low memory is a moment)
pub const QUEUED_MAX_AGE_S: f64 = 60.0;
/// agentstart://game-off, ://resume-on, ://not-game (toast buttons)
pub const PROTOCOL: &str = "agentstart";

/// The three choices of "When a game starts" / "When memory runs low", naming the engine.
pub fn action_label(action: &str, engine: &str) -> String {
    match action {
        "off" => format!("Turn {engine} off"),
        "ask" => "Ask me".into(),
        _ => "Do nothing".into(),
    }
}

/// The three choices of "When that app closes", naming the engine.
pub fn resume_label(action: &str, engine: &str) -> String {
    match action {
        "on" => format!("Turn {engine} back on"),
        "ask" => "Ask me".into(),
        _ => "Do nothing".into(),
    }
}

/// main._short: '.exe' dropped, cut to `limit` characters with an ellipsis.
pub fn short(name: &str, limit: usize) -> String {
    let n = if name.to_lowercase().ends_with(".exe") { &name[..name.len() - 4] } else { name };
    if n.chars().count() <= limit {
        return n.to_string();
    }
    let mut s: String = n.chars().take(limit.saturating_sub(1)).collect();
    s.push('…');
    s
}

/// The action of an agentstart:// argument: "game-off", "resume-on", "not-game", "show" (any other agentstart:
/// URL), or None. A verb with a query or a path after it is only "show".
pub fn parse_protocol(argv: &[String]) -> Option<&'static str> {
    for a in argv {
        let low = a.to_lowercase();
        let Some(rest) = low.strip_prefix(&format!("{PROTOCOL}:")) else { continue };
        if rest.contains('?') || rest.contains('#') {
            return Some("show");
        }
        let body = rest.strip_prefix("//").unwrap_or(rest);
        // urlsplit: netloc up to the first '/', else the path without its leading slashes
        let verb = match rest.strip_prefix("//") {
            Some(_) => {
                let (netloc, path) = body.split_once('/').unwrap_or((body, ""));
                if netloc.is_empty() { path.trim_start_matches('/').trim_matches('/').to_string() }
                else if path.trim_matches('/').is_empty() { netloc.to_string() } else { String::new() }
            }
            None => body.trim_start_matches('/').trim_matches('/').to_string(),
        };
        return Some(match verb.as_str() {
            "game-off" => "game-off",
            "resume-on" => "resume-on",
            "not-game" => "not-game",
            _ => "show",
        });
    }
    None
}

/// What a game / memory alert came from.
#[derive(Debug, Clone, PartialEq)]
pub enum Src {
    Game(GameStart),
    App(MemReport),
}

impl Source for Src {
    fn pid_ct(&self) -> Option<(u32, f64)> {
        match self {
            Src::Game(g) => g.pid_ct(),
            Src::App(r) => r.pid_ct(),
        }
    }
    fn members(&self) -> Vec<(u32, f64)> {
        match self {
            Src::Game(g) => g.members(),
            Src::App(r) => r.members(),
        }
    }
    fn exe(&self) -> Option<&str> {
        match self {
            Src::Game(g) => g.exe(),
            Src::App(r) => r.exe(),
        }
    }
}

/// The host's state names this controller reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostState {
    Idle,
    Starting,
    Active,
    Other,
}

/// How the controller reaches the app (all on the UI thread).
pub trait WatchHost {
    /// monotonic seconds
    fn now(&self) -> f64;
    fn toast(&mut self, title: &str, msg: &str, buttons: Vec<(String, String)>);
    /// toast buttons work (agentstart:// opens THIS exe and the app listens for it)
    fn toast_buttons(&self) -> bool;
    fn save_state(&mut self, key: &str, value: Value);
    fn game_dirs(&self) -> Vec<String>;
    fn state(&self) -> HostState;
    /// the model is loaded: Some(true) / Some(false) / None unknown
    fn loaded(&self) -> Option<bool>;
    /// the engine process is still loading (Python: start_phase == "server")
    fn start_phase_server(&self) -> bool;
    /// changes with every start (an alert belongs to one session)
    fn start_token(&self) -> u64;
    fn exit_pending(&self) -> bool;
    fn destroyed(&self) -> bool;
    /// a dialog / box / update is in the way
    fn blocked(&self) -> bool;
    fn engine_name(&self) -> String;
    fn engine_configured(&self) -> bool;
    fn engine_mb(&self) -> Option<f64>;
    /// a "Reopen" offer is waiting (a start would discard it)
    fn reopen_waiting(&self) -> bool;
    /// the safe turn-off for that app (reason "game" | "memory")
    fn request_stop(&mut self, title: &str, reason: &str);
    /// true when the cancel started
    fn cancel_start(&mut self) -> bool;
    fn turn_on(&mut self, skip_sweep: bool);
    fn show_window(&mut self);
}

/// The watchers as the controller drives them (thread-safe handles in the app, recorders in tests).
pub trait WatcherPort {
    fn arm_games(&self, on: bool);
    fn arm_memory(&self, on: bool);
    /// was this alert's game / app still running at the last pass? None = cannot tell
    fn seen_running(&self, src: &Src) -> Option<bool>;
    fn forget(&self, report: &MemReport);
    fn resume_watch(&self, target: ResumeTarget);
    fn resume_cancel(&self);
}

/// A game / memory alert held back until it can be acted on.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub title: String,
    pub ram_mb: f64,
    /// monotonic time it was first queued
    pub at: f64,
    pub token: u64,
    pub src: Option<Src>,
    pub why: String,
}

/// The last "Ask me" toast of a game / memory alert.
#[derive(Debug, Clone, PartialEq)]
pub struct GameAlert {
    pub at: f64,
    pub token: u64,
    pub title: String,
    /// "game" | "memory"
    pub reason: &'static str,
    /// the game's exe file name (for "Not a game"); "" for memory alerts
    pub exe: String,
}

pub struct WatchController {
    pub game_action: &'static str,
    pub game_pref: bool,
    pub mem_action: &'static str,
    pub resume_action: &'static str,
    pub watchers: Option<Box<dyn WatcherPort>>,
    pub games_armed: bool,
    pub mem_armed: bool,
    pub game_queued: Option<Queued>,
    pub mem_queued: Option<Queued>,
    requeue_at: Option<f64>,
    pub game_alert: Option<GameAlert>,
    /// alert title -> what to watch for, oldest first
    pub resume_targets: Vec<(String, ResumeTarget)>,
    pub resume_alert: Option<(f64, String)>,
    /// title -> monotonic time of its automatic turn-on, oldest first
    pub resume_auto_at: Vec<(String, f64)>,
    /// the game a still-loading start was cancelled for
    pub cancel_game: Option<String>,
    /// wall clock for targets (Unix seconds) and the working folder relative paths are read against
    pub now_wall: f64,
    pub cwd: String,
}

fn pick(v: Option<&Value>, allowed: &[&'static str]) -> Option<&'static str> {
    let s = v?.as_str()?;
    allowed.iter().copied().find(|a| *a == s)
}

impl WatchController {
    /// The saved choices (state.json): game_action (v1.8.0's game_alert false = "none", else "off"),
    /// memory_action and resume_action ("ask" when missing).
    pub fn new(saved: &Value) -> Self {
        let ga = pick(saved.get("game_action"), &GAME_ACTIONS)
            .unwrap_or(if saved.get("game_alert") == Some(&Value::Bool(false)) { "none" } else { "off" });
        Self {
            game_action: ga,
            game_pref: ga != "none",
            mem_action: pick(saved.get("memory_action"), &GAME_ACTIONS).unwrap_or("ask"),
            resume_action: pick(saved.get("resume_action"), &RESUME_ACTIONS).unwrap_or("ask"),
            watchers: None,
            games_armed: false,
            mem_armed: false,
            game_queued: None,
            mem_queued: None,
            requeue_at: None,
            game_alert: None,
            resume_targets: Vec::new(),
            resume_alert: None,
            resume_auto_at: Vec::new(),
            cancel_game: None,
            now_wall: 0.0,
            cwd: String::new(),
        }
    }

    // ------------------------------------------------------------------ arming

    /// Arm / disarm both checks for the host's current state.
    pub fn arm(&mut self, h: &dyn WatchHost) {
        let st = h.state();
        self.arm_games(matches!(st, HostState::Starting | HostState::Active));
        self.arm_memory(st == HostState::Active && h.loaded() == Some(true));
    }

    /// Watch for game launches only while the engine serves.
    pub fn arm_games(&mut self, want: bool) {
        let want = want && self.game_pref && self.watchers.is_some();
        if want == self.games_armed {
            return;
        }
        self.games_armed = want;
        if !want {
            self.game_queued = None;
        }
        if let Some(w) = &self.watchers {
            w.arm_games(want);
        }
    }

    /// Watch for memory pressure from READY (model loaded) until the stop.
    pub fn arm_memory(&mut self, want: bool) {
        let want = want && self.mem_action != "none" && self.watchers.is_some();
        if want == self.mem_armed {
            return;
        }
        self.mem_armed = want;
        if !want {
            self.mem_queued = None;
        }
        if let Some(w) = &self.watchers {
            w.arm_memory(want);
        }
    }

    // ------------------------------------------------------------------ session hooks

    /// The engine is coming up (a start, or an adopted server): alerts of the last session are void.
    pub fn new_session(&mut self) {
        self.game_alert = None;
        self.cancel_resume();
    }

    pub fn has_queued(&self) -> bool {
        self.game_queued.is_some() || self.mem_queued.is_some()
    }

    pub fn take_cancel_game(&mut self) -> Option<String> {
        self.cancel_game.take()
    }

    fn buttons(&self, h: &dyn WatchHost, label: &str, verb: &str) -> Vec<(String, String)> {
        if h.toast_buttons() { vec![(label.to_string(), format!("{PROTOCOL}://{verb}"))] } else { Vec::new() }
    }

    // ------------------------------------------------------------------ a game started / memory runs low

    /// Safe Turn off because a game started ("game") or an app took the memory ("memory"); waits while a dialog
    /// is in the way.
    pub fn stop_for(&mut self, h: &mut dyn WatchHost, title: &str, reason: &str, ram_mb: f64, src: Option<Src>) {
        if h.state() != HostState::Active {
            return;
        }
        if h.blocked() {
            self.queue(h, if reason == "memory" { "memory" } else { "game" }, title, ram_mb, src, "");
            return;
        }
        h.request_stop(title, reason);
    }

    fn queue(&mut self, h: &dyn WatchHost, kind: &str, title: &str, ram_mb: f64, src: Option<Src>, why: &str) {
        let at = self.requeue_at.unwrap_or_else(|| h.now());
        let q = Queued { title: title.into(), ram_mb, at, token: h.start_token(), src, why: why.into() };
        if kind == "memory" {
            self.mem_queued = Some(q);
        } else {
            self.game_queued = Some(q);
        }
    }

    fn source_running(&self, src: Option<&Src>) -> Option<bool> {
        self.watchers.as_ref()?.seen_running(src?)
    }

    /// A held-back alert is delivered only while its cause still stands: same start, and the game / app still
    /// running. A game seen running is delivered however long the load took; anything that cannot be re-checked,
    /// and every memory alert, only within QUEUED_MAX_AGE_S.
    fn still_due(&self, h: &dyn WatchHost, q: &Queued, kind: &str) -> bool {
        if q.token != h.start_token() {
            return false;
        }
        let age = h.now() - q.at;
        let running = self.source_running(q.src.as_ref());
        if running == Some(false) {
            return false;
        }
        if age > QUEUED_MAX_AGE_S && (kind == "memory" || running.is_none()) {
            if kind == "memory"
                && let (Some(w), Some(Src::App(r))) = (&self.watchers, &q.src)
            {
                w.forget(r); // reported once per arm: let it be reported fresh, not lost
            }
            return false;
        }
        true
    }

    /// Every tick: deliver what was held back, once nothing is in the way.
    pub fn deliver_queued(&mut self, h: &mut dyn WatchHost) {
        if h.state() != HostState::Active || h.loaded() == Some(false) || h.blocked() {
            return;
        }
        if let Some(q) = self.game_queued.take()
            && self.still_due(h, &q, "game")
        {
            self.requeue_at = Some(q.at);
            self.on_game_started(h, &q.title, q.ram_mb, q.src.clone());
            self.requeue_at = None;
        }
        if !h.blocked()
            && let Some(q) = self.mem_queued.take()
            && self.still_due(h, &q, "memory")
        {
            self.requeue_at = Some(q.at);
            self.on_memory_app(h, &q.title, q.ram_mb, &q.why, q.src.clone());
            self.requeue_at = None;
        }
    }

    /// The memory check reported an app that holds a lot of memory while the PC runs short.
    pub fn on_memory_app(&mut self, h: &mut dyn WatchHost, title: &str, ram_mb: f64, why: &str, src: Option<Src>) {
        self.remember_target(h, title, src.as_ref(), "app");
        if self.mem_action == "none" || h.destroyed() || h.state() != HostState::Active || h.loaded() == Some(false) {
            return;
        }
        if h.blocked() {
            self.queue(h, "memory", title, ram_mb, src, why);
            return;
        }
        if self.mem_action == "off" {
            self.stop_for(h, title, "memory", ram_mb, src); // the stop's own toast says why
            return;
        }
        let name = h.engine_name();
        self.game_alert = Some(GameAlert { at: h.now(), token: h.start_token(), title: title.into(), reason: "memory",
                                           exe: String::new() });
        let buttons = self.buttons(h, &format!("Turn off {name}"), "game-off");
        let tail = if buttons.is_empty() { " Open Agent Start to turn it off." } else { "" };
        let msg = format!("{} is using {:.1} GB while {name} is running.{tail}", short(title, 40), ram_mb / 1024.0);
        h.toast("Memory is running low", &msg, buttons);
    }

    /// The game watcher reported a game started while serving (or loading).
    pub fn on_game_started(&mut self, h: &mut dyn WatchHost, title: &str, ram_mb: f64, src: Option<Src>) {
        if !self.game_pref || h.destroyed() {
            return;
        }
        self.remember_target(h, title, src.as_ref(), "game");
        let st = h.state();
        let name = h.engine_name();
        let small = matches!(&src, Some(Src::Game(g)) if g.small);
        // below the game RAM floor long after it started: maybe a tool in a game folder. Never turned off for that
        // by itself; the user is asked (the toast's button still works).
        let action = if self.game_action == "off" && small { "ask" } else { self.game_action };
        if st == HostState::Starting && h.start_phase_server() && action == "off" && !h.exit_pending() {
            if h.cancel_start() {
                h.toast(&format!("{name} start cancelled"),
                        &format!("{} started, so {name} stopped loading and left the memory to it.", short(title, 40)),
                        Vec::new());
                self.cancel_game = Some(title.into()); // offered again once the game closes
            } else {
                self.queue(h, "game", title, ram_mb, src, ""); // not cancelled: tell once the engine is ready
            }
            return;
        }
        if st == HostState::Starting || (st == HostState::Active && h.loaded() == Some(false)) {
            self.queue(h, "game", title, ram_mb, src, ""); // tell once the engine is ready
            return;
        }
        if st != HostState::Active {
            return;
        }
        if h.blocked() {
            self.queue(h, "game", title, ram_mb, src, "");
            return;
        }
        let free = match h.engine_mb() {
            Some(mb) if mb != 0.0 => format!("~{:.0} GB", mb / 1024.0),
            _ => "its memory".into(),
        };
        if action == "off" {
            self.stop_for(h, title, "game", ram_mb, src); // the stop's own toast says why
            return;
        }
        let exe = match &src {
            Some(Src::Game(g)) => g.name.clone(),
            _ => String::new(),
        };
        let (at, token) = (h.now(), h.start_token());
        self.game_alert = Some(GameAlert { at, token, title: title.into(), reason: "game", exe: exe.clone() });
        let mut buttons = self.buttons(h, &format!("Turn off {name}"), "game-off");
        if !buttons.is_empty() && !exe.is_empty() {
            buttons.extend(self.buttons(h, "Not a game", "not-game"));
        }
        let tail = if buttons.is_empty() { " Open Agent Start to turn it off." } else { "" };
        let msg = format!("{} started while {name} is running ({free}).{tail}", short(title, 40));
        h.toast("Game started", &msg, buttons);
    }

    fn fresh_alert(&self, h: &dyn WatchHost) -> Option<&GameAlert> {
        self.game_alert.as_ref().filter(|a| h.now() - a.at < GAME_ALERT_VALID_S && a.token == h.start_token())
    }

    /// The game toast's "Turn off" button: only for the alert of this serving session within GAME_ALERT_VALID_S;
    /// an old notification only opens the window.
    pub fn game_off_requested(&mut self, h: &mut dyn WatchHost) {
        let Some(alert) = self.fresh_alert(h).cloned().filter(|_| h.state() == HostState::Active) else {
            h.show_window();
            return;
        };
        if h.blocked() {
            h.show_window(); // a question is open: answer it; the button works again after
            return;
        }
        self.game_alert = None;
        self.stop_for(h, &alert.title, alert.reason, 0.0, None);
    }

    /// The game toast's "Not a game" button: the exe name of a fresh game alert of this session (dropped), else
    /// None and the window opens. The caller puts it on the not-a-game list (game_watch::exclude_add).
    pub fn take_not_game(&mut self, h: &mut dyn WatchHost) -> Option<String> {
        match self.fresh_alert(h).filter(|a| !a.exe.is_empty()).map(|a| a.exe.clone()) {
            Some(exe) => {
                self.game_alert = None;
                Some(exe)
            }
            None => {
                h.show_window();
                None
            }
        }
    }

    // ------------------------------------------------------------------ back on when that app closes

    /// Keep what to watch for (the game's install / the app's processes) under the alert's title.
    pub fn remember_target(&mut self, h: &dyn WatchHost, title: &str, src: Option<&Src>, kind: &str) {
        let Some(src) = src else { return };
        if h.destroyed() {
            return;
        }
        let target = match (kind, src) {
            ("game", Src::Game(g)) => target_for_game(g, &h.game_dirs(), self.now_wall, &self.cwd),
            (_, Src::App(r)) => target_for_app(r, self.now_wall, &self.cwd),
            (_, Src::Game(g)) => target_for_game(g, &[], self.now_wall, &self.cwd),
        };
        self.resume_targets.retain(|(t, _)| t != title);
        self.resume_targets.push((title.to_string(), target));
        while self.resume_targets.len() > RESUME_TARGETS_MAX {
            self.resume_targets.remove(0);
        }
    }

    /// A stop made for `title` released the model: watch for it to close.
    pub fn arm_resume(&mut self, title: Option<&str>) {
        let Some(title) = title.filter(|t| !t.is_empty()) else { return };
        if self.resume_action == "none" {
            return;
        }
        let (Some(w), Some((_, t))) = (&self.watchers, self.resume_targets.iter().find(|(k, _)| k == title)) else {
            return;
        };
        w.resume_watch(t.clone());
    }

    pub fn cancel_resume(&mut self) {
        self.resume_alert = None;
        if let Some(w) = &self.watchers {
            w.resume_cancel();
        }
    }

    /// The game / app a stop was made for has closed: turn the engine back on, or offer it.
    pub fn on_resume_closed(&mut self, h: &mut dyn WatchHost, target: &ResumeTarget) {
        if h.destroyed() || self.resume_action == "none" || h.state() != HostState::Idle {
            return;
        }
        let title = if target.title.is_empty() { "The app".to_string() } else { target.title.clone() };
        let name = h.engine_name();
        let now = h.now();
        let repeat = self.resume_auto_at.iter().any(|(t, at)| *t == title && now - at < RESUME_AUTO_GAP_S);
        // automatic only when nothing else needs the user, the engine is set up, and this app did not already get
        // one automatic turn-on a moment ago (a game that keeps restarting must not load / unload in a loop)
        if self.resume_action == "on" && !h.blocked() && !h.reopen_waiting() && !repeat && h.engine_configured() {
            self.resume_auto_at.retain(|(t, _)| *t != title);
            self.resume_auto_at.push((title.clone(), now));
            while self.resume_auto_at.len() > RESUME_TARGETS_MAX {
                self.resume_auto_at.remove(0);
            }
            h.turn_on(true);
            if h.state() == HostState::Starting {
                let msg = format!("{} closed, so {name} is turning back on. No apps were closed for it.",
                                  short(&title, 40));
                h.toast(&format!("{name} is starting"), &msg, Vec::new());
                return;
            }
        }
        self.resume_alert = Some((h.now(), title.clone()));
        let buttons = self.buttons(h, &format!("Turn on {name}"), "resume-on");
        let tail = if buttons.is_empty() { " Open Agent Start to turn it on." } else { "" };
        h.toast(&format!("{} closed", short(&title, 40)), &format!("Turn {name} back on?{tail}"), buttons);
    }

    /// The "closed" toast's button: the normal Turn on, with its start dialog. An old notification only opens the
    /// window.
    pub fn resume_on_requested(&mut self, h: &mut dyn WatchHost) {
        let fresh = self.resume_alert.as_ref().is_some_and(|a| h.now() - a.0 < RESUME_ALERT_VALID_S);
        if !fresh || h.state() != HostState::Idle || h.blocked() {
            h.show_window();
            return;
        }
        self.resume_alert = None;
        h.show_window();
        h.turn_on(false);
    }

    // ------------------------------------------------------------------ settings

    fn from_label(action: &str, labels: &[(&'static str, String)], dflt: &'static str) -> &'static str {
        labels.iter().find(|(k, l)| *k == action || *l == action).map_or(dflt, |(k, _)| *k)
    }

    pub fn set_game_action(&mut self, h: &mut dyn WatchHost, action: &str) {
        let name = h.engine_name();
        let labels: Vec<_> = GAME_ACTIONS.iter().map(|a| (*a, action_label(a, &name))).collect();
        self.game_action = Self::from_label(action, &labels, "off");
        h.save_state("game_action", Value::from(self.game_action));
        self.game_pref = self.game_action != "none";
        self.arm_games(matches!(h.state(), HostState::Starting | HostState::Active));
    }

    pub fn set_memory_action(&mut self, h: &mut dyn WatchHost, action: &str) {
        let name = h.engine_name();
        let labels: Vec<_> = GAME_ACTIONS.iter().map(|a| (*a, action_label(a, &name))).collect();
        self.mem_action = Self::from_label(action, &labels, "ask");
        h.save_state("memory_action", Value::from(self.mem_action));
        self.arm_memory(h.state() == HostState::Active && h.loaded() == Some(true));
    }

    pub fn set_resume_action(&mut self, h: &mut dyn WatchHost, action: &str) {
        let name = h.engine_name();
        let labels: Vec<_> = RESUME_ACTIONS.iter().map(|a| (*a, resume_label(a, &name))).collect();
        self.resume_action = Self::from_label(action, &labels, "ask");
        h.save_state("resume_action", Value::from(self.resume_action));
        if self.resume_action == "none" {
            self.cancel_resume();
        }
    }
}

#[cfg(test)]
mod tests {
    //! tests/test_watch_controller.py, through a stand-in host and fake watchers.
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Host {
        state: HostState,
        loaded: Option<bool>,
        server_phase: bool,
        token: u64,
        blocked: bool,
        t: f64,
        buttons_ok: bool,
        #[allow(clippy::type_complexity)]
        toasts: Vec<(String, String, Vec<(String, String)>)>,
        stops: Vec<(String, String)>,
        cancels: u32,
        turn_ons: Vec<bool>,
        shown: u32,
        saved: Vec<(String, Value)>,
        reopen_waiting: bool,
        start_on_turn_on: bool,
    }

    impl Host {
        fn new() -> Self {
            Self { state: HostState::Active, loaded: Some(true), server_phase: false, token: 1, blocked: false,
                   t: 5000.0, buttons_ok: true, toasts: vec![], stops: vec![], cancels: 0, turn_ons: vec![],
                   shown: 0, saved: vec![], reopen_waiting: false, start_on_turn_on: true }
        }
        fn stops(&self) -> Vec<(&str, &str)> {
            self.stops.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
        }
    }

    impl WatchHost for Host {
        fn now(&self) -> f64 { self.t }
        fn toast(&mut self, t: &str, m: &str, b: Vec<(String, String)>) { self.toasts.push((t.into(), m.into(), b)) }
        fn toast_buttons(&self) -> bool { self.buttons_ok }
        fn save_state(&mut self, k: &str, v: Value) { self.saved.push((k.into(), v)) }
        fn game_dirs(&self) -> Vec<String> { vec!["steamapps".into()] }
        fn state(&self) -> HostState { self.state }
        fn loaded(&self) -> Option<bool> { self.loaded }
        fn start_phase_server(&self) -> bool { self.server_phase }
        fn start_token(&self) -> u64 { self.token }
        fn exit_pending(&self) -> bool { false }
        fn destroyed(&self) -> bool { false }
        fn blocked(&self) -> bool { self.blocked }
        fn engine_name(&self) -> String { "Strata".into() }
        fn engine_configured(&self) -> bool { true }
        fn engine_mb(&self) -> Option<f64> { Some(48000.0) }
        fn reopen_waiting(&self) -> bool { self.reopen_waiting }
        fn request_stop(&mut self, t: &str, r: &str) { self.stops.push((t.into(), r.into())) }
        fn cancel_start(&mut self) -> bool { self.cancels += 1; true }
        fn turn_on(&mut self, skip: bool) {
            self.turn_ons.push(skip);
            if self.start_on_turn_on { self.state = HostState::Starting }
        }
        fn show_window(&mut self) { self.shown += 1 }
    }

    #[derive(Default)]
    struct Rec {
        running: Option<bool>,
        asked: Vec<Src>,
        forgot: Vec<MemReport>,
        watched: Vec<String>,
        cancels: u32,
        arms: Vec<(&'static str, bool)>,
    }
    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Rec>>);
    impl WatcherPort for Fake {
        fn arm_games(&self, on: bool) { self.0.borrow_mut().arms.push(("games", on)) }
        fn arm_memory(&self, on: bool) { self.0.borrow_mut().arms.push(("memory", on)) }
        fn seen_running(&self, src: &Src) -> Option<bool> {
            self.0.borrow_mut().asked.push(src.clone());
            self.0.borrow().running
        }
        fn forget(&self, r: &MemReport) { self.0.borrow_mut().forgot.push(r.clone()) }
        fn resume_watch(&self, t: ResumeTarget) { self.0.borrow_mut().watched.push(t.title) }
        fn resume_cancel(&self) { self.0.borrow_mut().cancels += 1 }
    }

    fn make(game: &str, mem: &str) -> (WatchController, Host) {
        (WatchController::new(&json!({"game_action": game, "memory_action": mem})), Host::new())
    }

    fn with_fake(c: &mut WatchController, running: Option<bool>) -> Fake {
        let f = Fake::default();
        f.0.borrow_mut().running = running;
        c.watchers = Some(Box::new(f.clone()));
        f
    }

    fn game(title: &str, ram: f64, small: bool) -> Option<Src> {
        let exe = format!(r"C:\Steam\steamapps\common\{title}\{title}.exe");
        Some(Src::Game(GameStart { name: format!("{title}.exe"), title: title.into(), pid: 500, create_time: 1000.0,
                                   exe, ram_mb: ram, small }))
    }

    fn mem_report() -> Option<Src> {
        use crate::mem_watch::AppKey;
        Some(Src::App(MemReport {
            name: "blender.exe".into(), title: "Blender".into(), pid: 700, create_time: 900.0,
            exe: r"C:\B\blender.exe".into(), ram_mb: 6349.0, member_count: 2, avail_mb: 0.0, avail_eff_mb: 0.0,
            floor_mb: 0.0, baseline_avail_mb: 0.0, app_threshold_mb: 0.0, sustained_s: 0.0, reason: "pressure",
            members: [AppKey(700, 900.0), AppKey(701, 901.0)].into(), strata_mb: None, strata_peak_mb: None,
        }))
    }

    #[test]
    fn small_games() {
        let (mut c, mut h) = make("off", "ask");
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        assert!(h.stops() == [("Hades", "game")] && h.toasts.is_empty(), "off: a real game turns the engine off");
        let (mut c, mut h) = make("off", "ask");
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, true));
        assert!(h.stops.is_empty(), "a small exe never turns the engine off by itself");
        assert!(h.toasts.len() == 1 && h.toasts[0].0 == "Game started" && !h.toasts[0].2.is_empty(), "it asks");
        assert_eq!(c.game_alert.as_ref().map(|a| a.title.as_str()), Some("ModTool"));
        c.game_off_requested(&mut h);
        assert_eq!(h.stops(), [("ModTool", "game")], "the user's Turn off still stops for it");
        let (mut c, mut h) = make("off", "ask");
        (h.state, h.server_phase) = (HostState::Starting, true);
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, true));
        assert_eq!(h.cancels, 0, "a small exe during the load never cancels the start");
        let (mut c, mut h) = make("off", "ask");
        (h.state, h.server_phase) = (HostState::Starting, true);
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        assert_eq!((h.cancels, c.take_cancel_game().as_deref()), (1, Some("Hades")), "a real game cancels the load");
        let (mut c, mut h) = make("off", "ask");
        c.on_game_started(&mut h, "Hades", 1.0, None);
        assert_eq!(h.stops(), [("Hades", "game")], "no source: turns off");
        let (mut c, mut h) = make("ask", "ask");
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, true));
        assert!(h.toasts.len() == 1 && h.stops.is_empty());
        let (mut c, mut h) = make("none", "ask");
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, true));
        assert!(h.toasts.is_empty() && h.stops.is_empty(), "do nothing");
        // the ask toast's text, with and without buttons
        let (mut c, mut h) = make("ask", "ask");
        h.buttons_ok = false;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        assert_eq!(h.toasts[0].1, "Hades started while Strata is running (~47 GB). Open Agent Start to turn it off.");
        assert!(h.toasts[0].2.is_empty());
    }

    #[test]
    fn held_back_alerts() {
        // 1. a game during the load, closed before the model is ready: no stop
        let (mut c, mut h) = make("ask", "ask");
        with_fake(&mut c, Some(false));
        (h.state, h.server_phase) = (HostState::Starting, true);
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        assert_eq!(c.game_queued.as_ref().map(|q| (q.title.as_str(), q.ram_mb)), Some(("Hades", 3000.0)));
        h.t += 90.0;
        h.state = HostState::Active;
        c.deliver_queued(&mut h);
        assert!(h.toasts.is_empty() && h.stops.is_empty() && c.game_queued.is_none(), "closed meanwhile: dropped");
        let (mut c, mut h) = make("off", "ask");
        with_fake(&mut c, Some(false));
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        h.blocked = false;
        h.t += 5.0;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty(), "closed while a dialog was open: never turned off");
        // 2. still running after a long load: delivered whatever the age
        let (mut c, mut h) = make("off", "ask");
        let f = with_fake(&mut c, Some(true));
        h.state = HostState::Starting;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        h.t += 180.0;
        h.state = HostState::Active;
        c.deliver_queued(&mut h);
        assert_eq!(h.stops(), [("Hades", "game")]);
        assert!(matches!(f.0.borrow().asked.first(), Some(Src::Game(g)) if g.title == "Hades"));
        // 3. another start meanwhile: dropped
        let (mut c, mut h) = make("off", "ask");
        with_fake(&mut c, Some(true));
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        h.blocked = false;
        h.token += 1;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty(), "an alert from an earlier start is dropped");
        // 4. nothing to re-check: only within QUEUED_MAX_AGE_S
        let (mut c, mut h) = make("off", "ask");
        with_fake(&mut c, None);
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        h.blocked = false;
        h.t += QUEUED_MAX_AGE_S + 1.0;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty(), "cannot be re-checked and too old: dropped");
        let (mut c, mut h) = make("off", "ask");
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 1.0, None);
        h.blocked = false;
        h.t += 10.0;
        c.deliver_queued(&mut h);
        assert_eq!(h.stops(), [("Hades", "game")], "no source, fresh: delivered");
        let (mut c, mut h) = make("off", "ask");
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 1.0, None);
        h.blocked = false;
        h.t += QUEUED_MAX_AGE_S + 1.0;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty(), "no source, stale: dropped");
        // 5. memory alerts keep their RAM figure and source
        let (mut c, mut h) = make("off", "ask");
        with_fake(&mut c, Some(true));
        h.blocked = true;
        c.on_memory_app(&mut h, "Blender", 6349.0, "why", mem_report());
        assert_eq!(c.mem_queued.as_ref().map(|q| q.ram_mb), Some(6349.0));
        h.blocked = false;
        h.t += 5.0;
        c.deliver_queued(&mut h);
        assert!(h.toasts.len() == 1 && h.toasts[0].1.contains("6.2 GB") && !h.toasts[0].1.contains("0.0 GB"));
        let (mut c, mut h) = make("off", "off");
        h.blocked = true;
        c.stop_for(&mut h, "Blender", "memory", 6349.0, mem_report());
        assert!(c.mem_queued.as_ref().is_some_and(|q| q.ram_mb == 6349.0) && c.game_queued.is_none());
        // 6. memory: closed meanwhile, or too old although it still runs (then forgotten: reported fresh later)
        let (mut c, mut h) = make("off", "off");
        with_fake(&mut c, Some(false));
        h.blocked = true;
        c.on_memory_app(&mut h, "Blender", 6349.0, "why", mem_report());
        h.blocked = false;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty());
        let (mut c, mut h) = make("off", "off");
        let f = with_fake(&mut c, Some(true));
        h.blocked = true;
        c.on_memory_app(&mut h, "Blender", 6349.0, "why", mem_report());
        h.blocked = false;
        h.t += QUEUED_MAX_AGE_S + 1.0;
        c.deliver_queued(&mut h);
        assert!(h.stops.is_empty(), "a memory alert older than the limit is dropped");
        assert_eq!(f.0.borrow().forgot.len(), 1, "...and the memory check forgets it");
        let (mut c, mut h) = make("off", "off");
        with_fake(&mut c, Some(true));
        h.blocked = true;
        c.on_memory_app(&mut h, "Blender", 6349.0, "why", mem_report());
        h.blocked = false;
        h.t += 20.0;
        c.deliver_queued(&mut h);
        assert_eq!(h.stops(), [("Blender", "memory")], "fresh, still running: delivered");
        // a re-queued alert keeps its first queue time
        let (mut c, mut h) = make("off", "ask");
        with_fake(&mut c, None);
        h.blocked = true;
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        h.blocked = false;
        h.loaded = Some(true);
        h.t += 30.0;
        h.state = HostState::Active;
        c.game_queued.as_mut().unwrap().token = h.token;
        let at = c.game_queued.as_ref().unwrap().at;
        // the delivery finds the engine still loading: queued again with the old time
        h.loaded = None;
        h.state = HostState::Active;
        c.requeue_at = Some(at);
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        c.requeue_at = None;
        assert!(c.game_queued.is_none() || c.game_queued.as_ref().unwrap().at == at);
    }

    #[test]
    fn not_game_button() {
        let (mut c, mut h) = make("ask", "ask");
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, false));
        assert_eq!(h.toasts[0].2, vec![("Turn off Strata".to_string(), "agentstart://game-off".to_string()),
                                       ("Not a game".to_string(), "agentstart://not-game".to_string())]);
        assert_eq!(c.game_alert.as_ref().map(|a| (a.reason, a.exe.as_str())), Some(("game", "ModTool.exe")));
        assert_eq!(c.take_not_game(&mut h).as_deref(), Some("ModTool.exe"));
        assert!(c.game_alert.is_none() && h.shown == 0);
        assert!(c.take_not_game(&mut h).is_none() && h.shown == 1, "a second press: the window opens");
        c.on_game_started(&mut h, "ModTool", 120.0, game("ModTool", 120.0, false));
        h.token = 2;
        assert!(c.take_not_game(&mut h).is_none() && c.game_alert.is_some(), "another session's toast");
        h.token = 1;
        c.game_alert.as_mut().unwrap().at = h.t - GAME_ALERT_VALID_S - 1.0;
        assert!(c.take_not_game(&mut h).is_none(), "an old toast");
        let (mut c, mut h) = make("ask", "ask");
        c.on_game_started(&mut h, "Hades", 1.0, None);
        assert_eq!(h.toasts[0].2.len(), 1, "no exe known: no Not a game button");
        assert!(c.take_not_game(&mut h).is_none());
        let (mut c, mut h) = make("ask", "ask");
        c.on_memory_app(&mut h, "Chrome", 9000.0, "", None);
        assert!(h.toasts[0].2.iter().all(|b| !b.1.contains("not-game")) && c.take_not_game(&mut h).is_none());
        assert_eq!(h.toasts[0].1, "Chrome is using 8.8 GB while Strata is running.");
        // game-off: stale / other session / blocked only open the window
        let (mut c, mut h) = make("ask", "ask");
        c.on_game_started(&mut h, "Hades", 1.0, None);
        h.token = 2;
        c.game_off_requested(&mut h);
        assert!(h.stops.is_empty() && h.shown == 1);
        h.token = 1;
        h.blocked = true;
        c.game_off_requested(&mut h);
        assert!(h.stops.is_empty() && h.shown == 2 && c.game_alert.is_some());
        h.blocked = false;
        c.game_off_requested(&mut h);
        assert_eq!(h.stops(), [("Hades", "game")]);
    }

    #[test]
    fn resume_after_close() {
        let (mut c, mut h) = make("off", "off");
        let f = with_fake(&mut c, Some(true));
        c.resume_action = "on";
        c.on_game_started(&mut h, "Hades", 3000.0, game("Hades", 3000.0, false));
        c.arm_resume(Some("Hades"));
        assert_eq!(f.0.borrow().watched, ["Hades"]);
        c.arm_resume(Some("Unknown"));
        assert_eq!(f.0.borrow().watched.len(), 1, "no target remembered: nothing watched");
        let t = c.resume_targets[0].1.clone();
        assert_eq!(t.kind, "game");
        h.state = HostState::Idle;
        c.on_resume_closed(&mut h, &t);
        assert_eq!(h.turn_ons, [true], "on: the turn-on skips the sweep");
        assert_eq!(h.toasts.last().unwrap().0, "Strata is starting");
        h.state = HostState::Idle;
        c.on_resume_closed(&mut h, &t);
        assert_eq!(h.turn_ons.len(), 1, "a repeat soon after asks instead");
        assert_eq!(h.toasts.last().unwrap().0, "Hades closed");
        assert_eq!(h.toasts.last().unwrap().2[0].1, "agentstart://resume-on");
        c.resume_on_requested(&mut h);
        assert_eq!(h.turn_ons, [true, false], "the button: the normal Turn on");
        c.resume_on_requested(&mut h);
        assert_eq!(h.turn_ons.len(), 2, "once");
        // ask, a reopen offer waiting, or not idle
        let (mut c, mut h) = make("off", "off");
        c.resume_action = "on";
        h.state = HostState::Idle;
        h.reopen_waiting = true;
        c.on_resume_closed(&mut h, &t);
        assert!(h.turn_ons.is_empty() && h.toasts[0].0 == "Hades closed", "a Reopen offer waiting: asks");
        h.state = HostState::Active;
        c.on_resume_closed(&mut h, &t);
        assert_eq!(h.toasts.len(), 1, "not idle: nothing");
        // targets are bounded, newest kept
        for i in 0..12 {
            c.remember_target(&h, &format!("T{i}"), game("X", 1.0, false).as_ref(), "game");
        }
        assert_eq!(c.resume_targets.len(), RESUME_TARGETS_MAX);
        assert_eq!(c.resume_targets[0].0, "T4");
        // new_session cancels the watch and voids alerts
        let f = with_fake(&mut c, None);
        c.game_alert = Some(GameAlert { at: 0.0, token: 1, title: "x".into(), reason: "game", exe: String::new() });
        c.new_session();
        assert!(c.game_alert.is_none() && f.0.borrow().cancels == 1);
    }

    #[test]
    fn arming_and_settings() {
        let (mut c, mut h) = make("off", "ask");
        let f = with_fake(&mut c, None);
        h.loaded = None;
        c.arm(&h);
        assert_eq!(f.0.borrow().arms, [("games", true)], "memory waits for the model to be loaded");
        h.loaded = Some(true);
        c.arm(&h);
        assert_eq!(f.0.borrow().arms, [("games", true), ("memory", true)]);
        c.set_memory_action(&mut h, "Do nothing");
        assert_eq!((c.mem_action, f.0.borrow().arms.last().copied()), ("none", Some(("memory", false))));
        c.set_game_action(&mut h, "none");
        assert!(!c.game_pref && f.0.borrow().arms.last() == Some(&("games", false)));
        c.set_resume_action(&mut h, "Turn Strata back on");
        assert_eq!(c.resume_action, "on");
        c.set_resume_action(&mut h, "bogus");
        assert_eq!(c.resume_action, "ask");
        assert_eq!(h.saved.len(), 4);
        let legacy = WatchController::new(&json!({"game_alert": false}));
        assert_eq!((legacy.game_action, legacy.mem_action, legacy.resume_action), ("none", "ask", "ask"));
        assert_eq!(WatchController::new(&json!({})).game_action, "off");
        let (mut c, h) = make("off", "ask");
        c.arm(&h);
        assert!(!c.games_armed, "no watchers: nothing armed");
    }

    #[test]
    fn protocol_and_short() {
        let p = |s: &str| parse_protocol(&[s.to_string()]);
        assert_eq!(p("agentstart://game-off"), Some("game-off"));
        assert_eq!(p("agentstart://game-off/"), Some("game-off"));
        assert_eq!(p("agentstart://x/y/not-a-game-off"), Some("show"));
        assert_eq!(p("agentstart://show?next=game-off"), Some("show"));
        assert_eq!(p("agentstart://game-off?x=1"), Some("show"));
        assert_eq!(p("agentstart://not-game"), Some("not-game"));
        assert_eq!(p("AGENTSTART://Resume-On"), Some("resume-on"));
        assert_eq!(p("agentstart:resume-on"), Some("resume-on"));
        assert_eq!(parse_protocol(&["--expanded".into()]), None);
        assert_eq!(short("Cyberpunk2077.exe", 22), "Cyberpunk2077");
        assert_eq!(short("A very long application title here", 10), "A very lo…");
    }
}
