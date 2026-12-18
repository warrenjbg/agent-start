//! Port of usage_history.py's pure part: per day and per model - finished requests, prompt / generated tokens,
//! average generation speed, time served and GPU energy - and the exact text of usage.json (version 1). The file
//! itself (read, set a bad copy aside, atomic write) is the system crate's; the local calendar day of a time is
//! given by the caller (`day_of`), so this module has no clock and no time zone.
//!
//! De-duplication: engines return their recent finished requests on every poll, so each request is counted once by
//! its identity (key, its own time); the newest identities are kept (and saved) so a restart does not count again.
//!
//! Not in Python: how fast prompts were read and how long the first token took (EXTRA_FIELDS). A row has them in the
//! file only once something was counted, so a file without them reads and writes as before; Python skips them.
//!
//! Differences from Python, on purpose: a counter whose number does not fit an f64 (Python raises OverflowError
//! and keeps the file unread) is a bad file here.

use std::collections::{BTreeMap, HashMap};

use crate::metrics_store::MetricsSample;
use crate::pyjson::{PyValue, dumps_compact};
use crate::pyutil::{py_round, py_strip};

pub const VERSION: i64 = 1;
pub const FILE_NAME: &str = "usage.json";
pub const UNKNOWN_MODEL: &str = "(unknown)";
pub const DEFAULT_RETENTION_DAYS: i64 = 400;
pub const MAX_SEEN: usize = 5000;
pub const RECENT_PERSIST: usize = 1000;
pub const KEEP_BAD: usize = 3;
const INT_FIELDS: [&str; 5] = ["requests", "prompt_tokens", "generated_tokens", "decode_tokens", "gpu_tokens"];
const FLOAT_FIELDS: [&str; 4] = ["decode_s", "served_s", "gpu_wh", "gpu_busy_wh"];
/// Counts first, then seconds: tokens read from prompts whose speed is known and the time that took; requests whose
/// first token was timed and the sum of those times.
const EXTRA_FIELDS: [&str; 4] = ["read_tokens", "first_token_n", "read_s", "first_token_s"];
const EXTRA_INTS: usize = 2;

fn fields() -> impl Iterator<Item = &'static str> {
    INT_FIELDS.into_iter().chain(FLOAT_FIELDS).chain(EXTRA_FIELDS)
}

fn is_int(f: &str) -> bool {
    INT_FIELDS.contains(&f) || EXTRA_FIELDS[..EXTRA_INTS].contains(&f)
}

/// One model's counters for one day.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Row {
    pub requests: f64,
    pub prompt_tokens: f64,
    pub generated_tokens: f64,
    pub decode_tokens: f64,
    pub gpu_tokens: f64,
    pub decode_s: f64,
    pub served_s: f64,
    pub gpu_wh: f64,
    pub gpu_busy_wh: f64,
    pub read_tokens: f64,
    pub read_s: f64,
    pub first_token_n: f64,
    pub first_token_s: f64,
}

impl Row {
    fn field(&mut self, f: &str) -> &mut f64 {
        match f {
            "requests" => &mut self.requests,
            "prompt_tokens" => &mut self.prompt_tokens,
            "generated_tokens" => &mut self.generated_tokens,
            "decode_tokens" => &mut self.decode_tokens,
            "gpu_tokens" => &mut self.gpu_tokens,
            "decode_s" => &mut self.decode_s,
            "served_s" => &mut self.served_s,
            "gpu_wh" => &mut self.gpu_wh,
            "read_tokens" => &mut self.read_tokens,
            "read_s" => &mut self.read_s,
            "first_token_n" => &mut self.first_token_n,
            "first_token_s" => &mut self.first_token_s,
            _ => &mut self.gpu_busy_wh,
        }
    }

    fn add(&mut self, o: &Row) {
        for f in fields() {
            let v = *o.clone().field(f);
            *self.field(f) += v;
        }
    }

    /// Token-weighted average generation speed (None: no usable speed).
    pub fn decode_tps(&self) -> Option<f64> {
        (self.decode_tokens > 0.0 && self.decode_s > 0.0).then(|| self.decode_tokens / self.decode_s)
    }

    /// Average speed prompts were read at, by tokens (None: not measured).
    pub fn read_tps(&self) -> Option<f64> {
        (self.read_tokens > 0.0 && self.read_s > 0.0).then(|| self.read_tokens / self.read_s)
    }

    /// Average seconds to a reply's first token (None: not measured).
    pub fn first_token_avg(&self) -> Option<f64> {
        (self.first_token_n > 0.0).then(|| self.first_token_s / self.first_token_n)
    }

    /// Generated tokens per watt-hour of the energy used while replies ran (None: not measured).
    pub fn tokens_per_wh(&self) -> Option<f64> {
        (self.gpu_tokens > 0.0 && self.gpu_busy_wh > 0.0).then(|| self.gpu_tokens / self.gpu_busy_wh)
    }
}

/// "YYYY-MM-DD" -> model id -> counters
pub type Days = BTreeMap<String, BTreeMap<String, Row>>;
/// A request's identity: (key, its own time)
pub type Ident = (String, Option<f64>);

fn num(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Int(d) => d.parse::<f64>().ok().filter(|f| f.is_finite()),
        PyValue::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    }
}

/// The row key for a model id; None / blank -> '(unknown)'.
pub fn model_key(model: Option<&str>) -> String {
    match model.map(py_strip) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => UNKNOWN_MODEL.to_string(),
    }
}

// ------------------------------------------------------------------------------------------- calendar days
/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A strict 'YYYY-MM-DD' that names a real date (date.fromisoformat(d).isoformat() == d), as days since 1970.
pub fn parse_day(day: &str) -> Option<i64> {
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    if !digits(&b[..4]) || !digits(&b[5..7]) || !digits(&b[8..]) {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (day[..4].parse().ok()?, day[5..7].parse().ok()?, day[8..].parse().ok()?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if y < 1 || !(1..=12).contains(&m) || d < 1 || d > dim[(m - 1) as usize] {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn day_string(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The oldest day key kept: `retention_days` calendar days including today.
pub fn retention_cutoff(today: &str, retention_days: i64) -> String {
    let t = parse_day(today).unwrap_or(0);
    day_string(t - (retention_days.max(1) - 1))
}

/// Drop days older than the window. Returns how many were dropped.
pub fn prune(days: &mut Days, today: &str, retention_days: i64) -> usize {
    let cutoff = retention_cutoff(today, retention_days);
    let before = days.len();
    days.retain(|d, _| d.as_str() >= cutoff.as_str());
    before - days.len()
}

// ------------------------------------------------------------------------------------------- the file
/// Validate a loaded usage.json document -> (days, recent). Any junk rejects the whole file (Err: why).
pub fn parse_doc(doc: &PyValue) -> Result<(Days, Vec<Ident>), String> {
    let PyValue::Dict(_) = doc else { return Err("not a JSON object".into()) };
    let ok_version = match doc.get("version") {
        Some(PyValue::Int(d)) => d == "1",
        Some(PyValue::Float(f)) => *f == 1.0,
        _ => false,
    };
    if !ok_version {
        return Err("unsupported version".into());
    }
    let mut days = Days::new();
    match doc.get("days") {
        None => {}
        Some(PyValue::Dict(items)) => {
            for (day, models) in items {
                if parse_day(day).is_none() {
                    return Err(format!("bad day {day:?}"));
                }
                let PyValue::Dict(models) = models else { return Err(format!("day {day} is not an object")) };
                let mut out = BTreeMap::new();
                for (model, row) in models {
                    let PyValue::Dict(_) = row else { return Err(format!("bad model row {model:?} on {day}")) };
                    if model.is_empty() {
                        return Err(format!("bad model row {model:?} on {day}"));
                    }
                    let mut clean = Row::default();
                    for f in fields() {
                        let Some(raw) = row.get(f) else { continue };
                        let v = num(raw).filter(|v| *v >= 0.0);
                        let Some(v) = v.filter(|v| !is_int(f) || v.fract() == 0.0) else {
                            return Err(format!("bad {f} for {model:?} on {day}"));
                        };
                        *clean.field(f) = v;
                    }
                    out.insert(model.clone(), clean);
                }
                days.insert(day.clone(), out);
            }
        }
        Some(_) => return Err("'days' is not an object".into()),
    }
    let mut recent = Vec::new();
    match doc.get("recent") {
        None => {}
        Some(PyValue::List(items)) => {
            for item in items {
                let good = match item {
                    PyValue::List(p) if p.len() == 2 => match (&p[0], &p[1]) {
                        (PyValue::Str(k), PyValue::Null) if !k.is_empty() => Some((k.clone(), None)),
                        (PyValue::Str(k), t) if !k.is_empty() => num(t).map(|t| (k.clone(), Some(t))),
                        _ => None,
                    },
                    _ => None,
                };
                recent.push(good.ok_or("bad recent entry")?);
            }
        }
        Some(_) => return Err("'recent' is not a list".into()),
    }
    Ok((days, recent))
}

/// The text flush() writes, without the line end (floats rounded: 3 decimals, watt-hours 4).
pub fn doc_text(days: &Days, recent: &[Ident]) -> String {
    let rows = |r: &Row| {
        let mut r = *r;
        let mut out: Vec<(String, PyValue)> = Vec::new();
        for f in INT_FIELDS {
            out.push((f.into(), PyValue::Int(format!("{}", *r.field(f) as u64))));
        }
        for f in FLOAT_FIELDS {
            let n = if f == "gpu_wh" || f == "gpu_busy_wh" { 4 } else { 3 };
            out.push((f.into(), PyValue::Float(py_round(*r.field(f), n))));
        }
        for f in EXTRA_FIELDS {
            let v = *r.field(f);
            if v > 0.0 {
                let v = if is_int(f) { PyValue::Int(format!("{}", v as u64)) } else { PyValue::Float(py_round(v, 3)) };
                out.push((f.into(), v));
            }
        }
        PyValue::Dict(out)
    };
    let days = days
        .iter()
        .map(|(d, models)| (d.clone(), PyValue::Dict(models.iter().map(|(m, r)| (m.clone(), rows(r))).collect())))
        .collect();
    let recent = recent
        .iter()
        .map(|(k, t)| PyValue::List(vec![PyValue::Str(k.clone()), t.map_or(PyValue::Null, PyValue::Float)]))
        .collect();
    dumps_compact(&PyValue::Dict(vec![
        ("version".into(), PyValue::Int("1".into())),
        ("days".into(), PyValue::Dict(days)),
        ("recent".into(), PyValue::List(recent)),
    ]))
}

// ------------------------------------------------------------------------------------------- energy
/// Splits a running GPU energy total (joules) into the energy used while the engine served and the part while a
/// reply ran, poll by poll (usage_history.EnergyMeter).
#[derive(Debug, Default, Clone)]
pub struct EnergyMeter {
    last: Option<(f64, f64)>,
    busy: bool,
    wh: f64,
    busy_wh: f64,
}

impl EnergyMeter {
    pub const MAX_GAP_S: f64 = 5.0;

    pub fn metering(&self) -> bool {
        self.last.is_some()
    }

    pub fn pause(&mut self) {
        self.last = None;
        self.busy = false;
    }

    /// One poll; the watt-hours it added.
    pub fn step(&mut self, joules: Option<f64>, now: f64, serving: bool, busy: bool) -> f64 {
        let (Some(j), true) = (joules.filter(|j| j.is_finite()), serving && now.is_finite()) else {
            self.pause();
            return 0.0;
        };
        let (prev, was_busy) = (self.last, self.busy);
        self.last = Some((now, j));
        self.busy = busy;
        let Some(prev) = prev else { return 0.0 };
        let (dt, dj) = (now - prev.0, j - prev.1);
        if !(dt > 0.0 && dt <= Self::MAX_GAP_S) || dj <= 0.0 {
            return 0.0;
        }
        let wh = dj / 3600.0;
        self.wh += wh;
        if busy || was_busy {
            self.busy_wh += wh;
        }
        wh
    }

    /// (watt-hours while serving, the part while a reply ran) since the last take.
    pub fn take(&mut self) -> (f64, f64) {
        let out = (self.wh, self.busy_wh.min(self.wh));
        self.wh = 0.0;
        self.busy_wh = 0.0;
        out
    }
}

// ------------------------------------------------------------------------------------------- the history
fn ident_key(i: &Ident) -> (String, Option<u64>) {
    (i.0.clone(), i.1.map(|t| if t == 0.0 { 0.0f64.to_bits() } else { t.to_bits() }))
}

/// The history in memory (UsageHistory without its file): counters, the seen requests (oldest first), dirty.
#[derive(Debug, Clone)]
pub struct History {
    pub days: Days,
    order: BTreeMap<u64, Ident>,
    pos: HashMap<(String, Option<u64>), u64>,
    next: u64,
    pub dirty: bool,
    pub retention_days: i64,
    max_seen: usize,
    recent_persist: usize,
}

/// One day: totals and one row per model (most requests first).
#[derive(Debug, Clone, PartialEq)]
pub struct DayRow {
    pub date: String,
    pub total: Row,
    pub models: Vec<(String, Row)>,
}

/// Totals over a span: the days WITH data (first, last, how many).
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub total: Row,
    pub models: Vec<(String, Row)>,
    pub first: Option<String>,
    pub last: Option<String>,
    pub active_days: usize,
}

fn model_rows(per: &BTreeMap<String, Row>) -> Vec<(String, Row)> {
    let mut v: Vec<(String, Row)> = per.iter().map(|(m, r)| (m.clone(), *r)).collect();
    v.sort_by(|a, b| {
        b.1.requests
            .total_cmp(&a.1.requests)
            .then(b.1.served_s.total_cmp(&a.1.served_s))
            .then(a.0.cmp(&b.0))
    });
    v
}

impl Default for History {
    fn default() -> Self {
        Self::new(DEFAULT_RETENTION_DAYS, MAX_SEEN, RECENT_PERSIST)
    }
}

impl History {
    pub fn new(retention_days: i64, max_seen: usize, recent_persist: usize) -> Self {
        let max_seen = max_seen.max(1);
        Self {
            days: Days::new(),
            order: BTreeMap::new(),
            pos: HashMap::new(),
            next: 0,
            dirty: false,
            retention_days: retention_days.max(1),
            max_seen,
            recent_persist: recent_persist.min(max_seen),
        }
    }

    /// What a file held (UsageHistory._load): the newest seen identities, the window pruned (then dirty).
    pub fn load(&mut self, days: Days, recent: Vec<Ident>, today: &str) {
        self.days = days;
        let skip = recent.len().saturating_sub(self.max_seen);
        for i in recent.into_iter().skip(skip) {
            self.see(i);
        }
        if prune(&mut self.days, today, self.retention_days) > 0 {
            self.dirty = true;
        }
    }

    /// A late successful read (the file was unreadable at start): its history is added under ours.
    pub fn merge_loaded(&mut self, days: Days, recent: Vec<Ident>) {
        for (day, models) in days {
            for (model, row) in models {
                self.days.entry(day.clone()).or_default().entry(model).or_default().add(&row);
            }
        }
        let mine: Vec<Ident> = self.order.values().cloned().collect();
        let old: Vec<Ident> = recent.into_iter().filter(|i| !self.pos.contains_key(&ident_key(i))).collect();
        self.order.clear();
        self.pos.clear();
        for i in old.into_iter().chain(mine) {
            self.see(i);
        }
        self.trim();
    }

    fn see(&mut self, i: Ident) {
        let k = ident_key(&i);
        if let Some(old) = self.pos.remove(&k) {
            self.order.remove(&old);
        }
        self.order.insert(self.next, i);
        self.pos.insert(k, self.next);
        self.next += 1;
    }

    fn trim(&mut self) {
        while self.order.len() > self.max_seen {
            let Some((_, i)) = self.order.pop_first() else { break };
            self.pos.remove(&ident_key(&i));
        }
    }

    /// A new server run this app launched: request keys may repeat, so the seen ones are forgotten.
    pub fn begin_session(&mut self) {
        if !self.order.is_empty() {
            self.order.clear();
            self.pos.clear();
            self.dirty = true;
        }
    }

    /// Count the sample's finished requests not counted before. `now`: wall-clock seconds of the poll (the day of
    /// a request without its own time). `day_of`: the local calendar day of a time. Returns how many were new.
    pub fn record(&mut self, sample: Option<&MetricsSample>, now: f64, metered: bool, today: &str,
                  day_of: &dyn Fn(f64) -> String) -> usize {
        let Some(sample) = sample else { return 0 };
        if sample.requests.is_empty() {
            return 0;
        }
        let model = model_key(sample.model.as_deref());
        let min_day = retention_cutoff(today, self.retention_days);
        let mut added = 0;
        for r in &sample.requests {
            if r.key.is_empty() {
                continue;
            }
            let t = r.time.filter(|t| t.is_finite());
            let ident = (r.key.clone(), t);
            if self.pos.contains_key(&ident_key(&ident)) {
                self.see(ident); // still reported: kept among the newest
                continue;
            }
            self.see(ident);
            let day = day_of(t.unwrap_or(now));
            if day < min_day {
                continue;
            }
            let row = self.days.entry(day).or_default().entry(model.clone()).or_default();
            row.requests += 1.0;
            let tok = |v: Option<i64>| v.filter(|n| *n >= 0).map(|n| n as f64);
            let (p, g) = (tok(r.prompt_tokens), tok(r.generated_tokens));
            if let Some(p) = p.filter(|p| *p > 0.0) {
                row.prompt_tokens += p;
                if let Some(tps) = r.prompt_tps.filter(|t| t.is_finite() && *t > 0.0) {
                    row.read_tokens += p; // the tokens read, not the ones taken from the cache
                    row.read_s += p / tps;
                }
            }
            if let Some(s) = r.first_token_s.filter(|s| s.is_finite() && *s >= 0.0) {
                row.first_token_n += 1.0;
                row.first_token_s += s;
            }
            if let Some(g) = g.filter(|g| *g > 0.0) {
                row.generated_tokens += g;
                if metered {
                    row.gpu_tokens += g;
                }
                if let Some(tps) = r.decode_tps.filter(|t| t.is_finite() && *t > 0.0) {
                    row.decode_tokens += g;
                    row.decode_s += g / tps;
                }
            }
            added += 1;
        }
        self.trim();
        if added > 0 {
            self.dirty = true;
        }
        added
    }

    /// Serving seconds for one day.
    pub fn add_served(&mut self, model: Option<&str>, seconds: f64, day: &str) {
        if !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        self.days.entry(day.to_string()).or_default().entry(model_key(model)).or_default().served_s += seconds;
        self.dirty = true;
    }

    /// GPU energy for one day: `wh` while serving, `busy_wh` the part while a reply ran (clamped to wh).
    pub fn add_energy(&mut self, model: Option<&str>, wh: f64, busy_wh: f64, day: &str) {
        if !wh.is_finite() || wh <= 0.0 {
            return;
        }
        let b = if busy_wh.is_finite() && busy_wh > 0.0 { busy_wh.min(wh) } else { 0.0 };
        let row = self.days.entry(day.to_string()).or_default().entry(model_key(model)).or_default();
        row.gpu_wh += wh;
        row.gpu_busy_wh += b;
        self.dirty = true;
    }

    /// The file's text for now (prunes first); clears dirty. The caller writes it (and sets dirty again on failure).
    pub fn take_text(&mut self, today: &str) -> String {
        prune(&mut self.days, today, self.retention_days);
        let all: Vec<Ident> = self.order.values().cloned().collect();
        let recent = &all[all.len().saturating_sub(self.recent_persist)..];
        let recent = if self.recent_persist == 0 { &[][..] } else { recent };
        self.dirty = false;
        doc_text(&self.days, recent)
    }

    /// The same history with one model's counters only.
    pub fn only(&self, model: &str) -> History {
        let one = |per: &BTreeMap<String, Row>| per.get(model).map(|r| BTreeMap::from([(model.to_string(), *r)]));
        let days = self.days.iter().filter_map(|(d, per)| Some((d.clone(), one(per)?))).collect();
        History { days, ..History::new(self.retention_days, 1, 0) }
    }

    /// Days with data, newest first (at most `limit`).
    pub fn days_view(&self, limit: Option<usize>) -> Vec<DayRow> {
        self.days
            .iter()
            .rev()
            .take(limit.unwrap_or(usize::MAX))
            .map(|(d, per)| {
                let mut total = Row::default();
                per.values().for_each(|r| total.add(r));
                DayRow { date: d.clone(), total, models: model_rows(per) }
            })
            .collect()
    }

    /// Totals over the last `days` calendar days ending today (None: everything kept).
    pub fn totals(&self, days: Option<i64>, today: &str) -> Summary {
        let cutoff = days.map(|n| retention_cutoff(today, n));
        let keys: Vec<&String> = self.days.keys().filter(|d| cutoff.as_ref().is_none_or(|c| *d >= c)).collect();
        let mut per: BTreeMap<String, Row> = BTreeMap::new();
        for d in &keys {
            for (m, r) in &self.days[*d] {
                per.entry(m.clone()).or_default().add(r);
            }
        }
        let mut total = Row::default();
        per.values().for_each(|r| total.add(r));
        Summary {
            total,
            models: model_rows(&per),
            first: keys.first().map(|s| s.to_string()),
            last: keys.last().map(|s| s.to_string()),
            active_days: keys.len(),
        }
    }
}

#[cfg(test)]
mod tests;
