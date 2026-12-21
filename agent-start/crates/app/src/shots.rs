//! Pictures of the windows for review, drawn offscreen by Slint's software renderer (no window, no process, no
//! data folder). Run on demand:
//!   AGENT_START_SHOT_DIR=<folder> cargo test -p agent-start window_pictures -- --ignored
//! One test draws every window in turn (Slint takes one platform per process).

use crate::TuneLine;
use crate::{
    AppWindow, ChoiceRow, FileRow, HistDay, HistFact, HistModel, HistoryData, ModelsData, PickRow, PickerData, SettingsData, SweepRow,
    Theme,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, WindowAdapter};
use crate::breakdown_view;
use agent_start_core::breakdowns::{self, GpuUse, VramInputs};
use agent_start_core::hermes_ctx::Why;
use agent_start_core::ram_breakdown::{AppRam, RamScan};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub(crate) struct Offscreen(pub(crate) Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The window's pixels as a 24-bit BMP.
fn bmp(buf: &[Rgb565Pixel], w: u32, h: u32) -> Vec<u8> {
    let row_bytes = (w * 3).div_ceil(4) * 4;
    let mut out = Vec::new();
    out.extend(b"BM");
    out.extend((54 + row_bytes * h).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(54u32.to_le_bytes());
    out.extend(40u32.to_le_bytes());
    out.extend((w as i32).to_le_bytes());
    out.extend((h as i32).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(24u16.to_le_bytes());
    out.extend([0u8; 24]);
    for y in (0..h).rev() {
        let mut line = Vec::new();
        for x in 0..w {
            let p = buf[(y * w + x) as usize].0;
            let (r, g, b) = (((p >> 11) & 31) << 3, ((p >> 5) & 63) << 2, (p & 31) << 3);
            line.extend([b as u8, g as u8, r as u8]);
        }
        line.resize(row_bytes as usize, 0);
        out.extend(line);
    }
    out
}

fn shoot(win: &Rc<MinimalSoftwareWindow>, ui: &impl ComponentHandle, w: u32, h: u32, path: &std::path::Path) {
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.show().unwrap();
    let mut buf = vec![Rgb565Pixel(0); (w * h) as usize];
    slint::platform::update_timers_and_animations();
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    std::fs::write(path, bmp(&buf, w, h)).unwrap();
    ui.hide().unwrap();
}

fn strs(v: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>()))
}

fn picker(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    overview_figures(&ui);
    serving(&ui);
    let w = ui.global::<PickerData>();
    w.set_engines(strs(&["Strata", "llama.cpp", "Basalt"]));
    w.set_engine_index(1);
    w.set_source(r"Models in C:\…\llama-models".into());
    // each row's fit badge, problems only: needs more (close apps) / the SSD; a fine or unknown fit says nothing
    let rows = [("Qwen3-30B-A3B-Q4_K_M", "In use · 17.3 GB", true, "", 0),
                ("gemma-3-12b-it-Q4_K_M", "6.8 GB", false, "Needs ~4.0 GB more (close apps)", 1),
                ("Qwen3-30B-A3B-Q4_K_M", "17.3 GB · Other", false, "Will read from SSD", 1),
                ("Llama-3.3-70B-Q4_K_M", "42.5 GB", false, "", 2)];
    w.set_rows(ModelRc::new(VecModel::from(
        rows.iter()
            .map(|(l, d, c, f, ft)| PickRow { label: (*l).into(), detail: (*d).into(), current: *c, fit: (*f).into(),
                                              fit_tone: *ft, hint: "".into() })
            .collect::<Vec<_>>(),
    )));
    w.set_chosen(1);
    w.set_ctx_labels(strs(&["Auto (llama.cpp decides)", "8K tokens", "16K tokens", "32K tokens"]));
    w.set_ctx_index(3);
    w.set_vision_possible(true);
    w.set_vision_on(true);
    w.set_vision_label("Pictures · mmproj-gemma-3-12b-f16".into());
    w.set_can_apply(true);
    w.set_apply_label("Switch and restart".into());
    w.set_can_search(true);
    ui.set_picker_open(true);
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-{t}.bmp")));
    // starting: one block at the top (what starts, why a pick waits, Cancel the start) and the button queues the
    // pick; stopping: the block alone and the button waits
    w.set_message("".into());
    w.set_busy("Strata is starting Qwen3-30B-A3B-Q4_K_M · 0:42".into());
    w.set_busy_starting(true);
    w.set_apply_label("Switch when ready".into());
    shoot(win, &ui, 330, 640, &dir.join(format!("picker-busy-starting-{t}.bmp")));
    w.set_busy("Strata is stopping…".into());
    w.set_busy_starting(false);
    w.set_apply_label("Wait until it has stopped".into());
    shoot(win, &ui, 330, 640, &dir.join(format!("picker-busy-stopping-{t}.bmp")));
    w.set_busy("".into());
    w.set_apply_label("Switch and restart".into());
    // the engine block while a pick waits for the start
    ui.set_picker_open(false);
    ui.set_serving(false);
    ui.set_busy(true);
    ui.set_state_title("Loading".into());
    ui.set_state_tone(2);
    ui.set_status_detail("Strata · 0:42".into());
    ui.set_load_frac(0.55);
    ui.set_load_line("experts into RAM · about 45 GB · usually 1:05".into());
    ui.set_pending_line("When ready, switches to gemma-3-12b-it-Q4_K_M".into());
    shoot(win, &ui, 330, 600, &dir.join(format!("overview-queued-switch-{t}.bmp")));
    ui.set_pending_line("".into());
    ui.set_load_frac(-1.0);
    serving(&ui);
    ui.set_picker_open(true);
    // the model in use, unchanged: a status; then its context changed: Restart with these settings
    w.set_chosen(0);
    w.set_current_same(true);
    w.set_can_apply(false);
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-current-{t}.bmp")));
    w.set_current_same(false);
    w.set_can_apply(true);
    w.set_apply_label("Restart with these settings".into());
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-current-changed-{t}.bmp")));
    // Strata with two launchers of one model, off: the current one "Selected", each told apart by its context
    {
        let keep: Vec<PickRow> = w.get_rows().iter().collect();
        let (keep_engine, keep_chosen) = (w.get_engine_index(), w.get_chosen());
        let q = "qwen4-35b-a3b-ud-q4_k_xl";
        let pr = |l: &str, d: &str, c: bool, h: &str| PickRow {
            label: l.into(), detail: d.into(), current: c, hint: h.into(), fit: "".into(), fit_tone: 2,
        };
        w.set_engine_index(0);
        w.set_rows(ModelRc::new(VecModel::from(vec![
            pr(q, "Selected · run-qwen4-35b-512k.bat", true, "512K context"),
            pr(q, "run-qwen4-35b.bat", false, "256K context"),
            pr("GLM-4.5-Air", "run-glm.bat", false, ""),
        ])));
        w.set_chosen(1);
        shoot(win, &ui, 330, 600, &dir.join(format!("picker-strata-{t}.bmp")));
        // Basalt: the packs of its folder; context and pictures are here too, speculative decoding stays in Settings
        let (keep_ctx, keep_ctx_index, keep_vision, keep_vision_on, keep_vision_label, keep_source) =
            (w.get_ctx_labels(), w.get_ctx_index(), w.get_vision_possible(), w.get_vision_on(), w.get_vision_label(), w.get_source());
        w.set_engine_index(2);
        w.set_source(r"Packs in D:\…\models\nano".into());
        w.set_rows(ModelRc::new(VecModel::from(vec![
            pr("NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2", "Selected", true, ""),
            pr("NemoChonk-Nano-95B-A7B-MXFP4", "", false, ""),
        ])));
        w.set_ctx_labels(strs(&["16K tokens", "32K tokens", "64K tokens", "128K tokens"]));
        w.set_ctx_index(2);
        w.set_vision_possible(true);
        w.set_vision_on(true);
        w.set_vision_label("Pictures (vision)".into());
        w.set_can_search(false);
        w.set_current_same(true);
        w.set_chosen(0);
        shoot(win, &ui, 330, 600, &dir.join(format!("picker-basalt-{t}.bmp")));
        w.set_ctx_labels(keep_ctx);
        w.set_ctx_index(keep_ctx_index);
        w.set_vision_possible(keep_vision);
        w.set_vision_on(keep_vision_on);
        w.set_vision_label(keep_vision_label);
        w.set_can_search(true);
        w.set_current_same(false);
        w.set_source(keep_source);
        w.set_rows(ModelRc::new(VecModel::from(keep)));
        w.set_engine_index(keep_engine);
        w.set_chosen(keep_chosen);
    }
    w.set_chosen(1);
    // after "Search this PC": the builds found
    w.set_builds(strs(&["CUDA · b5123 · llama-b5123-bin-win-cuda-x64", "Vulkan · winget", "CPU · b4800 · bin"]));
    w.set_build_index(0);
    w.set_message("Found 3 models and CUDA · b5123 (best of 3 builds).".into());
    w.set_apply_label("Use this model".into());
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-search-{t}.bmp")));
    // Strata, nothing found yet, searching; then another engine asked while serving
    w.set_builds(strs(&[]));
    w.set_engine_index(0);
    w.set_rows(ModelRc::new(VecModel::from(Vec::<PickRow>::new())));
    w.set_ctx_labels(strs(&[]));
    w.set_vision_possible(false);
    w.set_searching(true);
    w.set_message("".into());
    w.set_can_apply(false);
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-empty-{t}.bmp")));
}

fn models(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    ui.set_view(1);
    let w = ui.global::<ModelsData>();
    let row = |n: &str, s: &str, note: &str, sel: bool, ch: bool| FileRow {
        id: n.into(),
        name: n.into(), size: s.into(), note: if note == "in use" { "" } else { note }.into(), selectable: sel,
        chosen: ch, usable: sel && note.is_empty() && !n.starts_with("mmproj"), current: note == "in use",
        deletable: sel && note.is_empty(), fav: false, hint: "".into(), kept: "".into(),
        group: "".into(), group_note: "".into(), ctx: "".into(), vision: false, vision_on: false,
        projector: "".into(),
        apply: "".into(), tunable: false,
    };
    let tab = |i: i32| {
        w.set_engines(strs(&["Strata", "llama.cpp", "Basalt"]));
        w.set_sorts(strs(&["Name", "Size", "Speed", "Quant", "Drive"]));
        w.set_sort_notes(strs(&["A to Z", "Largest first", "Fastest first", "Most bits first", "By drive letter"]));
        w.set_tab(i);
        w.set_downloads(i == 1);
    };
    tab(1);
    // the current model's second line as main.rs writes it (serving: "In use · …"; off: "Selected · …")
    w.set_serving(true);
    w.set_title("llama-models".into());
    w.set_facts("3 models · 24.9 GB · 212 GB free".into());
    w.set_folder(r"C:\…\Downloads\llama-models".into());
    w.set_free("212 GB free".into());
    w.set_rows(ModelRc::new(VecModel::from(vec![
        row("Qwen3-30B-A3B-Q4_K_M.gguf", "In use · 17.3 GB · 4-bit (Q4_K_M)", "in use", false, false),
        row("gemma-3-12b-it-Q4_K_M.gguf", "6.8 GB · 4-bit (Q4_K_M)", "", true, true),
        row("mmproj-gemma-3-12b-f16.gguf", "851 MB · pictures add-on", "", true, false),
    ])));
    shoot(win, &ui, 330, 900, &dir.join(format!("models-{t}.bmp")));
    // off: the current model "Selected"
    {
        let on: Vec<FileRow> = w.get_rows().iter().collect();
        let mut off = on.clone();
        off[0].size = "Selected · 17.3 GB · 4-bit (Q4_K_M)".into();
        w.set_serving(false);
        w.set_rows(ModelRc::new(VecModel::from(off)));
        shoot(win, &ui, 330, 900, &dir.join(format!("models-off-{t}.bmp")));
        w.set_serving(true);
        w.set_rows(ModelRc::new(VecModel::from(on)));
    }
    // the pointer over the second row: its delete and Use show; then over refresh: its tooltip
    hover_shot(win, &ui, (150.0, ROW2_Y), &dir.join(format!("models-hover-{t}.bmp")));
    hover_shot(win, &ui, (REFRESH_X, 74.0), &dir.join(format!("models-refresh-tip-{t}.bmp")));
    // the delete question, over the window
    w.set_asking("gemma-3-12b-it-Q4_K_M.gguf".into());
    w.set_asking_name("gemma-3-12b-it-Q4_K_M.gguf".into());
    w.set_question("gemma-3-12b-it-Q4_K_M.gguf (6.8 GB). This cannot be undone.".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-delete-{t}.bmp")));
    w.set_question("".into());
    // the download page
    w.set_page(1);
    w.set_repo("unsloth/gemma-3-4b-it-GGUF".into());
    w.set_hf_rows(ModelRc::new(VecModel::from(vec![
        row("gemma-3-4b-it-Q4_K_M.gguf", "2.5 GB", "", true, true),
        row("gemma-3-4b-it-Q8_0.gguf", "4.1 GB", "", true, false),
        row("gemma-3-4b-it-BF16-00001-of-00002.gguf", "7.8 GB", "not supported", false, false),
    ])));
    w.set_can_download(false);
    w.set_downloading(true);
    w.set_dl_status("1.2 of 2.5 GB · 41 MB/s · less than a minute left".into());
    w.set_dl_frac(0.48);
    shoot(win, &ui, 330, 900, &dir.join(format!("models-download-{t}.bmp")));
    // two files ticked: one after the other
    w.set_hf_rows(ModelRc::new(VecModel::from(vec![
        row("gemma-3-4b-it-Q4_K_M.gguf", "2.5 GB", "", false, true),
        row("mmproj-gemma-3-4b-f16.gguf", "851 MB", "", false, true),
        row("gemma-3-4b-it-Q8_0.gguf", "4.1 GB", "", false, false),
    ])));
    w.set_download_label("Download 2 files".into());
    w.set_dl_status("File 1 of 2: gemma-3-4b-it-Q4_K_M.gguf \u{b7} 1.2 of 2.5 GB \u{b7} 41 MB/s".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-batch-{t}.bmp")));
    // a cancelled download kept its part: it can be discarded
    w.set_downloading(false);
    w.set_can_download(true);
    w.set_download_label("Download".into());
    w.set_can_discard(true);
    w.set_dl_status("Cancelled \u{b7} 1.2 GB kept to resume".into());
    w.set_dl_frac(-1.0);
    shoot(win, &ui, 330, 900, &dir.join(format!("models-discard-{t}.bmp")));
    w.set_can_discard(false);
    // Strata's launchers
    w.set_page(0);
    tab(0);
    w.set_title("Launchers".into());
    w.set_facts("4 models".into());
    // two launchers of one model, told apart by their run configs' context
    let q = "qwen4-35b-a3b-ud-q4_k_xl";
    let no_delete = |r: FileRow| FileRow { deletable: false, ..r };
    let twin = |s: &str, note: &str, hint: &str| {
        FileRow { id: s.into(), hint: hint.into(), ..row(q, s, note, true, false) }
    };
    w.set_rows(ModelRc::new(VecModel::from(vec![
        twin("In use · 34.0 GB · run-qwen4-35b-512k.bat", "in use", "512K context"),
        twin("34.0 GB · run-qwen4-35b.bat", "", "256K context"),
        row("GLM-4.5-Air", "61.2 GB · run-glm.bat", "", true, true),
        FileRow { usable: false,
                  ..no_delete(row("gpt-oss-120b", "Model files missing · run-oss.bat", "", true, false)) },
    ])));
    shoot(win, &ui, 330, 900, &dir.join(format!("models-strata-{t}.bmp")));
    // off: the current launcher "Selected"
    w.set_serving(false);
    let mut off: Vec<FileRow> = w.get_rows().iter().collect();
    off[0].size = "Selected · 34.0 GB · run-qwen4-35b-512k.bat".into();
    w.set_rows(ModelRc::new(VecModel::from(off.clone())));
    shoot(win, &ui, 330, 900, &dir.join(format!("models-strata-off-{t}.bmp")));
    w.set_serving(true);
    hover_shot(win, &ui, (150.0, ROW2_Y), &dir.join(format!("models-strata-hover-{t}.bmp")));
    // sorted by drive, under headings; then the menu open over them
    w.set_sort(4);
    let under = |g: &str, n: &str, r: FileRow| FileRow { group: g.into(), group_note: n.into(), ..r };
    w.set_rows(ModelRc::new(VecModel::from(vec![
        under("Favourites", "1 model",
              FileRow { fav: true, ..row("GLM-4.5-Air", "61.2 GB · E: drive", "", true, true) }),
        under("C: drive", "2 models", row("swift-1.5-iq3_s", "79.4 GB · run-swift-iq3_s.bat", "", true, false)),
        row("swift-1.5-iq3_xxs", "72.2 GB · run-swift-iq3_xxs.bat", "", true, false),
        under("E: drive", "2 models", twin("In use · 34.0 GB · run-qwen4-35b-512k.bat", "in use", "512K context")),
        twin("34.0 GB · run-qwen4-35b.bat", "", "256K context"),
    ])));
    hover_shot(win, &ui, (150.0, 250.0), &dir.join(format!("models-sorted-{t}.bmp")));
    press_shot(win, &ui, (60.0, 118.0), &dir.join(format!("models-sort-menu-{t}.bmp")));
    // the open menu from the keys: from Drive up twice to Speed, Enter picks it
    let picked = Rc::new(std::cell::Cell::new(-1));
    let p = picked.clone();
    w.on_pick_sort(move |i| p.set(i));
    menu_keys(win, &ui, (60.0, 118.0));
    assert_eq!(picked.get(), 2, "the open sort menu takes the keys");
    // a row's context: the one in use with another one picked, then its menu
    w.set_sort(0);
    w.set_rows(ModelRc::new(VecModel::from(vec![
        FileRow { ctx: "512K".into(), apply: "Restart".into(), current: true, usable: false, deletable: false,
                  kept: "In use now, so it can't be deleted.".into(),
                  ..twin("In use · 34.0 GB · run-qwen4-35b.bat", "", "1M → 512K context") },
        FileRow { ctx: "1M".into(), vision: true, vision_on: true, tunable: true,
                  ..twin("59.8 GB · repetition penalty 1.07", "", "1M context") },
        FileRow { ctx: "512K".into(), ..twin("59.8 GB · run-qwen4-35b-q8.bat", "", "512K context") },
    ])));
    w.set_ctxs(strs(&["32K", "64K", "128K", "256K", "512K", "1M"]));
    w.set_ctx_at(5);
    hover_shot(win, &ui, (150.0, 160.0), &dir.join(format!("models-context-restart-{t}.bmp")));
    hover_shot(win, &ui, (150.0, ROW2_Y + 10.0), &dir.join(format!("models-context-{t}.bmp")));
    // its menu open (the row's choices asked for first; the strip stays open under it), then from the keys
    let (asked, picked) = (Rc::new(std::cell::RefCell::new(String::new())), Rc::new(std::cell::Cell::new(-1)));
    let (a, p) = (asked.clone(), picked.clone());
    w.on_open_context(move |id| *a.borrow_mut() = id.to_string());
    w.on_pick_context(move |i| p.set(i));
    context_menu(win, &ui, &dir.join(format!("models-context-menu-{t}.bmp")));
    assert_eq!((asked.borrow().as_str(), picked.get()), ("59.8 GB · repetition penalty 1.07", 4));
    // from the keys alone: Tab goes from row to row, C opens that row's menu, Enter picks, and the row has the focus
    asked.borrow_mut().clear();
    ui.show().unwrap();
    let key = |text: SharedString| {
        use slint::platform::WindowEvent;
        win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        win.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
        slint::platform::update_timers_and_animations();
    };
    use slint::platform::Key;
    for _ in 0..12 {
        if asked.borrow().is_empty() {
            key(Key::Tab.into());
            key("c".into());
        }
    }
    assert_eq!(asked.borrow().as_str(), "In use · 34.0 GB · run-qwen4-35b.bat", "the first row");
    picked.set(-1);
    for k in [Key::UpArrow, Key::UpArrow, Key::Return] {
        key(k.into());
    }
    assert_eq!(picked.get(), 3, "its menu has the keys");
    // past the second row, whose strip has just unfolded: its Context is no stop on the way to the third
    key(Key::Tab.into());
    key(Key::Tab.into());
    key("c".into());
    assert_eq!(asked.borrow().as_str(), "59.8 GB · run-qwen4-35b-q8.bat", "each Tab is the next row");
    key(Key::Escape.into());
    ui.hide().unwrap();
    tuning_panel(win, &ui, dir, t);
    fit_states(win, &ui, dir, t);
    w.set_rows(ModelRc::new(VecModel::from(off)));
    // delete on a Strata launcher: every file, and the other launcher that stops working
    let file = |n: &str, gib: u64| agent_start_core::model_files::ModelFile {
        path: format!(r"C:\Users\someone\Downloads\Strata-main\Strata-data\models\swift-IQ3_XXS\{n}"),
        name: n.into(), size: gib << 30, mtime_ns: 0 };
    let plan = agent_start_core::strata_delete::Plan {
        id: String::new(),
        launcher: "run-qwen4-35b.bat".into(),
        files: vec![file("trunk40.gguf", 22), file("Swift-Qwen3.8-Flash-Next-GSQ-RCO-IQ3_XXS-00002-of-00002.gguf", 11)],
        linked: vec![false, true],
        also: vec!["run-qwen4-35b-512k.bat".into()],
    };
    w.set_asking("34.0 GB · run-qwen4-35b.bat".into());
    w.set_asking_name("qwen4-35b-a3b-ud-q4_k_xl".into());
    let question = crate::models_page::delete_body(&agent_start_core::strata_delete::question(&plan));
    w.set_question(question.clone().into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-strata-delete-{t}.bmp")));
    w.set_question(format!("{question}\n{}", "\n• one-more-part-of-it.gguf (1.0 GB)".repeat(30)).into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-delete-long-{t}.bmp")));
    delete_panel(win, &ui, &question);
    w.set_question("".into());
    // Basalt's packs: a favourite first, the one in use; then looked at while another engine runs, the switch asked
    tab(2);
    w.set_title("nano".into());
    w.set_facts("3 models · 138.4 GB · 30 GB free".into());
    let nano = "NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2";
    let packs = |state: &str, current: bool| {
        let pack = |name: &str, size: &str| FileRow {
            ctx: "256K".into(), vision: true, vision_on: true,
            ..row(name, size, "", true, false)
        };
        vec![
            FileRow { fav: true, ..pack("Basalt-Small-30B", "18.2 GB") },
            no_delete(FileRow { current, usable: !current,
                                ..pack(nano, &format!("{state} · 58.8 GB")) }),
            pack("Basalt-Large-120B", "61.4 GB"),
        ]
    };
    w.set_rows(ModelRc::new(VecModel::from(packs("In use", true))));
    shoot(win, &ui, 330, 900, &dir.join(format!("models-basalt-{t}.bmp")));
    hover_shot(win, &ui, (150.0, 160.0), &dir.join(format!("models-basalt-hover-{t}.bmp")));
    let mut parked = packs("Last used", false);
    parked[1].kept = "Basalt starts this one next, so it can't be deleted. Use another Basalt model first.".into();
    w.set_rows(ModelRc::new(VecModel::from(parked)));
    hover_shot(win, &ui, (150.0, ROW2_Y), &dir.join(format!("models-kept-hover-{t}.bmp")));
    w.set_asking(nano.into());
    w.set_question(format!("Strata is running. Turn it off and switch to {nano}? Its apps come back; Basalt is not \
                            started.").into());
    w.set_confirm_label("Turn off and switch".into());
    w.set_confirm_deletes(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("models-switch-{t}.bmp")));
    w.set_question("".into());
    restart_row(win, &ui, dir, t);
    // llama.cpp with pictures off on the model in use: the switch is seen on the raised row, its projector is named
    tab(1);
    w.set_title("llama-models".into());
    w.set_facts("2 models · 24.1 GB · 212 GB free".into());
    let eyes = |r: FileRow, file: &str| FileRow { ctx: "Auto".into(), vision: true, projector: file.into(), ..r };
    w.set_rows(ModelRc::new(VecModel::from(vec![
        eyes(row("gemma-3-12b-it-Q4_K_M.gguf", "In use · 6.8 GB · 4-bit (Q4_K_M)", "in use", false, false),
             "mmproj-gemma-3-12b-f16.gguf"),
        eyes(row("Qwen2.5-VL-32B-Instruct-Q4_K_M.gguf", "17.3 GB · 4-bit (Q4_K_M)", "", true, false),
             "mmproj-Qwen2.5-VL-32B-Instruct-with-a-long-name-f16.gguf"),
    ])));
    hover_shot(win, &ui, (150.0, 160.0), &dir.join(format!("models-pictures-off-{t}.bmp")));
    hover_shot(win, &ui, (150.0, ROW2_Y + 10.0), &dir.join(format!("models-pictures-long-{t}.bmp")));
    // Basalt: pictures picked and not used yet, said with the strip folded; a pack without vision, no size set
    tab(2);
    w.set_title("nano".into());
    w.set_facts("2 models · 114.0 GB · 30 GB free".into());
    w.set_rows(ModelRc::new(VecModel::from(vec![
        FileRow { ctx: "256K".into(), vision: true, vision_on: false, apply: "Restart".into(), usable: false,
                  deletable: false, ..row(nano, "In use · Pictures on → off · 58.8 GB", "in use", false, false) },
        FileRow { ctx: "Default".into(), ..row("Mistral-5-Nano-Preview-MXFP4", "55.1 GB", "", true, false) },
    ])));
    hover_shot(win, &ui, (150.0, 160.0), &dir.join(format!("models-pictures-picked-{t}.bmp")));
    hover_shot(win, &ui, (150.0, ROW2_Y + 10.0), &dir.join(format!("models-pictures-none-{t}.bmp")));
    // empty
    tab(1);
    w.set_title("llama-models".into());
    w.set_facts("0 models · 0.0 GB · 212 GB free".into());
    w.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
    w.set_hint("No .gguf files in this folder yet · Download one".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("models-empty-{t}.bmp")));
}

/// Restart on the model in use: the question with "Don't ask again" (clicked), then what its row says.
fn restart_row(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let w = ui.global::<ModelsData>();
    let row = |id: &str, current: bool| FileRow {
        id: id.into(), name: id.into(), size: if current { "In use · 47.2 GB" } else { "18.2 GB" }.into(),
        selectable: true, usable: !current, current, tunable: true, ctx: "256K".into(), ..FileRow::default()
    };
    let first = "qwen4-35b-a3b-ud-q4_k_xl";
    w.set_tab(0);
    w.set_title("Launchers".into());
    w.set_facts("2 models".into());
    w.set_rows(ModelRc::new(VecModel::from(vec![row(first, true), row("gemma-5-27b", false)])));
    w.set_asking(first.into());
    w.set_question(crate::restart::question("Strata").into());
    w.set_confirm_label("Restart".into());
    w.set_keep_label("Not now".into());
    w.set_can_mute(true);
    let (wd, h) = (330u32, 900u32);
    win.set_size(slint::PhysicalSize::new(wd, h));
    ui.show().unwrap();
    frame(win, wd, h, &dir.join(format!("models-restart-ask-{t}.bmp")));
    // the tick, wherever the text above it ends: a click on its line sets it and nothing else
    let log = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    w.on_confirm(move || l.borrow_mut().push("confirm".into()));
    let l = log.clone();
    w.on_restart_answer(move |i| l.borrow_mut().push(format!("answer {i}")));
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        (0..3).for_each(|_| slint::platform::update_timers_and_animations());
    };
    click(60.0, RESTART_MUTE_Y);
    assert!(w.get_mute() && log.borrow().is_empty(), "\"Don't ask again\" is ticked, nothing restarts yet");
    frame(win, wd, h, &dir.join(format!("models-restart-ask-ticked-{t}.bmp")));
    click(50.0, RESTART_MUTE_Y + 36.0);
    assert_eq!(*log.borrow(), ["confirm"]);
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
    w.set_question("".into());
    w.set_can_mute(false);
    w.set_mute(false);
    w.set_keep_label("Keep".into());
    let say = |text: &str, tone: i32, frac: f32, answers: [&str; 3], overview: bool| {
        w.set_restart_text(text.into());
        w.set_restart_tone(tone);
        w.set_restart_frac(frac);
        w.set_restart_later(answers[0].into());
        w.set_restart_now(answers[1].into());
        w.set_restart_not(answers[2].into());
        w.set_restart_overview(overview);
    };
    let shot = |n: &str| shoot(win, ui, 330, 900, &dir.join(format!("models-restart-{n}-{t}.bmp")));
    say("Strata has to restart to use your changes. It is working on a reply: restarting now cuts it off.", 0, -1.0,
        ["When it's done", "Restart now", "Not now"], false);
    shot("busy");
    say("Restarting · loading experts into RAM…", 0, 0.4, [""; 3], false);
    shot("loading");
    say("Restarting · choose which apps to close on the Overview.", 1, -1.0, [""; 3], true);
    shot("apps");
    say("Restarted. Your changes are in use.", 0, -1.0, [""; 3], false);
    shot("done");
    say("Strata did not start again: the model does not fit in memory", 2, -1.0, [""; 3], false);
    shot("failed");
    say("", 0, -1.0, [""; 3], false);
}

/// The "Don't ask again" line of the sample restart question.
const RESTART_MUTE_Y: f32 = 261.0;
/// The buttons of the sample launcher's delete question.
const DELETE_Y: f32 = 459.0;
/// Where the off Overview's Memory legend sits (logical px): its line, and the model's entry on it.
const MEMORY_LEGEND_Y: f32 = 196.0;
const MODEL_LEGEND_X: f32 = 150.0;

/// Where the Models pictures point (logical px): the second row of the list, the refresh button.
const ROW2_Y: f32 = 202.0;
const REFRESH_X: f32 = 216.0;

/// The Models strip slides open under the pointer, stays open when the list is read again, and folds away after it.
fn strip_motion(win: &Rc<MinimalSoftwareWindow>) {
    use slint::platform::WindowEvent;
    let ui = AppWindow::new().unwrap();
    scheme(&ui, false);
    ui.global::<Theme>().set_motion(true);
    ui.set_view(1);
    let w = ui.global::<ModelsData>();
    let rows = |size: &str| -> Vec<FileRow> {
        ["a", "b", "c"].map(|n| FileRow { id: n.into(), name: n.into(), size: size.into(), selectable: true,
                                          usable: true, deletable: true, ..FileRow::default() }).to_vec()
    };
    w.set_rows(ModelRc::new(VecModel::from(rows("1 GB"))));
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
    win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(150.0, ROW2_Y) });
    reach(0);
    let part = reach(30);
    let open = reach(400);
    assert!(closed < part && part < open, "it slides: {closed}, {part}, {open}");
    assert!(crate::set_rows_in_place(w.get_rows(), rows("2 GB")).is_none());
    assert_eq!((reach(0), reach(30), reach(300)), (open, open, open), "the row under the pointer stays open");
    win.dispatch_event(WindowEvent::PointerExited);
    reach(0);
    assert_eq!(reach(400), closed, "and folds away");
    ui.hide().unwrap();
}

/// The window with the pointer resting at `at` (hover only, nothing pressed), drawn, then the pointer gone.
fn hover_shot(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, at: (f32, f32), path: &std::path::Path) {
    use slint::platform::WindowEvent;
    let (w, h) = (330u32, 900u32);
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.show().unwrap();
    win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(at.0, at.1) });
    frame(win, w, h, path);
    win.dispatch_event(WindowEvent::PointerExited);
    slint::platform::update_timers_and_animations();
    ui.hide().unwrap();
}

/// The delete question's answers: a second click right after it opened, its buttons, a click beside it, the keys.
fn delete_panel(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, question: &str) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let w = ui.global::<ModelsData>();
    let log = Rc::new(std::cell::RefCell::new(Vec::<&str>::new()));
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
    let settle = || (0..4).for_each(|_| slint::platform::update_timers_and_animations());
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        settle();
    };
    let key = |text: SharedString| {
        win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        win.dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    };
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
    let (yes, keep) = ((240.0, DELETE_Y), (140.0, DELETE_Y));
    ask();
    click(yes.0, yes.1);
    assert!(log.borrow().is_empty(), "the second click of a double click: {:?}", log.borrow());
    wait();
    for k in [Key::Return.into(), " ".into(), Key::Delete.into(), Key::Tab.into(), Key::Return.into()] {
        key(k);
    }
    click(150.0, 400.0);
    assert!(log.borrow().is_empty(), "no key says yes, and a click in the text is none: {:?}", log.borrow());
    click(yes.0, yes.1);
    assert_eq!(*log.borrow(), ["confirm"]);
    log.borrow_mut().clear();
    click(keep.0, keep.1);
    assert_eq!((log.borrow().as_slice(), w.get_question().as_str()), (["keep"].as_slice(), ""));
    ask();
    key(Key::Escape.into());
    assert_eq!(*log.borrow(), ["keep"], "Escape");
    ask();
    wait();
    click(165.0, 4.0);
    assert_eq!(*log.borrow(), ["keep"], "beside it");
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}

/// Tuning open on the second row: typing into a field, its buttons and Reset; then on the row in use.
/// Check fit on the second row: each state, the answer of each engine's kind, and an engine that is on.
fn fit_states(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    let w = ui.global::<ModelsData>();
    let row = w.get_rows().row_data(1).map(|r| r.id).unwrap_or_default();
    let answer = |verdict: &str, tone: i32, vram: &str, ram: &str, largest: &str, source: &str, note: &str| {
        w.set_fit_row(row.clone());
        w.set_fit_state(3);
        w.set_fit_verdict(verdict.into());
        w.set_fit_tone(tone);
        w.set_fit_vram(vram.into());
        w.set_fit_ram(ram.into());
        w.set_fit_largest(largest.into());
        w.set_fit_source(source.into());
        w.set_fit_note(note.into());
    };
    let shot = |name: &str| shoot(win, ui, 330, 900, &dir.join(format!("models-fit-{name}-{t}.bmp")));
    w.set_fit_row(row.clone());
    w.set_fit_state(1);
    shot("checking");
    answer("Needs system RAM", 0, "not known · 15.9 GB free", "about 37.6 GB needed · 39.8 GB free", "",
           "Measured on this PC, 20 Dec · 7 runs", "");
    shot("measured");
    answer("~4.0 GB short", 1, "not known · 15.9 GB free", "about 43.8 GB needed · 39.8 GB free", "",
           "Adjusted from this PC's runs, 20 Dec · 7 runs", "");
    shot("short");
    answer("Reads from SSD", 1, "about 15.9 GB needed · 15.9 GB free", "about 55.8 GB needed · 47.5 GB free",
           "up to 977,920 tokens", "Estimated by Basalt",
           "Basalt counts the picture reader in RAM; a patched Basalt may need less");
    shot("basalt");
    answer("Needs system RAM", 0, "about 14.2 GB needed · 14.2 GB free", "about 16.2 GB needed · 47.4 GB free",
           "up to 7,936 tokens fit in VRAM", "Estimated by llama.cpp", "");
    shot("llama");
    answer("Does not fit", 2, "about 5.4 GB needed · 4.0 GB free", "", "", "Estimated from Strata's rules",
           "The card needs 1.4 GB more free to start");
    shot("no");
    answer("Can't tell", 0, "", "", "", "", "Not known until the first start");
    shot("unknown");
    w.set_fit_state(4);
    w.set_fit_note("Basalt gave no plan within 60 seconds".into());
    shot("failed");
    // an engine is on: no check, and why; the strip is shown as when pointed at
    w.set_fit_state(0);
    w.set_fit_row("".into());
    w.set_fit_off("Turn the engine off to check".into());
    hover_shot(win, ui, (150.0, ROW2_Y + 10.0), &dir.join(format!("models-fit-off-{t}.bmp")));
    w.set_fit_off("".into());
    w.set_fit_note("".into());
}

fn tuning_panel(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, dir: &std::path::Path, t: &str) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let w = ui.global::<ModelsData>();
    // Keep this fixture focused on Tuning; the Models context fixture covers Context + Pictures + Tuning together.
    let rows: Vec<FileRow> = w.get_rows().iter().map(|r| FileRow { tunable: true, vision: false, ..r }).collect();
    let second = rows[1].id.clone();
    w.set_rows(ModelRc::new(VecModel::from(rows)));
    let lines: Vec<TuneLine> = agent_start_core::strata_sampling::KEYS
        .iter()
        .map(|k| (k.label, if k.id == "repetition_penalty" { "1.07" } else { "" }))
        .zip(["1", "0.95", "20", "0", "1", "0", "0", "64", ""]) // a Qwen4 that thinks (core::strata_defaults)
        .map(|((label, value), fallback)| TuneLine {
            label: label.into(), value: value.into(), wrong: "".into(), fallback: fallback.into(),
        })
        .collect();
    let lines = Rc::new(VecModel::from(lines));
    w.set_tune_lines(lines.clone().into());
    w.set_tune_set(true);
    let log = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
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
    w.on_delete(move |_| l.borrow_mut().push("delete".into()));
    let l = log.clone();
    w.on_open_folder(move |_| l.borrow_mut().push("folder".into()));
    let (wd, h) = (330u32, 900u32);
    win.set_size(slint::PhysicalSize::new(wd, h));
    ui.show().unwrap();
    let settle = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
        }
    };
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        win.dispatch_event(WindowEvent::PointerMoved { position });
        settle();
        win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        settle();
    };
    let key = |text: SharedString| {
        win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        win.dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    };
    win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(150.0, ROW2_Y + 10.0) });
    settle();
    frame(win, wd, h, &dir.join(format!("models-tuning-closed-{t}.bmp")));
    click(150.0, 292.0);
    frame(win, wd, h, &dir.join(format!("models-tuning-{t}.bmp")));
    assert_eq!(*log.borrow(), [format!("open {second}")], "the Tuning button");
    // the fifth line: its field, Delete at its end (not the row's), a value typed, then left with Tab
    log.borrow_mut().clear();
    // under Check fit's line (28 px and 6 px of spacing)
    const LINE: f32 = 504.0;
    click(200.0, LINE);
    key(Key::End.into());
    key(Key::Delete.into());
    key("0".into());
    // a shortcut the field has no use for
    win.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    key("o".into());
    win.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    assert_eq!(*log.borrow(), ["type 4 1.070"], "typed at once, and no key of the field did what it does on the row");
    key(Key::Tab.into());
    click(300.0, LINE);
    click(268.0, LINE);
    assert_eq!(log.borrow()[1..], ["step 4 true", "step 4 false"]);
    // the line's own Reset, left of its field: it is there only while a value is set
    click(130.0, LINE);
    assert_eq!(log.borrow().last().unwrap(), "type 4 ");
    frame(win, wd, h, &dir.join(format!("models-tuning-defaults-{t}.bmp")));
    let sent = log.borrow().len();
    click(130.0, LINE);
    assert_eq!(log.borrow().len(), sent, "nothing to reset: no button");
    let cleared = lines.row_data(4).unwrap();
    lines.set_row_data(4, TuneLine { value: "1.07".into(), ..cleared });
    let fine = lines.row_data(1).unwrap();
    let wrong = "Top P takes a number above 0 and up to 1".into();
    lines.set_row_data(1, TuneLine { value: "2".into(), wrong, ..fine.clone() });
    w.set_tune_leaves_file(true);
    settle();
    frame(win, wd, h, &dir.join(format!("models-tuning-error-{t}.bmp")));
    lines.set_row_data(1, fine);
    w.set_tuning(w.get_rows().row_data(0).unwrap().id);
    settle();
    frame(win, wd, h, &dir.join(format!("models-tuning-in-use-{t}.bmp")));
    let position = slint::LogicalPosition::new(150.0, 400.0);
    win.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -2000.0 });
    settle();
    frame(win, wd, h, &dir.join(format!("models-tuning-end-{t}.bmp")));
    win.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: 2000.0 });
    w.set_tuning("".into());
    w.set_tune_set(false);
    w.set_tune_leaves_file(false);
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}

/// The second row pointed at, its Context menu clicked open and drawn; then Up and Enter.
fn context_menu(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, path: &std::path::Path) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let (w, h) = (330u32, 900u32);
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.show().unwrap();
    let to = |x: f32, y: f32| {
        win.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
        slint::platform::update_timers_and_animations();
    };
    to(150.0, ROW2_Y + 10.0);
    frame(win, w, h, path);
    to(60.0, 292.0);
    let position = slint::LogicalPosition::new(60.0, 292.0);
    win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    to(250.0, 600.0); // away from the row: the open menu alone keeps its strip
    frame(win, w, h, path);
    for k in [Key::UpArrow, Key::Return] {
        win.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        win.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        slint::platform::update_timers_and_animations();
    }
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}

/// A click at `at` opens a menu; then Up, Up, Enter.
fn menu_keys(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, at: (f32, f32)) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    ui.show().unwrap();
    let position = slint::LogicalPosition::new(at.0, at.1);
    win.dispatch_event(WindowEvent::PointerMoved { position });
    win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    for k in [Key::UpArrow, Key::UpArrow, Key::Return] {
        win.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        win.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        slint::platform::update_timers_and_animations();
    }
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}

/// The window after a click at `at` (a menu opens), drawn, then the menu closed again.
fn press_shot(win: &Rc<MinimalSoftwareWindow>, ui: &AppWindow, at: (f32, f32), path: &std::path::Path) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (w, h) = (330u32, 900u32);
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        win.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        slint::platform::update_timers_and_animations();
    };
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.show().unwrap();
    click(at.0, at.1);
    frame(win, w, h, path);
    click(320.0, 820.0);
    win.dispatch_event(WindowEvent::PointerExited);
    ui.hide().unwrap();
}

fn settings(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    ui.set_view(3);
    let w = ui.global::<SettingsData>();
    let row =
        |label: &str, choices: &[&str], index: i32| ChoiceRow {
            label: label.into(), choices: strs(choices), index, enabled: true, hint: Default::default(),
        };
    let act = ["Turn llama.cpp off", "Ask", "Do nothing"];
    w.set_choices(ModelRc::new(VecModel::from(vec![
        row("When a game starts", &act, 0),
        row("When memory runs low", &act, 1),
        row("When that app closes", &["Ask", "Turn llama.cpp on", "Do nothing"], 0),
        row("When idle with no requests", &["Keep running", "15 min", "30 min", "1 hour", "2 hours"], 2),
    ])));
    w.set_reopen_after(true);
    w.set_skip_sweep(true);
    w.set_reply_toast(true); // on by default; "Restart after a crash" is off by default
    w.set_hermes_default(true);
    w.set_hermes_context(true);
    w.set_autostart(true);
    w.set_alias_supported(true);
    w.set_alias(true);
    w.set_alias_label("Keep Hermes' \u{201c}llama\u{201d} alias in step".into());
    w.set_protected(strs(&["obs64.exe", "Discord.exe"]));
    w.set_not_game(strs(&[]));
    w.set_engine_name("llama.cpp".into());
    w.set_is_llama(true);
    w.set_program(r"C:\llama.cpp\llama-server.exe".into());
    w.set_args(r#"-m "C:\My Models\Qwen3-30B-A3B-Q4_K_M.gguf" --port 9931 -c 32768"#.into());
    w.set_port_labels(strs(&["Same as Strata · 8080", "Own port · 9931"]));
    w.set_port_index(1);
    w.set_models_folder(r"C:\Users\me\Downloads\llama-models".into());
    w.set_tray(true);
    w.set_updates_daily(true);
    w.set_updates_available(true);
    w.set_version("v1.9.0".into());
    w.set_update_text("Up to date · v1.9.0".into());
    w.set_api_url("http://127.0.0.1:9931/v1".into());
    w.set_data_folder(r"C:\…\Roaming\AgentStart".into());
    w.set_sum_turning_on("Asks which apps to close if it may not fit".into());
    w.set_sum_behaviour("Games: turn llama.cpp off · memory: ask".into());
    w.set_sum_hermes("Default model · context breakdown · alias".into());
    w.set_sum_protected("2 apps never closed".into());
    w.set_sum_engine("llama.cpp · llama-server.exe".into());
    w.set_sum_about("v1.9.0 · Up to date".into());
    // Settings > Theme: Dark and Light are fixed; System follows the platform (here none answers, and the
    // standard widgets draw light), and switches back from a fixed one
    let th = ui.global::<Theme>();
    th.invoke_set_mode(2);
    assert!(th.get_dark(), "Dark");
    th.invoke_set_mode(1);
    assert!(!th.get_dark(), "Light");
    th.invoke_set_mode(0);
    assert!(!th.get_dark(), "System, with no answer from the platform: what the standard widgets draw");
    scheme(&ui, light);
    w.set_theme_index(if light { 1 } else { 2 });
    w.set_saved_flash(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-{t}.bmp")));
    w.set_saved_flash(false);
    // 1 turning on, 2 automatic actions, 3 engine, 4 Hermes, 5 updates and about, 6 protected apps
    for page in 1..=6 {
        w.set_page(page);
        shoot(win, &ui, 330, 900, &dir.join(format!("settings-p{page}-{t}.bmp")));
    }
    // Hermes left alone: its switch's line says why
    w.set_page(4);
    w.set_hermes_default_why("Left as it is: Hermes uses the openai-codex provider, not this PC's server".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-hermes-why-{t}.bmp")));
    w.set_hermes_default_why("".into());
    // the engine page with a refused argument under its field
    w.set_page(3);
    w.set_last_field("args".into());
    w.set_message("Not saved: --port needs a number".into());
    w.set_message_error(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-error-{t}.bmp")));
    // the engine page while the model starts: its fields wait, one line says why
    w.set_message("".into());
    w.set_message_error(false);
    w.set_engine_locked(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-locked-{t}.bmp")));
    w.set_engine_locked(false);
    // the engine page for Basalt: basalt.exe, its packs folder, Port, Context, Vision, Speculative decoding, extras
    {
        let keep = (w.get_engine_name(), w.get_program(), w.get_models_folder(), w.get_args(), w.get_port_labels(),
                    w.get_port_index());
        w.set_is_llama(false);
        w.set_is_basalt(true);
        w.set_engine_name("Basalt".into());
        w.set_program(r"D:\basalt-nano\basalt-nemochonk-nano\bin\basalt.exe".into());
        w.set_models_folder(r"D:\basalt-nano\models\nano".into());
        w.set_port_labels(strs(&["Same as Strata · 8080", "Same as llama.cpp · 9931", "Own port · 8090"]));
        w.set_port_index(2);
        w.set_ctx_labels(strs(&["16K tokens", "32K tokens", "64K tokens", "128K tokens", "256K tokens",
                                "512K tokens"]));
        w.set_ctx_index(4);
        w.set_vision_on(false);
        let setups = agent_start_core::basalt_launch::MEMORY_SETUPS;
        w.set_memory_labels(strs(&setups.map(|m| m.label)));
        w.set_memory_index(0);
        w.set_memory_hint(setups[0].hint.into());
        w.set_spec_labels(strs(&["Pack default", "Off (--spec 0)", "Up to 2 tokens (--spec 2)",
                                 "Up to 3 tokens (--spec 3)", "Up to 4 tokens (--spec 4)"]));
        w.set_spec_index(0);
        w.set_args("--conversation-cache-mib 768".into());
        w.set_page(3);
        shoot(win, &ui, 330, 900, &dir.join(format!("settings-basalt-{t}.bmp")));
        // each tuned Memory setup, then a mix of the user's own ("Custom")
        w.set_spec_index(1);
        for (i, name) in [(1, "full"), (2, "room")] {
            w.set_memory_index(i as i32);
            w.set_memory_hint(setups[i].hint.into());
            shoot(win, &ui, 330, 900, &dir.join(format!("settings-basalt-memory-{name}-{t}.bmp")));
        }
        let mut labels = setups.map(|m| m.label).to_vec();
        labels.push("Custom");
        w.set_memory_labels(strs(&labels));
        w.set_memory_index(3);
        w.set_memory_hint("Your own memory flags · picking a setup replaces them".into());
        shoot(win, &ui, 330, 900, &dir.join(format!("settings-basalt-memory-custom-{t}.bmp")));
        w.set_memory_labels(strs(&setups.map(|m| m.label)));
        w.set_memory_index(0);
        w.set_memory_hint(setups[0].hint.into());
        w.set_spec_index(0);
        // a typed flag that a control owns: refused under the field
        w.set_last_field("args".into());
        w.set_message("Use the Context choice for --max-context".into());
        w.set_message_error(true);
        shoot(win, &ui, 330, 900, &dir.join(format!("settings-basalt-error-{t}.bmp")));
        w.set_message("".into());
        w.set_message_error(false);
        w.set_is_basalt(false);
        w.set_is_llama(true);
        w.set_engine_name(keep.0);
        w.set_program(keep.1);
        w.set_models_folder(keep.2);
        w.set_args(keep.3);
        w.set_port_labels(keep.4);
        w.set_port_index(keep.5);
    }
    // protected apps, "Add a running app" open
    w.set_message("".into());
    w.set_message_error(false);
    w.set_page(6);
    w.set_running_open(true);
    w.set_running(strs(&["chrome.exe", "Code.exe", "Spotify.exe"]));
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-running-{t}.bmp")));
    // updates: a newer release was refused as unsigned; its page can be opened
    w.set_running_open(false);
    w.set_page(5);
    w.set_update_text("v1.10.0 is not signed · not installed".into());
    w.set_unsigned_page(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("settings-unsigned-{t}.bmp")));
}

fn history(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    ui.set_view(2);
    let w = ui.global::<HistoryData>();
    let bars: Vec<f32> = (0..30).map(|i| if i % 7 == 3 { 0.0 } else { ((i * 37) % 100) as f32 / 100.0 }).collect();
    w.set_bars(ModelRc::new(VecModel::from(bars)));
    w.set_axis(strs(&["16 Nov", "Tokens out per day", "Today"]));
    w.set_total_out("418K".into());
    w.set_total_requests("1,204".into());
    w.set_total_served("61h 5m".into());
    w.set_total_speed("42.7 tok/s".into());
    w.set_total_read("1,532 tok/s".into());
    w.set_total_first("0.84 s".into());
    w.set_total_energy("1,312 Wh over 61h 5m".into());
    w.set_model_names(strs(&["All models", "Qwen3-30B-A3B-Q4_K_M", "Qwen3.8-Flash…-UD-IQ3_XXS"]));
    w.set_model_notes(strs(&["", "401K out", "17K out"]));
    let fact = |l: &str, v: &str| HistFact { label: l.into(), value: v.into() };
    let model = |l: &str, out: &str, speed: &str, share: f32| HistModel {
        label: l.into(), out: out.into(), speed: speed.into(), share,
    };
    let day = |l: &str, line: &str, out: &str, models: Vec<HistModel>| HistDay {
        label: l.into(), line: line.into(), out: out.into(), requests: "38".into(), served: "2h 10m".into(),
        speed: "44.0 tok/s".into(), read: "1,532 tok/s".into(), first: "0.84 s".into(),
        facts: ModelRc::new(VecModel::from(vec![
            fact("Tokens in", "120K"), fact("GPU energy", "31.2 Wh over 2h 10m"),
            fact("Tokens per Wh", "1,240"),
        ])),
        note: crate::history_ui::energy_note("2h 10m").into(),
        models: ModelRc::new(VecModel::from(models)),
    };
    w.set_days(ModelRc::new(VecModel::from(vec![
        day("Today", "38 requests · 44.0 tok/s", "14.2K", vec![
            model("Qwen3-30B-A3B-Q4_K_M", "11K", "46.3 tok/s", 0.775),
            model("gemma-3-12b-it", "3,204", "36.1 tok/s", 0.225),
        ]),
        day("Yesterday", "112 requests · 40.2 tok/s", "38K", vec![
            model("Qwen3-30B-A3B-Q4_K_M", "38K", "40.2 tok/s", 1.0),
        ]),
        day("Fri 12 Dec", "0 requests", "–", vec![]),
        day("Thu 11 Dec", "64 requests · 41.9 tok/s", "21.7K", vec![]),
    ])));
    shoot(win, &ui, 330, 900, &dir.join(format!("history-{t}.bmp")));
    // the day page: Details closed, then open; a one-model day (no share bar)
    w.set_open_day(0);
    shoot(win, &ui, 330, 900, &dir.join(format!("history-day-{t}.bmp")));
    w.set_day_details(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("history-day-details-{t}.bmp")));
    w.set_day_details(false);
    w.set_open_day(1);
    shoot(win, &ui, 330, 900, &dir.join(format!("history-day-one-model-{t}.bmp")));
    // one model's history: its day has no list of models, its button names it
    w.set_model("Qwen3.8-Flash-Next-UD-IQ3_XXS".into());
    w.set_model_at(2);
    shoot(win, &ui, 330, 900, &dir.join(format!("history-model-day-{t}.bmp")));
    w.set_open_day(-1);
    shoot(win, &ui, 330, 900, &dir.join(format!("history-model-{t}.bmp")));
    w.set_model("".into());
    w.set_model_at(0);
    // a bar under the pointer: its day in the caption's place, lighter
    let caps: Vec<String> = (0..30).map(|i| format!("Sun 13 Dec · {} tokens out", agent_start_core::ui_text::count(1000.0 + i as f64))).collect();
    w.set_captions(ModelRc::new(VecModel::from(caps.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    win.set_size(slint::PhysicalSize::new(330, 700));
    ui.show().unwrap();
    win.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(150.0, 245.0) });
    let mut buf = vec![Rgb565Pixel(0); 330 * 700];
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, 330);
    });
    std::fs::write(dir.join(format!("history-hover-{t}.bmp")), bmp(&buf, 330, 700)).unwrap();
    win.dispatch_event(slint::platform::WindowEvent::PointerExited);
    ui.hide().unwrap();
    // nothing yet
    w.set_captions(strs(&[]));
    w.set_bars(ModelRc::new(VecModel::from(vec![0.0f32; 30])));
    w.set_days(ModelRc::new(VecModel::from(Vec::<HistDay>::new())));
    w.set_total_out("–".into());
    w.set_total_requests("0".into());
    w.set_total_served("–".into());
    w.set_total_speed("–".into());
    w.set_total_read("–".into());
    w.set_total_first("–".into());
    w.set_total_energy("–".into());
    w.set_model_names(strs(&["All models"]));
    w.set_table_note("No requests in the last 30 days".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("history-empty-{t}.bmp")));
}

/// Overview, a sub-page of Settings and History at 150% (the window scaled up as on a 150% Windows display).
fn scaled(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    let ui = AppWindow::new().unwrap();
    scheme(&ui, false);
    overview_figures(&ui);
    serving(&ui);
    set_pin(&ui, "vram", true);
    set_pin(&ui, "context", true);
    set_pin(&ui, "decode", true);
    shoot(win, &ui, 495, 1300, &dir.join("scaled150-overview-dark.bmp"));
    ui.set_view(3);
    ui.global::<SettingsData>().set_page(2);
    shoot(win, &ui, 495, 1300, &dir.join("scaled150-settings-dark.bmp"));
    win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.25 });
    ui.set_view(0);
    shoot(win, &ui, 413, 1100, &dir.join("scaled125-overview-dark.bmp"));
    win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
}

fn floats(v: &[f32]) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

/// The light or dark set for a picture, and no motion (a picture is the end state, not a frame of a fade).
fn scheme(ui: &AppWindow, light: bool) {
    ui.global::<Theme>().invoke_force_scheme(light);
    ui.global::<Theme>().set_motion(false);
    // the view made with the window started its fade-in with motion on: let it finish (animations advance only
    // when the platform is told the time has moved)
    std::thread::sleep(std::time::Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
}

/// The figures every Overview picture shares: 32 GB of RAM, 16 GB of video memory, the last 7 requests.
fn overview_figures(ui: &AppWindow) {
    ui.set_model_name("Qwen3-30B-A3B-Q4_K_M".into());
    ui.set_mem_number("21.0 of 32 GB".into());
    ui.set_mem_engine(0.30);
    ui.set_mem_apps(0.356);
    ui.set_legend_engine("Strata 9.6 GB".into());
    ui.set_legend_apps("Apps 11.4 GB".into());
    ui.set_legend_free("Free 11.0 GB".into());
    ui.set_vram_number("12.4 of 16 GB".into());
    ui.set_vram_frac(0.775);
    breakdown_view::show_ram(ui, Some((32768.0, 11264.0)), Some(9830.4), "Strata", Some(&many_apps()));
    breakdown_view::show_vram(ui, Some(&strata_vram(Some(9216.0))));
    ui.set_decode(floats(&[0.62, 0.8, 0.71, 0.9, 0.55, 0.84, 1.0]));
    ui.set_decode_value("41 tok/s".into());
    ui.set_prompt(floats(&[0.4, 0.75, 1.0, 0.6, 0.82, 0.5, 0.7]));
    ui.set_prompt_value("880 tok/s".into());
    ui.set_first_token(floats(&[0.3, 0.22, 1.0, 0.35, 0.28, 0.6, 0.26]));
    ui.set_first_token_value("0.84 s".into());
    ui.set_ctx_number("96K of 128K".into());
    engine_context(ui, true, "");
    ui.set_ctx_shown(true);
}

/// The process table grouped by private memory: many apps (the top five, Other apps) or a quiet PC.
fn many_apps() -> RamScan {
    let g = [("Google Chrome", 3900.0, 24), ("Code", 1850.0, 9), ("Discord", 820.0, 5), ("explorer", 410.0, 1),
             ("Slack", 380.0, 6), ("Spotify", 300.0, 4), ("OneDrive", 120.0, 1), ("notepad", 40.0, 1)];
    RamScan {
        groups: g.iter().map(|(n, mb, c)| AppRam { name: (*n).into(), mb: *mb, count: *c }).collect(),
        engine_mb: 0.0,
        engine_count: 0,
    }
}

fn few_apps() -> RamScan {
    RamScan { groups: vec![AppRam { name: "explorer".into(), mb: 380.0, count: 1 }], engine_mb: 0.0, engine_count: 0 }
}

/// Strata on a 16 GB card: its processes' counters (None: not read) with a few apps', the cache and the reserve
/// from its log.
fn strata_vram(engine_mb: Option<f64>) -> VramInputs {
    // dwm's impossible 63 GB is left out
    let apps = vec![
        ("NVIDIA Overlay.exe".to_string(), 620.0),
        ("Discord.exe".to_string(), 410.0),
        ("dwm.exe".to_string(), 64512.0),
    ];
    VramInputs {
        total_mb: 16384.0,
        used_mb: 12697.6,
        gpu: engine_mb.map(|e| GpuUse { engine: vec![e], apps }),
        cache_gib: Some(7.59),
        reserve_mib: Some(1280.0),
        engine_on: true,
        engine_name: "Strata".into(),
    }
}

/// The engine's own split (no Hermes): prompt and replies, or one figure.
fn engine_context(ui: &AppWindow, split: bool, why: &str) {
    let parts = split.then_some((80_896.0, 17_408.0));
    breakdown_view::show_context(ui, &breakdowns::context_from_engine(98_304.0, 131_072.0, parts, why));
}

/// Hermes' answer, from the recorded fixture core's tests read.
fn hermes_context(ui: &AppWindow) {
    let h = breakdowns::parse_hermes(include_str!("../../core/tests/hermes/live.json")).unwrap();
    breakdown_view::show_context(ui, &breakdowns::context_from_hermes(&h));
    ui.set_ctx_number("235.2K of 1M".into());
}

/// The three breakdowns open and closed: the context (Hermes' categories, their files, the engine's fallback), the
/// RAM bar with many and few apps, the VRAM bar with Strata's parts and with the engine off.
fn breakdown_pictures(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    overview_figures(&ui);
    serving(&ui);
    set_pin(&ui, "context", true);
    set_pin(&ui, "vram", false);
    hermes_context(&ui);
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-hermes-collapsed-{t}.bmp")));
    ui.set_ctx_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-hermes-open-{t}.bmp")));
    ui.set_ctx_files_open(true);
    shoot(win, &ui, 330, 1000, &dir.join(format!("ctx-hermes-files-{t}.bmp")));
    ui.set_ctx_files_open(false);
    ui.set_ctx_number("96K of 128K".into());
    engine_context(&ui, true, "");
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-engine-open-{t}.bmp")));
    // the fallback while the switch is on and Hermes is not reachable: the reason in the source line
    engine_context(&ui, true, Why::NotRunning.words());
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-fallback-open-{t}.bmp")));
    ui.set_ctx_open(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-fallback-collapsed-{t}.bmp")));
    engine_context(&ui, true, "");
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-engine-collapsed-{t}.bmp")));
    // between requests and after Strata's idle unload: the last request's figure, labelled
    ui.set_ctx_note("last request".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-last-request-{t}.bmp")));
    // serving, before the first request: an empty bar
    ui.set_ctx_note("".into());
    ui.set_ctx_number("0 of 1M".into());
    breakdown_view::show_context(&ui, &breakdowns::context_from_engine(0.0, 1_048_576.0, None, ""));
    shoot(win, &ui, 330, 900, &dir.join(format!("ctx-empty-{t}.bmp")));
    ui.set_ctx_number("96K of 128K".into());
    engine_context(&ui, true, "");
    // RAM: many apps, then a quiet PC with the engine off
    set_pin(&ui, "context", false);
    ui.set_ram_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("ram-many-{t}.bmp")));
    ui.set_serving(false);
    ui.set_state_title("Off".into());
    ui.set_state_tone(0);
    ui.set_status_detail("".into());
    ui.set_legend_engine("".into());
    ui.set_legend_apps("Apps 3.6 GB".into());
    ui.set_legend_free("Free 28.4 GB".into());
    ui.set_mem_number("3.6 of 32 GB".into());
    breakdown_view::show_ram(&ui, Some((32768.0, 29081.6)), None, "Strata", Some(&few_apps()));
    shoot(win, &ui, 330, 900, &dir.join(format!("ram-few-{t}.bmp")));
    ui.set_ram_open(false);
    // VRAM: Strata's parts while serving, then the engine off (display and other apps only)
    overview_figures(&ui);
    serving(&ui);
    set_pin(&ui, "vram", true);
    ui.set_vram_open(true);
    breakdown_view::show_ram(&ui, Some((32768.0, 11264.0)), Some(9830.4), "Strata", Some(&many_apps()));
    shoot(win, &ui, 330, 900, &dir.join(format!("vram-strata-{t}.bmp")));
    breakdown_view::show_vram(&ui, Some(&strata_vram(None)));
    shoot(win, &ui, 330, 900, &dir.join(format!("vram-nocounters-{t}.bmp")));
    ui.set_serving(false);
    ui.set_state_title("Off".into());
    ui.set_state_tone(0);
    ui.set_status_detail("".into());
    ui.set_vram_number("1.6 of 16 GB".into());
    ui.set_vram_frac(0.1);
    let mut off = strata_vram(None);
    (off.engine_on, off.used_mb) = (false, 1638.4);
    breakdown_view::show_vram(&ui, Some(&off));
    shoot(win, &ui, 330, 900, &dir.join(format!("vram-off-{t}.bmp")));
}

/// Pins or unpins one stat as its pin button does (pinned: last above the group's header; unpinned: first in it).
fn set_pin(ui: &AppWindow, key: &str, on: bool) {
    let now: Vec<i32> = ui.get_stat_slots().iter().collect();
    let pinned = now.iter().position(|s| *s == crate::panels::MORE).is_some_and(|more| {
        now[..more].contains(&(crate::panels::DEFAULT_ORDER.iter().position(|d| *d == key).unwrap() as i32))
    });
    if pinned != on {
        crate::show_stat_slots(ui, &crate::panels::toggle(&now, key));
    }
}

/// Draws the window as it is now, without hiding it (a pointer held down stays down).
fn frame(win: &Rc<MinimalSoftwareWindow>, w: u32, h: u32, path: &std::path::Path) {
    let mut buf = vec![Rgb565Pixel(0); (w * h) as usize];
    slint::platform::update_timers_and_animations();
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    std::fs::write(path, bmp(&buf, w, h)).unwrap();
}

/// Overview's stats dragged with the pointer, as the user does it: a still press is a click on the
/// label, then a press anywhere on the stat that moves: mid-drag (the stat
/// lifted, the drop line in the gap), and the order after the drop (Video memory dragged across the group's header,
/// unpinned, between Generating and Reading prompt). The window's callback does what main.rs does.
fn stats_drag(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    overview_figures(&ui);
    serving(&ui);
    set_pin(&ui, "vram", true);
    ui.set_expanded(true);
    let weak = ui.as_weak();
    ui.on_stat_move(move |from, to| {
        let Some(ui) = weak.upgrade() else { return };
        let now: Vec<i32> = ui.get_stat_slots().iter().collect();
        crate::show_stat_slots(&ui, &crate::panels::move_slot(&now, from as usize, to as usize).0);
    });
    assert_eq!(ui.get_stat_slots().iter().collect::<Vec<_>>(), vec![0, 1, 6, 2, 3, 4, 5]);
    let (w, h) = (330u32, 900u32);
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.show().unwrap();
    let at = |x: f32, y: f32| slint::LogicalPosition::new(x, y);
    // a press on Video memory's label that does not move is a click: it opens the label's list, nothing moves
    let click = |x: f32, y: f32| {
        win.dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        win.dispatch_event(WindowEvent::PointerPressed { position: at(x, y), button: PointerEventButton::Left });
        win.dispatch_event(WindowEvent::PointerMoved { position: at(x + 2.0, y + 3.0) });
        win.dispatch_event(WindowEvent::PointerReleased { position: at(x + 2.0, y + 3.0), button: PointerEventButton::Left });
        slint::platform::update_timers_and_animations();
    };
    click(40.0, VRAM_LABEL_Y);
    assert!(ui.get_vram_open(), "a still press on the label is the label's click");
    assert_eq!(ui.get_stat_slots().iter().collect::<Vec<_>>(), vec![0, 1, 6, 2, 3, 4, 5], "a click moves nothing");
    click(40.0, VRAM_LABEL_Y);
    assert!(!ui.get_vram_open());
    // pressed on the label (anywhere on the stat would do) and moved down to the lower half of Generating
    win.dispatch_event(WindowEvent::PointerMoved { position: at(60.0, VRAM_LABEL_Y) });
    win.dispatch_event(WindowEvent::PointerPressed { position: at(60.0, VRAM_LABEL_Y), button: PointerEventButton::Left });
    for y in [VRAM_LABEL_Y + 10.0, VRAM_LABEL_Y + 60.0, DROP_Y - 20.0, DROP_Y] {
        win.dispatch_event(WindowEvent::PointerMoved { position: at(60.0, y) });
        slint::platform::update_timers_and_animations();
    }
    frame(win, w, h, &dir.join(format!("stats-drag-{t}.bmp")));
    win.dispatch_event(WindowEvent::PointerReleased { position: at(60.0, DROP_Y), button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerExited);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_stat_slots().iter().collect::<Vec<_>>(), vec![0, 6, 2, 3, 1, 4, 5], "vram dropped after Generating: across the header, unpinned");
    assert!(!ui.get_vram_open(), "the drag was no click");
    frame(win, w, h, &dir.join(format!("stats-reordered-{t}.bmp")));
    // from the keys: Tab reaches Memory (a ring around it); Down moves it past the group's header (unpinned), and the
    // focus follows it
    let key = |k: slint::platform::Key| {
        win.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        win.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        slint::platform::update_timers_and_animations();
    };
    key(slint::platform::Key::Tab);
    key(slint::platform::Key::DownArrow);
    assert_eq!(ui.get_stat_slots().iter().collect::<Vec<_>>(), vec![6, 0, 2, 3, 1, 4, 5], "Down crossed the header");
    frame(win, w, h, &dir.join(format!("stats-keys-{t}.bmp")));
    key(slint::platform::Key::UpArrow);
    assert_eq!(ui.get_stat_slots().iter().collect::<Vec<_>>(), vec![0, 6, 2, 3, 1, 4, 5], "Up pinned it again");
    ui.hide().unwrap();
}

/// Where stats_drag points (logical px, from the picture overview-fold with Video memory pinned): Video memory's
/// label row (its first 60 px: the label and its fold chevron), and the lower half of the Generating row under More stats.
const VRAM_LABEL_Y: f32 = 244.0;
const DROP_Y: f32 = 458.0;

fn serving(ui: &AppWindow) {
    ui.set_state_title("Serving".into());
    ui.set_state_tone(1);
    ui.set_status_detail("Strata · up 2h 14m".into());
    ui.set_serving(true);
    ui.set_busy(false);
}

/// Overview in every state, in the light or dark set: serving (everything pinned), serving with the default pins
/// and the fold open, loading, off, an error, the apps-to-close list, nearly full video memory with the GPU-fit
/// warning and an update question.
fn overview(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    overview_figures(&ui);
    serving(&ui);
    for k in ["memory", "vram", "context", "decode", "prompt", "first_token"] {
        set_pin(&ui, k, true);
    }
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-serving-{t}.bmp")));
    // the pins show only on the stat under the pointer (or with the focus): Video memory hovered, the others not
    hover_shot(win, &ui, (120.0, VRAM_LABEL_Y + 20.0), &dir.join(format!("overview-pin-hover-{t}.bmp")));
    // the default pins (memory only): the others in the group, closed ("5 more"), then open
    set_pin(&ui, "vram", false);
    set_pin(&ui, "context", false);
    set_pin(&ui, "decode", false);
    set_pin(&ui, "prompt", false);
    set_pin(&ui, "first_token", false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-default-{t}.bmp")));
    ui.set_expanded(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-fold-{t}.bmp")));
    // nothing pinned: every stat in the group, closed then open
    set_pin(&ui, "memory", false);
    ui.set_expanded(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-none-pinned-{t}.bmp")));
    ui.set_expanded(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-none-pinned-open-{t}.bmp")));
    ui.set_expanded(false);
    set_pin(&ui, "memory", true);
    // loading: Cancel, the waiting line
    set_pin(&ui, "vram", true);
    set_pin(&ui, "decode", true);
    ui.set_serving(false);
    ui.set_busy(true);
    ui.set_state_title("Loading".into());
    ui.set_state_tone(2);
    ui.set_status_detail("Strata · 0:42".into());
    ui.set_load_frac(0.55);
    ui.set_load_line("experts into RAM · about 45 GB · usually 1:05".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-loading-{t}.bmp")));
    // the engine log says it loads the slow way
    ui.set_status_detail("Strata · 0:51".into());
    ui.set_load_line("Low-RAM mode · reading experts from SSD · slower".into());
    ui.set_load_warn(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-loading-lowram-{t}.bmp")));
    ui.set_load_frac(-1.0);
    ui.set_load_warn(false);
    // serving in Low-RAM mode: an amber dot and the corner say it
    ui.set_busy(false);
    ui.set_serving(true);
    ui.set_state_title("Serving".into());
    ui.set_status_detail("Strata · Low-RAM mode".into());
    ui.set_slow_line("Reading from SSD (slower) · ~4.4 GB short".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-lowram-{t}.bmp")));
    // Memory's open list says why: the engine log's reason, and the fix it names as text to copy
    ui.set_ram_open(true);
    ui.set_slow_why("Strata locked a 10.7 GB lookup table in RAM first".into());
    ui.set_slow_fix("Fix: set STRATA_PLE_AUTO_RAM=0 for this model".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-lowram-why-{t}.bmp")));
    ui.set_slow_fix("".into());
    ui.set_slow_why("Other apps use 28 GB".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-lowram-apps-{t}.bmp")));
    ui.set_slow_why("".into());
    ui.set_slow_line("".into());
    ui.set_ram_open(false);
    // a note with its reason: both lines wrap, nothing is cut (the app joins them with " · ")
    let note = agent_start_core::alias_controller::alias_note(
        "Hermes alias not updated: hermes exited with code 1 (its settings file could not be written)");
    crate::show_message(&ui, &note.replace('\n', " · "));
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-hermes-note-{t}.bmp")));
    crate::show_message(&ui, "");
    // the polls keep failing: the speeds say so
    ui.set_metrics_down(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-nometrics-{t}.bmp")));
    ui.set_metrics_down(false);
    // stopping: a greyed "Stopping…" that does nothing
    ui.set_serving(false);
    ui.set_busy(true);
    ui.set_stopping(true);
    ui.set_state_title("Stopping".into());
    ui.set_status_detail("Strata".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-stopping-{t}.bmp")));
    ui.set_stopping(false);
    ui.set_busy(false);
    ui.set_serving(true);
    ui.set_state_title("Serving".into());
    // an agent between two requests: its tool runs
    crate::show_warning(&ui, "");
    ui.set_state_tone(1);
    ui.set_status_detail("Strata · Agent running web_search".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-tool-{t}.bmp")));
    ui.set_state_tone(2);
    ui.set_serving(false);
    ui.set_busy(true);
    // off: Turn on, no engine segment
    ui.set_busy(false);
    ui.set_state_title("Off".into());
    ui.set_state_tone(0);
    ui.set_status_detail("Strata".into());
    ui.set_mem_engine(0.0);
    ui.set_mem_number("11.4 of 32 GB".into());
    breakdown_view::show_ram(&ui, Some((32768.0, 21094.4)), None, "Strata", Some(&many_apps()));
    ui.set_legend_engine("".into());
    ui.set_legend_free("Free 20.6 GB".into());
    // the would-be model on the Memory bar, as main.rs draws it from core::breakdowns::model_bar (32 GB, 20.6 free)
    use agent_start_core::fit_badge::Fit;
    let model = |need_gb: f64, fit: Fit| {
        match breakdowns::model_bar(Some(need_gb * 1024.0), 32768.0, 21094.4, Some(&fit)) {
            Some(b) => {
                ui.set_model_start(b.start as f32);
                ui.set_model_width(b.width as f32);
                ui.set_model_warn(b.warn);
                ui.set_model_legend(b.legend.into());
                ui.set_model_legend_short(b.legend_short.into());
                let after =
                    if b.warn { String::new() } else { format!("Free after {:.1} GB", b.free_after_mb / 1024.0) };
                ui.set_legend_free_after(after.into());
            }
            None => ui.set_model_width(-1.0),
        }
        // Free: what is free right now, whatever the model would take
        ui.set_legend_free("Free 20.6 GB".into());
        let short = match &fit {
            f @ Fit::Short(_) => format!("{} of RAM", f.word()),
            Fit::Ssd | Fit::Maybe => "May read from SSD".to_string(),
            _ => String::new(),
        };
        ui.set_fit_line(short.into());
        ui.set_fit_tone(1);
    };
    model(10.0, Fit::Fits);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-{t}.bmp")));
    // the pointer on the model's legend entry: Free says what the model would leave; short: Free unchanged
    hover_shot(win, &ui, (MODEL_LEGEND_X, MEMORY_LEGEND_Y), &dir.join(format!("overview-off-free-after-{t}.bmp")));
    model(24.6, Fit::Short(4.0));
    hover_shot(win, &ui, (MODEL_LEGEND_X + 20.0, MEMORY_LEGEND_Y),
               &dir.join(format!("overview-off-free-after-short-{t}.bmp")));
    model(10.0, Fit::Fits);
    model(24.6, Fit::Short(4.0));
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-short-{t}.bmp")));
    for (k, need, fit) in [("fits", 10.0, Fit::Fits), ("short", 24.6, Fit::Short(4.0)), ("ssd", 14.0, Fit::Ssd),
                           ("unknown", 14.0, Fit::Unknown), ("maybe", 14.0, Fit::Maybe)]
    {
        model(need, fit);
        shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-fit-{k}-{t}.bmp")));
    }
    // the owner's short case, as main.rs words it on a 64 GB PC: one line, Apps whole
    model(24.6, Fit::Short(2.4));
    ui.set_legend_apps("Apps 34.8 GB".into());
    ui.set_model_legend("Model ~31 GB · 2.4 GB short".into());
    ui.set_model_legend_short("Model ~31 GB \u{2212}3 GB".into());
    ui.set_legend_free("Free 29.2 GB".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-fit-short-64-{t}.bmp")));
    ui.set_legend_apps("Apps 11.4 GB".into());
    // long figures on a 330 px line: the Apps entry elides, the model's words stay whole, still one line
    model(14.0, Fit::Ssd);
    ui.set_legend_apps("Apps 104.6 GB".into());
    ui.set_model_legend("Model ~131 GB · may use SSD".into());
    ui.set_model_legend_short("Model ~131 GB · SSD".into());
    ui.set_legend_free("Free 123.4 GB".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-fit-long-{t}.bmp")));
    ui.set_legend_apps("Apps 11.4 GB".into());
    ui.set_legend_free("Free 20.6 GB".into());
    // Memory unpinned with the group closed: a model that does not fit says so under the engine block
    model(24.6, Fit::Short(4.0));
    set_pin(&ui, "memory", false);
    ui.set_expanded(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-memory-folded-{t}.bmp")));
    ui.set_expanded(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-memory-group-open-{t}.bmp")));
    ui.set_expanded(false);
    set_pin(&ui, "memory", true);
    ui.set_fit_line("".into());
    ui.set_model_width(-1.0);
    ui.set_legend_free("Free 20.6 GB".into());
    // the engine stopped by itself: the state, the run log's telling lines, Open log, Restart
    ui.set_state_title("Stopped unexpectedly".into());
    ui.set_state_tone(3);
    ui.set_status_detail("Strata · exit code 0xC0000005".into());
    crate::show_message(&ui, "RuntimeError: CUDA error: an illegal memory access was encountered\nstrata serve: the \
                              engine process ended");
    ui.set_message_is_error(true);
    ui.set_message_link("Open log".into());
    ui.set_main_label("Restart".into());
    ui.set_apps_closed_text("Brave, Discord were closed last time".into());
    ui.set_apps_can_reopen(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-crashed-{t}.bmp")));
    ui.set_apps_closed_text("".into());
    ui.set_apps_can_reopen(false);
    crate::show_message(&ui, "");
    ui.set_message_link("".into());
    ui.set_main_label("".into());
    ui.set_state_title("Off".into());
    ui.set_state_tone(0);
    ui.set_status_detail("Strata".into());
    // the Apps section: only the reopen row (what the last turn-off closed and freed), then both rows, then a
    // reopen running (its progress, no button)
    ui.set_apps_closed_text("Brave was closed last time".into());
    ui.set_apps_can_reopen(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-reopen-{t}.bmp")));
    ui.set_apps_closed_text("Reopening apps 1/2 · Brave started".into());
    ui.set_apps_can_reopen(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-apps-reopening-{t}.bmp")));
    ui.set_apps_closed_text("".into());
    // nothing set up yet: the button opens the model picker
    ui.set_state_title("Not set up".into());
    ui.set_model_name("Strata".into());
    ui.set_main_label("Choose launcher".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-setup-{t}.bmp")));
    ui.set_main_label("".into());
    ui.set_model_name("Qwen3-30B-A3B-Q4_K_M".into());
    ui.set_state_title("Off".into());
    // an error: the state says so in a word, the full message wraps under the block
    ui.set_state_title("Can't turn on".into());
    ui.set_state_tone(3);
    crate::show_message(&ui, "The launcher C:\\Strata\\run-qwen.bat names a Python that is not there any more · \
                              choose the launcher again in Settings");
    ui.set_message_is_error(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-error-{t}.bmp")));
    // a failed start: its log opens from the line under the message
    crate::show_message(&ui, "llama-server.exe ended (exit code 1) · error loading model: tensor 'blk.0' has wrong \
                              shape");
    ui.set_message_link("Open log".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-failed-{t}.bmp")));
    ui.set_message_link("".into());
    crate::show_message(&ui, "");
    // closing apps before a start
    ui.set_state_title("Preparing".into());
    ui.set_state_tone(2);
    ui.set_status_detail("Strata".into());
    ui.set_busy(true);
    // "Free up RAM first?": one verdict, App / RAM / Video columns ("–" under 0.1 GB), the open-windows line only
    // under a ticked app with windows, Reopen afterwards, one primary and one secondary button
    let rows = [("Brave Browser", "3.9 GB", "0.4 GB", true, true), ("Steam", "1.2 GB", "0.2 GB", true, false),
                ("Spotify", "1.0 GB", "–", false, false)];
    ui.set_sweep_go_label("Close 2 & start · 5.1 GB".into());
    ui.set_sweep_go_enabled(true);
    ui.set_sweep_live("~10.0 GB short: will read from SSD".into());
    ui.set_sweep_live_warn(true);
    ui.set_reopen_after(true);
    ui.set_sweep_rows(ModelRc::new(VecModel::from(
        rows.iter()
            .map(|(n, r, v, c, u)| SweepRow { name: (*n).into(), ram: (*r).into(), vram: (*v).into(), checked: *c,
                                              unsaved: *u })
            .collect::<Vec<_>>(),
    )));
    ui.set_sweep_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-sweep-{t}.bmp")));
    ui.set_sweep_live("Enough RAM for full speed".into());
    ui.set_sweep_live_warn(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-sweep-enough-{t}.bmp")));
    ui.set_sweep_open(false);
    // serving with the card nearly full: the warning line, the amber bar, and an update question
    serving(&ui);
    crate::show_message(&ui, "");
    ui.set_vram_number("15.6 of 16 GB".into());
    ui.set_vram_frac(0.975);
    crate::show_warning(&ui, crate::fit_probe::GPU_FIT_SERVING);
    ui.set_update_note("Install v1.14.0 (19 MB)? The app restarts; Strata keeps running".into());
    ui.set_update_action("Install".into());
    ui.set_update_asking(true);
    engine_context(&ui, false, "");
    ui.set_ctx_tone(1);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-warn-{t}.bmp")));
    // the per-app RAM list open
    crate::show_warning(&ui, "");
    ui.set_update_note("".into());
    ui.set_update_asking(false);
    set_pin(&ui, "vram", false);
    set_pin(&ui, "decode", false);
    ui.set_ram_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-ram-{t}.bmp")));
    ui.set_ram_open(false);
    // Turn off while a reply runs: the busy question, in place (busy_dialog.py)
    ui.set_status_detail("Strata · 312 tokens · 41.2 tok/s".into());
    ui.set_state_title("Generating".into());
    ask(&ui, ["Strata is busy", "", "Stopping now cuts this reply off.", "Turn off when it's done",
              "Turn off now", "Keep running"], true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-busy-{t}.bmp")));
    // "when it's done": the line with its Cancel, and the button stops now
    ask(&ui, ["", "", "", "", "", ""], false);
    ui.set_pending_line("Turns off after this reply".into());
    ui.set_main_label("Stop now".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-pending-{t}.bmp")));
    ui.set_pending_line("".into());
    ui.set_main_label("".into());
    // Exit from the tray while it serves (main.quit_app)
    ask(&ui, ["Turn Strata off before exit?", "",
              "Exit can leave Strata running: it keeps its memory until you turn it off.", "Turn off and exit",
              "Exit, keep Strata on", "Cancel"], false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-exit-{t}.bmp")));
    ask(&ui, ["", "", "", "", "", ""], false);
}

/// A question in place: title, activity line, note, and the three answers.
fn ask(ui: &AppWindow, t: [&str; 6], danger: bool) {
    ui.set_ask_title(t[0].into());
    ui.set_ask_line(t[1].into());
    ui.set_ask_note(t[2].into());
    ui.set_ask_a(t[3].into());
    ui.set_ask_b(t[4].into());
    ui.set_ask_b_danger(danger);
    ui.set_ask_c(t[5].into());
}

#[test]
#[ignore]
fn window_pictures() {
    let Ok(dir) = std::env::var("AGENT_START_SHOT_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(win.clone()))).unwrap();
    strip_motion(&win);
    for light in [false, true] {
        overview(&win, &dir, light);
        stats_drag(&win, &dir, light);
        breakdown_pictures(&win, &dir, light);
        picker(&win, &dir, light);
        models(&win, &dir, light);
        history(&win, &dir, light);
        settings(&win, &dir, light);
    }
    scaled(&win, &dir);
    // the tray icon in its four states, 4x
    for tone in 0..4 {
        let rgba = crate::tray_icon_rgba(tone);
        let s = crate::TRAY_PX as usize;
        let mut buf = Vec::new();
        for y in 0..s * 4 {
            for x in 0..s * 4 {
                let p = &rgba[((y / 4) * s + x / 4) * 4..][..4];
                let a = p[3] as u32;
                let mix = |c: u8, bg: u32| ((c as u32 * a + bg * (255 - a)) / 255) as u16;
                let (r, g, b) = (mix(p[0], 0xf0), mix(p[1], 0xf0), mix(p[2], 0xf0));
                buf.push(Rgb565Pixel((r >> 3) << 11 | (g >> 2) << 5 | b >> 3));
            }
        }
        std::fs::write(dir.join(format!("tray-{tone}.bmp")), bmp(&buf, (s * 4) as u32, (s * 4) as u32)).unwrap();
    }
}
