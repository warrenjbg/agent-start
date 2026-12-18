//! Which apps may be offered for closing (detector.py `build_apps` and its rules): the pure graph builder over one
//! process table. Family roots deepest first become disjoint candidate trees; everything protected (this app and
//! its ancestors, the engine, terminals / editors and what they started, system processes, other sessions, the
//! user's whitelist) is left out. Nothing here closes anything: the system crate reads the table, this decides
//! what the list shows.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ntpath;
use crate::pyutil::py_round;

pub const TREE_PROTECTED: &[&str] = &[
    "windowsterminal", "wt", "openconsole", "powershell", "pwsh", "cmd", "bash", "sh", "mintty",
    "wsl", "wslhost", "ssh", "sshd", "alacritty", "wezterm-gui", "tabby", "conemu64", "code",
    "code - insiders", "cursor", "windsurf", "zed", "devenv", "idea64", "pycharm64", "rider64",
    "clion64", "webstorm64", "goland64", "claude", "node", "hermes", "python", "pythonw", "py",
    "pyw", "strata", "fancontrol", "librehardwaremonitor", "tailscale-ipn", "tailscaled",
    // Basalt (Rust app only): a Basalt server is never offered for closing, whichever engine Agent Start runs
    "basalt",
];

pub const SYSTEM_PROTECTED: &[&str] = &[
    "system", "idle", "registry", "smss", "csrss", "wininit", "winlogon", "services", "lsass", "lsaiso",
    "svchost", "fontdrvhost", "dwm", "explorer", "sihost", "ctfmon", "taskhostw", "runtimebroker",
    "dllhost", "conhost", "shellexperiencehost", "startmenuexperiencehost", "searchhost", "searchapp",
    "searchindexer", "textinputhost", "applicationframehost", "systemsettings", "lockapp",
    "securityhealthsystray", "securityhealthservice", "msmpeng", "nissrv", "audiodg", "spoolsv",
    "wmiprvse", "taskmgr", "memory compression", "secure system", "vmmem", "vmmemwsl", "wslservice",
    "wudfhost", "widgets", "smartscreen", "backgroundtaskhost", "nvcontainer", "nvdisplay.container",
    "nvsphelper64", "nvidia overlay", "nvidia app",
];

pub const BACKGROUND_MIN_RAM_MB: f64 = 1000.0;
pub const CREATE_TIME_TOLERANCE: f64 = 0.01;
const MB: f64 = 1024.0 * 1024.0;
const SEP: char = '\\';

/// One process as one scan captured it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub exe: Option<String>,
    pub ppid: Option<u32>,
    pub create_time: Option<f64>,
    pub rss: u64,
    pub cmdline: Option<Vec<String>>,
}

impl ProcInfo {
    pub fn nname(&self) -> String {
        norm(&self.name)
    }
}

/// A candidate app: family root + disjoint member set (what the list would offer; nothing is closed here).
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub pid: u32,
    pub name: String,
    pub exe: String,
    pub create_time: f64,
    pub ram_mb: f64,
    pub vram_mb: Option<f64>,
    pub reason: String,
    pub category: &'static str,
    pub preselect: bool,
    pub member_count: usize,
    pub member_pids: Vec<u32>,
    pub hwnds: Vec<u64>,
}

/// Everything build_apps needs besides the process table (plain data).
pub struct GraphContext<'a> {
    pub self_pid: Option<u32>,
    pub extra_hard_pids: HashSet<u32>,
    /// (pid, create_time) of apps this program itself started again after a sweep
    pub released: Vec<(u32, f64)>,
    pub tree_protected: HashSet<String>,
    pub system_protected: HashSet<String>,
    pub strata_dir: String,
    pub system_root: String,
    pub game_dirs: Vec<String>,
    pub min_ram_mb: f64,
    pub min_vram_mb: f64,
    pub min_game_ram_mb: f64,
    pub game_exclude: HashSet<String>,
    pub windows: HashMap<u32, Vec<u64>>,
    /// per-pid dedicated VRAM, already clamped; None = the GPU counters failed
    pub vram_mb: Option<HashMap<u32, f64>>,
    pub vram_cap_mb: Option<f64>,
    pub session_ok: &'a dyn Fn(u32) -> bool,
    /// the engine's own identity rule; None = the built-in Strata rule
    pub engine_protects: Option<&'a dyn Fn(&ProcInfo) -> bool>,
    /// the working folder a relative path in the config is read against (os.path.abspath)
    pub cwd: String,
}

impl Default for GraphContext<'_> {
    fn default() -> Self {
        Self {
            self_pid: None,
            extra_hard_pids: HashSet::new(),
            released: Vec::new(),
            tree_protected: TREE_PROTECTED.iter().map(|s| s.to_string()).collect(),
            system_protected: SYSTEM_PROTECTED.iter().map(|s| s.to_string()).collect(),
            strata_dir: String::new(),
            system_root: String::new(),
            game_dirs: Vec::new(),
            min_ram_mb: 250.0,
            min_vram_mb: 200.0,
            min_game_ram_mb: 50.0,
            game_exclude: HashSet::new(),
            windows: HashMap::new(),
            vram_mb: None,
            vram_cap_mb: None,
            session_ok: &|_| true,
            engine_protects: None,
            cwd: String::new(),
        }
    }
}

fn casefold(s: &str) -> String {
    // Python casefold(); Unicode lower case stands in (the same for every executable name in practice)
    s.to_lowercase()
}

/// casefold + strip ONE trailing '.exe'.
pub fn norm(name: &str) -> String {
    let n = casefold(name);
    match n.strip_suffix(".exe") {
        Some(s) => s.to_string(),
        None => n,
    }
}

/// normcase(abspath(p)); '' for empty. A relative path is read against `cwd`.
pub fn norm_path(p: &str, cwd: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let full = if ntpath::isabs(p) || cwd.is_empty() { p.to_string() } else { ntpath::join(cwd, p) };
    ntpath::normcase(&ntpath::normpath(&full))
}

/// True iff path lies strictly under directory. Empty directory or path never matches.
pub fn under_dir(path: Option<&str>, directory: &str, cwd: &str) -> bool {
    let (p, d) = (norm_path(path.unwrap_or(""), cwd), norm_path(directory, cwd));
    if p.is_empty() || d.is_empty() {
        return false;
    }
    p.starts_with(&format!("{}{SEP}", d.trim_end_matches(SEP)))
}

/// Strata identity: joined, normcased cmdline contains serve\server.py.
pub fn is_strata_server_cmdline(cmdline: Option<&[String]>) -> bool {
    match cmdline {
        Some(c) if !c.is_empty() => ntpath::normcase(&c.join(" ")).contains("serve\\server.py"),
        _ => false,
    }
}

fn game_seg(gd: &str) -> Option<String> {
    let t = gd.trim();
    if t.is_empty() {
        return None;
    }
    let seg = format!("{SEP}{}{SEP}", ntpath::normcase(t.trim_matches(['\\', '/'])));
    (seg != "\\\\").then_some(seg)
}

/// The configured game dir whose '\<dir>\' segment appears in exe, else None.
pub fn game_dir_match<'g>(exe: Option<&str>, game_dirs: &'g [String], cwd: &str) -> Option<&'g str> {
    let p = norm_path(exe.unwrap_or(""), cwd);
    if p.is_empty() {
        return None;
    }
    game_dirs.iter().find(|gd| game_seg(gd).is_some_and(|seg| p.contains(&seg))).map(String::as_str)
}

/// Install folder of a game-dir exe: '<...>\<game_dir>\<install>' (Steam: '...\steamapps\common\<game>').
pub fn game_install_key(exe: Option<&str>, game_dirs: &[String], cwd: &str) -> Option<String> {
    let p = norm_path(exe.unwrap_or(""), cwd);
    if p.is_empty() {
        return None;
    }
    for gd in game_dirs {
        let Some(seg) = game_seg(gd) else { continue };
        let Some(i) = p.find(&seg) else { continue };
        let head = &p[..i + seg.len()];
        let rest: Vec<&str> = p[i + seg.len()..].split(SEP).collect();
        let depth = if rest.first() == Some(&"common") { 2 } else { 1 };
        let take = if rest.len() <= depth { rest.len() - 1 } else { depth };
        return Some(format!("{head}{}", rest[..take].join("\\")));
    }
    None
}

/// The seeds and all their descendants under the create_time rule (mem_watch.engine_tree's ProcGraph walk).
pub fn tree_of(procs: &BTreeMap<u32, ProcInfo>, seeds: &HashSet<u32>) -> HashSet<u32> {
    let graph = ProcGraph::new(procs);
    let mut tree = seeds.clone();
    for &s in seeds {
        tree.extend(graph.descendants(s));
    }
    tree
}

/// Validated parent/child relations over a process table (create_time rule).
struct ProcGraph<'p> {
    procs: &'p BTreeMap<u32, ProcInfo>,
    children: HashMap<u32, Vec<u32>>,
    parent: HashMap<u32, u32>,
}

impl<'p> ProcGraph<'p> {
    fn new(procs: &'p BTreeMap<u32, ProcInfo>) -> Self {
        let mut g = Self { procs, children: HashMap::new(), parent: HashMap::new() };
        for &pid in procs.keys() {
            if let Some(par) = g.valid_parent(pid) {
                g.parent.insert(pid, par);
                g.children.entry(par).or_default().push(pid);
            }
        }
        g
    }

    /// Parent pid iff it exists, differs, and was created no later than the child.
    fn valid_parent(&self, pid: u32) -> Option<u32> {
        let info = self.procs.get(&pid)?;
        let ppid = info.ppid.filter(|&p| p != pid)?;
        let par = self.procs.get(&ppid)?;
        (par.create_time? <= info.create_time?).then_some(ppid)
    }

    fn ancestors(&self, pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut seen = HashSet::from([pid]);
        let mut cur = self.parent.get(&pid).copied();
        while let Some(c) = cur {
            if !seen.insert(c) {
                break;
            }
            out.push(c);
            cur = self.parent.get(&c).copied();
        }
        out
    }

    fn descendants(&self, pid: u32) -> HashSet<u32> {
        let mut out = HashSet::new();
        let mut stack: Vec<u32> = self.children.get(&pid).cloned().unwrap_or_default();
        while let Some(c) = stack.pop() {
            if c == pid || !out.insert(c) {
                continue;
            }
            stack.extend(self.children.get(&c).into_iter().flatten());
        }
        out
    }

    fn depth(&self, pid: u32) -> usize {
        self.ancestors(pid).len()
    }

    fn is_family_root(&self, pid: u32) -> bool {
        match self.parent.get(&pid) {
            None => true,
            Some(par) => self.procs[par].nname() != self.procs[&pid].nname(),
        }
    }
}

fn engine_process(info: &ProcInfo, ctx: &GraphContext) -> bool {
    match ctx.engine_protects {
        Some(f) => f(info),
        None => {
            is_strata_server_cmdline(info.cmdline.as_deref())
                || under_dir(info.exe.as_deref(), &ctx.strata_dir, &ctx.cwd)
        }
    }
}

/// TREE_PROTECTED by name; any python* interpreter counts too.
fn tree_name(nname: &str, ctx: &GraphContext) -> bool {
    ctx.tree_protected.contains(nname) || nname.starts_with("python")
}

/// Process-only protection (Rule C): system names, %SystemRoot%, unknown exe, foreign session.
fn system_protected(info: &ProcInfo, ctx: &GraphContext) -> bool {
    if ctx.system_protected.contains(&info.nname()) {
        return true;
    }
    let Some(exe) = info.exe.as_deref().filter(|e| !e.is_empty()) else { return true };
    if under_dir(Some(exe), &ctx.system_root, &ctx.cwd) || info.create_time.is_none() {
        return true;
    }
    !(ctx.session_ok)(info.pid)
}

fn released_pids(procs: &BTreeMap<u32, ProcInfo>, graph: &ProcGraph, ctx: &GraphContext) -> HashSet<u32> {
    let mut out = HashSet::new();
    let Some(me) = ctx.self_pid else { return out };
    if ctx.released.is_empty() {
        return out;
    }
    for &pid in graph.children.get(&me).into_iter().flatten() {
        let Some(ct) = procs[&pid].create_time else { continue };
        if ctx.released.iter().any(|&(rp, rct)| rp == pid && (rct - ct).abs() <= CREATE_TIME_TOLERANCE) {
            out.insert(pid);
            out.extend(graph.descendants(pid));
        }
    }
    out
}

/// (hard, rule_a): see detector.compute_protection.
fn compute_protection(procs: &BTreeMap<u32, ProcInfo>, graph: &ProcGraph, ctx: &GraphContext)
                      -> (HashSet<u32>, HashSet<u32>) {
    let mut hard = HashSet::new();
    let mut seeds = HashSet::new();
    if let Some(me) = ctx.self_pid {
        hard.insert(me);
        if procs.contains_key(&me) {
            seeds.insert(me);
            hard.extend(graph.ancestors(me));
        }
    }
    for &pid in &ctx.extra_hard_pids {
        hard.insert(pid);
        seeds.insert(pid);
    }
    for (&pid, info) in procs {
        if engine_process(info, ctx) {
            hard.insert(pid);
            seeds.insert(pid);
        }
        if tree_name(&info.nname(), ctx) {
            seeds.insert(pid);
        }
    }
    let released = released_pids(procs, graph, ctx);
    let mut rule_a = HashSet::new();
    for &s in &seeds {
        if procs.contains_key(&s) {
            let d = graph.descendants(s);
            if Some(s) == ctx.self_pid {
                rule_a.extend(d.difference(&released).copied());
            } else {
                rule_a.extend(d);
            }
        }
    }
    let hard_seeds: Vec<u32> = seeds.iter().copied().filter(|s| hard.contains(s) && procs.contains_key(s)).collect();
    for s in hard_seeds {
        let d = graph.descendants(s);
        if Some(s) == ctx.self_pid {
            hard.extend(d.difference(&released).copied());
        } else {
            hard.extend(d);
        }
    }
    (hard, rule_a)
}

/// Pure graph builder: family roots deepest-first -> disjoint candidate App trees (RAM desc).
pub fn build_apps(procs: &BTreeMap<u32, ProcInfo>, ctx: &GraphContext) -> Vec<App> {
    let graph = ProcGraph::new(procs);
    let (hard, rule_a) = compute_protection(procs, &graph, ctx);
    let cwd = ctx.cwd.as_str();
    let protected_tree =
        |pid: u32| hard.contains(&pid) || rule_a.contains(&pid) || tree_name(&procs[&pid].nname(), ctx);

    let is_root = |pid: u32| -> bool {
        if !graph.is_family_root(pid) {
            return false;
        }
        let Some(par) = graph.parent.get(&pid) else { return true };
        let (cexe, pexe) = (procs[&pid].exe.as_deref(), procs[par].exe.as_deref());
        if let Some(ckey) = game_install_key(cexe, &ctx.game_dirs, cwd) {
            // game-dir exe: fold into the parent only when both share the same install folder
            return Some(ckey) != game_install_key(pexe, &ctx.game_dirs, cwd);
        }
        // helper installed under the parent's own folder (steam.exe -> bin\cef\steamwebhelper.exe)
        let pdir = match pexe {
            Some(p) if !p.is_empty() => ntpath::dirname(&norm_path(p, cwd)),
            _ => String::new(),
        };
        if !pdir.is_empty()
            && pdir.trim_end_matches(SEP).split(SEP).count() >= 3
            && !under_dir(pexe, &ctx.system_root, cwd)
            && under_dir(cexe, &pdir, cwd)
        {
            return false;
        }
        true
    };

    let mut roots: Vec<u32> = procs.keys().copied().filter(|&p| is_root(p)).collect();
    roots.sort_by_key(|&p| (std::cmp::Reverse(graph.depth(p)), p));
    let mut assigned: HashSet<u32> = HashSet::new();
    let mut apps = Vec::new();
    for rpid in roots {
        let rinfo = &procs[&rpid];
        if protected_tree(rpid) || system_protected(rinfo, ctx) {
            continue;
        }
        let mut members = Vec::new();
        let mut dropped = false;
        let mut stack = vec![rpid];
        let mut seen = HashSet::new();
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if pid != rpid && assigned.contains(&pid) {
                continue; // nested eligible app, already carved out
            }
            if protected_tree(pid) {
                dropped = true; // Rule B
                break;
            }
            if pid != rpid && system_protected(&procs[&pid], ctx) {
                continue; // Rule C: never in the set, and what it started is not this app's
            }
            members.push(pid);
            stack.extend(graph.children.get(&pid).into_iter().flatten());
        }
        if dropped || members.is_empty() {
            continue;
        }
        let ram = members.iter().map(|m| procs[m].rss as f64).sum::<f64>() / MB;
        let vram = ctx.vram_mb.as_ref().map(|v| {
            let s: f64 = members.iter().map(|m| v.get(m).copied().unwrap_or(0.0)).sum();
            ctx.vram_cap_mb.map_or(s, |cap| s.min(cap))
        });
        let hwnds: Vec<u64> = members.iter().flat_map(|m| ctx.windows.get(m).into_iter().flatten().copied()).collect();
        let gd = if ctx.game_exclude.contains(&rinfo.nname()) {
            None
        } else {
            game_dir_match(rinfo.exe.as_deref(), &ctx.game_dirs, cwd)
        };
        let (category, reason) = if let Some(gd) = gd.filter(|_| ram >= ctx.min_game_ram_mb) {
            ("game", format!("game dir: {gd}"))
        } else if vram.is_some_and(|v| v > ctx.min_vram_mb) {
            ("gpu", "GPU memory".to_string())
        } else if !hwnds.is_empty() && ram > ctx.min_ram_mb {
            ("window", "open window".to_string())
        } else if hwnds.is_empty() && ram > BACKGROUND_MIN_RAM_MB {
            ("background", "background / tray".to_string())
        } else {
            continue;
        };
        assigned.insert(rpid);
        let mut member_pids = members.clone();
        member_pids.sort_unstable();
        apps.push(App {
            pid: rpid,
            name: rinfo.name.clone(),
            exe: rinfo.exe.clone().unwrap_or_default(),
            create_time: rinfo.create_time.unwrap_or(0.0),
            ram_mb: py_round(ram, 1),
            vram_mb: vram.map(|v| py_round(v, 1)),
            reason,
            category,
            preselect: category == "game",
            member_count: members.len(),
            member_pids,
            hwnds,
        });
    }
    apps.sort_by(|a, b| {
        b.ram_mb.total_cmp(&a.ram_mb).then_with(|| casefold(&a.name).cmp(&casefold(&b.name))).then(a.pid.cmp(&b.pid))
    });
    apps
}

#[cfg(test)]
mod basalt_protected {
    use super::*;

    /// A Basalt server started by hand (50+ GB in RAM) while Agent Start runs Strata: no engine rule covers it. A
    /// running server is kept by Rule B already (its python child is protected by name), but basalt.exe alone
    /// (running its start-up checks before the python server, or left after that server ended) is kept only by its
    /// own name.
    #[test]
    fn a_basalt_tree_is_never_a_candidate() {
        let p = |pid: u32, ppid: Option<u32>, name: &str, exe: &str, rss_mb: u64| ProcInfo {
            pid,
            name: name.into(),
            exe: Some(exe.into()),
            ppid,
            create_time: Some(f64::from(pid)),
            rss: rss_mb << 20,
            cmdline: Some(vec![exe.into()]),
        };
        let root = r"D:\basalt-nano\basalt-nemochonk-nano";
        let procs: BTreeMap<u32, ProcInfo> = [
            p(100, None, "basalt.exe", &format!(r"{root}\bin\basalt.exe"), 50_000),
            p(101, Some(100), "python.exe", &format!(r"{root}\.venv\Scripts\python.exe"), 2_000),
            p(102, Some(101), "basalt.exe", &format!(r"{root}\bin\basalt.exe"), 9_000),
            p(200, None, "bigtool.exe", r"C:\Tools\bigtool.exe", 3_000),
            p(300, None, "basalt.exe", r"C:\Basalt\bin\basalt.exe", 4_000),
        ]
        .into_iter()
        .map(|i| (i.pid, i))
        .collect();
        let apps = build_apps(&procs, &GraphContext::default());
        let pids: Vec<u32> = apps.iter().flat_map(|a| a.member_pids.clone()).collect();
        assert!(pids.contains(&200), "an ordinary large app is still offered: {pids:?}");
        for pid in [100, 101, 102, 300] {
            assert!(!pids.contains(&pid), "pid {pid} offered for closing: {pids:?}");
        }
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::Value;

    fn strs(v: &Value) -> Vec<String> {
        v.as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect()).unwrap_or_default()
    }

    #[test]
    fn parity_with_python() {
        let g = load("detector");
        let cwd = g["cwd"].as_str().unwrap();
        for c in g["helpers"].as_array().unwrap() {
            let dirs = strs(&c["dirs"]);
            let exe = c["exe"].as_str();
            assert_eq!(game_dir_match(exe, &dirs, cwd), c["match"].as_str(), "{c}");
            assert_eq!(game_install_key(exe, &dirs, cwd).as_deref(), c["key"].as_str(), "{c}");
            assert_eq!(under_dir(exe, c["dir"].as_str().unwrap(), cwd), c["under"].as_bool().unwrap(), "{c}");
        }
        let cases = g["cases"].as_array().unwrap();
        assert!(cases.len() > 50);
        for c in cases {
            let mut procs = BTreeMap::new();
            for p in c["procs"].as_array().unwrap() {
                let pid = p["pid"].as_u64().unwrap() as u32;
                procs.insert(pid, ProcInfo {
                    pid,
                    name: p["name"].as_str().unwrap().into(),
                    exe: p["exe"].as_str().map(String::from),
                    ppid: p["ppid"].as_u64().map(|x| x as u32),
                    create_time: p["ct"].as_f64(),
                    rss: p["rss"].as_u64().unwrap(),
                    cmdline: p["cmd"].as_array().map(|_| strs(&p["cmd"])),
                });
            }
            let x = &c["ctx"];
            let foreign: HashSet<u32> = x["foreign"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
            let session_ok = move |pid: u32| !foreign.contains(&pid);
            let mut tree: HashSet<String> = TREE_PROTECTED.iter().map(|s| s.to_string()).collect();
            tree.extend(strs(&x["whitelist"]));
            let ctx = GraphContext {
                self_pid: x["self"].as_u64().map(|v| v as u32),
                extra_hard_pids: x["extra"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect(),
                released: x["released"].as_array().unwrap().iter()
                    .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_f64().unwrap())).collect(),
                tree_protected: tree,
                strata_dir: x["strata_dir"].as_str().unwrap().into(),
                system_root: x["system_root"].as_str().unwrap().into(),
                game_dirs: strs(&x["game_dirs"]),
                game_exclude: strs(&x["game_exclude"]).into_iter().collect(),
                windows: x["windows"].as_object().unwrap().iter()
                    .map(|(k, v)| (k.parse().unwrap(), v.as_array().unwrap().iter().map(|h| h.as_u64().unwrap()).collect()))
                    .collect(),
                vram_mb: x["vram"].as_object().map(|o| o.iter().map(|(k, v)| (k.parse().unwrap(), v.as_f64().unwrap())).collect()),
                vram_cap_mb: x["cap"].as_f64(),
                session_ok: &session_ok,
                cwd: cwd.into(),
                ..Default::default()
            };
            let got = build_apps(&procs, &ctx);
            let want = c["apps"].as_array().unwrap();
            let show = |a: &[App]| a.iter().map(|a| format!("{}:{}:{}", a.pid, a.category, a.ram_mb)).collect::<Vec<_>>();
            assert_eq!(got.len(), want.len(), "case {}: {:?} vs {}", c["id"], show(&got), c["apps"]);
            for (a, w) in got.iter().zip(want) {
                assert_eq!(a.pid as u64, w["pid"].as_u64().unwrap(), "case {}", c["id"]);
                assert_eq!(a.category, w["category"].as_str().unwrap(), "case {}", c["id"]);
                assert_eq!(a.reason, w["reason"].as_str().unwrap(), "case {}", c["id"]);
                assert_eq!(a.ram_mb, w["ram_mb"].as_f64().unwrap(), "case {}", c["id"]);
                assert_eq!(a.vram_mb, w["vram_mb"].as_f64(), "case {}", c["id"]);
                assert_eq!(a.preselect, w["preselect"].as_bool().unwrap());
                let mp: Vec<u64> = a.member_pids.iter().map(|&p| p as u64).collect();
                let wp: Vec<u64> = w["member_pids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
                assert_eq!(mp, wp, "case {}", c["id"]);
                let mut h = a.hwnds.clone();
                h.sort_unstable();
                let mut wh: Vec<u64> = w["hwnds"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
                wh.sort_unstable();
                assert_eq!(h, wh, "case {}", c["id"]);
            }
        }
    }
}
