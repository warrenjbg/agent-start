//! Closing apps before a start, and opening them again after Turn off: the decisions of detector.sweep_processes /
//! _only_seen and reopen.py (skip_reason, classify, launch's argument rules). Pure; the Windows side is
//! system::sweep.
//!
//! - Only what the user saw is closed: a re-scan picks the ticked apps by (pid, create time), and of each keeps only
//!   the members (pid + create time) and windows the shown scan had. A process that joined later, or an app the
//!   shown list did not have, is never closed. No tree kill, nothing by name.
//! - Reopen: records live in memory for this run only (nothing is read back from disk), so their arguments and
//!   working folder are the ones read from the live process ("sealed"); a record without that mark starts the
//!   program alone, in its own folder. Elevated, system, missing, packaged-background programs are never started;
//!   games are offered, not started; no shell, only an existing .exe whose argv[0] names that same file.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::detector::{App, CREATE_TIME_TOLERANCE, ProcInfo};
use crate::engines::{Host, abspath, strip_quotes};
use crate::ntpath;

/// One app as the scan the user saw listed it.
#[derive(Debug, Clone, PartialEq)]
pub struct SeenApp {
    pub name: String,
    pub create_time: f64,
    /// pid -> create time
    pub members: HashMap<u32, f64>,
    pub hwnds: HashSet<u64>,
    pub ram_mb: f64,
    pub category: &'static str,
    pub preselect: bool,
}

/// The shown scan: root pid -> what it listed (ProcessDetector.scan_killable_processes' memory).
pub type Seen = BTreeMap<u32, SeenApp>;

/// Remember a scan's apps with their members' create times (from the same process table).
pub fn remember(apps: &[App], procs: &BTreeMap<u32, ProcInfo>) -> Seen {
    apps.iter()
        .map(|a| {
            let members = a
                .member_pids
                .iter()
                .filter_map(|p| procs.get(p).and_then(|i| i.create_time).map(|ct| (*p, ct)))
                .collect();
            let seen = SeenApp {
                name: a.name.clone(),
                create_time: a.create_time,
                members,
                hwnds: a.hwnds.iter().copied().collect(),
                ram_mb: a.ram_mb,
                category: a.category,
                preselect: a.preselect,
            };
            (a.pid, seen)
        })
        .collect()
}

/// What may be closed of one ticked app: its root and the members both scans agree on.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub name: String,
    pub pid: u32,
    pub create_time: f64,
    pub category: &'static str,
    pub ram_mb: f64,
    /// (pid, create time), the root first when it is still a member
    pub members: Vec<(u32, f64)>,
    pub hwnds: Vec<u64>,
}

fn same_ct(a: f64, b: f64) -> bool {
    (a - b).abs() < CREATE_TIME_TOLERANCE
}

/// A real sweep: of the fresh scan's apps, those ticked by (pid, create time) AND listed by the shown scan, each
/// reduced to the members and windows the shown scan had (with the same create times). Returns (targets, refused
/// names with why).
pub fn select(
    fresh: &[App],
    fresh_procs: &BTreeMap<u32, ProcInfo>,
    ticked: &[(u32, f64)],
    seen: &Seen,
) -> (Vec<Target>, Vec<(String, String)>) {
    let mut out = Vec::new();
    let mut refused = Vec::new();
    for a in fresh {
        if !ticked.iter().any(|&(p, ct)| p == a.pid && same_ct(ct, a.create_time)) {
            continue;
        }
        let Some(s) = seen.get(&a.pid).filter(|s| same_ct(s.create_time, a.create_time)) else {
            refused.push((a.name.clone(), "not in the list that was shown".into()));
            continue;
        };
        let mut members: Vec<(u32, f64)> = a
            .member_pids
            .iter()
            .filter_map(|p| {
                let ct = fresh_procs.get(p)?.create_time?;
                let want = s.members.get(p)?;
                same_ct(ct, *want).then_some((*p, ct))
            })
            .collect();
        members.sort_by_key(|&(p, _)| (p != a.pid, p));
        let hwnds = a.hwnds.iter().copied().filter(|h| s.hwnds.contains(h)).collect();
        out.push(Target {
            name: a.name.clone(),
            pid: a.pid,
            create_time: a.create_time,
            category: a.category,
            ram_mb: a.ram_mb,
            members,
            hwnds,
        });
    }
    (out, refused)
}

// ------------------------------------------------------------------------------------------------ reopen
pub const SKIP_ELEVATED: &str = "needs administrator";
pub const SKIP_MISSING: &str = "program not found";
pub const SKIP_SYSTEM: &str = "system program";
pub const SKIP_PACKAGED_BG: &str = "Windows restarts it itself";
pub const SKIP_NOTHING: &str = "nothing to launch";

/// How to start a closed app again, read from its root process before it was closed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LaunchRecord {
    pub name: String,
    pub exe: String,
    pub cmdline: Vec<String>,
    pub cwd: String,
    pub category: String,
    pub create_time: f64,
    pub elevated: bool,
    pub aumid: Option<String>,
    /// argv and cwd were read from the live process in this run (only such a record passes them on)
    pub sealed: bool,
}

/// `^[A-Za-z0-9][A-Za-z0-9._\-]*_[A-Za-z0-9]+![A-Za-z0-9][A-Za-z0-9._\-]*\Z`
pub fn valid_aumid(s: &str) -> bool {
    let Some((family, app)) = s.split_once('!') else { return false };
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let fam_ok = family.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && family.chars().all(word)
        && family
            .rsplit_once('_')
            .is_some_and(|(_, tail)| !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphanumeric()));
    let app_ok = app.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && app.chars().all(word);
    fam_ok && app_ok
}

fn norm(h: &dyn Host, p: &str) -> String {
    if p.is_empty() { String::new() } else { ntpath::normcase(&abspath(h, p)) }
}

fn windir(h: &dyn Host) -> String {
    h.env("SystemRoot").or_else(|| h.env("windir")).unwrap_or_else(|| r"C:\Windows".into())
}

/// The reason `rec` must never be started again, or None.
pub fn skip_reason(rec: &LaunchRecord, h: &dyn Host) -> Option<&'static str> {
    let aumid = rec.aumid.as_deref().filter(|a| !a.is_empty());
    if rec.exe.is_empty() && aumid.is_none() {
        return Some(SKIP_NOTHING);
    }
    if rec.elevated {
        return Some(SKIP_ELEVATED);
    }
    if aumid.is_some() && rec.category == "background" {
        return Some(SKIP_PACKAGED_BG);
    }
    if !rec.exe.is_empty() {
        let (p, d) = (norm(h, &rec.exe), norm(h, &windir(h)));
        if !d.is_empty() && p.starts_with(&format!("{}\\", d.trim_end_matches('\\'))) {
            return Some(SKIP_SYSTEM);
        }
        if !h.is_file(&rec.exe) {
            return Some(SKIP_MISSING);
        }
    }
    if aumid.is_some_and(|a| !valid_aumid(a)) {
        return Some(SKIP_NOTHING);
    }
    None
}

pub type Classified = (Vec<LaunchRecord>, Vec<LaunchRecord>, Vec<(LaunchRecord, &'static str)>);

/// (auto, manual (games), skipped with reasons), keeping order.
pub fn classify(records: &[LaunchRecord], h: &dyn Host) -> Classified {
    let (mut auto, mut manual, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    for r in records {
        match skip_reason(r, h) {
            Some(why) => skipped.push((r.clone(), why)),
            None if r.category == "game" => manual.push(r.clone()),
            None => auto.push(r.clone()),
        }
    }
    (auto, manual, skipped)
}

/// What to start: (program, argv, working folder). Packaged apps go through explorer.exe shell:AppsFolder\<aumid>.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    pub program: String,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

fn same_file(h: &dyn Host, a: &str, b: &str) -> bool {
    let fa = [norm(h, a), ntpath::normcase(&h.realpath(&abspath(h, a)))];
    let fb = [norm(h, b), ntpath::normcase(&h.realpath(&abspath(h, b)))];
    fa.iter().any(|x| fb.contains(x))
}

/// Does argv[0] name rec.exe? As-is, or relative to the recorded cwd or the exe's folder (with and without .exe).
/// (Python also tries PATH; not here: a name only PATH resolves starts the program alone.)
fn resolves_to_exe(arg0: &str, rec: &LaunchRecord, h: &dyn Host) -> bool {
    let arg0 = strip_quotes(crate::pyutil::py_strip(arg0));
    if arg0.is_empty() {
        return false;
    }
    let names: Vec<String> =
        if ntpath::splitext(arg0).1.is_empty() { vec![arg0.into(), format!("{arg0}.exe")] } else { vec![arg0.into()] };
    let mut cands = Vec::new();
    for n in &names {
        if ntpath::isabs(n) {
            cands.push(n.clone());
        } else {
            for base in [rec.cwd.as_str(), &ntpath::dirname(&rec.exe)] {
                if !base.is_empty() {
                    cands.push(ntpath::join(base, n));
                }
            }
        }
    }
    cands.iter().any(|c| same_file(h, c, &rec.exe))
}

/// How to start one record, or why not (launch()'s rules; nothing is started here).
pub fn launch_plan(rec: &LaunchRecord, h: &dyn Host) -> Result<LaunchPlan, String> {
    if let Some(why) = skip_reason(rec, h) {
        return Err(why.into());
    }
    if let Some(aumid) = rec.aumid.as_deref().filter(|a| !a.is_empty()) {
        if !valid_aumid(aumid) {
            return Err("invalid app id".into());
        }
        let explorer = ntpath::join(&windir(h), "explorer.exe");
        if !h.is_file(&explorer) {
            return Err("explorer.exe not found".into());
        }
        let argv = vec![explorer.clone(), format!("shell:AppsFolder\\{aumid}")];
        return Ok(LaunchPlan { program: explorer, argv, cwd: None });
    }
    let exe = abspath(h, &rec.exe);
    if !ntpath::splitext(&exe).1.eq_ignore_ascii_case(".exe") {
        return Err("not an .exe".into()); // .bat / .cmd would run through cmd.exe
    }
    if !h.is_file(&exe) {
        return Err(SKIP_MISSING.into());
    }
    if let Some(a0) = rec.cmdline.first() {
        if !resolves_to_exe(a0, rec, h) {
            return Err("command line does not match the program".into());
        }
    }
    let sealed = rec.sealed && !rec.cmdline.is_empty();
    let argv = if sealed { rec.cmdline.clone() } else { vec![exe.clone()] };
    let cwd = if sealed && !rec.cwd.is_empty() && h.is_dir(&rec.cwd) { rec.cwd.clone() } else { ntpath::dirname(&exe) };
    Ok(LaunchPlan { program: exe, argv, cwd: Some(cwd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::testhost::FakeHost;

    fn app(pid: u32, ct: f64, members: &[u32], hwnds: &[u64]) -> App {
        App {
            pid,
            name: format!("app{pid}.exe"),
            exe: format!(r"C:\Apps\app{pid}.exe"),
            create_time: ct,
            ram_mb: 500.0,
            vram_mb: None,
            reason: String::new(),
            category: "window",
            preselect: true,
            member_count: members.len(),
            member_pids: members.to_vec(),
            hwnds: hwnds.to_vec(),
        }
    }

    fn procs(list: &[(u32, f64)]) -> BTreeMap<u32, ProcInfo> {
        list.iter()
            .map(|&(pid, ct)| {
                (pid, ProcInfo { pid, create_time: Some(ct), name: "x.exe".into(), ..Default::default() })
            })
            .collect()
    }

    #[test]
    fn only_what_the_user_saw_is_closed() {
        // detector._only_seen / sweep_processes(targets=...)
        let shown = [app(10, 10.0, &[10, 11], &[100]), app(20, 20.0, &[20], &[])];
        let seen = remember(&shown, &procs(&[(10, 10.0), (11, 11.0), (20, 20.0)]));
        // the fresh scan: app 10 gained a child 12 and a window 101, its member 11 is a reused pid now; app 30 is new
        let fresh = [app(10, 10.0, &[10, 11, 12], &[100, 101]), app(20, 20.0, &[20], &[]), app(30, 30.0, &[30], &[])];
        let fp = procs(&[(10, 10.0), (11, 99.0), (12, 12.0), (20, 20.0), (30, 30.0)]);
        let (t, refused) = select(&fresh, &fp, &[(10, 10.0), (30, 30.0)], &seen);
        assert_eq!(t.len(), 1, "app 30 was not shown, app 20 not ticked");
        assert_eq!(t[0].members, vec![(10, 10.0)], "the reused pid and the late child are left running");
        assert_eq!(t[0].hwnds, vec![100], "only the windows the shown scan had");
        assert_eq!(refused, vec![("app30.exe".to_string(), "not in the list that was shown".to_string())]);
        let (t, _) = select(&fresh, &fp, &[(10, 10.5)], &seen);
        assert!(t.is_empty(), "a tick with another create time is another process");
        let reused_root = [app(20, 21.0, &[20], &[])];
        let (t, r) = select(&reused_root, &procs(&[(20, 21.0)]), &[(20, 21.0)], &seen);
        assert!(t.is_empty() && r.len() == 1, "a root pid reused since the scan is refused");
        let (t, _) = select(&fresh, &fp, &[], &seen);
        assert!(t.is_empty(), "no ticks: nothing, never 'everything'");
    }

    fn host() -> FakeHost {
        let mut h = FakeHost { cwd: r"C:\cwd".into(), ..Default::default() };
        h.env.insert("SystemRoot".into(), r"C:\Windows".into());
        let files =
            [r"C:\Apps\app.exe", r"C:\Windows\explorer.exe", r"C:\Windows\System32\notepad.exe", r"C:\Apps\run.bat"];
        for f in files {
            h.files.insert(f.into());
        }
        h.dirs.insert(r"C:\Work".into());
        h
    }

    fn rec(exe: &str, cmd: &[&str]) -> LaunchRecord {
        LaunchRecord {
            name: "App".into(),
            exe: exe.into(),
            cmdline: cmd.iter().map(|s| s.to_string()).collect(),
            cwd: r"C:\Work".into(),
            category: "window".into(),
            sealed: true,
            ..Default::default()
        }
    }

    #[test]
    fn reopen_rules() {
        let h = host();
        let r = rec(r"C:\Apps\app.exe", &[r"C:\Apps\app.exe", "--profile", "x"]);
        let p = launch_plan(&r, &h).unwrap();
        assert_eq!((p.argv.len(), p.cwd.as_deref()), (3, Some(r"C:\Work")), "sealed: argv and cwd");
        let unsealed = LaunchRecord { sealed: false, ..r.clone() };
        let p = launch_plan(&unsealed, &h).unwrap();
        assert_eq!((p.argv, p.cwd.as_deref()), (vec![r"C:\Apps\app.exe".to_string()], Some(r"C:\Apps")),
                   "unsealed: the program alone, in its own folder");
        assert_eq!(launch_plan(&rec(r"C:\Apps\app.exe", &["other.exe", "x"]), &h).unwrap_err(),
                   "command line does not match the program");
        assert!(launch_plan(&rec(r"C:\Apps\app.exe", &["app", "x"]), &h).is_ok(), "argv[0] without .exe, exe folder");
        assert_eq!(launch_plan(&rec(r"C:\Apps\run.bat", &[]), &h).unwrap_err(), "not an .exe");
        assert_eq!(launch_plan(&rec(r"C:\Apps\gone.exe", &[]), &h).unwrap_err(), SKIP_MISSING);
        assert_eq!(launch_plan(&rec(r"C:\Windows\System32\notepad.exe", &[]), &h).unwrap_err(), SKIP_SYSTEM);
        let el = LaunchRecord { elevated: true, ..r.clone() };
        assert_eq!(skip_reason(&el, &h), Some(SKIP_ELEVATED));
        let id = "Microsoft.App_8wekyb3d8bbwe!App";
        let pkg = LaunchRecord { exe: String::new(), aumid: Some(id.into()), ..r.clone() };
        let p = launch_plan(&pkg, &h).unwrap();
        assert_eq!(p.argv, vec![r"C:\Windows\explorer.exe".to_string(), format!(r"shell:AppsFolder\{id}")]);
        let bg = LaunchRecord { category: "background".into(), ..pkg.clone() };
        assert_eq!(skip_reason(&bg, &h), Some(SKIP_PACKAGED_BG));
        for bad in ["x", "Microsoft.App!App", "_a_b!c", "a_b!c d", "a_b!c&calc", "a_!c"] {
            assert!(!valid_aumid(bad), "{bad}");
            let r2 = LaunchRecord { aumid: Some(bad.into()), ..pkg.clone() };
            assert!(launch_plan(&r2, &h).is_err(), "{bad}");
        }
        assert_eq!(skip_reason(&LaunchRecord::default(), &h), Some(SKIP_NOTHING));
        let game = LaunchRecord { category: "game".into(), ..r.clone() };
        let (auto, manual, skipped) = classify(&[r.clone(), game, el], &h);
        assert_eq!((auto.len(), manual.len(), skipped.len()), (1, 1, 1), "games are offered, never started");
    }
}
