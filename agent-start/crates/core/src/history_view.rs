//! The usage history window's view model (history_dialog.py: the formatters and `build_view`): a bar per day of
//! tokens written, and one table - the range's totals, then newest day first with its models under it.

use crate::usage_history::{History, Row, day_string, parse_day};

pub const DASH: &str = "–";
pub const RANGES: [Option<i64>; 3] = [Some(7), Some(30), None];
pub const ALL_MAX_BARS: i64 = 90;
pub const COLUMNS: [&str; 8] = ["Day", "Requests", "Tokens in", "Tokens out", "Tok/s", "Served", "GPU Wh", "Tok/Wh"];
pub const EMPTY_TABLE: &str = "History starts with the first request after this version was installed.";
pub const AXIS_CAPTION: &str = "Tokens out per day";
pub const NOTE: &str = "Kept on this PC only. GPU energy is the whole graphics card while the engine was serving, \
                        not only the engine. Tok/Wh counts the energy used while a reply was running.";
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `f"{x:,.{d}f}"`
fn commas(x: f64, d: usize) -> String {
    let s = format!("{:.*}", d, x.abs());
    let (int, frac) = s.split_once('.').map_or((s.as_str(), None), |(a, b)| (a, Some(b)));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    if x < 0.0 && s.bytes().any(|b| b != b'0' && b != b'.') { format!("-{out}") } else { out }
}

fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

/// '1,902' below 10,000, then 3 significant digits: '10.0 K', '186 K', '3.42 M', '1.37 B'.
pub fn fmt_count(n: f64) -> String {
    let Some(v) = finite(n).filter(|v| *v > 0.0) else { return "0".into() };
    let v = v.round_ties_even();
    if v < 10_000.0 {
        return commas(v, 0);
    }
    let units = [(1e3, "K"), (1e6, "M"), (1e9, "B")];
    let mut i = 0;
    while i + 1 < units.len() && v >= units[i + 1].0 {
        i += 1;
    }
    loop {
        let x = v / units[i].0;
        let text = match x {
            x if x >= 99.95 => format!("{x:.0}"),
            x if x >= 9.995 => format!("{x:.1}"),
            x => format!("{x:.2}"),
        };
        if text.parse::<f64>().unwrap_or(0.0) >= 1000.0 && i + 1 < units.len() {
            i += 1;
            continue;
        }
        return format!("{text} {}", units[i].1);
    }
}

pub fn fmt_tps(v: Option<f64>) -> String {
    match v.and_then(finite).filter(|f| *f > 0.0) {
        Some(f) => commas(f, 1),
        None => DASH.into(),
    }
}

/// '18 m', '5 h 12 m'; '< 1 m' for a few seconds; '–' for none.
pub fn fmt_served(seconds: f64) -> String {
    let Some(s) = finite(seconds).filter(|s| *s > 0.0) else { return DASH.into() };
    let m = (s / 60.0 + 0.5) as i64;
    if m < 1 {
        return "< 1 m".into();
    }
    if m < 60 {
        return format!("{m} m");
    }
    format!("{} h {:02} m", m / 60, m % 60)
}

fn sig3(x: f64) -> String {
    if x >= 99.95 { commas(x, 0) } else if x >= 9.995 { format!("{x:.1}") } else { format!("{x:.2}") }
}

pub fn fmt_wh(wh: f64) -> String {
    match finite(wh).filter(|v| *v > 0.0) {
        None => DASH.into(),
        Some(v) if v < 0.005 => "< 0.01".into(),
        Some(v) => sig3(v),
    }
}

pub fn fmt_tok_per_wh(v: Option<f64>) -> String {
    match v.and_then(finite).filter(|f| *f > 0.0) {
        Some(f) => commas(f.round_ties_even(), 0),
        None => DASH.into(),
    }
}

fn ymd(day: i64) -> (i64, usize, i64) {
    let s = day_string(day);
    (s[..4].parse().unwrap_or(0), s[5..7].parse::<usize>().unwrap_or(1), s[8..].parse().unwrap_or(1))
}

/// '14 Oct'
pub fn fmt_date(day: i64) -> String {
    let (_, m, d) = ymd(day);
    format!("{d} {}", MONTHS[m - 1])
}

/// 'Today', 'Yesterday', else 'Wed 11 Nov'.
pub fn fmt_day(day: i64, today: i64) -> String {
    if day == today {
        return "Today".into();
    }
    if day == today - 1 {
        return "Yesterday".into();
    }
    let (_, m, d) = ymd(day);
    format!("{} {d} {}", WEEKDAYS[(day + 3).rem_euclid(7) as usize], MONTHS[m - 1])
}

/// How the figures are written: as the Python window wrote them (the golden tests' answers), or as the Rust window
/// writes every number (core::ui_text: "14.2K", "2h 14m").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Python,
    Window,
}

impl Style {
    fn count(self, n: f64) -> String {
        match self {
            Style::Python => fmt_count(n),
            Style::Window => crate::ui_text::count(n),
        }
    }

    fn served(self, s: f64) -> String {
        match self {
            Style::Python => fmt_served(s),
            Style::Window => crate::ui_text::duration_s(s).unwrap_or_else(|| DASH.into()),
        }
    }
}

/// (requests, tokens in, tokens out, tok/s, served, GPU Wh, Tok/Wh) for one span.
pub fn usage_cells(u: &Row) -> [String; 7] {
    usage_cells_in(u, Style::Python)
}

fn usage_cells_in(u: &Row, style: Style) -> [String; 7] {
    let req = finite(u.requests).unwrap_or(0.0) as i64;
    let (prompt, out) = if req <= 0 {
        (DASH.to_string(), DASH.to_string())
    } else {
        (style.count(u.prompt_tokens), style.count(u.generated_tokens))
    };
    let (wh, tpw) =
        if u.gpu_wh > 0.0 { (fmt_wh(u.gpu_wh), fmt_tok_per_wh(u.tokens_per_wh())) } else { (DASH.into(), DASH.into()) };
    [commas(req.max(0) as f64, 0), prompt, out, fmt_tps(u.decode_tps()), style.served(u.served_s), wh, tpw]
}

/// A span's tokens out as a number: 0 where the table shows a dash (no requests) or the figure is not finite.
fn out_tokens(u: &Row) -> f64 {
    if finite(u.requests).unwrap_or(0.0) <= 0.0 { 0.0 } else { finite(u.generated_tokens).unwrap_or(0.0).max(0.0) }
}

pub fn total_label(range: Option<i64>) -> String {
    match range {
        Some(7) => "Last 7 days".into(),
        Some(30) => "Last 30 days".into(),
        None => "All days".into(),
        Some(n) => format!("Last {n} days"),
    }
}

/// A span's figures the Python table does not have, as the window writes them ("–": not measured).
#[derive(Debug, Clone, PartialEq)]
pub struct More {
    /// "1,532 tok/s": prompts read
    pub read: String,
    /// "0.84 s": the average wait for a reply's first token
    pub first: String,
    /// how long the span's GPU energy was measured over ("2h 10m"): the time served that has energy figures
    pub energy_time: String,
}

fn more<'a>(u: &Row, parts: impl Iterator<Item = &'a Row>) -> More {
    let s: f64 = parts.filter(|r| r.gpu_wh > 0.0).map(|r| r.served_s).sum();
    let read = u.read_tps().and_then(finite).filter(|v| *v > 0.0);
    More {
        read: read.map_or(DASH.into(), |v| format!("{} tok/s", commas(v, if v < 99.95 { 1 } else { 0 }))),
        first: u.first_token_avg().and_then(finite).map_or(DASH.into(), crate::metrics_store::fmt_wait),
        energy_time: crate::ui_text::duration_s(s).unwrap_or_else(|| DASH.into()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableRow {
    pub is_day: bool,
    pub label: String,
    pub cells: [String; 7],
    pub more: More,
    /// tokens out, unformatted (the window's share bars; 0 for a span without requests)
    pub out_tokens: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub total_label: String,
    pub total: [String; 7],
    pub total_more: More,
    /// (day, tokens out), oldest first
    pub bars: Vec<(i64, f64)>,
    pub rows: Vec<TableRow>,
    pub has_data: bool,
    pub table_note: String,
    pub axis: [String; 3],
}

/// history_dialog._show_axis: the caption under the chart while bar `i` is hovered ("Mon 8 Dec: 12.3K tokens out",
/// "Today: no requests"); one per bar, oldest first. Empty without data (nothing to hover).
pub fn hover_captions(v: &View, today: &str) -> Vec<String> {
    hover_captions_in(v, today, Style::Python)
}

/// The Rust window's hover line: "Sun 13 Dec · 1,013 tokens out" (the day by its name, today and yesterday too).
pub fn window_captions(v: &View, today: &str) -> Vec<String> {
    hover_captions_in(v, today, Style::Window)
}

fn hover_captions_in(v: &View, today: &str, style: Style) -> Vec<String> {
    if !v.has_data {
        return Vec::new();
    }
    let t = parse_day(today).unwrap_or(0);
    v.bars
        .iter()
        .map(|(d, val)| {
            let what = if *val != 0.0 { format!("{} tokens out", style.count(*val)) } else { "no requests".into() };
            match style {
                Style::Python => format!("{}: {what}", fmt_day(*d, t)),
                Style::Window => format!("{} · {what}", fmt_day(*d, i64::MAX)), // the date itself, never "Today"
            }
        })
        .collect()
}

/// Read the history once for one range (build_view).
pub fn build_view(h: &History, range: Option<i64>, today: &str) -> View {
    build_view_in(h, range, today, Style::Python)
}

/// The same view with the Rust window's number formats (core::ui_text).
pub fn window_view(h: &History, range: Option<i64>, today: &str) -> View {
    build_view_in(h, range, today, Style::Window)
}

fn build_view_in(h: &History, range: Option<i64>, today: &str, style: Style) -> View {
    let t = parse_day(today).unwrap_or(0);
    let days = h.days_view(None);
    let summary = h.totals(range, today);
    let has_data = !days.is_empty();
    let first = days.iter().filter_map(|d| parse_day(&d.date)).min();
    let start = match range {
        Some(n) => Some(t - (n.max(1) - 1)),
        None => first.map(|f| t.min(f.max(t - (ALL_MAX_BARS - 1)))),
    };
    let bars: Vec<(i64, f64)> = match start {
        Some(s) => (s..=t)
            .map(|d| {
                let out = days.iter().find(|r| parse_day(&r.date) == Some(d)).map_or(0.0, |r| r.total.generated_tokens);
                (d, out.max(0.0))
            })
            .collect(),
        None => Vec::new(),
    };
    let cutoff = range.map(|n| t - (n - 1));
    let in_range = days.iter().filter(|r| cutoff.is_none_or(|c| parse_day(&r.date).unwrap_or(0) >= c));
    let total_more = more(&summary.total, in_range.flat_map(|r| r.models.iter().map(|m| &m.1)));
    let mut rows = Vec::new();
    for r in &days {
        let d = parse_day(&r.date).unwrap_or(0);
        if cutoff.is_some_and(|c| d < c) {
            continue;
        }
        rows.push(TableRow {
            is_day: true,
            label: fmt_day(d, t),
            cells: usage_cells_in(&r.total, style),
            more: more(&r.total, r.models.iter().map(|m| &m.1)),
            out_tokens: out_tokens(&r.total),
        });
        for (m, u) in &r.models {
            rows.push(TableRow {
                is_day: false,
                label: m.clone(),
                cells: usage_cells_in(u, style),
                more: more(u, std::iter::once(u)),
                out_tokens: out_tokens(u),
            });
        }
    }
    let table_note = if !has_data {
        EMPTY_TABLE.to_string()
    } else if rows.is_empty() {
        match range {
            Some(n) => format!("No requests in the last {n} days"),
            None => EMPTY_TABLE.into(),
        }
    } else {
        String::new()
    };
    let mut left = String::new();
    if let Some((d0, _)) = bars.first() {
        left = if *d0 == t { "Today".into() } else { fmt_date(*d0) };
        if bars.len() == 1 {
            left.clear();
        }
    }
    View {
        total_label: total_label(range),
        total: usage_cells_in(&summary.total, style),
        total_more,
        bars,
        rows,
        has_data,
        table_note,
        axis: [left, AXIS_CAPTION.into(), "Today".into()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;

    #[test]
    fn hover_captions_name_the_day_and_its_tokens() {
        let today = "2026-12-15";
        let t = parse_day(today).unwrap();
        let mut v = build_view(&History::default(), Some(7), today);
        v.bars = vec![(t - 1, 12345.0), (t, 0.0)];
        assert!(hover_captions(&v, today).is_empty(), "no data: nothing to hover");
        v.has_data = true;
        let c = hover_captions(&v, today);
        assert_eq!(c[0], format!("{}: {} tokens out", fmt_day(t - 1, t), fmt_count(12345.0)));
        assert_eq!(c[1], format!("{}: no requests", fmt_day(t, t)));
    }

    #[test]
    fn the_window_style_uses_the_one_set_of_formats() {
        let today = "2026-12-15";
        let t = parse_day(today).unwrap();
        let mut v = window_view(&History::default(), Some(7), today);
        v.bars = vec![(t - 2, 1013.0), (t, 14_200.0)];
        v.has_data = true;
        let c = window_captions(&v, today);
        assert_eq!(c[0], "Sun 13 Dec · 1,013 tokens out");
        assert_eq!(c[1], "Tue 15 Dec · 14.2K tokens out");
        let row = Row { requests: 3.0, generated_tokens: 418_000.0, served_s: 3665.0 * 60.0, ..Row::default() };
        let cells = usage_cells_in(&row, Style::Window);
        assert_eq!((cells[2].as_str(), cells[4].as_str()), ("418K", "61h 5m"));
        assert_eq!(usage_cells(&row)[2], "418 K", "the Python style stays for the golden answers");
    }

    #[test]
    fn reading_first_token_and_the_time_behind_the_energy() {
        let today = "2026-12-15";
        let mut h = History::default();
        let mut put = |day: &str, model: &str, r: Row| {
            h.days.entry(day.into()).or_default().insert(model.into(), r);
        };
        let base = Row { requests: 1.0, served_s: 3600.0, ..Row::default() };
        put("2026-12-15", "a", Row { gpu_wh: 50.0, read_tokens: 3064.0, read_s: 2.0, first_token_n: 2.0,
                                     first_token_s: 1.68, ..base });
        put("2026-12-15", "b", base); // served without energy figures: not in the time the energy is for
        put("2026-12-14", "a", Row { gpu_wh: 9.0, ..base });
        put("2026-12-01", "a", Row { gpu_wh: 9.0, ..base });
        let v = window_view(&h, Some(7), today);
        let m = |read: &str, first: &str, time: &str| More { read: read.into(), first: first.into(),
                                                             energy_time: time.into() };
        assert_eq!(v.total_more, m("1,532 tok/s", "0.84 s", "2h"));
        assert_eq!((v.rows[0].more.clone(), v.rows[0].cells[4].as_str()), (m("1,532 tok/s", "0.84 s", "1h"), "2h"));
        let b = v.rows.iter().find(|r| r.label == "b").unwrap();
        assert_eq!(b.more, m(DASH, DASH, DASH));
        assert_eq!(window_view(&h, None, today).total_more.energy_time, "3h");
        assert_eq!(window_view(&h.only("b"), None, today).total[0], "1", "one model's own history");
    }

    #[test]
    fn golden_formatters() {
        let g = golden::load("usage_history");
        let f = &g["fmt"];
        for c in f["count"].as_array().unwrap() {
            assert_eq!(fmt_count(c[0].as_f64().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        for c in f["tps"].as_array().unwrap() {
            assert_eq!(fmt_tps(c[0].as_f64()), c[1].as_str().unwrap(), "{c}");
        }
        for c in f["served"].as_array().unwrap() {
            assert_eq!(fmt_served(c[0].as_f64().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        for c in f["wh"].as_array().unwrap() {
            assert_eq!(fmt_wh(c[0].as_f64().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        for c in f["tpw"].as_array().unwrap() {
            assert_eq!(fmt_tok_per_wh(c[0].as_f64()), c[1].as_str().unwrap(), "{c}");
        }
        let today = parse_day(g["today"].as_str().unwrap()).unwrap();
        for c in f["day"].as_array().unwrap() {
            let d = parse_day(c[0].as_str().unwrap()).unwrap();
            assert_eq!(fmt_day(d, today), c[1].as_str().unwrap(), "{c}");
            assert_eq!(fmt_date(d), c[2].as_str().unwrap(), "{c}");
        }
    }

    #[test]
    fn rows_carry_tokens_out_for_the_share_bars() {
        let g = golden::load("usage_history");
        let today = g["today"].as_str().unwrap();
        let doc = crate::pyjson::loads(g["final"].as_str().unwrap().trim_end()).unwrap();
        let (days, recent) = crate::usage_history::parse_doc(&doc).unwrap();
        let mut h = History::default();
        h.load(days, recent, today);
        let v = window_view(&h, None, today);
        let mut checked = 0;
        for (i, r) in v.rows.iter().enumerate().filter(|(_, r)| r.is_day) {
            // a dash where the figure is 0, a figure where it is not
            assert_eq!(r.out_tokens > 0.0, r.cells[2] != DASH, "{}", r.label);
            let models: f64 = v.rows[i + 1..].iter().take_while(|m| !m.is_day).map(|m| m.out_tokens).sum();
            if models > 0.0 {
                assert!((models - r.out_tokens).abs() < 1e-6, "{}: models {models} vs day {}", r.label, r.out_tokens);
                checked += 1;
            }
        }
        assert!(checked > 0, "the recorded history has days with models");
    }

    #[test]
    fn golden_view() {
        let g = golden::load("usage_history");
        let today = g["today"].as_str().unwrap();
        let doc = crate::pyjson::loads(g["final"].as_str().unwrap().trim_end()).unwrap();
        let (days, recent) = crate::usage_history::parse_doc(&doc).unwrap();
        let mut h = History::default();
        h.load(days, recent, today);
        for w in g["views"].as_array().unwrap() {
            let v = build_view(&h, w["range"].as_i64(), today);
            assert_eq!(v.total_label, w["total_label"].as_str().unwrap());
            assert_eq!(v.total.to_vec(), serde_json::from_value::<Vec<String>>(w["total"].clone()).unwrap());
            let bars: Vec<f64> = v.bars.iter().map(|b| b.1).collect();
            assert_eq!(bars, serde_json::from_value::<Vec<f64>>(w["bars"].clone()).unwrap());
            let rows: Vec<(bool, String, Vec<String>)> =
                v.rows.iter().map(|r| (r.is_day, r.label.clone(), r.cells.to_vec())).collect();
            let want: Vec<(bool, String, Vec<String>)> = serde_json::from_value(w["rows"].clone()).unwrap();
            assert_eq!(rows, want);
            assert_eq!(v.table_note, w["note"].as_str().unwrap());
            assert_eq!(v.axis.to_vec(), serde_json::from_value::<Vec<String>>(w["axis"].clone()).unwrap());
        }
    }
}
