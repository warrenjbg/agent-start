//! What is using the RAM besides the engine (ram_breakdown.py): process working sets grouped by executable, and the
//! rows the memory list shows (the TOP_N biggest groups, "Other", "System / kernel"). Pure: the process table is
//! read by the system crate and handed in.

pub const TOP_N: usize = 8;
/// seconds between two scans while the window is visible
pub const SCAN_S: f64 = 30.0;
const MB: f64 = 1_048_576.0;

/// One executable group: display spelling, summed working sets (MB), how many processes.
#[derive(Debug, Clone, PartialEq)]
pub struct AppRam {
    pub name: String,
    pub mb: f64,
    pub count: usize,
}

/// One pass over the process table: every non-engine group (biggest first) and the engine's own share.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RamScan {
    pub groups: Vec<AppRam>,
    pub engine_mb: f64,
    pub engine_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    App,
    Other,
    System,
}

/// One line of the list. rank: the app's place (0 = biggest; its colour), -1 for Other / System.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: Kind,
    pub label: String,
    pub mb: f64,
    pub count: usize,
    pub rank: i32,
}

fn fold(s: &str) -> String {
    // Python casefold(); Unicode lower case stands in (the same for every executable name in practice)
    s.to_lowercase()
}

/// The group's spelling: the process name without ".exe"; "unknown" for nothing usable.
pub fn display_name(name: &str) -> String {
    let t = name.trim().replace('\\', "/");
    let mut base: String = t.rsplit('/').next().unwrap_or("").to_string();
    if fold(&base).ends_with(".exe") {
        let n = base.chars().count();
        base = base.chars().take(n - 4).collect();
    }
    if base.is_empty() { "unknown".into() } else { base }
}

fn to_mb(bytes: f64) -> Option<f64> {
    let mb = bytes / MB;
    (mb.is_finite() && mb > 0.0).then_some(mb)
}

/// Fold (process name, working-set bytes) pairs by executable name (case-insensitive), biggest total first (ties by
/// name). Junk sizes are skipped; the spelling of a group's biggest process wins.
pub fn group<'a>(entries: impl IntoIterator<Item = (&'a str, f64)>) -> Vec<AppRam> {
    // key -> (display, mb, count, biggest member mb); insertion order kept like a Python dict
    let mut keys: Vec<String> = Vec::new();
    let mut buckets: std::collections::HashMap<String, (String, f64, usize, f64)> = Default::default();
    for (name, size) in entries {
        let Some(mb) = to_mb(size) else { continue };
        let disp = display_name(name);
        let key = fold(&disp);
        match buckets.get_mut(&key) {
            None => {
                keys.push(key.clone());
                buckets.insert(key, (disp, mb, 1, mb));
            }
            Some(b) => {
                b.1 += mb;
                b.2 += 1;
                if mb > b.3 {
                    b.0 = disp;
                    b.3 = mb;
                }
            }
        }
    }
    let mut out: Vec<AppRam> = keys
        .into_iter()
        .map(|k| {
            let b = buckets.remove(&k).unwrap();
            AppRam { name: b.0, mb: b.1, count: b.2 }
        })
        .collect();
    out.sort_by(|a, b| b.mb.total_cmp(&a.mb).then_with(|| fold(&a.name).cmp(&fold(&b.name))));
    out
}

/// One pass: every process grouped by executable, the engine's pids counted apart. procs: (pid, name, bytes).
pub fn scan<'a>(engine_pids: &[u32], procs: impl IntoIterator<Item = (u32, &'a str, f64)>) -> RamScan {
    let mut entries = Vec::new();
    let (mut eng_mb, mut eng_n) = (0.0, 0);
    for (pid, name, size) in procs {
        if engine_pids.contains(&pid) {
            eng_mb += to_mb(size).unwrap_or(0.0);
            eng_n += 1;
        } else {
            entries.push((name, size));
        }
    }
    RamScan { groups: group(entries), engine_mb: eng_mb, engine_count: eng_n }
}

/// The list's rows for one scan: the `top` biggest groups, Other, then System / kernel.
/// used_mb: physical RAM in use (total - available); engine_mb: what the bar books to the engine (None = the scan's
/// own engine working sets). System = used - engine - every group, shown when above 0.5 MB.
pub fn breakdown(result: Option<&RamScan>, used_mb: Option<f64>, engine_mb: Option<f64>, top: usize) -> Vec<Row> {
    let Some(result) = result else { return Vec::new() };
    let groups = &result.groups;
    let k = top.min(groups.len());
    let mut rows: Vec<Row> = groups[..k]
        .iter()
        .enumerate()
        .map(|(i, g)| Row { kind: Kind::App, label: g.name.clone(), mb: g.mb, count: g.count, rank: i as i32 })
        .collect();
    let rest = &groups[k..];
    if !rest.is_empty() {
        rows.push(Row {
            kind: Kind::Other,
            label: format!("Other ({})", rest.len()),
            mb: rest.iter().map(|g| g.mb).sum(),
            count: rest.iter().map(|g| g.count).sum(),
            rank: -1,
        });
    }
    if let Some(used) = used_mb.filter(|u| u.is_finite()) {
        let eng = engine_mb.unwrap_or(result.engine_mb);
        let system = used - eng.max(0.0) - groups.iter().map(|g| g.mb).sum::<f64>();
        if system > 0.5 {
            rows.push(Row { kind: Kind::System, label: "System / kernel".into(), mb: system, count: 0, rank: -1 });
        }
    }
    rows
}

/// The list's size label: GB with one decimal from 1 GB up, whole MB below.
pub fn fmt_mb(mb: f64) -> String {
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{:.0} MB", mb.max(0.0)) }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::Value;

    fn kind(s: &str) -> Kind {
        match s {
            "app" => Kind::App,
            "other" => Kind::Other,
            _ => Kind::System,
        }
    }

    fn scan_of(v: &Value) -> RamScan {
        let procs: Vec<(u32, String, f64)> = v["procs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_u64().unwrap() as u32, p[1].as_str().unwrap().to_string(), p[2].as_f64().unwrap()))
            .collect();
        let eng: Vec<u32> = v["engine"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap() as u32).collect();
        scan(&eng, procs.iter().map(|(p, n, s)| (*p, n.as_str(), *s)))
    }

    #[test]
    fn parity_with_python() {
        let g = load("ram_breakdown");
        for c in g["names"].as_array().unwrap() {
            assert_eq!(display_name(c[0].as_str().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        for c in g["fmt"].as_array().unwrap() {
            assert_eq!(fmt_mb(c[0].as_f64().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        for c in g["cases"].as_array().unwrap() {
            let s = scan_of(c);
            let want = c["groups"].as_array().unwrap();
            assert_eq!(s.groups.len(), want.len(), "{}", c["id"]);
            for (a, w) in s.groups.iter().zip(want) {
                assert_eq!(a.name, w[0].as_str().unwrap(), "{}", c["id"]);
                assert!((a.mb - w[1].as_f64().unwrap()).abs() < 1e-9, "{}", c["id"]);
                assert_eq!(a.count as u64, w[2].as_u64().unwrap(), "{}", c["id"]);
            }
            assert!((s.engine_mb - c["engine_mb"].as_f64().unwrap()).abs() < 1e-9);
            assert_eq!(s.engine_count as u64, c["engine_count"].as_u64().unwrap());
            for b in c["breakdowns"].as_array().unwrap() {
                let rows = breakdown(Some(&s), b["used"].as_f64(), b["eng"].as_f64(), b["top"].as_u64().unwrap() as usize);
                let want = b["rows"].as_array().unwrap();
                assert_eq!(rows.len(), want.len(), "{} {b}", c["id"]);
                for (r, w) in rows.iter().zip(want) {
                    assert_eq!(r.kind, kind(w[0].as_str().unwrap()));
                    assert_eq!(r.label, w[1].as_str().unwrap());
                    assert!((r.mb - w[2].as_f64().unwrap()).abs() < 1e-6, "{} {r:?} {w}", c["id"]);
                    assert_eq!(r.count as u64, w[3].as_u64().unwrap());
                    assert_eq!(r.rank as i64, w[4].as_i64().unwrap());
                }
            }
        }
        assert!(breakdown(None, Some(1.0), None, TOP_N).is_empty());
    }
}
