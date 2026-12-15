//! Port of `engine_log.py`: did a Strata load get the fast full-RAM mode or fall back to the slow low-RAM mode?
//!
//! The pure half only: classifying a run block, finding the last run in a log's text, the learned arena size and the
//! tail decoding. Reading files and turning the "engine started" stamp into epoch seconds (local time, `mktime`)
//! belong to the system crate; here the stamp is kept as its six fields, validated the way `time.strptime` does.
//! The Python regexes are matched by hand (every one starts with a literal and captures `[\d.]+` or `\d+`).

use crate::pyutil::{digits, digits_dots, find_from, py_float, py_round, word_start};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Unknown,
    WaitingForRam,
    FullRam,
    LowRam,
    MmapByConfig,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Unknown => "unknown",
            Mode::WaitingForRam => "waiting_for_ram",
            Mode::FullRam => "full_ram",
            Mode::LowRam => "low_ram",
            Mode::MmapByConfig => "mmap_by_config",
        }
    }
}

/// The "engine started" stamp, local time, as `time.strptime("%Y-%m-%d %H:%M:%S")` accepts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineLoad {
    pub mode: Mode,
    pub arena_gib: Option<f64>,
    pub available_gib: Option<f64>,
    pub short_gib: Option<f64>,
    pub resident_gib: Option<f64>,
    pub gpu_slots: Option<u64>,
    pub gpu_cache_gib: Option<f64>,
    pub gpu_shrunk: bool,
    /// Python keeps epoch seconds (`started_at`); the system crate converts this stamp the same way.
    pub started: Option<Stamp>,
    /// Beyond Python (the fit badge and the "why slow" line; not in the golden parity): the memory guard's figures
    /// when the run started (RAM in use, RAM available), before the arena line replaces `available_gib`.
    pub used_gib: Option<f64>,
    pub start_available_gib: Option<f64>,
    /// `--ram-keep-gib`: the RAM the expert arena must leave free.
    pub keep_gib: Option<f64>,
    /// The PLE lookup table's size and the arena still to fill, as the residency policy line states them; whether
    /// the table was locked in RAM before the arena was filled; whether the log names Strata's own switch that keeps
    /// the direct reads (STRATA_PLE_AUTO_RAM=0).
    pub ple_table_gib: Option<f64>,
    pub ple_fill_gib: Option<f64>,
    pub ple_locked: bool,
    pub ple_fix: bool,
    /// The RAM available when the arena was first checked (the first "needs ... and X GiB is available" or "not
    /// enough RAM" figure): what the run took before the arena (vision encoder, dense weights, pinned buffers, the
    /// PLE table) is the guard's figure minus this. And the memory guard's floor (MiB in the log, GiB here).
    pub arena_seen_gib: Option<f64>,
    pub guard_floor_gib: Option<f64>,
    /// The VRAM Strata keeps free next to its expert cache, MiB: the last `reserve N MiB` / `N MiB reserved` line of
    /// the run, else the `--vram-reserve-mib N` it was started with.
    pub vram_reserve_mib: Option<f64>,
}

impl Default for EngineLoad {
    fn default() -> Self {
        Self {
            mode: Mode::Unknown,
            arena_gib: None,
            available_gib: None,
            short_gib: None,
            resident_gib: None,
            gpu_slots: None,
            gpu_cache_gib: None,
            gpu_shrunk: false,
            started: None,
            used_gib: None,
            start_available_gib: None,
            keep_gib: None,
            ple_table_gib: None,
            ple_fill_gib: None,
            ple_locked: false,
            ple_fix: false,
            arena_seen_gib: None,
            guard_floor_gib: None,
            vram_reserve_mib: None,
        }
    }
}

impl EngineLoad {
    pub fn slow(&self) -> bool {
        matches!(self.mode, Mode::LowRam | Mode::MmapByConfig)
    }
}

const VIA_MMAP: &str = "experts via mmap";
const SHRINK: &str = "shrinking the expert cache";

/// A pattern piece: a literal, a `([\d.]+)` capture or a `(\d+)` capture.
#[derive(Clone, Copy)]
enum Tok {
    Lit(&'static str),
    Num,
    Int,
}

/// Match `toks` at byte `i` of `s`; the captures and the end offset.
fn seq_at<'a>(s: &'a str, mut i: usize, toks: &[Tok]) -> Option<(Vec<&'a str>, usize)> {
    let b = s.as_bytes();
    let mut caps = Vec::new();
    for t in toks {
        match t {
            Tok::Lit(l) => {
                if !b.get(i..)?.starts_with(l.as_bytes()) {
                    return None;
                }
                i += l.len();
            }
            Tok::Num | Tok::Int => {
                let n = if matches!(t, Tok::Num) { digits_dots(&b[i..]) } else { digits(&b[i..]) };
                if n == 0 {
                    return None;
                }
                caps.push(&s[i..i + n]);
                i += n;
            }
        }
    }
    Some((caps, i))
}

/// `re.finditer` for a pattern that starts with a literal: every non-overlapping match, left to right.
fn find_all<'a>(s: &'a str, toks: &[Tok], word_boundary: bool) -> Vec<Vec<&'a str>> {
    let Tok::Lit(first) = toks[0] else { unreachable!() };
    let (mut out, mut from) = (Vec::new(), 0);
    while let Some(p) = find_from(s, first, from) {
        match seq_at(s, p, toks).filter(|_| !word_boundary || word_start(s, p)) {
            Some((caps, end)) => {
                out.push(caps);
                from = end.max(p + 1);
            }
            None => from = p + 1,
        }
    }
    out
}

fn search<'a>(s: &'a str, toks: &[Tok]) -> Option<Vec<&'a str>> {
    let Tok::Lit(first) = toks[0] else { unreachable!() };
    let mut from = 0;
    while let Some(p) = find_from(s, first, from) {
        if let Some((caps, _)) = seq_at(s, p, toks) {
            return Some(caps);
        }
        from = p + 1;
    }
    None
}

const NEEDS: [Tok; 5] = [
    Tok::Lit("expert arena needs "),
    Tok::Num,
    Tok::Lit(" GiB of RAM and "),
    Tok::Num,
    Tok::Lit(" GiB is available; waiting"),
];
const SHORT: [Tok; 5] = [
    Tok::Lit("not enough RAM for the expert arena (it needs "),
    Tok::Num,
    Tok::Lit(" GiB and "),
    Tok::Num,
    Tok::Lit(" GiB is available"),
];
/// Strata 0.1.79's form with --ram-keep-gib (not in Python's parser; only tried when Python's form is absent).
const NEEDS_KEEP: [Tok; 7] = [
    Tok::Lit("expert arena needs "),
    Tok::Num,
    Tok::Lit(" GiB of RAM, with the "),
    Tok::Num,
    Tok::Lit(" GiB --ram-keep-gib asks to leave free and "),
    Tok::Num,
    Tok::Lit(" GiB is available; waiting"),
];
const SHORT_KEEP: [Tok; 7] = [
    Tok::Lit("not enough RAM for the expert arena (it needs "),
    Tok::Num,
    Tok::Lit(" GiB, with the "),
    Tok::Num,
    Tok::Lit(" GiB --ram-keep-gib asks to leave free and "),
    Tok::Num,
    Tok::Lit(" GiB is available"),
];
const SHORT_TAIL: [Tok; 3] = [Tok::Lit(" ("), Tok::Num, Tok::Lit(" GiB short")];
const RESIDENT: [Tok; 3] = [Tok::Lit("resident RAM mode: "), Tok::Num, Tok::Lit(" GiB of experts in RAM")];
const LOADED: [Tok; 5] = [Tok::Lit("loaded "), Tok::Num, Tok::Lit(" GiB at "), Tok::Num, Tok::Lit(" GiB/s")];
const SLOTS: [Tok; 5] = [Tok::Lit("expert cache "), Tok::Int, Tok::Lit(" slots, "), Tok::Num, Tok::Lit(" GiB of VRAM")];
const KEEP: [Tok; 3] = [Tok::Lit("--ram-keep-gib "), Tok::Num, Tok::Lit(":")];
const PLE_POLICY: [Tok; 7] = [
    Tok::Lit("ple-io ram chosen by the residency policy (the table is "),
    Tok::Num,
    Tok::Lit(" GiB, the expert arena still to fill "),
    Tok::Num,
    Tok::Lit(" GiB and "),
    Tok::Num,
    Tok::Lit(" GiB of RAM is available"),
];
const PLE_LOCKED: &str = "PLE table locked in RAM";
const PLE_FIX: &str = "STRATA_PLE_AUTO_RAM=0 keeps the direct reads";
const ARENA_ANY: [&[Tok]; 3] = [
    &[Tok::Lit("expert arena needs "), Tok::Num, Tok::Lit(" GiB")],
    &[Tok::Lit("it needs "), Tok::Num, Tok::Lit(" GiB and")],
    &[Tok::Lit("loaded "), Tok::Num, Tok::Lit(" GiB at")],
];

/// `memory guard: .*?available ([\d.]+) GiB` (`.` stops at a newline).
fn guard(s: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(g) = find_from(s, "memory guard: ", from) {
        let body = g + "memory guard: ".len();
        let line_end = find_from(s, "\n", body).unwrap_or(s.len());
        let mut a = body;
        while let Some(p) = find_from(s, "available ", a).filter(|&p| p < line_end) {
            if let Some((caps, _)) = seq_at(s, p, &[Tok::Lit("available "), Tok::Num, Tok::Lit(" GiB")]) {
                return Some(caps[0]);
            }
            a = p + 1;
        }
        from = g + 1;
    }
    None
}

/// The first memory guard line's `current X GiB` (the RAM in use when the run started).
fn guard_current(s: &str) -> Option<&str> {
    let g = find_from(s, "memory guard: ", 0)?;
    let line_end = find_from(s, "\n", g).unwrap_or(s.len());
    let line = &s[g..line_end];
    let p = find_from(line, ", current ", 0)?;
    seq_at(line, p, &[Tok::Lit(", current "), Tok::Num, Tok::Lit(" GiB")]).map(|(c, _)| c[0])
}

/// The first figure the arena check saw available: the first waiting line, else the "not enough RAM" line.
fn arena_seen(block: &str) -> Option<f64> {
    let first = |toks: &[Tok], at: usize| {
        let Tok::Lit(lit) = toks[0] else { return None };
        let mut from = 0;
        while let Some(p) = find_from(block, lit, from) {
            if let Some((c, _)) = seq_at(block, p, toks) {
                return Some((p, c[at]));
            }
            from = p + 1;
        }
        None
    };
    [first(&NEEDS, 1), first(&NEEDS_KEEP, 2), first(&SHORT, 1), first(&SHORT_KEEP, 2)]
        .into_iter()
        .flatten()
        .min_by_key(|(p, _)| *p)
        .and_then(|(_, v)| py_float(v))
}

/// The first memory guard line's `floor N MiB`, in GiB.
fn guard_floor(s: &str) -> Option<f64> {
    let g = find_from(s, "memory guard: ", 0)?;
    let line_end = find_from(s, "\n", g).unwrap_or(s.len());
    let line = &s[g..line_end];
    let p = find_from(line, "floor ", 0)?;
    let (c, _) = seq_at(line, p, &[Tok::Lit("floor "), Tok::Num, Tok::Lit(" MiB")])?;
    py_float(c[0]).map(|m| m / 1024.0)
}

const RESERVE_NEW: [Tok; 3] = [Tok::Lit("reserve "), Tok::Num, Tok::Lit(" MiB")];
const RESERVE_OLD: [Tok; 2] = [Tok::Num, Tok::Lit(" MiB reserved")];
const RESERVE_ARG: [Tok; 2] = [Tok::Lit("--vram-reserve-mib "), Tok::Num];

/// The VRAM reserve the run keeps free (MiB): the latest log line that states it (Strata 0.2.2x writes "reserve N
/// MiB", 0.2.10 "N MiB reserved"), else the start's `--vram-reserve-mib N`.
fn vram_reserve(block: &str) -> Option<f64> {
    let new = find_all(block, &RESERVE_NEW, true).into_iter().map(|c| c[0]);
    let mut seen: Vec<(usize, &str)> = new.map(|c| (offset(block, c), c)).collect();
    let mut from = 0;
    while let Some(p) = find_from(block, " MiB reserved", from) {
        let start = block[..p].rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |i| i + 1);
        if start < p && seq_at(block, start, &RESERVE_OLD).is_some() {
            seen.push((start, &block[start..p]));
        }
        from = p + 1;
    }
    seen.sort_by_key(|(at, _)| *at);
    seen.last()
        .and_then(|(_, v)| py_float(v))
        .or_else(|| search(block, &RESERVE_ARG).and_then(|c| py_float(c[0])))
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Where a slice of `s` starts in it.
fn offset(s: &str, part: &str) -> usize {
    part.as_ptr() as usize - s.as_ptr() as usize
}

fn two(b: &[u8], i: usize) -> u32 {
    u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0')
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `\d{4}-\d\d-\d\d \d\d:\d\d:\d\d` at the start of `b` (shape only).
fn stamp_shape(b: &[u8]) -> bool {
    b.len() >= 19
        && b[..19].iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b' ',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        })
}

/// The stamp's fields where `time.strptime` would accept them, else None (`_epoch` returns None then).
pub fn parse_stamp(s: &str) -> Option<Stamp> {
    let b = s.as_bytes();
    if b.len() != 19 || !stamp_shape(b) {
        return None;
    }
    let year = (two(b, 0) * 100 + two(b, 2)) as i32;
    let (month, day, hour, minute, second) = (two(b, 5), two(b, 8), two(b, 11), two(b, 14), two(b, 17));
    let ok = year >= 1
        && (1..=12).contains(&month)
        && day >= 1
        && day <= days_in_month(year, month)
        && hour <= 23
        && minute <= 59
        && second <= 61;
    ok.then_some(Stamp { year, month, day, hour, minute, second })
}

/// One `^\[strata\] <stamp> engine started:(.*)$` line: its byte offset, the stamp text and the rest of the line.
fn start_lines(text: &str) -> Vec<(usize, &str, &str)> {
    let mut out = Vec::new();
    let mut ls = 0;
    loop {
        let le = find_from(text, "\n", ls).unwrap_or(text.len());
        let line = &text[ls..le];
        let pre = "[strata] ";
        if line.starts_with(pre) && stamp_shape(&line.as_bytes()[pre.len()..]) {
            let after = &line[pre.len() + 19..];
            if let Some(rest) = after.strip_prefix(" engine started:") {
                out.push((ls, &line[pre.len()..pre.len() + 19], rest));
            }
        }
        if le == text.len() {
            break;
        }
        ls = le + 1;
    }
    out
}

/// Classify one run block. Tolerant of partial text (a load still in progress).
///
/// Differs from Python only where Python raises: a capture such as "1.2.3" that `float()` refuses is skipped here.
pub fn parse(block: &str) -> EngineLoad {
    if block.is_empty() {
        return EngineLoad::default();
    }
    let mut started = None;
    let mut by_config = false;
    if let Some(&(_, stamp, rest)) = start_lines(block).first() {
        started = parse_stamp(stamp);
        by_config = rest.contains("--mmap-experts");
    }
    let (mut arena, mut available, mut short, mut resident) = (None, None, None, None);
    let (mut slots, mut cache_gib) = (None, None);
    let mut mode = Mode::Unknown;
    if let Some(v) = guard(block) {
        available = py_float(v);
    }
    let start_available = available;
    if let Some(w) = find_all(block, &NEEDS, false).last() {
        arena = py_float(w[0]);
        available = py_float(w[1]);
        mode = Mode::WaitingForRam;
    } else if let Some(w) = find_all(block, &NEEDS_KEEP, false).last() {
        arena = py_float(w[0]);
        available = py_float(w[2]);
        mode = Mode::WaitingForRam;
    }
    if let Some((s, end)) = search_end(block, &SHORT) {
        arena = py_float(s[0]);
        available = py_float(s[1]);
        short = match seq_at(block, end, &SHORT_TAIL) {
            Some((t, _)) => py_float(t[0]),
            None => match (arena, available) {
                (Some(a), Some(v)) => Some(py_round(a - v, 2)),
                _ => None,
            },
        };
        mode = Mode::LowRam;
    } else if let Some((s, end)) = search_end(block, &SHORT_KEEP) {
        arena = py_float(s[0]);
        available = py_float(s[2]);
        short = match seq_at(block, end, &SHORT_TAIL) {
            Some((t, _)) => py_float(t[0]),
            None => match (arena, available) {
                (Some(a), Some(v)) => Some(py_round(a - v, 2)),
                _ => None,
            },
        };
        mode = Mode::LowRam;
    } else if block.contains(VIA_MMAP) {
        mode = Mode::LowRam;
    }
    if let Some(l) = find_all(block, &LOADED, true).last()
        && mode != Mode::LowRam
    {
        arena = py_float(l[0]);
        mode = Mode::FullRam;
    }
    let r = search(block, &RESIDENT);
    if let Some(r) = &r {
        resident = py_float(r[0]);
        if matches!(mode, Mode::Unknown | Mode::WaitingForRam) {
            mode = Mode::LowRam;
        }
    }
    if let Some(sl) = find_all(block, &SLOTS, false).last() {
        slots = sl[0].parse().ok();
        cache_gib = py_float(sl[1]);
    }
    if by_config
        && matches!(mode, Mode::LowRam | Mode::Unknown)
        && (block.contains(VIA_MMAP) || r.is_some() || mode == Mode::LowRam)
    {
        mode = Mode::MmapByConfig;
    }
    EngineLoad {
        mode,
        arena_gib: arena,
        available_gib: available,
        short_gib: short,
        resident_gib: resident,
        gpu_slots: slots,
        gpu_cache_gib: cache_gib,
        gpu_shrunk: block.contains(SHRINK),
        started,
        used_gib: guard_current(block).and_then(py_float),
        start_available_gib: start_available,
        keep_gib: search(block, &KEEP).and_then(|k| py_float(k[0])),
        ple_table_gib: search(block, &PLE_POLICY).and_then(|p| py_float(p[0])),
        ple_fill_gib: search(block, &PLE_POLICY).and_then(|p| py_float(p[1])),
        ple_locked: block.contains(PLE_LOCKED),
        ple_fix: block.contains(PLE_FIX),
        arena_seen_gib: arena_seen(block),
        guard_floor_gib: guard_floor(block),
        vram_reserve_mib: vram_reserve(block),
    }
}

/// Why a run landed in the slow Low-RAM mode, in one line, and the fix the log names (as text to show; nothing is
/// ever changed in Strata's config or launcher). (None, None) for a run that is not Low-RAM.
pub fn slow_reason(l: &EngineLoad) -> (Option<String>, Option<String>) {
    if l.mode != Mode::LowRam {
        return (None, None);
    }
    let table = l.ple_table_gib.filter(|_| l.ple_locked);
    let why = match (table, l.used_gib) {
        (Some(t), _) => Some(format!("Strata locked a {t:.1} GB lookup table in RAM first")),
        (None, Some(u)) => Some(format!("Other apps use {u:.0} GB")),
        (None, None) => None,
    };
    let fix = (table.is_some() && l.ple_fix).then(|| "Fix: set STRATA_PLE_AUTO_RAM=0 for this model".to_string());
    (why, fix)
}

/// Every run in a log's text, oldest first: each from its "engine started" line to the next one (or the end).
pub fn runs(text: &str) -> Vec<&str> {
    let starts = start_lines(text);
    let mut out = Vec::with_capacity(starts.len());
    for (i, &(at, _, _)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(text.len(), |n| n.0);
        out.push(&text[at..end]);
    }
    out
}

fn search_end<'a>(s: &'a str, toks: &[Tok]) -> Option<(Vec<&'a str>, usize)> {
    let Tok::Lit(first) = toks[0] else { unreachable!() };
    let mut from = 0;
    while let Some(p) = find_from(s, first, from) {
        if let Some(m) = seq_at(s, p, toks) {
            return Some(m);
        }
        from = p + 1;
    }
    None
}

/// The text of the last run in a log's text (its "engine started" line to the end) and its stamp; None when the
/// text has no run. `read_run`'s `since` filter: drop it when the stamp is None or more than 5 s before `since`.
pub fn last_run(text: &str) -> Option<(&str, Option<Stamp>)> {
    start_lines(text).last().map(|&(at, stamp, _)| (&text[at..], parse_stamp(stamp)))
}

/// `read_run` on text already read: `to_epoch` converts a stamp to epoch seconds (local time) like `mktime`.
pub fn read_run<'a>(text: &'a str, since: Option<f64>, to_epoch: impl Fn(&Stamp) -> Option<f64>) -> &'a str {
    let Some((run, stamp)) = last_run(text) else { return "" };
    if let Some(since) = since {
        match stamp.and_then(|s| to_epoch(&s)) {
            Some(t) if t >= since - 5.0 => {}
            _ => return "",
        }
    }
    run
}

/// `_read_tail`'s decoding: UTF-8 with replacement; when the read was cut mid-file, the partial first line goes.
pub fn tail_text(raw: &[u8], cut_mid_file: bool) -> String {
    let text = String::from_utf8_lossy(raw).into_owned();
    if cut_mid_file {
        return text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default();
    }
    text
}

/// The most recent arena size any run in this text states (what this model needs), or None.
pub fn learned_arena_gib(text: &str) -> Option<f64> {
    let b = text.as_bytes();
    let (mut found, mut i) = (None, 0);
    while i < b.len() {
        let hit = ARENA_ANY.iter().enumerate().find_map(|(k, toks)| {
            if k == 2 && (b[i] != b'l' || !word_start(text, i)) {
                return None;
            }
            seq_at(text, i, toks)
        });
        match hit {
            Some((caps, end)) => {
                found = py_float(caps[0]).or(found);
                i = end;
            }
            None => i += 1,
        }
    }
    found
}

#[cfg(test)]
pub(crate) mod fixtures {
    /// A fixture as Python's text-mode `open(..., errors="replace")` reads it: CRLF and CR become LF.
    pub fn text(name: &str) -> String {
        String::from_utf8_lossy(raw(name)).replace("\r\n", "\n").replace('\r', "\n")
    }

    pub fn raw(name: &str) -> &'static [u8] {
        match name {
            "full_ram_iq3_s.log" => include_bytes!("../../../../tests/fixtures/engine_logs/full_ram_iq3_s.log"),
            "full_ram_iq3_xxs.log" => include_bytes!("../../../../tests/fixtures/engine_logs/full_ram_iq3_xxs.log"),
            "low_ram_iq3_s.log" => include_bytes!("../../../../tests/fixtures/engine_logs/low_ram_iq3_s.log"),
            "low_ram_iq3_xxs.log" => include_bytes!("../../../../tests/fixtures/engine_logs/low_ram_iq3_xxs.log"),
            // trimmed from the owner's logs (paths stripped): the PLE residency quirk, q4 and its 512K twin
            "ple_q4.log" => include_bytes!("../../../../tests/fixtures/engine_logs/ple_q4.log"),
            "ple_q4_512k.log" => include_bytes!("../../../../tests/fixtures/engine_logs/ple_q4_512k.log"),
            _ => panic!("no fixture {name}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{raw, text};
    use super::*;

    #[test]
    fn vram_reserve_from_the_log_or_the_flag() {
        // 0.2.10: "2048 MiB reserved" (and the shrink line's "(reserve 2048 MiB)")
        assert_eq!(parse(&text("full_ram_iq3_s.log")).vram_reserve_mib, Some(2048.0));
        assert_eq!(parse(&text("full_ram_iq3_xxs.log")).vram_reserve_mib, Some(2048.0));
        // 0.2.2x: "need 1544 MiB: reserve 1280 MiB + ..." in the last run (the first run said 512)
        let q4 = text("ple_q4.log");
        assert_eq!(parse(last_run(&q4).unwrap().0).vram_reserve_mib, Some(1280.0));
        assert_eq!(parse(runs(&q4)[0]).vram_reserve_mib, Some(512.0));
        // nothing in the log yet: the start's flag
        let only = "[strata] 2026-12-16 00:13:20 engine started: strata.exe --serve --vram-reserve-mib 700\n";
        assert_eq!(parse(only).vram_reserve_mib, Some(700.0));
        // a later line beats the flag and an earlier line, in either spelling
        let two = format!("{only}strata generate: x (reserve 512 MiB)\nstrata generate: 900 MiB reserved (+1 MiB)\n");
        assert_eq!(parse(&two).vram_reserve_mib, Some(900.0));
        let two = format!("{only}strata generate: 900 MiB reserved\nstrata generate: x (need 2 MiB: reserve 512 MiB)\n");
        assert_eq!(parse(&two).vram_reserve_mib, Some(512.0));
        // neither: unknown; STRATA_PIN_RESERVE_MIB is not the reserve
        assert_eq!(parse("strata: STRATA_PIN_RESERVE_MIB changes it, 3 MiB\n").vram_reserve_mib, None);
    }

    #[test]
    fn real_blocks() {
        let full = parse(&text("full_ram_iq3_s.log"));
        assert!(full.mode == Mode::FullRam && full.arena_gib == Some(46.84) && !full.slow());
        assert_eq!((full.available_gib, full.gpu_slots, full.gpu_cache_gib), (Some(52.0), Some(1700), Some(3.27)));
        assert!(!full.gpu_shrunk);
        let low = parse(&text("low_ram_iq3_s.log"));
        assert!(low.mode == Mode::LowRam && low.slow() && low.arena_gib == Some(46.84));
        assert_eq!((low.short_gib, low.available_gib, low.resident_gib), (Some(7.53), Some(39.31), Some(13.67)));
        assert!(low.gpu_slots == Some(795) && low.gpu_shrunk);
        let s = low.started.unwrap();
        assert_eq!((s.year, s.month, s.day, s.hour, s.minute, s.second), (2026, 11, 12, 6, 12, 42));
        let lx = parse(&text("low_ram_iq3_xxs.log"));
        assert!(lx.mode == Mode::LowRam && lx.arena_gib == Some(39.97));
        let fxx = parse(&text("full_ram_iq3_xxs.log"));
        assert!(fxx.mode == Mode::FullRam && fxx.arena_gib == Some(39.97));
    }

    #[test]
    fn partial_blocks_move_forward() {
        for (name, fin) in [("full_ram_iq3_s.log", Mode::FullRam), ("low_ram_iq3_s.log", Mode::LowRam)] {
            let t = text(name);
            let lines: Vec<&str> = t.split_inclusive('\n').collect();
            let seen: Vec<Mode> = (0..=lines.len()).step_by(3).map(|i| parse(&lines[..i].concat()).mode).collect();
            assert!(seen.iter().all(|m| matches!(m, Mode::Unknown | Mode::WaitingForRam) || *m == fin), "{name}");
            assert_eq!(*seen.last().unwrap(), fin);
        }
        let t = text("low_ram_iq3_s.log");
        let lines: Vec<&str> = t.split_inclusive('\n').collect();
        assert!((1..30).any(|i| parse(&lines[..i].concat()).mode == Mode::WaitingForRam));
    }

    #[test]
    fn mmap_by_config_and_runs() {
        let mm = text("low_ram_iq3_s.log").replacen("engine started: ", "engine started: --mmap-experts ", 1);
        assert_eq!(parse(&mm).mode, Mode::MmapByConfig);
        let mut both = raw("full_ram_iq3_s.log").to_vec();
        both.extend_from_slice(raw("low_ram_iq3_s.log"));
        let all = tail_text(&both, false);
        let blk = read_run(&all, None, |_| None);
        assert!(parse(blk).mode == Mode::LowRam && blk.matches("engine started").count() == 1);
        let t_low = 1000.0;
        assert!(!read_run(&all, Some(t_low + 3.0), |_| Some(t_low)).is_empty());
        assert!(read_run(&all, Some(t_low + 60.0), |_| Some(t_low)).is_empty());
        assert_eq!(learned_arena_gib(&all), Some(46.84));
        both.extend_from_slice(b"\xff\xfe\x00garbage\x81\n");
        assert_eq!(parse(read_run(&tail_text(&both, false), None, |_| None)).mode, Mode::LowRam);
        assert_eq!(parse("").mode, Mode::Unknown);
    }

    #[test]
    fn a_slow_run_says_why() {
        let t = text("ple_q4.log");
        let last = parse(runs(&t).last().unwrap());
        assert_eq!(last.mode, Mode::LowRam);
        let ple = (last.ple_table_gib, last.ple_fill_gib, last.ple_locked, last.ple_fix);
        assert_eq!(ple, (Some(10.7), Some(19.9), true, true));
        assert_eq!((last.keep_gib, last.used_gib, last.start_available_gib), (Some(8.0), Some(24.0), Some(39.7)));
        assert_eq!((last.available_gib, last.arena_gib, last.short_gib), (Some(23.54), Some(27.92), Some(4.38)),
                   "the --ram-keep-gib form of the short line");
        let (why, fix) = slow_reason(&last);
        assert_eq!(why.as_deref(), Some("Strata locked a 10.7 GB lookup table in RAM first"));
        assert_eq!(fix.as_deref(), Some("Fix: set STRATA_PLE_AUTO_RAM=0 for this model"));
        // no table in RAM: the apps are why
        let low = parse(&text("low_ram_iq3_s.log"));
        assert_eq!(slow_reason(&low), (Some("Other apps use 28 GB".into()), None));
        // a full load needs no reason; the direct run locked nothing
        assert_eq!(slow_reason(&parse(&text("full_ram_iq3_s.log"))), (None, None));
        let direct = parse(runs(&t)[4]);
        assert!(direct.mode == Mode::FullRam && !direct.ple_locked && direct.ple_table_gib.is_none());
        assert_eq!(runs(&t).len(), 7);
        assert_eq!((last.arena_seen_gib, last.guard_floor_gib), (Some(24.84), Some(8.0)), "the first waiting figure");
        assert_eq!(parse(runs(&t)[0]).guard_floor_gib, Some(2.5));
    }

    #[test]
    fn stamps_like_strptime() {
        assert!(parse_stamp("2024-02-29 23:59:61").is_some());
        assert!(parse_stamp("2026-02-29 00:00:00").is_none());
        assert!(parse_stamp("2026-13-01 00:00:00").is_none());
        assert!(parse_stamp("2026-00-01 00:00:00").is_none());
        assert!(parse_stamp("2026-01-01 24:00:00").is_none());
    }
}

#[cfg(test)]
mod golden {
    use super::fixtures::{raw, text};
    use super::*;
    use crate::golden::load;
    use serde_json::{Value, json};

    fn out(e: &EngineLoad) -> Value {
        let st = e.started.map(|s| json!([s.year, s.month, s.day, s.hour, s.minute, s.second]));
        json!([e.mode.as_str(), e.arena_gib, e.available_gib, e.short_gib, e.resident_gib, e.gpu_slots,
               e.gpu_cache_gib, e.gpu_shrunk, st])
    }

    fn fixture_text(c: &Value) -> String {
        let t = text(c["file"].as_str().unwrap());
        let lines: Vec<&str> = t.split('\n').collect();
        let n = c["lines"].as_u64().map_or(lines.len(), |n| n as usize);
        lines[..n].join("\n")
    }

    #[test]
    fn parity_with_python() {
        let g = load("engine_log");
        for c in g["fixture_len"].as_array().unwrap() {
            let t = text(c[0].as_str().unwrap());
            assert_eq!(t.chars().count() as u64, c[1].as_u64().unwrap(), "fixture text differs from Python's");
        }
        for c in g["parse_prefix"].as_array().unwrap() {
            assert_eq!(out(&parse(&fixture_text(c))), c["out"], "parse {}", c["file"]);
            if let Some(a) = c.get("arena") {
                assert_eq!(json!(learned_arena_gib(&fixture_text(c))), *a, "arena {}", c["file"]);
            }
        }
        for c in g["parse_text"].as_array().unwrap() {
            let t = c["text"].as_str().unwrap();
            assert_eq!(out(&parse(t)), c["out"], "parse {t:?}");
            assert_eq!(json!(learned_arena_gib(t)), c["arena"], "arena {t:?}");
        }
        for c in g["read_run"].as_array().unwrap() {
            let mut bytes = Vec::new();
            for f in c["files"].as_array().unwrap() {
                bytes.extend_from_slice(raw(f.as_str().unwrap()));
            }
            bytes.extend_from_slice(c["extra"].as_str().unwrap().as_bytes());
            let max = c["max_bytes"].as_u64().unwrap() as usize;
            let start = bytes.len().saturating_sub(max);
            let chunk = &bytes[start..];
            let txt = tail_text(chunk, chunk.len() == max && bytes.len() > max);
            let run = read_run(&txt, None, |_| None);
            assert_eq!(run, c["run"].as_str().unwrap(), "read_run {:?} {max}", c["files"]);
            assert_eq!(json!(learned_arena_gib(&txt)), c["arena"]);
        }
    }
}
