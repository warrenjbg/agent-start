//! The live GPU-fit check's measurements (metrics_worker._FitProbe): the engine's CPU share while it generates and
//! the video memory, fed to core::fit_watch::decide once per metrics poll. The verdict ("running partly on the
//! CPU") turns on after fit_watch's sustain time of generating with both symptoms and off after its clear time
//! without them. Read-only: the CPU share comes from the engine processes' CPU times (GetProcessTimes); nothing is
//! started, ended or contacted here.

use agent_start_core::fit_watch::{self, FitConfig, FitState};

/// The detail line while the verdict holds (engines.base.gpu_fit_serving).
/// engines.base gpu_fit_loading: the pre-check's verdict while the model loads.
pub const GPU_FIT_LOADING: &str = "Won't fully fit on the GPU · will run partly on the CPU (slower)";
pub const GPU_FIT_SERVING: &str = "Running partly on the CPU (slower) · a smaller context or model would fit the GPU";
/// a VRAM reading older than this is not used
pub const VRAM_FRESH_S: f64 = 10.0;

#[derive(Default)]
pub struct FitProbe {
    epoch: Option<u64>,
    state: FitState,
    /// (when, the engine's total CPU seconds, its pids) at the last generating poll: the next share's start
    base: Option<(f64, f64, Vec<u32>)>,
}

/// One poll's figures.
pub struct Obs<'a> {
    pub epoch: u64,
    /// seconds on the app's clock
    pub now: f64,
    pub generating: bool,
    /// (used MB, total MB) when a fresh reading exists
    pub vram: Option<(f64, f64)>,
    /// the engine processes' CPU seconds (kernel + user) summed, and which pids they are
    pub cpu_s: Option<f64>,
    pub pids: &'a [u32],
    pub ncpu: usize,
}

impl FitProbe {
    /// Some(slow) when the verdict changed, else None.
    pub fn observe(&mut self, o: &Obs, cfg: &FitConfig) -> Option<bool> {
        if self.epoch != Some(o.epoch) {
            *self = Self { epoch: Some(o.epoch), ..Self::default() }; // a new run: nothing carried over
        }
        let cpu = if o.generating {
            let mut pids = o.pids.to_vec();
            pids.sort_unstable();
            // the first generating poll (or new processes) only primes: the share then covers the busy period
            let share = match (&self.base, o.cpu_s) {
                (Some((t0, c0, p0)), Some(c1)) if *p0 == pids && o.now > *t0 && c1 >= *c0 => {
                    Some((c1 - c0) / (o.now - t0) * 100.0 / o.ncpu.max(1) as f64)
                }
                _ => None,
            };
            self.base = o.cpu_s.map(|c| (o.now, c, pids));
            share
        } else {
            self.base = None;
            None
        };
        let (used, total) = o.vram.map_or((None, None), |(u, t)| (Some(u), Some(t)));
        let (changed, state) =
            fit_watch::decide(&self.state, Some(o.now), o.generating, used, total, cpu, cfg, fit_watch::MAX_GAP_S);
        self.state = state;
        changed.then_some(state.slow)
    }

    pub fn slow(&self) -> bool {
        self.state.slow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(now: f64, generating: bool, used: f64, cpu_s: f64) -> Obs<'static> {
        Obs { epoch: 1, now, generating, vram: Some((used, 16000.0)), cpu_s: Some(cpu_s), pids: &[7], ncpu: 4 }
    }

    #[test]
    fn slow_after_sustained_symptoms_and_clear_after_clean_time() {
        let cfg = FitConfig::default(); // 90 % VRAM, 25 % CPU, 8 s to turn slow, 20 s to clear
        let mut p = FitProbe::default();
        // generating with a full card and the engine at 2 of 4 cores (50 %): slow after the sustain time
        let mut cpu = 0.0;
        let mut verdicts = Vec::new();
        for i in 0..12 {
            let t = f64::from(i);
            if let Some(v) = p.observe(&obs(t, true, 15500.0, cpu), &cfg) {
                verdicts.push((t, v));
            }
            cpu += 2.0;
        }
        assert_eq!(verdicts.len(), 1, "{verdicts:?}");
        assert!(verdicts[0].1 && verdicts[0].0 >= 8.0, "{verdicts:?}");
        assert!(p.slow());
        // idle polls neither count nor clear
        for i in 12..40 {
            assert_eq!(p.observe(&obs(f64::from(i), false, 15500.0, cpu), &cfg), None);
        }
        assert!(p.slow());
        // generating cleanly (the CPU nearly idle): cleared after the clear time
        let mut cleared = None;
        for i in 40..70 {
            let t = f64::from(i);
            if let Some(v) = p.observe(&obs(t, true, 15500.0, cpu), &cfg) {
                cleared = Some((t, v));
            }
            cpu += 0.1;
        }
        let (t, v) = cleared.expect("cleared");
        assert!(!v && t >= 60.0, "{t}");
    }

    #[test]
    fn a_card_with_room_or_no_reading_is_never_slow() {
        let cfg = FitConfig::default();
        let mut p = FitProbe::default();
        let mut cpu = 0.0;
        for i in 0..30 {
            assert_eq!(p.observe(&obs(f64::from(i), true, 9000.0, cpu), &cfg), None, "VRAM has room");
            cpu += 3.0;
        }
        let mut q = FitProbe::default();
        for i in 0..30 {
            let o = Obs { vram: None, ..obs(f64::from(i), true, 0.0, f64::from(i) * 3.0) };
            assert_eq!(q.observe(&o, &cfg), None, "no VRAM reading: unknown, never slow");
        }
    }

    #[test]
    fn a_new_run_starts_fresh() {
        let cfg = FitConfig::default();
        let mut p = FitProbe::default();
        let mut cpu = 0.0;
        for i in 0..12 {
            p.observe(&obs(f64::from(i), true, 15500.0, cpu), &cfg);
            cpu += 2.0;
        }
        assert!(p.slow());
        let o = Obs { epoch: 2, ..obs(13.0, true, 15500.0, cpu) };
        assert_eq!(p.observe(&o, &cfg), None);
        assert!(!p.slow(), "the next run's verdict starts at not slow");
    }
}
