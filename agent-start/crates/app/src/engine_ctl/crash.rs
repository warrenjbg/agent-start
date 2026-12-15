//! Crash recovery: the engine this app started exited while serving and nobody stopped it (the supervisor's own
//! child has an exit code). The window shows "<engine> stopped unexpectedly" with the run log's telling lines and
//! a Restart button; a toast offers the same. Restart is a normal start (the scan, the apps to close, the launch):
//! never a loop. At most one automatic restart per crash, only when the user turned it on in Settings, and never
//! for a run that was itself that automatic restart, nor when a stop or switch was already wanted, the exit came
//! right after a stop was asked for, or the process ended cleanly (code 0). Only the process this app started for
//! the serving run counts (an adopted engine, or one a stop of ours ended, never does). The apps closed for the
//! engine are not reopened by the crash (their Reopen offer stays); a restart adds to them, as a model switch does
//! (cancelling that restart's app list brings them back, as there).

use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use agent_start_core::crash_note;
use agent_start_core::toasts::ToastAction;
use agent_start_system::toasts::OnAction;

use super::{EngineCtl, Ui};

/// The run log's last bytes read for the telling lines.
const TAIL: u64 = 16 * 1024;
/// Telling lines shown under the state.
pub const LINES: usize = 3;
/// An exit this soon after a stop was asked for is the stop's business, never restarted automatically.
const STOP_GRACE_S: f64 = 30.0;

/// What the window shows after a crash.
#[derive(Debug, Clone, PartialEq)]
pub struct Crash {
    pub title: String,
    pub code: i64,
    pub lines: Vec<String>,
    /// the run's own log (Open log)
    pub log: Option<String>,
    /// an automatic restart follows (Settings' "Restart automatically once")
    pub auto: bool,
}

fn read_tail(path: &str) -> String {
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let Ok(size) = f.seek(SeekFrom::End(0)) else { return String::new() };
    let _ = f.seek(SeekFrom::Start(size.saturating_sub(TAIL)));
    let mut raw = Vec::new();
    let _ = f.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).into_owned()
}

impl EngineCtl {
    /// The status worker found the engine gone while serving and the supervisor's own child has this exit code.
    pub(super) fn engine_crashed(&mut self, code: i64, log: Option<String>) {
        let lines = log.as_deref().map(|p| crash_note::relevant_lines(&read_tail(p), LINES)).unwrap_or_default();
        // one automatic restart per crash: never for the run an automatic restart began, never while an update
        // installs or the app is exiting, never against a stop, switch or exit already wanted (a game's, the
        // user's), never for an exit just after a stop was asked for or a clean exit
        let wanted_off = self.stop_pending.is_some()
            || self.busy_ask.is_some()
            || self.game_stop.is_some()
            || self.pending_switch.is_some()
            || self.pending_engine.is_some()
            || self.exit_ask
            || self.stop_asked_at.is_some_and(|t| t.elapsed().as_secs_f64() < STOP_GRACE_S);
        let auto = self.crash_restart_once
            && !self.auto_restart_run
            && !wanted_off
            && code != 0
            && !self.update_installing.get()
            && !self.exit_pending
            && self.mgr.is_some();
        let title = crash_note::title(&self.name);
        let first = lines.last().cloned().unwrap_or_else(|| crash_note::code_text(code));
        let (msg, buttons) = if auto {
            (format!("{first}\nRestarting it once (Settings)"), Vec::new())
        } else {
            (first, vec![("Restart".to_string(), ToastAction::Restart)])
        };
        let tx = self.toast_tx.clone();
        let on_action: OnAction = Arc::new(move |a| {
            let _ = tx.send(a); // the app has exited: nothing receives it
        });
        self.pc.toast(&title, &msg, &buttons, on_action);
        self.crashed = Some(Crash { title, code, lines, log, auto });
        self.reply.reset();
        self.auto_restart_due = auto;
    }

    /// Restart (the window's button, the toast's, or the one automatic try): a normal start while off after a
    /// crash. The apps still closed for the crashed run stay listed for the Reopen offer.
    pub fn restart_after_crash(&mut self, auto: bool) {
        self.auto_restart_due = false;
        if self.crashed.is_none() || self.ui != Ui::Idle || self.update_installing.get() || self.exit_pending {
            return;
        }
        if self.mgr.is_none() {
            return;
        }
        let kept = std::mem::take(&mut self.records);
        self.begin_turn_on(); // clears the crash and the auto mark, and the records (put back below)
        self.records = kept;
        self.keep_records = true;
        self.auto_restart_run = auto;
        if auto {
            self.note = Some(format!("Restarting {} after an unexpected stop", self.name));
        }
    }

    /// The window's "Open log" under a crash or a failed start: the run's own log.
    pub fn problem_log(&self) -> Option<String> {
        if self.ui != Ui::Idle {
            return None;
        }
        match &self.crashed {
            Some(c) => c.log.clone(),
            None => self.failed.as_ref().and_then(|f| f.1.clone()),
        }
    }
}
