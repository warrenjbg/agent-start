//! `game_watch.py`: notice when the user STARTS a game (an exe under a configured game dir) while the engine serves,
//! so the app can offer (or do) the safe Turn off. Observe only: nothing here closes, ends or signals anything.
//!
//! `scan_once` is the pure core over one process list; [`GameWatcher`] is the per-arm state the app's
//! "game-watch" thread drives with one snapshot per pass (no thread here). The memory check (mem_watch) rides on
//! the same pass and the same snapshot: see [`GameWatcher::tick`].

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::detector::{game_install_key, norm, norm_path};
use crate::mem_watch::{MemReport, MemWatcher};
use crate::ntpath;

const MB: f64 = 1024.0 * 1024.0;
/// (pid, create_time) match: create_time jitter of the same process
pub const CT_TOLERANCE_S: f64 = 1.0;

/// Launchers, store clients and helpers that live inside game dirs but are not "the user started a game".
pub const LAUNCHER_NAMES: &[&str] = &[
    // Epic
    "epicgameslauncher", "epicwebhelper", "epiconlineservices", "epiconlineserviceshost",
    "epiconlineservicesuserhelper", "eosoverlayrenderer-win64-shipping", "eosoverlayrenderer-win32-shipping",
    "unrealcefsubprocess", "crashreportclient",
    // Riot
    "riotclientservices", "riotclientux", "riotclientuxrender", "riotclientcrashhandler",
    // Battle.net
    "battle.net", "battle.net launcher", "battle.net helper", "agent", "blizzardbrowser", "blizzarderror",
    // GOG Galaxy
    "galaxyclient", "galaxyclient helper", "galaxycommunication", "gog galaxy notifications renderer",
    "galaxyclientservice", "galaxyupdater",
    // generic crash reporters / redistributable installers
    "unitycrashhandler64", "unitycrashhandler32", "crashpad_handler", "vc_redist.x64", "vc_redist.x86",
    "vcredist_x64", "vcredist_x86", "dxsetup", "dotnetfx",
    // tools that live in game folders (SteamVR runtime, Unreal editor)
    "vrmonitor", "vrserver", "vrcompositor", "vrdashboard", "vrstartup", "unrealeditor", "unrealeditor-cmd",
];
/// Install folders (casefolded) that are never a game; path segments that are never a game.
pub const IGNORED_INSTALLS: &[&str] = &["steamworks shared", "wallpaper_engine", "steamvr"];
pub const IGNORED_SEGMENTS: &[&str] = &["_commonredist"];
/// Container folders game_install_key may stop at (GOG Galaxy\Games\<Game>): go one level deeper.
const GENERIC_FOLDERS: &[&str] = &["games", "common"];

/// An install's processes must together hold this much RAM before it is reported as a game; one still below it
/// QUALIFY_S after it started is reported with small = true (the app then asks instead of turning off).
pub const GAME_MIN_RAM_MB: f64 = 400.0;
pub const QUALIFY_S: f64 = 30.0;

/// One process of one snapshot: what the kernel table and the exe path give (shared by every watcher).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WProc {
    pub pid: u32,
    pub name: String,
    pub exe: Option<String>,
    /// Unix seconds
    pub create_time: Option<f64>,
    pub ppid: Option<u32>,
    pub session_id: Option<u32>,
    /// working set and private working set, bytes
    pub wset: u64,
    pub wset_private: u64,
    /// false: gone since the snapshot (fakes only; a real snapshot's rows are alive by definition)
    pub dead: bool,
}

impl WProc {
    /// RSS in MB; None when the process is gone.
    fn ram_mb(&self) -> Option<f64> {
        (!self.dead).then_some(self.wset as f64 / MB)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GameStart {
    /// exe file name, e.g. 'eldenring.exe'
    pub name: String,
    /// install folder name, e.g. 'ELDEN RING' (else exe stem)
    pub title: String,
    pub pid: u32,
    pub create_time: f64,
    pub exe: String,
    /// summed RAM of this install's reportable processes at report time
    pub ram_mb: f64,
    /// still below the RAM floor when its wait ran out: maybe not a game (ask, never turn off)
    pub small: bool,
}

/// os.path.abspath (no normcase): a relative path is read against cwd.
fn abspath(p: &str, cwd: &str) -> String {
    let full = if ntpath::isabs(p) || cwd.is_empty() { p.to_string() } else { ntpath::join(cwd, p) };
    ntpath::normpath(&full)
}

/// (key, title) for a game-dir exe, else None. key is game_install_key refined so it identifies one game.
pub fn install_of(exe: Option<&str>, game_dirs: &[String], cwd: &str) -> Option<(String, String)> {
    let exe = exe?;
    let key = game_install_key(Some(exe), game_dirs, cwd)?;
    if key.is_empty() {
        return None;
    }
    let orig = abspath(exe, cwd);
    let parts: Vec<&str> = orig.split('\\').collect();
    let last = *parts.last()?;
    let stem = {
        let s = ntpath::splitext(last).0;
        if s.is_empty() { last.to_string() } else { s.to_string() }
    };
    if key.ends_with('\\') {
        return Some((format!("{key}{}", norm(last)), stem));
    }
    let n = key.split('\\').count();
    if n >= parts.len() {
        return Some((key, stem));
    }
    let title = parts[n - 1];
    if GENERIC_FOLDERS.contains(&title.to_lowercase().as_str()) {
        if n + 1 < parts.len() {
            return Some((format!("{key}\\{}", ntpath::normcase(parts[n])), parts[n].to_string()));
        }
        return Some((format!("{key}\\{}", norm(last)), stem));
    }
    Some((key, if title.is_empty() { stem } else { title.to_string() }))
}

fn ignored(exe: &str, title: &str, cwd: &str) -> bool {
    if IGNORED_INSTALLS.contains(&title.to_lowercase().as_str()) {
        return true;
    }
    norm_path(exe, cwd).split('\\').any(|s| IGNORED_SEGMENTS.contains(&s))
}

/// The user's "not a game" names (normalised) + LAUNCHER_NAMES.
pub fn exclusions(game_exclude: &[String]) -> HashSet<String> {
    let mut out: HashSet<String> = game_exclude.iter().filter(|n| !n.is_empty()).map(|n| norm(n)).collect();
    out.extend(LAUNCHER_NAMES.iter().map(|s| s.to_string()));
    out
}

/// (proc, key, title) for in-session, non-excluded game-dir processes.
pub fn game_procs<'p>(
    procs: &'p [WProc],
    game_dirs: &[String],
    excl: &HashSet<String>,
    session_ok: Option<&dyn Fn(u32) -> bool>,
    cwd: &str,
) -> Vec<(&'p WProc, String, String)> {
    let mut out = Vec::new();
    for p in procs {
        let Some(exe) = p.exe.as_deref().filter(|e| !e.is_empty()) else { continue };
        let base = ntpath::basename(exe);
        let name = if p.name.is_empty() { base.clone() } else { p.name.clone() };
        if excl.contains(&norm(&name)) || excl.contains(&norm(&base)) {
            continue;
        }
        let Some((key, title)) = install_of(Some(exe), game_dirs, cwd) else { continue };
        if ignored(exe, &title, cwd) {
            continue;
        }
        if session_ok.is_some_and(|ok| !ok(p.pid)) {
            continue;
        }
        out.push((p, key, title));
    }
    out
}

/// config "game_exclude" as a list of non-blank strings ([] when missing or not a list).
fn exclude_list(cfg: &Value) -> Vec<String> {
    match cfg.get("game_exclude") {
        Some(Value::Array(a)) => {
            a.iter().filter_map(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(String::from).collect()
        }
        _ => Vec::new(),
    }
}

/// The file name of an exe name or path ('C:\x\Tool.exe' -> 'Tool.exe'); '' when there is none.
fn exe_name(exe: &str) -> String {
    let raw = exe.trim().trim_matches('"').trim();
    ntpath::basename(&raw.replace('/', "\\")).trim().to_string()
}

/// A copy of cfg whose "game_exclude" also names exe_name (file name only; any spelling counts once).
pub fn exclude_add(cfg: &Value, exe: &str) -> Value {
    let mut out = if cfg.is_object() { cfg.clone() } else { Value::Object(Default::default()) };
    let mut cur = exclude_list(cfg);
    let name = exe_name(exe);
    if !name.is_empty() && !cur.iter().any(|n| norm(n) == norm(&name)) {
        cur.push(name);
    }
    out["game_exclude"] = Value::from(cur);
    out
}

/// A copy of cfg whose "game_exclude" no longer names exe_name in any spelling.
pub fn exclude_remove(cfg: &Value, exe: &str) -> Value {
    let mut out = if cfg.is_object() { cfg.clone() } else { Value::Object(Default::default()) };
    let key = norm(&exe_name(exe));
    let kept: Vec<String> = exclude_list(cfg).into_iter().filter(|n| key.is_empty() || norm(n) != key).collect();
    out["game_exclude"] = Value::from(kept);
    out
}

/// Install keys of game processes created at or before `before` (None = all; an undated process counts as before).
pub fn baseline_keys(
    game_dirs: &[String],
    game_exclude: &[String],
    before: Option<f64>,
    procs: &[WProc],
    session_ok: Option<&dyn Fn(u32) -> bool>,
    cwd: &str,
) -> HashSet<String> {
    let mut out = HashSet::new();
    for (p, key, _) in game_procs(procs, game_dirs, &exclusions(game_exclude), session_ok, cwd) {
        if before.is_none_or(|b| p.create_time.is_none_or(|ct| ct <= b)) {
            out.insert(key);
        }
    }
    out
}

/// Options of [`scan_once`] beyond the process list.
#[derive(Default)]
pub struct ScanOpts<'a> {
    pub session_ok: Option<&'a dyn Fn(u32) -> bool>,
    /// wall clock, like create_time: an install whose earliest dated process started at or before it is never new
    pub arm_time: Option<f64>,
    pub min_ram_mb: f64,
    pub qualify_s: f64,
    pub cwd: &'a str,
}

/// Games to report now: one GameStart per install key not in `baseline` whose earliest live process is at least
/// min_age_s old. Returns (games, pending keys still too young or too small, install keys present in this list).
pub fn scan_once(
    baseline: &HashSet<String>,
    game_dirs: &[String],
    game_exclude: &[String],
    now: f64,
    min_age_s: f64,
    procs: &[WProc],
    o: &ScanOpts,
) -> (Vec<GameStart>, Vec<String>, HashSet<String>) {
    let mut present = HashSet::new();
    let mut groups: Vec<(String, Vec<(&WProc, String)>)> = Vec::new();
    for (p, key, title) in game_procs(procs, game_dirs, &exclusions(game_exclude), o.session_ok, o.cwd) {
        present.insert(key.clone());
        if baseline.contains(&key) {
            continue;
        }
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push((p, title)),
            None => groups.push((key, vec![(p, title)])),
        }
    }
    let mut out = Vec::new();
    let mut pending = Vec::new();
    for (key, members) in groups {
        let dated: Vec<(f64, &WProc, &str)> =
            members.iter().filter_map(|(p, t)| p.create_time.map(|ct| (ct, *p, t.as_str()))).collect();
        if dated.is_empty() {
            continue;
        }
        let first = dated.iter().map(|d| d.0).fold(f64::INFINITY, f64::min);
        if o.arm_time.is_some_and(|a| first <= a) {
            continue; // started before the arm moment: never a new game
        }
        let mut old: Vec<&(f64, &WProc, &str)> = dated.iter().filter(|d| now - d.0 >= min_age_s).collect();
        if old.is_empty() {
            pending.push(key);
            continue;
        }
        old.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.pid.cmp(&b.1.pid)));
        let alive: Vec<(f64, &WProc, &str, f64)> =
            old.iter().filter_map(|(ct, p, t)| p.ram_mb().map(|r| (*ct, *p, *t, r))).collect();
        if alive.is_empty() {
            continue;
        }
        let total: f64 = alive.iter().map(|a| a.3).sum();
        let small = total < o.min_ram_mb;
        if small && now - first < min_age_s + o.qualify_s {
            pending.push(key); // maybe a game still loading: measure again next pass
            continue;
        }
        let (ct, p, title, _) = alive[0];
        let exe = p.exe.clone().unwrap_or_default();
        let name = if p.name.is_empty() { ntpath::basename(&exe) } else { p.name.clone() };
        out.push(GameStart {
            name,
            title: title.to_string(),
            pid: p.pid,
            create_time: ct,
            exe,
            ram_mb: crate::pyutil::py_round(total, 1),
            small,
        });
    }
    out.sort_by(|a, b| a.create_time.total_cmp(&b.create_time).then(a.pid.cmp(&b.pid)));
    (out, pending, present)
}

/// What an alert was about, for [`GameWatcher::seen_running`].
pub trait Source {
    fn pid_ct(&self) -> Option<(u32, f64)>;
    fn members(&self) -> Vec<(u32, f64)> {
        Vec::new()
    }
    fn exe(&self) -> Option<&str>;
}

impl Source for GameStart {
    fn pid_ct(&self) -> Option<(u32, f64)> {
        Some((self.pid, self.create_time))
    }
    fn exe(&self) -> Option<&str> {
        Some(&self.exe)
    }
}

/// The last good pass: (monotonic time, {pid: create_time}, install keys present - None when the game check did not
/// run -, the game dirs it used).
type LastPass = (f64, HashMap<u32, f64>, Option<HashSet<String>>, Vec<String>);

/// What one pass found: games and memory reports to deliver, and the delay before the next pass.
#[derive(Debug, Default)]
pub struct TickOut {
    pub games: Vec<GameStart>,
    pub reports: Vec<MemReport>,
    pub delay_s: f64,
}

/// The game watcher's state across passes (`GameWatcher` in Python, without its thread). The caller holds it under
/// one lock for a whole pass, so arm / disarm never interleave with a pass.
#[derive(Debug)]
pub struct GameWatcher {
    pub min_ram_mb: f64,
    pub qualify_s: f64,
    pub interval_s: f64,
    pub min_age_s: f64,
    armed: bool,
    /// bumped by every arm() / disarm(): a pass whose snapshot began under another generation is dropped
    generation: u64,
    arm_time: f64,
    /// baseline + reported keys for the current arm (None = no baseline yet)
    seen: Option<HashSet<String>>,
    /// install keys reported as small this arm (asked once, still watched)
    small: HashSet<String>,
    last: Option<LastPass>,
    /// install keys reported this serving session, by this watcher or claimed by the memory check
    claimed: HashSet<String>,
    pub scans: u64,
}

impl Default for GameWatcher {
    fn default() -> Self {
        Self::new(3.0, 2.0, GAME_MIN_RAM_MB, QUALIFY_S)
    }
}

impl GameWatcher {
    pub fn new(interval_s: f64, min_age_s: f64, min_ram_mb: f64, qualify_s: f64) -> Self {
        Self {
            min_ram_mb: min_ram_mb.max(0.0),
            qualify_s: qualify_s.max(0.0),
            interval_s: interval_s.max(0.2),
            min_age_s: min_age_s.max(0.0),
            armed: false,
            generation: 0,
            arm_time: 0.0,
            seen: None,
            small: HashSet::new(),
            last: None,
            claimed: HashSet::new(),
            scans: 0,
        }
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Start alerting on games started from now on (`now_wall`: Unix seconds); anything running now never alerts.
    /// `co_on`: the memory check is armed (then the claims registry is the same session's).
    pub fn arm(&mut self, now_wall: f64, co_on: bool) {
        if !co_on && !self.armed {
            self.claimed.clear(); // a new serving session
        }
        self.generation += 1;
        self.armed = true;
        self.arm_time = now_wall;
        self.seen = None;
        self.small.clear();
    }

    pub fn disarm(&mut self) {
        self.generation += 1;
        self.armed = false;
        self.seen = None;
        self.small.clear();
    }

    /// The memory check was armed: a fresh claims registry if games are not armed either (a new session).
    pub fn co_armed(&mut self) {
        if !self.armed {
            self.claimed.clear();
        }
    }

    pub fn claim_game_keys<I: IntoIterator<Item = String>>(&mut self, keys: I) {
        self.claimed.extend(keys.into_iter().filter(|k| !k.is_empty()));
    }

    pub fn game_key_claimed(&self, key: &str) -> bool {
        self.claimed.contains(key)
    }

    /// Was the game / app `src` still running at the last pass? Reads only what that pass recorded. None when there
    /// is no pass younger than max_age_s (default: three intervals, at least 10 s) or src names nothing to check.
    pub fn seen_running(&self, src: &dyn Source, now_mono: f64, max_age_s: Option<f64>) -> Option<bool> {
        let (at, alive, present, dirs) = self.last.as_ref()?;
        let limit = max_age_s.unwrap_or_else(|| (3.0 * self.interval_s).max(10.0));
        if now_mono - at > limit {
            return None;
        }
        let mut wanted: Vec<(u32, f64)> = src.pid_ct().into_iter().collect();
        wanted.extend(src.members());
        let mut checked = !wanted.is_empty();
        for (pid, ct) in wanted {
            if alive.get(&pid).is_some_and(|seen| (seen - ct).abs() <= CT_TOLERANCE_S) {
                return Some(true);
            }
        }
        if let (Some(present), Some(exe)) = (present, src.exe().filter(|e| !e.is_empty()))
            && let Some((key, _)) = install_of(Some(exe), dirs, "")
        {
            checked = true;
            if present.contains(&key) {
                return Some(true);
            }
        }
        checked.then_some(false)
    }

    /// One pass over one snapshot (taken while the generation was `generation`): the memory check's grouping first (it
    /// re-claims games inside apps it reported), the game check, then the memory decision. A failed or empty
    /// snapshot is no observation (None). `env` carries the memory check's inputs; `co` is the memory check when
    /// it is armed.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        generation: u64,
        procs: Option<&[WProc]>,
        game_dirs: &[String],
        game_exclude: &[String],
        now_wall: f64,
        now_mono: f64,
        session_ok: &dyn Fn(u32) -> bool,
        cwd: &str,
        mut co: Option<(&mut MemWatcher, &crate::mem_watch::MemEnv)>,
    ) -> TickOut {
        let mut out = TickOut { delay_s: self.interval_s, ..Default::default() };
        if generation != self.generation {
            out.delay_s = 0.0; // armed / disarmed while the snapshot was taken: take a new one
            return out;
        }
        let co_on = co.as_ref().is_some_and(|(m, _)| m.armed());
        if !self.armed && !co_on {
            out.delay_s = 0.0;
            return out;
        }
        let Some(procs) = procs.filter(|p| !p.is_empty()) else {
            return out; // a failed or empty table: a baseline from it would make every running game look new
        };
        if co_on && let Some((m, env)) = co.as_mut() {
            let claimed = m.begin(procs, env, &self.claimed);
            self.claim_game_keys(claimed);
        }
        let mut present = None;
        let mut pending = Vec::new();
        if self.armed {
            let mut pres = HashSet::new();
            let seen = match self.seen.take() {
                Some(s) => s,
                None => baseline_keys(game_dirs, game_exclude, Some(self.arm_time), procs, Some(session_ok), cwd),
            };
            let opts = ScanOpts {
                session_ok: Some(session_ok),
                arm_time: Some(self.arm_time),
                min_ram_mb: self.min_ram_mb,
                qualify_s: self.qualify_s,
                cwd,
            };
            let (found, pend, p) = scan_once(&seen, game_dirs, game_exclude, now_wall, self.min_age_s, procs, &opts);
            self.seen = Some(seen);
            pending = pend;
            pres.extend(p);
            for g in found {
                let key = install_of(Some(&g.exe), game_dirs, cwd).map(|k| k.0);
                if let Some(k) = &key {
                    if g.small {
                        // a small report only asks: the install stays unseen and unclaimed, so it is measured again
                        // every pass and reported once more (not small) if it grows past the floor
                        if !self.small.insert(k.clone()) {
                            continue;
                        }
                    } else {
                        let seen = self.seen.as_mut().expect("set above");
                        if !seen.insert(k.clone()) {
                            continue;
                        }
                        if !self.claimed.insert(k.clone()) {
                            continue; // inside an app the memory check already reported
                        }
                    }
                }
                out.games.push(g);
            }
            present = Some(pres);
        }
        if co_on && let Some((m, env)) = co.as_mut() {
            let (reports, keys) = m.decide(now_mono, env, &self.claimed);
            self.claim_game_keys(keys);
            out.reports = reports;
        }
        let alive: HashMap<u32, f64> = procs.iter().filter_map(|p| p.create_time.map(|ct| (p.pid, ct))).collect();
        let dirs = if present.is_some() { game_dirs.to_vec() } else { Vec::new() };
        self.last = Some((now_mono, alive, present, dirs));
        self.scans += 1;
        if !pending.is_empty() {
            out.delay_s = (self.min_age_s + 0.1).min(self.interval_s).max(0.25);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_000_000.0;
    const STEAM: &str = r"C:\Program Files (x86)\Steam\steamapps\common";

    fn dirs() -> Vec<String> {
        ["steamapps", "Epic Games", "Riot Games", "XboxGames", "GOG Galaxy", "Battle.net"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn fp(pid: u32, exe: &str, age: f64, ram: f64) -> WProc {
        WProc {
            pid,
            name: exe.replace('/', "\\").rsplit('\\').next().unwrap().to_string(),
            exe: Some(exe.to_string()),
            create_time: Some(NOW - age),
            wset: (ram * MB) as u64,
            ..Default::default()
        }
    }

    fn scan(base: &[&str], dirs: &[String], excl: &[&str], now: f64, procs: &[WProc], o: &ScanOpts) -> Vec<GameStart> {
        let b: HashSet<String> = base.iter().map(|s| s.to_string()).collect();
        let e: Vec<String> = excl.iter().map(|s| s.to_string()).collect();
        scan_once(&b, dirs, &e, now, 2.0, procs, o).0
    }

    fn titles(g: &[GameStart]) -> Vec<&str> {
        g.iter().map(|g| g.title.as_str()).collect()
    }

    #[test]
    fn pure_scan() {
        let d = dirs();
        let o = ScanOpts::default();
        let elden = fp(10, &format!(r"{STEAM}\ELDEN RING\Game\eldenring.exe"), 10.0, 900.0);
        let other = fp(11, r"C:\Program Files\Mozilla Firefox\firefox.exe", 10.0, 100.0);
        let res = scan(&[], &d, &[], NOW, &[elden.clone(), other.clone()], &o);
        assert_eq!(res.len(), 1, "new game reported");
        let g = &res[0];
        assert_eq!(
            (g.name.as_str(), g.title.as_str(), g.pid, g.create_time, g.exe.as_str(), g.ram_mb),
            ("eldenring.exe", "ELDEN RING", 10, NOW - 10.0, elden.exe.as_deref().unwrap(), 900.0)
        );
        let key = install_of(elden.exe.as_deref(), &d, "").unwrap().0;
        assert!(scan(&[&key], &d, &[], NOW, std::slice::from_ref(&elden), &o).is_empty(), "baseline game not reported");
        let all = [elden.clone(), other.clone()];
        assert_eq!(baseline_keys(&d, &[], None, &all, None, ""), [key.clone()].into());
        assert!(baseline_keys(&d, &[], Some(NOW - 20.0), std::slice::from_ref(&elden), None, "").is_empty());
        assert_eq!(baseline_keys(&d, &[], Some(NOW - 5.0), std::slice::from_ref(&elden), None, ""), [key].into());

        let wp = fp(12, &format!(r"{STEAM}\wallpaper_engine\wallpaper64.exe"), 10.0, 100.0);
        let wp2 = fp(13, &format!(r"{STEAM}\Other\Wallpaper32.EXE"), 10.0, 100.0);
        assert!(scan(&[], &d, &["wallpaper64.exe", "WALLPAPER32"], NOW, &[wp, wp2], &o).is_empty(), "excluded");
        let non = [other.clone(), fp(14, r"C:\Games\MyGame\game.exe", 10.0, 1.0),
                   fp(15, r"C:\steamapps_backup\x\y.exe", 10.0, 1.0)];
        assert!(scan(&[], &d, &[], NOW, &non, &o).is_empty(), "non-game dir not reported");

        let a = fp(20, &format!(r"{STEAM}\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe"), 8.0, 3000.0);
        let b = fp(21, &format!(r"{STEAM}\Cyberpunk 2077\REDprelauncher.exe"), 9.0, 50.0);
        let res = scan(&[], &d, &[], NOW, &[a, b], &o);
        assert_eq!(res.len(), 1, "two exes of one install -> one alert");
        assert_eq!((res[0].pid, res[0].title.as_str(), res[0].ram_mb), (21, "Cyberpunk 2077", 3050.0));

        let y = fp(30, &format!(r"{STEAM}\Hades\Hades.exe"), 0.5, 100.0);
        let (g, pend, _) = scan_once(&HashSet::new(), &d, &[], NOW, 2.0, std::slice::from_ref(&y), &o);
        assert!(g.is_empty() && pend == [install_of(y.exe.as_deref(), &d, "").unwrap().0], "too young: pending");
        assert_eq!(scan(&[], &d, &[], NOW + 3.0, std::slice::from_ref(&y), &o).iter().map(|g| g.pid).collect::<Vec<_>>(), [30]);
        let mixed = scan(&[], &d, &[], NOW, &[y, fp(31, &format!(r"{STEAM}\Hades\x64\Hades2.exe"), 5.0, 1.0)], &o);
        assert_eq!(mixed.iter().map(|g| g.pid).collect::<Vec<_>>(), [31]);

        let up = fp(32, r"D:\SteamLibrary\STEAMAPPS\COMMON\Portal 2\portal2.exe", 10.0, 100.0);
        assert_eq!(titles(&scan(&[], &["SteamApps".into()], &[], NOW, std::slice::from_ref(&up), &o)), ["Portal 2"]);
        let odd: Vec<String> = ["/steamapps/", "", "  "].iter().map(|s| s.to_string()).collect();
        assert_eq!(scan(&[], &odd, &[], NOW, std::slice::from_ref(&up), &o).len(), 1, "slashes stripped, blanks ignored");
        assert!(scan(&[], &[], &[], NOW, &[up], &o).is_empty(), "no game dirs");

        let mut dead = fp(40, &format!(r"{STEAM}\Dead\dead.exe"), 10.0, 100.0);
        dead.dead = true;
        assert!(scan(&[], &d, &[], NOW, &[dead], &o).is_empty(), "dead process not reported");
        let not10 = |pid: u32| pid != 10;
        let os = ScanOpts { session_ok: Some(&not10), ..Default::default() };
        assert!(scan(&[], &d, &[], NOW, std::slice::from_ref(&elden), &os).is_empty(), "session filter");
        let mut noexe = fp(41, "x.exe", 9.0, 1.0);
        noexe.exe = None;
        let mut noct = fp(42, &format!(r"{STEAM}\Y\y.exe"), 9.0, 1.0);
        noct.create_time = None;
        assert!(scan(&[], &d, &[], NOW, &[noexe, noct, WProc::default()], &o).is_empty(), "exe/ct None skipped");

        let epic = r"C:\Program Files\Epic Games";
        let mut l = vec![
            fp(50, &format!(r"{epic}\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe"), 10.0, 100.0),
            fp(51, &format!(r"{epic}\Launcher\Engine\Binaries\Win64\EpicWebHelper.exe"), 10.0, 100.0),
            fp(52, r"C:\Riot Games\Riot Client\RiotClientServices.exe", 10.0, 100.0),
            fp(53, r"C:\Program Files (x86)\Battle.net\Battle.net.exe", 10.0, 100.0),
            fp(54, &format!(r"{STEAM}\Steamworks Shared\_CommonRedist\DirectX\Jun2010\DXSETUP.exe"), 10.0, 100.0),
            fp(55, &format!(r"{STEAM}\SomeGame\_CommonRedist\vcredist\2019\VC_redist.x64.exe"), 10.0, 100.0),
        ];
        assert!(scan(&[], &d, &[], NOW, &l, &o).is_empty(), "launchers never alert");
        l.push(fp(56, &format!(r"{epic}\Fortnite\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe"),
                  10.0, 100.0));
        assert_eq!(titles(&scan(&[], &d, &[], NOW, &l, &o)), ["Fortnite"]);

        let gog = r"C:\Program Files (x86)\GOG Galaxy\Games";
        let res = scan(&[], &d, &[], NOW, &[fp(60, &format!(r"{gog}\Witcher 3\bin\x64\witcher3.exe"), 10.0, 1.0),
                                            fp(61, &format!(r"{gog}\Cyberpunk\bin\x64\cp.exe"), 10.0, 1.0)], &o);
        let mut t = titles(&res);
        t.sort();
        assert_eq!(t, ["Cyberpunk", "Witcher 3"], "GOG container: one alert per game folder");
        assert_eq!(titles(&scan(&[], &["MyGames".into()], &[], NOW, &[fp(62, r"D:\MyGames\tetris.exe", 10.0, 1.0)],
                                &o)), ["tetris"]);
        let halo = fp(63, r"C:\XboxGames\Halo Infinite\Content\HaloInfinite.exe", 10.0, 1.0);
        assert_eq!(titles(&scan(&[], &d, &[], NOW, &[halo], &o)), ["Halo Infinite"]);
        let two = [fp(71, &format!(r"{STEAM}\B\b.exe"), 3.0, 1.0), fp(70, &format!(r"{STEAM}\A\a.exe"), 6.0, 1.0)];
        assert_eq!(titles(&scan(&[], &d, &[], NOW, &two, &o)), ["A", "B"]);

        let arm = ScanOpts { arm_time: Some(NOW - 20.0), ..Default::default() };
        let pre = fp(80, &format!(r"{STEAM}\Pre\pre.exe"), 30.0, 1.0);
        assert!(scan(&[], &d, &[], NOW, std::slice::from_ref(&pre), &arm).is_empty(), "started before the arm");
        let pre2 = fp(81, &format!(r"{STEAM}\Pre\bin\pre_x64.exe"), 5.0, 1.0);
        assert!(scan(&[], &d, &[], NOW, &[pre, pre2], &arm).is_empty(), "new process of a pre-arm install");
        let post = fp(82, &format!(r"{STEAM}\Post\post.exe"), 10.0, 1.0);
        assert_eq!(titles(&scan(&[], &d, &[], NOW, &[post], &arm)), ["Post"]);
        let edge = fp(83, &format!(r"{STEAM}\Edge\edge.exe"), 20.0, 1.0);
        assert!(scan(&[], &d, &[], NOW, &[edge], &arm).is_empty(), "exactly at the arm moment counts as before");
    }

    #[test]
    fn ram_floor() {
        let d = dirs();
        let fl = ScanOpts { min_ram_mb: 400.0, qualify_s: 30.0, ..Default::default() };
        let tool = fp(1, &format!(r"{STEAM}\ModTool\modtool.exe"), 5.0, 120.0);
        let (g, pend, _) = scan_once(&HashSet::new(), &d, &[], NOW, 2.0, std::slice::from_ref(&tool), &fl);
        assert!(g.is_empty() && pend.len() == 1);
        let game = fp(2, &format!(r"{STEAM}\Hades\Hades.exe"), 5.0, 900.0);
        let r = scan(&[], &d, &[], NOW, &[game], &fl);
        assert_eq!(r.iter().map(|g| (g.title.as_str(), g.small)).collect::<Vec<_>>(), [("Hades", false)]);
        let parts = [fp(3, &format!(r"{STEAM}\Two\a.exe"), 5.0, 250.0),
                     fp(4, &format!(r"{STEAM}\Two\b.exe"), 4.0, 200.0)];
        assert_eq!(scan(&[], &d, &[], NOW, &parts, &fl).iter().map(|g| g.small).collect::<Vec<_>>(), [false]);
        let old = fp(5, &format!(r"{STEAM}\ModTool\modtool.exe"), 32.5, 120.0);
        let r = scan(&[], &d, &[], NOW, &[old], &fl);
        let got: Vec<_> = r.iter().map(|g| (g.title.as_str(), g.small, g.ram_mb)).collect();
        assert_eq!(got, [("ModTool", true, 120.0)]);
        assert_eq!(scan(&[], &d, &[], NOW, &[tool], &ScanOpts::default()).iter().map(|g| g.small).collect::<Vec<_>>(),
                   [false]);
        let w = GameWatcher::default();
        assert_eq!((w.min_ram_mb, w.qualify_s), (GAME_MIN_RAM_MB, QUALIFY_S));
    }

    fn pass(w: &mut GameWatcher, procs: &[WProc], now: f64) -> Vec<GameStart> {
        let generation = w.generation();
        w.tick(generation, Some(procs), &dirs(), &[], now, now, &|_| true, "", None).games
    }

    #[test]
    fn watcher_floor_and_small_reports() {
        let mut w = GameWatcher::new(3.0, 0.0, 400.0, 30.0);
        let explorer = fp(9, r"C:\Windows\explorer.exe", 100.0, 10.0);
        w.arm(NOW, false);
        assert!(pass(&mut w, std::slice::from_ref(&explorer), NOW).is_empty());
        let mut loading = fp(10, &format!(r"{STEAM}\Slow\slow.exe"), 0.0, 150.0);
        loading.create_time = Some(NOW + 0.001);
        assert!(pass(&mut w, &[explorer.clone(), loading.clone()], NOW + 1.0).is_empty(), "still small: not yet");
        loading.wset = (2500.0 * MB) as u64;
        let g = pass(&mut w, &[explorer.clone(), loading.clone()], NOW + 2.0);
        assert_eq!(g.iter().map(|g| (g.title.as_str(), g.small)).collect::<Vec<_>>(), [("Slow", false)]);
        assert!(pass(&mut w, &[explorer.clone(), loading], NOW + 3.0).is_empty(), "once per arm");

        let mut w2 = GameWatcher::new(3.0, 0.0, 400.0, 0.0);
        w2.arm(NOW, false);
        pass(&mut w2, std::slice::from_ref(&explorer), NOW);
        let mut lnch = fp(11, &format!(r"{STEAM}\Grow\launcher.exe"), 0.0, 150.0);
        lnch.create_time = Some(NOW + 0.001);
        let mut all = pass(&mut w2, &[explorer.clone(), lnch.clone()], NOW + 1.0);
        all.extend(pass(&mut w2, &[explorer.clone(), lnch.clone()], NOW + 2.0));
        assert_eq!(all.iter().map(|g| (g.title.as_str(), g.small)).collect::<Vec<_>>(), [("Grow", true)]);
        let key = install_of(lnch.exe.as_deref(), &dirs(), "").unwrap().0;
        assert!(!w2.game_key_claimed(&key), "a small report does not claim the install");
        lnch.wset = (20000.0 * MB) as u64;
        all.extend(pass(&mut w2, &[explorer.clone(), lnch.clone()], NOW + 3.0));
        all.extend(pass(&mut w2, &[explorer, lnch], NOW + 4.0));
        assert_eq!(all.iter().map(|g| (g.title.as_str(), g.small)).collect::<Vec<_>>(),
                   [("Grow", true), ("Grow", false)]);
        assert!(w2.game_key_claimed(&key));
    }

    #[test]
    fn watcher_failed_snapshot_and_generations() {
        let mut w = GameWatcher::new(3.0, 0.0, 0.0, 0.0);
        let game = fp(10, &format!(r"{STEAM}\Old\old.exe"), 100.0, 900.0);
        w.arm(NOW, false);
        let generation = w.generation();
        let out = w.tick(generation, None, &dirs(), &[], NOW, NOW, &|_| true, "", None);
        assert!(out.games.is_empty() && w.scans == 0 && w.seen.is_none(), "failed snapshot: no baseline");
        let out = w.tick(generation, Some(&[]), &dirs(), &[], NOW, NOW, &|_| true, "", None);
        assert!(out.games.is_empty() && w.scans == 0, "empty snapshot: no pass");
        assert!(pass(&mut w, std::slice::from_ref(&game), NOW + 1.0).is_empty(), "a running game is baseline");
        let mut new = fp(11, &format!(r"{STEAM}\New\new.exe"), 0.0, 900.0);
        new.create_time = Some(NOW + 2.0);
        let stale = w.generation();
        w.disarm();
        w.arm(NOW + 3.0, false);
        let out = w.tick(stale, Some(&[game.clone(), new.clone()]), &dirs(), &[], NOW + 4.0, NOW + 4.0, &|_| true, "",
                         None);
        assert!(out.games.is_empty() && out.delay_s == 0.0, "a snapshot from before a re-arm is dropped");
        // re-armed after the new game started: it is baseline now
        assert!(pass(&mut w, &[game, new], NOW + 5.0).is_empty());
        w.disarm();
        let generation = w.generation();
        let out = w.tick(generation, Some(&[fp(12, &format!(r"{STEAM}\X\x.exe"), 1.0, 900.0)]), &dirs(), &[], NOW, NOW,
                         &|_| true, "", None);
        assert!(out.games.is_empty() && out.delay_s == 0.0, "disarmed: no pass");
    }

    struct Rep {
        pid: u32,
        ct: f64,
        exe: String,
        members: Vec<(u32, f64)>,
    }
    impl Source for Rep {
        fn pid_ct(&self) -> Option<(u32, f64)> {
            Some((self.pid, self.ct))
        }
        fn members(&self) -> Vec<(u32, f64)> {
            self.members.clone()
        }
        fn exe(&self) -> Option<&str> {
            Some(&self.exe)
        }
    }
    struct Nothing;
    impl Source for Nothing {
        fn pid_ct(&self) -> Option<(u32, f64)> {
            None
        }
        fn exe(&self) -> Option<&str> {
            None
        }
    }

    #[test]
    fn seen_running() {
        let mut w = GameWatcher::new(3.0, 0.0, 0.0, 0.0);
        let g = GameStart { name: "hades.exe".into(), title: "Hades".into(), pid: 10, create_time: NOW - 10.0,
                            exe: format!(r"{STEAM}\Hades\Hades.exe"), ram_mb: 900.0, small: false };
        assert_eq!(w.seen_running(&g, NOW, None), None, "no pass yet");
        w.arm(NOW, false);
        pass(&mut w, &[fp(10, &g.exe, 10.0, 100.0)], NOW);
        assert_eq!(w.seen_running(&g, NOW, None), Some(true));
        pass(&mut w, &[fp(11, &format!(r"{STEAM}\Hades\x64\Hades2.exe"), 10.0, 100.0)], NOW);
        assert_eq!(w.seen_running(&g, NOW, None), Some(true), "a relaunch of the same install");
        pass(&mut w, &[fp(12, r"C:\Windows\explorer.exe", 10.0, 1.0), fp(10, r"C:\Other\reused.exe", 1.0, 1.0)], NOW);
        assert_eq!(w.seen_running(&g, NOW, None), Some(false), "pid reused by another start");
        let rep = Rep { pid: 700, ct: NOW - 50.0, exe: r"C:\B\blender.exe".into(),
                        members: vec![(700, NOW - 50.0), (701, NOW - 49.0)] };
        pass(&mut w, &[fp(12, r"C:\Windows\explorer.exe", 10.0, 1.0), fp(701, r"C:\B\b.exe", 49.0, 1.0)], NOW);
        assert_eq!(w.seen_running(&rep, NOW, None), Some(true));
        pass(&mut w, &[fp(12, r"C:\Windows\explorer.exe", 10.0, 1.0)], NOW);
        assert_eq!(w.seen_running(&rep, NOW, None), Some(false));
        assert_eq!(w.seen_running(&Nothing, NOW, None), None);
        assert_eq!(w.seen_running(&g, NOW, Some(-1.0)), None, "a stale pass");
        assert_eq!(w.seen_running(&g, NOW + 11.0, None), None, "older than three intervals / 10 s");
    }

    #[test]
    fn exclude_helpers() {
        use serde_json::json;
        let cfg = json!({"game_dirs": ["steamapps"], "game_exclude": ["Wallpaper64.exe"]});
        let out = exclude_add(&cfg, "ModTool.exe");
        assert_eq!(out["game_exclude"], json!(["Wallpaper64.exe", "ModTool.exe"]));
        assert_eq!(out["game_dirs"], json!(["steamapps"]));
        assert_eq!(cfg["game_exclude"], json!(["Wallpaper64.exe"]));
        let path = format!(r"{STEAM}\ModTool\ModTool.exe");
        assert_eq!(exclude_add(&json!({}), &path)["game_exclude"], json!(["ModTool.exe"]));
        assert_eq!(exclude_add(&cfg, "WALLPAPER64")["game_exclude"], json!(["Wallpaper64.exe"]));
        assert_eq!(exclude_add(&cfg, "  ")["game_exclude"], json!(["Wallpaper64.exe"]));
        assert_eq!(exclude_add(&json!({"game_exclude": "x"}), "a.exe")["game_exclude"], json!(["a.exe"]));
        let out = exclude_remove(&json!({"game_exclude": ["ModTool.exe", "Other.exe", "MODTOOL"]}), "modtool");
        assert_eq!(out["game_exclude"], json!(["Other.exe"]));
        assert_eq!(exclude_remove(&cfg, "nope.exe")["game_exclude"], json!(["Wallpaper64.exe"]));
        assert_eq!(exclude_remove(&cfg, "")["game_exclude"], json!(["Wallpaper64.exe"]));
        let added: Vec<String> = exclude_add(&cfg, "ModTool.exe")["game_exclude"].as_array().unwrap().iter()
            .map(|v| v.as_str().unwrap().to_string()).collect();
        let r = scan_once(&HashSet::new(), &dirs(), &added, NOW, 2.0,
                          &[fp(1, &format!(r"{STEAM}\ModTool\modtool.exe"), 10.0, 1.0)], &ScanOpts::default());
        assert!(r.0.is_empty(), "an added name is honoured by the scan");
    }
}
