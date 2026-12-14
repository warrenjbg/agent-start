//! The pure `decide()` half of `resume_watch.py`: has the game/app Strata was turned off for been gone long enough
//! to offer turning Strata back on? (`is_running` reuses game_watch/detector rules and is ported with them.)

use crate::pyutil::cfg_num;
use serde_json::Value;

pub const MAX_GAP_S: f64 = 15.0;
pub const CONFIRM_S: f64 = 10.0;
pub const EXPIRE_S: f64 = 6.0 * 3600.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResumeConfig {
    pub confirm_s: f64,
    pub expire_s: f64,
}

impl Default for ResumeConfig {
    fn default() -> Self {
        Self { confirm_s: CONFIRM_S, expire_s: EXPIRE_S }
    }
}

impl ResumeConfig {
    pub fn from_config(cfg: &Value) -> Self {
        Self {
            confirm_s: cfg_num(cfg, "resume_confirm_s", CONFIRM_S, 3.0, 600.0),
            expire_s: cfg_num(cfg, "resume_expire_s", EXPIRE_S, 60.0, 7.0 * 24.0 * 3600.0),
        }
    }
}

/// Per-watch state; times are on the watcher's clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResumeState {
    pub start: f64,
    pub seen_running: bool,
    pub missing_since: Option<f64>,
    pub last_obs: Option<f64>,
    pub closed_for: f64,
    pub done: bool,
}

impl ResumeState {
    pub fn new(start: f64) -> Self {
        Self { start, seen_running: false, missing_since: None, last_obs: None, closed_for: 0.0, done: false }
    }
}

/// One observation: (closed, new state). `closed` is true exactly once: the target was not running in consecutive
/// observations (at most max_gap_s apart) spanning confirm_s. After expire_s since start the watch ends silently.
pub fn decide(state: &ResumeState, running: bool, now: f64, confirm_s: f64, max_gap_s: f64, expire_s: f64) -> (bool, ResumeState) {
    if state.done {
        return (false, *state);
    }
    if now - state.start >= expire_s {
        return (false, ResumeState { done: true, ..*state });
    }
    if running {
        return (false, ResumeState { seen_running: true, missing_since: None, last_obs: Some(now), ..*state });
    }
    let since = match (state.missing_since, state.last_obs) {
        (Some(s), Some(l)) if !(now - l > max_gap_s || now < l) => s,
        _ => now,
    };
    let held = now - since;
    if held + 1e-6 >= confirm_s {
        let st = ResumeState { missing_since: Some(since), last_obs: Some(now), closed_for: held, done: true, ..*state };
        return (true, st);
    }
    (false, ResumeState { missing_since: Some(since), last_obs: Some(now), ..*state })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &ResumeState, running: bool, now: f64) -> (bool, ResumeState) {
        decide(s, running, now, CONFIRM_S, MAX_GAP_S, EXPIRE_S)
    }

    #[test]
    fn confirm_window_gaps_and_expiry() {
        let s = ResumeState::new(0.0);
        let (_, s) = d(&s, true, 1.0);
        assert!(s.seen_running);
        let (c, s) = d(&s, false, 5.0);
        assert!(!c);
        let (c, s2) = d(&s, false, 14.0);
        assert!(!c && s2.missing_since == Some(5.0));
        let (c, s3) = d(&s2, false, 15.0);
        assert!(c && s3.done && s3.closed_for == 10.0);
        assert_eq!(d(&s3, false, 30.0), (false, s3)); // once only
        let (_, g) = d(&s, false, 40.0); // a gap restarts the window
        assert_eq!(g.missing_since, Some(40.0));
        let (_, back) = d(&s, false, 2.0); // the clock went back
        assert_eq!(back.missing_since, Some(2.0));
        let (c, e) = d(&ResumeState::new(0.0), false, EXPIRE_S);
        assert!(!c && e.done);
        let cfg = ResumeConfig::from_config(&serde_json::json!({"resume_confirm_s": 1, "resume_expire_s": "x"}));
        assert_eq!(cfg, ResumeConfig { confirm_s: 3.0, expire_s: EXPIRE_S });
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::json;

    #[test]
    fn parity_with_python() {
        let g = load("resume_watch");
        for c in g["config"].as_array().unwrap() {
            let r = ResumeConfig::from_config(&c[0]);
            assert_eq!(json!([r.confirm_s, r.expire_s]), c[1], "config {}", c[0]);
        }
        for run in g["runs"].as_array().unwrap() {
            let (confirm, gap, expire) =
                (run["confirm"].as_f64().unwrap(), run["gap"].as_f64().unwrap(), run["expire"].as_f64().unwrap());
            let mut s = ResumeState::new(run["start"].as_f64().unwrap());
            for o in run["steps"].as_array().unwrap() {
                let (c, n) = decide(&s, o["running"].as_bool().unwrap(), o["now"].as_f64().unwrap(), confirm, gap, expire);
                let got = json!([c, n.seen_running, n.missing_since, n.last_obs, n.closed_for, n.done]);
                assert_eq!(got, o["out"], "{o}");
                s = n;
            }
        }
    }
}
