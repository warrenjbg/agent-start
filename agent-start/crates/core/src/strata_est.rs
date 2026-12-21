//! "Check fit" for a Strata launcher: will it load with the settings it would start with? Pure: the app reads the
//! run config, the engine's log and the file sizes, and hands them in. The best source wins, and the answer says
//! which it was:
//!
//! 1. Measured: finished runs of the same model file with the same settings, from the engine's own log.
//! 2. Adjusted: finished runs with another context, K/V format or picture setting, with only the parts changed that
//!    Strata's rules put a figure on. Anything else that differs: on to 3.
//! 3. Estimated: Strata's planning rules, ported for the families that have launchers on the owner's PC, each in a
//!    module of its own: `nemochonk`, `qwen4`, `flash_next` (Swift is Flash-Next). Another family is "not known
//!    until the first start".
//!
//! The ported rules are Strata Control's, under this licence:
//!
//! MIT License. Copyright (c) 2026 Niko1221 and the Strata contributors
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
//! documentation files (the "Software"), to deal in the Software without restriction, including without limitation
//! the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and
//! to permit persons to whom the Software is furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or substantial portions of
//! the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO
//! THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
//! CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
//! IN THE SOFTWARE.

pub mod flash_next;
pub mod nemochonk;
pub mod qwen4;

use crate::engine_log;
use crate::fit_answer::{Amount, Answer, Day, GIB, Loaded, Source, Speed, Verdict, middle, speed_like, usual_speed};
use crate::fit_badge::{self, Fit, GUARD_FLOOR_GIB, StrataNeeds};
use crate::ncx_log::{self, NcxRun, flag_value};
use crate::ntpath;
use crate::pyjson::PyValue;

/// The Strata Control the rules were ported from and last compared with.
pub const RULES_VERSION: &str = "0.1.85";
/// What another model family gets.
pub const NOT_KNOWN: &str = "Not known until the first start";
/// This many of the latest usable NemoChonk runs are looked at.
const LATEST: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    NemoChonk,
    Qwen4,
    FlashNext,
    Other,
}

/// What one start is set to, from its run config with Agent Start's own choices already in it (strata_tuning).
#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    pub family: Family,
    /// the model file
    pub model: String,
    pub ctx: Option<i64>,
    pub kv: Option<String>,
    pub kv_resident: Option<i64>,
    pub vision: bool,
    /// where pictures are read: "cpu", "gpu", "" (not said); and the picture reader's file
    pub vision_mode: String,
    pub vision_file: Option<String>,
    /// NemoChonk: `--dmtp5`; the others: `--mtp`
    pub drafter: bool,
    pub vram_reserve_mib: Option<i64>,
    pub prefill: String,
    /// `--ple-io X`, `--mmap-experts`: a run with another value cannot be adjusted to this one
    ple_io: String,
    mmap: bool,
    /// "ui_resource_profile" is "work": more RAM stays free
    work: bool,
    /// why this start cannot be judged, if so
    odd: Option<&'static str>,
}

/// The PC now, in GiB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pc {
    pub ram_free: f64,
    pub ram_total: f64,
    pub vram_free: Option<f64>,
    pub vram_total: Option<f64>,
}

/// What the app read for a check.
pub struct Facts<'a> {
    /// the engine log's text ("": none yet)
    pub log: &'a str,
    /// bytes of the model file and of the picture reader's
    pub model_bytes: Option<u64>,
    pub vision_bytes: Option<u64>,
    /// STRATA_RAM_KEEP_GIB, as Strata would see it
    pub keep: Option<f64>,
    /// the Strata Control in use ("0.1.85")
    pub installed: Option<&'a str>,
}

/// Read a run config. None: it has no engine arguments.
pub fn setup_of(run_cfg: &PyValue) -> Option<Setup> {
    let PyValue::List(list) = run_cfg.get("args")? else { return None };
    let args: Vec<String> = list
        .iter()
        .map(|v| match v {
            PyValue::Str(s) | PyValue::Int(s) => s.clone(),
            PyValue::Float(f) => f.to_string(),
            _ => String::new(),
        })
        .collect();
    let value = |f: &str| args.iter().rposition(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let int = |f: &str| value(f).and_then(|v| v.trim().parse::<i64>().ok());
    let has = |f: &str| args.iter().any(|a| a == f);
    let word = |k: &str| match run_cfg.get(k) {
        Some(PyValue::Str(s)) => s.to_lowercase(),
        _ => String::new(),
    };
    let nemo = word("arch") == "nemochonk" || word("family") == "nemochonk";
    let model = value(if nemo { "--model" } else { "--native" }).unwrap_or_default();
    let name = ntpath::basename(&model).to_uppercase();
    let family = if nemo {
        Family::NemoChonk
    } else if word("arch").starts_with("qwen4") && quant_of(&model).is_some() {
        Family::Qwen4
    } else if word("arch").is_empty() && name.contains("FLASH-NEXT") && size_of(&model).is_some() {
        Family::FlashNext
    } else {
        Family::Other
    };
    let block = |k: &str| run_cfg.get("vision").and_then(|v| v.get(k)).cloned();
    let (vision_mode, vision_file) = if nemo {
        (value("--vision-mode").unwrap_or_default(), value("--vision"))
    } else {
        let gpu = match block("gpu") {
            Some(PyValue::Bool(true)) => "gpu",
            Some(PyValue::Bool(false)) => "cpu",
            _ => "",
        };
        let file = match block("mmproj") {
            Some(PyValue::Str(s)) => Some(s),
            _ => None,
        };
        (gpu.to_string(), file)
    };
    // ncx has --ctx: another flag for it, a second card or a fixed share of the memory is not what was measured
    let odd = if nemo && (has("--max-context") || !model.to_lowercase().ends_with(".strata")) {
        Some("These settings are not known for NemoChonk")
    } else if nemo && ["--peer-device", "--peer-auto", "--vram-gib", "--ram-gib"].iter().any(|f| has(f)) {
        Some("A start with a memory share of its own cannot be checked")
    } else if has("--layer-split") || int("--batch").or(int("--slots")).is_some_and(|n| n >= 2) {
        Some("A start with several cards or requests cannot be checked")
    } else {
        None
    };
    Some(Setup {
        family,
        model,
        ctx: int(if nemo { "--ctx" } else { "--max-context" }),
        kv: value("--kv").map(|k| k.to_lowercase()),
        kv_resident: int("--kv-resident"),
        vision: has("--vision"),
        vision_mode,
        vision_file,
        drafter: has(if nemo { "--dmtp5" } else { "--mtp" }),
        vram_reserve_mib: int("--vram-reserve-mib"),
        prefill: value("--prefill").unwrap_or_else(|| "auto".into()),
        ple_io: value("--ple-io").unwrap_or_default(),
        mmap: has("--mmap-experts"),
        work: word("ui_resource_profile") == "work",
        odd,
    })
}

fn quant_of(model: &str) -> Option<&'static qwen4::Quant> {
    let m = model.to_uppercase();
    qwen4::QUANTS.iter().find(|q| m.contains(q.name))
}

/// The RAM the experts of a Flash-Next file fill, GiB.
fn size_of(model: &str) -> Option<f64> {
    let m = ntpath::basename(model).to_uppercase();
    flash_next::SIZES.iter().find(|(n, _)| m.contains(n)).map(|(_, gb)| gb * 1e9 / GIB)
}

/// The same model file: its name, and its folder's where both paths name one (trunk40.gguf is in every folder).
fn same_file(a: &str, b: &str) -> bool {
    let parts = |p: &str| {
        let p = ntpath::normcase(p.trim().trim_matches('"'));
        (ntpath::basename(&p).to_string(), ntpath::basename(&ntpath::dirname(&p)).to_string())
    };
    let (a, b) = (parts(a), parts(b));
    !a.0.is_empty() && a.0 == b.0 && (a.1.is_empty() || b.1.is_empty() || a.1 == b.1)
}

/// Whether `installed` is newer than the rules here. Not known: no.
pub fn rules_are_older(installed: Option<&str>) -> bool {
    let nums = |v: &str| v.split('.').map(|p| p.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    installed.and_then(|v| nums(v.trim())).zip(nums(RULES_VERSION)).is_some_and(|(i, r)| i > r)
}

/// The answer for one launcher.
pub fn check(s: &Setup, f: &Facts, pc: &Pc) -> Answer {
    if let Some(why) = s.odd {
        return Answer::unknown(why);
    }
    let seen = if s.family == Family::NemoChonk { nemochonk_seen(s, f, pc) } else { learned(s, f, pc) };
    seen.or_else(|| estimate(s, f, pc)).unwrap_or_else(|| Answer::unknown(NOT_KNOWN))
}

fn about(need: f64, free: f64) -> Amount {
    Amount { need: Some(need), free: Some(free), about: true }
}

/// The card: an engine that fills it takes what is free, up to what it took before.
fn card(need: f64, free: f64) -> Amount {
    about(need.min(free), free)
}

// ---- NemoChonk: ncx's own lines

fn nemochonk_keep(s: &Setup, f: &Facts, pc: &Pc) -> f64 {
    match f.keep.filter(|k| *k > 0.0) {
        Some(k) => k,
        None if s.work => (pc.ram_total * 0.2).ceil().clamp(5.0, 8.0),
        None => 2.0,
    }
}

fn nemochonk_start(s: &Setup, file_bytes: u64, card_gib: f64) -> nemochonk::Start {
    nemochonk::Start {
        file_bytes,
        ctx: s.ctx.unwrap_or(nemochonk::DEFAULT_CONTEXT),
        dmtp5: s.drafter,
        pictures: nemochonk::pictures(s.vision, &s.vision_mode, card_gib),
    }
}

fn nemochonk_answer(experts: f64, on_card: f64, beside: f64, vram: Amount, pc: &Pc, source: Source) -> Answer {
    let rest = experts - on_card;
    let need = rest + beside;
    let verdict = if rest <= 0.0 {
        Verdict::Vram
    } else if need <= pc.ram_free {
        Verdict::Ram
    } else {
        Verdict::Ssd
    };
    Answer { verdict, vram, ram: about(need, pc.ram_free), largest: None, source, notes: Vec::new() }
}

fn nemochonk_seen(s: &Setup, f: &Facts, pc: &Pc) -> Option<Answer> {
    let experts = nemochonk::experts_gib(f.model_bytes?);
    let free = pc.vram_free?;
    let runs: Vec<NcxRun> = ncx_log::finished(f.log).into_iter().filter(|r| same_file(&r.model, &s.model)).collect();
    let ctx = s.ctx.unwrap_or(nemochonk::DEFAULT_CONTEXT);
    // what the card and the RAM hold beside the experts, by the settings: the part that can be worked out
    let parts = |ctx: i64, dmtp5: bool, vision: bool, mode: &str, card: f64| {
        let pics = nemochonk::pictures(vision, mode, card);
        let ram = if pics == nemochonk::Pictures::Cpu { nemochonk::VISION_GIB } else { 0.0 };
        (nemochonk::fixed_gib(dmtp5, pics) + nemochonk::kv_on_card(ctx, dmtp5), ram)
    };
    let row = |r: &NcxRun| parts(ctx, s.drafter, s.vision, &s.vision_mode, r.vram_total);
    let run = |r: &NcxRun| {
        parts(r.ctx.unwrap_or(nemochonk::DEFAULT_CONTEXT), r.dmtp5, r.vision, &r.vision_mode, r.vram_total)
    };
    let same = |r: &&NcxRun| {
        r.ctx.unwrap_or(nemochonk::DEFAULT_CONTEXT) == ctx
            && (r.dmtp5, r.vision) == (s.drafter, s.vision)
            && (!s.vision || run(r) == row(r))
    };
    let exact: Vec<&NcxRun> = runs.iter().filter(same).take(LATEST).collect();
    let (used, exact) = if exact.is_empty() { (runs.iter().take(LATEST).collect(), false) } else { (exact, true) };
    let first = *used.first()?;
    let taken = middle(used.iter().map(|r| r.vram_used).collect())?;
    let room = middle(used.iter().map(|r| r.experts_vram - (row(r).0 - run(r).0)).collect())?;
    let start = nemochonk_start(s, f.model_bytes?, first.vram_total);
    let plan = nemochonk::plan(&start, free, pc.ram_free, 0.0);
    if plan.short_to_start > 0.0 {
        return None; // the rule says why
    }
    // less of the card is free than that run took: that much less for the experts
    let on_card = (room - (taken - free).max(0.0)).clamp(0.0, experts);
    let (runs, on) = (used.len(), first.day);
    let source = if exact { Source::Measured { runs, on } } else { Source::Adjusted { runs, on } };
    let beside = nemochonk_keep(s, f, pc) + row(first).1;
    Some(nemochonk_answer(experts, on_card, beside, card(taken, free), pc, source))
}

// ---- Strata's other engines: fit_badge's learning

/// What a run was started with, as far as its memory goes; the row's own settings in the same form.
#[derive(Debug, Clone, PartialEq)]
struct Start {
    ctx: Option<i64>,
    kv: Option<String>,
    kv_resident: Option<i64>,
    vision: bool,
    ple_io: String,
    mmap: bool,
}

impl Start {
    fn of_run(block: &str) -> Self {
        let line = block.lines().next().unwrap_or("").trim_end();
        let has = |f: &str| format!("{line} ").contains(&format!(" {f} "));
        let int = |f: &str| flag_value(line, f).and_then(|v| v.parse().ok());
        Self {
            ctx: int("--max-context"),
            kv: flag_value(line, "--kv").map(str::to_lowercase),
            kv_resident: int("--kv-resident"),
            vision: has("--vision"),
            ple_io: flag_value(line, "--ple-io").unwrap_or_default().to_string(),
            mmap: has("--mmap-experts"),
        }
    }

    /// The row's settings; what it leaves open is as the run had it.
    fn of_row(s: &Setup, run: &Start) -> Self {
        Self {
            ctx: s.ctx.or(run.ctx),
            kv: s.kv.clone().or_else(|| run.kv.clone()),
            kv_resident: s.kv_resident.or(run.kv_resident),
            vision: s.vision,
            ple_io: s.ple_io.clone(),
            mmap: s.mmap,
        }
    }
}

/// The K/V memory a start keeps in RAM: all of it once only a window of it is on the card. None: not known.
fn kv_ram_gib(family: Family, s: &Start) -> Option<f64> {
    let ctx = s.ctx?;
    if !s.kv_resident.is_some_and(|n| n > 0 && n < ctx) {
        return Some(0.0);
    }
    let per_token = match family {
        Family::Qwen4 => qwen4::kv_bytes(s.kv.as_deref()?)?,
        Family::FlashNext => flash_next::kv_bytes(s.kv.as_deref()?)?,
        _ => return None,
    };
    Some(ctx as f64 * per_token / GIB)
}

/// Runs that came up: what a crashed or unfinished one shows is no proof.
fn came_up(block: &str) -> bool {
    block.contains("session is up")
}

fn learned(s: &Setup, f: &Facts, pc: &Pc) -> Option<Answer> {
    let runs: Vec<&str> = engine_log::runs(f.log)
        .into_iter()
        .filter(|b| came_up(b))
        .filter(|b| {
            let line = b.lines().next().unwrap_or("").trim_end();
            flag_value(line, "--native").is_some_and(|m| same_file(m, &s.model))
        })
        .collect();
    let starts: Vec<Start> = runs.iter().map(|b| Start::of_run(b)).collect();
    let like = |want: &dyn Fn(&Start) -> bool| -> Vec<&str> {
        runs.iter().zip(&starts).filter(|(_, st)| want(st)).map(|(b, _)| *b).collect()
    };
    let exact = like(&|st| Start::of_row(s, st) == *st);
    if let Some(n) = fit_badge::learn_strata(&exact.concat(), f.keep) {
        return Some(learned_answer(&n, &exact, pc, true));
    }
    // the newest settings' runs, with the parts changed that can be worked out
    let base = starts.last()?;
    let row = Start::of_row(s, base);
    if (&row.ple_io, row.mmap) != (&base.ple_io, base.mmap) {
        return None;
    }
    let mut more = kv_ram_gib(s.family, &row)? - kv_ram_gib(s.family, base)?;
    if row.vision != base.vision && s.vision_mode != "gpu" {
        let reader = f.vision_bytes? as f64 / GIB;
        more += if row.vision { reader } else { -reader };
    }
    let runs = like(&|st| st == base);
    let mut n = fit_badge::learn_strata(&runs.concat(), f.keep)?;
    n.overhead_gib = (n.overhead_gib + more).max(0.0);
    Some(learned_answer(&n, &runs, pc, false))
}

fn learned_answer(n: &StrataNeeds, runs: &[&str], pc: &Pc, exact: bool) -> Answer {
    let avail = pc.ram_free;
    let need = n.need_gib(n.locks_table(avail));
    let (verdict, need) = match fit_badge::strata_fit(Some(n), avail, None) {
        Fit::Fits => (Verdict::Ram, need),
        Fit::Maybe => (Verdict::Maybe, need),
        Fit::Short(gib) => (Verdict::Short(gib).at(speed_like(&low_ram_speeds(runs), gib)), avail + gib),
        Fit::Ssd => (Verdict::SsdSet, need),
        Fit::Unknown => return Answer::unknown(NOT_KNOWN),
    };
    let on = runs.last().and_then(|b| engine_log::parse(b).started)
        .map(|d| Day { year: d.year, month: d.month, day: d.day });
    let count = runs.len();
    Answer {
        verdict,
        // the log does not say how much of the card was the engine's
        vram: Amount { need: None, free: pc.vram_free, about: true },
        ram: about(need, avail),
        largest: None,
        source: if exact { Source::Measured { runs: count, on } } else { Source::Adjusted { runs: count, on } },
        notes: Vec::new(),
    }
}

/// "... 1278 generated in 20631 ms (61.9 tok/s) ...": (1278, 61.9).
fn reply(line: &str) -> Option<(u64, f64)> {
    let (before, after) = line.strip_prefix("strata serve: prompt ")?.split_once(" generated in ")?;
    let tokens = before.rsplit(' ').next()?.parse().ok()?;
    let tps = after.split_once(" ms (")?.1.split_once(" tok/s)")?.0.parse::<f64>().ok()?;
    (tps.is_finite() && tps > 0.0).then_some((tokens, tps))
}

fn speed_of(block: &str) -> Option<f64> {
    usual_speed(&block.lines().filter_map(reply).collect::<Vec<_>>())
}

/// The speeds of the runs that were short of RAM (`runs`: the oldest first), the latest first.
fn low_ram_speeds(runs: &[&str]) -> Vec<Speed> {
    let of = |b: &&str| {
        let load = engine_log::parse(b);
        let missing = load.short_gib.filter(|_| load.mode == engine_log::Mode::LowRam)?;
        let on = load.started.map(|d| Day { year: d.year, month: d.month, day: d.day });
        Some(Speed { tps: speed_of(b)?, missing, on })
    };
    runs.iter().rev().filter_map(of).collect()
}

/// Where the model of the engine log's latest run went. None: it is not up yet, or the log does not say.
pub fn loaded(log: &str, model_bytes: Option<u64>) -> Option<Loaded> {
    let (run, _) = engine_log::last_run(log)?;
    let tps = speed_of(run);
    if let Some(r) = ncx_log::finished(run).first() {
        // the RAM it pinned is all the experts, or it does not say how many of them are elsewhere
        let experts = nemochonk::experts_gib(model_bytes?);
        let pinned = r.pinned.filter(|p| *p + 0.05 >= experts)?;
        return Some(Loaded { vram: Some(r.vram_used), ram: Some(pinned), tps, ..Loaded::default() });
    }
    if !came_up(run) {
        return None;
    }
    let l = engine_log::parse(run);
    match l.mode {
        engine_log::Mode::FullRam => Some(Loaded { ram: Some(l.arena_gib?), tps, ..Loaded::default() }),
        engine_log::Mode::LowRam => Some(Loaded { short: Some(l.short_gib?), tps, ..Loaded::default() }),
        engine_log::Mode::MmapByConfig => Some(Loaded { set: true, tps, ..Loaded::default() }),
        _ => None,
    }
}

// ---- no usable run: Strata's rules

fn estimate(s: &Setup, f: &Facts, pc: &Pc) -> Option<Answer> {
    if s.family == Family::Other {
        return None;
    }
    let Some(free) = pc.vram_free else {
        return Some(Answer::unknown("The graphics card's free memory could not be read"));
    };
    let source = Source::Strata { older: rules_are_older(f.installed) };
    // the RAM the engine leaves free: the keep, else its memory guard's floor
    let floor = f.keep.filter(|k| *k > 0.0).unwrap_or(GUARD_FLOOR_GIB);
    let no = |short: f64, vram_need: f64, source: Source| Answer {
        verdict: Verdict::No,
        vram: about(vram_need, free),
        ram: Amount { need: None, free: Some(pc.ram_free), about: true },
        largest: None,
        source,
        notes: vec![format!("The card needs {:.1} GB more free to start", short.max(0.1))],
    };
    // short of RAM these engines read their experts from the file: how much is missing is known, not how much is read
    let in_ram = |need: f64, vram: Amount, all_on_card: bool, source: Source| Answer {
        verdict: match need <= pc.ram_free {
            true if all_on_card => Verdict::Vram,
            true => Verdict::Ram,
            false => Verdict::Short(need - pc.ram_free),
        },
        vram,
        ram: about(need, pc.ram_free),
        largest: None,
        source,
        notes: Vec::new(),
    };
    Some(match s.family {
        Family::NemoChonk => {
            let Some(bytes) = f.model_bytes else {
                return Some(Answer::unknown("The model file could not be read"));
            };
            let start = nemochonk_start(s, bytes, pc.vram_total.unwrap_or(free));
            let keep = nemochonk_keep(s, f, pc);
            let p = nemochonk::plan(&start, free, pc.ram_free, keep);
            if p.short_to_start > 0.0 {
                return Some(no(p.short_to_start, free + p.short_to_start, source));
            }
            let reader = if start.pictures == nemochonk::Pictures::Cpu { nemochonk::VISION_GIB } else { 0.0 };
            let experts = nemochonk::experts_gib(bytes);
            nemochonk_answer(experts, p.experts_vram, keep + reader, about(p.vram_use, free), pc, source)
        }
        Family::Qwen4 => {
            let (ctx, kv) = (s.ctx.unwrap_or(qwen4::DEFAULT_CONTEXT), s.kv.as_deref().unwrap_or("int8"));
            let p = qwen4::plan(quant_of(&s.model)?, free, ctx, kv, s.drafter)?;
            in_ram(p.ple + p.spill + floor, card(p.vram_all, free), p.spill <= 0.0, source)
        }
        Family::FlashNext => {
            let start = |window: i64| flash_next::Start {
                ctx: s.ctx.unwrap_or(131_072),
                kv: s.kv.as_deref().unwrap_or("int8"),
                kv_resident: window,
                reserve_mib: s.vram_reserve_mib.unwrap_or(700),
                prefill: &s.prefill,
                mtp: s.drafter,
            };
            // Strata makes the window on the card smaller by itself, down to 4096 tokens, before it gives up
            let least = flash_next::before_cache_mib(&start(4096)) + flash_next::NEEDED_MIB;
            let least = least.min(flash_next::before_cache_mib(&start(0)) + flash_next::NEEDED_MIB) / 1024.0;
            if least > free {
                return Some(no(least - free, least, source));
            }
            in_ram(size_of(&s.model)? + floor, about(least, free), false, source)
        }
        Family::Other => return None,
    })
}

#[cfg(test)]
mod tests;
