//! The pure core of `mem_watch.py`: which new apps to report while Strata serves (observe only).
//!
//! EVICTED: Strata's own RAM fell below evict_pct of its peak, the lost memory did not come back as available
//! memory, for evict_sustain_s, and a new app is running (the largest is named). PRESSURE: a new app holds at
//! least app_mb while available RAM (corrected for Strata's own growth) is under the floor, for sustain_s.
//! Grouping processes into apps (`group_apps`, detector rules) is ported with the detector; this takes the apps.

use crate::pyutil::{cfg_num, py_round};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

pub const MAX_GAP_S: f64 = 10.0;
pub const EVICT_MIN_PEAK_MB: f64 = 1024.0;
pub const EVICT_RETURNED_SHARE: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemConfig {
    pub app_mb: f64,
    pub sustain_s: f64,
    pub floor_baseline_pct: f64,
    pub floor_total_pct: f64,
    pub evict_pct: f64,
    pub evict_sustain_s: f64,
    pub evict_app_mb: f64,
}

impl Default for MemConfig {
    fn default() -> Self {
        Self::from_config(&Value::Null)
    }
}

impl MemConfig {
    pub fn from_config(cfg: &Value) -> Self {
        let mb = 1024.0 * 1024.0;
        Self {
            app_mb: cfg_num(cfg, "mem_watch_app_mb", 4096.0, 1024.0, mb),
            sustain_s: cfg_num(cfg, "mem_watch_sustain_s", 15.0, 3.0, 3600.0),
            floor_baseline_pct: cfg_num(cfg, "mem_watch_floor_baseline_pct", 50.0, 1.0, 100.0),
            floor_total_pct: cfg_num(cfg, "mem_watch_floor_total_pct", 6.0, 0.5, 50.0),
            evict_pct: cfg_num(cfg, "mem_watch_evict_pct", 50.0, 5.0, 95.0),
            evict_sustain_s: cfg_num(cfg, "mem_watch_evict_sustain_s", 6.0, 3.0, 3600.0),
            evict_app_mb: cfg_num(cfg, "mem_watch_evict_app_mb", 512.0, 64.0, mb),
        }
    }
}

/// min(baseline x floor_baseline_pct, total x floor_total_pct), never below 0; total <= 0 drops the cap.
pub fn floor_mb(baseline_avail_mb: f64, total_mb: f64, mc: &MemConfig) -> f64 {
    let mut f = 0.0_f64.max(baseline_avail_mb) * mc.floor_baseline_pct / 100.0;
    if total_mb > 0.0 {
        f = f.min(total_mb * mc.floor_total_pct / 100.0);
    }
    0.0_f64.max(f)
}

/// (pid, create_time): survives pid reuse. Equal like Python tuples of (int, float).
#[derive(Debug, Clone, Copy)]
pub struct AppKey(pub i64, pub f64);

impl PartialEq for AppKey {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0 && self.1 == o.1
    }
}
impl Eq for AppKey {}
impl Hash for AppKey {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.hash(h);
        (if self.1 == 0.0 { 0.0_f64 } else { self.1 }).to_bits().hash(h);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppView {
    pub key: AppKey,
    pub pid: i64,
    pub create_time: f64,
    pub name: String,
    pub title: String,
    pub exe: String,
    pub ram_mb: f64,
    pub members: HashSet<AppKey>,
    pub game_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemReport {
    pub name: String,
    pub title: String,
    pub pid: i64,
    pub create_time: f64,
    pub exe: String,
    pub ram_mb: f64,
    pub member_count: usize,
    pub avail_mb: f64,
    pub avail_eff_mb: f64,
    pub floor_mb: f64,
    pub baseline_avail_mb: f64,
    pub app_threshold_mb: f64,
    pub sustained_s: f64,
    pub reason: &'static str,
    pub members: HashSet<AppKey>,
    pub strata_mb: Option<f64>,
    pub strata_peak_mb: Option<f64>,
}

impl MemReport {
    pub fn why(&self) -> String {
        if self.reason == "evicted" {
            return format!(
                "Strata's memory in RAM fell to {:.0} MB (peak {:.0}) with {:.0} MB available for {:.0} s; \
                 largest new app: {} ({:.0} MB)",
                self.strata_mb.unwrap_or(0.0),
                self.strata_peak_mb.unwrap_or(0.0),
                self.avail_mb,
                self.sustained_s,
                self.title,
                self.ram_mb
            );
        }
        format!(
            "{} uses {:.0} MB (>= {:.0}) and available RAM is {:.0} MB (< floor {:.0}; {:.0} MB raw, {:.0} MB when \
             Strata was ready) for {:.0} s",
            self.title,
            self.ram_mb,
            self.app_threshold_mb,
            self.avail_eff_mb,
            self.floor_mb,
            self.avail_mb,
            self.baseline_avail_mb,
            self.sustained_s
        )
    }
}

/// Per-arm state; a new one (re-arm) forgets every report and timer.
#[derive(Debug, Clone, PartialEq)]
pub struct MemState {
    pub arm_time: f64,
    pub baseline_avail_mb: Option<f64>,
    pub baseline_strata_mb: Option<f64>,
    pub peak_strata_mb: Option<f64>,
    pub evict_since: Option<f64>,
    pub evict_last: Option<f64>,
    pub evict_reported: bool,
    pub since: HashMap<AppKey, f64>,
    pub last_seen: HashMap<AppKey, f64>,
    pub reported: HashSet<AppKey>,
    pub reported_members: HashSet<AppKey>,
}

impl MemState {
    pub fn new(arm_time: f64) -> Self {
        Self {
            arm_time,
            baseline_avail_mb: None,
            baseline_strata_mb: None,
            peak_strata_mb: None,
            evict_since: None,
            evict_last: None,
            evict_reported: false,
            since: HashMap::new(),
            last_seen: HashMap::new(),
            reported: HashSet::new(),
            reported_members: HashSet::new(),
        }
    }

    fn mark_reported(&mut self, a: &AppView) {
        self.reported.insert(a.key);
        self.reported_members.extend(a.members.iter().copied());
        self.since.remove(&a.key);
        self.last_seen.remove(&a.key);
    }
}

/// Mark (in place) every app that is the same app as one already reported (same root, or sharing a process with
/// it) or that contains a game the folder watcher already reported; returns those apps.
pub fn absorb_reported<'a>(state: &mut MemState, apps: &'a [AppView], claimed: &dyn Fn(&str) -> bool) -> Vec<&'a AppView> {
    let mut out = Vec::new();
    for a in apps {
        if state.reported.contains(&a.key)
            || !a.members.is_disjoint(&state.reported_members)
            || a.game_keys.iter().any(|k| claimed(k))
        {
            state.mark_reported(a);
            out.push(a);
        }
    }
    out
}

/// The figures of one observation.
#[derive(Debug, Clone, Copy)]
pub struct MemObs {
    pub now: f64,
    pub avail_mb: f64,
    pub total_mb: f64,
    pub strata_mb: Option<f64>,
    pub engine_private_mb: Option<f64>,
}

/// Which apps to report now: (reports, new state); never changes `state`. The first call after arm only records
/// the baseline. See the module docs for the two rules.
pub fn decide(
    state: &MemState,
    apps: &[AppView],
    obs: MemObs,
    cfg: &MemConfig,
    claimed: &dyn Fn(&str) -> bool,
    max_gap_s: f64,
) -> (Vec<MemReport>, MemState) {
    let mut st = state.clone();
    let now = obs.now;
    let resident = if obs.engine_private_mb.is_none() { obs.strata_mb } else { obs.engine_private_mb };
    let Some(baseline_avail) = st.baseline_avail_mb else {
        st.baseline_avail_mb = Some(obs.avail_mb);
        st.baseline_strata_mb = obs.strata_mb;
        st.peak_strata_mb = resident;
        return (vec![], st);
    };
    absorb_reported(&mut st, apps, claimed);
    let mut reports = decide_evicted(&mut st, apps, now, obs.avail_mb, cfg, resident, max_gap_s);
    let mut eff = obs.avail_mb;
    if let (Some(s), Some(b)) = (obs.strata_mb, st.baseline_strata_mb) {
        eff += 0.0_f64.max(s - b);
    }
    let flo = floor_mb(baseline_avail, obs.total_mb, cfg);
    let pressure = eff < flo;
    let mut present: HashSet<AppKey> = HashSet::new();
    let mut order: Vec<&AppView> = apps.iter().collect();
    order.sort_by(|x, y| {
        x.create_time.partial_cmp(&y.create_time).unwrap_or(std::cmp::Ordering::Equal).then(x.pid.cmp(&y.pid))
    });
    for a in order {
        present.insert(a.key);
        if st.reported.contains(&a.key) {
            continue;
        }
        let hot = pressure && a.create_time > st.arm_time && a.ram_mb >= cfg.app_mb;
        if !hot {
            st.since.remove(&a.key);
            st.last_seen.remove(&a.key);
            continue;
        }
        let restart = match (st.since.contains_key(&a.key), st.last_seen.get(&a.key)) {
            (true, Some(&last)) => now - last > max_gap_s || now < last,
            _ => true,
        };
        if restart {
            st.since.insert(a.key, now);
        }
        st.last_seen.insert(a.key, now);
        let held = now - st.since[&a.key];
        if held + 1e-6 >= cfg.sustain_s {
            reports.push(MemReport {
                name: a.name.clone(),
                title: a.title.clone(),
                pid: a.pid,
                create_time: a.create_time,
                exe: a.exe.clone(),
                ram_mb: py_round(a.ram_mb, 1),
                member_count: a.members.len(),
                avail_mb: py_round(obs.avail_mb, 1),
                avail_eff_mb: py_round(eff, 1),
                floor_mb: py_round(flo, 1),
                baseline_avail_mb: py_round(baseline_avail, 1),
                app_threshold_mb: cfg.app_mb,
                sustained_s: py_round(held, 1),
                reason: "pressure",
                members: a.members.clone(),
                strata_mb: None,
                strata_peak_mb: None,
            });
            st.mark_reported(a);
        }
    }
    let gone: Vec<AppKey> = st.since.keys().filter(|k| !present.contains(k)).copied().collect();
    for k in gone {
        st.since.remove(&k);
        st.last_seen.remove(&k);
    }
    (reports, st)
}

fn decide_evicted(
    st: &mut MemState,
    apps: &[AppView],
    now: f64,
    avail_mb: f64,
    cfg: &MemConfig,
    strata_mb: Option<f64>,
    max_gap_s: f64,
) -> Vec<MemReport> {
    let cur = match strata_mb {
        Some(c) if !st.evict_reported => c,
        _ => {
            st.evict_since = None;
            st.evict_last = None;
            return vec![];
        }
    };
    let peak = cur.max(st.peak_strata_mb.unwrap_or(0.0));
    st.peak_strata_mb = Some(peak);
    let lost = peak - cur;
    let base_avail = st.baseline_avail_mb.unwrap_or(0.0);
    let out_of_ram = peak >= EVICT_MIN_PEAK_MB
        && cur < peak * cfg.evict_pct / 100.0
        && avail_mb < base_avail + lost * EVICT_RETURNED_SHARE;
    if !out_of_ram {
        st.evict_since = None;
        st.evict_last = None;
        return vec![];
    }
    let restart = match (st.evict_since, st.evict_last) {
        (Some(_), Some(last)) => now - last > max_gap_s || now < last,
        _ => true,
    };
    if restart {
        st.evict_since = Some(now);
    }
    st.evict_last = Some(now);
    let held = now - st.evict_since.expect("set above");
    if held + 1e-6 < cfg.evict_sustain_s {
        return vec![];
    }
    // the largest new app; ties: the later started, then the lower pid... as Python's max() over
    // (ram_mb, -create_time, -pid) keeps the first of equal keys
    let mut best: Option<&AppView> = None;
    for a in apps {
        if st.reported.contains(&a.key) || a.create_time <= st.arm_time || a.ram_mb < cfg.evict_app_mb {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => (a.ram_mb, -a.create_time, -a.pid) > (b.ram_mb, -b.create_time, -b.pid),
        };
        if better {
            best = Some(a);
        }
    }
    let Some(a) = best else { return vec![] };
    st.evict_reported = true;
    st.mark_reported(a);
    vec![MemReport {
        name: a.name.clone(),
        title: a.title.clone(),
        pid: a.pid,
        create_time: a.create_time,
        exe: a.exe.clone(),
        ram_mb: py_round(a.ram_mb, 1),
        member_count: a.members.len(),
        avail_mb: py_round(avail_mb, 1),
        avail_eff_mb: py_round(avail_mb, 1),
        floor_mb: 0.0,
        baseline_avail_mb: py_round(base_avail, 1),
        app_threshold_mb: cfg.evict_app_mb,
        sustained_s: py_round(held, 1),
        reason: "evicted",
        members: a.members.clone(),
        strata_mb: Some(py_round(cur, 1)),
        strata_peak_mb: Some(py_round(peak, 1)),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: f64 = 1024.0;

    fn app(pid: i64, ct: f64, ram_gb: f64) -> AppView {
        AppView {
            key: AppKey(pid, ct),
            pid,
            create_time: ct,
            name: format!("app{pid}.exe"),
            title: format!("App{pid}"),
            exe: format!(r"c:\apps\app{pid}.exe"),
            ram_mb: ram_gb * GB,
            members: [AppKey(pid, ct), AppKey(pid + 1000, ct + 1.0)].into(),
            game_keys: vec![],
        }
    }

    fn obs(now: f64, avail_gb: f64, strata_gb: Option<f64>) -> MemObs {
        MemObs { now, avail_mb: avail_gb * GB, total_mb: 64.0 * GB, strata_mb: strata_gb.map(|g| g * GB), engine_private_mb: None }
    }

    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn pressure_after_sustain_once() {
        let cfg = MemConfig::default();
        let st = MemState::new(100.0);
        let (r, mut st) = decide(&st, &[], obs(0.0, 20.0, Some(40.0)), &cfg, &none, MAX_GAP_S);
        assert!(r.is_empty() && st.baseline_avail_mb == Some(20.0 * GB));
        let apps = [app(1, 200.0, 8.0), app(2, 50.0, 9.0)]; // app 2 ran before the arm: never
        let mut fired = vec![];
        for i in 1..10 {
            let (r, n) = decide(&st, &apps, obs(i as f64 * 3.0, 2.0, Some(40.0)), &cfg, &none, MAX_GAP_S);
            st = n;
            fired.extend(r.into_iter().map(|x| (i, x.pid, x.reason)));
        }
        assert_eq!(fired, [(6, 1, "pressure")]); // 3 s .. 18 s = 15 s
        assert!(st.reported.contains(&AppKey(1, 200.0)) && st.since.is_empty());
    }

    #[test]
    fn eviction_names_largest_new_app() {
        let cfg = MemConfig::default();
        let (_, mut st) = decide(&MemState::new(100.0), &[], obs(0.0, 10.0, Some(45.0)), &cfg, &none, MAX_GAP_S);
        let apps = [app(1, 200.0, 1.0), app(2, 300.0, 3.0), app(3, 50.0, 30.0)];
        let mut fired = vec![];
        for i in 1..6 {
            let (r, n) = decide(&st, &apps, obs(i as f64 * 3.0, 9.0, Some(10.0)), &cfg, &none, MAX_GAP_S);
            st = n;
            fired.extend(r.into_iter().map(|x| (i, x.pid, x.reason, x.why())));
        }
        assert_eq!(fired.len(), 1);
        assert_eq!((fired[0].0, fired[0].1, fired[0].2), (3, 2, "evicted"));
        assert!(fired[0].3.starts_with("Strata's memory in RAM fell to 10240 MB (peak 46080) with 9216 MB available"));
        // an unload gives its memory back: no eviction
        let (_, st) = decide(&MemState::new(100.0), &[], obs(0.0, 10.0, Some(45.0)), &cfg, &none, MAX_GAP_S);
        let (r, st) = decide(&st, &apps, obs(3.0, 40.0, Some(1.0)), &cfg, &none, MAX_GAP_S);
        let (r2, _) = decide(&st, &apps, obs(9.0, 40.0, Some(1.0)), &cfg, &none, MAX_GAP_S);
        assert!(r.is_empty() && r2.is_empty());
    }

    #[test]
    fn absorbed_and_floor() {
        let mut st = MemState::new(0.0);
        st.reported_members.insert(AppKey(1001, 201.0));
        let mut g = app(5, 10.0, 1.0);
        g.game_keys = vec!["c:\\games\\x".into()];
        let apps = [app(1, 200.0, 8.0), g, app(7, 10.0, 1.0)];
        let claimed = |k: &str| k == "c:\\games\\x";
        let out: Vec<i64> = absorb_reported(&mut st, &apps, &claimed).iter().map(|a| a.pid).collect();
        assert_eq!(out, [1, 5]);
        let cfg = MemConfig::default();
        assert_eq!(floor_mb(20.0 * GB, 64.0 * GB, &cfg), 64.0 * GB * 0.06);
        assert_eq!(floor_mb(4.0 * GB, 0.0, &cfg), 2.0 * GB);
        assert_eq!(floor_mb(-5.0, 64.0, &cfg), 0.0);
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::json;

    fn key(v: &Value) -> AppKey {
        AppKey(v[0].as_i64().unwrap(), v[1].as_f64().unwrap())
    }

    fn keys<'a>(it: impl Iterator<Item = &'a AppKey>) -> Value {
        let mut v: Vec<(i64, f64)> = it.map(|k| (k.0, k.1)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        json!(v)
    }

    fn timers(m: &HashMap<AppKey, f64>) -> Value {
        let mut v: Vec<(i64, f64, f64)> = m.iter().map(|(k, t)| (k.0, k.1, *t)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        json!(v)
    }

    /// A pool entry of the run with this step's RAM figure (names as the generator builds them).
    fn app(p: &Value, ram: f64) -> AppView {
        let pid = p["pid"].as_i64().unwrap();
        let ct = p["ct"].as_f64().unwrap();
        AppView {
            key: AppKey(pid, ct),
            pid,
            create_time: ct,
            name: format!("app{pid}.exe"),
            title: format!("App {pid}"),
            exe: format!("c:\\apps\\app{pid}.exe"),
            ram_mb: ram,
            members: p["members"].as_array().unwrap().iter().map(key).collect(),
            game_keys: p["games"].as_array().unwrap().iter().map(|g| g.as_str().unwrap().to_string()).collect(),
        }
    }

    #[test]
    fn parity_with_python() {
        let g = load("mem_watch");
        for c in g["config"].as_array().unwrap() {
            let m = MemConfig::from_config(&c[0]);
            let got = json!([m.app_mb, m.sustain_s, m.floor_baseline_pct, m.floor_total_pct, m.evict_pct,
                             m.evict_sustain_s, m.evict_app_mb]);
            assert_eq!(got, c[1], "config {}", c[0]);
        }
        for run in g["runs"].as_array().unwrap() {
            let cfg = MemConfig::from_config(&run["cfg"]);
            let claimed_keys: Vec<String> =
                run["claimed"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            let claimed = |k: &str| claimed_keys.iter().any(|c| c == k);
            let gap = run["gap"].as_f64().unwrap();
            let mut st = MemState::new(run["arm"].as_f64().unwrap());
            for o in run["steps"].as_array().unwrap() {
                let pool = run["pool"].as_array().unwrap();
                let apps: Vec<AppView> = o["apps"].as_array().unwrap().iter()
                    .map(|x| app(&pool[x[0].as_u64().unwrap() as usize], x[1].as_f64().unwrap())).collect();
                let ob = MemObs {
                    now: o["now"].as_f64().unwrap(),
                    avail_mb: o["avail"].as_f64().unwrap(),
                    total_mb: o["total"].as_f64().unwrap(),
                    strata_mb: o["strata"].as_f64(),
                    engine_private_mb: o["private"].as_f64(),
                };
                let (reps, n) = decide(&st, &apps, ob, &cfg, &claimed, gap);
                let reps: Vec<Value> = reps.iter().map(|r| json!([r.name, r.title, r.pid, r.create_time, r.exe,
                    r.ram_mb, r.member_count, r.avail_mb, r.avail_eff_mb, r.floor_mb, r.baseline_avail_mb,
                    r.app_threshold_mb, r.sustained_s, r.reason, keys(r.members.iter()), r.strata_mb,
                    r.strata_peak_mb, r.why()])).collect();
                let state = json!([n.baseline_avail_mb, n.baseline_strata_mb, n.peak_strata_mb, n.evict_since,
                    n.evict_last, n.evict_reported, timers(&n.since), timers(&n.last_seen), keys(n.reported.iter()),
                    keys(n.reported_members.iter())]);
                assert_eq!(json!([reps, state]), o["out"], "step at {}", o["now"]);
                st = n;
            }
        }
    }
}
