//! The fit badge before a start: will the model load fully into RAM now, how much more RAM would it need, or will
//! it read from the SSD? Pure: the caller reads the files (Strata's engine log, a .gguf header) and the PC's free
//! memory; nothing here touches the PC.
//!
//! **Strata.** Each model's needs are learned from its own past runs in the engine log its run config names: the
//! expert arena (GiB), the `--ram-keep-gib` floor, and the PLE lookup table the residency policy may lock in RAM
//! first. The quirk this models: with enough RAM free, Strata locks the PLE table into RAM *before* it fills the
//! expert arena, and the arena can then end up short (the owner's case: 39.8 GiB available, table 10.7, arena 19.9
//! + 8 keep: 6.0 GiB short, SSD mode), while with 37-39 GiB available and no table in RAM it loaded fully.
//!
//! The policy's threshold, from the logs' numbers (`PLE_POLICY_HEADROOM_GIB`): the table was locked on every run
//! whose policy line saw 39.2 GiB or more available, and never on the two runs that started with 37.0 and 38.8 GiB
//! (the policy sees ~0.5 GiB less than the memory guard: 44.9 -> 44.4, 39.7 -> 39.2 on every locked run). A
//! threshold of table + arena + 8 GiB = 38.6 GiB fits all 70 runs in the owner's logs, and the 8 GiB is the same
//! "8 GiB safety headroom" Strata names in its --ram-keep-gib line. How sure: the bracket the runs leave is
//! 38.3-39.2 GiB, so the formula is right to within ~0.5 GiB for this model; that it is *table + arena + 8* rather
//! than some other constant near 38.6 is inferred from one table size (10.7 GiB), not read from Strata's source.
//! Strata's log names the switch that turns the policy off (STRATA_PLE_AUTO_RAM=0) and `--ple-io direct|ram`
//! forces it either way; both are honoured when the last run shows them.
//!
//! What a full load needs: the arena, the RAM the arena must leave free (Strata Control 0.1.80's keep: the run
//! config's `env` STRATA_RAM_KEEP_GIB first, as Control reads it, else the --ram-keep-gib the newest run states;
//! with no keep, the memory guard's own floor, 2.5 GiB), the table when it is locked first, and what the run takes
//! before the arena is filled (vision encoder, dense weights, pinned buffers; `overhead`). The overhead is measured
//! straight from the log: the memory guard's figure minus the first figure the arena check saw (q8 on 2026-12-16:
//! 43.2 -> 31.1 GiB, 12.1 GiB), the largest of the newest runs of the same Control generation (keep or not). A
//! model whose overhead was never measured falls back to the runs' outcomes (a full load proves "this much was
//! enough", a Low-RAM run "this much was not"), and says "May need SSD mode" instead of promising full RAM.
//!
//! **llama.cpp** (no engine log to learn from): the model file(s) plus its KV cache for the chosen context, from the
//! GGUF header, plus a compute-buffer allowance, against free RAM and free VRAM together (layers that do not fit
//! the card stay in RAM; what fits neither is paged from the SSD by mmap).

use crate::engine_log::{self, Mode};

/// The residency policy locks the table when RAM available >= table + arena still to fill + this (see above).
pub const PLE_POLICY_HEADROOM_GIB: f64 = 8.0;
/// The memory guard (start of the run) sees about this much more than the policy line a few seconds later.
pub const POLICY_DRIFT_GIB: f64 = 0.5;
/// The memory guard's floor when no keep is set (Strata's own 2560 MiB).
pub const GUARD_FLOOR_GIB: f64 = 2.5;
/// The overhead assumed when the log has no run with an outcome or a measurement yet but names the arena.
pub const DEFAULT_OVERHEAD_GIB: f64 = 5.0;
/// A fit by less than this is "May need SSD mode" (the RAM free moves a little while the engine loads).
pub const SURE_MARGIN_GIB: f64 = 1.0;
/// The overhead is the largest of this many newest measurements.
const MEASURED_RUNS: usize = 5;
/// Only the newest runs teach (a launcher's settings change over time).
const RUNS_LEARNED: usize = 30;

/// How the run config sets the PLE residency (from the last run's command line and what it did).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ple {
    /// no PLE table (or none seen): nothing is locked
    None,
    /// the residency policy decides (the default)
    Auto,
    /// `--ple-io ram`: always locked
    Ram,
    /// `--ple-io direct`, or the policy is switched off (STRATA_PLE_AUTO_RAM=0): never locked
    Direct,
}

/// What one Strata model needs, learned from its engine log.
#[derive(Debug, Clone, PartialEq)]
pub struct StrataNeeds {
    pub arena_gib: f64,
    /// what the arena leaves free: the keep, else the guard's floor
    pub floor_gib: f64,
    pub ple: Ple,
    pub table_gib: f64,
    /// what the run takes before the arena besides the table, and whether the log measured or proved it
    pub overhead_gib: f64,
    pub sure: bool,
    /// `--mmap-experts`: it reads from the SSD by choice
    pub mmap_by_config: bool,
}

impl StrataNeeds {
    /// RAM available at which the residency policy locks the table first.
    pub fn ple_threshold_gib(&self) -> Option<f64> {
        (self.ple == Ple::Auto).then_some(self.table_gib + self.arena_gib + PLE_POLICY_HEADROOM_GIB + POLICY_DRIFT_GIB)
    }

    /// Would a start with `avail_gib` free lock the table first?
    pub fn locks_table(&self, avail_gib: f64) -> bool {
        match self.ple {
            Ple::Ram => true,
            Ple::Auto => self.ple_threshold_gib().is_some_and(|t| avail_gib >= t),
            Ple::None | Ple::Direct => false,
        }
    }

    /// RAM available a full load needs, with or without the table locked first.
    pub fn need_gib(&self, locked: bool) -> f64 {
        self.arena_gib + self.floor_gib + self.overhead_gib + if locked { self.table_gib } else { 0.0 }
    }
}

/// One run's facts as the learning reads them.
fn run_arena(l: &engine_log::EngineLoad, block: &str) -> Option<f64> {
    let a = l.ple_fill_gib.filter(|_| l.mode != Mode::FullRam).or(l.arena_gib)?;
    // a Low-RAM run with --ram-keep-gib states the arena with the floor in it ("it needs 27.92 GiB, with the 8.00
    // GiB --ram-keep-gib asks to leave free")
    let with_keep = l.mode != Mode::FullRam
        && l.ple_fill_gib.is_none()
        && block.contains("--ram-keep-gib asks to leave free");
    Some(if with_keep { a - l.keep_gib.unwrap_or(0.0) } else { a })
}

/// The command line's PLE choice (`--ple-io direct|ram`), if the run's first line names one.
fn cmd_ple(block: &str) -> Option<Ple> {
    let first = block.lines().next().unwrap_or("");
    if first.contains("--ple-io direct") {
        Some(Ple::Direct)
    } else if first.contains("--ple-io ram") {
        Some(Ple::Ram)
    } else {
        None
    }
}

/// Learn a model's needs from its engine log's text (the whole log or its tail). `keep_env`: STRATA_RAM_KEEP_GIB
/// from the run config's `env` (or the environment Strata would see), which wins over the log. None: no run states
/// the arena.
pub fn learn_strata(text: &str, keep_env: Option<f64>) -> Option<StrataNeeds> {
    let all = engine_log::runs(text);
    let blocks = &all[all.len().saturating_sub(RUNS_LEARNED)..];
    let loads: Vec<(engine_log::EngineLoad, &str)> = blocks.iter().map(|b| (engine_log::parse(b), *b)).collect();
    // the newest run that names the arena gives the model's figures
    let (last, last_block) = loads.iter().rev().find(|(l, b)| run_arena(l, b).is_some())?;
    let arena = run_arena(last, last_block)?;
    let newest_keep = loads.iter().rev().find_map(|(l, _)| l.keep_gib);
    let keep = keep_env.or(newest_keep).unwrap_or(0.0).max(0.0);
    let guard_floor = loads.iter().rev().filter(|(l, _)| l.keep_gib.is_none()).find_map(|(l, _)| l.guard_floor_gib);
    let floor = if keep > 0.0 { keep } else { guard_floor.unwrap_or(GUARD_FLOOR_GIB) };
    let table = loads.iter().rev().find_map(|(l, _)| l.ple_table_gib);
    let newest = loads.last().map(|(_, b)| *b).unwrap_or("");
    let mut ple = match (table, cmd_ple(newest)) {
        (_, Some(p)) => p,
        (Some(_), None) => Ple::Auto,
        (None, None) => Ple::None,
    };
    let table_gib = table.unwrap_or(0.0);
    // the policy is evidently off: the newest run had room for the table, saw no policy line and locked nothing
    if ple == Ple::Auto
        && let Some((l, _)) = loads.last()
        && l.ple_table_gib.is_none()
        && !l.ple_locked
        && l.start_available_gib
            .is_some_and(|a| a >= table_gib + arena + PLE_POLICY_HEADROOM_GIB + 2.0 * POLICY_DRIFT_GIB + 0.5)
    {
        ple = Ple::Direct;
    }
    let ignore = |b: &str| b.lines().next().unwrap_or("").contains("--mmap-experts");
    // measured: what the newest runs of this Control generation (a keep or none, as the newest) took before the
    // arena, the table aside
    let generation = loads.last().map(|(l, _)| l.keep_gib.is_some());
    let measured = loads
        .iter()
        .rev()
        .filter(|(l, b)| !ignore(b) && Some(l.keep_gib.is_some()) == generation)
        .filter_map(|(l, _)| {
            let t = if l.ple_locked { l.ple_table_gib.unwrap_or(table_gib) } else { 0.0 };
            Some(l.start_available_gib? - l.arena_seen_gib? - t)
        })
        .take(MEASURED_RUNS)
        .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
    // else the outcomes: what each run had to spare beyond arena + its floor (+ the table it locked)
    let (mut lows, mut fulls) = (Vec::new(), Vec::new());
    for (l, b) in &loads {
        let (Some(start), Some(a)) = (l.start_available_gib, run_arena(l, b)) else { continue };
        if ignore(b) {
            continue;
        }
        let f = l.keep_gib.unwrap_or(0.0);
        let spare = start - a - f - if l.ple_locked { l.ple_table_gib.unwrap_or(table_gib) } else { 0.0 };
        match l.mode {
            Mode::FullRam => fulls.push(spare),
            Mode::LowRam => lows.push(spare),
            _ => {}
        }
    }
    let low = lows.iter().copied().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
    let high = fulls.iter().copied().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.min(v))));
    let (overhead, sure) = match (measured, low, high) {
        (Some(m), _, _) => (m, true),
        // a full load proved this enough, and no Low-RAM run had more: the smallest proven figure
        (None, Some(lo), Some(hi)) if lo < hi => (hi, true),
        // the runs disagree (RAM changed during a load): the Low-RAM one wins, a little more to be safe
        (None, Some(lo), Some(_)) => (lo + 0.25, false),
        (None, Some(lo), None) => (lo + 1.0, false),
        (None, None, Some(hi)) => (hi.max(0.0), true),
        (None, None, None) => (DEFAULT_OVERHEAD_GIB, false),
    };
    Some(StrataNeeds {
        arena_gib: arena,
        floor_gib: floor,
        ple,
        table_gib,
        overhead_gib: overhead.max(0.0),
        sure,
        mmap_by_config: newest.lines().next().unwrap_or("").contains("--mmap-experts"),
    })
}

/// The badge.
#[derive(Debug, Clone, PartialEq)]
pub enum Fit {
    /// a full load (Strata's fast full-RAM mode; llama.cpp without paging)
    Fits,
    /// this many GiB more free RAM would do it, and closing apps could free it (or nobody knows they cannot)
    Short(f64),
    /// it will read from the SSD: by its own setting, or more is missing than closing apps can free
    Ssd,
    /// it may fit, but the log never measured what the run takes, or the margin is thin: no promise
    Maybe,
    /// the model never ran here: its needs are not known yet
    Unknown,
}

impl Fit {
    /// The badge's words.
    pub fn label(&self) -> String {
        match self {
            Fit::Fits => "Fits in RAM".into(),
            Fit::Short(gib) => format!("Needs ~{} GB more (close apps)", one_decimal(*gib)),
            Fit::Ssd => "Will read from SSD".into(),
            Fit::Maybe => "May need SSD mode".into(),
            Fit::Unknown => "Size unknown until first start".into(),
        }
    }

    /// The verdict as the last part of the Off block's status line ("Off · Strata · fits in RAM"): short, lower
    /// case; the "Closes … first" line under the button says what would be closed.
    pub fn word(&self) -> String {
        match self {
            Fit::Fits => "fits in RAM".into(),
            Fit::Short(gib) => format!("~{} GB short", one_decimal(*gib)),
            Fit::Ssd => "reads from SSD".into(),
            Fit::Maybe => "may need SSD mode".into(),
            Fit::Unknown => "size unknown".into(),
        }
    }

    /// 0 fine, 1 warn, 2 muted.
    pub fn tone(&self) -> i32 {
        match self {
            Fit::Fits => 0,
            Fit::Short(_) | Fit::Ssd | Fit::Maybe => 1,
            Fit::Unknown => 2,
        }
    }
}

/// The Memory section's verdict line while off, and its tone (0 fine, 1 warn, 2 muted): "Model fits · needs ~42 GB",
/// "Needs ~4.0 GB more", "May read from SSD", or for an unknown fit the need alone ("Needs ~42 GB"). `need`: the
/// legend's figure as breakdowns::need words it ("Needs ~42 GB"); None when not known. Empty: nothing to say.
pub fn memory_line(fit: Option<&Fit>, need: Option<&str>) -> (String, i32) {
    let lower = |s: &str| {
        let mut c = s.chars();
        c.next().map(|f| f.to_lowercase().chain(c).collect::<String>()).unwrap_or_default()
    };
    match fit {
        Some(Fit::Fits) => match need {
            Some(n) => (format!("Model fits · {}", lower(n)), 0),
            None => ("Model fits".into(), 0),
        },
        Some(Fit::Short(gib)) => (format!("Needs ~{} GB more", one_decimal(*gib)), 1),
        Some(Fit::Ssd | Fit::Maybe) => ("May read from SSD".into(), 1),
        Some(Fit::Unknown) | None => (need.unwrap_or_default().to_string(), 2),
    }
}

fn one_decimal(gib: f64) -> String {
    format!("{:.1}", (gib * 10.0).ceil() / 10.0)
}

/// Strata's badge with `avail_gib` free now and `closable_gib` more that closing apps could free (None: unknown).
pub fn strata_fit(needs: Option<&StrataNeeds>, avail_gib: f64, closable_gib: Option<f64>) -> Fit {
    let Some(n) = needs else { return Fit::Unknown };
    if n.mmap_by_config {
        return Fit::Ssd;
    }
    let locked = n.locks_table(avail_gib);
    let need = n.need_gib(locked);
    if avail_gib >= need {
        return if n.sure && avail_gib - need >= SURE_MARGIN_GIB { Fit::Fits } else { Fit::Maybe };
    }
    // closing apps only adds RAM: the cheapest amount that reaches a full load from here. Below the policy's
    // threshold the table stays out, unless more RAM pushes the start over it.
    let mut targets = Vec::new();
    let thr = n.ple_threshold_gib();
    let direct = n.need_gib(false);
    if !matches!(n.ple, Ple::Ram) && thr.is_none_or(|t| direct.max(avail_gib) < t) {
        targets.push(direct.max(avail_gib));
    }
    if n.locks_table(f64::MAX) {
        targets.push(n.need_gib(true).max(thr.unwrap_or(0.0)).max(avail_gib));
    }
    let Some(more) = targets.into_iter().map(|t| t - avail_gib).reduce(f64::min) else { return Fit::Ssd };
    match closable_gib {
        Some(c) if more > c => Fit::Ssd,
        _ => Fit::Short(more.max(0.1)),
    }
}

/// A GGUF model's KV-cache shape (per layer, per token).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KvShape {
    pub layers: i64,
    pub kv_heads: i64,
    pub key_len: i64,
    pub value_len: i64,
    /// the context the model was trained for (llama-server's default when no -c is given)
    pub train_ctx: Option<i64>,
}

/// Bytes per cached element for llama.cpp's --cache-type-k/-v (f16 by default).
pub fn kv_elem_bytes(cache_type: Option<&str>) -> f64 {
    match cache_type.map(str::to_ascii_lowercase).as_deref() {
        Some("f32") => 4.0,
        Some("q8_0") => 34.0 / 32.0,
        Some("q5_0") | Some("q5_1") => 24.0 / 32.0,
        Some("q4_0") | Some("q4_1") | Some("iq4_nl") => 18.0 / 32.0,
        _ => 2.0,
    }
}

/// llama.cpp's compute buffers and the rest, beyond weights and KV cache (a rough allowance).
pub const LLAMA_EXTRA_GIB: f64 = 0.8;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// GiB llama-server needs: weights + KV cache for `ctx` tokens (None: the model's trained context, capped at 128K
/// as llama-server's own default allocation would be huge otherwise) + the allowance. None: the size is unknown.
pub fn llama_need_gib(
    weights_bytes: Option<u64>,
    kv: Option<KvShape>,
    ctx: Option<i64>,
    elem_bytes: f64,
) -> Option<f64> {
    let w = weights_bytes? as f64 / GIB;
    let kv_gib = kv.map_or(0.0, |k| {
        let tokens = ctx.filter(|c| *c > 0).or(k.train_ctx).unwrap_or(4096).min(1 << 20) as f64;
        // in f64: the header's figures are untrusted and their product can pass i64
        k.layers as f64 * k.kv_heads as f64 * (k.key_len as f64 + k.value_len as f64) * tokens * elem_bytes / GIB
    });
    Some(w + kv_gib + LLAMA_EXTRA_GIB)
}

/// llama.cpp's badge: `need_gib` against free RAM + free VRAM together.
pub fn llama_fit(need_gib: Option<f64>, avail_gib: f64, vram_free_gib: f64, closable_gib: Option<f64>) -> Fit {
    let Some(need) = need_gib else { return Fit::Unknown };
    let more = need - avail_gib - vram_free_gib.max(0.0);
    if more <= 0.0 {
        Fit::Fits
    } else if closable_gib.is_some_and(|c| more > c) {
        Fit::Ssd
    } else {
        Fit::Short(more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_log::fixtures::text;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.011
    }

    #[test]
    fn the_q4_model_learns_its_arena_floor_table_and_overhead() {
        let n = learn_strata(&text("ple_q4.log"), None).expect("the arena is known");
        assert!(close(n.arena_gib, 19.9) && close(n.floor_gib, 8.0) && close(n.table_gib, 10.7), "{n:?}");
        assert_eq!(n.ple, Ple::Auto);
        // measured on the two newest runs with a keep: 41.7 - 26.50 - 10.7 = 4.5 and 39.7 - 24.84 - 10.7 = 4.16
        // (the older runs, before the keep, took 13.6 GiB: another Control generation, not counted)
        assert!(n.sure && close(n.overhead_gib, 4.5), "{n:?}");
        assert!(close(n.ple_threshold_gib().unwrap(), 39.1));
        assert!(!n.mmap_by_config);
    }

    #[test]
    fn the_owners_cases_come_out_as_they_did() {
        let n = learn_strata(&text("ple_q4.log"), None).unwrap();
        // 39.8 GiB free: the table goes in first and the arena falls short (Strata said 6.0 GiB short)
        assert!(n.locks_table(39.8));
        match strata_fit(Some(&n), 39.8, None) {
            Fit::Short(g) => assert!((2.5..=6.5).contains(&g), "{g}"),
            f => panic!("{f:?}"),
        }
        // 37-39 GiB free and no table in RAM: it loaded fully
        for a in [37.0, 38.0, 38.8] {
            assert_eq!(strata_fit(Some(&n), a, None), Fit::Fits, "{a}");
        }
        // plenty free: it fits with the table in RAM
        assert_eq!(strata_fit(Some(&n), 44.9, None), Fit::Fits);
        // far too little, and the apps that could close free only 2 GB: the SSD
        assert_eq!(strata_fit(Some(&n), 20.0, Some(2.0)), Fit::Ssd);
        match strata_fit(Some(&n), 30.0, Some(10.0)) {
            Fit::Short(g) => assert!(close(g, 32.4 - 30.0), "below the threshold the table stays out: {g}"),
            f => panic!("{f:?}"),
        }
        assert_eq!(Fit::Short(4.04).label(), "Needs ~4.1 GB more (close apps)");
        assert_eq!(strata_fit(None, 40.0, None).label(), "Size unknown until first start");
        // the status line's short words
        assert_eq!(Fit::Fits.word(), "fits in RAM");
        assert_eq!(Fit::Short(4.04).word(), "~4.1 GB short");
        assert_eq!(Fit::Ssd.word(), "reads from SSD");
        assert_eq!(Fit::Unknown.word(), "size unknown");
        // the Memory section's line
        assert_eq!(memory_line(Some(&Fit::Fits), Some("Needs ~42 GB")), ("Model fits · needs ~42 GB".into(), 0));
        assert_eq!(memory_line(Some(&Fit::Fits), None), ("Model fits".into(), 0));
        assert_eq!(memory_line(Some(&Fit::Short(4.0)), Some("Needs ~42 GB")), ("Needs ~4.0 GB more".into(), 1));
        assert_eq!(memory_line(Some(&Fit::Ssd), None), ("May read from SSD".into(), 1));
        assert_eq!(memory_line(Some(&Fit::Maybe), None), ("May read from SSD".into(), 1));
        assert_eq!(memory_line(Some(&Fit::Unknown), Some("Needs ~42 GB")), ("Needs ~42 GB".into(), 2));
        assert_eq!(memory_line(None, None), (String::new(), 2));
    }

    #[test]
    fn every_run_in_the_fixture_agrees_with_the_threshold() {
        // the policy line appears exactly on the runs at or above the threshold (guard figure)
        let n = learn_strata(&text("ple_q4.log"), None).unwrap();
        let t = text("ple_q4.log");
        for b in engine_log::runs(&t) {
            let l = engine_log::parse(b);
            let start = l.start_available_gib.unwrap();
            assert_eq!(l.ple_locked, n.locks_table(start), "run at {start}");
        }
    }

    #[test]
    fn the_512k_twin_needs_more_overhead() {
        let n = learn_strata(&text("ple_q4_512k.log"), None).unwrap();
        // measured: 45.1 - 27.37 - 10.7 = 7.03 (and 6.0 on the newest run): the larger
        assert!(n.sure && close(n.overhead_gib, 7.03), "{n:?}");
        assert!(matches!(strata_fit(Some(&n), 45.1, None), Fit::Short(_)));
        assert_eq!(strata_fit(Some(&n), 47.4, None), Fit::Fits);
    }

    #[test]
    fn switches_on_the_command_line_win() {
        let t = text("ple_q4.log");
        let cmd = "engine started: strata.exe --serve --pack PACK";
        let direct = t.replace(cmd, "engine started: strata.exe --ple-io direct");
        let n = learn_strata(&direct, None).unwrap();
        assert_eq!(n.ple, Ple::Direct);
        assert_eq!(strata_fit(Some(&n), 39.8, None), Fit::Fits, "no table in RAM: 39.8 is plenty");
        let mmap = t.replace(cmd, "engine started: strata.exe --mmap-experts");
        assert_eq!(strata_fit(learn_strata(&mmap, None).as_ref(), 60.0, None), Fit::Ssd);
        // the newest run had room for the table but locked nothing and said nothing: the policy is off
        let off = format!("{t}[strata] 2026-12-16 01:00:00 engine started: strata.exe --serve\n\
            strata generate: memory guard: limit 63.7 GiB (source: meminfo), current 10.0 GiB, reclaimable cache \
            credited 0.0 GiB; available 48.0 GiB (MemAvailable 48.0 GiB), floor 8192 MiB\n\
            strata generate: loaded 19.92 GiB at 5.0 GiB/s\n");
        assert_eq!(learn_strata(&off, None).unwrap().ple, Ple::Direct);
    }

    #[test]
    fn nothing_learned_without_a_run() {
        assert_eq!(learn_strata("", None), None);
        assert_eq!(learn_strata("[strata] 2026-12-16 01:00:00 engine started: x\nstrata: hello\n", None), None);
        // a run that names its arena but never finished loading: the default overhead, not proven
        let n = learn_strata("[strata] 2026-12-16 01:00:00 engine started: x\n\
            strata generate: the expert arena needs 20.00 GiB of RAM and 30.00 GiB is available; waiting\n", None)
            .unwrap();
        assert!(!n.sure && close(n.overhead_gib, DEFAULT_OVERHEAD_GIB) && n.ple == Ple::None);
        assert_eq!(strata_fit(Some(&n), 60.0, None), Fit::Maybe, "never measured: no promise");
    }

    /// Item 7's regression (q8, 2026-12-16 00:25:48, Control 0.1.80): the sweep said "full-RAM mode (fast)" at
    /// 43.2 GiB free, and the run came up 10 GiB short: a 31.88 GiB arena + the 8 GiB keep, with 12.1 GiB taken
    /// before the arena (43.2 -> 31.1).
    const Q8: &str = "[strata] 2026-12-16 00:25:48 engine started: strata.exe --serve --pack PACK\n\
        strata generate: memory guard: limit 63.7 GiB (source: meminfo), current 20.5 GiB, reclaimable cache credited \
        0.0 GiB; available 43.2 GiB (MemAvailable 43.2 GiB), floor 8192 MiB\n\
        strata generate: PLE direct read probe: 127972 rows/s (fine)\n\
        strata generate: --ram-keep-gib 8.00: the expert arena is used only if 8.00 GiB of RAM stay available after it\n\
        strata generate: the expert arena needs 39.88 GiB of RAM, with the 8.00 GiB --ram-keep-gib asks to leave free \
        and 31.10 GiB is available; waiting up to 20 s for it (another engine still exiting?) - 0 s so far\n\
        strata generate: not enough RAM for the expert arena (it needs 39.88 GiB, with the 8.00 GiB --ram-keep-gib asks \
        to leave free and 29.87 GiB is available (10.00 GiB short, after waiting)): this run reads the experts\n\
        strata generate: experts via mmap (not enough RAM for the expert arena)\n";

    #[test]
    fn q8_after_control_0_1_80_is_never_promised_full_ram() {
        let n = learn_strata(Q8, None).unwrap();
        assert!(close(n.arena_gib, 31.88) && close(n.floor_gib, 8.0) && close(n.overhead_gib, 12.1), "{n:?}");
        match strata_fit(Some(&n), 43.2, None) {
            Fit::Short(g) => assert!(close(g, 31.88 + 8.0 + 12.1 - 43.2), "{g}"),
            f => panic!("43.2 GiB free is not enough: {f:?}"),
        }
        // the run config's env turns the keep off (STRATA_RAM_KEEP_GIB=0): no keep, the guard's 2.5 GiB floor
        let off = learn_strata(Q8, Some(0.0)).unwrap();
        assert!(close(off.floor_gib, GUARD_FLOOR_GIB), "{off:?}");
        match strata_fit(Some(&off), 43.2, None) {
            Fit::Short(g) => assert!(close(g, 31.88 + 2.5 + 12.1 - 43.2), "{g}"),
            f => panic!("{f:?}"),
        }
        assert_eq!(strata_fit(Some(&off), 48.0, None), Fit::Fits);
        assert_eq!(strata_fit(Some(&off), 46.8, None), Fit::Maybe, "a thin margin is no promise");
    }

    #[test]
    fn llama_cpp_adds_its_kv_cache() {
        // 32 layers, 8 KV heads of 128: 128 KiB per token at f16; 32K tokens = 4 GiB
        let k = KvShape { layers: 32, kv_heads: 8, key_len: 128, value_len: 128, train_ctx: Some(131072) };
        let need = llama_need_gib(Some(5 * (1 << 30)), Some(k), Some(32768), kv_elem_bytes(None)).unwrap();
        assert!(close(need, 5.0 + 4.0 + LLAMA_EXTRA_GIB), "{need}");
        let q8 = llama_need_gib(Some(5 * (1 << 30)), Some(k), Some(32768), kv_elem_bytes(Some("q8_0"))).unwrap();
        assert!(close(q8, 5.0 + 4.0 * 34.0 / 64.0 + LLAMA_EXTRA_GIB), "{q8}");
        assert_eq!(llama_need_gib(None, Some(k), None, 2.0), None);
        let huge = KvShape { layers: 9_999_999, kv_heads: 9_999_999, key_len: 9_999_999, value_len: 9_999_999,
                             train_ctx: None };
        assert!(llama_need_gib(Some(1), Some(huge), Some(4096), 2.0).is_some_and(|g| g > 1e9), "no overflow, no wrap");
        assert_eq!(llama_fit(Some(10.0), 6.0, 5.0, None), Fit::Fits, "RAM and VRAM together");
        assert_eq!(llama_fit(Some(10.0), 4.0, 2.0, None), Fit::Short(4.0));
        assert_eq!(llama_fit(Some(10.0), 4.0, 2.0, Some(1.0)), Fit::Ssd);
        assert_eq!(llama_fit(None, 4.0, 2.0, None), Fit::Unknown);
    }
}
