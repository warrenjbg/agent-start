//! The Models page's pictures: every state of a row and of Check fit, and what a click or a key does there. The
//! answers are core's own (fit_answer), drawn through the same functions the app uses.

use super::*;
use crate::{FitView, TuneLine};
use agent_start_core::fit_answer::{Amount, Answer, Day, Loaded, Shown, Source, Speed, Verdict};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use std::cell::RefCell;

type Win = Rc<MinimalSoftwareWindow>;

/// The first row's top with the sort button above the list, a closed row's height, and where the parts of an open
/// row are below its own top (logical px).
const LIST_Y: f32 = 142.0;
const ROW_H: f32 = 51.0;
const HEAD: f32 = 30.0;
const STRIP: f32 = 73.0;
const CHECK: f32 = 113.0;
/// The headline of a result, in the check button's place.
const RESULT: f32 = 113.0;
const DOTS_X: f32 = 212.0;
const STAR_X: f32 = 240.0;
const USE_X: f32 = 282.0;

const Q4: &str = "qwen4-35b-a3b-ud-q4_k_xl";
const Q6: &str = "qwen4-35b-a3b-ud-q6_k_xl";
const Q8: &str = "qwen4-35b-a3b-ud-q8_k_xl";
const NEMO: &str = "nemochonk-ultra-patched";
const MISTRAL: &str = "Mistral-5-Nano-Preview-MXFP4";
const LONG: &str = "Qwen3.8-Flash-Next-GSQ-RCO-IQ3_S-00001-of-00002";

fn settle() {
    (0..4).for_each(|_| slint::platform::update_timers_and_animations());
}

fn point(win: &Win, x: f32, y: f32) {
    win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
    settle();
}

fn click(win: &Win, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    point(win, x, y);
    win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    settle();
}

fn key(win: &Win, text: impl Into<SharedString>) {
    let text = text.into();
    win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.dispatch_event(WindowEvent::KeyReleased { text });
    settle();
}

/// A model that is not in use.
fn model(name: &str, size: &str, ctx: &str) -> FileRow {
    let line = if ctx.is_empty() { size.to_string() } else { format!("{size} · {ctx} context") };
    FileRow {
        id: name.into(), name: name.into(), size: line.into(), size_open: size.into(), ctx: ctx.into(),
        startable: true, usable: true, deletable: true, ..FileRow::default()
    }
}

/// The model in use.
fn used(row: FileRow, line: &str, warn: &str) -> FileRow {
    FileRow {
        size: line.into(), size_open: "In use".into(), warn: warn.into(), current: true, in_use: true, checked: true,
        startable: false, usable: false, deletable: false, kept: "In use now, so it can't be deleted.".into(),
        kept_short: "In use now".into(), ..row
    }
}

fn full(row: FileRow) -> FileRow {
    FileRow { vision: true, tunable: true, ..row }
}

fn set_rows(w: &ModelsData, rows: Vec<FileRow>) {
    w.set_rows(ModelRc::new(VecModel::from(rows)));
}

/// Strata's launchers as in the approved mockups: the first in use, or none.
fn launchers(serving: bool) -> Vec<FileRow> {
    let first = full(model(Q4, "34.0 GB", "1M"));
    vec![
        if serving { used(first, "In use · 34.0 GB", "") } else { first },
        full(model(Q6, "48.6 GB", "1M")),
        full(model(Q8, "59.8 GB", "1M")),
        FileRow { fav: true, ..full(model(NEMO, "48.8 GB", "256K")) },
        FileRow { tunable: true, ..model("iq3_s", "79.3 GB", "") },
        FileRow {
            size: "".into(), size_open: "1M context".into(), warn: "Model files missing".into(), missing: true,
            startable: false, usable: false, deletable: true, removes: true, ..model("swift-iq3_s", "", "1M")
        },
    ]
}

fn packs(row: FileRow) -> Vec<FileRow> {
    vec![FileRow { vision: true, vision_on: true, fav: true, ..row }]
}

fn tab(w: &ModelsData, i: i32, title: &str, facts: &str) {
    w.set_engines(strs(&["Strata", "llama.cpp", "Basalt"]));
    w.set_sorts(strs(&["Name", "Size", "Speed", "Quant", "Drive"]));
    w.set_sort_notes(strs(&["A to Z", "Largest first", "Fastest first", "Most bits first", "By drive letter"]));
    w.set_sort(0);
    w.set_tab(i);
    w.set_downloads(i == 1);
    w.set_title(title.into());
    w.set_facts(facts.into());
}

fn need(need: f64, free: f64) -> Amount {
    Amount { need: Some(need), free: Some(free), about: true }
}

fn free(free: f64) -> Amount {
    Amount { need: None, free: Some(free), about: true }
}

fn answer(verdict: Verdict, vram: Amount, ram: Amount, source: Source) -> Shown {
    Answer { verdict, vram, ram, largest: None, source, notes: vec![] }.shown()
}

fn past() -> Source {
    Source::Measured { runs: 11, on: Some(Day { year: 2026, month: 12, day: 16 }) }
}

/// Every answer Check fit can give: (its file name, the engine's tab, the row, the answer).
fn answers() -> Vec<(&'static str, i32, FileRow, Shown)> {
    let q = || full(model(Q8, "59.8 GB", "1M"));
    let mistral = || packs(model(MISTRAL, "55.1 GB", "256K")).remove(0);
    let speed = Speed { tps: 58.0, missing: 9.9, on: Some(Day { year: 2026, month: 12, day: 20 }) };
    let mut unknown = Answer::unknown("Not known until the first start.").shown();
    unknown.tone = 3;
    vec![
        ("vram", 1, model("Qwen3-8B-Q4_K_M", "4.7 GB", "32K"),
         answer(Verdict::Vram, need(6.1, 14.0), need(0.0, 40.0), Source::LlamaTool)),
        ("llama", 1, FileRow { vision: true, ..model("Qwen3.8-27B-UD-IQ4_XS", "13.4 GB", "128K") },
         answer(Verdict::Ram, need(14.0, 14.0), need(6.0, 48.3), Source::LlamaTool)),
        ("ram", 0, q(), answer(Verdict::Ram, free(14.0), need(46.4, 48.3), past())),
        ("maybe", 0, q(), answer(Verdict::Maybe, free(14.0), need(46.4, 46.8), past())),
        ("ssd-strata", 0, q(), answer(Verdict::Short(4.0), free(14.0), need(46.4, 42.4), past())),
        ("ssd", 2, mistral(),
         answer(Verdict::SsdAt(speed), need(4.2, 14.0), need(52.7, 42.8),
                Source::Measured { runs: 3, on: Some(Day { year: 2026, month: 12, day: 20 }) })),
        ("ssd-set", 0, q(), answer(Verdict::SsdSet, free(14.0), free(48.3), Source::Strata { older: false })),
        ("short", 2, mistral(), answer(Verdict::Short(4.0), need(12.1, 14.0), need(46.4, 42.4), Source::Basalt)),
        ("no", 0, FileRow { ctx: "256K".into(), ..full(model(NEMO, "48.8 GB", "256K")) },
         answer(Verdict::No, need(5.4, 4.0), Amount::default(), Source::Strata { older: false })),
        ("unknown", 0, FileRow { tunable: true, ..model("iq3_s", "79.3 GB", "256K") }, unknown),
    ]
}

/// The window with one row open, drawn as it rests and with the pointer on its result.
fn result_shots(win: &Win, ui: &AppWindow, dir: &std::path::Path, name: &str, t: &str) {
    let w = ui.global::<ModelsData>();
    let rows = w.get_rows();
    w.set_open_row(rows.row_data(0).unwrap().id);
    win.set_size(slint::PhysicalSize::new(330, 600));
    ui.show().unwrap();
    settle();
    frame(win, 330, 600, &dir.join(format!("models-{name}-{t}.bmp")));
    // one row: no sort button above it
    let y = if rows.row_count() > 1 { LIST_Y } else { LIST_Y - 40.0 };
    point(win, 165.0, y + RESULT);
    frame(win, 330, 600, &dir.join(format!("models-{name}-reason-{t}.bmp")));
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
}

pub(super) fn pictures(win: &Win, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    ui.set_view(1);
    let w = ui.global::<ModelsData>();
    let shot = |n: &str| shoot(win, &ui, 330, 616, &dir.join(format!("models-{n}-{t}.bmp")));
    w.set_ctxs(strs(&["32K", "64K", "128K", "256K", "512K", "1M"]));
    w.set_ctx_at(5);

    // ---- the rows
    tab(&w, 0, "Launchers", "6 models");
    w.set_serving(true);
    w.set_fit_off("Check fit needs the engine off".into());
    set_rows(&w, launchers(true));
    hover_shot(win, &ui, (150.0, LIST_Y + 1.5 * ROW_H), &dir.join(format!("models-rows-{t}.bmp")));
    hover_shot(win, &ui, (REFRESH_X, 74.0), &dir.join(format!("models-refresh-tip-{t}.bmp")));
    w.set_open_row(Q8.into());
    shot("engine-on");
    let starting: Vec<FileRow> = launchers(false).into_iter().map(|r| FileRow { usable: false, ..r }).collect();
    set_rows(&w, starting);
    shot("engine-starting");
    // off: the current one "Selected", and the closed answer of another
    w.set_serving(false);
    w.set_fit_off("".into());
    let mut off = launchers(false);
    off[0] = FileRow {
        size: "Selected · 34.0 GB · 1M context".into(), size_open: "Selected · 34.0 GB".into(), current: true,
        checked: true, startable: false, usable: false, deletable: false, kept_short: "Starts next".into(),
        ..off[0].clone()
    };
    off[2].size = "59.8 GB · Fits in memory, 14:32".into();
    set_rows(&w, off);
    w.set_open_row("".into());
    shot("off");
    w.set_open_row(Q4.into());
    shot("open-selected");
    set_rows(&w, launchers(false));
    w.set_open_row(Q8.into());
    shot("open");
    w.set_open_row("swift-iq3_s".into());
    shot("missing");
    // at the scales Windows is set to
    for (scale, name) in [(1.25f32, "125"), (1.5, "150")] {
        win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
        w.set_open_row(Q8.into());
        let (wd, h) = ((330.0 * scale) as u32, (616.0 * scale) as u32);
        shoot(win, &ui, wd, h, &dir.join(format!("models-open-{name}-{t}.bmp")));
        w.set_fit_row(Q8.into());
        w.set_fit_state(3);
        w.set_fit(crate::fit_view(&answer(Verdict::Maybe, free(14.0), need(46.4, 46.8), past()), Q8));
        shoot(win, &ui, wd, h, &dir.join(format!("models-fit-{name}-{t}.bmp")));
        w.set_fit_row("".into());
        w.set_fit_state(0);
    }
    win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    // the menu and the keyboard's focus
    row_keys(win, &ui, dir, t);
    // long names: cut, pointed at, pinned by a click
    set_rows(&w, vec![FileRow { vision: true, ..model(LONG, "51.1 GB", "128K") }, full(model(Q6, "48.6 GB", "1M"))]);
    long_name(win, &ui, dir, t);

    // ---- Check fit
    w.set_open_row("".into());
    for (name, engine, row, shown) in answers() {
        let id = row.id.clone();
        tab(&w, engine, ["Launchers", "llama-models", "main"][engine as usize], "1 model");
        set_rows(&w, vec![row]);
        w.set_fit(crate::fit_view(&shown, &id));
        w.set_fit_row(id.clone());
        w.set_fit_state(3);
        result_shots(win, &ui, dir, &format!("fit-{name}"), t);
        if ["ram", "ssd"].contains(&name) {
            w.set_details_row(id);
            let mut s = shown.clone();
            s.details.push(("Checked".into(), "14:32".into()));
            w.set_fit(crate::fit_view(&s, "x"));
            result_shots(win, &ui, dir, &format!("details-{name}"), t);
            w.set_details_row("".into());
        }
    }
    tab(&w, 2, "main", "1 model · 55.1 GB · 31 GB free");
    set_rows(&w, packs(model(MISTRAL, "55.1 GB", "256K")));
    let failed = Shown { verdict: "Couldn't check".into(), tone: 1, note: "Basalt gave no plan in 60 seconds.".into(),
                         ..Shown::default() };
    w.set_fit(crate::fit_view(&failed, MISTRAL));
    w.set_fit_row(MISTRAL.into());
    w.set_open_row(MISTRAL.into());
    for (state, name) in [(0, "ready"), (1, "checking"), (2, "stopping"), (4, "failed")] {
        w.set_fit_state(state);
        shot(&format!("check-{name}"));
    }
    ui.show().unwrap();
    point(win, 165.0, LIST_Y - 40.0 + 142.0);
    frame(win, 330, 616, &dir.join(format!("models-check-failed-reason-{t}.bmp")));
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
    w.set_fit_state(0);
    w.set_fit_row("".into());

    // ---- the model in use, from its start log
    w.set_serving(true);
    let run = |l: Loaded| w.set_run(crate::fit_view(&l.shown(), MISTRAL));
    let part = Loaded { vram: Some(4.2), ram: Some(36.2), ssd: Some(9.9), tps: Some(58.0), ..Loaded::default() };
    set_rows(&w, packs(used(model(MISTRAL, "55.1 GB", "256K"), "In use", "9.9 GB on the SSD")));
    run(part);
    result_shots(win, &ui, dir, "run-ssd", t);
    w.set_details_row(MISTRAL.into());
    shot("run-details");
    w.set_details_row("".into());
    w.set_open_row("".into());
    shot("run-closed");
    set_rows(&w, packs(used(model(MISTRAL, "55.1 GB", "256K"), "In use · 55.1 GB", "")));
    run(Loaded { vram: Some(4.2), ram: Some(46.1), ssd: Some(0.0), ..Loaded::default() });
    result_shots(win, &ui, dir, "run-fits", t);
    w.set_run(crate::fit_view(&Answer::unknown("The start log could not be read").shown(), MISTRAL));
    result_shots(win, &ui, dir, "run-unknown", t);
    w.set_run(FitView::default());

    // ---- a change that waits, and the restart
    tab(&w, 0, "Launchers", "6 models");
    restart(win, &ui, dir, t);
    // ---- Tuning
    set_rows(&w, launchers(false));
    w.set_serving(false);
    tuning(win, &ui, dir, t);

    // ---- sorted, the menus
    w.set_open_row("".into());
    w.set_sort(4);
    let under = |g: &str, n: &str, r: FileRow| FileRow { group: g.into(), group_note: n.into(), ..r };
    let [a, b, c, d, ..] = &launchers(false)[..] else { unreachable!() };
    set_rows(&w, vec![
        under("Favourites", "1 model", FileRow { size: "48.8 GB · 256K context · E: drive".into(), ..d.clone() }),
        under("C: drive", "2 models", a.clone()),
        b.clone(),
        under("E: drive", "1 model", c.clone()),
    ]);
    shot("sorted");
    press_shot(win, &ui, (60.0, 118.0), &dir.join(format!("models-sort-menu-{t}.bmp")));
    // the open menu from the keys: from Drive up twice to Speed, Enter picks it
    let picked = Rc::new(std::cell::Cell::new(-1));
    let p = picked.clone();
    w.on_pick_sort(move |i| p.set(i));
    menu_keys(win, &ui, (60.0, 118.0));
    assert_eq!(picked.get(), 2, "the open sort menu takes the keys");

    // ---- questions: another engine's model, and delete
    tab(&w, 2, "main", "1 model · 55.1 GB · 31 GB free");
    set_rows(&w, packs(model(MISTRAL, "55.1 GB", "256K")));
    w.set_asking(MISTRAL.into());
    w.set_question(format!("Strata is running. Turn it off and switch to {MISTRAL}? Its apps come back; Basalt is not \
                            started.").into());
    w.set_confirm_label("Turn off and switch".into());
    w.set_confirm_deletes(false);
    shot("switch");
    w.set_confirm_label("Delete for good".into());
    w.set_confirm_deletes(true);
    let body = crate::models_page::delete_body;
    w.set_question(body(&format!("Delete {MISTRAL}.basalt (55.1 GB) for good? This cannot be undone.")).into());
    w.set_asking_name(MISTRAL.into());
    shot("delete");
    let file = |n: &str, gib: u64| agent_start_core::model_files::ModelFile {
        path: format!(r"C:\Users\someone\Downloads\Strata-main\Strata-data\models\swift-IQ3_XXS\{n}"),
        name: n.into(), size: gib << 30, mtime_ns: 0 };
    let plan = agent_start_core::strata_delete::Plan {
        id: String::new(),
        launcher: "run-qwen4-35b.bat".into(),
        files: vec![file("trunk40.gguf", 22), file("Swift-Qwen3.8-Flash-Next-GSQ-RCO-IQ3_XXS-00002-of-00002.gguf", 11)],
        own: Vec::new(),
        linked: vec![false, true],
        also: vec!["run-qwen4-35b-512k.bat".into()],
    };
    tab(&w, 0, "Launchers", "6 models");
    set_rows(&w, launchers(false));
    w.set_asking(Q4.into());
    w.set_asking_name(Q4.into());
    let question = body(&agent_start_core::strata_delete::question(&plan));
    w.set_question(question.clone().into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-delete-strata-{t}.bmp")));
    w.set_question(format!("{question}\n{}", "\n• one-more-part-of-it.gguf (1.0 GB)".repeat(30)).into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-delete-long-{t}.bmp")));
    delete_panel(win, &ui, &question);
    remove_menu(win, &ui, dir, t);
    // a launcher whose model is gone: one line, its files drop down
    w.set_asking("swift-iq3_s".into());
    w.set_asking_name("swift-iq3_s".into());
    let files = "run-swift-iq3_s.bat\nstrata-swift-iq3_s.json";
    w.set_remove_line(crate::models_page::remove_line(files).into());
    w.set_question(files.into());
    w.set_confirm_label("Remove".into());
    shot("remove");
    win.set_size(slint::PhysicalSize::new(330, 616));
    ui.show().unwrap();
    settle();
    key(win, Key::Tab);
    frame(win, 330, 616, &dir.join(format!("models-remove-files-{t}.bmp")));
    ui.hide().unwrap();
    w.set_remove_line("".into());
    w.set_confirm_label("Delete for good".into());
    w.set_question("".into());

    download(win, &ui, dir, t);
    // empty
    tab(&w, 1, "llama-models", "0 models · 0.0 GB · 212 GB free");
    set_rows(&w, Vec::new());
    w.set_hint("No .gguf files in this folder yet · Download one".into());
    shot("empty");
}

/// The rows from the keys: Tab opens one after the other, K checks, C and M open menus, and what Delete may do.
fn row_keys(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    let mut rows = launchers(false);
    rows[0] = used(rows[0].clone(), "In use · 34.0 GB", "");
    set_rows(&w, rows);
    w.set_open_row("".into());
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    w.on_check_fit(move |id| l.borrow_mut().push(format!("check {id}")));
    let l = log.clone();
    w.on_open_context(move |id| l.borrow_mut().push(format!("contexts {id}")));
    let l = log.clone();
    w.on_pick_context(move |i| l.borrow_mut().push(format!("context {i}")));
    let l = log.clone();
    w.on_delete(move |id| l.borrow_mut().push(format!("delete {id}")));
    let l = log.clone();
    w.on_open_folder(move |id| l.borrow_mut().push(format!("folder {id}")));
    let l = log.clone();
    w.on_use(move |id| l.borrow_mut().push(format!("use {id}")));
    let l = log.clone();
    w.on_star(move |id| l.borrow_mut().push(format!("star {id}")));
    let l = log.clone();
    w.on_toggle_tuning(move |id| l.borrow_mut().push(format!("tuning {id}")));
    let l = log.clone();
    w.on_pick_vision(move |id, on| l.borrow_mut().push(format!("pictures {id} {on}")));
    let took = || std::mem::take(&mut *log.borrow_mut());
    win.set_size(slint::PhysicalSize::new(330, 616));
    ui.show().unwrap();
    settle();
    for _ in 0..12 {
        if w.get_open_row().is_empty() {
            key(win, Key::Tab);
        }
    }
    assert_eq!(w.get_open_row(), Q4, "the keyboard opens the row it comes to");
    // the model in use: no check, no delete, not "used" again
    for k in ["k".into(), Key::Delete.into(), Key::Return.into()] {
        key(win, SharedString::clone(&k));
    }
    assert!(took().is_empty(), "nothing of this can be done to the model in use");
    key(win, Key::Tab);
    key(win, Key::Tab);
    assert_eq!(w.get_open_row(), Q8, "each Tab is the next row, whatever is open in between");
    for k in ["k", "o", "f", "t", "v"] {
        key(win, k);
    }
    key(win, Key::Return);
    key(win, Key::Delete);
    let all = ["check", "folder", "star", "tuning"].map(|a| format!("{a} {Q8}"));
    let mut all = all.to_vec();
    all.extend([format!("pictures {Q8} true"), format!("use {Q8}"), format!("delete {Q8}")]);
    assert_eq!(took(), all, "every key does its own job");
    frame(win, 330, 616, &dir.join(format!("models-focus-{t}.bmp")));
    // C: its menu has the keys (up twice from 1M)
    key(win, "c");
    frame(win, 330, 616, &dir.join(format!("models-context-menu-{t}.bmp")));
    for k in [Key::UpArrow, Key::UpArrow, Key::Return] {
        key(win, k);
    }
    assert_eq!(took(), [format!("contexts {Q8}"), "context 3".into()]);
    // M: Open folder first, then Delete; Escape does neither
    key(win, "m");
    frame(win, 330, 616, &dir.join(format!("models-focus-menu-{t}.bmp")));
    key(win, Key::Return);
    assert_eq!(took(), [format!("folder {Q8}")]);
    key(win, "m");
    key(win, Key::Escape);
    key(win, "m");
    key(win, Key::DownArrow);
    key(win, Key::Return);
    assert_eq!(took(), [format!("delete {Q8}")]);
    // no check while an engine is on or another check runs
    for (off, state) in [("Check fit needs the engine off", 0), ("", 1), ("", 2)] {
        w.set_fit_off(off.into());
        w.set_fit_row(Q6.into());
        w.set_fit_state(state);
        settle();
        key(win, "k");
        click(win, 165.0, LIST_Y + 2.0 * ROW_H + CHECK);
        assert!(took().is_empty(), "no check now: {off:?} {state}");
    }
    w.set_fit_off("".into());
    w.set_fit_state(0);
    w.set_fit_row("".into());
    // the pointer: Check fit, the star, Use, then the header closes the row and another row's opens that one
    let y = LIST_Y + 2.0 * ROW_H;
    for (x, dy) in [(165.0, CHECK), (STAR_X, HEAD), (USE_X, HEAD)] {
        click(win, x, y + dy);
    }
    assert_eq!(took(), [format!("check {Q8}"), format!("star {Q8}"), format!("use {Q8}")]);
    click(win, 120.0, y + HEAD);
    assert_eq!(w.get_open_row(), "", "a click on its name closes it");
    click(win, 120.0, LIST_Y + 1.5 * ROW_H);
    assert_eq!(w.get_open_row(), Q6);
    click(win, 120.0, LIST_Y + 0.5 * ROW_H);
    assert_eq!(w.get_open_row(), Q4, "one at a time");
    // the menu of the model in use: Delete is there, greyed, and does nothing
    click(win, DOTS_X + 32.0, LIST_Y + HEAD);
    frame(win, 330, 616, &dir.join(format!("models-menu-in-use-{t}.bmp")));
    key(win, Key::DownArrow);
    key(win, Key::Return);
    assert!(took().is_empty(), "the model in use is not deleted");
    key(win, Key::Escape);
    // a checked row: Check again and Details are in its menu; the reason drops over the row under it
    w.set_open_row(Q6.into());
    w.set_fit_row(Q6.into());
    w.set_fit_state(3);
    w.set_fit(crate::fit_view(&answer(Verdict::Maybe, free(14.0), need(46.4, 46.8), past()), Q6));
    settle();
    let y = LIST_Y + ROW_H;
    point(win, 165.0, y + RESULT);
    frame(win, 330, 616, &dir.join(format!("models-reason-over-{t}.bmp")));
    click(win, 165.0, y + RESULT + 36.0);
    assert_eq!(w.get_open_row(), Q6, "a click on the reason is not one on the row under it");
    click(win, DOTS_X, y + HEAD);
    frame(win, 330, 616, &dir.join(format!("models-menu-checked-{t}.bmp")));
    key(win, Key::Return);
    assert_eq!(took(), [format!("check {Q6}")], "Check again");
    click(win, DOTS_X, y + HEAD);
    key(win, Key::DownArrow);
    key(win, Key::Return);
    assert_eq!(w.get_details_row(), Q6);
    w.set_details_row("".into());
    w.set_fit_state(0);
    w.set_fit_row("".into());
    w.set_open_row("".into());
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
}

fn long_name(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    w.set_open_row("".into());
    win.set_size(slint::PhysicalSize::new(330, 616));
    ui.show().unwrap();
    settle();
    let pic = |n: &str| frame(win, 330, 616, &dir.join(format!("models-long-{n}-{t}.bmp")));
    pic("closed");
    w.set_open_row(LONG.into());
    settle();
    pic("open");
    point(win, 80.0, LIST_Y + 22.0);
    pic("pointed");
    click(win, 80.0, LIST_Y + 22.0);
    assert_eq!((w.get_name_row().as_str(), w.get_open_row().as_str()), (LONG, LONG), "pinned, and still open");
    point(win, 200.0, 560.0);
    pic("pinned");
    click(win, 80.0, LIST_Y + 22.0);
    assert_eq!(w.get_name_row(), "", "a second click lets it go");
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
}

/// A change that waits, the question with "Don't ask again" (clicked), a running reply's, and how it goes.
fn restart(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    use crate::restart::Line;
    let w = ui.global::<ModelsData>();
    let waits = "In use · 1M → 512K context";
    let pending = |apply: &str| {
        let mut rows = launchers(true);
        rows[0] = FileRow {
            size: waits.into(), size_open: waits.into(), ctx: "512K".into(), apply: apply.into(), checked: false,
            ..rows[0].clone()
        };
        rows
    };
    set_rows(&w, pending("Restart"));
    w.set_open_row("".into());
    let shot = |n: &str| shoot(win, ui, 330, 616, &dir.join(format!("models-restart-{n}-{t}.bmp")));
    shot("closed");
    w.set_open_row(Q4.into());
    shot("open");
    w.set_asking(Q4.into());
    w.set_question(crate::restart::question("Strata").into());
    w.set_confirm_label("Restart".into());
    w.set_keep_label("Not now".into());
    w.set_confirm_deletes(false);
    w.set_can_mute(true);
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    w.on_confirm(move || l.borrow_mut().push("confirm".into()));
    let l = log.clone();
    w.on_keep(move || l.borrow_mut().push("keep".into()));
    let l = log.clone();
    w.on_restart_answer(move |i| l.borrow_mut().push(format!("answer {i}")));
    let took = || std::mem::take(&mut *log.borrow_mut());
    win.set_size(slint::PhysicalSize::new(330, 616));
    ui.show().unwrap();
    settle();
    frame(win, 330, 616, &dir.join(format!("models-restart-ask-{t}.bmp")));
    // two lines of text, the two answers, then the tick in the middle under them
    let (answers, mute) = (LIST_Y + 47.0 + 10.0 + 32.0 + 10.0 + 16.0, LIST_Y + 47.0 + 10.0 + 32.0 + 10.0 + 32.0 + 18.0);
    click(win, 175.0, mute);
    assert!(w.get_mute() && took().is_empty(), "\"Don't ask again\" is ticked, nothing restarts yet");
    frame(win, 330, 616, &dir.join(format!("models-restart-ask-ticked-{t}.bmp")));
    click(win, 240.0, answers);
    click(win, 90.0, answers);
    assert_eq!(took(), ["confirm", "keep"]);
    w.set_question("".into());
    w.set_can_mute(false);
    w.set_mute(false);
    // a reply runs: the answers in its line's order (when it's done, now, not)
    let line = |text: &str, tone: i32| Line { text: text.into(), note: String::new(), tone, frac: -1.0,
                                             answers: [""; 3], choosing: false };
    let say = |l: &Line| {
        w.set_restart(crate::restart_view(l));
        w.set_restart_asks(l.asks());
        w.set_restart_later(l.answers[0].into());
        w.set_restart_now(l.answers[1].into());
        w.set_restart_not(l.answers[2].into());
        w.set_restart_chooses(l.choosing);
        settle();
    };
    set_rows(&w, pending(""));
    say(&Line { answers: ["When it's done", "Restart now", "Not now"],
                ..line("Strata is working on a reply. Restarting now cuts it off.", 0) });
    frame(win, 330, 616, &dir.join(format!("models-restart-busy-{t}.bmp")));
    // one line of text; the last answer under the two
    let y = LIST_Y + 47.0 + 10.0 + 16.0 + 10.0 + 16.0;
    click(win, 240.0, y);
    click(win, 90.0, y);
    click(win, 165.0, y + 40.0);
    assert_eq!(took(), ["answer 0", "answer 1", "answer 2"]);
    say(&Line { answers: ["", "Restart now", "Cancel"], ..line("Restarts after this reply.", 0) });
    frame(win, 330, 616, &dir.join(format!("models-restart-waits-{t}.bmp")));
    click(win, 240.0, y);
    click(win, 90.0, y);
    assert_eq!(took(), ["answer 1", "answer 2"]);
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
    // under way
    let mut going = pending("");
    going[0] = FileRow { size: "".into(), size_open: "".into(), warn: "Restarting".into(), restarting: true,
                         in_use: false, ..going[0].clone() };
    set_rows(&w, going);
    say(&Line { frac: 0.4, ..line("Loading into RAM", 0) });
    shot("loading");
    say(&Line { choosing: true, ..line("Choose apps to close", 1) });
    choose_apps(win, ui, dir, t);
    set_rows(&w, launchers(true));
    say(&line("Restarted", 0));
    shot("done");
    let mut off = launchers(false);
    off[0] = FileRow { size: "Selected · 34.0 GB".into(), size_open: "Selected · 34.0 GB".into(), current: true,
                       checked: true, startable: false, usable: false, ..off[0].clone() };
    set_rows(&w, off);
    say(&Line { note: "The model does not fit in memory.".into(), ..line("Didn't restart", 2) });
    shot("failed");
    ui.show().unwrap();
    point(win, 165.0, LIST_Y + RESULT);
    frame(win, 330, 616, &dir.join(format!("models-restart-failed-reason-{t}.bmp")));
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
    say(&line("", 0));
    w.set_restart(FitView::default());
    w.set_keep_label("Keep".into());
}

/// The menu of a launcher whose model is gone: Remove launcher, and greyed when Strata starts it next.
fn remove_menu(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    w.set_question("".into());
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    w.on_delete(move |id| l.borrow_mut().push(id.into()));
    let all = launchers(false);
    let gone = all[5].clone();
    let next = FileRow { deletable: false, kept_short: "Starts next".into(), current: true, ..gone.clone() };
    win.set_size(slint::PhysicalSize::new(330, 616));
    for (row, name, deleted) in [(gone, "remove", 1), (next, "remove-next", 0)] {
        set_rows(&w, vec![row, all[1].clone()]);
        w.set_open_row("swift-iq3_s".into());
        ui.show().unwrap();
        settle();
        click(win, 268.0, LIST_Y + 28.0);
        frame(win, 330, 616, &dir.join(format!("models-menu-{name}-{t}.bmp")));
        key(win, Key::DownArrow);
        key(win, Key::Return);
        assert_eq!(std::mem::take(&mut *log.borrow_mut()).len(), deleted, "{name}");
        key(win, Key::Escape);
        ui.hide().unwrap();
    }
    w.set_open_row("".into());
    set_rows(&w, all);
}

/// The apps to close before the restart: nothing ticked, two ticked and still short, enough; its clicks.
fn choose_apps(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    use agent_start_core::ram_plan::RamPlan;
    let w = ui.global::<ModelsData>();
    let gb = 1024.0;
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    w.on_apps_toggle(move |i| l.borrow_mut().push(format!("app {i}")));
    let l = log.clone();
    w.on_apps_answer(move |i| l.borrow_mut().push(format!("answer {i}")));
    let show = |brave: f64, ticks: [bool; 3]| {
        let rows: Vec<_> = [("Brave Browser", brave), ("Steam", 1.2), ("Spotify", 1.0)].iter().zip(ticks).enumerate()
            .map(|(i, ((n, g), on))| (i as u32, 1.0, n.to_string(), g * gb, on)).collect();
        w.set_apps(ModelRc::new(VecModel::from(rows.iter().map(|r| crate::SweepRow {
            name: r.2.as_str().into(), ram: format!("{:.1} GB", r.3 / gb).into(), checked: r.4,
            unsaved: r.4 && r.0 == 0, vram: "–".into(),
        }).collect::<Vec<_>>())));
        let plan = RamPlan { need_mb: 52.8 * gb, available_mb: 44.3 * gb, short_mb: 8.5 * gb, preticked_pids: vec![],
                             freed_mb: 0.0, reachable: true, enough_now: false, summary: String::new(),
                             detail: String::new() };
        crate::set_apps_total(ui, &crate::engine_ctl::SweepChoice { seen: Default::default(), rows,
                                                                    extras: Vec::new(), plan: Some(plan), sure: true });
    };
    let shot = |n: &str| shoot(win, ui, 330, 616, &dir.join(format!("models-restart-apps{n}-{t}.bmp")));
    show(3.9, [false; 3]);
    shot("-none");
    show(7.6, [true, true, false]);
    shot("-enough");
    show(3.9, [true, true, false]);
    shot("");
    win.set_size(slint::PhysicalSize::new(330, 616));
    ui.show().unwrap();
    settle();
    let first = LIST_Y + 47.0 + 6.0 + 17.0;
    click(win, 100.0, first);
    click(win, 100.0, first + 68.0);
    let answers = LIST_Y + 47.0 + 6.0 + 102.0 + 40.0 + 6.0 + 16.0;
    // the answers wait 0.4 s: a click meant for what was there before is none
    click(win, 90.0, answers);
    click(win, 240.0, answers);
    assert_eq!(*log.borrow(), ["app 0", "app 2"], "too soon");
    std::thread::sleep(std::time::Duration::from_millis(450));
    settle();
    click(win, 90.0, answers);
    click(win, 240.0, answers);
    click(win, 307.0, LIST_Y + 28.0);
    assert_eq!(*log.borrow(), ["app 0", "app 2", "answer 1", "answer 0", "answer 2"]);
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
    w.set_apps(ModelRc::default());
}

/// Tuning open: typing into a field, its buttons and Reset.
fn tuning(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    w.set_open_row(Q4.into());
    w.set_tuning("".into());
    let value = |id: &str| match id { "repetition_penalty" => "1.07", "temperature" => "0.7", _ => "" };
    let lines: Vec<TuneLine> = agent_start_core::strata_sampling::KEYS
        .iter()
        .zip(["1", "0.95", "20", "0", "1", "0", "0", "64", ""]) // a Qwen4 that thinks (core::strata_defaults)
        .map(|(k, fallback)| TuneLine {
            label: k.label.into(), value: value(k.id).into(), wrong: "".into(), fallback: fallback.into(),
        })
        .collect();
    let lines = Rc::new(VecModel::from(lines));
    w.set_tune_lines(lines.clone().into());
    w.set_tune_set(true);
    w.set_tune_leaves_file(true);
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let (l, ww) = (log.clone(), ui.as_weak());
    w.on_toggle_tuning(move |id| {
        l.borrow_mut().push(format!("open {id}"));
        ww.unwrap().global::<ModelsData>().set_tuning(id);
    });
    let (l, m) = (log.clone(), lines.clone());
    w.on_tune_type(move |i, v| {
        l.borrow_mut().push(format!("type {i} {v}"));
        let line = m.row_data(i as usize).unwrap();
        m.set_row_data(i as usize, TuneLine { value: v.trim_end_matches('0').into(), ..line });
    });
    let (l, m) = (log.clone(), lines.clone());
    w.on_tune_step(move |i, up| {
        l.borrow_mut().push(format!("step {i} {up}"));
        let line = m.row_data(i as usize).unwrap();
        m.set_row_data(i as usize, TuneLine { value: "1.2".into(), ..line });
    });
    let l = log.clone();
    w.on_tune_defaults(move || l.borrow_mut().push("defaults".into()));
    let l = log.clone();
    w.on_tune_reset(move || l.borrow_mut().push("file's".into()));
    let l = log.clone();
    w.on_delete(move |_| l.borrow_mut().push("delete".into()));
    let l = log.clone();
    w.on_open_folder(move |_| l.borrow_mut().push("folder".into()));
    let (wd, h) = (330u32, 760u32);
    win.set_size(slint::PhysicalSize::new(wd, h));
    ui.show().unwrap();
    settle();
    click(win, 150.0, LIST_Y + STRIP);
    let pic = |n: &str| frame(win, wd, h, &dir.join(format!("models-tuning{n}-{t}.bmp")));
    pic("");
    assert_eq!(*log.borrow(), [format!("open {Q4}")], "the Tuning button");
    // the fifth line: its field, Delete at its end (not the row's), a value typed, then left with Tab
    log.borrow_mut().clear();
    let line = LIST_Y + STRIP + 16.0 + 6.0 + 4.0 * 34.0 + 17.0;
    click(win, 240.0, line);
    key(win, Key::End);
    key(win, Key::Delete);
    key(win, "0");
    // a shortcut the field has no use for
    win.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    key(win, "o");
    win.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    assert_eq!(*log.borrow(), ["type 4 1.070"], "typed at once, and no key of the field did what it does on the row");
    key(win, Key::Tab);
    click(win, 296.0, line);
    click(win, 200.0, line);
    assert_eq!(log.borrow()[1..], ["step 4 true", "step 4 false"]);
    // the line's own Reset, left of its field: it is there only while a value is set
    click(win, 168.0, line);
    assert_eq!(log.borrow().last().unwrap(), "type 4 ");
    pic("-defaults");
    let sent = log.borrow().len();
    click(win, 168.0, line);
    assert_eq!(log.borrow().len(), sent, "nothing to reset: no button");
    click(win, 296.0, line);
    let fine = lines.row_data(6).unwrap();
    let wrong = agent_start_core::strata_sampling::range(6).into();
    lines.set_row_data(6, TuneLine { value: "-1".into(), wrong, ..fine.clone() });
    settle();
    pic("-error");
    lines.set_row_data(6, fine);
    settle();
    let position = slint::LogicalPosition::new(150.0, 400.0);
    win.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -200.0 });
    settle();
    pic("-end");
    win.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: 200.0 });
    w.set_tuning("".into());
    w.set_tune_set(false);
    w.set_tune_leaves_file(false);
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
}

/// The delete question's answers: a second click right after it opened, its buttons, a click beside it, the keys.
fn delete_panel(win: &Win, ui: &AppWindow, question: &str) {
    let w = ui.global::<ModelsData>();
    let log = Rc::new(RefCell::new(Vec::<&str>::new()));
    let (l, ww) = (log.clone(), ui.as_weak());
    w.on_keep(move || {
        l.borrow_mut().push("keep");
        ww.unwrap().global::<ModelsData>().set_question("".into());
    });
    let l = log.clone();
    w.on_confirm(move || l.borrow_mut().push("confirm"));
    let l = log.clone();
    w.on_use(move |_| l.borrow_mut().push("use"));
    let l = log.clone();
    w.on_delete(move |_| l.borrow_mut().push("delete"));
    w.set_question("".into());
    win.set_size(slint::PhysicalSize::new(330, 900));
    ui.show().unwrap();
    let ask = || {
        log.borrow_mut().clear();
        w.set_question(question.into());
        settle();
        frame(win, 330, 900, &std::env::temp_dir().join("agentstart-delete-panel.bmp"));
    };
    let wait = || {
        std::thread::sleep(std::time::Duration::from_millis(450));
        settle();
    };
    let (yes, keep) = ((240.0, DELETE_Y), (90.0, DELETE_Y));
    ask();
    click(win, yes.0, yes.1);
    assert!(log.borrow().is_empty(), "the second click of a double click: {:?}", log.borrow());
    wait();
    for k in [Key::Return.into(), " ".into(), Key::Delete.into(), Key::Tab.into(), Key::Return.into()] {
        key(win, SharedString::clone(&k));
    }
    click(win, 150.0, 400.0);
    assert!(log.borrow().is_empty(), "no key says yes, and a click in the text is none: {:?}", log.borrow());
    click(win, yes.0, yes.1);
    assert_eq!(*log.borrow(), ["confirm"]);
    log.borrow_mut().clear();
    click(win, keep.0, keep.1);
    assert_eq!((log.borrow().as_slice(), w.get_question().as_str()), (["keep"].as_slice(), ""));
    ask();
    key(win, Key::Escape);
    assert_eq!(*log.borrow(), ["keep"], "Escape");
    ask();
    wait();
    click(win, 165.0, 4.0);
    assert_eq!(*log.borrow(), ["keep"], "beside it");
    win.dispatch_event(WindowEvent::PointerExited);
    settle();
    ui.hide().unwrap();
}

fn download(win: &Win, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    let shot = |n: &str| shoot(win, ui, 330, 616, &dir.join(format!("models-{n}-{t}.bmp")));
    let row = |n: &str, s: &str, note: &str, selectable: bool, chosen: bool| FileRow {
        id: n.into(), name: n.into(), size: s.into(), note: note.into(), selectable, chosen, ..FileRow::default()
    };
    let files = |rows: Vec<FileRow>| w.set_hf_rows(ModelRc::new(VecModel::from(rows)));
    w.set_folder(r"C:\…\Downloads\llama-models".into());
    w.set_free("212 GB free".into());
    w.set_page(1);
    w.set_repo("unsloth/gemma-3-4b-it-GGUF".into());
    files(vec![
        row("gemma-3-4b-it-Q4_K_M.gguf", "2.5 GB", "", true, true),
        row("gemma-3-4b-it-Q8_0.gguf", "4.1 GB", "", true, false),
        row("gemma-3-4b-it-BF16-00001-of-00002.gguf", "7.8 GB", "not supported", false, false),
    ]);
    w.set_can_download(false);
    w.set_downloading(true);
    w.set_dl_status("1.2 of 2.5 GB · 41 MB/s · less than a minute left".into());
    w.set_dl_frac(0.48);
    shot("download");
    // two files ticked: one after the other
    files(vec![
        row("gemma-3-4b-it-Q4_K_M.gguf", "2.5 GB", "", false, true),
        row("mmproj-gemma-3-4b-f16.gguf", "851 MB", "", false, true),
        row("gemma-3-4b-it-Q8_0.gguf", "4.1 GB", "", false, false),
    ]);
    w.set_download_label("Download 2 files".into());
    w.set_dl_status("File 1 of 2: gemma-3-4b-it-Q4_K_M.gguf \u{b7} 1.2 of 2.5 GB \u{b7} 41 MB/s".into());
    shot("batch");
    // a cancelled download kept its part: it can be discarded
    w.set_downloading(false);
    w.set_can_download(true);
    w.set_download_label("Download".into());
    w.set_can_discard(true);
    w.set_dl_status("Cancelled \u{b7} 1.2 GB kept to resume".into());
    w.set_dl_frac(-1.0);
    shot("discard");
    w.set_can_discard(false);
    w.set_page(0);
}

/// A row slides open on a click, stays open when the list is read again, and folds away on the next one.
pub(super) fn motion(win: &Win) {
    let ui = AppWindow::new().unwrap();
    scheme(&ui, false);
    ui.global::<Theme>().set_motion(true);
    ui.set_view(1);
    let w = ui.global::<ModelsData>();
    let rows = |size: &str| -> Vec<FileRow> { ["a", "b", "c"].map(|n| model(n, size, "1M")).to_vec() };
    set_rows(&w, rows("1 GB"));
    win.set_size(slint::PhysicalSize::new(330, 500));
    ui.show().unwrap();
    // how far down the list reaches, `ms` later (the bottom bar is not looked at)
    let reach = |ms: u64| {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        let mut buf = vec![Rgb565Pixel(0); 330 * 500];
        win.request_redraw();
        win.draw_if_needed(|r| { r.render(&mut buf, 330); });
        (0..430).rev().find(|y| (20..300).any(|x| buf[y * 330 + x] != buf[y * 330 + 2])).unwrap()
    };
    let closed = reach(300);
    let y = LIST_Y + 1.5 * ROW_H;
    point(win, 150.0, y);
    assert_eq!(reach(300), closed, "pointing at a row moves nothing");
    click(win, 100.0, y);
    reach(0);
    let part = reach(30);
    let open = reach(400);
    assert!(closed < part && part < open, "it slides: {closed}, {part}, {open}");
    assert!(crate::set_rows_in_place(w.get_rows(), rows("2 GB")).is_none());
    assert_eq!((reach(0), reach(30), reach(300)), (open, open, open), "the open row stays open");
    win.dispatch_event(WindowEvent::PointerExited);
    assert_eq!(reach(300), open, "whether it is pointed at or not");
    click(win, 100.0, y + 10.0);
    reach(0);
    assert_eq!(reach(500), closed, "and folds away");
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}
