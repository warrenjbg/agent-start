//! The Overview view's 1-second refresh loop and display helpers: engine status, context/memory/VRAM readouts, speed
//! charts, in-place questions, and close-apps display names.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use agent_start_core::breakdowns::{self, VramInputs};
use agent_start_core::metrics_store::activity_texts;
use agent_start_core::ram_breakdown::RamScan;
use agent_start_core::text_util::{ContextLevel, context_level, short};
use agent_start_system::{Memory, WinMemory};
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::engine_ctl::{self, EngineCtl, Ui};
use crate::models_ui::{ModelsSlot, draw_models, follow_restart, set_apps_total};
use crate::settings_ui::{SettingsSlot, engine_settings_locked};
use crate::tray_ui::{TrayLook, TrayTrim, tray_tip, tray_toggle};
use crate::window_ui::{keep_on_screen_soon, show_message, show_warning, style_frame};
use crate::{
    AppWindow, ModelsData, SettingsData, SweepRow, Theme, breakdown_view, fit_probe, hermes_poll, low_ram, restart,
    run_fit, update_ctl,
};

/// main_view.METRICS_FAILS_SHOWN: failed polls in a row before the speeds say "Metrics unavailable".
const METRICS_FAILS_SHOWN: u32 = 3;
/// The speed rows show the last 7 requests.
const BARS: usize = 7;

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

/// The model's name for the engine block: the configured model's label (its first part, before " · ").
pub(crate) fn model_title(label: &str) -> String {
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

/// Shared handles read and updated by the 1-second Overview refresh tick.
pub(crate) struct TickCtx {
    pub(crate) weak: slint::Weak<AppWindow>,
    pub(crate) ctl: Rc<RefCell<EngineCtl>>,
    pub(crate) cur_model: Rc<RefCell<Option<String>>>,
    pub(crate) tray_look: Rc<RefCell<TrayLook>>,
    pub(crate) ignore_low_ram: Rc<Cell<bool>>,
    pub(crate) restart: Rc<RefCell<restart::Restart>>,
    pub(crate) run_fit: Rc<RefCell<run_fit::RunFit>>,
    pub(crate) updates: Rc<RefCell<update_ctl::UpdateCtl>>,
    pub(crate) settings: SettingsSlot,
    pub(crate) models: ModelsSlot,
    pub(crate) hermes: Rc<RefCell<hermes_poll::HermesCtx>>,
    pub(crate) ram_scan: Arc<Mutex<Option<(u64, RamScan)>>>,
    pub(crate) gpu_use: Arc<Mutex<Option<breakdowns::GpuUse>>>,
    pub(crate) ram_tx: mpsc::Sender<u64>,
    pub(crate) demo_message: bool,
}

/// Run the first Overview refresh immediately and start the 1-second repeated refresh timer.
pub(crate) fn start_tick(ctx: TickCtx) -> Timer {
    let TickCtx {
        weak,
        ctl,
        cur_model,
        tray_look,
        ignore_low_ram,
        restart,
        run_fit,
        updates,
        settings,
        models,
        hermes,
        ram_scan,
        gpu_use,
        ram_tx,
        demo_message,
    } = ctx;
    let mem = WinMemory;
    // the once-a-second refresh: real RAM and the engine's state
    let mut tick = {
        let tray_look_t = tray_look;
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
    data_timer.start(TimerMode::Repeated, Duration::from_secs(1), tick);
    data_timer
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
