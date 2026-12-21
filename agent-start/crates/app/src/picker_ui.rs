//! The model switcher overlay: drawing PickerData rows/controls, applying engine/model picks, and polling searches.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use agent_start_core::text_util::short;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::engine_ctl::{EngineCtl, Ui};
use crate::overview_ui::model_title;
use crate::{AppWindow, PickRow, PickerData, picker_ctl, restart};

/// The model switcher's controller (made on first open) and its timer.
pub(crate) type PickerSlot = Rc<RefCell<Option<(Rc<RefCell<picker_ctl::PickerCtl>>, Timer)>>>;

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
pub(crate) fn open_picker(ui: &AppWindow, slot: &PickerSlot, ctl: &Rc<RefCell<EngineCtl>>,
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
