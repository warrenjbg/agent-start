//! Port of `load_progress.py`: Strata's startup log -> a phase label and a progress fraction for the window.
//!
//! The phase patterns are plain ASCII, so they are matched by hand (ASCII case-insensitive) instead of with a regex
//! engine. `read_tail` (file I/O) stays out of this crate.

/// One start phase: its label, the floor the bar jumps to when its line appears, and the next phase's floor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Phase {
    pub label: &'static str,
    pub floor: f64,
    pub ceil: f64,
}

pub const PHASES: [Phase; 6] = [
    Phase { label: "Starting engine", floor: 0.04, ceil: 0.12 },
    Phase { label: "Reading weights", floor: 0.12, ceil: 0.25 },
    Phase { label: "Loading experts into RAM", floor: 0.25, ceil: 0.78 },
    Phase { label: "Filling GPU cache", floor: 0.78, ceil: 0.92 },
    Phase { label: "Almost ready", floor: 0.92, ceil: 0.98 },
    Phase { label: "Ready", floor: 1.0, ceil: 1.0 },
];
pub const DEFAULT_EXPECTED_S: f64 = 60.0;
pub const TAIL_BYTES: usize = 64 * 1024;

const NEEDLES: [&str; 5] = [
    "loading the model",
    "reading the model's weights",
    "loading the experts into ram",
    "filling the gpu's expert cache",
    "almost ready",
];

/// What `parse` returns: (label, fraction 0..1, detail such as "about 45 GB").
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub label: &'static str,
    pub frac: f64,
    pub detail: Option<String>,
}

/// First index of `needle` (lower-case ASCII) in `hay`, ASCII case-insensitive, at or after `from`.
pub(crate) fn find_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    if hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// `[\d.]+` followed by " GB)" (case-insensitive) right after " (about " at `pos`; the number.
fn about_gb(hay: &[u8], pos: usize) -> Option<&str> {
    let rest = &hay[pos..];
    let pre = b" (about ";
    if rest.len() < pre.len() || !rest[..pre.len()].eq_ignore_ascii_case(pre) {
        return None;
    }
    let num = &rest[pre.len()..];
    let n = num.iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
    if n == 0 || num.len() < n + 4 || !num[n..n + 4].eq_ignore_ascii_case(b" gb)") {
        return None;
    }
    std::str::from_utf8(&num[..n]).ok()
}

/// "^ready:" with re.M: at the start of the text or right after a '\n'.
fn has_ready_line(hay: &[u8]) -> bool {
    let mut from = 0;
    while let Some(i) = find_ci(hay, b"ready:", from) {
        if i == 0 || hay[i - 1] == b'\n' {
            return true;
        }
        from = i + 1;
    }
    false
}

/// (index into PHASES of the furthest phase the text shows, -1 for none; its detail, e.g. "about 45 GB").
pub fn phase_of(text: &str) -> (i32, Option<String>) {
    let hay = text.as_bytes();
    let (mut idx, mut detail) = (-1, None);
    for (i, needle) in NEEDLES.iter().enumerate() {
        if let Some(pos) = find_ci(hay, needle.as_bytes(), 0) {
            idx = i as i32;
            detail = if i == 2 { about_gb(hay, pos + needle.len()).map(|n| format!("about {n} GB")) } else { None };
        }
    }
    if has_ready_line(hay) {
        idx = 5;
        detail = None;
    }
    (idx, detail)
}

fn result(idx: i32, detail: Option<String>, elapsed_s: f64, expected_s: Option<f64>) -> Progress {
    let expected = match expected_s {
        Some(e) if e > 5.0 => e,
        _ => DEFAULT_EXPECTED_S,
    };
    let (label, floor, ceil) = if idx < 0 {
        ("Launching", 0.0, 0.04)
    } else {
        let p = PHASES[idx as usize];
        (p.label, p.floor, p.ceil)
    };
    let time_frac = 0.99_f64.min(0.0_f64.max(elapsed_s / expected));
    Progress { label, frac: ceil.min(floor.max(time_frac)), detail }
}

/// (phase label, fraction 0..1, detail) for the log text so far. Stateless: see [`PhaseTracker`].
pub fn parse(text: &str, elapsed_s: f64, expected_s: Option<f64>) -> Progress {
    let (idx, detail) = phase_of(text);
    result(idx, detail, elapsed_s, expected_s)
}

/// `parse` for one load polled again and again: never goes back to an earlier phase. A new load is noticed by
/// elapsed_s going back; `reset` does it explicitly.
#[derive(Debug, Clone)]
pub struct PhaseTracker {
    pub best: i32,
    pub detail: Option<String>,
    elapsed: f64,
}

impl Default for PhaseTracker {
    fn default() -> Self {
        Self { best: -1, detail: None, elapsed: -1.0 }
    }
}

impl PhaseTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn parse(&mut self, text: &str, elapsed_s: f64, expected_s: Option<f64>) -> Progress {
        if elapsed_s < self.elapsed {
            self.reset();
        }
        self.elapsed = elapsed_s;
        let (idx, detail) = phase_of(text);
        if idx > self.best {
            self.best = idx;
            self.detail = detail;
        } else if idx == self.best && detail.is_some() {
            self.detail = detail;
        }
        result(self.best, self.detail.clone(), elapsed_s, expected_s)
    }
}

/// 63 -> "1:03".
pub fn fmt_elapsed(seconds: f64) -> String {
    let s = (seconds as i64).max(0);
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: [&str; 8] = [
        "the vision encoder starts with the first picture (elastic) ...",
        "loading the model (the first start takes a minute or two) ...",
        "[strata] starting the engine: reading the model's weights ...",
        "[strata] loading the experts into RAM (about 45 GB) and locking part of them for the GPU.",
        "[strata] still starting (27 s) - please wait ...",
        "[strata] filling the GPU's expert cache (1095 experts, 2.11 GiB of VRAM) ...",
        "[strata] almost ready ...",
        "ready: http://127.0.0.1:8080/v1  (OpenAI: /v1/chat/completions ...)",
    ];
    const EXPECT: [&str; 8] = [
        "Launching",
        "Starting engine",
        "Reading weights",
        "Loading experts into RAM",
        "Loading experts into RAM",
        "Filling GPU cache",
        "Almost ready",
        "Ready",
    ];

    fn upto(n: usize) -> String {
        LINES[..n].join("\n")
    }

    #[test]
    fn phases_in_order_and_monotonic() {
        let mut last = -1.0;
        for (i, want) in EXPECT.iter().enumerate() {
            let p = parse(&upto(i + 1), i as f64 * 8.0, Some(60.0));
            assert_eq!(p.label, *want);
            assert!(p.frac >= last && (0.0..=1.0).contains(&p.frac));
            last = p.frac;
        }
    }

    #[test]
    fn experts_detail_floor_and_cap() {
        let p = parse(&upto(4), 0.0, Some(60.0));
        assert_eq!((p.detail.as_deref(), p.frac), (Some("about 45 GB"), 0.25));
        assert_eq!(parse(&upto(4), 600.0, Some(60.0)).frac, 0.78);
        assert_eq!(fmt_elapsed(63.0), "1:03");
    }

    #[test]
    fn tracker_keeps_furthest_phase() {
        let mut tr = PhaseTracker::new();
        let p1 = tr.parse(&upto(4), 20.0, Some(60.0));
        let scrolled = vec!["[strata] still starting (40 s) - please wait ..."; 50].join("\n");
        let p2 = tr.parse(&scrolled, 24.0, Some(60.0));
        assert_eq!(parse(&scrolled, 24.0, Some(60.0)).label, "Launching");
        assert_eq!(p2.label, "Loading experts into RAM");
        assert!(p2.frac >= p1.frac && p2.frac >= 0.25);
        assert_eq!(p2.detail.as_deref(), Some("about 45 GB"));
        assert_eq!(p1.detail, p2.detail);
        let p3 = tr.parse(&upto(6), 30.0, Some(60.0));
        assert!(p3.label == "Filling GPU cache" && p3.frac >= 0.78);
        let p4 = tr.parse(&upto(2), 1.0, Some(60.0));
        assert_eq!((p4.label, p4.frac), ("Starting engine", 0.04));
        tr.parse(&upto(5), 5.0, Some(60.0));
        tr.reset();
        assert_eq!(tr.parse("", 6.0, Some(60.0)).label, "Launching");
        assert_eq!(tr.best, -1);
    }

    #[test]
    fn phase_of_furthest() {
        assert_eq!(phase_of(&upto(8)), (5, None));
        assert_eq!(phase_of(""), (-1, None));
        // "ready:" only counts at the start of a line
        assert_eq!(phase_of("not ready: yet").0, -1);
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::{load, opt_f64, opt_str};
    use serde_json::Value;

    fn out(p: &Progress) -> Value {
        serde_json::json!([p.label, p.frac, p.detail])
    }

    #[test]
    fn parity_with_python() {
        let g = load("load_progress");
        for c in g["parse"].as_array().unwrap() {
            let p = parse(c["text"].as_str().unwrap(), c["elapsed"].as_f64().unwrap(), opt_f64(&c["expected"]));
            assert_eq!(out(&p), c["out"], "parse {c}");
        }
        for c in g["phase_of"].as_array().unwrap() {
            let (i, d) = phase_of(c["text"].as_str().unwrap());
            assert_eq!((i as i64, d), (c["out"][0].as_i64().unwrap(), opt_str(&c["out"][1])), "phase_of {c}");
        }
        for seq in g["tracker"].as_array().unwrap() {
            let mut tr = PhaseTracker::new();
            for s in seq.as_array().unwrap() {
                if s["reset"].as_bool() == Some(true) {
                    tr.reset();
                    continue;
                }
                let p = tr.parse(s["text"].as_str().unwrap(), s["elapsed"].as_f64().unwrap(), opt_f64(&s["expected"]));
                assert_eq!(out(&p), s["out"], "tracker {s}");
            }
        }
        for c in g["fmt_elapsed"].as_array().unwrap() {
            assert_eq!(fmt_elapsed(c[0].as_f64().unwrap()), c[1].as_str().unwrap());
        }
    }
}
