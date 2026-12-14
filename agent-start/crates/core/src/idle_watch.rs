//! Port of `idle_watch.py`: idle auto-off - has the engine gone long enough without a request?
//!
//! Pure: no clock, no I/O. The app feeds one observation per metrics poll and turns the engine off itself.
//! Rules, all on the side of keeping the engine running: idle time only grows between two consecutive polls that
//! both know the model is idle, at most MAX_GAP_S apart; a poll that does not know starts over from zero, and so
//! does a running or queued request or a finished request not seen before; the first poll after a reset counts as
//! activity.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub const CHOICES_MIN: [i64; 5] = [0, 15, 30, 60, 120];
pub const STATE_KEY: &str = "idle_off_min";
pub const MAX_GAP_S: f64 = 5.0;
pub const SEEN_MAX: usize = 2048;
pub const NEVER: &str = "Keep running";

/// 15 -> "15 minutes", 60 -> "1 hour", 120 -> "2 hours".
pub fn span(minutes: i64) -> String {
    if minutes >= 60 && minutes % 60 == 0 {
        let h = minutes / 60;
        return format!("{h} hour{}", if h == 1 { "" } else { "s" });
    }
    format!("{minutes} minutes")
}

/// The Settings entry: "Keep running", "Off after 15 min", "Off after 1 hour".
pub fn label(minutes: i64) -> String {
    if minutes <= 0 {
        return NEVER.into();
    }
    format!("Off after {}", if minutes >= 60 { span(minutes) } else { format!("{minutes} min") })
}

pub fn labels() -> Vec<String> {
    CHOICES_MIN.iter().map(|&m| label(m)).collect()
}

/// Minutes from a saved number or a Settings entry; anything not one of CHOICES_MIN -> 0 (never).
pub fn parse(value: &Value) -> i64 {
    match value {
        Value::Number(n) => match n.as_i64() {
            Some(i) if CHOICES_MIN.contains(&i) => i,
            _ => 0,
        },
        Value::String(s) => CHOICES_MIN.iter().copied().find(|&m| *s == label(m)).unwrap_or(0),
        _ => 0,
    }
}

/// Idle seconds of the current serving run.
#[derive(Debug, Default, Clone)]
pub struct IdleWatch {
    idle_s: f64,
    last: Option<f64>,
    seen: HashMap<String, u64>,
    order: BTreeMap<u64, String>,
    tick: u64,
    primed: bool,
}

impl IdleWatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn idle_s(&self) -> f64 {
        self.idle_s
    }

    fn fresh<'a>(&mut self, request_ids: impl IntoIterator<Item = &'a str>) -> bool {
        let mut fresh = false;
        for rid in request_ids {
            self.tick += 1;
            if let Some(old) = self.seen.insert(rid.to_string(), self.tick) {
                self.order.remove(&old);
            } else {
                fresh = true;
            }
            self.order.insert(self.tick, rid.to_string());
        }
        while self.seen.len() > SEEN_MAX {
            let (_, oldest) = self.order.pop_first().expect("order mirrors seen");
            self.seen.remove(&oldest);
        }
        fresh
    }

    /// One poll. `now` None stands for a missing or non-finite time; `minutes` as `parse` returns it. True when the
    /// model has now been idle for `minutes` (never for 0).
    pub fn observe<'a>(
        &mut self,
        now: Option<f64>,
        minutes: i64,
        known: bool,
        busy: bool,
        request_ids: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        let fresh = self.fresh(request_ids);
        let t = match now {
            Some(t) if t.is_finite() && known => t,
            _ => {
                self.idle_s = 0.0;
                self.last = None;
                return false;
            }
        };
        if busy || fresh || !self.primed {
            self.primed = true;
            self.idle_s = 0.0;
            self.last = Some(t);
            return false;
        }
        if let Some(last) = self.last {
            let dt = t - last;
            if 0.0 < dt && dt <= MAX_GAP_S {
                self.idle_s += dt;
            }
        }
        self.last = Some(t);
        let m = if CHOICES_MIN.contains(&minutes) { minutes } else { 0 };
        m > 0 && self.idle_s >= m as f64 * 60.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obs(w: &mut IdleWatch, now: f64, minutes: i64, known: bool, busy: bool, ids: &[&str]) -> bool {
        w.observe(Some(now), minutes, known, busy, ids.iter().copied())
    }

    #[test]
    fn labels_and_parse() {
        assert_eq!(labels(), ["Keep running", "Off after 15 min", "Off after 30 min", "Off after 1 hour",
                              "Off after 2 hours"]);
        assert_eq!(span(15), "15 minutes");
        assert_eq!(parse(&json!(30)), 30);
        assert_eq!(parse(&json!("Off after 1 hour")), 60);
        for bad in [json!(true), json!(7), json!(15.0), json!("15"), json!(null), json!([15])] {
            assert_eq!(parse(&bad), 0, "{bad}");
        }
    }

    #[test]
    fn idle_grows_only_between_known_polls() {
        let mut w = IdleWatch::new();
        assert!(!obs(&mut w, 0.0, 15, true, false, &[])); // first poll = activity
        let mut t = 0.0;
        let mut fired = false;
        while t < 15.0 * 60.0 + 10.0 {
            t += 2.0;
            fired = obs(&mut w, t, 15, true, false, &[]);
            if fired {
                break;
            }
        }
        assert!(fired && (w.idle_s() - 900.0).abs() < 1e-9);
        w.reset();
        obs(&mut w, 0.0, 15, true, false, &[]);
        obs(&mut w, 3.0, 15, true, false, &[]);
        obs(&mut w, 60.0, 15, true, false, &[]); // a gap adds nothing
        assert_eq!(w.idle_s(), 3.0);
        obs(&mut w, 61.0, 15, true, false, &["a"]); // a new finished request resets
        assert_eq!(w.idle_s(), 0.0);
        obs(&mut w, 62.0, 15, true, false, &["a"]);
        assert_eq!(w.idle_s(), 1.0);
        w.observe(None, 15, true, false, []);
        assert_eq!(w.idle_s(), 0.0);
        obs(&mut w, 63.0, 15, false, false, &[]);
        assert!(!obs(&mut w, 64.0, 0, true, false, &[]));
    }

    #[test]
    fn seen_is_bounded() {
        let mut w = IdleWatch::new();
        let ids: Vec<String> = (0..SEEN_MAX + 10).map(|i| i.to_string()).collect();
        w.observe(Some(0.0), 15, true, false, ids.iter().map(String::as_str));
        assert_eq!(w.seen.len(), SEEN_MAX);
        assert!(w.observe(Some(1.0), 15, true, false, ["0"]) == false && w.idle_s() == 0.0); // "0" was dropped
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;

    #[test]
    fn parity_with_python() {
        let g = load("idle_watch");
        for c in g["parse"].as_array().unwrap() {
            assert_eq!(parse(&c[0]), c[1].as_i64().unwrap(), "parse {}", c[0]);
        }
        for seq in g["runs"].as_array().unwrap() {
            let mut w = IdleWatch::new();
            for s in seq.as_array().unwrap() {
                if s["reset"].as_bool() == Some(true) {
                    w.reset();
                    continue;
                }
                let ids: Vec<&str> = s["ids"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
                let got = w.observe(s["now"].as_f64(), parse(&s["minutes"]), s["known"].as_bool().unwrap(),
                                    s["busy"].as_bool().unwrap(), ids);
                assert_eq!((got, w.idle_s()), (s["out"].as_bool().unwrap(), s["idle"].as_f64().unwrap()), "{s}");
            }
        }
    }
}
