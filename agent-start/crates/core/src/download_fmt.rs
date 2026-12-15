//! The Models window's download line, pure (download_dialog.fmt_free / fmt_amount / fmt_rate / fmt_eta /
//! fmt_progress and RateMeter): "4.6 of 12.2 GB · 38% · 41 MB/s · about 3 min left", and the free space beside the
//! folder. Golden parity with the Python functions (tests/golden/download_fmt.json).

use std::collections::VecDeque;

use crate::folder_flow::fmt_size;

const MIB: f64 = 1048576.0;
const GIB: f64 = 1073741824.0;

/// download_dialog.RATE_WINDOW_S: the rate is the bytes over the last few seconds.
pub const RATE_WINDOW_S: f64 = 5.0;
/// download_dialog.RATE_MIN_SPAN_S: no rate (and no time left) until the samples span this long.
pub const RATE_MIN_SPAN_S: f64 = 1.0;

/// '212 GB free', '8.4 GB free'; '' when unknown.
pub fn fmt_free(n: Option<i64>) -> String {
    match n {
        Some(n) if n >= 0 => {
            if n as f64 >= 10.0 * GIB {
                format!("{:.0} GB free", n as f64 / GIB)
            } else {
                format!("{} free", fmt_size(n as u64))
            }
        }
        _ => String::new(),
    }
}

/// '4.6 of 12.2 GB' (MB for files under 1 GB).
pub fn fmt_amount(done: i64, total: i64) -> String {
    if total as f64 >= GIB {
        return format!("{:.1} of {:.1} GB", done as f64 / GIB, total as f64 / GIB);
    }
    let mb = |x: i64| (x as f64 / MIB).round_ties_even() as i64;
    format!("{} of {} MB", mb(done), mb(total).max(1))
}

/// '41 MB/s', '2.4 MB/s', '512 KB/s'; '' when unknown.
pub fn fmt_rate(bps: Option<f64>) -> String {
    let Some(bps) = bps.filter(|b| b.is_finite() && *b > 0.0) else { return String::new() };
    if bps < MIB {
        return format!("{} KB/s", ((bps / 1024.0).round_ties_even() as i64).max(1));
    }
    if bps < 10.0 * MIB {
        return format!("{:.1} MB/s", bps / MIB);
    }
    format!("{:.0} MB/s", bps / MIB)
}

/// 'less than a minute left', 'about 3 min left', 'about 1 h 05 min left'; '' when unknown.
pub fn fmt_eta(seconds: Option<f64>) -> String {
    let Some(s) = seconds.filter(|s| s.is_finite() && *s >= 0.0) else { return String::new() };
    if s < 45.0 {
        return "less than a minute left".into();
    }
    let m = ((s / 60.0).round_ties_even() as i64).max(1);
    if m < 60 {
        return format!("about {m} min left");
    }
    format!("about {} h {:02} min left", m / 60, m % 60)
}

/// '4.6 of 12.2 GB · 38% · 41 MB/s · about 3 min left' (the rate and the time left only once known).
pub fn fmt_progress(done: i64, total: i64, rate: Option<f64>) -> String {
    let total = total.max(1);
    let done = done.clamp(0, total);
    let mut parts = vec![fmt_amount(done, total), format!("{}%", done * 100 / total)];
    let r = fmt_rate(rate);
    if !r.is_empty() {
        parts.push(r);
        let eta = match rate {
            Some(v) if v != 0.0 => fmt_eta(Some((total - done) as f64 / v)),
            _ => String::new(),
        };
        if !eta.is_empty() {
            parts.push(eta);
        }
    }
    parts.join(" · ")
}

/// fmt_progress under a progress bar: the same line without the share, which the bar shows ('4.6 of 12.2 GB ·
/// 41 MB/s · about 3 min left').
pub fn fmt_progress_bar(done: i64, total: i64, rate: Option<f64>) -> String {
    let t = total.max(1);
    let share = format!(" · {}%", done.clamp(0, t) * 100 / t);
    fmt_progress(done, total, rate).replacen(&share, "", 1)
}

/// A smoothed transfer rate: bytes per second over the last RATE_WINDOW_S seconds of (time, bytes) samples.
#[derive(Debug, Clone)]
pub struct RateMeter {
    window_s: f64,
    min_span_s: f64,
    samples: VecDeque<(f64, i64)>,
}

impl Default for RateMeter {
    fn default() -> Self {
        Self::new(RATE_WINDOW_S, RATE_MIN_SPAN_S)
    }
}

impl RateMeter {
    pub fn new(window_s: f64, min_span_s: f64) -> Self {
        Self { window_s, min_span_s, samples: VecDeque::new() }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }

    pub fn add(&mut self, t: f64, done: i64) {
        if self.samples.back().is_some_and(|(_, d)| done < *d) {
            self.samples.clear(); // the count went back (a restart from zero): start over
        }
        self.samples.push_back((t, done));
        let cutoff = t - self.window_s;
        while self.samples.len() >= 2 && self.samples[1].0 <= cutoff {
            self.samples.pop_front(); // keep one sample at or before the window's start
        }
    }

    pub fn rate(&self) -> Option<f64> {
        if self.samples.len() < 2 {
            return None;
        }
        let ((t0, d0), (t1, d1)) = (self.samples[0], *self.samples.back()?);
        let span = t1 - t0;
        if span < self.min_span_s {
            return None;
        }
        Some(((d1 - d0) as f64 / span).max(0.0))
    }
}

/// One download's progress line (download_dialog's _progress_answer / progress_text): a kept part is first checked
/// (re-hashed) and shown as such, then the bytes that flow give the rate and the time left.
#[derive(Debug, Clone, Default)]
pub struct DownloadProgress {
    resume_from: i64,
    checking: bool,
    last_done: i64,
    pub done: i64,
    pub total: i64,
    rate: Option<f64>,
    meter: RateMeter,
}

impl DownloadProgress {
    /// A download starts; `pending`: the bytes of a kept part it resumes from (0: none).
    pub fn start(pending: i64) -> Self {
        let pending = pending.max(0);
        Self { resume_from: pending, checking: pending > 0, ..Self::default() }
    }

    /// A progress report at `now` seconds.
    pub fn update(&mut self, now: f64, done: i64, total: i64) {
        if self.checking && (done < self.last_done || done > self.resume_from) {
            self.checking = false; // the kept part is checked (or a restart from zero): bytes flow
            self.meter.reset();
        }
        self.last_done = done;
        self.done = done.max(0);
        if total > 0 {
            self.total = total;
        }
        if !self.checking {
            self.meter.add(now, self.done);
            self.rate = self.meter.rate();
        }
    }

    /// progress_text while downloading ('' before the first figure).
    pub fn text(&self) -> String {
        if self.total > 0 && self.checking {
            return format!("Checking the part already downloaded · {}", fmt_amount(self.done, self.resume_from));
        }
        if self.total > 0 && (self.done > 0 || self.rate.is_some_and(|r| r != 0.0)) {
            return fmt_progress(self.done, self.total, if self.checking { None } else { self.rate });
        }
        String::new()
    }

    /// The line under the bar: as text(), without the share ('' before the first figure).
    pub fn bar_text(&self) -> String {
        if self.total > 0 && !self.checking && (self.done > 0 || self.rate.is_some_and(|r| r != 0.0)) {
            return fmt_progress_bar(self.done, self.total, self.rate);
        }
        self.text()
    }

    /// How far, for the bar (0..1); None while the kept part is checked or before the size is known.
    pub fn frac(&self) -> Option<f64> {
        (self.total > 0 && !self.checking).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;

    fn opt_i(v: &serde_json::Value) -> Option<i64> {
        v.as_i64()
    }

    #[test]
    fn golden_formatters() {
        let g = golden::load("download_fmt");
        for c in g["free"].as_array().unwrap() {
            assert_eq!(fmt_free(opt_i(&c[0])), c[1].as_str().unwrap(), "free {:?}", c[0]);
        }
        for c in g["amount"].as_array().unwrap() {
            let (d, t) = (c[0].as_i64().unwrap(), c[1].as_i64().unwrap());
            assert_eq!(fmt_amount(d, t), c[2].as_str().unwrap(), "amount {d} {t}");
        }
        for c in g["rate"].as_array().unwrap() {
            assert_eq!(fmt_rate(golden::opt_f64(&c[0])), c[1].as_str().unwrap(), "rate {:?}", c[0]);
        }
        for c in g["eta"].as_array().unwrap() {
            assert_eq!(fmt_eta(golden::opt_f64(&c[0])), c[1].as_str().unwrap(), "eta {:?}", c[0]);
        }
        for c in g["progress"].as_array().unwrap() {
            let (d, t) = (c[0].as_i64().unwrap(), c[1].as_i64().unwrap());
            assert_eq!(fmt_progress(d, t, golden::opt_f64(&c[2])), c[3].as_str().unwrap(), "progress {c:?}");
        }
    }

    #[test]
    fn progress_checks_a_kept_part_first() {
        const G: i64 = 1 << 30;
        let mut p = DownloadProgress::start(2 * G);
        assert_eq!(p.text(), "");
        p.update(0.0, G, 4 * G);
        assert_eq!(p.text(), "Checking the part already downloaded · 1.0 of 2.0 GB");
        p.update(1.0, 2 * G, 4 * G);
        assert!(p.text().starts_with("Checking"), "not past the kept part yet");
        p.update(2.0, 2 * G + 1, 4 * G);
        assert_eq!(p.text(), "2.0 of 4.0 GB · 50%", "bytes flow: no rate before a second of samples");
        p.update(4.0, 3 * G, 4 * G);
        assert_eq!(p.text(), "3.0 of 4.0 GB · 75% · 512 MB/s · less than a minute left");
        let mut fresh = DownloadProgress::start(0);
        fresh.update(0.0, 0, 100 * (1 << 20));
        fresh.update(10.0, 50 * (1 << 20), 100 * (1 << 20));
        assert_eq!(fresh.text(), "50 of 100 MB · 50% · 5.0 MB/s · less than a minute left");
        assert_eq!(fresh.bar_text(), "50 of 100 MB · 5.0 MB/s · less than a minute left", "the bar shows the share");
        assert_eq!(fresh.frac(), Some(0.5));
        assert_eq!(DownloadProgress::start(2 * G).frac(), None, "nothing known yet");
        assert_eq!(fmt_rate(Some(f64::NAN)), "");
        assert_eq!(fmt_eta(Some(f64::INFINITY)), "");
    }

    #[test]
    fn golden_rate_meter() {
        let g = golden::load("download_fmt");
        for case in g["meter"].as_array().unwrap() {
            let mut m = RateMeter::default();
            for step in case.as_array().unwrap() {
                m.add(step[0].as_f64().unwrap(), step[1].as_i64().unwrap());
                let want = golden::opt_f64(&step[2]);
                match (m.rate(), want) {
                    (Some(a), Some(b)) => assert!((a - b).abs() < 1e-9 * b.abs().max(1.0), "{a} vs {b}"),
                    (a, b) => assert_eq!(a, b, "{step:?}"),
                }
            }
        }
    }
}
