//! The Settings view: drawing SettingsData, validating and saving config/state changes, and polling file dialogs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::engine_ctl::{self, EngineCtl, Ui};
use crate::window_ui::{review_home, strings, style_frame, update_clicked};
use crate::{
    AppWindow, ChoiceRow, HERMES_CONTEXT_KEY, SettingsData, Theme, hermes_poll, low_ram, picker_ctl, restart,
    settings_ctl, update_ctl,
};

/// The Settings view's controller (made on first open) and its timer.
pub(crate) type SettingsSlot = Rc<RefCell<Option<(Rc<RefCell<settings_ctl::SettingsCtl>>, Timer)>>>;

/// What Settings reaches outside its own view: the update schedule, the tray icon, the History view.
#[derive(Clone)]
pub(crate) struct AppHooks {
    pub(crate) updates: Rc<RefCell<update_ctl::UpdateCtl>>,
    pub(crate) tray_on: Rc<Cell<bool>>,
    pub(crate) set_tray: Rc<dyn Fn(bool)>,
    pub(crate) open_history: Rc<dyn Fn()>,
    /// "Show Hermes' context breakdown" (state.json hermes_context, on by default) and its reader
    pub(crate) hermes: Rc<RefCell<hermes_poll::HermesCtx>>,
    /// "Ignore Low-RAM mode" (low_ram.rs, off by default)
    pub(crate) ignore_low_ram: Rc<Cell<bool>>,
    /// "Ask before restarting the model" (restart.rs, on by default)
    pub(crate) restart: Rc<RefCell<restart::Restart>>,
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
pub(crate) fn engine_settings_locked(ctl: &EngineCtl) -> bool {
    matches!(ctl.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing)
}

/// The note for an Engine page change refused because the engine is starting or stopping.
const ENGINE_LOCKED: &str = "You can change these once the model is on or off.";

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
pub(crate) fn open_settings(ui: &AppWindow, slot: &SettingsSlot, ctl: &Rc<RefCell<EngineCtl>>, hooks: &AppHooks) {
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
