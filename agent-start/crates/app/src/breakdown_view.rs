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

/// The folded bar's tone for a slice: the engine (and its other part) in the accent, its reserve as the outline,
/// free as the track, every app and Windows in the one `apps` grey (design.md: categorical colours only in the
/// open list, so a colour means the same in every bar).
fn mono_tone(t: Tone) -> Tone {
    match t {
        Tone::Engine | Tone::EngineRest => Tone::Engine,
        Tone::Reserve => Tone::Reserve,
        Tone::Free => Tone::Free,
        Tone::Cat(_) | Tone::Other | Tone::System => Tone::Other,
    }
}

/// The folded bar: the slices in their mono tones, neighbours of one tone joined into one segment.
pub fn mono_segs(b: &Breakdown) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    for (s, (start, width)) in b.slices.iter().zip(b.spans()) {
        if width <= 0.0 {
            continue;
        }
        let tone = mono_tone(s.tone).code();
        match out.last_mut() {
            Some(last) if last.tone == tone && ((last.start + last.width) as f64 - start).abs() < 1e-6 => {
                last.width += width as f32;
            }
            _ => out.push(Seg { start: start as f32, width: width as f32, tone }),
        }
    }
    out
}

/// The folded legend's figures in MB: (the engine, everything else in use, free with the engine's reserve).
pub fn mono_sums(b: &Breakdown) -> (f64, f64, f64) {
    let mut sums = (0.0, 0.0, 0.0);
    for s in &b.slices {
        match mono_tone(s.tone) {
            Tone::Engine => sums.0 += s.value,
            Tone::Reserve | Tone::Free => sums.2 += s.value,
            _ => sums.1 += s.value,
        }
    }
    sums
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
    ui.set_ram_segs(model(mono_segs(&b)));
    ui.set_ram_segs_open(model(segs(&b)));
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
    ui.set_vram_segs(model(mono_segs(&b)));
    ui.set_vram_segs_open(model(segs(&b)));
    let (engine, other, free) = mono_sums(&b);
    let gb = |mb: f64| format!("{:.1} GB", mb / 1024.0);
    let engine = if engine > 0.0 { format!("{} {}", v.engine_name, gb(engine)) } else { String::new() };
    ui.set_vram_legend_engine(engine.into());
    ui.set_vram_legend_other(format!("Other {}", gb(other)).into());
    ui.set_vram_legend_free(format!("Free {}", gb(free)).into());
    ui.set_vram_rows(model(rows(&b, breakdowns::gb)));
    ui.set_vram_caption(format!("{:.0} GB card", v.total_mb / 1024.0).into());
}

/// The Context section's bar, its collapsed legend (the two biggest slices), the open list, the header, where the
/// figures come from and Hermes' files.
pub fn show_context(ui: &AppWindow, view: &ContextView) {
    let b = &view.bar;
    let tok = |n: f64| breakdowns::tokens(n);
    ui.set_ctx_segs_open(model(segs(b)));
    // folded: the engine's prompt / replies as they are; Hermes' categories as one "used" segment
    let folded = if view.from_hermes {
        // every category is the window in use: one segment in the accent, as its legend's swatch
        let mut m = mono_segs(b);
        m.iter_mut().filter(|s| s.tone != Tone::Free.code()).for_each(|s| s.tone = Tone::Engine.code());
        m
    } else {
        segs(b)
    };
    ui.set_ctx_segs(model(folded));
    let mut all = rows(b, tok);
    ui.set_ctx_rows(model(all.clone()));
    // folded: the engine's prompt / replies as before; Hermes' categories as their sum, in the accent
    all.retain(|r| r.tone != Tone::Free.code());
    if view.from_hermes {
        let used: f64 = b.slices.iter().filter(|s| s.tone != Tone::Free).map(|s| s.value).sum();
        all = vec![SegRow { name: "Used".into(), count: SharedString::new(), value: tok(used).into(),
                            pct: SharedString::new(), tone: Tone::Engine.code(), sub: false }];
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
    fn the_folded_bar_is_engine_apps_free_and_its_legend_adds_up() {
        let b = Breakdown {
            slices: vec![
                Slice { label: "Strata".into(), value: 30.0, tone: Tone::Engine },
                Slice { label: "Brave".into(), value: 10.0, tone: Tone::Cat(0) },
                Slice { label: "Discord".into(), value: 5.0, tone: Tone::Cat(1) },
                Slice { label: "Windows".into(), value: 5.0, tone: Tone::System },
                Slice { label: "Free".into(), value: 50.0, tone: Tone::Free },
            ],
            total: 100.0,
            subs: Vec::new(),
        };
        let s = mono_segs(&b);
        assert_eq!(s.iter().map(|s| s.tone).collect::<Vec<_>>(), [10, 12, 15], "no category colour folded");
        assert!((s[1].width - 0.2).abs() < 1e-6, "the apps and Windows as one segment");
        assert_eq!(mono_sums(&b), (30.0, 20.0, 50.0));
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
