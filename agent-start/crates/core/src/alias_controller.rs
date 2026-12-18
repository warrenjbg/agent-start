//! `alias_controller.py`: decides WHEN Hermes' "llama" alias is brought in step with the model this app's engine
//! serves. hermes_alias stays the one place that says how hermes runs; this only says when, at most one run at a
//! time and one attempt per (model, address) per app run.

use crate::hermes_alias::{ALIAS, AliasResult};
use crate::text_util::short;

/// What the controller reads from the app (a snapshot, taken on the UI thread).
pub struct AliasView<'a> {
    /// the engine serves (Python state ACTIVE)
    pub active: bool,
    pub loaded: Option<bool>,
    /// the model name the server reports
    pub model_id: Option<&'a str>,
    /// config.json's "port" when it is an int (not a bool, not a float)
    pub port: Option<i64>,
    /// the engine keeps Hermes' alias (llama.cpp)
    pub supported: bool,
    pub destroyed: bool,
}

/// One update to run on a worker: `hermes_alias::sync_alias(model, url, Some(exe), ..)`.
#[derive(Debug, Clone, PartialEq)]
pub struct AliasJob {
    pub exe: String,
    pub model: String,
    pub url: String,
}

#[derive(Debug)]
pub struct AliasController {
    /// the Settings switch (state.json "hermes_alias"; off unless it says true)
    pub pref: bool,
    /// false for a stub-built app (tests): hermes is never run
    pub can_run: bool,
    /// (model, address) already handled in this app run
    pub done: Option<(String, String)>,
    /// a hermes run is in flight
    pub busy: bool,
    /// why the last update did not happen, for the switch's line in Settings (None: it did, or none ran yet)
    pub why_not: Option<String>,
    /// None = not looked for yet; Some(None) = not found
    exe: Option<Option<String>>,
}

impl AliasController {
    pub fn new(pref: bool, can_run: bool) -> Self {
        Self { pref, can_run, done: None, busy: false, why_not: None, exe: None }
    }

    /// hermes.exe, looked for once per app run (`find` does file checks only; nothing is started).
    pub fn hermes_path(&mut self, find: &dyn Fn() -> Option<String>) -> Option<String> {
        self.exe.get_or_insert_with(find).clone()
    }

    /// (the model the server reports, its loopback address) while this app's engine serves a loaded model; None at
    /// any other time - the alias is never pointed at a server that is not up.
    pub fn target(v: &AliasView) -> Option<(String, String)> {
        if !v.active || v.loaded != Some(true) {
            return None;
        }
        let model = v.model_id.filter(|m| !m.is_empty())?;
        let port = v.port.filter(|p| (1..=65535).contains(p))?;
        Some((model.to_string(), format!("http://127.0.0.1:{port}/v1")))
    }

    /// Every status poll while serving: the one update to start now, if the served model or address is one this app
    /// run has not handled yet. One attempt per (model, address): a failure is not retried until it changes.
    pub fn check(&mut self, v: &AliasView, find: &dyn Fn() -> Option<String>) -> Option<AliasJob> {
        if !(self.pref && self.can_run && v.supported) || self.busy || v.destroyed {
            return None;
        }
        let target = Self::target(v)?;
        if self.done.as_ref() == Some(&target) {
            return None;
        }
        self.done = Some(target.clone());
        let exe = self.hermes_path(find)?; // not found: nothing updated
        self.busy = true;
        Some(AliasJob { exe, model: target.0, url: target.1 })
    }

    /// The worker's result: the note to show (None = nothing to say). The caller then calls check again (the model
    /// may have changed while hermes ran).
    pub fn result(&mut self, model: &str, res: &AliasResult, destroyed: bool) -> Option<String> {
        self.busy = false;
        if destroyed {
            return None;
        }
        if res.changed {
            return Some(format!("Hermes alias {ALIAS} updated\n{}", short(model, 40)));
        }
        (!res.ok).then(|| alias_note(&res.note))
    }

    /// The Settings switch: on brings the alias in step at the next check (handled pairs are forgotten).
    pub fn set_pref(&mut self, on: bool) {
        self.pref = on;
        self.done = None;
        self.why_not = None;
    }
}

/// Why an update did not happen, as alias_note says it on its second line (None: it did).
pub fn why_not(res: &AliasResult) -> Option<String> {
    (!res.ok).then(|| alias_note(&res.note)).and_then(|n| n.split_once('\n').map(|(_, why)| why.to_string()))
}

/// The module's sentence as a result note: what happened, and why on a second line. The window wraps it, so the reason
/// is only cut when it is as long as a program's whole error text (the Python app's one line had room for 40).
pub fn alias_note(note: &str) -> String {
    let (head, why) = note.split_once(": ").unwrap_or((note, ""));
    let why = why.split("; check it with").next().unwrap_or("").trim();
    let head = if head.trim().is_empty() { "Hermes alias not updated" } else { head.trim() };
    if why.is_empty() { head.to_string() } else { format!("{head}\n{}", short(why, 160)) }
}

/// The Settings row's label (the row has room for ~40 characters).
pub fn row_label(found: bool) -> String {
    if found {
        "Keep Hermes' \u{201c}llama\u{201d} alias in step".into()
    } else {
        "Hermes \u{201c}llama\u{201d} alias (Hermes not found)".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(model: Option<&str>) -> AliasView<'_> {
        AliasView { active: true, loaded: Some(true), model_id: model, port: Some(9931), supported: true,
                    destroyed: false }
    }

    #[test]
    fn one_attempt_per_target() {
        let found = || Some(r"C:\H\hermes.exe".to_string());
        let mut c = AliasController::new(true, true);
        let job = c.check(&view(Some("m1")), &found).unwrap();
        let url = "http://127.0.0.1:9931/v1".to_string();
        let want = AliasJob { exe: r"C:\H\hermes.exe".into(), model: "m1".into(), url };
        assert_eq!(job, want);
        assert!(c.check(&view(Some("m2")), &found).is_none(), "one run at a time");
        let note = "Hermes alias not updated: hermes exited with code 1 (a very long reason that goes on)";
        let fail = AliasResult { ok: false, changed: false, note: note.into() };
        assert_eq!(c.result("m1", &fail, false).as_deref(),
                   Some("Hermes alias not updated\nhermes exited with code 1 (a very long reason that goes on)"));
        assert!(c.check(&view(Some("m1")), &found).is_none(), "a failure is not retried for the same target");
        assert!(c.check(&view(Some("m2")), &found).is_some(), "a new model is");
        let done = AliasResult { ok: true, changed: true, note: "x".into() };
        assert_eq!(c.result("m2", &done, false).as_deref(), Some("Hermes alias llama updated\nm2"));
        assert_eq!(c.result("m2", &AliasResult { ok: true, changed: false, note: String::new() }, false), None);
        c.set_pref(true);
        assert!(c.check(&view(Some("m2")), &found).is_some(), "the switch turned on again: tried again");
    }

    #[test]
    fn never_without_a_served_model_or_the_switch() {
        let found = || Some(r"C:\H\hermes.exe".to_string());
        let calls = std::cell::Cell::new(0);
        let counting = || {
            calls.set(calls.get() + 1);
            None
        };
        for (v, pref, can_run) in [
            (view(Some("m")), false, true),
            (view(Some("m")), true, false),
            (AliasView { supported: false, ..view(Some("m")) }, true, true),
            (AliasView { active: false, ..view(Some("m")) }, true, true),
            (AliasView { loaded: None, ..view(Some("m")) }, true, true),
            (view(None), true, true),
            (view(Some("")), true, true),
            (AliasView { port: Some(0), ..view(Some("m")) }, true, true),
            (AliasView { port: None, ..view(Some("m")) }, true, true),
            (AliasView { destroyed: true, ..view(Some("m")) }, true, true),
        ] {
            let mut c = AliasController::new(pref, can_run);
            assert!(c.check(&v, &found).is_none() && !c.busy);
        }
        let mut c = AliasController::new(true, true);
        assert!(c.check(&view(Some("m")), &counting).is_none() && !c.busy, "hermes not found: nothing runs");
        assert!(c.check(&view(Some("n")), &counting).is_none());
        assert_eq!(calls.get(), 1, "looked for once per app run");
        let note = alias_note("Hermes alias llama may be wrong: x; check it with: y");
        assert_eq!(note, "Hermes alias llama may be wrong\nx");
        let why = "Hermes uses the openai-codex provider, not this PC's server";
        assert_eq!(alias_note(&format!("Hermes' default model not changed: {why}")),
                   format!("Hermes' default model not changed\n{why}"), "said whole");
        assert!(alias_note(&format!("a: {}", "x".repeat(900))).chars().count() < 170, "an endless error is cut");
        assert_eq!(alias_note(""), "Hermes alias not updated");
        let res = |ok| AliasResult { ok, changed: false, note: format!("Hermes' default model not changed: {why}") };
        assert_eq!((why_not(&res(false)).as_deref(), why_not(&res(true))), (Some(why), None));
        assert_eq!(row_label(false), "Hermes \u{201c}llama\u{201d} alias (Hermes not found)");
    }
}
