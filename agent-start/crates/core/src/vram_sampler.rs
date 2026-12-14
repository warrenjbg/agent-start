//! Rolling GPU-memory history for the VRAM graph (vram_sampler.py, the memory half): one device-level reading every
//! INTERVAL_S, 5 minutes kept. The card with the most memory is the one sampled. If NVML is missing or fails, the
//! snapshot says unavailable and init is retried every RETRY_S (driver updates restart NVML). The NVML calls are
//! behind `NvmlApi` (the system crate loads nvml.dll); the clock is passed in, so this module stays pure.
//!
//! Not ported here: the energy meter and Strata's telemetry fallback (push_external); they come with the engine.

use std::collections::VecDeque;

pub const INTERVAL_S: f64 = 2.0;
pub const WINDOW_S: f64 = 300.0;
pub const RETRY_S: f64 = 60.0;

/// What the sampler needs from NVML. Each call may fail (None / false); none may panic.
pub trait NvmlApi {
    fn init(&mut self) -> bool;
    fn shutdown(&mut self);
    fn device_count(&mut self) -> Option<u32>;
    /// (total bytes, used bytes) of device `index` (nvmlDeviceGetMemoryInfo, v1: used includes reserved)
    fn memory(&mut self, index: u32) -> Option<(u64, u64)>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct VramSnapshot {
    /// (time, used MB), oldest first
    pub samples: Vec<(f64, f64)>,
    pub total_mb: Option<f64>,
    /// None = not sampled yet, Some(false) = no NVML
    pub available: Option<bool>,
}

pub struct VramSampler<N: NvmlApi> {
    nvml: N,
    window_s: f64,
    retry_s: f64,
    device: Option<u32>,
    inited: bool,
    next_init: f64,
    samples: VecDeque<(f64, f64)>,
    total_mb: Option<f64>,
    available: Option<bool>,
}

const MB: f64 = 1024.0 * 1024.0;

impl<N: NvmlApi> VramSampler<N> {
    pub fn new(nvml: N) -> Self {
        Self::with(nvml, WINDOW_S, RETRY_S)
    }

    pub fn with(nvml: N, window_s: f64, retry_s: f64) -> Self {
        Self {
            nvml,
            window_s,
            retry_s,
            device: None,
            inited: false,
            next_init: f64::NEG_INFINITY,
            samples: VecDeque::new(),
            total_mb: None,
            available: None,
        }
    }

    fn init(&mut self, now: f64) -> bool {
        if now < self.next_init {
            return false;
        }
        self.next_init = now + self.retry_s;
        if !self.nvml.init() {
            return false;
        }
        self.inited = true;
        let mut best: Option<(u32, u64)> = None;
        for i in 0..self.nvml.device_count().unwrap_or(0) {
            if let Some((total, _)) = self.nvml.memory(i)
                && best.is_none_or(|(_, t)| total > t)
            {
                best = Some((i, total)); // the card with the most memory is the one the engine uses
            }
        }
        match best {
            Some((i, _)) => {
                self.device = Some(i);
                true
            }
            None => {
                self.shutdown();
                false
            }
        }
    }

    fn shutdown(&mut self) {
        self.device = None;
        if self.inited {
            self.nvml.shutdown();
        }
        self.inited = false;
    }

    /// Take one reading at time `now`. True if a sample was stored.
    pub fn sample_once(&mut self, now: f64) -> bool {
        if self.device.is_none() && !self.init(now) {
            self.available = Some(false);
            return false;
        }
        let dev = self.device.unwrap_or(0);
        let Some((total, used)) = self.nvml.memory(dev) else {
            self.shutdown();
            self.next_init = now + self.retry_s;
            self.available = Some(false);
            return false;
        };
        let (used_mb, total_mb) = (used as f64 / MB, total as f64 / MB);
        self.samples.push_back((now, used_mb.max(0.0)));
        let cutoff = now - self.window_s;
        while self.samples.front().is_some_and(|s| s.0 < cutoff) {
            self.samples.pop_front();
        }
        self.total_mb = (total_mb > 0.0).then_some(total_mb);
        self.available = Some(self.total_mb.is_some());
        true
    }

    pub fn snapshot(&self, now: f64) -> VramSnapshot {
        let cutoff = now - self.window_s;
        VramSnapshot {
            samples: self.samples.iter().copied().filter(|s| s.0 >= cutoff).collect(),
            total_mb: self.total_mb,
            available: self.available,
        }
    }
}

impl<N: NvmlApi> Drop for VramSampler<N> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A scripted NVML (the shape of tests/test_vram_sampler.py's fake module).
    #[derive(Default)]
    struct Fake {
        init_ok: bool,
        cards: Vec<(u64, u64)>,
        fail_read: bool,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl NvmlApi for Fake {
        fn init(&mut self) -> bool {
            self.log.borrow_mut().push("init".into());
            self.init_ok
        }
        fn shutdown(&mut self) {
            self.log.borrow_mut().push("shutdown".into());
        }
        fn device_count(&mut self) -> Option<u32> {
            Some(self.cards.len() as u32)
        }
        fn memory(&mut self, i: u32) -> Option<(u64, u64)> {
            if self.fail_read && !self.log.borrow().is_empty() && self.log.borrow().last().unwrap() == "read" {
                return None;
            }
            self.log.borrow_mut().push("read".into());
            self.cards.get(i as usize).copied()
        }
    }

    const G: u64 = 1 << 30;

    #[test]
    fn samples_the_biggest_card_and_keeps_the_window() {
        let fake = Fake { init_ok: true, cards: vec![(8 * G, G), (24 * G, 6 * G)], ..Default::default() };
        let mut s = VramSampler::with(fake, 10.0, 60.0);
        assert_eq!(s.snapshot(0.0).available, None, "not sampled yet");
        for t in 0..8 {
            assert!(s.sample_once(t as f64 * 2.0));
        }
        let snap = s.snapshot(14.0);
        assert_eq!(snap.available, Some(true));
        assert_eq!(snap.total_mb, Some(24.0 * 1024.0));
        assert_eq!(snap.samples.last().unwrap().1, 6.0 * 1024.0);
        assert!(snap.samples.iter().all(|x| x.0 >= 4.0), "older than the window is dropped: {:?}", snap.samples);
    }

    #[test]
    fn no_nvml_is_unavailable_and_retried_after_retry_s() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let fake = Fake { init_ok: false, log: log.clone(), ..Default::default() };
        let mut s = VramSampler::with(fake, 300.0, 60.0);
        assert!(!s.sample_once(0.0));
        assert!(!s.sample_once(2.0));
        assert_eq!(s.snapshot(2.0).available, Some(false));
        assert_eq!(log.borrow().iter().filter(|x| *x == "init").count(), 1, "no retry before RETRY_S");
        s.sample_once(61.0);
        assert_eq!(log.borrow().iter().filter(|x| *x == "init").count(), 2);
    }

    #[test]
    fn no_gpu_and_a_failed_read_shut_nvml_down() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let fake = Fake { init_ok: true, log: log.clone(), ..Default::default() };
        let mut s = VramSampler::with(fake, 300.0, 60.0);
        assert!(!s.sample_once(0.0));
        assert_eq!(log.borrow().last().map(String::as_str), Some("shutdown"), "init without a GPU is undone");

        let log = Rc::new(RefCell::new(Vec::new()));
        let fake = Fake { init_ok: true, cards: vec![(8 * G, G)], fail_read: true, log: log.clone() };
        let mut s = VramSampler::with(fake, 300.0, 60.0);
        assert!(!s.sample_once(0.0), "the read after init fails");
        assert_eq!(s.snapshot(0.0).available, Some(false));
        assert_eq!(log.borrow().last().map(String::as_str), Some("shutdown"));
        assert!(!s.sample_once(10.0), "no re-init before RETRY_S");
    }
}
