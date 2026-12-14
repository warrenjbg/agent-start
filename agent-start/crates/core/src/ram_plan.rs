//! Port of `ram_plan.py`: which apps to pre-tick so Strata gets its fast full-RAM mode.
//!
//! Target: available RAM at launch >= arena + headroom. Rules: never tick a protected app; keep the baseline
//! pre-ticks; when closing everything would reach the target, add apps largest first (same 512 MB step: game > gpu >
//! background > window, then pid), then drop additions the target no longer needs; when it is unreachable, add
//! nothing beyond the baseline.

use crate::pyutil::py_round;
use std::collections::BTreeSet;

pub const GIB: f64 = 1024.0;
pub const DEFAULT_HEADROOM_GIB: f64 = 2.5;
const BUCKET_MB: f64 = 512.0;

/// One closable app as the detector lists it. `ram_mb` None stands for a missing or unreadable figure (counts 0).
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub pid: i64,
    pub name: String,
    pub ram_mb: Option<f64>,
    pub category: Option<String>,
    pub preselect: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RamPlan {
    pub need_mb: f64,
    pub available_mb: f64,
    pub short_mb: f64,
    pub preticked_pids: Vec<i64>,
    pub freed_mb: f64,
    pub reachable: bool,
    pub enough_now: bool,
    pub summary: String,
    pub detail: String,
}

impl RamPlan {
    /// Would closing apps worth freed_mb reach the target? (live re-checks as the user ticks)
    pub fn enough_with(&self, freed_mb: f64) -> bool {
        self.need_mb <= 0.0 || self.available_mb + freed_mb >= self.need_mb
    }
}

/// '6.8 GB' (one decimal).
pub fn format_gb(mb: Option<f64>) -> String {
    format!("{:.1} GB", mb.unwrap_or(0.0) / 1024.0)
}

fn whole_gb(mb: f64) -> String {
    format!("{:.0} GB", 0.0_f64.max(mb) / 1024.0)
}

fn ram(c: &Candidate) -> f64 {
    0.0_f64.max(c.ram_mb.unwrap_or(0.0))
}

fn category_rank(c: &Candidate) -> i32 {
    match c.category.as_deref() {
        Some("game") => 0,
        Some("gpu") => 1,
        Some("background") => 2,
        Some("window") => 3,
        _ => 9,
    }
}

/// Python's float `//` (CPython's float_floor_div), so the 512 MB buckets match exactly.
pub fn py_floordiv(v: f64, w: f64) -> f64 {
    let m = v % w;
    let mut div = (v - m) / w;
    if m != 0.0 && ((w < 0.0) != (m < 0.0)) {
        div -= 1.0;
    }
    if div == 0.0 {
        return 0.0_f64.copysign(v / w);
    }
    let mut fl = div.floor();
    if div - fl > 0.5 {
        fl += 1.0;
    }
    fl
}

fn cmp_f(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
}

pub fn plan(
    candidates: &[Candidate],
    available_mb: f64,
    arena_gib: Option<f64>,
    headroom_gib: f64,
    baseline_preticked: Option<&BTreeSet<i64>>,
    protected_names: &[&str],
) -> RamPlan {
    let protected: Vec<String> = protected_names.iter().map(|n| n.to_lowercase()).collect();
    let pool: Vec<&Candidate> = candidates.iter().filter(|c| !protected.contains(&c.name.to_lowercase())).collect();
    let baseline: BTreeSet<i64> = match baseline_preticked {
        Some(b) => b.clone(),
        None => pool.iter().filter(|c| c.preselect).map(|c| c.pid).collect(),
    };
    let base: Vec<&Candidate> = pool.iter().copied().filter(|c| baseline.contains(&c.pid)).collect();
    let base_ids: BTreeSet<i64> = base.iter().map(|c| c.pid).collect();
    let base_freed: f64 = base.iter().map(|c| ram(c)).sum();

    let mut out = RamPlan {
        need_mb: 0.0,
        available_mb,
        short_mb: 0.0,
        preticked_pids: base_ids.iter().copied().collect(),
        freed_mb: py_round(base_freed, 1),
        reachable: true,
        enough_now: true,
        summary: String::new(),
        detail: String::new(),
    };
    let arena = match arena_gib {
        Some(a) if a != 0.0 => a,
        _ => return out, // requirement unknown: behave exactly like v1.0
    };
    let need = (arena + headroom_gib) * GIB;
    let short = 0.0_f64.max(need - available_mb);
    out.need_mb = py_round(need, 1);
    out.available_mb = py_round(available_mb, 1);
    out.short_mb = py_round(short, 1);
    let head = format!("Full speed needs ~{} free · you have {}", whole_gb(need), whole_gb(available_mb));
    if short <= 0.0 {
        out.summary = "Enough RAM for full speed".into();
        return out;
    }
    let total: f64 = pool.iter().map(|c| ram(c)).sum();
    if available_mb + total < need {
        let gap = need - available_mb - total;
        out.reachable = false;
        out.enough_now = false;
        out.summary = head;
        out.detail = format!("Closing every app here still leaves ~{} short", format_gb(Some(gap)));
        return out;
    }
    let mut rest: Vec<&Candidate> = pool.iter().copied().filter(|c| !base_ids.contains(&c.pid)).collect();
    rest.sort_by(|a, b| {
        cmp_f(-py_floordiv(ram(a), BUCKET_MB), -py_floordiv(ram(b), BUCKET_MB))
            .then(category_rank(a).cmp(&category_rank(b)))
            .then(cmp_f(-ram(a), -ram(b)))
            .then(a.pid.cmp(&b.pid))
    });
    let mut added: Vec<&Candidate> = Vec::new();
    let mut freed = base_freed;
    for c in rest {
        if available_mb + freed >= need {
            break;
        }
        added.push(c);
        freed += ram(c);
    }
    let mut by_size = added.clone();
    by_size.sort_by(|a, b| cmp_f(ram(a), ram(b)).then(a.pid.cmp(&b.pid)));
    for c in by_size {
        if available_mb + freed - ram(c) >= need {
            let i = added.iter().position(|x| *x == c).expect("in added");
            added.remove(i);
            freed -= ram(c);
        }
    }
    let ids: BTreeSet<i64> = base_ids.iter().copied().chain(added.iter().map(|c| c.pid)).collect();
    let n = ids.len();
    out.preticked_pids = ids.into_iter().collect();
    out.freed_mb = py_round(freed, 1);
    out.reachable = true;
    out.enough_now = false;
    out.summary = head;
    out.detail = format!("Pre-ticked {n} app{} · frees ~{}", if n != 1 { "s" } else { "" }, format_gb(Some(freed)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: f64 = 1024.0;

    fn app(pid: i64, name: &str, gb: f64, cat: &str) -> Candidate {
        Candidate {
            pid,
            name: name.into(),
            ram_mb: Some(gb * GB),
            category: Some(cat.into()),
            preselect: cat == "game",
        }
    }

    fn real() -> Vec<Candidate> {
        vec![
            app(11, "Spotify.exe", 0.5, "background"),
            app(12, "chrome.exe", 3.0, "window"),
            app(13, "Game.exe", 6.0, "game"),
            app(14, "Photos.exe", 0.4, "window"),
            app(15, "PhoneExperienceHost.exe", 0.3, "background"),
        ]
    }

    fn p(c: &[Candidate], avail: f64, arena: Option<f64>) -> RamPlan {
        plan(c, avail, arena, DEFAULT_HEADROOM_GIB, None, &[])
    }

    #[test]
    fn enough_and_reachable() {
        let r = p(&real(), 60.0 * GB, Some(46.84));
        assert!(r.enough_now && r.preticked_pids == [13] && r.summary == "Enough RAM for full speed");
        let r = p(&real(), 40.0 * GB, Some(46.84));
        assert!(!r.enough_now && r.reachable);
        assert!(r.preticked_pids.contains(&12) && r.preticked_pids.contains(&13));
        assert!(r.available_mb + r.freed_mb >= r.need_mb);
        assert_eq!(r.summary, "Full speed needs ~49 GB free · you have 40 GB");
        assert!(r.detail.starts_with("Pre-ticked ") && r.detail.contains("frees ~"));
        assert!(r.summary.chars().count() <= 60 && r.detail.chars().count() <= 60);
    }

    #[test]
    fn picks_and_unreachable() {
        let big = [app(1, "a.exe", 1.0, "window"), app(2, "big.exe", 9.0, "window"), app(3, "c.exe", 2.0, "window")];
        assert_eq!(p(&big, 42.0 * GB, Some(46.84)).preticked_pids, [2]);
        assert_eq!(p(&big, 38.0 * GB, Some(46.84)).preticked_pids, [1, 2, 3]);
        let r = p(&big, 30.0 * GB, Some(46.84));
        assert!(!r.reachable && r.preticked_pids.is_empty() && r.detail.contains("still leaves ~7.3 GB short"));
        let r = p(&real(), 39.0 * GB, Some(46.84));
        assert!(!r.reachable && r.preticked_pids == [13] && r.detail.contains("~0.1 GB short"));
        let today = [
            app(21, "brave.exe", 1.53, "window"),
            app(22, "Spotify.exe", 1.40, "window"),
            app(23, "steam.exe", 1.18, "gpu"),
            app(24, "PhoneExperienceHost.exe", 0.46, "gpu"),
        ];
        let r = p(&today, 46149.0, Some(46.84));
        assert!(r.reachable && r.preticked_pids == [21, 22, 23, 24]);
        assert!(!plan(&today, 46149.0, Some(46.84), 3.0, None, &[]).reachable);
    }

    #[test]
    fn protected_baseline_ties_prune_garbage() {
        let prot = [app(1, "Obsidian.exe", 20.0, "window"), app(2, "b.exe", 3.0, "window")];
        let r = plan(&prot, 45.0 * GB, Some(46.84), DEFAULT_HEADROOM_GIB, None, &["obsidian.exe"]);
        assert!(!r.preticked_pids.contains(&1) && !r.reachable);
        let r = p(&real(), 39.3 * GB, None);
        assert!(r.preticked_pids == [13] && r.summary.is_empty() && r.enough_now);
        let b: BTreeSet<i64> = [11].into();
        assert_eq!(plan(&real(), 60.0 * GB, Some(46.84), DEFAULT_HEADROOM_GIB, Some(&b), &[]).preticked_pids, [11]);
        let tie = [app(5, "win.exe", 4.1, "window"), app(6, "tray.exe", 4.2, "background"), app(7, "g.exe", 4.0, "gpu")];
        assert_eq!(p(&tie, 44.0 * GB, Some(46.84)).preticked_pids, [6, 7]);
        let prune = [app(1, "x.exe", 5.0, "window"), app(2, "y.exe", 4.9, "window"), app(3, "z.exe", 0.3, "window")];
        assert_eq!(p(&prune, 45.0 * GB, Some(46.84)).preticked_pids, [1]);
        let mut bad = vec![app(9, "n.exe", 0.0, "window"), app(8, "m.exe", 0.0, "window"), app(10, "ok.exe", 8.0, "window")];
        bad[0].ram_mb = None;
        bad[1].ram_mb = None;
        bad[1].category = None;
        assert_eq!(p(&bad, 44.0 * GB, Some(46.84)).preticked_pids, [10]);
        let mut rev = real();
        rev.reverse();
        let (a, b) = (p(&rev, 40.0 * GB, Some(46.84)), p(&real(), 40.0 * GB, Some(46.84)));
        assert_eq!(a, b);
        assert!(b.enough_with(b.freed_mb) && !b.enough_with(0.0));
        assert_eq!(format_gb(Some(6963.2)), "6.8 GB");
        assert_eq!(format_gb(None), "0.0 GB");
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::{Value, json};

    /// Python's `float(c.get("ram_mb") or 0.0)` inside a try: numbers, numeric text, else 0.
    fn ram_of(v: &Value) -> Option<f64> {
        match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }

    fn cand(v: &Value) -> Candidate {
        Candidate {
            pid: v["pid"].as_i64().unwrap(),
            name: v["name"].as_str().unwrap_or("").into(),
            ram_mb: ram_of(&v["ram_mb"]),
            category: v["category"].as_str().map(String::from),
            preselect: v["preselect"].as_bool().unwrap_or(false),
        }
    }

    #[test]
    fn parity_with_python() {
        let g = load("ram_plan");
        for c in g["plan"].as_array().unwrap() {
            let mut cands: Vec<Candidate> =
                g["sets"][c["name"].as_str().unwrap()].as_array().unwrap().iter().map(cand).collect();
            if c["rev"].as_bool().unwrap() {
                cands.reverse();
            }
            let base: Option<BTreeSet<i64>> =
                c["baseline"].as_array().map(|a| a.iter().map(|x| x.as_i64().unwrap()).collect());
            let prot: Vec<&str> = c["protected"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
            let r = plan(&cands, c["available"].as_f64().unwrap(), c["arena"].as_f64(),
                         c["headroom"].as_f64().unwrap(), base.as_ref(), &prot);
            let got = json!([r.need_mb, r.available_mb, r.short_mb, r.preticked_pids, r.freed_mb, r.reachable,
                             r.enough_now, r.summary, r.detail, r.enough_with(0.0), r.enough_with(r.freed_mb)]);
            assert_eq!(got, c["out"], "plan {}", c["name"]);
        }
        for c in g["floordiv"].as_array().unwrap() {
            assert_eq!(json!(py_floordiv(c[0].as_f64().unwrap(), 512.0)), c[1], "{c}");
        }
    }
}
