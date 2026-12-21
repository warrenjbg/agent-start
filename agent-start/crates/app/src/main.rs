//! Agent Start (Rust): the window and tray, fed by real RAM figures, the real per-app RAM breakdown (read from the
//! kernel's process table), the real VRAM (NVML) and the real engine: Turn on / Turn off drive the ported supervisor
//! (engine_ctl -> core::server_manager -> system::engine_sys) with the settings in the data folder's config.json.
//! The speed graphs and the header's live state come from the engine's poller (Strata: /metrics; llama.cpp: /slots and
//! the run's log).
#![windows_subsystem = "windows"]

mod breakdown_view;
mod engine_ctl;
mod fit_ctl;
mod fit_probe;
mod fit_read;
mod hermes_poll;
mod history_ui;
mod load_watch;
mod low_ram;
mod restart;
mod models_ctl;
mod models_page;
mod strata_delete;
mod panels;
mod picker_ctl;
mod run_fit;
mod settings_ctl;
#[cfg(test)]
mod shots;
mod tray_models;
mod update_ctl;
mod watchers;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine_ctl::{EngineCtl, Ui};

use agent_start_core::breakdowns::{self, VramInputs};
use agent_start_core::fit_answer::Shown;
use agent_start_core::ram_breakdown::RamScan;
use agent_start_core::metrics_store::activity_texts;
use agent_start_core::model_sort::SortBy;
use agent_start_core::text_util::{ContextLevel, context_level, gb, short};
use agent_start_core::vram_sampler::{self, VramSampler};
use agent_start_system::{Memory, Nvml, ProcessTable, WinMemory, WinProcessTable};
use slint::{Color, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

slint::include_modules!();

/// main_view.METRICS_FAILS_SHOWN: failed polls in a row before the speeds say "Metrics unavailable".
const METRICS_FAILS_SHOWN: u32 = 3;
/// state.json: "Show Hermes' context breakdown" (on unless set to false)
const HERMES_CONTEXT_KEY: &str = "hermes_context";
/// The speed rows show the last 7 requests.
const BARS: usize = 7;

/// The VRAM worker: one NVML reading every INTERVAL_S (5 minutes kept), each handed to the window through the event
/// loop. Without an NVIDIA driver the section says "Unavailable" and NVML is looked for again every RETRY_S.
fn start_vram_worker(
    ui: slint::Weak<AppWindow>,
    energy_j: Arc<Mutex<Option<f64>>>,
    vram_now: Arc<Mutex<Option<(Instant, f64, f64)>>>,
) {
    std::thread::Builder::new()
        .name("vram".into())
        .spawn(move || {
            let t0 = Instant::now();
            let mut sampler = VramSampler::new(Nvml::default());
            let mut trimmed = false;
            loop {
                let now = t0.elapsed().as_secs_f64();
                sampler.sample_once(now);
                *energy_j.lock().unwrap() = sampler.energy_j(); // the card's joules, for the usage history
                if !trimmed && now >= 4.0 {
                    // start-up (the first frames, NVML's init) touched pages it will not need again
                    trimmed = true;
                    agent_start_system::trim_own_working_set();
                }
                let snap = sampler.snapshot(now);
                // the live GPU-fit check reads the newest figure (used, total MB)
                *vram_now.lock().unwrap() = match (snap.available, snap.total_mb, snap.samples.last()) {
                    (Some(true), Some(total), Some((_, used))) => Some((Instant::now(), *used, total)),
                    _ => None,
                };
                let (value, frac) = match (snap.available, snap.total_mb) {
                    (Some(true), Some(total)) if total > 0.0 => {
                        let used = snap.samples.last().map_or(0.0, |s| s.1);
                        (breakdowns::used_of_total(used, total, false), (used / total).clamp(0.0, 1.0))
                    }
                    (None, _) => ("–".to_string(), 0.0),
                    _ => ("Unavailable".to_string(), 0.0),
                };
                if ui
                    .upgrade_in_event_loop(move |ui| {
                        ui.set_vram_number(SharedString::from(value));
                        ui.set_vram_frac(frac as f32);
                    })
                    .is_err()
                {
                    return; // the event loop is gone: the app is closing
                }
                std::thread::sleep(Duration::from_secs_f64(vram_sampler::INTERVAL_S));
            }
        })
        .expect("vram thread");
}

/// The tray icon (assets\app.png drawn in code: no image files or decoders needed): the power sign on a dark
/// rounded square, with the state's dot in the corner (tray.py's LED): grey off, green serving, amber loading or
/// stopping, red when it cannot turn on.
fn tray_icon_image(tone: i32) -> tray_icon::Icon {
    tray_icon::Icon::from_rgba(tray_icon_rgba(tone), TRAY_PX, TRAY_PX).expect("tray icon")
}

const TRAY_PX: u32 = 32;

fn tray_icon_rgba(tone: i32) -> Vec<u8> {
    const S: u32 = TRAY_PX;
    let dot = match tone {
        1 => (0x4f, 0xbf, 0x8a),
        2 => (0xe0, 0xa8, 0x4a),
        3 => (0xef, 0x6b, 0x63),
        _ => (0x8b, 0x8f, 0x99),
    };
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0); // anti-aliased edge: d = signed distance outside the shape
    let mut rgba = Vec::with_capacity((S * S * 4) as usize);
    for y in 0..S {
        for x in 0..S {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            // the rounded square (radius 7, 1 px inset)
            let (qx, qy) = ((px - 16.0).abs() - 8.0, (py - 16.0).abs() - 8.0);
            let out = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - 7.0;
            let square = cover(out);
            // the power sign: a ring open at the top and the stroke through the gap
            let (dx, dy) = (px - 16.0, py - 17.5);
            let r = dx.hypot(dy);
            let top = dy < 0.0 && dx.abs() < -dy * 0.75;
            let ring = if top { 0.0 } else { cover((r - 8.0).abs() - 1.6) };
            let bar = cover((dx.abs() - 1.6).max((py - 13.0).abs() - 5.5));
            let glyph = ring.max(bar);
            // the state's dot, top right, with a dark ring around it
            let dd = (px - 25.0).hypot(py - 7.0);
            let (dot_a, ring_a) = (cover(dd - 5.5), cover(dd - 7.0));
            let mut c = [0x1e as f32, 0x1f as f32, 0x22 as f32];
            for (k, v) in [0xee, 0xee, 0xec].iter().enumerate() {
                c[k] = c[k] * (1.0 - glyph) + *v as f32 * glyph;
            }
            let mut a = square;
            for (k, v) in [dot.0, dot.1, dot.2].iter().enumerate() {
                c[k] = c[k] * (1.0 - dot_a) + *v as f32 * dot_a;
            }
            // the ring cuts the square around the dot (transparent), the dot itself is opaque
            a = (a * (1.0 - ring_a)).max(dot_a);
            rgba.extend_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a * 255.0) as u8]);
        }
    }
    rgba
}

/// The breakdown worker: waits for a request (the window asks only while it is visible), reads the process table
/// once and books the engine's whole tree to it, the rest grouped by private working set (the RAM bar's apps), and
/// reads every process's dedicated memory on the card from the performance counters, split the same way (the VRAM
/// bar's engine and apps; None: not readable). The window reads both on its next tick. Idle (blocked) otherwise.
/// Each request carries the window's scan generation (the count of settled engine starts and stops); the scan is
/// kept with the newest one asked for.
fn start_ram_worker(
    last: Arc<Mutex<Option<(u64, RamScan)>>>,
    tree_pids: Arc<Mutex<Vec<u32>>>,
    gpu_use: Arc<Mutex<Option<breakdowns::GpuUse>>>,
) -> mpsc::Sender<u64> {
    let (tx, rx) = mpsc::channel::<u64>();
    std::thread::Builder::new()
        .name("ram-scan".into())
        .spawn(move || {
            // the counter query is opened at the first scan and kept (one PDH query, read every SCAN_S at most)
            let mut gpu = agent_start_system::scan::PdhGpu::new();
            while let Ok(mut generation) = rx.recv() {
                // several requests queued: one scan answers them all, under the newest generation
                while let Ok(g) = rx.try_recv() {
                    generation = g;
                }
                let Some(table) = WinProcessTable.snapshot() else { continue };
                // the engine's whole tree is booked to it, measured once from this table (core::breakdowns)
                let procs: Vec<breakdowns::Proc> = table
                    .into_iter()
                    .map(|p| breakdowns::Proc {
                        pid: p.pid,
                        ppid: p.ppid,
                        create_time: p.create_time,
                        name: p.name,
                        wset: p.wset as f64,
                        private: p.wset_private as f64,
                    })
                    .collect();
                let seeds = tree_pids.lock().unwrap().clone();
                let scan = breakdowns::ram_scan(&seeds, &procs);
                *gpu_use.lock().unwrap() =
                    gpu.process_used_mb_busiest().map(|per| breakdowns::gpu_use(&seeds, &procs, &per));
                drop(procs);
                *last.lock().unwrap() = Some((generation, scan));
            }
        })
        .expect("ram-scan thread");
    tx
}

/// The close-apps list's Video column: "0.4 GB", or "–" under 0.1 GB (and when unknown).
fn sweep_gb(mb: Option<f64>) -> String {
    mb.filter(|v| *v >= 0.1 * 1024.0).map_or_else(|| "–".to_string(), |v| format!("{:.1} GB", v / 1024.0))
}

/// An exe's (product name, file description), as read.
type VersionStrings = (Option<String>, Option<String>);

/// The close-apps list's display names by exe path (core::app_names on the exe's version strings). Filled by a
/// short-lived worker the first time a list asks for an exe; until then (and when the read fails) the process
/// name, raised, stands in. Display text only.
#[derive(Default)]
struct AppNames {
    known: Arc<Mutex<std::collections::HashMap<String, VersionStrings>>>,
    asked: std::collections::HashSet<String>,
}

impl AppNames {
    /// Read the version strings of the exes not asked for yet, on a worker (the window never waits on a file).
    fn want<'a>(&mut self, exes: impl Iterator<Item = &'a str>) {
        let new: Vec<String> =
            exes.filter(|e| !e.is_empty() && self.asked.insert(e.to_string())).map(String::from).collect();
        if new.is_empty() {
            return;
        }
        let known = self.known.clone();
        let _ = std::thread::Builder::new().name("app-names".into()).spawn(move || {
            use agent_start_system::app_names::VersionNames;
            for exe in new {
                let n = agent_start_system::app_names::WinVersionNames.names(&exe);
                known.lock().unwrap().insert(exe, n);
            }
        });
    }

    fn name(&self, exe: &str, process: &str) -> String {
        let k = self.known.lock().unwrap();
        let (product, desc) = k.get(exe).cloned().unwrap_or_default();
        agent_start_core::app_names::display_name(process, product.as_deref(), desc.as_deref())
    }
}

/// The engine block's top-right corner from the status line's detail ("· Strata · up 2h 14m" -> "Strata · up 2h
/// 14m"; "· exit code 0x…" -> "Strata · exit code 0x…"): always the engine first.
fn engine_corner(name: &str, detail: &str) -> String {
    let rest = detail.trim().trim_start_matches('·').trim();
    if rest.is_empty() || rest == name {
        return name.to_string();
    }
    match rest.strip_prefix(name) {
        Some(after) if after.trim_start().starts_with('·') => rest.to_string(),
        _ => format!("{name} · {rest}"),
    }
}

/// How long the engine has served, for the status line: "up <1 min", "up 14 min", "up 2h 14m".
fn uptime(mins: u64) -> String {
    format!("up {}", agent_start_core::ui_text::duration_min(mins))
}

/// The Context section's figures (serving: the whole time, from before the first request on).
struct ContextFigures {
    number: String,
    /// 0 normal, 1 nearly full, 2 full
    tone: i32,
    /// the window split as the engine reports it (core::breakdowns::context_from_engine)
    view: breakdowns::ContextView,
    /// "last request" when the figure is not a request running now (between requests, after an idle unload)
    note: &'static str,
}

/// The context held (an estimate: the largest recent prompt + reply). Strata reports the prompt and the reply
/// apart, so it is shown as two segments; llama.cpp reports no context figure at all (no section). `keep`
/// remembers the last figure across polls (core::breakdowns::ContextKeep): "0 of 1M" before the first request,
/// the last request's figure between requests, after a failed poll and after Strata unloads the model when idle.
/// While Hermes' switch is on and its last answer is fresh, the bar shows Hermes' split by category instead.
fn context_figures(
    c: &EngineCtl,
    keep: &mut breakdowns::ContextKeep,
    hermes: &hermes_poll::HermesCtx,
) -> Option<ContextFigures> {
    if c.ui != Ui::Serving {
        keep.reset();
        return None;
    }
    // a failed poll says nothing new: the last figure stays
    let ok = c.metrics_fails == 0;
    let used = c.metrics.context_readout().filter(|_| ok).map(|(u, _)| u as f64);
    let window = c.metrics.context_window.filter(|_| ok).map(|w| w as f64);
    let split = c.metrics.context_split().filter(|_| ok).map(|(p, r)| (p as f64, r as f64));
    let running = ok && c.metrics.activity().is_some_and(|a| matches!(a.kind, "reading" | "generating"));
    let now = keep.update(used, window, split, running)?;
    // Hermes' split by category while the switch is on and its last answer is fresh; else the engine's own
    // figures (kept across polls), labelled as such (with why Hermes' split is missing)
    let shared = hermes.shared.lock().unwrap();
    let view = match shared.fresh(Instant::now()).filter(|_| hermes.on) {
        Some(h) => {
            let mut v = breakdowns::context_from_hermes(h);
            if shared.replying {
                v.source = "Hermes · as of last reply".into(); // the line is narrow
            }
            v
        }
        None => {
            let why = if hermes.on { shared.why.words() } else { "" };
            breakdowns::context_from_engine(now.used, now.window, now.split, why)
        }
    };
    // the figure and its tone follow the bar: Hermes' window when its split is shown
    let (used, window, note) = if view.from_hermes {
        let free = view.bar.slices.last().map_or(0.0, |s| s.value);
        ((view.bar.total - free).max(0.0), view.bar.total, "")
    } else {
        (now.used, now.window, if now.last { "last request" } else { "" })
    };
    let tone = match context_level(Some(used / window.max(1.0))) {
        ContextLevel::Amber => 1,
        ContextLevel::Red => 2,
        ContextLevel::Normal => 0,
    };
    let tok = agent_start_core::ui_text::tokens;
    let number = agent_start_core::ui_text::of(&tok(used), &tok(window));
    Some(ContextFigures { number, tone, view, note })
}

/// The message line above Memory, given the "closed last time" card's text (None: no card). The card says which
/// apps were closed and offers them back, so what the start's sweep closed and freed ("Closed Brave · freed 3.1 GB")
/// and the turn-off's "Freed 9.2 GB" are not said again as a loose line. An error always stays.
fn loose_line(message: String, card: Option<&str>, is_error: bool) -> String {
    match card {
        Some(card)
            if !is_error && (message.starts_with("Freed ") || message.starts_with("Closed ") || message == card) =>
        {
            String::new()
        }
        _ => message,
    }
}

/// The message under the engine block as one notice: its first line, and the rest (the fix) muted under it.
pub(crate) fn show_message(ui: &AppWindow, message: &str) {
    let n = agent_start_core::ui_text::notice(message);
    ui.set_message(n.head.into());
    ui.set_message_body(n.body.into());
}

/// The warning line as one notice, the same way.
pub(crate) fn show_warning(ui: &AppWindow, warning: &str) {
    let n = agent_start_core::ui_text::notice(warning);
    ui.set_warning(n.head.into());
    ui.set_warning_body(n.body.into());
}

/// The model's name for the engine block: the configured model's label (its first part, before " · ").
fn model_title(label: &str) -> String {
    label.split(" · ").next().unwrap_or(label).trim().to_string()
}

/// The seconds to the first token as bars (a longer wait is a taller bar) and the last one as text.
fn first_token_bars(series: &[f64]) -> (Vec<f32>, String) {
    let tail = &series[series.len().saturating_sub(BARS)..];
    let top = tail.iter().copied().fold(0.01, f64::max);
    let mut bars = vec![0.0f32; BARS - tail.len()];
    bars.extend(tail.iter().map(|v| (v / top).clamp(0.0, 1.0) as f32));
    (bars, tail.last().map_or_else(|| "–".to_string(), |s| agent_start_core::metrics_store::fmt_wait(*s)))
}

/// BARS bars (0..1 of the largest, newest last, empty bars first) and the value text.
fn speed_bars(series: &[f64], live: Option<f64>) -> (Vec<f32>, String) {
    let tail = &series[series.len().saturating_sub(BARS)..];
    let top = tail.iter().copied().fold(0.0, f64::max).max(live.unwrap_or(0.0)).max(1.0);
    let mut bars = vec![0.0f32; BARS - tail.len()];
    bars.extend(tail.iter().map(|v| (v / top).clamp(0.0, 1.0) as f32));
    let value = live.or(tail.last().copied()).map_or_else(|| "–".to_string(), |v| format!("{v:.0} tok/s"));
    (bars, value)
}

#[cfg(debug_assertions)]
fn review_cycle(ctl: Rc<RefCell<EngineCtl>>) -> Option<Timer> {
    let home = std::env::var_os("AGENT_START_HOME").filter(|h| !h.is_empty())?;
    if std::env::var("AGENT_START_REVIEW_CYCLE").ok().as_deref() != Some("1") {
        return None;
    }
    let out = std::path::PathBuf::from(home).join("review_cycle.txt");
    let t0 = Instant::now();
    let mut step = 0;
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let mut c = ctl.borrow_mut();
        let secs = t0.elapsed().as_secs_f64();
        let line = format!("{secs:.1}s {:?} {:?} {:?} {:.0} MB\n", c.ui, c.model, c.note, c.engine_mb);
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(&out).and_then(|mut f| {
            use std::io::Write;
            f.write_all(line.as_bytes())
        });
        let sweep_review = std::env::var("AGENT_START_REVIEW_SWEEP").ok().as_deref() == Some("1");
        if sweep_review && c.sweep.is_some() {
            // the list is open (a read-only scan): log it, leave it on screen a moment, then Cancel - nothing closes
            if step < 10 {
                let rows = c.sweep.as_ref().unwrap().rows.iter();
                let rows: Vec<String> = rows.map(|r| format!("{}{}", if r.4 { "[x] " } else { "[ ] " }, r.2)).collect();
                let _ = std::fs::OpenOptions::new().append(true).open(&out).and_then(|mut f| {
                    use std::io::Write;
                    f.write_all(format!("sweep list: {}\n", rows.join(", ")).as_bytes())
                });
                step = 10;
            } else if step < 18 {
                step += 1;
            } else {
                c.sweep_cancel();
                let _ = slint::quit_event_loop();
            }
            return;
        }
        match (step, c.ui) {
            (0, Ui::Idle) if t0.elapsed() > Duration::from_secs(2) => {
                c.toggle();
                step = 1;
            }
            (1, Ui::Serving) if c.engine_mb > 0.0 => {
                c.toggle();
                step = 2;
            }
            (2, Ui::Idle) => {
                step = 3;
                let _ = slint::quit_event_loop();
            }
            _ => {}
        }
    });
    Some(timer)
}

/// The Models view's controller (made on first open) and its timer, which applies the workers' results.
type ModelsSlot = Rc<RefCell<Option<(Rc<RefCell<models_ctl::ModelsCtl>>, Timer)>>>;

fn file_rows(rows: Vec<(String, String, String, bool, bool)>) -> ModelRc<FileRow> {
    let v: Vec<FileRow> = rows
        .into_iter()
        .map(|(name, size, note, selectable, chosen)| FileRow {
            name: name.into(),
            size: size.into(),
            // a note is a small badge beside the name ("not supported"), without the old " · " joiner
            note: note.trim_start_matches("· ").into(),
            selectable,
            chosen,
            ..FileRow::default()
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

/// One useful fact about a .gguf from its name: its precision ("4-bit (Q4_K_M)"), or that it is a pictures add-on.
fn gguf_fact(name: &str) -> Option<String> {
    let up = name.to_ascii_uppercase();
    if up.contains("MMPROJ") {
        return Some("pictures add-on".into());
    }
    agent_start_core::model_sort::quant(name).map(|(bits, word)| format!("{bits}-bit ({word})"))
}

/// A model may be switched to now (as the tray's submenu: not while the engine starts or stops, apps are being
/// chosen or an update installs).
fn switch_enabled(c: &EngineCtl) -> bool {
    matches!(c.ui, Ui::Idle | Ui::Serving) && c.sweep.is_none() && !c.update_installing.get()
}

/// A pick on the Models page: the row's model, with its engine when another one is in use. While that other engine
/// serves it is asked first (`sure`: answered); the switch itself is engine_ctl's own (a safe stop, then the change).
/// On the model in use it is a restart with the changed settings: asked first too, then followed on its row.
fn models_use(c: &Rc<RefCell<models_ctl::ModelsCtl>>, ctl: &Rc<RefCell<EngineCtl>>,
              restart: &RefCell<restart::Restart>, id: &str, sure: bool) {
    // an open question is answered first (a confirmed one is closed by now)
    if !switch_enabled(&ctl.borrow()) || c.borrow().asking() || restart.borrow().active() {
        return;
    }
    let engine = c.borrow().engine();
    let cfg = agent_start_system::engine_sys::data_dir().join("config.json");
    let cfg = match agent_start_core::config_store::load_config(&cfg) {
        Ok(cfg) => cfg,
        Err(e) => return c.borrow_mut().refuse(format!("Settings unreadable: {e:?}")),
    };
    // the list as it is now: a row that is gone, or in use already, is ignored
    let (ctx, words, vision) = (c.borrow().ctx_picks().get(id).copied(),
                                c.borrow().word_picks().get(id).copied(),
                                c.borrow().vision_picks().get(id).copied());
    // a value still typed wrong in its open Tuning is put right first: the one before it is not used in its place
    let wrong = c.borrow().tuning_error(id).map(str::to_string);
    if let Some(e) = wrong {
        return c.borrow_mut().refuse(e);
    }
    let Some((write, label)) = picker_ctl::shelf_write(&cfg, engine, id, ctx, words, vision) else { return };
    let res = if agent_start_core::engines::backend_of(&cfg.to_serde()) == engine {
        let restarts = ctl.borrow().ui == Ui::Serving && c.borrow().is_current(id);
        // while a reply runs the engine's own question comes instead: not two in a row
        if restarts && !sure && restart.borrow().ask && !ctl.borrow().busy_now() {
            return c.borrow_mut().ask_restart(id, restart::question(&ctl.borrow().name));
        }
        let old = ctl.borrow().ready_at;
        let res = ctl.borrow_mut().apply_config(write, label.clone());
        if restarts && res.is_ok() {
            restart.borrow_mut().begin(&label, old);
        }
        res
    } else {
        let name = picker_ctl::ENGINES.iter().find(|(e, _)| *e == engine).map_or(engine, |(_, n)| *n);
        if ctl.borrow().ui == Ui::Serving && !sure {
            let q = format!("{} is running. Turn it off and switch to {label}? Its apps come back; {name} is not \
                             started.", ctl.borrow().name);
            return c.borrow_mut().ask_switch(id, q);
        }
        let res = ctl.borrow_mut().switch_engine_model(write, name, &label);
        if res.is_ok() {
            restart.borrow_mut().forget();
        }
        res
    };
    // a picked context goes once the list says it is in place: the switch may still be asked about, and kept off
    if let Err(e) = res {
        c.borrow_mut().refuse(e);
    }
}

/// The list's rows changed in place: a row keeps its element, and with it the pointer's hover and the open strip.
fn set_rows_in_place(old: ModelRc<FileRow>, rows: Vec<FileRow>) -> Option<ModelRc<FileRow>> {
    let Some(m) = old.as_any().downcast_ref::<VecModel<FileRow>>() else {
        return Some(ModelRc::new(VecModel::from(rows)));
    };
    while m.row_count() > rows.len() {
        m.remove(m.row_count() - 1);
    }
    for (i, r) in rows.into_iter().enumerate() {
        match m.row_data(i) {
            Some(was) if was == r => {}
            Some(_) => m.set_row_data(i, r),
            None => m.push(r),
        }
    }
    None
}

/// A result as its row draws it; `name`: the model it is about, for a screen reader.
fn fit_view(s: &Shown, name: &str) -> FitView {
    let lines: Vec<FitFact> =
        s.details.iter().map(|(l, v)| FitFact { label: l.into(), value: v.into() }).collect();
    FitView {
        verdict: s.verdict.as_str().into(),
        tone: s.tone,
        left: s.left.as_str().into(),
        right: s.right.as_str().into(),
        note: s.note.as_str().into(),
        main: s.bar.main as f32,
        second: s.bar.second as f32,
        warn: s.bar.warn as f32,
        danger: s.bar.danger as f32,
        spare: s.bar.spare as f32,
        lines: ModelRc::new(VecModel::from(lines)),
        said: models_page::said(s, name).into(),
    }
}

/// How a restart goes, in the same place: its headline, how far the load is, why it failed.
fn restart_view(l: &restart::Line) -> FitView {
    let frac = l.frac.clamp(0.0, 1.0);
    let on = l.frac >= 0.0;
    FitView {
        verdict: l.text.as_str().into(),
        tone: if l.tone == 0 { 4 } else { l.tone },
        note: l.note.as_str().into(),
        right: if on { format!("{:.0}%", frac * 100.0) } else { String::new() }.into(),
        main: if on { frac } else { 0.0 },
        spare: if on { 1.0 - frac } else { 0.0 },
        said: format!("{}{}{}", l.text, if l.note.is_empty() { "" } else { ". " }, l.note).into(),
        ..FitView::default()
    }
}

/// What the ticked apps add up to, on the row that restarts.
fn set_apps_total(ui: &AppWindow, sw: &engine_ctl::SweepChoice) {
    let w = ui.global::<ModelsData>();
    let a = restart::apps(sw);
    w.set_apps_total(a.total.into());
    w.set_apps_figure(a.figure.into());
    w.set_apps_tone(a.tone);
    w.set_apps_go(a.go.into());
    w.set_apps_go_on(a.can_go);
}

/// Set only when it says something else: its lines are a new list each time, and the row would be drawn again.
fn new_view(old: &FitView, new: &FitView) -> bool {
    let mut same = new.clone();
    same.lines = old.lines.clone();
    same != *old || !old.lines.iter().eq(new.lines.iter())
}

fn draw_models(ui: &AppWindow, c: &models_ctl::ModelsCtl, ctl: &EngineCtl, restart: &RefCell<restart::Restart>,
               run: &RefCell<run_fit::RunFit>) {
    let w = ui.global::<ModelsData>();
    let (restarting, under_way) = { let r = restart.borrow(); (r.active(), r.under_way()) };
    let engine = c.engine();
    if w.get_engines().row_count() != picker_ctl::ENGINES.len() {
        let engines: Vec<SharedString> = picker_ctl::ENGINES.iter().map(|(_, n)| SharedString::from(*n)).collect();
        w.set_engines(ModelRc::new(VecModel::from(engines)));
    }
    w.set_tab(c.tab() as i32);
    w.set_downloads(engine == "llama_cpp");
    let serving = ctl.ui == Ui::Serving;
    w.set_serving(serving);
    let cfg = agent_start_core::pyjson::from_serde(ctl.cfg());
    c.want_shelf(&cfg);
    let read = c.shelf();
    let (shelf, ready) = read.map_or((&[][..], true), |(s, ready)| (s.as_slice(), *ready));
    c.want_sizes(shelf);
    let v = c.view();
    let today = agent_start_system::usage_file::today();
    let speeds: Vec<(String, f64)> = ctl.usage.as_ref().map_or_else(Vec::new, |u| {
        u.hist.totals(None, &today).models.into_iter().filter_map(|(m, r)| Some((m, r.decode_tps()?))).collect()
    });
    let active = agent_start_core::engines::backend_of(ctl.cfg()) == engine;
    let run = run.borrow();
    let run = run.shown().filter(|_| serving && active);
    let on_ssd = models_page::on_ssd(run);
    let rows = models_page::rows(&models_page::PageIn {
        engine,
        active,
        serving,
        enabled: switch_enabled(ctl),
        shelf,
        files: c.files().map_or(&[], |f| f.rows()),
        // not before the list says which model is set to start
        can_delete: read.is_some() && c.can_ask_delete() && !ctl.switch_waiting(),
        sizes: c.sizes(),
        favs: c.favourites(),
        sort: c.sort(),
        ctx_picks: c.ctx_picks(),
        vision_picks: c.vision_picks(),
        word_picks: c.word_picks(),
        speeds: &speeds,
        fit: (!v.fit_short.is_empty()).then(|| (v.fit_row.as_str(), v.fit_short.clone())),
        on_ssd: &on_ssd,
        restarting: under_way,
    });
    if w.get_sorts().row_count() != SortBy::ALL.len() {
        let names: Vec<SharedString> = SortBy::ALL.iter().map(|s| s.label().into()).collect();
        w.set_sorts(ModelRc::new(VecModel::from(names)));
        let notes: Vec<SharedString> = SortBy::ALL.iter().map(|s| s.note().into()).collect();
        w.set_sort_notes(ModelRc::new(VecModel::from(notes)));
    }
    w.set_sort(SortBy::ALL.iter().position(|s| *s == c.sort()).unwrap_or(0) as i32);
    let n = rows.len();
    let plural = if n == 1 { "" } else { "s" };
    if let Some(f) = c.files() {
        let folder = std::path::Path::new(&v.folder)
            .file_name()
            .map_or_else(|| v.folder.clone(), |f| f.to_string_lossy().into_owned());
        let total: u64 = f.rows().iter().map(|r| r.file.size).sum();
        let free = if v.free.is_empty() { String::new() } else { format!(" · {}", v.free) };
        w.set_title(if folder.is_empty() { "No folder yet".into() } else { folder.into() });
        w.set_facts(format!("{n} model{plural} · {}{free}", gb(Some(total as f64 / (1024.0 * 1024.0)), 1)).into());
        w.set_hint(if !ready && engine == "basalt" {
            "Basalt is not set up yet · choose basalt.exe in Settings › Engine".into()
        } else {
            v.hint.clone().into()
        });
    } else {
        w.set_title("Launchers".into());
        w.set_facts(format!("{n} model{plural}").into());
        w.set_hint(if read.is_none() { "Reading the launchers…" } else {
            "No launchers found · choose one in Settings › Engine"
        }.into());
    }
    let rows: Vec<FileRow> = rows
        .into_iter()
        .map(|r| FileRow {
            id: r.id.into(),
            name: r.name.into(),
            size: r.second.into(),
            size_open: r.second_open.into(),
            warn: r.warn.into(),
            about: r.about.into(),
            startable: r.startable,
            usable: r.usable,
            current: r.current,
            in_use: r.in_use,
            checked: r.current && !under_way && !r.missing && (restarting || r.apply.is_empty()),
            restarting: r.current && under_way,
            missing: r.missing,
            deletable: r.deletable,
            removes: r.removes,
            kept: r.kept.into(),
            kept_short: r.kept_short.into(),
            group: r.group.into(),
            group_note: r.group_note.into(),
            ctx: r.ctx.into(),
            vision: r.vision,
            vision_on: r.vision_on,
            projector: r.projector.into(),
            apply: if restarting { SharedString::default() } else { r.apply.into() },
            tunable: r.tunable,
            fav: r.fav,
            ..FileRow::default()
        })
        .collect();
    if let Some(new) = set_rows_in_place(w.get_rows(), rows) {
        w.set_rows(new);
    }
    {
        let r = restart.borrow();
        // a finished restart ("Restarted" or "Didn't restart") is old news once something else is changed
        let changed = w.get_rows().iter().any(|r| r.current && !r.apply.is_empty());
        let line = r.line().filter(|_| !(!r.active() && changed));
        w.set_restart(line.map(restart_view).unwrap_or_default());
        w.set_restart_asks(line.is_some_and(restart::Line::asks));
        let [later, now, not] = line.map_or([""; 3], |l| l.answers);
        w.set_restart_later(later.into());
        w.set_restart_now(now.into());
        w.set_restart_not(not.into());
        w.set_restart_chooses(line.is_some_and(|l| l.choosing));
    }
    w.set_fit_row(v.fit_row.clone().into());
    w.set_fit_state(v.fit_state);
    let name_of = |of: &dyn Fn(&FileRow) -> bool| {
        w.get_rows().iter().find(|r| of(r)).map_or_else(String::new, |r| r.name.to_string())
    };
    let fit = fit_view(&v.fit, &name_of(&|r| r.id == v.fit_row));
    if new_view(&w.get_fit(), &fit) {
        w.set_fit(fit);
    }
    let run = run.map(|s| fit_view(s, &name_of(&|r| r.current))).unwrap_or_default();
    if new_view(&w.get_run(), &run) {
        w.set_run(run);
    }
    w.set_fit_off(if ctl.ui == Ui::Idle { "" } else { "Check fit needs the engine off" }.into());
    w.set_can_mute(c.asking_restart());
    w.set_keep_label(if c.asking_restart() { "Not now" } else { "Keep" }.into());
    let (ctxs, at) = c.context_menu();
    let ctxs: Vec<SharedString> = ctxs.into_iter().map(|n| models_page::ctx_word(engine, n).into()).collect();
    if !w.get_ctxs().iter().eq(ctxs.iter().cloned()) {
        w.set_ctxs(ModelRc::new(VecModel::from(ctxs)));
    }
    w.set_ctx_at(at as i32);
    let lines: Vec<TuneLine> = c.tuning_lines().into_iter().zip(c.tuning_defaults()).zip(c.tuning_ranges())
        .map(|(((label, value, wrong), default), range)| TuneLine {
            label: label.into(), value: value.into(), fallback: default.into(),
            wrong: if wrong.is_empty() { String::new() } else { range }.into(),
        })
        .collect();
    // another row's lines are new ones; the open row's keep their fields, and with them the typing
    if w.get_tuning() != c.tuning_row() || w.get_tune_lines().row_count() != lines.len() {
        w.set_tune_lines(ModelRc::new(VecModel::from(lines)));
    } else {
        for (i, l) in lines.into_iter().enumerate() {
            if w.get_tune_lines().row_data(i).as_ref() != Some(&l) {
                w.get_tune_lines().set_row_data(i, l);
            }
        }
    }
    w.set_tuning(c.tuning_row().into());
    w.set_tune_set(c.tuning_set());
    w.set_tune_leaves_file(c.tuning_leaves_file());
    let name = w.get_rows().iter().find(|r| r.id == v.asking).map(|r| r.name);
    w.set_asking_name(name.unwrap_or_else(|| "this model".into()));
    w.set_asking(v.asking.into());
    w.set_remove_line(if v.removes { models_page::remove_line(&v.question) } else { String::new() }.into());
    let deletes = v.deletes && !v.removes;
    w.set_question(if deletes { models_page::delete_body(&v.question) } else { v.question }.into());
    w.set_confirm_label(v.confirm.into());
    w.set_confirm_deletes(v.deletes);
    w.set_message(v.message.into());
    w.set_message_tone(v.tone);
    w.set_folder(agent_start_core::ui_text::mid_path(&v.folder, 40).into());
    w.set_free(v.free.into());
    w.set_hf_rows(file_rows(v.hf_rows));
    w.set_can_download(v.can_download);
    w.set_download_label(v.download_label.into());
    w.set_can_discard(v.can_discard);
    w.set_downloading(v.downloading);
    w.set_dl_status(v.dl_status.into());
    w.set_dl_frac(v.dl_frac);
    w.set_dl_tone(v.dl_tone);
}

/// Where a restart of the model in use is now. Left for the next second when the engine's state is in use.
fn follow_restart(restart: &RefCell<restart::Restart>, ctl: &RefCell<EngineCtl>) {
    if let Ok(mut ctl) = ctl.try_borrow_mut() {
        restart.borrow_mut().follow(&mut ctl);
    }
}

/// Leaving the Models view closes it, as closing its window did: false while a delete runs (the view stays until
/// that delete answered; the timer then moves on to `pending`).
fn leave_models(slot: &ModelsSlot) -> bool {
    match slot.borrow().as_ref() {
        Some((c, _)) => {
            let mut c = c.borrow_mut();
            c.closed() || c.close()
        }
        None => true,
    }
}

/// Models: fills the Models view (the controller is made on first open). A view that was left is opened again
/// with a fresh flow (its flow ignores every later answer); a running download stays cancellable.
fn open_models(ui: &AppWindow, slot: &ModelsSlot, ctl: &Rc<RefCell<EngineCtl>>, pending: &Rc<Cell<i32>>,
               restart: &Rc<RefCell<restart::Restart>>, run: &Rc<RefCell<run_fit::RunFit>>) {
    let cfg = ctl.borrow().cfg().clone();
    // each engine's folder as it is set with that engine in use
    let py = agent_start_core::pyjson::from_serde(&cfg);
    let folder = settings_ctl::models_folder(&picker_ctl::cfg_for(&py, "llama_cpp").to_serde());
    let packs = settings_ctl::basalt_folder(&picker_ctl::cfg_for(&py, "basalt").to_serde());
    // the page opens on the engine in use
    let backend = agent_start_core::engines::backend_of(&cfg);
    let tab = picker_ctl::ENGINES.iter().position(|(id, _)| *id == backend).unwrap_or(0);
    let existing = slot.borrow().as_ref().map(|(c, _)| c.clone());
    if let Some(c) = existing {
        if c.borrow().closed() {
            c.borrow_mut().reopen(&folder, &packs); // a running download stays cancellable
        }
        let unseen = c.borrow_mut().take_unseen();
        let strata = picker_ctl::ENGINES.iter().position(|(id, _)| *id == "strata");
        let tab = strata.filter(|_| unseen).unwrap_or(tab);
        c.borrow_mut().set_tab(tab);
        let w = ui.global::<ModelsData>();
        w.set_page(0);
        if w.get_tab() != tab as i32 {
            w.set_open_row("".into()); // another engine's list
        }
        follow_restart(restart, ctl);
        draw_models(ui, &c.borrow(), &ctl.borrow(), restart, run);
        return;
    }
    let w = ui.global::<ModelsData>();
    let home = agent_start_system::engine_sys::data_dir();
    let c = Rc::new(RefCell::new(models_ctl::ModelsCtl::new(&folder, &packs, &home)));
    c.borrow_mut().set_tab(tab);
    let ua = format!("AgentStart/{}", env!("AGENT_START_VERSION"));
    let redraw = {
        let (ww, cc, ctl, restart) = (ui.as_weak(), c.clone(), ctl.clone(), restart.clone());
        let run = run.clone();
        move || {
            if let Some(ui) = ww.upgrade() {
                follow_restart(&restart, &ctl);
                draw_models(&ui, &cc.borrow(), &ctl.borrow(), &restart, &run);
            }
        }
    };
    macro_rules! on {
        ($set:ident, |$c:ident $(, $a:ident: $t:ty)*| $body:expr) => {{
            let (cc, rd) = (c.clone(), redraw.clone());
            w.$set(move |$($a: $t),*| {
                {
                    let mut $c = cc.borrow_mut();
                    $body;
                }
                rd();
            });
        }};
    }
    {
        // Use: a model of the engine in use as the tray's "Switch model"; another engine's brings its engine
        let (cc, rd, ctl, restart, ww) = (c.clone(), redraw.clone(), ctl.clone(), restart.clone(), ui.as_weak());
        w.on_use(move |id| {
            if let Some(ui) = ww.upgrade().filter(|_| !cc.borrow().asking()) {
                ui.global::<ModelsData>().set_mute(false);
            }
            models_use(&cc, &ctl, &restart, &id, false);
            rd();
        });
    }
    {
        // a running reply's question, answered on the row: as on the Overview
        let (rd, ctl, restart) = (redraw.clone(), ctl.clone(), restart.clone());
        w.on_restart_answer(move |i| {
            let (asked, waits) = {
                let (r, c) = (restart.borrow(), ctl.borrow());
                (r.asked(&c), r.waits(&c))
            };
            match i {
                0 if asked => ctl.borrow_mut().busy_decide(engine_ctl::Busy::WhenDone),
                1 if asked => ctl.borrow_mut().busy_decide(engine_ctl::Busy::Now),
                2 if asked => ctl.borrow_mut().busy_decide(engine_ctl::Busy::Keep),
                1 if waits => ctl.borrow_mut().toggle(), // the Overview's "Restart now"
                2 if waits => ctl.borrow_mut().cancel_pending_stop(),
                _ => {}
            }
            rd();
        });
    }
    {
        let ww = ui.as_weak();
        // the apps to close before a restart: the Overview's own list and answers
        w.on_apps_toggle(move |i| {
            if let Some(ui) = ww.upgrade() {
                ui.invoke_sweep_toggle(i);
            }
        });
        let (ww, rd) = (ui.as_weak(), redraw.clone());
        w.on_apps_answer(move |i| {
            let Some(ui) = ww.upgrade() else { return };
            match i {
                0 => ui.invoke_sweep_go(),
                1 => ui.invoke_sweep_skip(),
                _ => ui.invoke_sweep_cancel(),
            }
            rd();
        });
    }
    {
        let (cc, rd, ctl, restart, ww) = (c.clone(), redraw.clone(), ctl.clone(), restart.clone(), ui.as_weak());
        w.on_confirm(move || {
            let mute = ww.upgrade().is_some_and(|ui| ui.global::<ModelsData>().get_mute());
            if mute && cc.borrow().asking_restart() {
                restart.borrow_mut().set_ask(false);
            }
            let switching = ctl.borrow().switch_waiting();
            let switch = cc.borrow_mut().confirm(switching); // a delete starts here
            if let Some(id) = switch {
                models_use(&cc, &ctl, &restart, &id, true);
            }
            rd();
        });
    }
    on!(on_pick_tab, |m, i: i32| m.set_tab(i.max(0) as usize));
    on!(on_delete, |m, id: SharedString| m.ask_delete(&id));
    on!(on_pick_sort, |m, i: i32| m.set_sort(SortBy::ALL.get(i as usize).copied().unwrap_or_default()));
    on!(on_open_context, |m, id: SharedString| m.open_context(&id));
    on!(on_pick_context, |m, i: i32| m.pick_context(i.max(0) as usize));
    on!(on_pick_vision, |m, id: SharedString, on: bool| m.pick_vision(&id, on));
    on!(on_toggle_tuning, |m, id: SharedString| m.toggle_tuning(&id));
    on!(on_tune_type, |m, i: i32, text: SharedString| m.type_tuning(i.max(0) as usize, &text));
    on!(on_tune_step, |m, i: i32, up: bool| m.step_tuning(i.max(0) as usize, up));
    on!(on_tune_reset, |m| m.reset_tuning());
    on!(on_tune_defaults, |m| m.default_tuning());
    on!(on_open_folder, |m, id: SharedString| m.open_folder(&id));
    on!(on_star, |m, id: SharedString| m.toggle_favourite(&id));
    on!(on_keep, |m| m.keep());
    on!(on_refresh, |m| m.refresh());
    on!(on_hf_choose, |m, i: i32| m.hf_choose(i.max(0) as usize));
    on!(on_cancel_download, |m| m.cancel_download());
    on!(on_discard_partial, |m| m.discard_partial());
    on!(on_cancel_fit, |m| m.cancel_fit());
    {
        // Check fit: the row's settings as they would start, checked on a worker; never while an engine is on
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_check_fit(move |id| {
            let path = agent_start_system::engine_sys::data_dir().join("config.json");
            match agent_start_core::config_store::load_config(&path) {
                Ok(cfg) => {
                    let (on, vram) = { let c = ctl.borrow(); (c.ui != Ui::Idle, c.vram_now.clone()) };
                    cc.borrow_mut().check_fit(&cfg, &id, on, vram);
                }
                Err(e) => cc.borrow_mut().refuse(format!("Settings unreadable: {e:?}")),
            }
            rd();
        });
    }
    {
        let (cc, rd, ww, ua) = (c.clone(), redraw.clone(), ui.as_weak(), ua.clone());
        w.on_list_files(move || {
            let repo = ww.upgrade().map(|ui| ui.global::<ModelsData>().get_repo().to_string()).unwrap_or_default();
            cc.borrow_mut().list_files(&repo, &ua);
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_download(move || {
            cc.borrow_mut().download(&ua);
            rd();
        });
    }
    let timer = Timer::default();
    {
        let (cc, rd, ww, pending, ctl) = (c.clone(), redraw.clone(), ui.as_weak(), pending.clone(), ctl.clone());
        let run = run.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let on = ctl.borrow().ui != Ui::Idle;
            let mut changed = cc.borrow_mut().tick(on);
            // where the running model is, from its start log, while its engine's list is in view
            let shown = ww.upgrade().is_some_and(|ui| ui.window().is_visible()) && !cc.borrow().closed();
            if shown {
                let ctl = ctl.borrow();
                let pids = ctl.tree_pids.lock().map(|p| p.clone()).unwrap_or_default();
                let engine = agent_start_core::engines::backend_of(ctl.cfg());
                // Basalt ties its start log to its processes' start time: wait for the status worker's first pids
                let serves = (ctl.ui == Ui::Serving && (engine != "basalt" || !pids.is_empty()))
                    .then_some(ctl.ready_at);
                changed |= run.borrow_mut().follow(serves, || run_fit::Ask {
                    engine: engine.to_string(),
                    cfg: ctl.cfg().clone(),
                    pids,
                });
            }
            if changed {
                rd();
            }
            // the user left the view while a delete ran: it goes once that delete answered
            if cc.borrow_mut().close_pending_done()
                && let Some(ui) = ww.upgrade()
            {
                ui.invoke_navigate(pending.get());
            }
        });
    }
    redraw();
    *slot.borrow_mut() = Some((c, timer));
}

/// The model switcher's controller (made on first open) and its timer.
type PickerSlot = Rc<RefCell<Option<(Rc<RefCell<picker_ctl::PickerCtl>>, Timer)>>>;

fn draw_picker(ui: &AppWindow, c: &picker_ctl::PickerCtl, ctl: &EngineCtl) {
    let w = ui.global::<PickerData>();
    let v = c.view();
    let engines: Vec<SharedString> = picker_ctl::ENGINES.iter().map(|(_, n)| SharedString::from(*n)).collect();
    w.set_engines(ModelRc::new(VecModel::from(engines)));
    w.set_engine_index(c.engine_ask.map_or(v.engine_index, |i| i as i32));
    // another engine while this one serves: asked first, then the safe stop (main.set_backend)
    w.set_engine_enabled(ctl.is_idle() || ctl.ui == Ui::Serving);
    w.set_source(v.source.into());
    // the name on one line, its details (size, launcher, where it was found) quieter under it, and the fit badge
    // (its figures read on a short-lived worker; the picker's timer redraws when they arrive)
    let sources = c.row_sources();
    ctl.fits.refresh(sources.iter().flatten().cloned().collect(), || {});
    let rows: Vec<PickRow> = v
        .rows
        .into_iter()
        .enumerate()
        .map(|(i, (label, current))| {
            let (name, detail) = label.split_once(" · ").unwrap_or((label.as_str(), ""));
            let detail = detail.trim().trim_end_matches('✓').trim_end();
            let fit = sources.get(i).and_then(Option::as_ref).and_then(|s| ctl.fit_for(s));
            // the current model's second line starts with its state, as on the Models page
            let state = if ctl.ui == Ui::Serving { "In use" } else { "Selected" };
            PickRow {
                label: name.trim().trim_end_matches('✓').trim_end().into(),
                detail: if current { format!("{state} · {detail}") } else { detail.to_string() }.into(),
                hint: v.hints.get(i).cloned().unwrap_or_default().into(),
                current,
                // the rows name problems only ("needs ~3 GB more", "will read from SSD"): a fine or unknown fit
                // says nothing here (the engine block's status line still does)
                fit: fit.as_ref().filter(|f| f.tone() == 1).map(|f| f.label()).unwrap_or_default().into(),
                fit_tone: fit.as_ref().map_or(2, |f| f.tone()),
            }
        })
        .collect();
    w.set_rows(ModelRc::new(VecModel::from(rows)));
    w.set_chosen(v.chosen);
    let ctx: Vec<SharedString> = v.ctx_labels.into_iter().map(SharedString::from).collect();
    w.set_ctx_labels(ModelRc::new(VecModel::from(ctx)));
    w.set_ctx_index(v.ctx_index);
    w.set_vision_possible(v.vision_possible);
    w.set_vision_on(v.vision_on);
    w.set_vision_label(v.vision_label.into());
    let mut msg = v.message; // the button says what a switch does while it serves ("Switch and restart")
    // starting means launched: a pick while the start is still prepared (nothing launched) switches at once
    let starting = matches!(ctl.ui, Ui::Starting(_));
    let ask = c.engine_ask.and_then(|i| picker_ctl::ENGINES.get(i)).filter(|_| ctl.ui == Ui::Serving);
    if let Some((_, new)) = ask {
        msg = format!("{} is running. Turn it off and switch to {new}? Its apps come back; {new} is not started.",
                      ctl.name);
    }
    w.set_message(msg.into());
    w.set_can_apply(v.can_apply || ask.is_some());
    // starting: one block at the top says so and why, and the button queues the pick ("Switch when ready");
    // stopping: the block, and the button waits
    w.set_busy(picker_busy(ctl).into());
    w.set_busy_starting(starting);
    w.set_current_same(v.current_same && ask.is_none());
    w.set_apply_label(
        if starting {
            "Switch when ready"
        } else if ctl.ui == Ui::Stopping {
            "Wait until it has stopped"
        } else if ask.is_some() {
            "Turn off and switch"
        } else if v.current_changed && ctl.ui == Ui::Serving {
            "Restart with these settings"
        } else if v.current_changed {
            "Use these settings"
        } else if ctl.ui == Ui::Serving {
            "Switch and restart"
        } else {
            "Use this model"
        }
        .into(),
    );
    w.set_can_search(v.can_search);
    w.set_searching(v.searching);
    let builds: Vec<SharedString> = v.builds.into_iter().map(SharedString::from).collect();
    w.set_builds(ModelRc::new(VecModel::from(builds)));
    w.set_build_index(v.build_index);
}

/// "Strata is starting Qwen3-30B · 0:12" / "Strata is stopping…" while the engine is busy (the picker's block at
/// the top); empty when it is off or serving.
fn picker_busy(ctl: &EngineCtl) -> String {
    let model = ctl.model.as_deref().map(|m| format!(" {}", short(&model_title(m), 28))).unwrap_or_default();
    match ctl.ui {
        Ui::Starting(t0) => {
            let s = t0.elapsed().as_secs();
            format!("{} is starting{model} · {}:{:02}", ctl.name, s / 60, s % 60)
        }
        Ui::Stopping => format!("{} is stopping…", ctl.name),
        // preparing (the close-apps step): nothing runs yet, a pick replaces that start
        Ui::Idle | Ui::Serving | Ui::Preparing => String::new(),
    }
}

/// Use this model: the chosen row's change through engine_ctl (off: saved; serving: the safe stop first).
fn apply_pick(cc: &Rc<RefCell<picker_ctl::PickerCtl>>, ctl: &Rc<RefCell<EngineCtl>>,
              restart: &Rc<RefCell<restart::Restart>>, ww: &slint::Weak<AppWindow>, rd: &dyn Fn()) {
    let pick = cc.borrow().write();
    let Some((write, label)) = pick else { return };
    let res = ctl.borrow_mut().apply_config(write, label.clone());
    match res {
        Ok(()) => {
            restart.borrow_mut().switched_to(&label);
            if let Some(ui) = ww.upgrade() {
                ui.set_picker_open(false);
            }
        }
        Err(e) => {
            cc.borrow_mut().message = e;
            rd();
        }
    }
}

/// "Model…": the engine and the model it starts. The list is read again at every open (launchers are parsed, never
/// run); a choice is written to config.json by engine_ctl, which then reloads.
fn open_picker(ui: &AppWindow, slot: &PickerSlot, ctl: &Rc<RefCell<EngineCtl>>,
               restart: &Rc<RefCell<restart::Restart>>) {
    let cfg_path = agent_start_system::engine_sys::data_dir().join("config.json");
    let fresh = picker_ctl::PickerCtl::load(&cfg_path);
    if let Some((c, _)) = slot.borrow().as_ref() {
        *c.borrow_mut() = fresh; // the old one's search (if any) is told to stop
        draw_picker(ui, &c.borrow(), &ctl.borrow());
        ui.set_picker_open(true);
        return;
    }
    let w = ui.global::<PickerData>();
    let c = Rc::new(RefCell::new(fresh));
    let redraw = {
        let (ww, cc, ctl) = (ui.as_weak(), c.clone(), ctl.clone());
        move || {
            if let Some(ui) = ww.upgrade() {
                draw_picker(&ui, &cc.borrow(), &ctl.borrow());
            }
        }
    };
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_choose(move |i| {
            cc.borrow_mut().choose(i.max(0) as usize);
            rd();
        });
    }
    {
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_context_chosen(move |i| {
            let on = !ctl.borrow().is_idle();
            cc.borrow_mut().set_context(i.max(0) as usize, on);
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_vision_toggled(move |on| {
            cc.borrow_mut().set_vision(on);
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_search(move || {
            cc.borrow_mut().start_search();
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_build_chosen(move |i| {
            cc.borrow_mut().choose_build(i.max(0) as usize);
            rd();
        });
    }
    // the search's answer (a worker thread) is taken on the UI thread; the timer does nothing while none runs
    let timer = Timer::default();
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        let (ctl, ww, restart) = (ctl.clone(), ui.as_weak(), restart.clone());
        let mut fit_gen = ctl.borrow().fits.generation();
        let mut busy_was = picker_busy(&ctl.borrow());
        timer.start(TimerMode::Repeated, Duration::from_millis(150), move || {
            let changed = cc.borrow_mut().poll();
            let fits_now = ctl.borrow().fits.generation();
            // the busy strip follows the engine (its clock, then back to the chosen row's button)
            let busy_now = picker_busy(&ctl.borrow());
            if changed || fits_now != fit_gen || busy_now != busy_was {
                fit_gen = fits_now;
                busy_was = busy_now;
                rd();
            }
            // a found launcher passed its second check: used now, if the engine is still off
            if cc.borrow_mut().take_ready_apply() {
                if ctl.borrow().is_idle() {
                    apply_pick(&cc, &ctl, &restart, &ww, &rd);
                } else {
                    cc.borrow_mut().message = "Turn Strata off first: a launcher found on this PC is set up only \
                                               while it is off".into();
                    rd();
                }
            }
        });
    }
    {
        let (cc, rd, ctl, path, restart) =
            (c.clone(), redraw.clone(), ctl.clone(), cfg_path.clone(), restart.clone());
        w.on_pick_engine(move |i| {
            let Some((id, name)) = picker_ctl::ENGINES.get(i.max(0) as usize) else { return };
            if ctl.borrow().ui == Ui::Serving {
                // asked first: Apply turns the running engine off, then switches (the current one: no question)
                let differs = cc.borrow().engine_write(id).is_some();
                cc.borrow_mut().engine_ask = differs.then_some(i.max(0) as usize);
                rd();
                return;
            }
            cc.borrow_mut().engine_ask = None;
            let write = cc.borrow().engine_write(id);
            if let Some(write) = write {
                match ctl.borrow_mut().switch_engine(write, name) {
                    Ok(()) => {
                        restart.borrow_mut().forget();
                        *cc.borrow_mut() = picker_ctl::PickerCtl::load(&path);
                    }
                    Err(e) => cc.borrow_mut().message = e,
                }
            }
            rd();
        });
    }
    {
        // the busy block's "Cancel the start": the main button's Cancel (the start stops; nothing else changes)
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_cancel_start(move || {
            if matches!(ctl.borrow().ui, Ui::Starting(_) | Ui::Preparing) {
                ctl.borrow_mut().toggle();
            }
            rd();
        });
    }
    {
        let (cc, rd, ctl, ww, restart) = (c.clone(), redraw.clone(), ctl.clone(), ui.as_weak(), restart.clone());
        w.on_apply(move || {
            let ask = cc.borrow().engine_ask.and_then(|i| picker_ctl::ENGINES.get(i));
            if let Some((id, name)) = ask {
                let write = cc.borrow().engine_write(id);
                cc.borrow_mut().engine_ask = None;
                if let Some(write) = write {
                    match ctl.borrow_mut().switch_engine(write, name) {
                        Ok(()) => {
                            restart.borrow_mut().forget();
                            if let Some(ui) = ww.upgrade() {
                                ui.set_picker_open(false);
                            }
                            return;
                        }
                        Err(e) => cc.borrow_mut().message = e,
                    }
                }
                rd();
                return;
            }
            // a launcher the search found (nobody picked it) is checked again first, on a worker; the timer
            // applies it once that check passed
            if cc.borrow().needs_vet() {
                let idle = ctl.borrow().is_idle();
                cc.borrow_mut().start_vet(idle);
                rd();
                return;
            }
            apply_pick(&cc, &ctl, &restart, &ww, &rd);
        });
    }
    {
        let (ww, cc) = (ui.as_weak(), c.clone());
        w.on_close_window(move || {
            cc.borrow_mut().stop_search();
            if let Some(ui) = ww.upgrade() {
                ui.set_picker_open(false);
            }
        });
    }
    redraw();
    ui.set_picker_open(true);
    *slot.borrow_mut() = Some((c, timer));
}

/// The Settings view's controller (made on first open) and its timer.
type SettingsSlot = Rc<RefCell<Option<(Rc<RefCell<settings_ctl::SettingsCtl>>, Timer)>>>;

/// What Settings reaches outside its own view: the update schedule, the tray icon, the History view.
#[derive(Clone)]
struct AppHooks {
    updates: Rc<RefCell<update_ctl::UpdateCtl>>,
    tray_on: Rc<Cell<bool>>,
    set_tray: Rc<dyn Fn(bool)>,
    open_history: Rc<dyn Fn()>,
    /// "Show Hermes' context breakdown" (state.json hermes_context, on by default) and its reader
    hermes: Rc<RefCell<hermes_poll::HermesCtx>>,
    /// "Ignore Low-RAM mode" (low_ram.rs, off by default)
    ignore_low_ram: Rc<Cell<bool>>,
    /// "Ask before restarting the model" (restart.rs, on by default)
    restart: Rc<RefCell<restart::Restart>>,
}

/// The update line's link and Settings' install button: Install (refused, with a note, while the engine starts or
/// stops or apps are being closed) or Cancel.
fn update_clicked(updates: &RefCell<update_ctl::UpdateCtl>, ctl: &EngineCtl) {
    let mut u = updates.borrow_mut();
    match u.action() {
        update_ctl::UpdateAction::Install => {
            // asked first (update_controller.install's yes/no), on the update line
            let busy = matches!(ctl.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing) || ctl.sweep.is_some();
            let running = (ctl.ui == Ui::Serving).then_some(ctl.name.as_str());
            u.ask(busy, running, &ctl.name);
        }
        update_ctl::UpdateAction::Confirm => {
            // "Install" on the question: only for the version it asked about
            let busy = matches!(ctl.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing) || ctl.sweep.is_some();
            u.confirm(busy, &ctl.name);
        }
        update_ctl::UpdateAction::Cancel => u.cancel(),
        update_ctl::UpdateAction::None => {}
    }
}

/// A run on a throwaway data folder (AGENT_START_HOME): the PC's real Start with Windows entry is not changed.
fn review_home() -> bool {
    std::env::var_os("AGENT_START_HOME").is_some_and(|v| !v.is_empty())
}

/// main._first_refresh: Start with Windows, when on, is pointed at this program again if it moved (autostart::refresh:
/// only the Run value, never a Task-Manager-disabled entry). Only an installed build, never a review run on a test
/// data folder (a build run from the workspace must not take the PC's entry over); on a worker thread.
fn refresh_autostart() {
    if review_home() || !update_ctl::installed() {
        return;
    }
    let _ = std::thread::Builder::new().name("autostart".into()).spawn(|| {
        use agent_start_system::autostart;
        if let Some(exe) = autostart::own_exe() {
            let _ = autostart::refresh(&exe, &autostart::Keys::default());
        }
    });
}

/// Start with Windows as the registry says now: on, and whether the entry starts this program.
fn autostart_now() -> settings_ctl::AutostartNow {
    use agent_start_system::autostart;
    let keys = autostart::Keys::default();
    let on = autostart::is_enabled(&keys);
    let here = on
        && autostart::own_exe()
            .and_then(|exe| autostart::command_for(&exe).ok())
            .is_some_and(|want| autostart::current_command(&keys).is_some_and(|cur| cur.eq_ignore_ascii_case(&want)));
    settings_ctl::AutostartNow { on, here }
}

fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn draw_settings(ui: &AppWindow, c: &settings_ctl::SettingsCtl, ctl: &EngineCtl, hooks: &AppHooks) {
    let w = ui.global::<SettingsData>();
    let b = ctl.behaviour();
    let behaviour = settings_ctl::behaviour_rows(&b);
    // the start page's summaries: "Games: turn Strata off · memory: ask", "2 apps never closed", ...
    let pick = |key: &str| {
        behaviour.iter().find(|r| r.0 == key).and_then(|r| r.2.get(r.3)).map(|c| c.to_lowercase()).unwrap_or_default()
    };
    w.set_sum_behaviour(format!("Games: {} · memory: {}", pick("games"), pick("memory")).into());
    w.set_sum_turning_on(settings_ctl::turning_on_summary(ctl.skip_sweep_fits).into());
    w.set_sum_protected(settings_ctl::protected_summary(c.protected.len()).into());
    w.set_sum_hermes(
        settings_ctl::hermes_summary(
            ctl.hermes_default.pref,
            hooks.hermes.borrow().on,
            b.alias_supported.then_some(b.alias),
        )
        .into(),
    );
    let file = |p: &str| std::path::Path::new(p).file_name().map(|f| f.to_string_lossy().into_owned());
    let engine_file = if matches!(c.engine_id.as_str(), "llama_cpp" | "basalt") { file(&c.program) } else {
        file(&c.launcher)
    };
    w.set_sum_engine(format!("{} · {}", b.engine, engine_file.unwrap_or_else(|| "not set up".into())).into());
    let rows: Vec<ChoiceRow> = behaviour
        .into_iter()
        .map(|(key, label, choices, i)| {
            // the idle auto-off needs an engine that says what the model is doing and lists its requests
            let off = key == "idle" && !b.idle_supported;
            ChoiceRow {
                label: label.into(),
                choices: strings(choices),
                index: i as i32,
                enabled: !off,
                hint: if off { format!("{} cannot tell when the model is idle", b.engine) } else { String::new() }.into(),
            }
        })
        .collect();
    w.set_choices(ModelRc::new(VecModel::from(rows)));
    w.set_reopen_after(b.reopen_after);
    w.set_skip_sweep(ctl.skip_sweep_fits);
    w.set_crash_restart(ctl.crash_restart_once);
    w.set_reply_toast(ctl.reply_toast);
    w.set_autostart(c.autostart.on);
    w.set_autostart_hint(
        if c.autostart.on && !c.autostart.here {
            "On for another copy of Agent Start (the Python app) · switching it on here starts this one instead"
        } else {
            ""
        }
        .into(),
    );
    w.set_alias_supported(b.alias_supported);
    w.set_hermes_default(ctl.hermes_default.pref);
    let why = ctl.hermes_default.why_not.as_ref().map(|why| format!("Left as it is: {why}"));
    w.set_hermes_default_why(why.unwrap_or_default().into());
    w.set_hermes_context(hooks.hermes.borrow().on);
    w.set_ignore_low_ram(hooks.ignore_low_ram.get());
    w.set_ask_restart(hooks.restart.borrow().ask);
    w.set_alias(b.alias);
    let found = agent_start_core::hermes_alias::find_hermes(
        &std::env::vars().collect::<Vec<_>>(),
        &|p| std::path::Path::new(p).is_file(),
    )
    .is_some();
    w.set_alias_label(agent_start_core::alias_controller::row_label(found).into());
    w.set_protected(strings(c.protected.clone()));
    w.set_not_game(strings(c.not_game.clone()));
    w.set_engine_name(b.engine.into());
    w.set_is_llama(c.engine_id == "llama_cpp");
    w.set_is_basalt(c.engine_id == "basalt");
    let (labels, at) = c.ctx_view();
    w.set_ctx_labels(strings(labels));
    w.set_ctx_index(at as i32);
    w.set_vision_on(c.vision_on);
    let (labels, at, hint) = c.memory_view();
    w.set_memory_labels(strings(labels));
    w.set_memory_index(at as i32);
    w.set_memory_hint(hint.into());
    let (labels, at) = c.spec_view();
    w.set_spec_labels(strings(labels));
    w.set_spec_index(at as i32);
    w.set_launcher(c.launcher.clone().into());
    w.set_program(c.program.clone().into());
    w.set_args(c.args.clone().into());
    let (labels, at) = c.port_view();
    w.set_port_labels(strings(labels));
    w.set_port_index(at as i32);
    w.set_models_folder(c.models_folder.clone().into());
    w.set_message(c.message.clone().into());
    w.set_message_error(c.error);
    w.set_browsing(c.browse.is_some());
    w.set_running_open(c.running.is_some());
    w.set_running_busy(c.running_job.is_some());
    w.set_running(strings(c.running.clone().unwrap_or_default()));
    w.set_tray(hooks.tray_on.get());
    w.set_engine_locked(engine_settings_locked(ctl));
    w.set_theme_index(c.theme as i32);
    let u = hooks.updates.borrow();
    w.set_updates_daily(u.daily());
    w.set_updates_available(u.available());
    w.set_checking(u.checking());
    w.set_update_text(u.about_text().into());
    w.set_install_label(
        match u.action() {
            update_ctl::UpdateAction::Install => format!("Install v{}", u.offer_version().unwrap_or_default()),
            update_ctl::UpdateAction::Cancel => "Cancel update".into(),
            update_ctl::UpdateAction::Confirm => format!("Yes, install v{}", u.offer_version().unwrap_or_default()),
            update_ctl::UpdateAction::None => String::new(),
        }
        .into(),
    );
    w.set_version(format!("v{}", update_ctl::VERSION).into());
    let about = u.about_text();
    w.set_sum_about(
        if about.is_empty() { format!("v{}", update_ctl::VERSION) } else { format!("v{} · {about}", update_ctl::VERSION) }
            .into(),
    );
    let data = agent_start_system::engine_sys::data_dir().display().to_string();
    w.set_data_folder(agent_start_core::ui_text::mid_path(&data, 34).into());
    let api = ctl.cfg().get("endpoint_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
    w.set_api_url(api.into());
    w.set_unsigned_page(u.unsigned_page().is_some());
}

/// The Engine page's fields wait while the engine starts, stops or gets ready (Python's gear was locked then).
fn engine_settings_locked(ctl: &EngineCtl) -> bool {
    matches!(ctl.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing)
}

/// The note for an Engine page change refused because the engine is starting or stopping.
const ENGINE_LOCKED: &str = "You can change these once the model is on or off.";

/// The Windows frame in the theme's colours (dark title-bar mode, caption, border, caption text).
fn style_frame(ui: &AppWindow, hwnd: isize) {
    let theme = ui.global::<Theme>();
    let rgb = |c: Color| ((c.red() as u32) << 16) | ((c.green() as u32) << 8) | c.blue() as u32;
    agent_start_system::ui_prefs::style_frame(hwnd, agent_start_system::ui_prefs::Frame {
        dark: theme.get_dark(),
        caption: rgb(theme.get_bg()),
        border: rgb(theme.get_border()),
        text: rgb(theme.get_text_2()),
    });
}

/// Would this config launch? The engine's own plan_launch (path and argument rules; nothing is run).
fn launch_check(cfg: &agent_start_core::pyjson::PyValue) -> Result<(), String> {
    let json = cfg.to_serde();
    agent_start_core::engines::get_engine(&json)
        .plan_launch(&json, &agent_start_system::WinHost)
        .map(|_| ())
        .map_err(|e| e.0)
}

/// A path the user typed and saved, or chose with Browse…: checked, then written (config.json, or state.json for
/// the models folder).
fn save_path(
    which: settings_ctl::Browse,
    path: &str,
    ctl: &Rc<RefCell<EngineCtl>>,
    cc: &Rc<RefCell<settings_ctl::SettingsCtl>>,
) {
    use settings_ctl::Browse;
    // a field left, or a Browse… dialog answered, after the engine began to start or stop: not saved
    if engine_settings_locked(&ctl.borrow()) {
        let mut c = cc.borrow_mut();
        (c.message, c.error) = (ENGINE_LOCKED.into(), true);
        return;
    }
    let engine = cc.borrow().engine_id.clone();
    match which {
        Browse::Launcher => {
            let write = cc.borrow_mut().set_launcher(path, &agent_start_system::launchers::read_launcher);
            if let Some(write) = write {
                // a config that cannot be read keeps nothing; settings_write says what is wrong with it
                let file = agent_start_system::engine_sys::data_dir().join("config.json");
                let bat = cc.borrow().launcher.clone();
                let keep = agent_start_core::config_store::load_config(&file).ok();
                let write: engine_ctl::ConfigWrite = match keep.and_then(|c| picker_ctl::leaving(&c, &bat)) {
                    Some(keep) => std::sync::Arc::new(move |c| {
                        keep(c);
                        write(c);
                    }),
                    None => write,
                };
                settings_write(ctl, cc, write, Some(engine));
                applies_next(ctl, cc, path);
            }
        }
        Browse::Program => {
            let write = cc.borrow_mut().set_program(path, &|p| std::path::Path::new(p).is_file());
            if let Some(write) = write {
                settings_write(ctl, cc, write, Some(engine));
                applies_next(ctl, cc, path);
            }
        }
        Browse::ModelsFolder => {
            let value = cc.borrow_mut().set_models_folder(path, &|p| std::path::Path::new(p).is_dir());
            if let Some(v) = value {
                let state = agent_start_system::engine_sys::data_dir().join("state.json");
                let key = settings_ctl::folder_key(&engine);
                if let Err(e) = agent_start_core::config_store::save_state(&state, &[(key, v)]) {
                    let mut c = cc.borrow_mut();
                    (c.message, c.error) = (format!("Save failed: {e}"), true);
                }
            }
        }
    }
}

/// A launcher or program saved while the engine runs applies at its next start (main._pending_launcher): Settings
/// and the serving line say "run-qwen.bat applies next start" until the supervisor is rebuilt.
fn applies_next(ctl: &Rc<RefCell<EngineCtl>>, cc: &Rc<RefCell<settings_ctl::SettingsCtl>>, path: &str) {
    let mut c = ctl.borrow_mut();
    if c.is_idle() || cc.borrow().error {
        return;
    }
    let name = std::path::Path::new(path.trim().trim_matches('"'))
        .file_name()
        .map_or_else(|| path.to_string(), |f| f.to_string_lossy().into_owned());
    let mut s = cc.borrow_mut();
    s.message = format!("{} · applies next start", s.message.trim_end_matches('.'));
    c.applies_next = Some(name);
}

enum SaveErr {
    Cfg(agent_start_core::config_store::ConfigError),
    /// the engine in config.json is no longer the one the window shows (changed in Model… meanwhile)
    Engine,
}

impl From<agent_start_core::config_store::ConfigError> for SaveErr {
    fn from(e: agent_start_core::config_store::ConfigError) -> Self {
        SaveErr::Cfg(e)
    }
}

/// Write a Settings change to config.json (locked, the Python app's format); the supervisor reads it again.
/// `engine`: an engine file's change applies only while config.json still names that engine.
fn settings_write(
    ctl: &Rc<RefCell<EngineCtl>>,
    c: &Rc<RefCell<settings_ctl::SettingsCtl>>,
    write: engine_ctl::ConfigWrite,
    engine: Option<String>,
) {
    let path = agent_start_system::engine_sys::data_dir().join("config.json");
    let res = agent_start_core::config_store::update::<SaveErr>(&path, |cfg| {
        if engine.as_ref().is_some_and(|e| agent_start_core::engines::backend_of(&cfg.to_serde()) != *e) {
            return Err(SaveErr::Engine);
        }
        write(cfg);
        Ok(())
    });
    let msg = match res {
        Ok(_) => {
            ctl.borrow_mut().config_changed();
            return;
        }
        Err(SaveErr::Engine) => "Not saved: the engine was changed meanwhile · open Settings again".to_string(),
        Err(SaveErr::Cfg(e)) => format!("Save failed: {e:?}"),
    };
    let mut c = c.borrow_mut();
    (c.message, c.error) = (msg, true);
}

/// Settings: the choices the Rust app acts on. Read again at every open.
fn open_settings(ui: &AppWindow, slot: &SettingsSlot, ctl: &Rc<RefCell<EngineCtl>>, hooks: &AppHooks) {
    let home = agent_start_system::engine_sys::data_dir();
    let load = {
        let home = home.clone();
        move || {
            let cfg = agent_start_core::config_store::load_config(&home.join("config.json"))
                .unwrap_or_else(|_| agent_start_core::config_store::defaults());
            let state = agent_start_core::config_store::load_state(&home.join("state.json"));
            let folder = settings_ctl::models_folder(&cfg.to_serde());
            settings_ctl::SettingsCtl::load(&cfg, &state, folder, autostart_now())
        }
    };
    if let Some((c, _)) = slot.borrow().as_ref() {
        *c.borrow_mut() = load();
        hooks.updates.borrow_mut().manual_text.clear();
        ui.global::<SettingsData>().set_page(0); // the start page at each open
        draw_settings(ui, &c.borrow(), &ctl.borrow(), hooks);
        return;
    }
    let w = ui.global::<SettingsData>();
    let c = Rc::new(RefCell::new(load()));
    let redraw = {
        let (ww, cc, ctl, hooks) = (ui.as_weak(), c.clone(), ctl.clone(), hooks.clone());
        move || {
            if let Some(ui) = ww.upgrade() {
                draw_settings(&ui, &cc.borrow(), &ctl.borrow(), &hooks);
            }
        }
    };
    // Browse… (Windows' own dialog, on a thread of its own) and "Add a running app" (a read-only scan on a worker)
    macro_rules! browse_cb {
        ($set:ident, $which:expr) => {{
            let (cc, rd) = (c.clone(), redraw.clone());
            w.$set(move || {
                let mut c = cc.borrow_mut();
                if c.browse.is_none() {
                    let (title, kind, start) = $which.dialog(&c);
                    let rx = agent_start_system::file_dialog::pick(title, kind, start, "Agent Start");
                    c.browse = Some(($which, rx));
                }
                drop(c);
                rd();
            });
        }};
    }
    browse_cb!(on_browse_launcher, settings_ctl::Browse::Launcher);
    browse_cb!(on_browse_program, settings_ctl::Browse::Program);
    browse_cb!(on_browse_models, settings_ctl::Browse::ModelsFolder);
    {
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_show_running(move || {
            let job = ctl.borrow().running_apps_job();
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new().name("running-apps".into()).spawn(move || {
                let _ = tx.send(job());
            });
            let mut c = cc.borrow_mut();
            c.running = Some(Vec::new());
            c.running_job = spawned.is_ok().then_some(rx);
            drop(c);
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_hide_running(move || {
            let mut c = cc.borrow_mut();
            (c.running, c.running_job) = (None, None);
            drop(c);
            rd();
        });
    }
    {
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_protect_running(move |i| {
            let write = cc.borrow_mut().protect_running(i.max(0) as usize);
            if let Some(write) = write {
                settings_write(&ctl, &cc, write, None);
            }
            rd();
        });
    }
    {
        // Theme: saved to state.json, applied at once, the window frame recoloured with it
        let (cc, rd, ww) = (c.clone(), redraw.clone(), ui.as_weak());
        w.on_theme_picked(move |i| {
            let Some(value) = settings_ctl::theme_value(i.max(0) as usize) else { return };
            let state = agent_start_system::engine_sys::data_dir().join("state.json");
            let v = agent_start_core::pyjson::PyValue::Str(value.into());
            if let Err(e) = agent_start_core::config_store::save_state(&state, &[(settings_ctl::THEME_KEY, v)]) {
                let mut c = cc.borrow_mut();
                (c.message, c.error) = (format!("Save failed: {e}"), true);
            }
            cc.borrow_mut().theme = i.max(0) as usize;
            if let Some(ui) = ww.upgrade() {
                ui.global::<Theme>().invoke_set_mode(i);
                if ui.window().is_visible()
                    && let Some(hwnd) = agent_start_system::singleton::own_window("Agent Start")
                {
                    style_frame(&ui, hwnd);
                }
            }
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_tray_toggled(move |on| {
            (hooks.set_tray)(on);
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_hermes_context_toggled(move |on| {
            hooks.hermes.borrow_mut().set_on(on);
            let state = agent_start_system::engine_sys::data_dir().join("state.json");
            let v = agent_start_core::pyjson::PyValue::Bool(on);
            let _ = agent_start_core::config_store::save_state(&state, &[(HERMES_CONTEXT_KEY, v)]);
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_ask_restart_toggled(move |on| {
            hooks.restart.borrow_mut().set_ask(on);
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_ignore_low_ram_toggled(move |on| {
            hooks.ignore_low_ram.set(on);
            low_ram::save(&agent_start_system::engine_sys::data_dir().join("state.json"), on);
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_updates_toggled(move |on| {
            hooks.updates.borrow_mut().set_daily(on);
            rd();
        });
    }
    {
        let (hooks, rd) = (hooks.clone(), redraw.clone());
        w.on_check_updates(move || {
            hooks.updates.borrow_mut().check_now();
            rd();
        });
    }
    {
        let (hooks, rd, ctl) = (hooks.clone(), redraw.clone(), ctl.clone());
        w.on_install_update(move || {
            update_clicked(&hooks.updates, &ctl.borrow());
            rd();
        });
    }
    {
        let hooks = hooks.clone();
        w.on_open_history(move || (hooks.open_history)());
    }
    {
        let hooks = hooks.clone();
        w.on_open_release_page(move || {
            if let Some(page) = hooks.updates.borrow().unsigned_page() {
                agent_start_system::open_log::open_page(&page, &update_ctl::release_prefix());
            }
        });
    }
    // the dialog's and the scan's answers, and the update check's, are taken on the UI thread
    let timer = Timer::default();
    {
        let (cc, rd, ctl, hooks) = (c.clone(), redraw.clone(), ctl.clone(), hooks.clone());
        let mut shown_update = String::new();
        timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            let mut changed = false;
            let picked = match &cc.borrow().browse {
                Some((which, rx)) => match rx.try_recv() {
                    Ok(path) => Some((*which, path)),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => Some((*which, None)),
                },
                None => None,
            };
            if let Some((which, path)) = picked {
                cc.borrow_mut().browse = None;
                if let Some(path) = path {
                    save_path(which, &path, &ctl, &cc);
                }
                changed = true;
            }
            let names = cc.borrow().running_job.as_ref().and_then(|rx| rx.try_recv().ok());
            if let Some(names) = names {
                let mut c = cc.borrow_mut();
                c.running = Some(settings_ctl::running_candidates(&names, &c.protected));
                c.running_job = None;
                changed = true;
            }
            let u = {
                let u = hooks.updates.borrow();
                format!("{}|{:?}", u.about_text(), u.action())
            };
            if u != shown_update {
                shown_update = u;
                changed = true;
            }
            if changed {
                rd();
            }
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_choice(move |row, i| {
            let b = ctl.borrow().behaviour();
            let rows = settings_ctl::behaviour_rows(&b);
            if let Some((key, ..)) = rows.get(row.max(0) as usize)
                && let Some(v) = settings_ctl::choice_value(key, i.max(0) as usize)
            {
                ctl.borrow_mut().set_choice(key, &v);
            }
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_reopen_toggled(move |on| {
            ctl.borrow_mut().set_reopen_after(on);
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_skip_sweep_toggled(move |on| {
            ctl.borrow_mut().set_skip_sweep_fits(on);
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_crash_restart_toggled(move |on| {
            ctl.borrow_mut().set_crash_restart_once(on);
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_reply_toast_toggled(move |on| {
            ctl.borrow_mut().set_reply_toast(on);
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_alias_toggled(move |on| {
            ctl.borrow_mut().set_alias(on);
            rd();
        });
    }
    {
        let (ctl, rd) = (ctl.clone(), redraw.clone());
        w.on_hermes_default_toggled(move |on| {
            ctl.borrow_mut().set_hermes_default(on);
            rd();
        });
    }
    {
        let (cc, rd) = (c.clone(), redraw.clone());
        w.on_autostart_toggled(move |on| {
            use agent_start_system::autostart;
            if review_home() {
                let mut c = cc.borrow_mut();
                (c.message, c.error) = ("Not changed: this run uses a test data folder (AGENT_START_HOME), and Start \
                    with Windows is the PC's real setting".into(), true);
                drop(c);
                rd();
                return;
            }
            let keys = autostart::Keys::default();
            let res = if on {
                match autostart::own_exe() {
                    Some(exe) => autostart::enable(&exe, &keys),
                    None => Err(autostart::AutostartError("this program's path is unknown".into())),
                }
            } else {
                autostart::disable(&keys)
            };
            let mut c = cc.borrow_mut();
            c.autostart = autostart_now();
            (c.message, c.error) = match res {
                Ok(()) => (String::new(), false),
                Err(e) => (e.0, true),
            };
            drop(c);
            rd();
        });
    }
    macro_rules! list_cb {
        ($set:ident, $method:ident, $t:ty) => {{
            let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
            w.$set(move |arg: $t| {
                let write = cc.borrow_mut().$method(arg_of(&arg));
                if let Some(write) = write {
                    settings_write(&ctl, &cc, write, None);
                }
                rd();
            });
        }};
    }
    fn arg_of<T: ArgOf>(a: &T) -> T::Out<'_> {
        a.arg()
    }
    list_cb!(on_add_protected, add_protected, SharedString);
    list_cb!(on_remove_protected, remove_protected, i32);
    list_cb!(on_add_not_game, add_not_game, SharedString);
    list_cb!(on_remove_not_game, remove_not_game, i32);
    macro_rules! save_cb {
        ($set:ident, $which:expr) => {{
            let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
            w.$set(move |path| {
                save_path($which, &path, &ctl, &cc);
                rd();
            });
        }};
    }
    {
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_save_args(move |text| {
            if engine_settings_locked(&ctl.borrow()) {
                let mut c = cc.borrow_mut();
                (c.message, c.error) = (ENGINE_LOCKED.into(), true);
                drop(c);
                rd();
                return;
            }
            let write = cc.borrow_mut().set_args(&text, &launch_check);
            if let Some(write) = write {
                let engine = cc.borrow().engine_id.clone();
                settings_write(&ctl, &cc, write, Some(engine));
            }
            rd();
        });
    }
    {
        let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
        w.on_pick_port(move |i| {
            if engine_settings_locked(&ctl.borrow()) {
                let mut c = cc.borrow_mut();
                (c.message, c.error) = (ENGINE_LOCKED.into(), true);
                drop(c);
                rd();
                return;
            }
            let write = cc.borrow_mut().pick_port(i.max(0) as usize, &launch_check);
            if let Some(write) = write {
                let engine = cc.borrow().engine_id.clone();
                settings_write(&ctl, &cc, write, Some(engine));
            }
            rd();
        });
    }
    // Basalt: Context, Vision, Memory setup and Speculative decoding, each a change to its command line
    // checked by plan_launch
    macro_rules! basalt_cb {
        ($set:ident, |$c:ident, $arg:ident| $call:expr) => {{
            let (cc, rd, ctl) = (c.clone(), redraw.clone(), ctl.clone());
            w.$set(move |$arg| {
                if engine_settings_locked(&ctl.borrow()) {
                    let mut c = cc.borrow_mut();
                    (c.message, c.error) = (ENGINE_LOCKED.into(), true);
                    drop(c);
                    rd();
                    return;
                }
                let write = {
                    let mut $c = cc.borrow_mut();
                    $call
                };
                if let Some(write) = write {
                    settings_write(&ctl, &cc, write, Some("basalt".into()));
                }
                rd();
            });
        }};
    }
    basalt_cb!(on_pick_ctx, |c, i| c.pick_context(i.max(0) as usize, &launch_check));
    basalt_cb!(on_vision_toggled, |c, on| c.set_vision(on, &launch_check));
    basalt_cb!(on_pick_memory, |c, i| c.pick_memory(i.max(0) as usize, &launch_check));
    basalt_cb!(on_pick_spec, |c, i| c.pick_spec(i.max(0) as usize, &launch_check));
    save_cb!(on_save_launcher, settings_ctl::Browse::Launcher);
    save_cb!(on_save_program, settings_ctl::Browse::Program);
    save_cb!(on_save_models, settings_ctl::Browse::ModelsFolder);
    redraw();
    *slot.borrow_mut() = Some((c, timer));
}

/// A Settings callback's argument as the controller takes it (a typed name, or a row index).
trait ArgOf {
    type Out<'a>
    where
        Self: 'a;
    fn arg(&self) -> Self::Out<'_>;
}

impl ArgOf for SharedString {
    type Out<'a> = &'a str;
    fn arg(&self) -> &str {
        self.as_str()
    }
}

impl ArgOf for i32 {
    type Out<'a> = usize;
    fn arg(&self) -> usize {
        (*self).max(0) as usize
    }
}

/// Keep the main window on the screen once its new size is in place (main_view._keep_on_screen): after it grew
/// (expanded, the RAM list opened, a pin moved a panel) or was shown again.
fn keep_on_screen_soon() {
    Timer::single_shot(Duration::from_millis(150), || {
        if let Some(h) = agent_start_system::singleton::own_window("Agent Start") {
            agent_start_system::session::keep_on_screen(h);
        }
    });
}

/// What the hidden session window asks of the UI thread.
enum SessionReq {
    /// save now; then answer (the window waits END_SESSION_WAIT_S at most). final: then exit quietly.
    EndSession(bool, mpsc::Sender<()>),
    Event(agent_start_system::session::SessionEvent),
}

/// main_tray.END_SESSION_WAIT_S: the session window waits this long for the save.
const END_SESSION_WAIT_S: f64 = 3.0;

/// tray.READD_INTERVAL_S / READD_TIMEOUT_S / READD_SLOW_INTERVAL_S: after Explorer came back, the icon is checked
/// and asked to re-add itself every second for a minute; then the window is shown, and it is tried every 30 s.
const READD_INTERVAL_S: f64 = 1.0;
const READD_TIMEOUT_S: f64 = 60.0;
const READD_SLOW_INTERVAL_S: f64 = 30.0;

/// The tray icon's way back after Explorer restarted (tray-icon re-adds once on TaskbarCreated; this retries while
/// Explorer is still starting, as tray.py does).
#[derive(Default)]
struct Readd {
    /// (when it started, the next check)
    run: Option<(Instant, Instant)>,
    lost_reported: bool,
}

impl Readd {
    fn start(&mut self, now: Instant, first_check_s: f64) {
        self.run = Some((now, now + Duration::from_secs_f64(first_check_s)));
        self.lost_reported = false;
    }

    /// One check: `present` = the icon is in the shell now. (re-add now, report the icon lost now)
    fn step(&mut self, now: Instant, present: bool) -> (bool, bool) {
        let Some((t0, next)) = self.run else { return (false, false) };
        if now < next {
            return (false, false);
        }
        if present {
            self.run = None;
            return (false, false);
        }
        let past = now.duration_since(t0).as_secs_f64() >= READD_TIMEOUT_S;
        let lost = past && !self.lost_reported;
        if lost {
            self.lost_reported = true;
        }
        let wait = if past { READD_SLOW_INTERVAL_S } else { READD_INTERVAL_S };
        self.run = Some((t0, now + Duration::from_secs_f64(wait)));
        (true, lost)
    }
}

/// The first time the window goes into the tray: one toast saying where the app went (main_tray's tray hint,
/// state.json tray_hint_shown, the Python app's key: shown once for both apps).
fn tray_hint_once() {
    let state = agent_start_system::engine_sys::data_dir().join("state.json");
    let shown = agent_start_core::config_store::load_state(&state).get("tray_hint_shown")
        == Some(&agent_start_core::pyjson::PyValue::Bool(true));
    if shown || review_home() {
        return;
    }
    let _ = agent_start_core::config_store::save_state(
        &state,
        &[("tray_hint_shown", agent_start_core::pyjson::PyValue::Bool(true))],
    );
    let _ = std::thread::Builder::new().name("tray-hint".into()).spawn(|| {
        agent_start_system::toasts::show(
            "Agent Start",
            "Still running in the tray. Right-click the icon for Turn off and Exit.",
            "Agent Start",
            "",
            &[],
            "",
        );
    });
}

/// What the tray shows (tray.set_status): the dot's tone, the tooltip, the toggle's words and whether it works.
#[derive(Clone, PartialEq, Default)]
struct TrayLook {
    tone: i32,
    tip: String,
    toggle: String,
    enabled: bool,
}

/// The tray's toggle for the engine's state: Turn on / Cancel / a greyed Stopping… / Turn off, or Stop now while a
/// stop waits for the reply (the window's button says the same).
fn tray_toggle(c: &EngineCtl) -> (String, bool) {
    let label = match c.ui {
        Ui::Idle => c.setup_action().unwrap_or("Turn on").to_string(),
        Ui::Preparing | Ui::Starting(_) => "Cancel".into(),
        Ui::Stopping => "Stopping…".into(),
        Ui::Serving => c.pending_texts().map_or("Turn off", |p| p.1).to_string(),
    };
    (label, c.ui != Ui::Stopping && !c.update_installing.get())
}

/// The tooltip: "Agent Start · Serving · Strata · up 2h 14m · Context 96K of 128K" (Windows shows 127 characters).
fn tray_tip(title: &str, detail: &str, ctx: Option<&str>) -> String {
    let mut tip = format!("Agent Start · {title}");
    let detail = detail.trim_start_matches('·').trim();
    if !detail.is_empty() {
        tip.push_str(&format!(" · {detail}"));
    }
    if let Some(ctx) = ctx {
        tip.push_str(&format!(" · Context {ctx}"));
    }
    short(&tip, 127)
}

/// A question asked in place under the engine block (the busy engine, the exit).
struct Ask {
    title: String,
    line: String,
    note: String,
    a: String,
    b: String,
    b_danger: bool,
    c: String,
}

fn show_ask(ui: &AppWindow, ask: Option<Ask>) {
    let a = ask.unwrap_or(Ask {
        title: String::new(), line: String::new(), note: String::new(), a: String::new(), b: String::new(),
        b_danger: false, c: String::new(),
    });
    ui.set_ask_title(a.title.into());
    ui.set_ask_line(a.line.into());
    ui.set_ask_note(a.note.into());
    ui.set_ask_a(a.a.into());
    ui.set_ask_b(a.b.into());
    ui.set_ask_b_danger(a.b_danger);
    ui.set_ask_c(a.c.into());
}

/// A model picked in the tray's "Switch model": checked against the list as it is now, then the picker's switch
/// path (off: saved; serving: a safe stop, then the new model starts). A refusal goes to the window's note.
fn tray_model_pick(ctl: &Rc<RefCell<EngineCtl>>, restart: &Rc<RefCell<restart::Restart>>,
                   now: &tray_models::TrayModels, key: &str) {
    if now.pick(Some(key)).is_err() {
        return; // greyed, current or no longer offered: ignored, as tray.py does
    }
    let cfg_path = agent_start_system::engine_sys::data_dir().join("config.json");
    let Some((write, label)) = picker_ctl::tray_write(&cfg_path, key) else { return };
    let mut c = ctl.borrow_mut();
    match c.apply_config(write, label.clone()) {
        Ok(()) => restart.borrow_mut().switched_to(&label),
        Err(e) => c.note = Some(e),
    }
}

/// The stats' slots on Overview (panels::slots). The model is changed in place when it keeps its length, so the
/// window keeps its slots (and the stat that has the keyboard focus) instead of building them again.
pub(crate) fn show_stat_slots(ui: &AppWindow, slots: &[i32]) {
    let model = ui.get_stat_slots();
    match model.as_any().downcast_ref::<VecModel<i32>>() {
        Some(vm) if vm.row_count() == slots.len() => {
            for (i, s) in slots.iter().enumerate() {
                if vm.row_data(i) != Some(*s) {
                    vm.set_row_data(i, *s);
                }
            }
        }
        _ => ui.set_stat_slots(ModelRc::new(VecModel::from(slots.to_vec()))),
    }
    let more = slots.iter().position(|s| *s == panels::MORE).unwrap_or(slots.len());
    ui.set_stat_more_at(more as i32);
}

fn main() -> Result<(), slint::PlatformError> {
    // one running copy (AgentStart.Singleton, as the Python app and the installer's AppMutex): a second start hands
    // its request over (a fixed event per action, no text) and exits. A review run on a throwaway data folder
    // (AGENT_START_HOME) takes no part, so it never signals the user's running copy.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let action = agent_start_core::protocol::parse(&argv);
    let tray_start = argv.iter().any(|a| a == "--tray");
    let instance = if review_home() {
        None
    } else {
        use agent_start_system::singleton::{self, Names, Start};
        match singleton::start(&Names::real(), action, tray_start) {
            Start::First(i) => Some(i),
            Start::Exit => return Ok(()),
        }
    };
    let ui = AppWindow::new()?;
    let mem = WinMemory;
    let ctl = Rc::new(RefCell::new(EngineCtl::new()));
    if let Some(inst) = &instance {
        use agent_start_core::protocol::Action;
        use agent_start_core::toasts::ToastAction;
        let tx = ctl.borrow().toast_sender();
        inst.watch(move |a| {
            let _ = tx.send(match a {
                Action::Show => ToastAction::Open,
                Action::GameOff => ToastAction::GameOff,
                Action::ResumeOn => ToastAction::ResumeOn,
                Action::NotGame => ToastAction::NotGame,
            });
        });
    }
    // the mutex is let go (and maybe taken back) by an update's install step
    let singleton = Rc::new(RefCell::new(instance));
    // an agentstart: URL that started this first copy (the running copy exited between the check and the mutex):
    // nothing to act on, as in Python (that alert is gone); the window just opens
    ctl.borrow().start_status_worker();
    ctl.borrow_mut().start_metrics_worker();

    // screenshot / review flags: open the app in a given look without clicking
    let args: Vec<String> = std::env::args().collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    // the stats' order and pins and the expanded look, as saved (state.json stat_order; pinned / stats_expanded as
    // the Python app saved them)
    let state_path = agent_start_system::engine_sys::data_dir().join("state.json");
    let saved = agent_start_core::config_store::load_state(&state_path);
    let ignore_low_ram = Rc::new(Cell::new(low_ram::ignored_of(&saved)));
    let restart = Rc::new(RefCell::new(restart::Restart::new(state_path.clone())));
    let run_fit = Rc::new(RefCell::new(run_fit::RunFit::default()));
    // Settings > Theme: Light or Dark fixed; System (the default) leaves the window following Windows
    let theme = settings_ctl::theme_of(&saved);
    if theme != 0 {
        ui.global::<Theme>().invoke_set_mode(theme as i32);
    }
    let slots = Rc::new(RefCell::new(panels::slots(&panels::order_of(&saved), &panels::pinned_of(&saved))));
    show_stat_slots(&ui, &slots.borrow());
    ui.set_expanded(flag("--expanded") || panels::expanded_of(&saved));
    // a new order (a pin, a drag, a key move): shown, then saved with the pins it implies
    let put_slots = {
        let (weak, slots, path) = (ui.as_weak(), slots.clone(), state_path.clone());
        move |now: Vec<i32>| {
            let Some(ui) = weak.upgrade() else { return };
            show_stat_slots(&ui, &now);
            keep_on_screen_soon(); // a pin or a move can open the group or move a stat into the pinned part
            let (order, pinned) = panels::from_slots(&now);
            let _ = agent_start_core::config_store::save_state(
                &path,
                &[("stat_order", panels::to_state(&order)), ("pinned", panels::to_state(&pinned))],
            );
            *slots.borrow_mut() = now;
        }
    };
    ui.on_toggle_pin({
        let (slots, put) = (slots.clone(), put_slots.clone());
        move |key| {
            let now = panels::toggle(&slots.borrow(), key.as_str());
            put(now);
        }
    });
    ui.on_stat_move({
        let slots = slots.clone();
        move |from, to| {
            let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else { return };
            let (now, _) = panels::move_slot(&slots.borrow(), from, to);
            put_slots(now);
        }
    });
    // the unpinned stats' group opened or closed (state.json stats_expanded, the Python app's key)
    ui.on_expanded_toggled({
        let path = state_path.clone();
        move |on| {
            let v = agent_start_core::pyjson::PyValue::Bool(on);
            let _ = agent_start_core::config_store::save_state(&path, &[("stats_expanded", v)]);
        }
    });
    ui.on_layout_changed(keep_on_screen_soon);
    // the per-app RAM list open or not, as saved (state.json ram_list_open, the Python app's key)
    ui.set_ram_open(flag("--ram-open") || saved.get("ram_list_open") == Some(&agent_start_core::pyjson::PyValue::Bool(true)));
    ui.on_ram_open_toggled({
        let path = state_path.clone();
        move |on| {
            let v = agent_start_core::pyjson::PyValue::Bool(on);
            let _ = agent_start_core::config_store::save_state(&path, &[("ram_list_open", v)]);
        }
    });
    // review only: show the message panel with a long error, to check it wraps (no engine is touched)
    let demo_message = flag("--demo-message");

    // the per-app RAM list: a worker scans the process table every SCAN_S while the window is visible
    let ram_scan: Arc<Mutex<Option<(u64, RamScan)>>> = Arc::new(Mutex::new(None));
    let gpu_use: Arc<Mutex<Option<breakdowns::GpuUse>>> = Arc::new(Mutex::new(None));
    let ram_tx = start_ram_worker(ram_scan.clone(), ctl.borrow().tree_pids.clone(), gpu_use.clone());
    // Hermes' context breakdown (the switch in Settings, on by default): its worker starts at the first read
    let hermes = Rc::new(RefCell::new(hermes_poll::HermesCtx::new(
        agent_start_core::config_store::load_state(&agent_start_system::engine_sys::data_dir().join("state.json"))
            .get(HERMES_CONTEXT_KEY)
            != Some(&agent_start_core::pyjson::PyValue::Bool(false)),
        Box::new(|| Box::new(agent_start_system::hermes_link::WinHermesLink::new())),
    )));
    start_vram_worker(ui.as_weak(), ctl.borrow().energy_j.clone(), ctl.borrow().vram_now.clone());

    // tray icon + menu
    let menu = Menu::new();
    let open_item = MenuItem::new("Open Agent Start", true, None);
    let toggle_item = MenuItem::new("Turn on", true, None);
    let quit_item = MenuItem::new("Exit", true, None);
    menu.append_items(&[&open_item, &toggle_item, &PredefinedMenuItem::separator(), &quit_item])
        .expect("tray menu");
    // no icon (Explorer not ready at login, say): the app runs on with its window reachable (_ensure_reachable)
    // "Switch model" (tray.py's submenu): shown from two models on, rebuilt when the list or the state changes
    let models_sub = Submenu::new(tray_models::MODELS_TEXT, true);
    let tray_menu = menu.clone();
    let tray: Option<TrayIcon> = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Agent Start · Off")
        .with_icon(tray_icon_image(0))
        .build()
        .ok();

    // "Keep running in the tray" (state.json tray_enabled, the Python app's key; on by default): closing the window
    // keeps the app in the tray; off, the icon is hidden and closing the window exits, as in Python
    let tray = Rc::new(tray);
    let tray_on = Rc::new(Cell::new(
        agent_start_core::config_store::load_state(&agent_start_system::engine_sys::data_dir().join("state.json"))
            .get("tray_enabled")
            != Some(&agent_start_core::pyjson::PyValue::Bool(false)),
    ));
    if !tray_on.get()
        && let Some(t) = tray.as_ref()
    {
        let _ = t.set_visible(false);
    }
    if tray.is_none() {
        tray_on.set(false); // closing the window exits and --tray starts minimised (the saved choice is kept)
    }
    ui.window().on_close_requested({
        let (tray_on, ctl) = (tray_on.clone(), ctl.clone());
        move || {
            if !tray_on.get() {
                // no tray to go on in: closing the window is Exit, which asks about a running engine first
                ctl.borrow_mut().request_exit();
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            tray_hint_once();
            slint::CloseRequestResponse::HideWindow
        }
    });
    let set_tray: Rc<dyn Fn(bool)> = {
        let (tray, tray_on) = (tray.clone(), tray_on.clone());
        Rc::new(move |on: bool| {
            tray_on.set(on && tray.is_some()); // never hide into a tray that has no icon
            if let Some(t) = tray.as_ref() {
                let _ = t.set_visible(on);
            }
            let state = agent_start_system::engine_sys::data_dir().join("state.json");
            let _ = agent_start_core::config_store::save_state(
                &state,
                &[("tray_enabled", agent_start_core::pyjson::PyValue::Bool(on))],
            );
        })
    };
    // the hidden session window: sign-out / shutdown saves, a close request, Explorer coming back
    let (session_tx, session_rx) = mpsc::channel::<SessionReq>();
    let _session = {
        use agent_start_system::session::{Hooks, start};
        let (etx, stx) = (Mutex::new(session_tx.clone()), Mutex::new(session_tx));
        start(Hooks {
            event: Box::new(move |e| {
                let _ = etx.lock().unwrap().send(SessionReq::Event(e));
            }),
            end_session: Box::new(move |final_| {
                let (done_tx, done_rx) = mpsc::channel();
                let _ = stx.lock().unwrap().send(SessionReq::EndSession(final_, done_tx));
                // Windows ends the process soon after this returns: wait for the save, but not for ever
                let _ = done_rx.recv_timeout(Duration::from_secs_f64(END_SESSION_WAIT_S));
            }),
        })
    };
    let installing = ctl.borrow().update_installing.clone();
    let updates = Rc::new(RefCell::new(update_ctl::UpdateCtl::new(singleton.clone(), installing)));
    ui.on_update_decline_clicked({
        let updates = updates.clone();
        move || updates.borrow_mut().decline()
    });
    ui.on_update_action_clicked({
        let (updates, ctl) = (updates.clone(), ctl.clone());
        move || update_clicked(&updates, &ctl.borrow())
    });

    let picker: PickerSlot = Rc::default();
    // Turn on / off; with no engine set up, the button (and the tray's Turn on) opens the model picker instead
    // (main.turn_on: "Choose launcher" / "Choose model"), whose search offers what it finds on this PC
    let toggle = {
        let (ctl, weak, picker, restart) = (ctl.clone(), ui.as_weak(), picker.clone(), restart.clone());
        move || {
            if ctl.borrow().setup_action().is_some() {
                if let Some(ui) = weak.upgrade() {
                    let _ = ui.show();
                    ui.invoke_navigate(0);
                    open_picker(&ui, &picker, &ctl, &restart);
                }
                return;
            }
            ctl.borrow_mut().toggle()
        }
    };
    ui.on_sweep_toggle({
        let (ctl, weak) = (ctl.clone(), ui.as_weak());
        move |i| {
            let i = i.max(0) as usize;
            ctl.borrow_mut().sweep_toggle(i);
            // show the tick at once (the next tick rebuilds the list from the same state)
            if let Some(ui) = weak.upgrade() {
                let rows = ui.get_sweep_rows();
                if let Some(mut r) = rows.row_data(i) {
                    r.checked = !r.checked;
                    let unsaved = ctl.borrow().sweep.as_ref().and_then(|s| s.extras.get(i)).is_some_and(|x| x.unsaved);
                    r.unsaved = r.checked && unsaved;
                    rows.set_row_data(i, r);
                }
                // the button's cost and the live RAM line follow the tick at once
                let c = ctl.borrow();
                if let Some(sw) = &c.sweep {
                    let (go, go_on, live) = sw.live();
                    ui.set_sweep_go_label(go.into());
                    ui.set_sweep_go_enabled(go_on);
                    let (live, warn) = live.unwrap_or_default();
                    ui.set_sweep_live(live.into());
                    ui.set_sweep_live_warn(warn);
                    set_apps_total(&ui, sw);
                }
            }
        }
    });
    let drop_sweep = |ui: &AppWindow, ctl: &RefCell<EngineCtl>| {
        if ctl.borrow().sweep.is_none() {
            ui.set_sweep_open(false);
            if ui.global::<ModelsData>().get_apps().row_count() > 0 {
                ui.global::<ModelsData>().set_apps(ModelRc::default());
            }
        }
    };
    ui.on_sweep_go({
        let (ctl, weak) = (ctl.clone(), ui.as_weak());
        move || {
            if let Some(ui) = weak.upgrade() {
                ctl.borrow_mut().reopen_after = ui.get_reopen_after();
                ctl.borrow_mut().sweep_go();
                drop_sweep(&ui, &ctl);
            } else {
                ctl.borrow_mut().sweep_go();
            }
        }
    });
    ui.on_sweep_skip({
        let (ctl, weak) = (ctl.clone(), ui.as_weak());
        move || {
            ctl.borrow_mut().sweep_skip();
            if let Some(ui) = weak.upgrade() {
                drop_sweep(&ui, &ctl);
            }
        }
    });
    ui.on_sweep_cancel({
        let (ctl, weak) = (ctl.clone(), ui.as_weak());
        move || {
            ctl.borrow_mut().sweep_cancel();
            if let Some(ui) = weak.upgrade() {
                drop_sweep(&ui, &ctl);
            }
        }
    });
    ui.on_toggle_engine({
        let toggle = toggle.clone();
        move || toggle()
    });
    ui.on_ask_chosen({
        let (ctl, weak) = (ctl.clone(), ui.as_weak());
        move |i| {
            let mut c = ctl.borrow_mut();
            // the answer goes to the question the user saw
            let drawn = weak.upgrade().map_or(0, |ui| ui.get_ask_kind());
            if drawn >= 2 {
                let asked = match drawn {
                    2 => engine_ctl::ExitKind::Off,
                    3 => engine_ctl::ExitKind::Loading,
                    _ => engine_ctl::ExitKind::Serving,
                };
                c.exit_decide(
                    match i {
                        0 => engine_ctl::Exit::Stop,
                        1 => engine_ctl::Exit::Leave,
                        _ => engine_ctl::Exit::Cancel,
                    },
                    asked,
                );
                return;
            }
            if drawn != 1 {
                return;
            }
            c.busy_decide(match i {
                0 => engine_ctl::Busy::WhenDone,
                1 => engine_ctl::Busy::Now,
                _ => engine_ctl::Busy::Keep,
            });
        }
    });
    ui.on_offer_clicked({
        let ctl = ctl.clone();
        move || ctl.borrow_mut().reopen_now()
    });
    ui.on_open_log({
        let ctl = ctl.clone();
        move || {
            let log = ctl.borrow().problem_log(); // a failed start's or a crashed run's own log
            if let Some(p) = log {
                let home = agent_start_system::engine_sys::data_dir();
                if !agent_start_system::open_log::open(std::path::Path::new(&p), &home) {
                    ctl.borrow_mut().note = Some(format!("Could not open {p}"));
                }
            }
        }
    });
    ui.on_pending_cancel({
        let ctl = ctl.clone();
        move || {
            let mut c = ctl.borrow_mut();
            // the line's Cancel: the waiting stop's, else the switch waiting for the start
            if c.queued_line().is_some() && c.pending_texts().is_none() {
                c.cancel_queued_switch();
            } else {
                c.cancel_pending_stop();
            }
        }
    });

    // the views: Models, History and Settings fill the same window (made on first open, kept), the model switcher
    // is a panel over Overview. Leaving Models while a delete runs waits for that delete, as its window did.
    let models: ModelsSlot = Rc::default();
    let history = Rc::new(history_ui::Pick::default());
    let settings: SettingsSlot = Rc::default();
    let pending_view = Rc::new(Cell::new(0i32));
    history_ui::setup(&ui, &history, &ctl);
    type NavCell = Rc<RefCell<Option<Rc<dyn Fn(i32)>>>>;
    let nav_cell: NavCell = Rc::default();
    let hooks = AppHooks {
        updates: updates.clone(),
        tray_on: tray_on.clone(),
        set_tray,
        hermes: hermes.clone(),
        ignore_low_ram: ignore_low_ram.clone(),
        restart: restart.clone(),
        open_history: {
            let nav_cell = nav_cell.clone();
            Rc::new(move || {
                let nav = nav_cell.borrow().clone();
                if let Some(nav) = nav {
                    nav(2);
                }
            })
        },
    };
    let navigate: Rc<dyn Fn(i32)> = {
        let weak = ui.as_weak();
        let (models, picker, history, settings) = (models.clone(), picker.clone(), history.clone(), settings.clone());
        let (ctl, hooks, pending, restart) = (ctl.clone(), hooks.clone(), pending_view.clone(), restart.clone());
        let run = run_fit.clone();
        Rc::new(move |to: i32| {
            let Some(ui) = weak.upgrade() else { return };
            let from = ui.get_view();
            if ui.get_picker_open() {
                if let Some((c, _)) = picker.borrow().as_ref() {
                    c.borrow_mut().stop_search();
                }
                ui.set_picker_open(false);
            }
            if from == 1 && to != 1 && !leave_models(&models) {
                pending.set(to); // a delete runs: the view goes once it answered
                return;
            }
            if from == 1 && to != 1 {
                restart.borrow_mut().leave();
            }
            match to {
                1 => open_models(&ui, &models, &ctl, &pending, &restart, &run),
                2 => {
                    ui.global::<HistoryData>().set_open_day(-1); // the list first
                    history_ui::draw(&ui, &history, &ctl.borrow())
                }
                3 => open_settings(&ui, &settings, &ctl, &hooks),
                _ => {}
            }
            ui.set_view(to);
            keep_on_screen_soon();
        })
    };
    *nav_cell.borrow_mut() = Some(navigate.clone());
    ui.on_navigate({
        let navigate = navigate.clone();
        move |to| navigate(to)
    });
    ui.on_open_picker({
        let (weak, picker, ctl, restart) = (ui.as_weak(), picker.clone(), ctl.clone(), restart.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                open_picker(&ui, &picker, &ctl, &restart);
                keep_on_screen_soon();
            }
        }
    });
    if flag("--open-history") {
        navigate(2); // review: the history without a click
    }
    if flag("--open-settings") {
        navigate(3); // review: Settings without a click
    }
    if flag("--open-models") {
        navigate(1); // review: Models without a click
    }
    if flag("--open-picker") {
        open_picker(&ui, &picker, &ctl, &restart); // review: the picker without a click
    }

    // the model submenu's rows: menu id -> model key, and what the submenu shows now
    let tray_pick: Rc<RefCell<std::collections::HashMap<MenuId, String>>> = Rc::default();
    let tray_state: Rc<RefCell<tray_models::TrayModels>> = Rc::default();

    // tray events (polled on the UI thread: the tray lives on it)
    let tray_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let (open_id, toggle_id, quit_id) = (open_item.id().clone(), toggle_item.id().clone(), quit_item.id().clone());
        let toggle = toggle.clone();
        let (tray_pick, tray_state, ctl_t, restart_t) =
            (tray_pick.clone(), tray_state.clone(), ctl.clone(), restart.clone());
        let (tray_r, tray_on_r) = (tray.clone(), tray_on.clone());
        let mut readd = Readd::default();
        if tray_on.get() {
            readd.start(Instant::now(), 5.0); // not in the shell 5 s after the start (Explorer not up at login)?
        }
        tray_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            while let Ok(req) = session_rx.try_recv() {
                use agent_start_system::session::SessionEvent;
                match req {
                    SessionReq::EndSession(final_, done) => {
                        let mut c = ctl_t.borrow_mut();
                        c.session_save(); // usage history; nothing is asked, nothing stopped
                        let _ = done.send(());
                        // final: exit quietly (Windows ends the engine itself) - not while the user chooses apps or
                        // an update installs (the session end takes the app down anyway)
                        if final_ && c.sweep.is_none() && !c.update_installing.get() {
                            let _ = slint::quit_event_loop();
                        }
                    }
                    SessionReq::Event(SessionEvent::Close) => {
                        let _ = slint::quit_event_loop();
                    }
                    SessionReq::Event(SessionEvent::TaskbarCreated) => readd.start(Instant::now(), READD_INTERVAL_S),
                }
            }
            if let Some(t) = tray_r.as_ref().as_ref()
                && tray_on_r.get()
            {
                let (again, lost) = readd.step(Instant::now(), t.rect().is_some());
                if again {
                    agent_start_system::session::readd_tray_icon(t.window_handle() as isize);
                }
                if lost && let Some(ui) = weak.upgrade() {
                    let _ = ui.show(); // the tray is no way back to a hidden window now
                    ui.window().set_minimized(false);
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == open_id {
                    if let Some(ui) = weak.upgrade() {
                        let _ = ui.show();
                        keep_on_screen_soon(); // a monitor may have gone while the window was hidden
                    }
                } else if ev.id == toggle_id {
                    toggle();
                } else if ev.id == quit_id {
                    ctl_t.borrow_mut().request_exit(); // asks about a running engine first (main.quit_app)
                } else if let Some(key) = tray_pick.borrow().get(&ev.id).cloned() {
                    // tray_switch: the window comes forward, then the picker's own switch path
                    if let Some(ui) = weak.upgrade() {
                        let _ = ui.show();
                    }
                    tray_model_pick(&ctl_t, &restart_t, &tray_state.borrow(), &key);
                }
            }
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click { button: MouseButton::Left, .. } = ev
                    && let Some(ui) = weak.upgrade()
                {
                    let _ = ui.show();
                    keep_on_screen_soon();
                }
            }
        });
    }

    // the configured model's label (the engine block's name while it is off), read again with the tray's list
    let cur_model: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(
        picker_ctl::tray_list(&agent_start_system::engine_sys::data_dir().join("config.json")).1,
    ));
    // what the tray shows, worked out with the window's status once a second
    let tray_look: Rc<RefCell<TrayLook>> = Rc::default();
    // the once-a-second refresh: real RAM and the engine's state
    let mut tick = {
        let tray_look_t = tray_look.clone();
        let weak = ui.as_weak();
        let cur_model = cur_model.clone();
        let ctl = ctl.clone();
        let ignore_low_ram = ignore_low_ram.clone();
        let mut last_scan_ask: Option<Instant> = None;
        // the RAM list across a start or stop: the count of settled ones, when the last settled, the state seen
        // last tick (core::breakdowns::scan_due / current_scan)
        let mut scan_gen: u64 = 0;
        let mut settled_at: Option<Instant> = None;
        let mut seen_ui: Option<Ui> = None;
        let clock = Instant::now();
        // the Context section's last figure, kept across polls while the engine serves
        let mut ctx_keep = breakdowns::ContextKeep::default();
        // the frame's colours were applied to this window in this theme
        let mut frame_done: Option<(isize, bool)> = None;
        let updates = updates.clone();
        let settings = settings.clone();
        let models = models.clone();
        let mut tray_trim = TrayTrim::default();
        let mut app_names = AppNames::default();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            // closed to the tray (or minimised): the window's pages go back to Windows once it has been out of
            // sight a moment, and again now and then while it stays hidden (the tick touches a few); they come back
            // from the standby list when the window is shown again
            if tray_trim.step(Instant::now(), ui.window().is_visible() && !ui.window().is_minimized()) {
                agent_start_system::trim_own_working_set();
            }
            // the Models view on screen follows the engine (its state, an engine switch) once a second
            follow_restart(&restart, &ctl); // also while another view is open
            if ui.get_view() == 1
                && let Some((mc, _)) = models.borrow().as_ref()
            {
                draw_models(&ui, &mc.borrow(), &ctl.borrow(), &restart, &run_fit);
            }
            // Windows' "Animation effects" off: state changes without motion (read again each second: it is live)
            ui.global::<Theme>().set_motion(agent_start_system::ui_prefs::animations_on());
            // the Windows frame in the theme's colours (again when the theme changes); no maximise button
            if ui.window().is_visible()
                && let Some(hwnd) = agent_start_system::singleton::own_window("Agent Start")
            {
                let dark = ui.global::<Theme>().get_dark();
                if frame_done != Some((hwnd, dark)) {
                    style_frame(&ui, hwnd);
                    frame_done = Some((hwnd, dark));
                } else {
                    agent_start_system::ui_prefs::no_maximize(hwnd);
                }
            }
            // a start or a stop settled (on, or off): scans read before it are out of date
            {
                let now_ui = ctl.borrow().ui;
                if seen_ui.is_some_and(|u| u != now_ui) && matches!(now_ui, Ui::Serving | Ui::Idle) {
                    scan_gen += 1;
                    settled_at = Some(Instant::now());
                }
                seen_ui = Some(now_ui);
            }
            // ask for a breakdown scan only while the window is on screen: every SCAN_S, and right after a settle
            let secs = |t: Instant| t.duration_since(clock).as_secs_f64();
            if ui.window().is_visible() && !ui.window().is_minimized()
                && breakdowns::scan_due(secs(Instant::now()), last_scan_ask.map(secs), settled_at.map(secs))
            {
                last_scan_ask = Some(Instant::now());
                let _ = ram_tx.send(scan_gen);
            }
            let mut c = ctl.borrow_mut();
            // the "Reply finished" toast is for a window hidden or behind another one
            c.window_front = ui.window().is_visible()
                && !ui.window().is_minimized()
                && agent_start_system::singleton::own_window("Agent Start")
                    .is_some_and(agent_start_system::singleton::is_foreground);
            c.drain();
            {
                // Hermes' split: read while the window is on screen and the engine serves, at most every POLL_S, not
                // while a reply is read or written (its transcript moves; each read would rebuild Hermes' prompt)
                let shown = ui.window().is_visible() && !ui.window().is_minimized();
                let replying = c.metrics.activity().is_some_and(|a| matches!(a.kind, "reading" | "generating"));
                hermes.borrow_mut().tick(Instant::now(), shown, c.ui == Ui::Serving, replying);
            }
            if ui.window().is_visible() && !ui.window().is_minimized() {
                c.request_preview(); // while off: what Turn on would close (read-only, at most every 15 s)
            }
            if std::mem::take(&mut c.quit_req) {
                let _ = slint::quit_event_loop(); // Exit: the engine is off, or the user chose to leave it running
            }
            let mut show_overview = false;
            if std::mem::take(&mut c.show_window_req) {
                show_overview = c.exit_ask && ui.get_view() != 0;
                ui.window().set_minimized(false); // a second start finds the window minimised: it comes back
                let _ = ui.show(); // the controller asked for the window (an old toast's button, a question)
                agent_start_system::singleton::bring_forward("Agent Start");
                keep_on_screen_soon();
            }
            let name = c.name.clone();
            // the engine block: the model's name, the state word and its tone, the muted rest of the status line
            let model = match c.ui {
                Ui::Serving => c.model.clone().or_else(|| c.metrics.model.clone()),
                _ => c.model.clone().filter(|_| !c.is_idle()),
            }
            .or_else(|| cur_model.borrow().clone())
            .map(|m| model_title(&m))
            .unwrap_or_else(|| name.clone());
            ui.set_model_name(short(&model, 40).into());
            let mut warning = String::new();
            let ignored = ignore_low_ram.get();
            let load = c.load_view().map(|mut l| {
                low_ram::load(&mut l.label, &mut l.line, &mut l.warn, ignored);
                l
            });
            let slow = c.low_ram_line(); // "Reading from SSD (slower) · ~3.2 GB short": in Memory's open list
            match &load {
                Some(l) => {
                    ui.set_load_frac(l.frac);
                    // the phase leads the line under the bar ("experts into RAM · about 45 GB · usually 1:05"):
                    // the block's corner has room for the engine and the time only
                    let phase = l.label.strip_prefix("Loading ").unwrap_or(&l.label);
                    let line = [phase, l.line.as_str()].iter().filter(|s| !s.is_empty()).copied()
                        .collect::<Vec<_>>().join(" · ");
                    ui.set_load_line(line.into());
                    ui.set_load_warn(l.warn);
                }
                None => ui.set_load_frac(-1.0),
            }
            let (title, tone, mut detail) = match c.ui {
                Ui::Idle if c.setup_action().is_some() => ("Not set up", 0, format!("· {name}")),
                Ui::Idle => ("Off", 0, format!("· {name}")),
                // the phase and the time so far ("· Loading experts into RAM · 0:42")
                Ui::Starting(_) if load.is_some() => {
                    let l = load.as_ref().expect("matched");
                    // "Loading experts into RAM" after the state word "Loading": "· experts into RAM · 0:42"
                    let phase = l.label.strip_prefix("Loading ").unwrap_or(&l.label);
                    ("Loading", 2, format!("· {phase} · {}", l.elapsed))
                }
                Ui::Starting(t0) => ("Loading", 2, format!("· {name} · {} s", t0.elapsed().as_secs())),
                // adopted mid-load, or unloaded: the supervisor says no model is loaded yet
                Ui::Serving if c.still_loading() => ("Loading", 2, "· Still loading the model".to_string()),
                Ui::Serving => match c.metrics.activity() {
                    Some(act) => {
                        let (s, _d, _frac) = activity_texts(&act, &short(&model, 28));
                        let t = match act.kind {
                            "reading" => "Reading prompt",
                            "generating" => "Generating",
                            _ => "Queued",
                        };
                        (t, if act.kind == "queued" { 2 } else { 1 }, format!("· {s}"))
                    }
                    // Strata's slower Low-RAM mode: an amber dot and its name; Memory's open list says why
                    None if slow.is_some() && !ignored => ("Serving", 2, "· Low-RAM mode".to_string()),
                    // a launcher saved while it runs waits for the next start
                    None if c.applies_next.is_some() => {
                        ("Serving", 1, format!("· {} applies next start", short(c.applies_next.as_deref().unwrap_or(""), 28)))
                    }
                    // the model is idle, but the agent runs a tool and comes back with its result
                    None if c.tool_running().is_some() => {
                        ("Serving", 1, format!("· Agent running {}", short(c.tool_running().unwrap_or_default(), 20)))
                    }
                    None => {
                        let up = c.ready_at.map(|t| format!(" · {}", uptime(t.elapsed().as_secs() / 60)));
                        ("Serving", 1, format!("· {name}{}", up.unwrap_or_default()))
                    }
                },
                Ui::Stopping => ("Stopping", 2, format!("· {name}")),
                Ui::Preparing => {
                    let s = if c.sweep.is_some() { "· choose apps to close" } else { "· checking open apps" };
                    ("Preparing", 2, s.to_string())
                }
            };
            if c.gpu_fit_loading() {
                // the GPU-fit pre-check: this start will not fully fit on the graphics card
                warning = fit_probe::GPU_FIT_LOADING.to_string();
            }
            if c.gpu_fit_slow() {
                // the live GPU-fit check: generating with the card full and the engine busy on the CPU
                warning = fit_probe::GPU_FIT_SERVING.to_string();
            }
            // the block keeps a short status; the full text goes to the wrapped line under it
            let (mut title, mut tone) = (title, tone);
            let (message, is_error) = if let Some(e) = &c.setup_error {
                (title, tone, detail) = ("Can't turn on", 3, format!("· {name}"));
                (e.clone(), true)
            } else if demo_message {
                (title, tone, detail) = ("Can't turn on", 3, format!("· {name}"));
                ("This build cannot apply the context / vision choice saved for this model yet · start it from the \
                  Python app, or clear the choice in Settings".to_string(), true)
            } else if let Some(cr) = c.crashed.as_ref().filter(|_| c.ui == Ui::Idle) {
                // the engine stopped by itself: the run log's telling lines under it, Restart as the main button
                let code = agent_start_core::crash_note::code_text(cr.code);
                (title, tone, detail) = ("Stopped unexpectedly", 3, format!("· {code}"));
                // the code is in the status line: the log's "(code 3221225477)" is not said again
                let lines: Vec<String> = cr.lines.iter().map(|l| agent_start_core::crash_note::without_code(l, cr.code)).collect();
                (lines.join("\n"), true)
            } else if let Some((why, _)) = c.failed.as_ref().filter(|_| c.ui == Ui::Idle) {
                (title, tone, detail) = ("Can't turn on", 3, format!("· {name}"));
                (why.clone(), true)
            } else if let Some(n) = &c.note {
                (restart::note(n.clone(), cur_model.borrow().as_deref()), false)
            } else {
                (String::new(), false)
            };
            let closed_now = c.closed_row();
            let message = loose_line(message, closed_now.as_ref().map(|r| r.0.as_str()), is_error);
            let message = if is_error { message } else { low_ram::start_note(message, c.ui == Ui::Serving, ignored) };
            show_message(&ui, &message);
            // a failed start: its own log opens from the line under it
            let has_log = c.problem_log().is_some();
            let (why, fix) = c.slow_why();
            ui.set_slow_line(slow.unwrap_or_default().into());
            ui.set_slow_why(why.unwrap_or_default().into());
            ui.set_slow_fix(fix.unwrap_or_default().into());
            // the Apps section while off: what Turn on would close, what the last turn-off closed (Reopen)
            let closed = c.closed_row();
            ui.set_apps_closed_text(closed.as_ref().map(|r| r.0.clone()).unwrap_or_default().into());
            ui.set_apps_can_reopen(closed.as_ref().is_some_and(|r| r.1));
            // (what Turn on would close is not shown: the close-apps list opens at Turn on whenever it will close
            // apps; the preview scan still runs for the fit badge's figures)
            ui.set_message_link(if has_log { "Open log" } else { "" }.into());
            // a downloaded update starts its installer only at a quiet moment: no start, stop or app sweep under
            // way, no Browse… dialog waiting for an answer, no model download / delete / delete question in the
            // models window (else the next tick, a second later, tries again)
            let dialog_open = settings.borrow().as_ref().is_some_and(|(cc, _)| cc.borrow().browse.is_some());
            let models_busy = models.borrow().as_ref().is_some_and(|(mc, _)| mc.borrow().holds_exit());
            let quiet = matches!(c.ui, Ui::Idle | Ui::Serving) && c.sweep.is_none() && !dialog_open && !models_busy;
            {
                let mut u = updates.borrow_mut();
                ui.set_update_note(u.tick(quiet).into());
                ui.set_update_asking(u.action() == update_ctl::UpdateAction::Confirm);
                if let Some(n) = u.take_start_note() {
                    c.note = Some(n); // the previous run's update: "Updated to X" / "did not install"
                }
                ui.set_update_action(
                    match u.action() {
                        update_ctl::UpdateAction::Install => "Install",
                        update_ctl::UpdateAction::Cancel => "Cancel",
                        update_ctl::UpdateAction::Confirm => "Install",
                        update_ctl::UpdateAction::None => "",
                    }
                    .into(),
                );
            }
            ui.set_message_is_error(is_error);
            show_warning(&ui, &warning);
            ui.set_state_title(title.into());
            ui.set_state_tone(tone);
            let ctx = context_figures(&c, &mut ctx_keep, &hermes.borrow());
            {
                let ctx = ctx.as_ref().map(|f| f.number.as_str());
                let (toggle, enabled) = tray_toggle(&c);
                *tray_look_t.borrow_mut() = TrayLook { tone, tip: tray_tip(title, &detail, ctx), toggle, enabled };
            }
            // the block's top-right corner: the engine, then the one short fact ("Strata · up 2h 14m"); while
            // loading the time alone (the phase is on the line under the bar)
            let corner = match (&c.ui, &load) {
                (Ui::Starting(_), Some(l)) => format!("{name} · {}", l.elapsed),
                _ => engine_corner(&name, &detail),
            };
            ui.set_status_detail(corner.into());
            ui.set_serving(c.ui == Ui::Serving);
            match ctx {
                Some(f) => {
                    ui.set_ctx_shown(true);
                    ui.set_ctx_number(f.number.into());
                    ui.set_ctx_note(f.note.into());
                    ui.set_ctx_tone(f.tone);
                    breakdown_view::show_context(&ui, &f.view);
                }
                None => ui.set_ctx_shown(false),
            }
            ui.set_busy(matches!(c.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing));
            // while it stops the button is a greyed "Stopping…"; the Engine page of Settings waits while it starts
            // or stops (the rest of Settings stays open); three failed polls in a row: "Metrics unavailable"
            ui.set_stopping(c.ui == Ui::Stopping);
            ui.global::<SettingsData>().set_engine_locked(engine_settings_locked(&c));
            ui.set_metrics_down(c.ui == Ui::Serving && c.metrics_fails >= METRICS_FAILS_SHOWN);
            // a stop waiting for the reply: its line, and the button stops now
            let current = cur_model.borrow().clone();
            let pending = restart::pending(&c, current.as_deref());
            // or a model picked while it starts: "Switching to X when ready · Cancel" (the start goes on)
            let line = pending.as_ref().map(|p| p.0.clone()).or_else(|| c.queued_line());
            ui.set_pending_line(line.unwrap_or_default().into());
            let restart = c.crashed.as_ref().filter(|_| c.ui == Ui::Idle).map(|_| "Restart");
            ui.set_main_label(pending.map(|p| p.1).or(c.setup_action()).or(restart).unwrap_or_default().into());
            // the busy question, in place (busy_dialog.py)
            let ask = c.busy_ask.as_ref().map(|act| {
                let same = |l: &str| restart::same_model(l, current.as_deref());
                let (verb, what) = match act {
                    engine_ctl::StopAct::Off => ("Turn off", String::new()),
                    engine_ctl::StopAct::Switch(_, label) if same(label) => ("Restart", String::new()),
                    engine_ctl::StopAct::Switch(_, label) => ("Switch", format!(" to {}", short(&model_title(label), 30))),
                    engine_ctl::StopAct::Engine(_, n) => ("Switch", format!(" to {n}")),
                };
                Ask {
                    title: format!("{name} is busy"),
                    // what it is doing is the status line above: the question says only what stopping costs
                    line: String::new(),
                    note: match (c.tool_running().is_some(), what.is_empty()) {
                        (agent, _) if verb == "Restart" => format!(
                            "Your changes need a restart. Restarting now {}.",
                            if agent { "interrupts the agent's work" } else { "cuts this reply off" }
                        ),
                        (true, true) => "Stopping now interrupts the agent's work.".to_string(),
                        (true, false) => format!("Switching{what} now interrupts the agent's work."),
                        (false, true) => "Stopping now cuts this reply off.".to_string(),
                        (false, false) => format!("Switching{what} now cuts this reply off."),
                    },
                    a: format!("{verb} when it's done"),
                    b: format!("{verb} now"),
                    b_danger: true,
                    c: "Keep running".into(),
                }
            });
            // the exit question comes first: it is what the user asked last
            let kind = c.exit_kind();
            ui.set_ask_kind(if c.exit_ask {
                match kind {
                    engine_ctl::ExitKind::Off => 2,
                    engine_ctl::ExitKind::Loading => 3,
                    engine_ctl::ExitKind::Serving => 4,
                }
            } else if ask.is_some() {
                1
            } else {
                0
            });
            let ask = if c.exit_ask {
                Some(if kind == engine_ctl::ExitKind::Off {
                    // off meanwhile (a game, the engine ended): the question stays until it is answered
                    Ask {
                        title: "Exit Agent Start?".into(),
                        line: String::new(),
                        note: format!("{name} is off now."),
                        a: "Exit".into(),
                        b: String::new(),
                        b_danger: false,
                        c: "Cancel".into(),
                    }
                } else if kind == engine_ctl::ExitKind::Serving {
                    Ask {
                        title: format!("Turn {name} off before exit?"),
                        line: String::new(),
                        note: format!("Exit can leave {name} running: it keeps its memory until you turn it off."),
                        a: "Turn off and exit".into(),
                        b: format!("Exit, keep {name} on"),
                        b_danger: false,
                        c: "Cancel".into(),
                    }
                } else {
                    Ask {
                        title: "Cancel the start and exit?".into(),
                        line: String::new(),
                        note: format!("{name} is starting. The apps closed for it are opened again."),
                        a: "Cancel start and exit".into(),
                        b: String::new(),
                        b_danger: false,
                        c: "Keep starting".into(),
                    }
                })
            } else {
                ask
            };
            show_ask(&ui, ask);
            // the sweep list (open while the user chooses)
            match &c.sweep {
                Some(sw) => {
                    if !ui.get_sweep_open() {
                        let _ = ui.show(); // the choice needs the window (also after Turn on from the tray)
                        ui.set_reopen_after(c.reopen_after);
                    }
                    // the apps' names as people write them, read from their exes once, off this thread
                    app_names.want(sw.extras.iter().map(|x| x.exe.as_str()));
                    let rows: Vec<SweepRow> = sw
                        .rows
                        .iter()
                        .enumerate()
                        .map(|(i, (_, _, n, mb, on))| {
                            let x = sw.extras.get(i);
                            SweepRow {
                                name: short(&app_names.name(x.map_or("", |x| x.exe.as_str()), n), 30).into(),
                                ram: format!("{:.1} GB", mb / 1024.0).into(),
                                vram: sweep_gb(x.and_then(|x| x.vram_mb)).into(),
                                checked: *on,
                                // the force-close warning only under a ticked app with windows
                                unsaved: *on && x.is_some_and(|x| x.unsaved),
                            }
                        })
                        .collect();
                    let (go, go_on, live) = sw.live();
                    ui.set_sweep_go_label(go.into());
                    ui.set_sweep_go_enabled(go_on);
                    let (live, warn) = live.unwrap_or_default();
                    ui.set_sweep_live(live.into());
                    ui.set_sweep_live_warn(warn);
                    let rows = ModelRc::new(VecModel::from(rows));
                    ui.global::<ModelsData>().set_apps(rows.clone()); // one list: a tick shows in both places
                    set_apps_total(&ui, sw);
                    ui.set_sweep_rows(rows);
                    ui.set_sweep_open(true);
                }
                None => {
                    ui.set_sweep_open(false);
                    if ui.global::<ModelsData>().get_apps().row_count() > 0 {
                        ui.global::<ModelsData>().set_apps(ModelRc::default());
                    }
                }
            }

            if let Some(m) = mem.status() {
                // in use = engine + apps; the engine's share is its processes' working sets
                let used = (m.total_mb - m.avail_mb).max(0.0);
                let engine = c.engine_mb.min(used);
                let apps = (used - engine).max(0.0);
                let num = |mb: f64| format!("{:.1} GB", mb / 1024.0);
                // the headline is what is in use of the whole; the legend says what is free, in the same unit
                ui.set_mem_number(breakdowns::used_of_total(used, m.total_mb, true).into());
                ui.set_mem_engine((engine / m.total_mb) as f32);
                ui.set_mem_apps((apps / m.total_mb) as f32);
                // the engine's entry only while it holds memory (off: Apps and Free alone)
                ui.set_legend_engine(if engine > 0.0 { format!("{name} {}", num(engine)) } else { String::new() }.into());
                ui.set_legend_apps(format!("Apps {}", num(apps)).into());
                ui.set_legend_free(format!("Free {}", num(m.avail_mb)).into());
                // off or preparing a start: the model drawn on the bar after the apps, as wide as its need (Strata's
                // arena, from its log), outlined; short or maybe the SSD in the warn colour. The legend's Free stays
                // what is free now. Unknown: nothing drawn
                use agent_start_core::fit_badge::Fit;
                let fit = c.fit_badge();
                let need = c.need_mb.filter(|_| matches!(c.ui, Ui::Idle | Ui::Preparing));
                match breakdowns::model_bar(need, m.total_mb, m.avail_mb, fit.as_ref()) {
                    Some(b) => {
                        ui.set_model_start(b.start as f32);
                        ui.set_model_width(b.width as f32);
                        ui.set_model_warn(b.warn);
                        ui.set_model_legend(b.legend.into());
                        ui.set_model_legend_short(b.legend_short.into());
                        // while the pointer is on the model: what it would leave free
                        // (short: nothing would be left, and the model's own words say so)
                        // (fits only: short or the SSD keep Free as it is, so the line keeps its room)
                        let after = if b.warn { String::new() } else { format!("Free after {}", num(b.free_after_mb)) };
                        ui.set_legend_free_after(after.into());
                    }
                    None => ui.set_model_width(-1.0),
                }
                // under the engine block when Memory is folded away: only a model that does not fit says so
                let short = match fit.as_ref().filter(|_| !ignored) {
                    Some(f @ Fit::Short(_)) => format!("{} of RAM", f.word()),
                    Some(Fit::Ssd | Fit::Maybe) => "May read from SSD".to_string(),
                    _ => String::new(),
                };
                ui.set_fit_line(short.into());
                ui.set_fit_tone(1);
            }
            // the coloured bars, redrawn only while the window is on screen (the scans behind them run only then)
            if ui.window().is_visible() && !ui.window().is_minimized() {
                let m = mem.status().map(|m| (m.total_mb, m.avail_mb));
                let scan = ram_scan.lock().unwrap();
                let scan = breakdowns::current_scan(scan.as_ref(), scan_gen);
                // the engine's slice while it starts, runs or stops; off: none (its memory is free in the live figure)
                let engine = (c.ui != Ui::Idle).then_some(c.engine_mb);
                breakdown_view::show_ram(&ui, m, engine, &name, scan);
                let serving = c.ui == Ui::Serving;
                let (cache_gib, reserve_mib) = c.vram_parts();
                let card = *c.vram_now.lock().unwrap();
                let v = card.map(|(_, used_mb, total_mb)| VramInputs {
                    total_mb,
                    used_mb,
                    gpu: gpu_use.lock().unwrap().clone(),
                    cache_gib,
                    reserve_mib,
                    engine_on: serving,
                    engine_name: name.clone(),
                });
                breakdown_view::show_vram(&ui, v.as_ref());
            }

            // the speed graphs: one bar per finished request (newest last); the value is the live speed while a
            // request runs, else the last request's
            let live = c.ui == Ui::Serving;
            let (bars, value) = speed_bars(&c.metrics.decode_series(), if live { c.metrics.live_decode } else { None });
            ui.set_decode(ModelRc::new(VecModel::from(bars)));
            ui.set_decode_value(value.into());
            let (bars, value) = speed_bars(&c.metrics.prompt_series(), if live { c.metrics.live_prompt } else { None });
            ui.set_prompt(ModelRc::new(VecModel::from(bars)));
            ui.set_prompt_value(value.into());
            let (bars, value) = first_token_bars(&c.metrics.first_token_series());
            ui.set_first_token(ModelRc::new(VecModel::from(bars)));
            ui.set_first_token_value(value.into());
            drop(c);
            if show_overview {
                ui.invoke_navigate(0); // exit question lives on Overview
            }
        }
    };
    tick();
    let data_timer = Timer::default();

    // Debug builds only (compiled out of release): AGENT_START_REVIEW_CYCLE=1 with AGENT_START_HOME set presses Turn
    // on, waits for Ready, then presses Turn off, and writes each state to <home>\review_cycle.txt. For checking the
    // window against a fake engine in a test folder; it never runs against the real data folder.
    #[cfg(debug_assertions)]
    let _review = review_cycle(ctl.clone());

    data_timer.start(TimerMode::Repeated, Duration::from_secs(1), tick);

    // keep the tray's icon and menu text in step with the state
    let tray_sync = Timer::default();
    {
        let ctl = ctl.clone();
        let mut last: Option<TrayLook> = None;
        let cfg_path = agent_start_system::engine_sys::data_dir().join("config.json");
        // the model list is read again when config.json changes and at least every LIST_S (new launcher files)
        type Stamp = (Option<std::time::SystemTime>, Option<std::time::SystemTime>);
        type Listed = (Stamp, Instant, Vec<(String, String)>, Option<String>);
        let mut list: Option<Listed> = None;
        let mut models_dir: Option<std::path::PathBuf> = None;
        let mut sub_shown = false;
        tray_sync.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            const LIST_S: u64 = 30;
            // config.json changed, or the models folder did (a download finished, a model was deleted: main's
            // _models_changed), or LIST_S passed: the list is read again
            let modified = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let mtime = (modified(&cfg_path), models_dir.as_deref().and_then(modified));
            if list.as_ref().is_none_or(|(m, at, ..)| *m != mtime || at.elapsed().as_secs() >= LIST_S) {
                let (items, cur) = picker_ctl::tray_list(&cfg_path);
                models_dir = Some(std::path::PathBuf::from(settings_ctl::models_folder(ctl.borrow().cfg())))
                    .filter(|p| !p.as_os_str().is_empty());
                let mtime = (modified(&cfg_path), models_dir.as_deref().and_then(modified));
                list = Some((mtime, Instant::now(), items, cur));
            }
            let (_, _, items, cur) = list.as_ref().expect("read above");
            if *cur_model.borrow() != *cur {
                cur_model.borrow_mut().clone_from(cur);
            }
            let enabled = {
                let c = ctl.borrow();
                matches!(c.ui, Ui::Idle | Ui::Serving) && c.sweep.is_none() && !c.update_installing.get()
            };
            let want = tray_models::TrayModels::new(items.clone(), cur.clone(), enabled);
            if *tray_state.borrow() != want {
                while models_sub.remove_at(0).is_some() {}
                let mut ids = std::collections::HashMap::new();
                for (label, key, on, checked) in want.rows() {
                    let item = CheckMenuItem::new(label.replace('&', "&&"), on, checked, None);
                    ids.insert(item.id().clone(), key);
                    let _ = models_sub.append(&item);
                }
                if want.shown() != sub_shown {
                    sub_shown = want.shown();
                    let _ = if sub_shown { tray_menu.insert(&models_sub, 2) } else { tray_menu.remove(&models_sub) };
                }
                *tray_pick.borrow_mut() = ids;
                *tray_state.borrow_mut() = want;
            }
            let look = tray_look.borrow().clone();
            if last.as_ref() != Some(&look) {
                if let Some(t) = tray.as_ref() {
                    if last.as_ref().is_none_or(|l| l.tone != look.tone) {
                        let _ = t.set_icon(Some(tray_icon_image(look.tone)));
                    }
                    let _ = t.set_tooltip(Some(look.tip.as_str()));
                }
                toggle_item.set_text(&look.toggle);
                toggle_item.set_enabled(look.enabled);
                last = Some(look);
            }
        });
    }

    // --tray (Start with Windows): start hidden in the tray; with the tray switched off, start minimised instead
    // (there would be no way back to a hidden window), as in Python
    if !tray_start || !tray_on.get() {
        ui.show()?;
        if tray_start {
            ui.window().set_minimized(true);
        }
    }
    refresh_autostart();
    keep_on_screen_soon(); // the expanded look saved last time may not fit below where Windows put the window
    let res = slint::run_event_loop_until_quit();
    ctl.borrow_mut().final_flush(); // the last minute of serving time and energy into usage.json
    res
}

/// When to hand the hidden window's pages back (smaller in the tray): TRIM_AFTER_S after it went out of sight,
/// then every TRIM_EVERY_S while it stays hidden; never while it is on screen.
#[derive(Default)]
struct TrayTrim {
    hidden_since: Option<Instant>,
    trimmed_at: Option<Instant>,
}

const TRIM_AFTER_S: f64 = 1.5;
const TRIM_EVERY_S: f64 = 120.0;

impl TrayTrim {
    fn step(&mut self, now: Instant, shown: bool) -> bool {
        if shown {
            *self = Self::default();
            return false;
        }
        let since = *self.hidden_since.get_or_insert(now);
        if (now - since).as_secs_f64() < TRIM_AFTER_S {
            return false;
        }
        let due = self.trimmed_at.is_none_or(|t| (now - t).as_secs_f64() >= TRIM_EVERY_S);
        if due {
            self.trimmed_at = Some(now);
        }
        due
    }
}

#[cfg(test)]
mod tray_trim_tests {
    use super::*;

    #[test]
    fn the_hidden_window_is_trimmed_after_a_moment_then_now_and_then() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut t = TrayTrim::default();
        assert!(!t.step(at(0.0), true), "on screen: never");
        assert!(!t.step(at(1.0), false), "just hidden: not yet");
        assert!(t.step(at(3.0), false), "a moment later: once");
        assert!(!t.step(at(4.0), false) && !t.step(at(100.0), false));
        assert!(t.step(at(124.0), false), "again while hidden");
        assert!(!t.step(at(125.0), true), "shown again");
        assert!(!t.step(at(126.0), false) && t.step(at(128.0), false), "hidden again: a fresh moment");
    }
}

#[cfg(test)]
mod models_view_tests {
    use super::*;

    #[test]
    fn a_gguf_says_its_precision() {
        assert_eq!(gguf_fact("Qwen3-30B-A3B-Q4_K_M.gguf").as_deref(), Some("4-bit (Q4_K_M)"));
        assert_eq!(gguf_fact("gemma-3-4b-it-Q8_0.gguf").as_deref(), Some("8-bit (Q8_0)"));
        assert_eq!(gguf_fact("model.IQ3_XXS.gguf").as_deref(), Some("3-bit (IQ3_XXS)"));
        assert_eq!(gguf_fact("x-BF16-00001-of-00002.gguf").as_deref(), Some("16-bit (BF16)"));
        assert_eq!(gguf_fact("mmproj-gemma-3-12b-f16.gguf").as_deref(), Some("pictures add-on"));
        assert_eq!(gguf_fact("Qwen3-30B-A3B.gguf"), None, "30B / A3B are sizes, not precisions");
    }
}

#[cfg(test)]
mod tray_tests {
    use super::*;

    #[test]
    fn the_tooltip_says_state_summary_and_context() {
        assert_eq!(tray_tip("Serving", "· Strata · up 2h 14m", Some("96K of 128K")),
                   "Agent Start · Serving · Strata · up 2h 14m · Context 96K of 128K");
        assert_eq!(tray_tip("Off", "", None), "Agent Start · Off");
        assert!(tray_tip("Serving", &"x".repeat(300), None).chars().count() <= 127, "Windows' limit");
    }

    #[test]
    fn the_icon_carries_the_states_dot() {
        let px = |rgba: &[u8], x: usize, y: usize| rgba[(y * TRAY_PX as usize + x) * 4..][..4].to_vec();
        assert_eq!(px(&tray_icon_rgba(1), 25, 7)[..3], [0x4f, 0xbf, 0x8a], "serving: green");
        assert_eq!(px(&tray_icon_rgba(2), 25, 7)[..3], [0xe0, 0xa8, 0x4a], "loading: amber");
        assert_eq!(px(&tray_icon_rgba(0), 0, 31)[3], 0, "the corner is transparent");
    }
}

#[cfg(test)]
mod loose_line_tests {
    use super::*;

    #[test]
    fn the_closed_card_takes_the_sweeps_line() {
        let card = Some("Brave was closed last time");
        // the owner's case: the start's sweep note under the card after a turn-off
        assert_eq!(loose_line("Closed Brave · freed 3.1 GB".into(), card, false), "");
        assert_eq!(loose_line("Freed 9.2 GB".into(), card, false), "");
        assert_eq!(loose_line("Brave was closed last time".into(), card, false), "");
        // no card: the line stays (while it serves, after a start that closed apps)
        assert_eq!(loose_line("Closed Brave · freed 3.1 GB".into(), None, false), "Closed Brave · freed 3.1 GB");
        // other notes and errors stay
        assert_eq!(loose_line("Strata is no longer running".into(), card, false), "Strata is no longer running");
        assert_eq!(loose_line("Closed port".into(), card, true), "Closed port");
    }
}

#[cfg(test)]
mod corner_tests {
    use super::engine_corner;

    #[test]
    fn the_corner_always_starts_with_the_engine() {
        assert_eq!(engine_corner("Strata", "· Strata"), "Strata");
        assert_eq!(engine_corner("Strata", "· Strata · up 2h 14m"), "Strata · up 2h 14m");
        assert_eq!(engine_corner("Strata", "· exit code 0xC0000005"), "Strata · exit code 0xC0000005");
        assert_eq!(engine_corner("llama.cpp", "· 312 tokens · 41 tok/s"), "llama.cpp · 312 tokens · 41 tok/s");
        assert_eq!(engine_corner("Strata", ""), "Strata");
        assert_eq!(engine_corner("Strata", "· Strata2 run"), "Strata · Strata2 run", "a prefix is not the name");
    }
}

#[cfg(test)]
mod readd_tests {
    use super::*;

    #[test]
    fn the_icon_is_re_added_until_it_is_there_then_reported_lost() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut r = Readd::default();
        assert_eq!(r.step(at(0.0), false), (false, false), "nothing runs before a TaskbarCreated");
        r.start(t0, READD_INTERVAL_S);
        assert_eq!(r.step(at(0.5), false), (false, false), "not before the first check");
        assert_eq!(r.step(at(1.0), false), (true, false), "missing: re-add");
        assert_eq!(r.step(at(1.5), false), (false, false), "once a second");
        assert_eq!(r.step(at(2.0), true), (false, false), "there: done");
        assert_eq!(r.step(at(9.0), false), (false, false), "and nothing after");
        r.start(t0, READD_INTERVAL_S);
        assert_eq!(r.step(at(60.0), false), (true, true), "a minute without: reported lost, once");
        assert_eq!(r.step(at(61.0), false), (false, false), "then every 30 s");
        assert_eq!(r.step(at(90.0), false), (true, false));
    }
}
