//! The Overview's colour-segmented bars: what fills the RAM, the video memory and the context window, as slices
//! that add up to the whole (the last slice is Free). Pure: the process table, the GPU counters, the engine log and
//! Hermes' answer are read elsewhere and handed in. Not a port: the Python app has no such view.

use std::collections::HashSet;

use crate::ram_breakdown::{self as rb, RamScan};

/// The colour a slice is drawn in. The window maps each to a theme token (ui/theme.slint, `Theme.seg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// the engine itself (the mono accent)
    Engine,
    /// the engine's second part (rest of Strata in the VRAM bar)
    EngineRest,
    /// one of the muted categorical colours, by place (0..CATS)
    Cat(u8),
    /// everything grouped as "Other apps" / "Display & other apps"
    Other,
    /// Windows & services
    System,
    /// VRAM the engine keeps free on purpose (drawn as a quiet outline)
    Reserve,
    /// free: the track
    Free,
}

/// How many categorical colours the theme has.
pub const CATS: u8 = 8;
/// The RAM bar names this many apps; the rest are "Other apps".
pub const TOP_APPS: usize = 5;

impl Tone {
    /// The number the window's `Theme.seg(int)` takes.
    pub fn code(self) -> i32 {
        match self {
            Tone::Engine => 10,
            Tone::EngineRest => 11,
            Tone::Cat(i) => i32::from(i % CATS),
            Tone::Other => 12,
            Tone::System => 13,
            Tone::Reserve => 14,
            Tone::Free => 15,
        }
    }
}

/// One slice of a bar: its name, its size (MB, or tokens for the context) and its colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub label: String,
    pub value: f64,
    pub tone: Tone,
}

/// A bar's slices with the whole they share. Every value is >= 0 and the values add up to `total`. `subs`: a part of
/// a slice the list names on a line of its own under it (index of the slice, the part), not drawn on the bar and not
/// counted again in the whole (Strata's expert cache under Strata).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Breakdown {
    pub slices: Vec<Slice>,
    pub total: f64,
    pub subs: Vec<(usize, Slice)>,
}

impl Breakdown {
    /// (start, width) of each slice as fractions of the whole, for the bar.
    pub fn spans(&self) -> Vec<(f64, f64)> {
        let mut at = 0.0f64;
        self.slices
            .iter()
            .map(|s| {
                let w = if self.total > 0.0 { (s.value / self.total).clamp(0.0, 1.0) } else { 0.0 };
                let span = (at.min(1.0), w.min((1.0 - at).max(0.0)));
                at += w;
                span
            })
            .collect()
    }

    /// A slice's share of the whole, "24%" ("<1%" for a sliver, "0%" for nothing).
    pub fn pct(&self, value: f64) -> String {
        pct(value, self.total)
    }
}

/// "24%", "<1%" for a sliver above zero, "0%".
pub fn pct(value: f64, total: f64) -> String {
    if total <= 0.0 || value <= 0.0 || !value.is_finite() {
        return "0%".into();
    }
    let p = value / total * 100.0;
    if p < 1.0 { "<1%".into() } else { format!("{:.0}%", p.min(100.0)) }
}

/// "9.6 GB" for MB, one decimal ("0.1 GB" for anything above zero but under 0.05 GB).
pub fn gb(mb: f64) -> String {
    let g = mb.max(0.0) / 1024.0;
    if g > 0.0 && g < 0.05 { "0.1 GB".into() } else { format!("{g:.1} GB") }
}

fn pos(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// One process as the breakdown worker reads it from the process table (sizes in bytes).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Unix seconds; None when the kernel gives none
    pub create_time: Option<f64>,
    pub name: String,
    /// working set: everything it holds in RAM, its shared and mapped pages included
    pub wset: f64,
    /// private working set: the part only it holds
    pub private: f64,
}

/// The engine's whole tree in this table: the seeds that still exist (the supervisor's engine processes, its
/// launcher and this app's own spawn) and every process descended from them (Strata's vision helper and control
/// python are children of the launch, siblings of strata.exe). A child counts only when its parent was created no
/// later than it (a reused parent pid does not adopt older processes). Display only: never used to end a process.
pub fn engine_tree(seeds: &[u32], procs: &[Proc]) -> HashSet<u32> {
    let born: std::collections::HashMap<u32, Option<f64>> = procs.iter().map(|p| (p.pid, p.create_time)).collect();
    let mut tree: HashSet<u32> = seeds.iter().copied().filter(|p| *p != 0 && born.contains_key(p)).collect();
    loop {
        let before = tree.len();
        for p in procs {
            if p.pid == 0 || p.pid == p.ppid || tree.contains(&p.pid) || !tree.contains(&p.ppid) {
                continue;
            }
            let older = match (born.get(&p.ppid).copied().flatten(), p.create_time) {
                (Some(parent), Some(child)) => parent <= child,
                _ => false,
            };
            if older {
                tree.insert(p.pid);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

/// One pass for the RAM bar and list: the engine's whole tree is the engine's, measured once from this table (its
/// processes' working sets: Strata's model and expert memory is mapped, shared with no other process, so it is in
/// its working set and not in its private one); every other process is grouped by executable by its private working
/// set, so no page shared between apps is counted twice. No engine process is ever listed as an app.
pub fn ram_scan(seeds: &[u32], procs: &[Proc]) -> RamScan {
    let tree = engine_tree(seeds, procs);
    let mut s = rb::scan(
        &tree.iter().copied().collect::<Vec<_>>(),
        procs.iter().filter(|p| p.pid != 0).map(|p| (p.pid, p.name.as_str(), p.private)),
    );
    let engine: Vec<&Proc> = procs.iter().filter(|p| tree.contains(&p.pid)).collect();
    s.engine_mb = engine.iter().map(|p| pos(p.wset)).sum::<f64>() / (1024.0 * 1024.0);
    s.engine_count = engine.len();
    s
}

/// Seconds after a start or stop settled when the table is read once more (a process still exiting at the first
/// read is gone by then).
pub const SETTLE_AGAIN_S: f64 = 3.0;

/// Should the breakdown worker read the process table now (seconds on one clock; the window asks only while it is
/// on screen)? Never read yet; SCAN_S after the last read; at once when an engine start or stop has settled since
/// the last read; and once more SETTLE_AGAIN_S after that settle.
pub fn scan_due(now: f64, last_ask: Option<f64>, settled: Option<f64>) -> bool {
    let Some(last) = last_ask else { return true };
    if now - last >= rb::SCAN_S {
        return true;
    }
    settled.is_some_and(|s| last < s || (last < s + SETTLE_AGAIN_S && now >= s + SETTLE_AGAIN_S))
}

/// The scan to draw: the worker's last one only when it was asked for under the current generation (the count of
/// engine starts and stops that have settled). A scan read before a stop settled still names the engine's processes
/// (or, read while the engine was going, lists one as an app): the list then says "Collecting…" until the rescan
/// the settle asked for is in, rather than disagree with the live free figure.
pub fn current_scan(scan: Option<&(u64, RamScan)>, generation: u64) -> Option<&RamScan> {
    scan.filter(|(g, _)| *g == generation).map(|(_, s)| s)
}

/// The RAM bar: the engine (its processes), the TOP_APPS biggest apps each in its own colour, "Other apps",
/// "Windows & services" (in use but in no app's private memory: the kernel, drivers, caches, shared pages) and Free.
/// `scan`: the last `ram_scan` (None: none yet, the apps are one slice); `engine`: None while the engine is off (no
/// engine slice: the memory its processes held is free in the live figure, and they are never apps), else the
/// supervisor's own figure for it, used only until a scan has measured the engine's tree; `engine_name`: "Strata"
/// / "llama.cpp". Free is always the live figure. Private working sets can add up to more than the RAM in use (a
/// scan is older than the figure): the apps are then scaled down together so the bar never claims more than is in
/// use.
pub fn ram(total_mb: f64, avail_mb: f64, engine: Option<f64>, engine_name: &str, scan: Option<&RamScan>) -> Breakdown {
    let total = pos(total_mb);
    let free = pos(avail_mb).min(total);
    let used = total - free;
    let measured = scan.filter(|s| s.engine_count > 0).map(|s| s.engine_mb);
    let engine = engine.map_or(0.0, |own| pos(measured.unwrap_or(own))).min(used);
    let budget = used - engine;
    let mut slices = Vec::new();
    if engine > 0.0 {
        slices.push(Slice { label: engine_name.to_string(), value: engine, tone: Tone::Engine });
    }
    match scan {
        Some(scan) => {
            let groups: Vec<_> = scan.groups.iter().filter(|g| g.mb.is_finite() && g.mb > 0.0).collect();
            let sum: f64 = groups.iter().map(|g| g.mb).sum();
            let k = if sum > budget && sum > 0.0 { budget / sum } else { 1.0 };
            let top = groups.len().min(TOP_APPS);
            for (i, g) in groups[..top].iter().enumerate() {
                slices.push(Slice { label: g.name.clone(), value: g.mb * k, tone: Tone::Cat(i as u8) });
            }
            let rest: f64 = groups[top..].iter().map(|g| g.mb).sum::<f64>() * k;
            if rest > 0.0 {
                slices.push(Slice { label: "Other apps".into(), value: rest, tone: Tone::Other });
            }
            let system = (budget - sum * k).max(0.0);
            if system > 0.0 {
                slices.push(Slice { label: "Windows & services".into(), value: system, tone: Tone::System });
            }
        }
        None if budget > 0.0 => slices.push(Slice { label: "Apps".into(), value: budget, tone: Tone::Other }),
        None => {}
    }
    slices.push(Slice { label: "Free".into(), value: free, tone: Tone::Free });
    Breakdown { slices, total, subs: Vec::new() }
}

/// What the model needs against the RAM, for the Memory section while off: where the tick goes on the bar (the
/// RAM in use plus the need, as a fraction of the total, at most 1), the legend's entry ("Needs ~46 GB") and whether
/// it falls short of what is free now (by a whole GB or more, rounded up). The verdict itself is the engine block's
/// one line: the legend only says the figure. None when the need or the RAM is unknown.
#[derive(Debug, Clone, PartialEq)]
pub struct Need {
    pub tick: f64,
    pub line: String,
    pub short: bool,
}

pub fn need(need_mb: Option<f64>, total_mb: f64, avail_mb: f64) -> Option<Need> {
    let need = need_mb.filter(|n| n.is_finite() && *n > 0.0)?;
    let total = pos(total_mb);
    if total <= 0.0 {
        return None;
    }
    let free = pos(avail_mb).min(total);
    let tick = ((total - free + need) / total).min(1.0);
    let line = format!("Needs ~{:.0} GB", need / 1024.0);
    let short = need > free && ((need - free) / 1024.0).ceil() >= 1.0;
    Some(Need { tick, line, short })
}

/// The model drawn on the Memory bar while off (or preparing a start): an outlined segment right after the apps, inside
/// the free space, as wide as its need against the same total (`start` and `width` as fractions of it), and its legend
/// words; `legend_short` is the same cut short ("· SSD" for "· may use SSD", " −4 GB" for "· 3.2 GB short", rounded
/// up), for a line that would not fit otherwise. The legend's Free stays what is free right now; `free_after_mb` is
/// what would be left with the model loaded (0 when it is short), shown only while the pointer is on the model. Fits:
/// its need, in the accent. Short: it takes all that is free, in the warn colour, "Model ~31 GB · 4.0 GB short". Might
/// read from the SSD: its need, in the warn colour, "· may use SSD". None when the need, the RAM or the fit is unknown:
/// nothing is drawn rather than a guess.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelBar {
    pub start: f64,
    pub width: f64,
    pub warn: bool,
    pub legend: String,
    pub legend_short: String,
    pub free_after_mb: f64,
}

pub fn model_bar(need_mb: Option<f64>, total_mb: f64, avail_mb: f64, fit: Option<&crate::fit_badge::Fit>)
                 -> Option<ModelBar> {
    use crate::fit_badge::Fit;
    let need = need_mb.filter(|n| n.is_finite() && *n > 0.0)?;
    let total = pos(total_mb);
    if total <= 0.0 {
        return None;
    }
    let free = pos(avail_mb).min(total);
    let start = (total - free) / total;
    let name = format!("Model ~{:.0} GB", need / 1024.0);
    let part = need.min(free);
    let (width, warn, legend, legend_short) = match fit? {
        Fit::Fits => (part, false, name.clone(), name),
        // "Model ~31 GB · 2.4 GB short": the tilde is on the model already
        // the short form: "Model ~31 GB −3 GB" (the minus and the warn colour say it; the shortfall rounded up to
        // whole GB), for a line that would cut the Apps entry otherwise
        f @ Fit::Short(gib) => {
            let amount = f.word().trim_start_matches('~').trim_end_matches(" short").to_string();
            let whole = gib.max(0.0).ceil().max(1.0);
            (free, true, format!("{name} · {amount} short"), format!("{name} \u{2212}{whole:.0} GB"))
        }
        Fit::Ssd | Fit::Maybe => (part, true, format!("{name} · may use SSD"), format!("{name} · SSD")),
        Fit::Unknown => return None,
    };
    Some(ModelBar { start, width: width / total, warn, legend, legend_short, free_after_mb: free - width })
}

/// The section's headline figure: what is in use of the whole, "50.2 of 64 GB" (RAM: `whole_total`, the total in
/// whole GB as Windows' own pages round it) or "14.9 of 15.9 GB" (a card: one decimal, "16" for 16.0). What is free
/// is the legend's.
pub fn used_of_total(used_mb: f64, total_mb: f64, whole_total: bool) -> String {
    let total = pos(total_mb) / 1024.0;
    let used = (pos(used_mb) / 1024.0).min(total);
    let t = if whole_total { format!("{total:.0}") } else { format!("{total:.1}") };
    let t = t.strip_suffix(".0").unwrap_or(&t);
    format!("{used:.1} of {t} GB")
}

/// What the card holds per process, from one read of the per-process counters (dedicated MB, on the card only).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuUse {
    /// each of the engine tree's processes
    pub engine: Vec<f64>,
    /// every other process: (process name, MB)
    pub apps: Vec<(String, f64)>,
}

/// Split one read of the per-process counters ({pid: MB}) between the engine's whole tree (`engine_tree` of the
/// seeds, as the RAM list books it) and the other processes by name. Processes without a counter are left out.
pub fn gpu_use(seeds: &[u32], procs: &[Proc], per: &std::collections::HashMap<u32, f64>) -> GpuUse {
    let tree = engine_tree(seeds, procs);
    let mut g = GpuUse::default();
    for p in procs.iter().filter(|p| p.pid != 0) {
        let Some(mb) = per.get(&p.pid).copied() else { continue };
        if tree.contains(&p.pid) {
            g.engine.push(mb);
        } else {
            g.apps.push((p.name.clone(), mb));
        }
    }
    g
}

/// What the VRAM bar is built from (MB unless named otherwise).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VramInputs {
    /// the card's size and what is in use on it now (NVML)
    pub total_mb: f64,
    pub used_mb: f64,
    /// the per-process counters (None: not read)
    pub gpu: Option<GpuUse>,
    /// the expert cache the engine log states (GiB)
    pub cache_gib: Option<f64>,
    /// the VRAM the engine keeps free (MiB, its log or its `--vram-reserve-mib`)
    pub reserve_mib: Option<f64>,
    /// the engine runs (else no engine slice, and the reserve is not held)
    pub engine_on: bool,
    pub engine_name: String,
}

/// A named app below this (MB) is not worth a line: it stays in "Display & other apps".
const VRAM_APP_MIN_MB: f64 = 50.0;

/// The VRAM bar: the engine (its whole tree's counters, with the expert cache its log states as a line under it),
/// the TOP_APPS apps holding the most, "Display & other apps" (the rest of what is in use: Windows' desktop, small
/// apps, what no counter names), the reserve the engine keeps free, and Free. Where the engine's counters were not
/// read, the cache stands in for its share. A counter above the card's size is impossible (dwm has read 63 GB on a
/// 16 GB card) and is left out. The engine's share comes first and never exceeds what is in use; the apps' counters
/// are scaled down together when they add up to more than the rest (the counters and the card's figure are read
/// apart). So the slices add up to the card: what is in use (the header's figure), the reserve, and Free. The
/// reserve is carved out of what is free (it is free memory the engine will not fill), never more than that.
pub fn vram(v: &VramInputs) -> Breakdown {
    let total = pos(v.total_mb);
    let used = pos(v.used_mb).min(total);
    let fine = |mb: &f64| mb.is_finite() && *mb > 0.0 && *mb <= total;
    let mut slices = Vec::new();
    let mut subs = Vec::new();
    let mut engine = 0.0;
    if v.engine_on {
        let cache = v.cache_gib.map(|g| pos(g) * 1024.0);
        let counted = v.gpu.as_ref().map(|g| g.engine.iter().filter(|m| fine(m)).sum::<f64>()).filter(|e| *e > 0.0);
        engine = counted.or(cache).unwrap_or(0.0).min(used);
        if engine > 0.0 {
            slices.push(Slice { label: v.engine_name.clone(), value: engine, tone: Tone::Engine });
            let cache = cache.unwrap_or(0.0).min(engine);
            if cache > 0.0 {
                subs.push((0, Slice { label: "Expert cache".into(), value: cache, tone: Tone::Engine }));
            }
        }
    }
    let budget = used - engine;
    let mut named = 0.0;
    if let Some(g) = &v.gpu {
        let bytes = |mb: f64| mb * 1024.0 * 1024.0;
        let groups = rb::group(g.apps.iter().filter(|(_, mb)| fine(mb)).map(|(n, mb)| (n.as_str(), bytes(*mb))));
        let top: Vec<_> = groups.iter().filter(|a| a.mb >= VRAM_APP_MIN_MB).take(TOP_APPS).collect();
        let sum: f64 = top.iter().map(|a| a.mb).sum();
        let k = if sum > budget && sum > 0.0 { budget / sum } else { 1.0 };
        for (i, a) in top.iter().enumerate() {
            slices.push(Slice { label: a.name.clone(), value: a.mb * k, tone: Tone::Cat(i as u8) });
        }
        named = sum * k;
    }
    let others = (budget - named).max(0.0);
    if others > 0.0 {
        slices.push(Slice { label: "Display & other apps".into(), value: others, tone: Tone::Other });
    }
    let free = total - used;
    let reserve = if v.engine_on { v.reserve_mib.map(pos).unwrap_or(0.0).min(free) } else { 0.0 };
    if reserve > 0.0 {
        slices.push(Slice { label: format!("{} reserve", v.engine_name), value: reserve, tone: Tone::Reserve });
    }
    slices.push(Slice { label: "Free".into(), value: free - reserve, tone: Tone::Free });
    Breakdown { slices, total, subs }
}

/// "235.2K", "1M", "1.5M", "812": tokens the way the context breakdown names them, on the same 1024 base as the
/// section's own figure (text_util::fmt_tokens: a 131072 window is "128K" in both), one decimal where it says more.
pub fn tokens(n: f64) -> String {
    crate::ui_text::tokens(n)
}

/// One file Hermes loads into the prompt (AGENTS.md, a memory file...).
#[derive(Debug, Clone, PartialEq)]
pub struct ContextFile {
    pub label: String,
    pub est_tokens: f64,
    pub loaded: bool,
}

/// The context window split by category, ready to draw: the slices (the last one Free), the header
/// ("24% used · 240.8K of 1M"), where the figures come from, and the files Hermes loads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContextView {
    pub bar: Breakdown,
    pub header: String,
    /// "From Hermes · estimated", "Engine figures", "Engine · Hermes not running" (short: the line is narrow)
    pub source: String,
    pub from_hermes: bool,
    pub files: Vec<ContextFile>,
}

/// Hermes' `session.context_breakdown` answer, as parsed by `parse_hermes`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HermesContext {
    /// (id, label, tokens), in Hermes' order
    pub categories: Vec<(String, String, f64)>,
    pub context_max: f64,
    pub context_used: f64,
    pub estimated: bool,
    pub source: String,
    pub model: String,
    pub files: Vec<ContextFile>,
}

/// Parse a `session.context_breakdown` result (the JSON-RPC `result` object, or the whole response holding one).
/// None for an error answer, a malformed one or one without a window size. Unknown fields are ignored; a category
/// or file row that is not well formed is skipped rather than guessed.
pub fn parse_hermes(text: &str) -> Option<HermesContext> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let r = if v.get("result").is_some() { &v["result"] } else if v.get("error").is_some() { return None } else { &v };
    let num = |x: &serde_json::Value| x.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    let context_max = num(&r["context_max"]).filter(|m| *m > 0.0)?;
    let categories = r["categories"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| {
                    let label = c["label"].as_str().filter(|s| !s.trim().is_empty())?;
                    let id = c["id"].as_str().unwrap_or(label);
                    Some((id.to_string(), label.trim().to_string(), num(&c["tokens"])?))
                })
                .collect()
        })
        .unwrap_or_default();
    let files = r["context_files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    let label = f["label"].as_str().or_else(|| f["path"].as_str())?;
                    Some(ContextFile {
                        label: label.to_string(),
                        est_tokens: num(&f["est_tokens"]).unwrap_or(0.0),
                        loaded: f["loaded"].as_bool().unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(HermesContext {
        categories,
        context_max,
        context_used: num(&r["context_used"]).unwrap_or(0.0),
        estimated: r["context_estimated"].as_bool().unwrap_or(false),
        source: r["context_source"].as_str().unwrap_or("").to_string(),
        model: r["model"].as_str().unwrap_or("").to_string(),
        files,
    })
}

fn header(used: f64, window: f64) -> String {
    let p = if window > 0.0 { (used / window * 100.0).round().clamp(0.0, 100.0) } else { 0.0 };
    format!("{p:.0}% used · {}", crate::ui_text::of(&tokens(used), &tokens(window)))
}

/// The view from Hermes' categories. The used figure is what the categories add up to, unless Hermes' own
/// `context_used` is larger (a provider-reported count); the window is Hermes' `context_max`. Categories past
/// the window are cut so the bar never claims more than the window. Empty categories (Hermes has not built the
/// agent yet) give one "Used" slice of `context_used`.
pub fn context_from_hermes(h: &HermesContext) -> ContextView {
    let window = h.context_max;
    let mut slices = Vec::new();
    let mut left = window;
    let mut place = 0u8;
    for (_, label, t) in &h.categories {
        let v = t.min(left);
        if v <= 0.0 {
            continue;
        }
        left -= v;
        slices.push(Slice { label: label.clone(), value: v, tone: Tone::Cat(place) });
        place = place.saturating_add(1);
    }
    let sum = window - left;
    if slices.is_empty() && h.context_used > 0.0 {
        let v = h.context_used.min(window);
        slices.push(Slice { label: "Used".into(), value: v, tone: Tone::Cat(0) });
        left -= v;
    }
    let used = window - left;
    slices.push(Slice { label: "Free".into(), value: left, tone: Tone::Free });
    let shown = used.max(h.context_used.min(window)).max(sum);
    ContextView {
        bar: Breakdown { slices, total: window, subs: Vec::new() },
        header: header(shown, window),
        source: if h.estimated { "From Hermes · estimated".into() } else { "From Hermes".into() },
        from_hermes: true,
        files: h.files.clone(),
    }
}

/// The fallback view from the engine's own figures (no Hermes): prompt and replies where the engine reports them
/// apart (in the engine's accent and its second shade, as the section always drew them), else one "Used" slice,
/// then Free. `reason`: why Hermes' split is not shown.
pub fn context_from_engine(used: f64, window: f64, split: Option<(f64, f64)>, reason: &str) -> ContextView {
    let window = pos(window);
    let mut slices = Vec::new();
    let mut left = window;
    let mut add = |label: &str, v: f64, tone: Tone, left: &mut f64| {
        let v = pos(v).min(*left);
        if v > 0.0 {
            *left -= v;
            slices.push(Slice { label: label.into(), value: v, tone });
        }
    };
    match split {
        Some((prompt, replies)) => {
            add("Prompt", prompt, Tone::Engine, &mut left);
            add("Replies", replies, Tone::EngineRest, &mut left);
        }
        None => add("Used", used, Tone::Engine, &mut left),
    }
    slices.push(Slice { label: "Free".into(), value: left, tone: Tone::Free });
    ContextView {
        bar: Breakdown { slices, total: window, subs: Vec::new() },
        header: header(pos(used).min(window), window),
        source: if reason.is_empty() { "Engine figures".into() } else { format!("Engine · {reason}") },
        from_hermes: false,
        files: Vec::new(),
    }
}

/// What the Context section shows while the engine serves (the window is known): the tokens held, the window, the
/// prompt / replies split where the engine reports it, and whether this is the last request's figure rather than a
/// request running now (the section's small "last request" label).
#[derive(Debug, Clone, PartialEq)]
pub struct ContextNow {
    pub used: f64,
    pub window: f64,
    pub split: Option<(f64, f64)>,
    pub last: bool,
}

/// The Context section's memory across polls, so the section stays the whole time the engine serves: "0 of 1M"
/// before the first request, the last request's figure between requests, after a failed poll and after Strata
/// unloads the model when idle (its next request loads it again; the metrics then name no window or requests).
/// `reset` when the engine stops: the next run starts empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextKeep {
    window: Option<f64>,
    last: Option<(f64, Option<(f64, f64)>)>,
}

impl ContextKeep {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// One poll's figures: `used` (None: no request seen in this poll), `window` (None: not reported), the split,
    /// and `running`: a request is being read or answered right now. None while no window is known at all (an
    /// engine that reports none, llama.cpp: no section).
    pub fn update(
        &mut self,
        used: Option<f64>,
        window: Option<f64>,
        split: Option<(f64, f64)>,
        running: bool,
    ) -> Option<ContextNow> {
        let ok = |v: f64| v.is_finite() && v >= 0.0;
        if let Some(w) = window.filter(|w| w.is_finite() && *w > 0.0) {
            if self.window.is_some_and(|old| old != w) {
                self.last = None; // another model's window: the old figure is not this model's
            }
            self.window = Some(w);
        }
        let window = self.window?;
        let split = split.filter(|(p, r)| ok(*p) && ok(*r));
        match used.filter(|u| ok(*u)) {
            Some(u) => {
                self.last = Some((u, split));
                Some(ContextNow { used: u, window, split, last: !running })
            }
            None => match self.last {
                Some((u, split)) => Some(ContextNow { used: u, window, split, last: true }),
                None => Some(ContextNow { used: 0.0, window, split: None, last: false }),
            },
        }
    }
}

#[cfg(test)]
mod tests;
