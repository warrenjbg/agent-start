//! Port of `fit_watch.py`: the live "running partly on the CPU" verdict (pure; the caller measures).
//!
//! The symptom: video memory nearly full AND the engine using a large share of the CPU while generating. The
//! verdict turns slow after `sustain_s` seconds of generating time with both symptoms, counted over intervals
//! between two consecutive observations that both saw them; it clears after `clear_s` seconds without them.
//! Idle / prompt-reading / unknown observations neither count nor reset; a gap over MAX_GAP_S or the clock going
//! back restarts both windows.

use crate::pyutil::cfg_num;
use serde_json::Value;

pub const MAX_GAP_S: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitConfig {
    pub vram_pct: f64,
    pub cpu_pct: f64,
    pub sustain_s: f64,
    pub clear_s: f64,
}

impl Default for FitConfig {
    fn default() -> Self {
        Self { vram_pct: 90.0, cpu_pct: 25.0, sustain_s: 8.0, clear_s: 20.0 }
    }
}

impl FitConfig {
    /// Never fails: a missing or bad key falls back to its default; numbers are clamped.
    pub fn from_config(cfg: &Value) -> Self {
        Self {
            vram_pct: cfg_num(cfg, "fit_watch_vram_pct", 90.0, 50.0, 100.0),
            cpu_pct: cfg_num(cfg, "fit_watch_cpu_pct", 25.0, 5.0, 100.0),
            sustain_s: cfg_num(cfg, "fit_watch_sustain_s", 8.0, 2.0, 600.0),
            clear_s: cfg_num(cfg, "fit_watch_clear_s", 20.0, 2.0, 3600.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sym,
    Clean,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Sym => "sym",
            Kind::Clean => "clean",
            Kind::Other => "other",
        }
    }
}

/// The verdict plus the running windows; `FitState::default()` = not slow, nothing counted.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FitState {
    pub slow: bool,
    pub slow_s: f64,
    pub clear_s: f64,
    pub last_t: Option<f64>,
    pub last_kind: Option<Kind>,
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|f| f.is_finite())
}

/// Both symptoms (Some(true)), not both (Some(false)), or unknown (None: a missing or unusable figure).
pub fn symptoms(cfg: &FitConfig, vram_used_mb: Option<f64>, vram_total_mb: Option<f64>, cpu: Option<f64>) -> Option<bool> {
    let (used, total, cpu) = (finite(vram_used_mb)?, finite(vram_total_mb)?, finite(cpu)?);
    if total <= 0.0 || used < 0.0 || cpu < 0.0 {
        return None;
    }
    Some(used * 100.0 / total >= cfg.vram_pct && cpu >= cfg.cpu_pct)
}

/// One observation: (verdict changed, new state). A non-finite `now` leaves the state as it is.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    state: &FitState,
    now: Option<f64>,
    generating: bool,
    vram_used_mb: Option<f64>,
    vram_total_mb: Option<f64>,
    cpu_share_pct: Option<f64>,
    cfg: &FitConfig,
    max_gap_s: f64,
) -> (bool, FitState) {
    let Some(t) = finite(now) else { return (false, *state) };
    let kind = if generating {
        match symptoms(cfg, vram_used_mb, vram_total_mb, cpu_share_pct) {
            None => Kind::Other,
            Some(true) => Kind::Sym,
            Some(false) => Kind::Clean,
        }
    } else {
        Kind::Other
    };
    let (mut slow, mut slow_s, mut clear_s) = (state.slow, state.slow_s, state.clear_s);
    let interval_ok = match state.last_t {
        Some(last) if t < last || t - last > max_gap_s => {
            slow_s = 0.0;
            clear_s = 0.0;
            false
        }
        Some(_) => true,
        None => false,
    };
    let dt = match state.last_t {
        Some(last) if interval_ok => t - last,
        _ => 0.0,
    };
    match kind {
        Kind::Sym => {
            clear_s = 0.0;
            if !slow {
                if interval_ok && state.last_kind == Some(Kind::Sym) {
                    slow_s += dt;
                }
                if slow_s + 1e-6 >= cfg.sustain_s {
                    slow = true;
                    slow_s = 0.0;
                }
            }
        }
        Kind::Clean => {
            slow_s = 0.0;
            if slow {
                if interval_ok && state.last_kind == Some(Kind::Clean) {
                    clear_s += dt;
                }
                if clear_s + 1e-6 >= cfg.clear_s {
                    slow = false;
                    clear_s = 0.0;
                }
            }
        }
        Kind::Other => {}
    }
    let new = FitState { slow, slow_s, clear_s, last_t: Some(t), last_kind: Some(kind) };
    (new.slow != state.slow, new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn step(s: &FitState, t: f64, generating: bool, used: f64, cpu: f64) -> (bool, FitState) {
        decide(s, Some(t), generating, Some(used), Some(16000.0), Some(cpu), &FitConfig::default(), MAX_GAP_S)
    }

    #[test]
    fn turns_slow_after_sustain_and_clears() {
        let mut s = FitState::default();
        let mut changed_at = None;
        for i in 0..12 {
            let (ch, n) = step(&s, i as f64, true, 15800.0, 40.0);
            s = n;
            if ch {
                changed_at = Some(i);
            }
        }
        assert_eq!(changed_at, Some(8)); // 8 s of intervals between symptomatic observations (t=0..8)
        assert!(s.slow);
        // idle observations neither count nor reset
        let (_, n) = step(&s, 12.0, false, 0.0, 0.0);
        assert!(n.slow);
        s = n;
        for i in 13..40 {
            s = step(&s, i as f64, true, 10000.0, 5.0).1;
        }
        assert!(!s.slow);
    }

    #[test]
    fn gaps_unknowns_and_config() {
        let s = FitState::default();
        let (_, s) = step(&s, 0.0, true, 15800.0, 40.0);
        let (_, s) = step(&s, 4.0, true, 15800.0, 40.0);
        assert_eq!(s.slow_s, 4.0);
        let (_, s) = step(&s, 20.0, true, 15800.0, 40.0); // gap: restart
        assert_eq!(s.slow_s, 0.0);
        let (ch, same) = decide(&s, Some(f64::NAN), true, None, None, None, &FitConfig::default(), MAX_GAP_S);
        assert!(!ch && same == s);
        assert_eq!(symptoms(&FitConfig::default(), Some(1.0), Some(0.0), Some(1.0)), None);
        let c = FitConfig::from_config(&json!({"fit_watch_vram_pct": 10, "fit_watch_cpu_pct": true,
                                               "fit_watch_sustain_s": "9", "fit_watch_clear_s": 1e9}));
        assert_eq!(c, FitConfig { vram_pct: 50.0, cpu_pct: 25.0, sustain_s: 8.0, clear_s: 3600.0 });
        assert_eq!(FitConfig::from_config(&json!(null)), FitConfig::default());
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::json;

    pub fn state_json(s: &FitState) -> Value {
        json!([s.slow, s.slow_s, s.clear_s, s.last_t, s.last_kind.map(Kind::as_str)])
    }

    #[test]
    fn parity_with_python() {
        let g = load("fit_watch");
        for c in g["config"].as_array().unwrap() {
            let f = FitConfig::from_config(&c[0]);
            assert_eq!(json!([f.vram_pct, f.cpu_pct, f.sustain_s, f.clear_s]), c[1], "config {}", c[0]);
        }
        for run in g["runs"].as_array().unwrap() {
            let cfg = FitConfig::from_config(&run["cfg"]);
            let mut s = FitState::default();
            for o in run["steps"].as_array().unwrap() {
                let (ch, n) = decide(&s, o["now"].as_f64(), o["gen"].as_bool().unwrap(), o["used"].as_f64(),
                                     o["total"].as_f64(), o["cpu"].as_f64(), &cfg, run["gap"].as_f64().unwrap());
                assert_eq!(json!([ch, state_json(&n)]), o["out"], "{o}");
                s = n;
            }
        }
    }
}
