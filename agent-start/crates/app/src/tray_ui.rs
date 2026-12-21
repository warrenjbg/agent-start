//! The Windows tray icon, its menu and model-switch submenu, Explorer re-add retries, hidden session window, and
//! hidden-window working-set trimming.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use agent_start_core::text_util::short;
use slint::{ComponentHandle, Timer, TimerMode};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::engine_ctl::{EngineCtl, Ui};
use crate::window_ui::{keep_on_screen_soon, review_home};
use crate::{AppWindow, picker_ctl, restart, settings_ctl, tray_models};

/// The tray icon (assets\app.png drawn in code: no image files or decoders needed): the power sign on a dark
/// rounded square, with the state's dot in the corner (tray.py's LED): grey off, green serving, amber loading or
/// stopping, red when it cannot turn on.
fn tray_icon_image(tone: i32) -> tray_icon::Icon {
    tray_icon::Icon::from_rgba(tray_icon_rgba(tone), TRAY_PX, TRAY_PX).expect("tray icon")
}

pub(crate) const TRAY_PX: u32 = 32;

pub(crate) fn tray_icon_rgba(tone: i32) -> Vec<u8> {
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
pub(crate) struct TrayLook {
    pub(crate) tone: i32,
    pub(crate) tip: String,
    pub(crate) toggle: String,
    pub(crate) enabled: bool,
}

/// The tray's toggle for the engine's state: Turn on / Cancel / a greyed Stopping… / Turn off, or Stop now while a
/// stop waits for the reply (the window's button says the same).
pub(crate) fn tray_toggle(c: &EngineCtl) -> (String, bool) {
    let label = match c.ui {
        Ui::Idle => c.setup_action().unwrap_or("Turn on").to_string(),
        Ui::Preparing | Ui::Starting(_) => "Cancel".into(),
        Ui::Stopping => "Stopping…".into(),
        Ui::Serving => c.pending_texts().map_or("Turn off", |p| p.1).to_string(),
    };
    (label, c.ui != Ui::Stopping && !c.update_installing.get())
}

/// The tooltip: "Agent Start · Serving · Strata · up 2h 14m · Context 96K of 128K" (Windows shows 127 characters).
pub(crate) fn tray_tip(title: &str, detail: &str, ctx: Option<&str>) -> String {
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

/// Tray icon, menu items, close-to-tray preference, and hidden session window built during startup.
pub(crate) struct TraySetup {
    pub(crate) tray_on: Rc<Cell<bool>>,
    pub(crate) set_tray: Rc<dyn Fn(bool)>,
    tray: Rc<Option<TrayIcon>>,
    tray_menu: Menu,
    open_item: MenuItem,
    toggle_item: MenuItem,
    quit_item: MenuItem,
    models_sub: Submenu,
    session_rx: mpsc::Receiver<SessionReq>,
    session: Option<agent_start_system::session::SessionWindow>,
}

/// Keeps the tray/session timers and hidden session window alive until the event loop ends.
pub(crate) struct TrayTimers {
    _tray_timer: Timer,
    _tray_sync: Timer,
    _session: Option<agent_start_system::session::SessionWindow>,
}

/// Build the tray icon, its menu, close-to-tray wiring, and the hidden session window.
pub(crate) fn setup(ui: &AppWindow, ctl: &Rc<RefCell<EngineCtl>>) -> TraySetup {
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
    let session = {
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
    TraySetup {
        tray_on,
        set_tray,
        tray,
        tray_menu,
        open_item,
        toggle_item,
        quit_item,
        models_sub,
        session_rx,
        session,
    }
}

/// Start the tray/session event polling timer (100 ms) and the tray icon/menu sync timer (250 ms).
pub(crate) fn start_timers(
    setup: TraySetup,
    ui: &AppWindow,
    ctl: Rc<RefCell<EngineCtl>>,
    restart: Rc<RefCell<restart::Restart>>,
    toggle: Rc<dyn Fn()>,
    cur_model: Rc<RefCell<Option<String>>>,
    tray_look: Rc<RefCell<TrayLook>>,
) -> TrayTimers {
    let TraySetup {
        tray_on,
        tray,
        tray_menu,
        open_item,
        toggle_item,
        quit_item,
        models_sub,
        session_rx,
        session,
        ..
    } = setup;
    // the model submenu's rows: menu id -> model key, and what the submenu shows now
    let tray_pick: Rc<RefCell<std::collections::HashMap<MenuId, String>>> = Rc::default();
    let tray_state: Rc<RefCell<tray_models::TrayModels>> = Rc::default();

    // tray events (polled on the UI thread: the tray lives on it)
    let tray_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let (open_id, toggle_id, quit_id) = (open_item.id().clone(), toggle_item.id().clone(), quit_item.id().clone());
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

    // keep the tray's icon and menu text in step with the state
    let tray_sync = Timer::default();
    {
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
    TrayTimers { _tray_timer: tray_timer, _tray_sync: tray_sync, _session: session }
}

/// When to hand the hidden window's pages back (smaller in the tray): TRIM_AFTER_S after it went out of sight,
/// then every TRIM_EVERY_S while it stays hidden; never while it is on screen.
#[derive(Default)]
pub(crate) struct TrayTrim {
    hidden_since: Option<Instant>,
    trimmed_at: Option<Instant>,
}

const TRIM_AFTER_S: f64 = 1.5;
const TRIM_EVERY_S: f64 = 120.0;

impl TrayTrim {
    pub(crate) fn step(&mut self, now: Instant, shown: bool) -> bool {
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
