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

// ------------------------------------------------------------------------------------------------ the watcher half

/// psutil vs kernel create_time of the same process
pub const CT_TOLERANCE_S: f64 = 1.0;
/// how often the protected-pids provider (the engine's own pids) is asked again
pub const PROVIDER_REFRESH_S: f64 = 30.0;
/// When the engine is not found from exe paths and provider pids alone, the command lines of these processes are
/// read (Strata's server runs as "python serve\server.py"): a few cached reads, never a read of every process.
pub const CMDLINE_CANDIDATES: &[&str] = &["python", "pythonw", "py"];
pub const CMDLINE_READS_PER_PASS: usize = 8;
const MB: f64 = 1024.0 * 1024.0;

use crate::detector::{self, App, GraphContext, ProcInfo, TREE_PROTECTED};
use crate::game_watch::{Source, WProc, install_of};
use std::collections::BTreeMap;

impl Source for MemReport {
    fn pid_ct(&self) -> Option<(u32, f64)> {
        u32::try_from(self.pid).ok().map(|p| (p, self.create_time))
    }
    fn members(&self) -> Vec<(u32, f64)> {
        self.members.iter().filter_map(|k| u32::try_from(k.0).ok().map(|p| (p, k.1))).collect()
    }
    fn exe(&self) -> Option<&str> {
        Some(&self.exe)
    }
}

/// What the memory check reads from the PC and the app on each pass (fakes in tests).
pub struct MemEnv<'a> {
    pub cfg: &'a Value,
    pub self_pid: u32,
    pub system_root: &'a str,
    pub cwd: &'a str,
    /// the engine's own sweep-protection rule; None = the built-in Strata rule
    pub engine_protects: Option<&'a dyn Fn(&ProcInfo) -> bool>,
    /// the supervisor's protected pids (the engine's own); None = the provider failed (the last answer is kept)
    pub protected_pids: &'a dyn Fn() -> Option<HashSet<u32>>,
    /// one process's command line (only handed to the engine's rule: never logged, never run); None = unreadable
    pub read_cmdline: &'a dyn Fn(u32) -> Option<Vec<String>>,
    /// (available MB, total MB); None = unreadable
    pub avail: &'a dyn Fn() -> Option<(f64, f64)>,
    /// monotonic seconds (provider refresh)
    pub now_mono: f64,
}

/// The detector's engine rule: env's engine_protects, else serve\server.py in the cmdline / exe under strata_dir.
fn engine_owned(info: &ProcInfo, ctx: &GraphContext) -> bool {
    match ctx.engine_protects {
        Some(f) => f(info),
        None => {
            detector::is_strata_server_cmdline(info.cmdline.as_deref())
                || detector::under_dir(info.exe.as_deref(), &ctx.strata_dir, &ctx.cwd)
        }
    }
}

/// Pids of the engine's own processes (+ provider pids, + descendants); None when none is found.
pub fn engine_tree(procs: &BTreeMap<u32, ProcInfo>, ctx: &GraphContext) -> Option<HashSet<u32>> {
    let mut seeds: HashSet<u32> = procs.iter().filter(|(_, i)| engine_owned(i, ctx)).map(|(p, _)| *p).collect();
    seeds.extend(ctx.extra_hard_pids.iter().filter(|p| procs.contains_key(p)));
    if seeds.is_empty() {
        return None;
    }
    Some(detector::tree_of(procs, &seeds))
}

/// Private working set (MB) of these processes from the snapshot; None when there is no tree.
pub fn private_mb(tree: Option<&HashSet<u32>>, procs: &[WProc]) -> Option<f64> {
    let tree = tree?;
    Some(procs.iter().filter(|p| tree.contains(&p.pid)).map(|p| p.wset_private as f64).sum::<f64>() / MB)
}

/// detector.build_apps() without windows and GPU data, as AppViews (only unprotected apps exist here).
pub fn group_apps(procs: &BTreeMap<u32, ProcInfo>, ctx: &GraphContext) -> Vec<AppView> {
    detector::build_apps(procs, ctx).into_iter().map(|a| view_of(&a, procs, ctx)).collect()
}

fn view_of(a: &App, procs: &BTreeMap<u32, ProcInfo>, ctx: &GraphContext) -> AppView {
    let mut members = HashSet::new();
    let mut gkeys: Vec<String> = Vec::new();
    for m in &a.member_pids {
        let Some(info) = procs.get(m) else { continue };
        let Some(ct) = info.create_time else { continue };
        members.insert(AppKey(i64::from(*m), ct));
        if let Some((k, _)) = install_of(info.exe.as_deref(), &ctx.game_dirs, &ctx.cwd)
            && !gkeys.contains(&k)
        {
            gkeys.push(k);
        }
    }
    let root = (!a.exe.is_empty()).then(|| install_of(Some(&a.exe), &ctx.game_dirs, &ctx.cwd)).flatten();
    let stem = if a.name.to_lowercase().ends_with(".exe") {
        crate::ntpath::splitext(&a.name).0.to_string()
    } else {
        a.name.clone()
    };
    let title = root.map(|r| r.1).unwrap_or(stem);
    AppView {
        key: AppKey(i64::from(a.pid), a.create_time),
        pid: i64::from(a.pid),
        create_time: a.create_time,
        name: a.name.clone(),
        title: if title.is_empty() { a.name.clone() } else { title },
        exe: a.exe.clone(),
        ram_mb: a.ram_mb,
        members,
        game_keys: gkeys,
    }
}

/// What one pass grouped (between begin and decide).
#[derive(Debug, Clone)]
struct Pass {
    generation: u64,
    apps: Vec<AppView>,
    strata_mb: Option<f64>,
    private_mb: Option<f64>,
}

/// The memory check as a co-scanner of the game watcher's pass (`MemWatcher` in Python, without a thread).
#[derive(Debug, Default)]
pub struct MemWatcher {
    armed: bool,
    generation: u64,
    state: Option<MemState>,
    /// reports the app dropped undelivered: re-reportable at the next decide
    forget: Vec<MemReport>,
    given_baseline: Option<f64>,
    pass: Option<Pass>,
    provider_pids: HashSet<u32>,
    provider_at: Option<f64>,
    /// (pid, create_time bits) -> cmdline read
    cmdlines: HashMap<(u32, u64), Option<Vec<String>>>,
    pub engine_missing: bool,
    pub last_floor_mb: Option<f64>,
    pub last_avail_mb: Option<f64>,
    pub scans: u64,
}

impl MemWatcher {
    pub fn armed(&self) -> bool {
        self.armed
    }

    pub fn baseline_avail_mb(&self) -> Option<f64> {
        self.state.as_ref().and_then(|s| s.baseline_avail_mb)
    }

    /// The engine is ready: watch apps started from now on (`now_wall`: Unix seconds, compared with create times).
    /// baseline None = measure on the next pass. The caller also tells the game watcher (co_armed).
    pub fn arm(&mut self, baseline_avail_mb: Option<f64>, now_wall: f64) {
        self.generation += 1;
        self.armed = true;
        self.state = Some(MemState::new(now_wall));
        self.forget.clear();
        self.given_baseline = baseline_avail_mb.filter(|b| b.is_finite() && *b >= 0.0);
        self.pass = None;
        self.provider_at = None;
        self.engine_missing = false;
    }

    pub fn disarm(&mut self) {
        self.generation += 1;
        self.armed = false;
        self.state = None;
        self.forget.clear();
        self.pass = None;
    }

    /// The app dropped this report without acting on it: its app (and, for an eviction, the eviction rule) is
    /// reportable again this arm, once the condition has held for the sustain time again.
    pub fn forget(&mut self, report: &MemReport) {
        if self.armed {
            self.forget.push(report.clone());
        }
    }

    fn extra_pids(&mut self, env: &MemEnv) -> HashSet<u32> {
        if self.provider_at.is_none_or(|at| env.now_mono - at >= PROVIDER_REFRESH_S || env.now_mono < at) {
            self.provider_at = Some(env.now_mono);
            if let Some(p) = (env.protected_pids)() {
                self.provider_pids = p; // a failing provider keeps the last answer, as in Python
            }
        }
        self.provider_pids.clone()
    }

    /// Group the shared snapshot into apps. Returns the game installs of apps already reported, which the caller
    /// claims BEFORE the game check of this pass runs, so the folder watcher never reports a game inside an app
    /// reported here.
    pub fn begin(&mut self, procs: &[WProc], env: &MemEnv, claimed: &HashSet<String>) -> Vec<String> {
        let generation = self.generation;
        let Some(st) = self.state.as_ref().filter(|_| self.armed).cloned() else { return Vec::new() };
        let ours = procs.iter().find(|p| p.pid == env.self_pid).and_then(|p| p.session_id);
        let sessions: HashMap<u32, Option<u32>> = procs.iter().map(|p| (p.pid, p.session_id)).collect();
        let session_ok = move |pid: u32| ours.is_some() && sessions.get(&pid).copied().flatten() == ours;
        let mut pinfos: BTreeMap<u32, ProcInfo> = procs
            .iter()
            .map(|p| {
                let info = ProcInfo {
                    pid: p.pid,
                    name: p.name.clone(),
                    exe: p.exe.clone(),
                    ppid: p.ppid,
                    create_time: p.create_time,
                    rss: p.wset,
                    cmdline: None,
                };
                (p.pid, info)
            })
            .collect();
        let extra = self.extra_pids(env);
        let ctx = graph_context(env, extra, &session_ok);
        let mut tree = engine_tree(&pinfos, &ctx);
        if tree.is_none() && self.with_cmdlines(&mut pinfos, env) {
            tree = engine_tree(&pinfos, &ctx);
        }
        self.engine_missing = tree.is_none();
        let apps = group_apps(&pinfos, &ctx);
        let smb = tree.as_ref().map(|t| t.iter().filter_map(|p| pinfos.get(p)).map(|i| i.rss as f64).sum::<f64>() / MB);
        let pmb = private_mb(tree.as_ref(), procs);
        let mut probe = st;
        let mut keys = Vec::new();
        for a in absorb_reported(&mut probe, &apps, &|k| claimed.contains(k)) {
            keys.extend(a.game_keys.iter().cloned());
        }
        self.pass = Some(Pass { generation, apps, strata_mb: smb, private_mb: pmb });
        keys
    }

    /// Fill in the command lines of the CMDLINE_CANDIDATES processes (cached per (pid, create_time), at most
    /// CMDLINE_READS_PER_PASS new reads per pass). True when something was added.
    fn with_cmdlines(&mut self, pinfos: &mut BTreeMap<u32, ProcInfo>, env: &MemEnv) -> bool {
        let mut reads = 0;
        let mut added = false;
        let mut live = HashSet::new();
        for (pid, info) in pinfos.iter_mut() {
            let Some(ct) = info.create_time else { continue };
            if info.cmdline.is_some() || !CMDLINE_CANDIDATES.contains(&info.nname().as_str()) {
                continue;
            }
            let key = (*pid, ct.to_bits());
            live.insert(key);
            if let std::collections::hash_map::Entry::Vacant(e) = self.cmdlines.entry(key) {
                if reads >= CMDLINE_READS_PER_PASS {
                    continue;
                }
                reads += 1;
                e.insert((env.read_cmdline)(*pid));
            }
            if let Some(Some(cmd)) = self.cmdlines.get(&key).filter(|c| c.as_ref().is_some_and(|v| !v.is_empty())) {
                info.cmdline = Some(cmd.clone());
                added = true;
            }
        }
        self.cmdlines.retain(|k, _| live.contains(k)); // processes gone: forget their command lines
        added
    }

    /// Run the pure decision on the apps from begin (after the game check claimed its games). Returns the reports
    /// and the game installs of the reported apps (the caller claims them).
    pub fn decide(&mut self, now: f64, env: &MemEnv, claimed: &HashSet<String>) -> (Vec<MemReport>, Vec<String>) {
        let p = self.pass.take();
        if !self.forget.is_empty()
            && let Some(st) = self.state.as_mut()
        {
            for r in self.forget.drain(..) {
                st.reported.remove(&AppKey(r.pid, r.create_time));
                for m in &r.members {
                    st.reported_members.remove(m);
                }
                if r.reason == "evicted" {
                    st.evict_reported = false;
                    st.evict_since = None;
                }
            }
        }
        self.forget.clear();
        let (Some(p), Some(mut st)) = (p, self.state.clone()) else { return (Vec::new(), Vec::new()) };
        if p.generation != self.generation || !self.armed {
            return (Vec::new(), Vec::new());
        }
        if st.baseline_avail_mb.is_none()
            && let Some(b) = self.given_baseline
        {
            st.baseline_avail_mb = Some(b);
            st.baseline_strata_mb = p.strata_mb;
        }
        let Some((avail, total)) = (env.avail)() else { return (Vec::new(), Vec::new()) };
        let mc = MemConfig::from_config(env.cfg);
        let obs =
            MemObs { now, avail_mb: avail, total_mb: total, strata_mb: p.strata_mb, engine_private_mb: p.private_mb };
        let (reports, new) = decide(&st, &p.apps, obs, &mc, &|k| claimed.contains(k), MAX_GAP_S);
        self.last_avail_mb = Some(avail);
        self.last_floor_mb = Some(floor_mb(new.baseline_avail_mb.unwrap_or(0.0), total, &mc));
        self.state = Some(new);
        self.scans += 1;
        let mut keys = Vec::new();
        for r in &reports {
            if let Some(a) = p.apps.iter().find(|a| a.key == AppKey(r.pid, r.create_time)) {
                keys.extend(a.game_keys.iter().cloned());
            }
        }
        (reports, keys)
    }
}

/// The GraphContext the detector builds (whitelist included), minus windows and GPU data.
fn graph_context<'a>(env: &'a MemEnv, extra: HashSet<u32>, session_ok: &'a dyn Fn(u32) -> bool) -> GraphContext<'a> {
    let c = env.cfg;
    let f = |key: &str, d: f64| c.get(key).and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(d);
    let names = |key: &str| -> Vec<String> {
        match c.get(key) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from)
                .collect(),
            _ => Vec::new(),
        }
    };
    let mut tree: HashSet<String> = TREE_PROTECTED.iter().map(|s| s.to_string()).collect();
    tree.extend(names("user_whitelist").iter().map(|n| detector::norm(n)));
    GraphContext {
        self_pid: Some(env.self_pid),
        extra_hard_pids: extra,
        tree_protected: tree,
        strata_dir: c.get("strata_dir").and_then(Value::as_str).unwrap_or("").into(),
        system_root: env.system_root.into(),
        game_dirs: names("game_dirs"),
        min_ram_mb: f("min_ram_mb", 250.0),
        min_vram_mb: f("min_vram_mb", 200.0),
        min_game_ram_mb: f("min_game_ram_mb", 50.0),
        game_exclude: names("game_exclude").iter().map(|n| detector::norm(n)).collect(),
        session_ok,
        engine_protects: env.engine_protects,
        cwd: env.cwd.into(),
        ..Default::default()
    }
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

#[cfg(test)]
mod watcher {
    //! tests/test_mem_watch.py sections 4d (engine by command line) and 7 (one shared pass), on fakes.
    use super::*;
    use crate::game_watch::{GameStart, GameWatcher};
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    const NOW: f64 = 1_000_000.0;
    const ARM: f64 = NOW - 100.0;
    const TOTAL: f64 = 65536.0;
    const SELF: u32 = 20;
    const SR: &str = r"C:\Windows";
    const STEAM: &str = r"D:\Games\steamapps\common";
    /// the monotonic clock has its own origin: timers must never mix it with wall time
    const MONO: f64 = -987_000.0;

    fn row(pid: u32, name: &str, exe: &str, ct: f64, mb: f64, private: f64) -> WProc {
        WProc {
            pid,
            name: name.into(),
            exe: Some(exe.into()),
            create_time: Some(ct),
            ppid: Some(10),
            session_id: Some(1),
            wset: (mb * MB) as u64,
            wset_private: (private * MB) as u64,
            dead: false,
        }
    }

    fn base() -> Vec<WProc> {
        let mut e = row(10, "explorer.exe", &format!(r"{SR}\explorer.exe"), ARM - 5000.0, 100.0, 50.0);
        e.ppid = Some(0);
        vec![e, row(SELF, "AgentStart.exe", r"C:\Apps\AgentStart\AgentStart.exe", ARM - 300.0, 100.0, 50.0)]
    }

    fn cfg() -> Value {
        json!({"strata_dir": r"D:\AI\Strata", "user_whitelist": ["Chatty.exe"], "game_dirs": ["steamapps"],
               "game_exclude": ["wallpaper64.exe"], "mem_watch_sustain_s": 3})
    }

    struct Fx {
        cfg: Value,
        avail: Cell<f64>,
        reads: RefCell<Vec<u32>>,
        cmd: Option<Vec<String>>,
    }

    impl Fx {
        fn new(cfg: Value) -> Self {
            Self { cfg, avail: Cell::new(9000.0), reads: RefCell::new(vec![]), cmd: None }
        }
    }

    fn with_env<R>(fx: &Fx, now_mono: f64, f: impl FnOnce(&MemEnv) -> R) -> R {
        let pp = || Some(HashSet::new());
        let rc = |pid: u32| {
            fx.reads.borrow_mut().push(pid);
            fx.cmd.clone()
        };
        let av = || Some((fx.avail.get(), TOTAL));
        let env = MemEnv {
            cfg: &fx.cfg,
            self_pid: SELF,
            system_root: SR,
            cwd: "",
            engine_protects: None,
            protected_pids: &pp,
            read_cmdline: &rc,
            avail: &av,
            now_mono,
        };
        f(&env)
    }

    /// One shared pass at wall time t (monotonic = t + MONO + jump).
    fn tick(gw: &mut GameWatcher, mw: &mut MemWatcher, fx: &Fx, procs: &[WProc], t: f64, jump: f64)
        -> (Vec<GameStart>, Vec<MemReport>) {
        let mono = t + MONO + jump;
        let generation = gw.generation();
        let dirs = vec!["steamapps".to_string()];
        let out = with_env(fx, mono, |env| {
            gw.tick(generation, Some(procs), &dirs, &[], t, mono, &|_| true, "", Some((mw, env)))
        });
        (out.games, out.reports)
    }

    fn big_game() -> Vec<WProc> {
        let mut v = base();
        v.push(row(500, "biggame.exe", &format!(r"{STEAM}\Big Game\bin\biggame.exe"), NOW + 1.0, 8000.0, 7000.0));
        v
    }

    #[test]
    fn shared_pass_both_orders() {
        // order A: the folder watcher reports the game first; the memory check never reports it again
        let fx = Fx::new(cfg());
        let (mut gw, mut mw) = (GameWatcher::new(3.0, 2.0, 0.0, 0.0), MemWatcher::default());
        gw.arm(NOW, false);
        mw.arm(None, NOW);
        gw.co_armed();
        tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 0.5, 0.0);
        assert_eq!(mw.baseline_avail_mb(), Some(9000.0), "memory baseline on the first pass");
        fx.avail.set(1000.0);
        let (mut games, mut reps) = (vec![], vec![]);
        for i in 0..12 {
            let (g, r) = tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 2.0 + i as f64 * 1.5, 0.0);
            games.extend(g);
            reps.extend(r);
        }
        assert_eq!(games.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), ["Big Game"]);
        assert!(reps.is_empty(), "order A: never reported again by the memory check");
        assert_eq!(gw.scans, 13);

        // order B: the memory check reports first (game watcher still waiting, min_age 10 s)
        let fx = Fx::new(cfg());
        let (mut gw, mut mw) = (GameWatcher::new(3.0, 10.0, 0.0, 0.0), MemWatcher::default());
        gw.arm(NOW, false);
        mw.arm(None, NOW);
        tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 0.5, 0.0);
        fx.avail.set(1000.0);
        let (mut games, mut reps) = (vec![], vec![]);
        for i in 0..15 {
            let (g, r) = tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 2.0 + i as f64 * 1.5, 0.0);
            games.extend(g);
            reps.extend(r);
        }
        assert_eq!(reps.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Big Game"]);
        assert!(games.is_empty(), "order B: the folder watcher stays silent for that game");
        assert_eq!((reps[0].ram_mb, reps[0].name.as_str()), (8000.0, "biggame.exe"));
    }

    #[test]
    fn monotonic_timers_and_arming() {
        // a wall-clock jump back does not restart the sustain timer (monotonic clock)
        let fx = Fx::new(cfg());
        let (mut gw, mut mw) = (GameWatcher::new(3.0, 10.0, 0.0, 0.0), MemWatcher::default());
        gw.arm(NOW, false);
        mw.arm(None, NOW);
        tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 0.5, 0.0);
        fx.avail.set(1000.0);
        let mut reps = vec![];
        reps.extend(tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 2.0, 0.0).1);
        reps.extend(tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 3.5 - 3600.0, 3600.0).1);
        reps.extend(tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 5.0 - 3600.0, 3600.0).1);
        assert_eq!(reps.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Big Game"]);

        // games not armed ("Do nothing"): the memory check still runs on the shared pass
        let fx = Fx::new(cfg());
        let (mut gw, mut mw) = (GameWatcher::new(3.0, 2.0, 0.0, 0.0), MemWatcher::default());
        mw.arm(None, NOW);
        gw.co_armed();
        tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 0.5, 0.0);
        fx.avail.set(1000.0);
        let (mut games, mut reps) = (vec![], vec![]);
        for i in 0..8 {
            let (g, r) = tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 2.0 + i as f64 * 1.5, 0.0);
            games.extend(g);
            reps.extend(r);
        }
        assert!(games.is_empty() && reps.len() == 1);
        mw.disarm();
        let n = gw.scans;
        let generation = gw.generation();
        let out = with_env(&fx, 0.0, |env| {
            gw.tick(generation, Some(&big_game()), &[], &[], NOW, 0.0, &|_| true, "", Some((&mut mw, env)))
        });
        assert!(out.delay_s == 0.0 && gw.scans == n, "both disarmed: a pass does nothing");
        // re-arm: the app (running before the new ready moment) is not reported again
        mw.arm(None, NOW + 20.0);
        let mut t = NOW + 21.0;
        for _ in 0..9 {
            reps.extend(tick(&mut gw, &mut mw, &fx, &big_game(), t, 0.0).1);
            t += 1.5;
        }
        assert_eq!(reps.len(), 1);
    }

    fn big_app() -> Vec<WProc> {
        let mut v = base();
        v.push(row(500, "Blender.exe", r"C:\Apps\Blender\Blender.exe", NOW + 1.0, 8000.0, 7000.0));
        v
    }

    /// An ordinary app (a game install stays claimed by the folder watcher, so forget cannot reopen it - as Python).
    #[test]
    fn forget_makes_it_reportable_again() {
        let big_game = big_app;
        let fx = Fx::new(cfg());
        let (mut gw, mut mw) = (GameWatcher::new(3.0, 2.0, 0.0, 0.0), MemWatcher::default());
        mw.arm(None, NOW);
        tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 0.5, 0.0);
        fx.avail.set(1000.0);
        let mut reps = vec![];
        for i in 0..6 {
            reps.extend(tick(&mut gw, &mut mw, &fx, &big_game(), NOW + 2.0 + i as f64 * 1.5, 0.0).1);
        }
        assert_eq!(reps.len(), 1);
        mw.forget(&reps[0]);
        let mut again = vec![];
        let mut times = vec![];
        for i in 0..6 {
            let t = NOW + 12.0 + i as f64 * 1.5;
            let r = tick(&mut gw, &mut mw, &fx, &big_game(), t, 0.0).1;
            times.extend(r.iter().map(|_| t));
            again.extend(r);
        }
        assert_eq!(again.len(), 1, "reported fresh after the sustain time, once");
        assert!(times[0] >= NOW + 12.0 + 3.0, "the condition held for the sustain time again");
        mw.disarm();
        mw.forget(&again[0]);
        assert!(mw.forget.is_empty(), "nothing to forget while disarmed");
    }

    #[test]
    fn engine_by_cmdline_and_read_limit() {
        let mut fx = Fx::new(json!({"strata_dir": ""}));
        fx.cmd = Some(vec!["python.exe".into(), r"serve\server.py".into(), "--port".into(), "8080".into()]);
        let mut snap = base();
        snap.push(row(610, "python.exe", r"C:\Py\python.exe", ARM - 200.0, 30000.0, 29000.0));
        let mut mw = MemWatcher::default();
        mw.arm(None, NOW);
        with_env(&fx, 0.0, |env| mw.begin(&snap, env, &HashSet::new()));
        let p = mw.pass.clone().unwrap();
        assert!((p.strata_mb.unwrap() - 30000.0).abs() < 1.0 && (p.private_mb.unwrap() - 29000.0).abs() < 1.0);
        assert!(!mw.engine_missing);
        for i in 0..3 {
            with_env(&fx, 3.0 * i as f64, |env| {
                mw.begin(&snap, env, &HashSet::new());
                mw.decide(3.0 * i as f64, env, &HashSet::new())
            });
        }
        assert_eq!(fx.reads.borrow().len(), 1, "read once per process, then cached");

        let mut fx2 = Fx::new(json!({"strata_dir": ""}));
        fx2.cmd = None;
        let mut snap2 = base();
        for i in 0..12 {
            snap2.push(row(700 + i, "python.exe", &format!(r"C:\Tools\t{i}\python.exe"), ARM - 50.0, 10.0, 5.0));
        }
        let mut mw2 = MemWatcher::default();
        mw2.arm(None, NOW);
        with_env(&fx2, 0.0, |env| mw2.begin(&snap2, env, &HashSet::new()));
        assert_eq!(fx2.reads.borrow().len(), CMDLINE_READS_PER_PASS);
        with_env(&fx2, 3.0, |env| mw2.begin(&snap2, env, &HashSet::new()));
        with_env(&fx2, 6.0, |env| mw2.begin(&snap2, env, &HashSet::new()));
        assert_eq!(fx2.reads.borrow().len(), 12, "the rest on later passes, each once");
        assert!(mw2.engine_missing);
    }

    #[test]
    fn engine_tree_provider_and_private() {
        let procs: BTreeMap<u32, ProcInfo> = [
            ProcInfo { pid: 10, name: "explorer.exe".into(), ppid: None, create_time: Some(1.0), ..Default::default() },
            ProcInfo { pid: 30, name: "llama-server.exe".into(), exe: Some(r"C:\L\llama-server.exe".into()),
                       ppid: Some(10), create_time: Some(2.0), rss: 4 << 30, ..Default::default() },
            ProcInfo { pid: 31, name: "helper.exe".into(), ppid: Some(30), create_time: Some(3.0), rss: 1 << 30,
                       ..Default::default() },
            ProcInfo { pid: 32, name: "late.exe".into(), ppid: Some(30), create_time: Some(1.5), ..Default::default() },
        ]
        .into_iter()
        .map(|p| (p.pid, p))
        .collect();
        let ok = |_: u32| true;
        let ctx = GraphContext { session_ok: &ok, ..Default::default() };
        assert_eq!(engine_tree(&procs, &ctx), None, "no rule matches, no provider pids");
        let ctx = GraphContext { session_ok: &ok, extra_hard_pids: [30, 999].into(), ..Default::default() };
        assert_eq!(engine_tree(&procs, &ctx), Some([30, 31].into()), "provider pid + descendants (create-time rule)");
        let rows = vec![
            WProc { pid: 30, wset_private: 2 << 20, ..Default::default() },
            WProc { pid: 31, wset_private: 1 << 20, ..Default::default() },
            WProc { pid: 10, wset_private: 9 << 20, ..Default::default() },
        ];
        assert_eq!(private_mb(Some(&[30, 31].into()), &rows), Some(3.0));
        assert_eq!(private_mb(None, &rows), None);
    }

    #[test]
    fn garbage_config_never_breaks_the_pass() {
        let fx = Fx::new(json!({"mem_watch_app_mb": "lots", "mem_watch_sustain_s": null, "user_whitelist": 5,
                                "game_dirs": "steamapps"}));
        let mut mw = MemWatcher::default();
        mw.arm(None, NOW);
        let snap = vec![row(1, "x.exe", r"C:\x.exe", NOW, 1.0, 1.0)];
        let r = with_env(&fx, 0.0, |env| {
            mw.begin(&snap, env, &HashSet::new());
            mw.decide(0.0, env, &HashSet::new())
        });
        assert!(r.0.is_empty());
    }
}
