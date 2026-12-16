use super::*;
use crate::ram_breakdown::AppRam;

fn fixture(name: &str) -> &'static str {
    match name {
        "live" => include_str!("../../tests/hermes/live.json"),
        "agentless" => include_str!("../../tests/hermes/agentless.json"),
        "error" => include_str!("../../tests/hermes/error.json"),
        "over_window" => include_str!("../../tests/hermes/over_window.json"),
        _ => panic!("no fixture {name}"),
    }
}

fn sums_to_total(b: &Breakdown) {
    let sum: f64 = b.slices.iter().map(|s| s.value).sum();
    assert!((sum - b.total).abs() < 1e-6, "slices add up to {sum}, the whole is {}", b.total);
    assert!(b.slices.iter().all(|s| s.value >= 0.0), "{b:?}");
    assert_eq!(b.slices.last().map(|s| s.tone), Some(Tone::Free), "Free comes last");
}

fn labels(b: &Breakdown) -> Vec<&str> {
    b.slices.iter().map(|s| s.label.as_str()).collect()
}

fn app(name: &str, mb: f64) -> AppRam {
    AppRam { name: name.into(), mb, count: 1 }
}

#[test]
fn ram_many_apps() {
    let scan = RamScan {
        groups: vec![
            app("brave", 3000.0),
            app("Code", 2000.0),
            app("Discord", 900.0),
            app("explorer", 300.0),
            app("Slack", 250.0),
            app("Spotify", 200.0),
            app("notepad", 50.0),
        ],
        engine_mb: 0.0,
        engine_count: 0,
    };
    let b = ram(32768.0, 8192.0, Some(9830.4), "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(
        labels(&b),
        ["Strata", "brave", "Code", "Discord", "explorer", "Slack", "Other apps", "Windows & services", "Free"]
    );
    let tones: Vec<i32> = b.slices.iter().map(|s| s.tone.code()).collect();
    assert_eq!(tones, [10, 0, 1, 2, 3, 4, 12, 13, 15]);
    assert_eq!(b.slices[6].value, 250.0, "Other apps = the apps past the top five");
    // in use 24576 - Strata 9830.4 - apps 6700 = Windows & services
    assert!((b.slices[7].value - (24576.0 - 9830.4 - 6700.0)).abs() < 1e-9);
    assert_eq!(b.slices[8].value, 8192.0);
    assert_eq!(b.pct(8192.0), "25%");
    assert_eq!(gb(b.slices[0].value), "9.6 GB");
}

#[test]
fn ram_few_apps_and_no_engine() {
    let scan = RamScan { groups: vec![app("brave", 1024.0)], engine_mb: 0.0, engine_count: 0 };
    let b = ram(16384.0, 12288.0, None, "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["brave", "Windows & services", "Free"]);
    // no scan yet: the apps are one slice
    let b = ram(16384.0, 12288.0, Some(1024.0), "llama.cpp", None);
    sums_to_total(&b);
    assert_eq!(labels(&b), ["llama.cpp", "Apps", "Free"]);
}

#[test]
fn ram_apps_never_claim_more_than_is_in_use() {
    // an old scan: the apps' private memory adds up to more than what is in use besides the engine
    let scan = RamScan { groups: vec![app("a", 6000.0), app("b", 2000.0)], engine_mb: 0.0, engine_count: 0 };
    let b = ram(16384.0, 8192.0, Some(4096.0), "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "a", "b", "Free"], "no Windows slice once the apps fill the rest");
    assert!((b.slices[1].value - 3072.0).abs() < 1e-9 && (b.slices[2].value - 1024.0).abs() < 1e-9, "scaled 1/2");
    // junk figures: an engine larger than what is in use, NaN, negatives, free above the total
    let scan = RamScan { groups: vec![app("x", f64::NAN), app("y", -3.0)], engine_mb: 0.0, engine_count: 0 };
    let b = ram(1000.0, 2000.0, Some(5000.0), "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Free"]);
    let b = ram(1000.0, 100.0, Some(5000.0), "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "Free"]);
}

fn strata(engine_mb: Option<f64>) -> VramInputs {
    VramInputs {
        total_mb: 16384.0,
        used_mb: 12800.0,
        gpu: engine_mb.map(|e| GpuUse { engine: vec![e], apps: Vec::new() }),
        cache_gib: Some(7.59),
        reserve_mib: Some(1280.0),
        engine_on: true,
        engine_name: "Strata".into(),
    }
}

fn subs(b: &Breakdown) -> Vec<(usize, &str, f64)> {
    b.subs.iter().map(|(i, s)| (*i, s.label.as_str(), s.value)).collect()
}

#[test]
fn vram_strata_parts() {
    let b = vram(&strata(Some(10240.0)));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "Display & other apps", "Strata reserve", "Free"]);
    assert_eq!(subs(&b), [(0, "Expert cache", 7.59 * 1024.0)], "the cache is a line under Strata, not a slice");
    let v: Vec<f64> = b.slices.iter().map(|s| s.value).collect();
    assert_eq!((v[0], v[1], v[2], v[3]), (10240.0, 2560.0, 1280.0, 3584.0 - 1280.0));
    let tones: Vec<i32> = b.slices.iter().map(|s| s.tone.code()).collect();
    assert_eq!(tones, [10, 12, 14, 15]);
}

#[test]
fn vram_without_counters_or_engine() {
    // the counters were not read: the cache the log states is the engine's share
    let b = vram(&strata(None));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "Display & other apps", "Strata reserve", "Free"]);
    assert_eq!(b.slices[0].value, 7.59 * 1024.0);
    // the reserve is free memory: never more than is free
    let mut v = strata(Some(10240.0));
    v.used_mb = 16000.0;
    let b = vram(&v);
    sums_to_total(&b);
    assert_eq!(b.slices[2].value, 384.0);
    assert_eq!(b.slices[3].value, 0.0);
    // counters above what the card says is in use (two readings a moment apart): the engine is cut to it
    let mut high = strata(Some(14000.0));
    high.used_mb = 12800.0;
    let b = vram(&high);
    sums_to_total(&b);
    assert_eq!(b.slices[0].value, 12800.0);
    // the engine is off: no engine slice, no reserve
    v.engine_on = false;
    let b = vram(&v);
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Display & other apps", "Free"]);
    assert!(b.subs.is_empty());
    // llama.cpp: no cache line, no reserve
    let b = vram(&VramInputs {
        total_mb: 8192.0,
        used_mb: 6000.0,
        gpu: Some(GpuUse { engine: vec![5000.0], apps: Vec::new() }),
        engine_on: true,
        engine_name: "llama.cpp".into(),
        ..Default::default()
    });
    sums_to_total(&b);
    assert_eq!(labels(&b), ["llama.cpp", "Display & other apps", "Free"]);
    assert!(b.subs.is_empty());
    // nothing known yet
    let b = vram(&VramInputs::default());
    assert_eq!(labels(&b), ["Free"]);
    assert!(b.spans().iter().all(|(a, w)| *a == 0.0 && *w == 0.0));
}

#[test]
fn vram_names_strata_and_the_apps_and_ignores_impossible_counters() {
    // the owner's card: 15.9 GB, 15.3 GB in use, Strata's reserve 0.6 GB, its expert cache 7.6 GB from its log.
    // Before: "Display & other apps 15.3 GB / Strata reserve 0.6 / Free 0.0", no Strata. The counters said
    // strata.exe 12.9 GB, dwm 63 GB (impossible on this card), NVIDIA Overlay 5.8, Discord 1.2, sunshine 0.45.
    let g = 1024.0;
    let mut procs = strata_table();
    procs.extend([
        proc(600, 50, 5.0, "dwm.exe", 0.1, 0.1),
        proc(601, 50, 5.0, "NVIDIA Overlay.exe", 0.3, 0.2),
        proc(602, 50, 5.0, "Discord.exe", 0.4, 0.3),
        proc(603, 50, 5.0, "sunshine.exe", 0.1, 0.1),
        proc(604, 50, 5.0, "tiny.exe", 0.1, 0.1),
    ]);
    let per: std::collections::HashMap<u32, f64> = [
        (200, 12.9 * g),
        (201, 0.0), // strata-vision: a counter of nothing
        (600, 63.0 * g),
        (601, 5.8 * g),
        (602, 1.2 * g),
        (603, 0.45 * g),
        (604, 10.0),
    ]
    .into();
    let gpu = gpu_use(&[200, 100], &procs, &per);
    assert_eq!(gpu.engine.iter().sum::<f64>(), 12.9 * g, "the engine tree's counters");
    let v = VramInputs {
        total_mb: 15.9 * g,
        used_mb: 15.3 * g,
        gpu: Some(gpu),
        cache_gib: Some(7.6),
        reserve_mib: Some(0.6 * g),
        engine_on: true,
        engine_name: "Strata".into(),
    };
    let b = vram(&v);
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "NVIDIA Overlay", "Discord", "sunshine", "Strata reserve", "Free"]);
    assert_eq!(b.slices[0].value, 12.9 * g, "Strata first, as counted");
    assert_eq!(subs(&b), [(0, "Expert cache", 7.6 * g)]);
    // dwm's 63 GB is left out; the others' counters add up to more than the 2.4 GB left: scaled down together
    let apps: f64 = b.slices[1..4].iter().map(|s| s.value).sum();
    assert!((apps - 2.4 * g).abs() < 1e-6, "{apps}");
    assert!((b.slices[1].value / b.slices[2].value - 5.8 / 1.2).abs() < 1e-9, "in proportion");
    // what is in use (the header) + reserve + Free = the card; the shares add up to 100
    let in_use: f64 = b.slices[..4].iter().map(|s| s.value).sum();
    assert!((in_use - 15.3 * g).abs() < 1e-6);
    assert!((b.slices[4].value - 0.6 * g).abs() < 1e-6 && b.slices[5].value.abs() < 1e-6);
    // a quieter moment: the counters fit, so they are shown as read, and what no counter names is the display's
    let mut quiet = v.clone();
    quiet.used_mb = 15.0 * g;
    quiet.gpu = Some(GpuUse { engine: vec![12.0 * g], apps: vec![("Discord.exe".into(), 1.2 * g)] });
    let b = vram(&quiet);
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "Discord", "Display & other apps", "Strata reserve", "Free"]);
    assert_eq!(b.slices[1].value, 1.2 * g);
    assert!((b.slices[2].value - 1.8 * g).abs() < 1e-6);
    // every counter impossible or none: the engine falls back to the cache its log states
    quiet.gpu = Some(GpuUse { engine: vec![80.0 * g], apps: vec![("dwm.exe".into(), 63.0 * g)] });
    let b = vram(&quiet);
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "Display & other apps", "Strata reserve", "Free"]);
    assert_eq!(b.slices[0].value, 7.6 * g);
}

#[test]
fn spans_follow_the_slices() {
    let b = vram(&strata(Some(10240.0)));
    let s = b.spans();
    assert_eq!(s.len(), b.slices.len());
    assert_eq!(s[0].0, 0.0);
    for w in s.windows(2) {
        assert!((w[1].0 - (w[0].0 + w[0].1)).abs() < 1e-12, "each slice starts where the last ended");
    }
    let end = s.last().map(|(a, w)| a + w).unwrap();
    assert!((end - 1.0).abs() < 1e-12);
}

#[test]
fn token_and_percent_words() {
    assert_eq!(tokens(240_800.0), "235.2K");
    assert_eq!(tokens(1_048_576.0), "1M");
    assert_eq!(tokens(1_572_864.0), "1.5M");
    assert_eq!(tokens(131_072.0), "128K", "the same words as the section's own figure");
    assert_eq!(tokens(1_000_000.0), "976.6K");
    assert_eq!(tokens(2048.0), "2K");
    assert_eq!(tokens(812.0), "812");
    assert_eq!(tokens(-4.0), "0");
    assert_eq!(pct(0.4, 100.0), "<1%");
    assert_eq!(pct(0.0, 100.0), "0%");
    assert_eq!(pct(5.0, 0.0), "0%");
    assert_eq!(pct(24.4, 100.0), "24%");
    assert_eq!(gb(10.0), "0.1 GB");
    assert_eq!(gb(0.0), "0.0 GB");
}

#[test]
fn hermes_live_answer() {
    let h = parse_hermes(fixture("live")).expect("a live answer");
    assert_eq!(h.categories.len(), 7);
    assert_eq!(h.categories[0], ("system_prompt".into(), "System prompt".into(), 9214.0));
    assert_eq!((h.context_max, h.context_used, h.estimated), (1_048_576.0, 240_800.0, true));
    assert_eq!(h.model, "qwen4-35b-a3b-ud-q4_k_xl");
    assert_eq!(h.files.len(), 3);
    assert_eq!(h.files[2], ContextFile { label: "CLAUDE.md".into(), est_tokens: 10052.0, loaded: false });
    let v = context_from_hermes(&h);
    sums_to_total(&v.bar);
    assert_eq!(v.header, "23% used · 235.2K of 1M");
    assert_eq!(v.source, "From Hermes · estimated");
    assert!(v.from_hermes);
    assert_eq!(v.bar.slices.len(), 8);
    assert_eq!(v.bar.slices[6].label, "Messages");
    assert_eq!(v.bar.slices[6].tone, Tone::Cat(6));
    assert_eq!(v.bar.slices[7].value, 1_048_576.0 - 240_800.0);
    assert_eq!(v.bar.pct(v.bar.slices[6].value), "19%");
}

#[test]
fn hermes_agentless_error_and_junk() {
    // no agent built yet: no categories, the stored usage only
    let h = parse_hermes(fixture("agentless")).unwrap();
    assert!(h.categories.is_empty() && h.files.is_empty());
    let v = context_from_hermes(&h);
    sums_to_total(&v.bar);
    assert_eq!(labels(&v.bar), ["Used", "Free"]);
    assert_eq!(v.header, "9% used · 46.1K of 512K");
    assert_eq!(v.source, "From Hermes");
    // an error answer, nonsense, a result without a window: nothing (the engine's figures are shown instead)
    assert_eq!(parse_hermes(fixture("error")), None);
    assert_eq!(parse_hermes("not json"), None);
    assert_eq!(parse_hermes(r#"{"result": {"categories": [], "context_max": 0}}"#), None);
    assert_eq!(parse_hermes(r#"{"result": null}"#), None);
    // an error frame is never read as a result, whatever else it carries
    assert_eq!(parse_hermes(r#"{"error": {"code": 1}, "categories": [], "context_max": 100}"#), None);
    // a bare result object (no JSON-RPC envelope) is read the same
    let bare = r#"{"categories": [{"id": "conversation", "label": "Messages", "tokens": 10}], "context_max": 100}"#;
    assert_eq!(parse_hermes(bare).unwrap().categories.len(), 1);
}

#[test]
fn hermes_categories_past_the_window_are_cut() {
    let h = parse_hermes(fixture("over_window")).unwrap();
    // the negative and the label-less rows are skipped, unknown fields ignored
    assert_eq!(h.categories.len(), 2);
    let v = context_from_hermes(&h);
    sums_to_total(&v.bar);
    assert_eq!(labels(&v.bar), ["System prompt", "Messages", "Free"]);
    assert_eq!(v.bar.slices[1].value, 131_072.0 - 30_000.0);
    assert_eq!(v.bar.slices[2].value, 0.0);
    assert_eq!(v.header, "100% used · 128K of 128K");
}

#[test]
fn engine_fallback() {
    let v = context_from_engine(96_000.0, 131_072.0, Some((79_000.0, 17_000.0)), "Hermes not connected");
    sums_to_total(&v.bar);
    assert_eq!(labels(&v.bar), ["Prompt", "Replies", "Free"]);
    assert_eq!(v.bar.slices.iter().map(|s| s.tone).collect::<Vec<_>>(), [Tone::Engine, Tone::EngineRest, Tone::Free]);
    assert_eq!(v.header, "73% used · 93.8K of 128K");
    assert_eq!(v.source, "Engine · Hermes not connected");
    assert!(!v.from_hermes && v.files.is_empty());
    let v = context_from_engine(96_000.0, 131_072.0, None, "");
    sums_to_total(&v.bar);
    assert_eq!(labels(&v.bar), ["Used", "Free"]);
    assert_eq!(v.source, "Engine figures");
    // more used than the window (a stale window figure): capped
    let v = context_from_engine(200_000.0, 131_072.0, None, "");
    sums_to_total(&v.bar);
    assert_eq!(v.header, "100% used · 128K of 128K");
}

#[test]
fn what_the_model_needs() {
    // 64 GB, 20 GB in use: 46 GB fits in the 44 GB free? no: 2 GB short
    let n = need(Some(46.0 * 1024.0), 65536.0, 44.0 * 1024.0).unwrap();
    assert_eq!(n.line, "Needs ~46 GB", "the figure only: the block's line says the verdict");
    assert!(n.short);
    assert_eq!(n.tick, 1.0, "past the end of the bar: at its end");
    let n = need(Some(30.0 * 1024.0), 65536.0, 44.0 * 1024.0).unwrap();
    assert_eq!(n, Need { tick: (20.0 + 30.0) / 64.0, line: "Needs ~30 GB".into(), short: false });
    // a sliver short (under a GB, rounded up to 1): short; exactly fits: fine
    assert!(need(Some(44.0 * 1024.0 + 10.0), 65536.0, 44.0 * 1024.0).unwrap().short);
    assert!(!need(Some(44.0 * 1024.0), 65536.0, 44.0 * 1024.0).unwrap().short);
    // unknown: no tick, no line
    assert_eq!(need(None, 65536.0, 1.0), None);
    assert_eq!(need(Some(f64::NAN), 65536.0, 1.0), None);
    assert_eq!(need(Some(5.0), 0.0, 1.0), None);
}

#[test]
fn headers_say_used_of_total() {
    // the owner's figures: 50.2 GB in use of a 64 GB PC, 14.9 GB of a 15.9 GB card
    assert_eq!(used_of_total(50.2 * 1024.0, 65536.0, true), "50.2 of 64 GB");
    assert_eq!(used_of_total(50.2 * 1024.0, 65_300.0, true), "50.2 of 64 GB", "RAM: the total in whole GB");
    assert_eq!(used_of_total(14.9 * 1024.0, 15.9 * 1024.0, false), "14.9 of 15.9 GB");
    assert_eq!(used_of_total(12.4 * 1024.0, 16384.0, false), "12.4 of 16 GB");
    // junk: never more in use than the whole, never below zero
    assert_eq!(used_of_total(-1.0, 16384.0, false), "0.0 of 16 GB");
    assert_eq!(used_of_total(20000.0, 16384.0, false), "16.0 of 16 GB");
}

#[test]
fn context_stays_while_serving() {
    const M: f64 = 1024.0 * 1024.0;
    let mut k = ContextKeep::default();
    // no window known yet (llama.cpp, or before the first poll): no section
    assert_eq!(k.update(None, None, None, false), None);
    // Strata serving, before the first request: "0 of 1M", an empty bar, no label
    let now = k.update(None, Some(M), None, false).unwrap();
    assert_eq!(now, ContextNow { used: 0.0, window: M, split: None, last: false });
    let v = context_from_engine(now.used, now.window, now.split, "");
    assert_eq!(labels(&v.bar), ["Free"], "the bar is empty");
    // a request runs: live, no label
    let now = k.update(Some(240_000.0), Some(M), Some((200_000.0, 40_000.0)), true).unwrap();
    assert_eq!((now.used, now.last), (240_000.0, false));
    // it finished: the same figure, labelled "last request"
    assert!(k.update(Some(240_000.0), Some(M), Some((200_000.0, 40_000.0)), false).unwrap().last);
    // Strata unloaded the model when idle ("model unloaded; the next request loads it again"): the metrics name
    // no window and no requests; a failed poll says nothing either: the last figure stays, labelled
    for _ in 0..2 {
        let now = k.update(None, None, None, false).unwrap();
        assert_eq!(now, ContextNow { used: 240_000.0, window: M, split: Some((200_000.0, 40_000.0)), last: true });
    }
    // another model (a different window): the old figure is not shown for it
    let now = k.update(None, Some(131_072.0), None, false).unwrap();
    assert_eq!((now.used, now.window, now.last), (0.0, 131_072.0, false));
    // turned off: the next run starts empty
    k.reset();
    assert_eq!(k.update(None, None, None, false), None);
    // junk is not remembered
    k.update(Some(5.0), Some(100.0), None, false);
    assert_eq!(k.update(Some(f64::NAN), Some(f64::INFINITY), Some((-1.0, 2.0)), true).unwrap().used, 5.0);
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

fn proc(pid: u32, ppid: u32, born: f64, name: &str, wset_gb: f64, private_gb: f64) -> Proc {
    Proc { pid, ppid, create_time: Some(born), name: name.into(), wset: wset_gb * GB, private: private_gb * GB }
}

/// The owner's PC while Strata serves (64 GB, 50.2 GB in use): the launch (this app's spawn) started strata.exe,
/// its vision helper and its control python; strata.exe holds 45.2 GB (working set) of which 12.6 GB is private.
fn strata_table() -> Vec<Proc> {
    vec![
        proc(0, 0, 0.0, "System Idle Process", 0.0, 0.0),
        proc(50, 4, 10.0, "explorer.exe", 0.3, 0.2),
        proc(100, 50, 100.0, "strata-launch.exe", 0.01, 0.005),
        proc(200, 100, 101.0, "strata.exe", 45.2, 12.6),
        proc(201, 100, 102.0, "strata-vision.exe", 0.8, 0.7),
        proc(202, 100, 102.0, "python.exe", 0.4, 0.35),
        proc(203, 100, 101.0, "conhost.exe", 0.01, 0.005),
        proc(300, 50, 20.0, "brave.exe", 1.5, 1.2),
        proc(301, 300, 21.0, "brave.exe", 1.0, 0.8),
        // the user's own python, started from explorer: an app, not Strata's
        proc(400, 50, 30.0, "python.exe", 0.4, 0.3),
        // a process whose recorded parent pid was reused by strata.exe after it started: not Strata's
        proc(500, 200, 50.0, "old.exe", 0.2, 0.2),
    ]
}

#[test]
fn the_engine_tree_is_one_row() {
    let procs = strata_table();
    // the supervisor's protected pids: the engine root and this app's own spawn (the launch)
    let tree = engine_tree(&[200, 100], &procs);
    let mut t: Vec<u32> = tree.into_iter().collect();
    t.sort();
    assert_eq!(t, [100, 200, 201, 202, 203], "the launch's children are Strata's; old.exe and the user's python not");
    // a seed that no longer exists is not part of it
    assert!(engine_tree(&[999], &procs).is_empty());

    let scan = ram_scan(&[200, 100], &procs);
    assert_eq!(scan.engine_count, 5);
    let engine_gb = scan.engine_mb / 1024.0;
    assert!((engine_gb - 46.42).abs() < 1e-9, "measured once, from this table: {engine_gb}");
    let names: Vec<&str> = scan.groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["brave", "python", "explorer", "old"], "no strata, strata-vision or Strata's python");
    // the bar: one Strata row, then the apps by private memory; every slice once, the shares add up to 100
    let total = 64.0 * 1024.0;
    let b = ram(total, total - 50.2 * 1024.0, Some(45_000.0), "Strata", Some(&scan));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Strata", "brave", "python", "explorer", "old", "Windows & services", "Free"]);
    assert_eq!(gb(b.slices[0].value), "46.4 GB", "the scan's figure, not the supervisor's older one");
    assert_eq!(gb(b.slices[1].value), "2.0 GB");
    let pcts: f64 = b.slices.iter().map(|s| s.value / b.total * 100.0).sum();
    assert!((pcts - 100.0).abs() < 1e-9);
    // no scan has measured the engine yet (the scan is older than the start): the supervisor's figure stands in
    let old = ram_scan(&[], &procs[..2]);
    assert_eq!(ram(total, total - 50.2 * 1024.0, Some(45_000.0), "Strata", Some(&old)).slices[0].value, 45_000.0);
}

#[test]
fn after_turn_off_the_list_follows_the_live_figure() {
    // the owner's case: Strata stopped, yet the list still showed "strata 12.4 GB" and strata-vision for up to
    // 30 s. A scan read while Strata was going (its tree no longer known) lists them as apps:
    let procs = strata_table();
    let stale = (0u64, ram_scan(&[], &procs));
    assert!(stale.1.groups.iter().any(|g| g.name == "strata"));
    // the stop settles: generation 1. The old scan is not drawn: one slice "Apps" until the rescan is in
    let total = 64.0 * 1024.0;
    let live_free = total - 6.0 * 1024.0;
    assert_eq!(current_scan(Some(&stale), 1), None);
    let b = ram(total, live_free, None, "Strata", current_scan(Some(&stale), 1));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["Apps", "Free"]);
    assert_eq!(b.slices[1].value, live_free, "Free is the live figure");
    // the rescan after the stop: no Strata process exists any more
    let after: Vec<Proc> = procs.iter().filter(|p| ![100, 200, 201, 202, 203].contains(&p.pid)).cloned().collect();
    let fresh = (1u64, ram_scan(&[200, 100], &after));
    let b = ram(total, live_free, None, "Strata", current_scan(Some(&fresh), 1));
    sums_to_total(&b);
    let l = labels(&b);
    assert!(!l.iter().any(|n| n.to_lowercase().contains("strata")) && l.last() == Some(&"Free"), "{l:?}");
    // a scan read while it served, drawn once it is off: its engine row goes, its apps stay, Free is live
    let serving = (1u64, ram_scan(&[200, 100], &procs));
    let b = ram(total, live_free, None, "Strata", current_scan(Some(&serving), 1));
    sums_to_total(&b);
    assert_eq!(labels(&b), ["brave", "python", "explorer", "old", "Windows & services", "Free"]);
    assert_eq!(b.slices.last().unwrap().value, live_free);
}

#[test]
fn a_settled_start_or_stop_asks_for_a_rescan() {
    let s = crate::ram_breakdown::SCAN_S;
    assert!(scan_due(0.0, None, None), "never read: now");
    assert!(!scan_due(10.0, Some(5.0), None));
    assert!(scan_due(5.0 + s, Some(5.0), None), "every SCAN_S");
    // read at 5, the stop settled at 8: at once, then once more SETTLE_AGAIN_S later, then back to SCAN_S
    assert!(scan_due(8.0, Some(5.0), Some(8.0)));
    assert!(!scan_due(9.0, Some(8.0), Some(8.0)));
    assert!(scan_due(8.0 + SETTLE_AGAIN_S, Some(8.0), Some(8.0)));
    assert!(!scan_due(12.0, Some(8.0 + SETTLE_AGAIN_S), Some(8.0)));
    assert!(scan_due(8.0 + SETTLE_AGAIN_S + s, Some(8.0 + SETTLE_AGAIN_S), Some(8.0)));
}

#[test]
fn the_model_is_drawn_on_the_memory_bar_while_off() {
    use crate::fit_badge::Fit;
    const G: f64 = 1024.0;
    // 64 GB, 32 free, the model needs 31: fits, inside the free space
    let b = model_bar(Some(31.0 * G), 64.0 * G, 32.0 * G, Some(&Fit::Fits)).unwrap();
    assert!((b.start - 0.5).abs() < 1e-9 && (b.width - 31.0 / 64.0).abs() < 1e-9 && !b.warn);
    assert_eq!((b.legend.as_str(), b.legend_short.as_str()), ("Model ~31 GB", "Model ~31 GB"));
    assert!((b.free_after_mb - 1.0 * G).abs() < 1e-9, "on hover: what the model would leave");
    // short: it takes all that is free, in warn
    let b = model_bar(Some(36.0 * G), 64.0 * G, 32.0 * G, Some(&Fit::Short(4.0))).unwrap();
    assert!((b.width - 0.5).abs() < 1e-9 && b.warn);
    assert_eq!(b.legend, "Model ~36 GB · 4.0 GB short", "no second tilde");
    assert_eq!(b.legend_short, "Model ~36 GB \u{2212}4 GB");
    let b = model_bar(Some(36.0 * G), 64.0 * G, 32.0 * G, Some(&Fit::Short(2.4))).unwrap();
    assert_eq!(b.legend_short, "Model ~36 GB \u{2212}3 GB", "rounded up: never less than it is");
    assert_eq!(b.free_after_mb, 0.0, "short: nothing left");
    // may read from the SSD: its need, in warn; the short form for a tight line
    let b = model_bar(Some(20.0 * G), 64.0 * G, 32.0 * G, Some(&Fit::Maybe)).unwrap();
    assert!((b.width - 20.0 / 64.0).abs() < 1e-9 && b.warn);
    assert_eq!((b.legend.as_str(), b.legend_short.as_str()), ("Model ~20 GB · may use SSD", "Model ~20 GB · SSD"));
    // unknown fit, unknown need or no RAM figure: nothing
    assert_eq!(model_bar(Some(20.0 * G), 64.0 * G, 32.0 * G, Some(&Fit::Unknown)), None);
    assert_eq!(model_bar(Some(20.0 * G), 64.0 * G, 32.0 * G, None), None);
    assert_eq!(model_bar(None, 64.0 * G, 32.0 * G, Some(&Fit::Fits)), None);
    assert_eq!(model_bar(Some(20.0 * G), 0.0, 32.0 * G, Some(&Fit::Fits)), None);
}
