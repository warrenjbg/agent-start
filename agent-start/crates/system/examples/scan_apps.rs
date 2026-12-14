//! Read-only: print the app list the Rust detector scan would offer (ProcessDetector._build with the config given),
//! as JSON on stdout. Used by xtask/compare_scan.py; closes nothing, starts nothing, contacts no port.
//!
//!     scan_apps <config.json>

use std::collections::HashSet;

use agent_start_core::detector::{GraphContext, TREE_PROTECTED, build_apps, norm};
use agent_start_core::engines::{get_engine, sweep_rule};
use agent_start_system::WinHost;
use agent_start_system::scan::{PdhGpu, collect_processes, enum_real_windows};
use serde_json::{Value, json};

fn main() {
    let path = std::env::args().nth(1).expect("usage: scan_apps <config.json>");
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("config")).expect("config JSON");
    let strs = |k: &str| -> Vec<String> {
        cfg[k].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let num = |k: &str, d: f64| cfg[k].as_f64().unwrap_or(d);

    let (procs, table) = collect_processes().expect("process table");
    let windows = enum_real_windows();
    let mut pdh = PdhGpu::new();
    let (vram, cap) = pdh.snapshot();
    let me = std::process::id();
    let ours = table.iter().find(|p| p.pid == me).map(|p| p.session_id);
    let sessions: std::collections::HashMap<u32, u32> = table.iter().map(|p| (p.pid, p.session_id)).collect();
    let session_ok = move |pid: u32| ours.is_some() && sessions.get(&pid).copied() == ours;

    let mut tree: HashSet<String> = TREE_PROTECTED.iter().map(|s| s.to_string()).collect();
    tree.extend(strs("user_whitelist").iter().map(|n| norm(n)));
    // the configured engine's own sweep rule (ProcessDetector._engine_protects)
    let engine = get_engine(&cfg);
    let rule = sweep_rule(engine.as_ref(), &cfg, &WinHost);
    let ctx = GraphContext {
        self_pid: Some(me),
        tree_protected: tree,
        strata_dir: cfg["strata_dir"].as_str().unwrap_or("").into(),
        system_root: std::env::var("SystemRoot").or_else(|_| std::env::var("windir")).unwrap_or_default(),
        game_dirs: strs("game_dirs"),
        min_ram_mb: num("min_ram_mb", 250.0),
        min_vram_mb: num("min_vram_mb", 200.0),
        min_game_ram_mb: num("min_game_ram_mb", 50.0),
        game_exclude: strs("game_exclude").iter().filter(|n| !n.is_empty()).map(|n| norm(n)).collect(),
        windows,
        vram_mb: vram,
        vram_cap_mb: cap,
        session_ok: &session_ok,
        engine_protects: Some(&rule),
        cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
        ..Default::default()
    };
    let apps = build_apps(&procs, &ctx);
    let out: Vec<Value> = apps
        .iter()
        .map(|a| {
            json!({"pid": a.pid, "name": a.name, "category": a.category, "reason": a.reason, "ram_mb": a.ram_mb,
                   "vram_mb": a.vram_mb, "member_count": a.member_count, "member_pids": a.member_pids})
        })
        .collect();
    println!("{}", json!({"self_pid": me, "processes": procs.len(), "apps": out}));
}
