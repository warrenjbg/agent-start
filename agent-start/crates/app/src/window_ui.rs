//! Window and OS helpers (frame styling, keep-on-screen, autostart refresh), background RAM/VRAM telemetry workers,
//! shared UI notice/slot setters, and Overview callback wiring.

use std::cell::RefCell;
use std::path::Path;
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use agent_start_core::breakdowns;
use agent_start_core::pyjson::PyValue;
use agent_start_core::ram_breakdown::RamScan;
use agent_start_core::vram_sampler::{self, VramSampler};
use agent_start_system::{Nvml, ProcessTable, WinProcessTable};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::engine_ctl::{self, EngineCtl, Ui};
use crate::models_ui::set_apps_total;
use crate::{AppWindow, ModelsData, Theme, panels, update_ctl};

/// The VRAM worker: one NVML reading every INTERVAL_S (5 minutes kept), each handed to the window through the event
/// loop. Without an NVIDIA driver the section says "Unavailable" and NVML is looked for again every RETRY_S.
pub(crate) fn start_vram_worker(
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

/// The breakdown worker: waits for a request (the window asks only while it is visible), reads the process table
/// once and books the engine's whole tree to it, the rest grouped by private working set (the RAM bar's apps), and
/// reads every process's dedicated memory on the card from the performance counters, split the same way (the VRAM
/// bar's engine and apps; None: not readable). The window reads both on its next tick. Idle (blocked) otherwise.
/// Each request carries the window's scan generation (the count of settled engine starts and stops); the scan is
/// kept with the newest one asked for.
pub(crate) fn start_ram_worker(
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

pub(crate) fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// The update line's link and Settings' install button: Install (refused, with a note, while the engine starts or
/// stops or apps are being closed) or Cancel.
pub(crate) fn update_clicked(updates: &RefCell<update_ctl::UpdateCtl>, ctl: &EngineCtl) {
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
pub(crate) fn review_home() -> bool {
    std::env::var_os("AGENT_START_HOME").is_some_and(|v| !v.is_empty())
}

/// main._first_refresh: Start with Windows, when on, is pointed at this program again if it moved (autostart::refresh:
/// only the Run value, never a Task-Manager-disabled entry). Only an installed build, never a review run on a test
/// data folder (a build run from the workspace must not take the PC's entry over); on a worker thread.
pub(crate) fn refresh_autostart() {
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

/// The Windows frame in the theme's colours (dark title-bar mode, caption, border, caption text).
pub(crate) fn style_frame(ui: &AppWindow, hwnd: isize) {
    let theme = ui.global::<Theme>();
    let rgb = |c: Color| ((c.red() as u32) << 16) | ((c.green() as u32) << 8) | c.blue() as u32;
    agent_start_system::ui_prefs::style_frame(hwnd, agent_start_system::ui_prefs::Frame {
        dark: theme.get_dark(),
        caption: rgb(theme.get_bg()),
        border: rgb(theme.get_border()),
        text: rgb(theme.get_text_2()),
    });
}

/// Keep the main window on the screen once its new size is in place (main_view._keep_on_screen): after it grew
/// (expanded, the RAM list opened, a pin moved a panel) or was shown again.
pub(crate) fn keep_on_screen_soon() {
    Timer::single_shot(Duration::from_millis(150), || {
        if let Some(h) = agent_start_system::singleton::own_window("Agent Start") {
            agent_start_system::session::keep_on_screen(h);
        }
    });
}

/// Wire Overview's stat slots, layout toggles, update buttons, sweep controls, and engine action callbacks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_overview(
    ui: &AppWindow,
    ctl: &Rc<RefCell<EngineCtl>>,
    updates: &Rc<RefCell<update_ctl::UpdateCtl>>,
    toggle: Rc<dyn Fn()>,
    state_path: &Path,
    saved: &PyValue,
    expanded_flag: bool,
    ram_open_flag: bool,
) {
    let slots = Rc::new(RefCell::new(panels::slots(&panels::order_of(saved), &panels::pinned_of(saved))));
    show_stat_slots(ui, &slots.borrow());
    ui.set_expanded(expanded_flag || panels::expanded_of(saved));
    // a new order (a pin, a drag, a key move): shown, then saved with the pins it implies
    let put_slots = {
        let (weak, slots, path) = (ui.as_weak(), slots.clone(), state_path.to_path_buf());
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
        let path = state_path.to_path_buf();
        move |on| {
            let v = PyValue::Bool(on);
            let _ = agent_start_core::config_store::save_state(&path, &[("stats_expanded", v)]);
        }
    });
    ui.on_layout_changed(keep_on_screen_soon);
    // the per-app RAM list open or not, as saved (state.json ram_list_open, the Python app's key)
    ui.set_ram_open(ram_open_flag || saved.get("ram_list_open") == Some(&PyValue::Bool(true)));
    ui.on_ram_open_toggled({
        let path = state_path.to_path_buf();
        move |on| {
            let v = PyValue::Bool(on);
            let _ = agent_start_core::config_store::save_state(&path, &[("ram_list_open", v)]);
        }
    });

    ui.on_update_decline_clicked({
        let updates = updates.clone();
        move || updates.borrow_mut().decline()
    });
    ui.on_update_action_clicked({
        let (updates, ctl) = (updates.clone(), ctl.clone());
        move || update_clicked(&updates, &ctl.borrow())
    });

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
    ui.on_toggle_engine(move || toggle());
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
}

#[cfg(debug_assertions)]
pub(crate) fn review_cycle(ctl: Rc<RefCell<EngineCtl>>) -> Option<Timer> {
    let home = std::env::var_os("AGENT_START_HOME").filter(|h| !h.is_empty())?;
    if std::env::var("AGENT_START_REVIEW_CYCLE").ok().as_deref() != Some("1") {
        return None;
    }
    let out = PathBuf::from(home).join("review_cycle.txt");
    let t0 = Instant::now();
    let mut step = 0;
    let timer = Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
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
