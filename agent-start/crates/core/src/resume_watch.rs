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

// ------------------------------------------------------------------------------------------------ targets, is_running

use crate::detector::{norm, norm_path, under_dir};
use crate::game_watch::{GameStart, WProc, exclusions, game_procs, install_of};
use crate::mem_watch::MemReport;
use std::collections::HashMap;

pub const INTERVAL_S: f64 = 5.0;
pub const CT_TOLERANCE_S: f64 = 1.0;
/// parent links followed when looking for a recorded member
pub const MAX_ANCESTRY: usize = 32;
/// Shared host programs: many unrelated apps run as one of these. An app target whose exe is one of these (or lives
/// under %SystemRoot%) is NOT "running again" because some process has the same exe: only its own recorded
/// processes, or a process started by one of them, count.
pub const SHARED_HOST_EXES: &[&str] = &[
    "java", "javaw", "javaws", "python", "pythonw", "py", "pyw", "node", "electron", "dotnet", "msedgewebview2",
    "ruby", "perl", "php", "cmd", "powershell", "pwsh", "conhost", "wscript", "cscript", "mshta", "rundll32",
    "dllhost", "svchost", "explorer", "applicationframehost", "runtimebroker", "msiexec", "wsl", "wslhost",
];

/// (pid, create_time): survives pid reuse
pub type Member = (u32, f64);

#[derive(Debug, Clone, PartialEq)]
pub struct ResumeTarget {
    pub title: String,
    /// "game" | "app"
    pub kind: &'static str,
    /// game_watch.install_of(exe, game_dirs) key (kind "game"); None = app rules only
    pub game_key: Option<String>,
    /// norm_path of the root exe
    pub exe: Option<String>,
    pub members: Vec<Member>,
    /// wall-clock time the target was recorded
    pub since: f64,
}

fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

fn members_of(pid: u32, ct: f64, extra: &[Member]) -> Vec<Member> {
    let mut out: Vec<Member> = Vec::new();
    for (p, c) in std::iter::once((pid, ct)).chain(extra.iter().copied()) {
        if let Some(c) = finite(c)
            && !out.contains(&(p, c))
        {
            out.push((p, c));
        }
    }
    out
}

/// From a game report: the install key over the same game dirs the game watcher uses (None when it no longer maps).
pub fn target_for_game(g: &GameStart, game_dirs: &[String], now: f64, cwd: &str) -> ResumeTarget {
    let title = if !g.title.is_empty() { g.title.clone() } else if !g.name.is_empty() { g.name.clone() }
                else { "game".into() };
    let exe = norm_path(&g.exe, cwd);
    ResumeTarget {
        title,
        kind: "game",
        game_key: install_of(Some(&g.exe), game_dirs, cwd).map(|k| k.0),
        exe: (!exe.is_empty()).then_some(exe),
        members: members_of(g.pid, g.create_time, &[]),
        since: now,
    }
}

/// From a memory report: its root and every recorded member.
pub fn target_for_app(r: &MemReport, now: f64, cwd: &str) -> ResumeTarget {
    let extra: Vec<Member> = r.members.iter().filter_map(|k| u32::try_from(k.0).ok().map(|p| (p, k.1))).collect();
    let title = if !r.title.is_empty() { r.title.clone() } else if !r.name.is_empty() { r.name.clone() }
                else { "app".into() };
    let exe = norm_path(&r.exe, cwd);
    let mut members = members_of(u32::try_from(r.pid).unwrap_or(0), r.create_time, &extra);
    if r.pid < 0 || r.pid > i64::from(u32::MAX) {
        members.remove(0);
    }
    ResumeTarget { title, kind: "app", game_key: None, exe: (!exe.is_empty()).then_some(exe), members, since: now }
}

/// Is exe a program many unrelated apps run as (SHARED_HOST_EXES, or anything under %SystemRoot%)?
pub fn shared_exe(exe: Option<&str>, system_root: &str) -> bool {
    let Some(exe) = exe.filter(|e| !e.is_empty()) else { return false };
    if SHARED_HOST_EXES.contains(&norm(&crate::ntpath::basename(exe)).as_str()) {
        return true;
    }
    !system_root.is_empty() && under_dir(Some(exe), system_root, "")
}

/// pid -> (parent pid, create_time) from the kernel table
pub type Parents = HashMap<u32, (u32, Option<f64>)>;

/// Was this process started (directly or further down) by a recorded member? A parent pid only counts when the
/// child started after the member and, when the parent is still alive, its create_time is the member's.
fn started_by_member(pid: u32, ct: Option<f64>, by_pid: &HashMap<u32, f64>, parents: Option<&Parents>, tol: f64)
    -> bool {
    let (Some(parents), Some(mut cur_ct)) = (parents, ct) else { return false };
    let mut cur = pid;
    for _ in 0..MAX_ANCESTRY {
        let Some(&(ppid, _)) = parents.get(&cur) else { return false };
        if ppid == 0 || ppid == cur {
            return false;
        }
        let prow = parents.get(&ppid);
        let pct = prow.and_then(|r| r.1).and_then(finite);
        if let Some(&want) = by_pid.get(&ppid)
            && cur_ct + tol >= want
            && pct.is_none_or(|p| (p - want).abs() <= tol)
        {
            return true;
        }
        match pct {
            Some(p) if prow.is_some() && p <= cur_ct + tol => {
                cur = ppid;
                cur_ct = p;
            }
            _ => return false, // parent gone, or a later process with a reused pid
        }
    }
    false
}

/// Options of [`is_running`].
#[derive(Default)]
pub struct RunOpts<'a> {
    pub game_exclude: &'a [String],
    pub session_ok: Option<&'a dyn Fn(u32) -> bool>,
    pub self_pid: Option<u32>,
    pub parents: Option<&'a Parents>,
    pub system_root: &'a str,
    pub cwd: &'a str,
}

fn app_running(t: &ResumeTarget, procs: &[WProc], tol: f64, o: &RunOpts) -> bool {
    let by_pid: HashMap<u32, f64> = t.members.iter().copied().collect();
    let shared = shared_exe(t.exe.as_deref(), o.system_root);
    for p in procs {
        if let (Some(&want), Some(ct)) = (by_pid.get(&p.pid), p.create_time)
            && (ct - want).abs() <= tol
        {
            return true; // a recorded member is alive (same pid AND same start)
        }
        let Some(texe) = t.exe.as_deref() else { continue };
        if Some(p.pid) == o.self_pid {
            continue;
        }
        let Some(exe) = p.exe.as_deref().filter(|e| !e.is_empty()) else { continue };
        if norm_path(exe, o.cwd) == texe && o.session_ok.is_none_or(|ok| ok(p.pid)) {
            if !shared {
                return true; // the same program running again (restart / relaunch via a stub)
            }
            if started_by_member(p.pid, p.create_time, &by_pid, o.parents, tol) {
                return true; // a shared host started by the app itself
            }
        }
    }
    false
}

/// Is the target running in this snapshot? Any target: a recorded member is alive (pid AND create time), or a
/// process with the same exe path exists (a shared host only when a recorded member started it). A game with an
/// install key, additionally: any process the game watcher maps to that install (with its exclusions).
pub fn is_running(t: &ResumeTarget, procs: &[WProc], game_dirs: &[String], tol: f64, o: &RunOpts) -> bool {
    if t.kind == "game"
        && let Some(key) = t.game_key.as_deref().filter(|k| !k.is_empty())
    {
        let dirs: Vec<String> = game_dirs.iter().filter(|d| !d.trim().is_empty()).cloned().collect();
        if game_procs(procs, &dirs, &exclusions(o.game_exclude), o.session_ok, o.cwd).iter().any(|g| g.1 == key) {
            return true;
        }
    }
    app_running(t, procs, tol, o)
}

/// The "that app has closed" watcher's state (ResumeWatcher without its thread). Times are monotonic.
#[derive(Debug, Default)]
pub struct ResumeWatcher {
    generation: u64,
    target: Option<ResumeTarget>,
    state: Option<ResumeState>,
    pub scans: u64,
}

impl ResumeWatcher {
    pub fn watching(&self) -> bool {
        self.target.is_some()
    }

    pub fn target(&self) -> Option<&ResumeTarget> {
        self.target.as_ref()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Report when `target` has closed. Replaces any earlier target.
    pub fn watch(&mut self, target: ResumeTarget, now_mono: f64) {
        self.generation += 1;
        self.target = Some(target);
        self.state = Some(ResumeState::new(now_mono));
    }

    /// No further reports.
    pub fn cancel(&mut self) {
        self.generation += 1;
        self.target = None;
        self.state = None;
    }

    /// Does this target need the kernel's parent links (a shared-host app with recorded members)?
    pub fn wants_parents(&self, system_root: &str) -> bool {
        self.target.as_ref().is_some_and(|t| !t.members.is_empty() && shared_exe(t.exe.as_deref(), system_root))
    }

    /// One pass over one snapshot (taken under generation `generation`): Some((target, seconds closed)) exactly once
    /// when it has been gone long enough. A failed or empty snapshot is no observation. Returns the delay too.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        generation: u64,
        procs: Option<&[WProc]>,
        game_dirs: &[String],
        cfg: &Value,
        interval_s: f64,
        now_mono: f64,
        o: &RunOpts,
    ) -> (Option<(ResumeTarget, f64)>, f64) {
        if generation != self.generation {
            return (None, 0.0);
        }
        let (Some(target), Some(st)) = (self.target.clone(), self.state) else { return (None, 0.0) };
        let Some(procs) = procs.filter(|p| !p.is_empty()) else { return (None, interval_s) };
        let dirs: Vec<String> = game_dirs.iter().filter(|d| !d.trim().is_empty()).cloned().collect();
        let running = is_running(&target, procs, &dirs, CT_TOLERANCE_S, o);
        let rc = ResumeConfig::from_config(cfg);
        let gap = MAX_GAP_S.max(2.0 * interval_s);
        let (closed, new) = decide(&st, running, now_mono, rc.confirm_s, gap, rc.expire_s);
        self.scans += 1;
        self.state = Some(new);
        if new.done {
            self.target = None;
            self.state = None;
        }
        if closed {
            return (Some((target, new.closed_for)), 0.0);
        }
        (None, if new.done { 0.0 } else { interval_s })
    }
}

/// Parent links from a snapshot (the kernel table's ppid + the parent's create time).
pub fn parents_of(procs: &[WProc]) -> Parents {
    procs.iter().filter_map(|p| p.ppid.map(|pp| (p.pid, (pp, p.create_time)))).collect()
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

#[cfg(test)]
mod running {
    //! tests/test_resume_watch.py sections 1, 3 (stepped watcher) and 3b (shared hosts), on fakes.
    use super::*;
    use crate::mem_watch::AppKey;

    const NOW: f64 = 1_000_000.0;
    const STEAM: &str = r"C:\Program Files (x86)\Steam\steamapps\common";
    const EPIC: &str = r"C:\Program Files\Epic Games";
    const BLENDER: &str = r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe";
    const JAVAW: &str = r"C:\Program Files\Java\jre\bin\javaw.exe";

    fn dirs() -> Vec<String> {
        ["steamapps", "Epic Games", "Riot Games", "XboxGames", "GOG Galaxy", "Battle.net"].map(String::from).to_vec()
    }

    fn fp(pid: u32, exe: Option<&str>, age: f64) -> WProc {
        WProc {
            pid,
            name: exe.unwrap_or("").rsplit('\\').next().unwrap().into(),
            exe: exe.map(String::from),
            create_time: Some(NOW - age),
            ..Default::default()
        }
    }

    fn run(t: &ResumeTarget, procs: &[WProc], d: &[String]) -> bool {
        is_running(t, procs, d, CT_TOLERANCE_S, &RunOpts::default())
    }

    fn report(pid: i64, ct: f64, exe: &str, title: &str, members: &[(i64, f64)]) -> MemReport {
        MemReport {
            name: "x.exe".into(), title: title.into(), pid, create_time: ct, exe: exe.into(), ram_mb: 1.0,
            member_count: 0, avail_mb: 0.0, avail_eff_mb: 0.0, floor_mb: 0.0, baseline_avail_mb: 0.0,
            app_threshold_mb: 0.0, sustained_s: 0.0, reason: "pressure",
            members: members.iter().map(|m| AppKey(m.0, m.1)).collect(), strata_mb: None, strata_peak_mb: None,
        }
    }

    #[test]
    fn targets_and_running() {
        let d = dirs();
        let cp = format!(r"{STEAM}\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe");
        let gs = GameStart { name: "Cyberpunk2077.exe".into(), title: "Cyberpunk 2077".into(), pid: 100,
                             create_time: NOW - 50.0, exe: cp.clone(), ram_mb: 3000.0, small: false };
        let t = target_for_game(&gs, &d, 123.0, "");
        assert_eq!((t.kind, t.title.as_str(), t.members.clone(), t.since), ("game", "Cyberpunk 2077",
                   vec![(100, NOW - 50.0)], 123.0));
        assert_eq!(t.game_key, install_of(Some(&cp), &d, "").map(|k| k.0));
        let game = fp(100, Some(&cp), 50.0);
        assert!(run(&t, std::slice::from_ref(&game), &d));
        let other = fp(101, Some(&format!(r"{STEAM}\Cyberpunk 2077\REDprelauncher.exe")), 5.0);
        assert!(run(&t, std::slice::from_ref(&other), &d), "another exe of the same install");
        let left = [fp(102, Some(&format!(r"{STEAM}\Cyberpunk 2077\bin\x64\CrashReportClient.exe")), 10.0),
                    fp(103, Some(&format!(r"{STEAM}\Cyberpunk 2077\UnityCrashHandler64.exe")), 10.0),
                    fp(104, Some(&format!(r"{STEAM}\Cyberpunk 2077\_CommonRedist\vcredist\VC_redist.x64.exe")), 10.0)];
        assert!(!run(&t, &left, &d), "crash handler / redist left: not running");
        let ex = ["REDprelauncher.exe".to_string()];
        let o = RunOpts { game_exclude: &ex, ..Default::default() };
        assert!(!is_running(&t, std::slice::from_ref(&other), &d, CT_TOLERANCE_S, &o));
        assert!(!run(&t, &[fp(105, Some(&format!(r"{STEAM}\Hades\Hades.exe")), 10.0)], &d));
        let not101 = |pid: u32| pid != 101;
        assert!(!is_running(&t, std::slice::from_ref(&other), &d, CT_TOLERANCE_S,
                            &RunOpts { session_ok: Some(&not101), ..Default::default() }));
        assert!(!run(&t, &[fp(100, Some(r"C:\Windows\notepad.exe"), 1.0)], &d), "pid reused");

        let fort = format!(r"{EPIC}\Fortnite\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe");
        let fgs = GameStart { name: "f.exe".into(), title: "Fortnite".into(), pid: 200, create_time: NOW - 30.0,
                              exe: fort.clone(), ram_mb: 1.0, small: false };
        let ft = target_for_game(&fgs, &d, 0.0, "");
        let mut l = vec![fp(201, Some(&format!(r"{EPIC}\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe")), 10.0),
                         fp(202, Some(&format!(r"{EPIC}\Launcher\Engine\Binaries\Win64\EpicWebHelper.exe")), 10.0)];
        assert!(!run(&ft, &l, &d), "only the launcher left");
        l.push(fp(203, Some(&fort), 2.0));
        assert!(run(&ft, &l, &d), "relaunched through the launcher");

        let some = vec!["SomeOtherDir".to_string()];
        let tg = target_for_game(&gs, &some, 0.0, "");
        assert!(tg.game_key.is_none() && run(&tg, std::slice::from_ref(&game), &some) && !run(&tg, &[other], &some));
        assert!(run(&t, &[game], &["SomethingElse".to_string()]), "member rule after the dirs changed");

        let rep = report(300, NOW - 100.0, BLENDER, "Blender", &[(301, NOW - 90.0), (302, f64::NAN)]);
        let a = target_for_app(&rep, 5.0, "");
        assert_eq!((a.kind, a.title.as_str(), a.game_key.clone(), a.since), ("app", "Blender", None, 5.0));
        assert_eq!(a.exe.as_deref(), Some(BLENDER.to_lowercase().as_str()));
        let mut m = a.members.clone();
        m.sort_by(|x, y| x.partial_cmp(y).unwrap());
        assert_eq!(m, [(300, NOW - 100.0), (301, NOW - 90.0)]);
        assert!(run(&a, &[fp(301, Some(r"C:\Program Files\Blender Foundation\Blender 4.2\helper.exe"), 90.0)], &d));
        assert!(run(&a, &[fp(301, Some(r"C:\x\y.exe"), 89.5)], &d), "within tolerance");
        assert!(!run(&a, &[fp(300, Some(r"C:\Windows\System32\svchost.exe"), 3.0), fp(301, Some(r"C:\x\o.exe"), 60.0)],
                     &d), "pid reused");
        let mut undated = fp(300, None, 0.0);
        undated.create_time = None;
        assert!(!run(&a, &[undated], &d));
        assert!(run(&a, &[fp(999, Some(&BLENDER.to_uppercase()), 1.0)], &d), "same exe relaunched");
        let none = |_: u32| false;
        assert!(!is_running(&a, &[fp(999, Some(BLENDER), 1.0)], &d, CT_TOLERANCE_S,
                            &RunOpts { session_ok: Some(&none), ..Default::default() }));
        assert!(!is_running(&a, &[fp(999, Some(BLENDER), 1.0)], &d, CT_TOLERANCE_S,
                            &RunOpts { self_pid: Some(999), ..Default::default() }));
        assert!(!run(&a, &[fp(1, Some(r"C:\Windows\explorer.exe"), 10.0), fp(2, None, 10.0), WProc::default()], &d));
    }

    #[test]
    fn shared_hosts() {
        let d = dirs();
        let sr = r"C:\Windows";
        assert!(shared_exe(Some(JAVAW), sr) && shared_exe(Some(r"C:\Python312\python.exe"), sr)
                && shared_exe(Some(r"C:\Program Files (x86)\Microsoft\EdgeWebView\msedgewebview2.exe"), sr)
                && shared_exe(Some(r"C:\Windows\System32\notepad.exe"), sr)
                && !shared_exe(Some(BLENDER), sr) && !shared_exe(None, sr));
        let mc = target_for_app(&report(400, NOW - 100.0, JAVAW, "Minecraft", &[(401, NOW - 99.0)]), 0.0, "");
        let with = |p: &Parents, procs: &[WProc]| {
            let o = RunOpts { parents: Some(p), system_root: sr, ..Default::default() };
            is_running(&mc, procs, &d, CT_TOLERANCE_S, &o)
        };
        assert!(!run(&mc, &[fp(900, Some(JAVAW), 500.0)], &d), "another app's javaw.exe");
        assert!(!run(&mc, &[fp(901, Some(JAVAW), 5.0)], &d), "nor without parent links");
        assert!(run(&mc, &[fp(401, Some(JAVAW), 99.0)], &d), "a member alive");
        assert!(with(&[(902, (400, Some(NOW - 5.0)))].into(), &[fp(902, Some(JAVAW), 5.0)]), "started by a member");
        let p: Parents = [(903, (950, Some(NOW - 4.0))), (950, (400, Some(NOW - 6.0)))].into();
        assert!(with(&p, &[fp(903, Some(JAVAW), 4.0)]), "further down the tree");
        let p: Parents = [(904, (400, Some(NOW - 3.0))), (400, (10, Some(NOW - 20.0)))].into();
        assert!(!with(&p, &[fp(904, Some(JAVAW), 3.0)]), "a reused parent pid does not count");
        let p: Parents = [(905, (400, Some(NOW - 200.0)))].into();
        assert!(!with(&p, &[fp(905, Some(JAVAW), 200.0)]), "older than the member: not its child");
        let bl = target_for_app(&report(300, NOW - 100.0, BLENDER, "Blender", &[]), 0.0, "");
        assert!(run(&bl, &[fp(999, Some(BLENDER), 1.0)], &d));
        let mut w = ResumeWatcher::default();
        w.watch(mc.clone(), 0.0);
        assert!(w.wants_parents(sr));
        w.watch(bl, 0.0);
        assert!(!w.wants_parents(sr), "no kernel links for an app-specific exe");
    }

    #[test]
    fn stepped_watcher() {
        let d = dirs();
        let cfg = serde_json::json!({});
        let bg = vec![fp(1, Some(r"C:\Windows\explorer.exe"), 1000.0)];
        let rep = report(300, NOW - 100.0, BLENDER, "Blender", &[]);
        let mut w = ResumeWatcher::default();
        let o = RunOpts::default();
        let step = |w: &mut ResumeWatcher, procs: Option<&[WProc]>, t: f64| {
            let g = w.generation();
            w.tick(g, procs, &d, &cfg, INTERVAL_S, t, &o).0
        };
        assert!(step(&mut w, Some(&bg), 0.0).is_none() && !w.watching());
        w.watch(target_for_app(&rep, 0.0, ""), 0.0);
        let mut with_b = bg.clone();
        with_b.push(fp(300, Some(BLENDER), 100.0));
        assert!(step(&mut w, Some(&with_b), 0.0).is_none());
        assert!(step(&mut w, Some(&bg), 5.0).is_none() && w.watching(), "not yet after 5 s gone");
        assert!(step(&mut w, None, 7.0).is_none(), "a failed snapshot is no observation");
        assert!(step(&mut w, Some(&[]), 8.0).is_none(), "an empty snapshot is no observation");
        let got = step(&mut w, Some(&bg), 15.0);
        assert_eq!(got.map(|(t, s)| (t.title, s)), Some(("Blender".to_string(), 10.0)));
        assert!(!w.watching() && step(&mut w, Some(&bg), 20.0).is_none(), "once");
        // a snapshot from before a cancel / re-watch is dropped
        w.watch(target_for_app(&rep, 0.0, ""), 30.0);
        let stale = w.generation();
        w.cancel();
        assert!(w.tick(stale, Some(&bg), &d, &cfg, INTERVAL_S, 50.0, &o).0.is_none() && !w.watching());
        // expiry via config: ends silently
        let short = serde_json::json!({"resume_expire_s": 60});
        w.watch(target_for_app(&rep, 0.0, ""), 0.0);
        let g = w.generation();
        let (r, _) = w.tick(g, Some(&with_b), &d, &short, INTERVAL_S, 61.0, &o);
        assert!(r.is_none() && !w.watching());
    }
}
