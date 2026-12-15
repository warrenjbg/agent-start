//! The Overview's breakdown bars on the window: core::breakdowns' slices as the window's Seg / SegRow lists (RAM,
//! video memory, the context window). The figures are computed in core; this file only formats and hands them over.

use agent_start_core::breakdowns::{self, Breakdown, ContextView, Tone, VramInputs};
use agent_start_core::ram_breakdown::RamScan;
use slint::{ModelRc, SharedString, VecModel};

use crate::{AppWindow, CtxFile, Seg, SegRow};

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// The bar's slices (every slice with a width; Free is the track).
pub fn segs(b: &Breakdown) -> Vec<Seg> {
    b.slices
        .iter()
        .zip(b.spans())
        .filter(|(_, (_, w))| *w > 0.0)
        .map(|(s, (start, width))| Seg { start: start as f32, width: width as f32, tone: s.tone.code() })
        .collect()
}

/// The legend's lines: every slice above zero (Free always), its size in `unit` and its share; a slice's named
/// part (Strata's expert cache) on an indented line right under it.
pub fn rows(b: &Breakdown, unit: impl Fn(f64) -> String) -> Vec<SegRow> {
    let row = |s: &breakdowns::Slice, sub: bool| SegRow {
        name: crate::short(&s.label, if sub { 24 } else { 28 }).into(),
        count: SharedString::new(),
        value: unit(s.value).into(),
        pct: b.pct(s.value).into(),
        tone: s.tone.code(),
        sub,
    };
    let mut out = Vec::new();
    for (i, s) in b.slices.iter().enumerate() {
        if s.value > 0.0 || s.tone == Tone::Free {
            out.push(row(s, false));
            out.extend(b.subs.iter().filter(|(at, p)| *at == i && p.value > 0.0).map(|(_, p)| row(p, true)));
        }
    }
    out
}

/// Memory's bar and its list: the engine, the top apps, Other apps, Windows & services, Free. `scan`: the last
/// core::breakdowns::ram_scan (None: none yet); `engine`: None while the engine is off (core::breakdowns::ram).
/// No figures (`mem` None): the plain bar stays.
pub fn show_ram(
    ui: &AppWindow,
    mem: Option<(f64, f64)>,
    engine: Option<f64>,
    engine_name: &str,
    scan: Option<&RamScan>,
) {
    let Some((total, avail)) = mem else {
        ui.set_ram_segs(model(Vec::new()));
        return;
    };
    let b = breakdowns::ram(total, avail, engine, engine_name, scan);
    ui.set_ram_segs(model(segs(&b)));
    ui.set_ram_rows(model(rows(&b, breakdowns::gb)));
    ui.set_ram_caption(if scan.is_some() { "Apps by private memory" } else { "Collecting…" }.into());
    ui.set_ram_total(format!("{:.0} GB", total / 1024.0).into());
}

/// Video memory's bar and its list. No card figures (`v` None): the plain bar stays.
pub fn show_vram(ui: &AppWindow, v: Option<&VramInputs>) {
    let Some(v) = v.filter(|v| v.total_mb > 0.0) else {
        ui.set_vram_segs(model(Vec::new()));
        ui.set_vram_rows(model(Vec::new()));
        return;
    };
    let b = breakdowns::vram(v);
    ui.set_vram_segs(model(segs(&b)));
    ui.set_vram_rows(model(rows(&b, breakdowns::gb)));
    ui.set_vram_caption(format!("{:.0} GB card", v.total_mb / 1024.0).into());
}

/// The Context section's bar, its collapsed legend (the two biggest slices), the open list, the header, where the
/// figures come from and Hermes' files.
pub fn show_context(ui: &AppWindow, view: &ContextView) {
    let b = &view.bar;
    let tok = |n: f64| breakdowns::tokens(n);
    ui.set_ctx_segs(model(segs(b)));
    let mut all = rows(b, tok);
    ui.set_ctx_rows(model(all.clone()));
    // collapsed: the engine's prompt / replies as before; Hermes' categories: the two biggest
    all.retain(|r| r.tone != Tone::Free.code());
    if view.from_hermes {
        let value = |r: &SegRow| b.slices.iter().find(|s| s.tone.code() == r.tone).map_or(0.0, |s| s.value);
        all.sort_by(|x, y| value(y).total_cmp(&value(x)));
    }
    all.truncate(2);
    ui.set_ctx_legend(model(all));
    ui.set_ctx_header(view.header.clone().into());
    ui.set_ctx_source(view.source.clone().into());
    let files = view
        .files
        .iter()
        .map(|f| CtxFile { name: crate::short(&f.label, 30).into(), tokens: tok(f.est_tokens).into(), loaded: f.loaded })
        .collect();
    ui.set_ctx_files(model(files));
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::breakdowns::{Slice, Tone};

    fn bar() -> Breakdown {
        Breakdown {
            slices: vec![
                Slice { label: "Strata".into(), value: 50.0, tone: Tone::Engine },
                Slice { label: "gone".into(), value: 0.0, tone: Tone::Cat(0) },
                Slice { label: "Free".into(), value: 50.0, tone: Tone::Free },
            ],
            total: 100.0,
            subs: vec![(0, Slice { label: "Expert cache".into(), value: 20.0, tone: Tone::Engine })],
        }
    }

    #[test]
    fn empty_slices_are_not_drawn_but_free_is_listed() {
        let s = segs(&bar());
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].start, s[0].width, s[0].tone), (0.0, 0.5, 10));
        assert_eq!((s[1].start, s[1].width, s[1].tone), (0.5, 0.5, 15));
        let r = rows(&bar(), |v| format!("{v}"));
        assert_eq!(r.iter().map(|r| r.name.to_string()).collect::<Vec<_>>(), ["Strata", "Expert cache", "Free"]);
        assert_eq!(r.iter().map(|r| r.sub).collect::<Vec<_>>(), [false, true, false], "the part under its slice");
        assert_eq!((r[1].value.as_str(), r[1].pct.as_str()), ("20", "20%"));
        assert_eq!(r[2].pct, "50%");
        let mut empty = bar();
        empty.slices[2].value = 0.0;
        assert_eq!(rows(&empty, |v| format!("{v}")).len(), 3, "Free is listed even at 0");
    }
}
