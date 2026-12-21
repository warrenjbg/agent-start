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
mod models_ctl;
mod models_page;
mod models_ui;
mod overview_ui;
mod panels;
mod picker_ctl;
mod picker_ui;
mod restart;
mod run_fit;
mod settings_ctl;
mod settings_ui;
#[cfg(test)]
mod shots;
mod strata_delete;
mod tray_models;
mod tray_ui;
mod update_ctl;
mod watchers;
mod window_ui;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use agent_start_core::breakdowns;
use agent_start_core::ram_breakdown::RamScan;
pub(crate) use agent_start_core::text_util::short;
use engine_ctl::EngineCtl;
use models_ui::{ModelsSlot, leave_models, open_models};
#[cfg(test)]
pub(crate) use models_ui::{fit_view, restart_view, set_apps_total, set_rows_in_place};
pub(crate) use models_ui::gguf_fact;
use picker_ui::{PickerSlot, open_picker};
use settings_ui::{AppHooks, SettingsSlot, open_settings};
use tray_ui::TrayLook;
#[cfg(test)]
pub(crate) use tray_ui::{TRAY_PX, tray_icon_rgba};
#[cfg(test)]
pub(crate) use window_ui::{show_message, show_stat_slots, show_warning};
pub(crate) use window_ui::strings;
use window_ui::{keep_on_screen_soon, refresh_autostart, review_home, start_ram_worker, start_vram_worker};

slint::include_modules!();

/// state.json: "Show Hermes' context breakdown" (on unless set to false)
pub(crate) const HERMES_CONTEXT_KEY: &str = "hermes_context";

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

    let tray_setup = tray_ui::setup(&ui, &ctl);
    let tray_on = tray_setup.tray_on.clone();
    let set_tray = tray_setup.set_tray.clone();
    let installing = ctl.borrow().update_installing.clone();
    let updates = Rc::new(RefCell::new(update_ctl::UpdateCtl::new(singleton, installing)));

    let picker: PickerSlot = Rc::default();
    // Turn on / off; with no engine set up, the button (and the tray's Turn on) opens the model picker instead
    // (main.turn_on: "Choose launcher" / "Choose model"), whose search offers what it finds on this PC
    let toggle: Rc<dyn Fn()> = {
        let (ctl, weak, picker, restart) = (ctl.clone(), ui.as_weak(), picker.clone(), restart.clone());
        Rc::new(move || {
            if ctl.borrow().setup_action().is_some() {
                if let Some(ui) = weak.upgrade() {
                    let _ = ui.show();
                    ui.invoke_navigate(0);
                    open_picker(&ui, &picker, &ctl, &restart);
                }
                return;
            }
            ctl.borrow_mut().toggle()
        })
    };
    window_ui::wire_overview(
        &ui,
        &ctl,
        &updates,
        toggle.clone(),
        &state_path,
        &saved,
        flag("--expanded"),
        flag("--ram-open"),
    );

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

    // the configured model's label (the engine block's name while it is off), read again with the tray's list
    let cur_model: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(
        picker_ctl::tray_list(&agent_start_system::engine_sys::data_dir().join("config.json")).1,
    ));
    // what the tray shows, worked out with the window's status once a second
    let tray_look: Rc<RefCell<TrayLook>> = Rc::default();
    let _tray_timers = tray_ui::start_timers(
        tray_setup,
        &ui,
        ctl.clone(),
        restart.clone(),
        toggle,
        cur_model.clone(),
        tray_look.clone(),
    );

    let _data_timer = overview_ui::start_tick(overview_ui::TickCtx {
        weak: ui.as_weak(),
        ctl: ctl.clone(),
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
    });

    // Debug builds only (compiled out of release): AGENT_START_REVIEW_CYCLE=1 with AGENT_START_HOME set presses Turn
    // on, waits for Ready, then presses Turn off, and writes each state to <home>\review_cycle.txt. For checking the
    // window against a fake engine in a test folder; it never runs against the real data folder.
    #[cfg(debug_assertions)]
    let _review = window_ui::review_cycle(ctl.clone());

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
