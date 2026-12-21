//! The Models view: drawing the model list, fit/restart strips, inline confirmations, and wiring ModelsData callbacks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use agent_start_core::fit_answer::Shown;
use agent_start_core::model_sort::SortBy;
use agent_start_core::text_util::gb;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::engine_ctl::{self, EngineCtl, Ui};
use crate::{
    AppWindow, FileRow, FitFact, FitView, ModelsData, TuneLine, models_ctl, models_page, picker_ctl, restart, run_fit,
    settings_ctl,
};

/// The Models view's controller (made on first open) and its timer, which applies the workers' results.
pub(crate) type ModelsSlot = Rc<RefCell<Option<(Rc<RefCell<models_ctl::ModelsCtl>>, Timer)>>>;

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
pub(crate) fn gguf_fact(name: &str) -> Option<String> {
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
        if res.is_ok() {
            // the model in use starts again with its change; another model of the same engine takes the row over,
            // and a line an earlier restart left is not this pick's to show
            restart.borrow_mut().used(restarts, &label, old);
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
pub(crate) fn set_rows_in_place(old: ModelRc<FileRow>, rows: Vec<FileRow>) -> Option<ModelRc<FileRow>> {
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
pub(crate) fn fit_view(s: &Shown, name: &str) -> FitView {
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
pub(crate) fn restart_view(l: &restart::Line) -> FitView {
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
pub(crate) fn set_apps_total(ui: &AppWindow, sw: &engine_ctl::SweepChoice) {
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

pub(crate) fn draw_models(ui: &AppWindow, c: &models_ctl::ModelsCtl, ctl: &EngineCtl,
                          restart: &RefCell<restart::Restart>, run: &RefCell<run_fit::RunFit>) {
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
pub(crate) fn follow_restart(restart: &RefCell<restart::Restart>, ctl: &RefCell<EngineCtl>) {
    if let Ok(mut ctl) = ctl.try_borrow_mut() {
        restart.borrow_mut().follow(&mut ctl);
    }
}

/// Leaving the Models view closes it, as closing its window did: false while a delete runs (the view stays until
/// that delete answered; the timer then moves on to `pending`).
pub(crate) fn leave_models(slot: &ModelsSlot) -> bool {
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
pub(crate) fn open_models(ui: &AppWindow, slot: &ModelsSlot, ctl: &Rc<RefCell<EngineCtl>>, pending: &Rc<Cell<i32>>,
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
