//! Pictures of the windows for review, drawn offscreen by Slint's software renderer (no window, no process, no
//! data folder). Run on demand:
//!   AGENT_START_SHOT_DIR=<folder> cargo test -p agent-start window_pictures -- --ignored
//! One test draws every window in turn (Slint takes one platform per process).

use crate::{
    AppWindow, ChoiceRow, FileRow, HistRow, HistoryData, ModelsData, PickRow, PickerData, RamRow, SettingsData, SweepRow,
    Theme,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

struct Offscreen(Rc<MinimalSoftwareWindow>);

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
    w.set_engines(strs(&["Strata", "llama.cpp"]));
    w.set_engine_index(1);
    w.set_source(r"Models in C:\Users\me\Downloads\llama-models".into());
    let rows = [("Qwen3-30B-A3B-Q4_K_M", "17.3 GB", true), ("gemma-3-12b-it-Q4_K_M", "6.8 GB", false),
                ("Qwen3-30B-A3B-Q4_K_M", "17.3 GB · Other", false)];
    w.set_rows(ModelRc::new(VecModel::from(
        rows.iter().map(|(l, d, c)| PickRow { label: (*l).into(), detail: (*d).into(), current: *c }).collect::<Vec<_>>(),
    )));
    w.set_chosen(1);
    w.set_ctx_labels(strs(&["Auto (llama.cpp decides)", "8K tokens", "16K tokens", "32K tokens"]));
    w.set_ctx_index(3);
    w.set_vision_possible(true);
    w.set_vision_on(true);
    w.set_vision_label("Pictures · mmproj-gemma-3-12b-f16".into());
    w.set_message("llama.cpp is on: switching turns it off and starts the new model".into());
    w.set_can_apply(true);
    w.set_apply_label("Switch (restarts it)".into());
    w.set_can_search(true);
    ui.set_picker_open(true);
    shoot(win, &ui, 330, 600, &dir.join(format!("picker-{t}.bmp")));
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
    w.set_message("Searching this PC for Strata launchers…".into());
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
        name: n.into(), size: s.into(), note: note.into(), selectable: sel, chosen: ch,
    };
    w.set_folder(r"C:\Users\me\Downloads\llama-models".into());
    w.set_free("212 GB free".into());
    w.set_rows(ModelRc::new(VecModel::from(vec![
        row("Qwen3-30B-A3B-Q4_K_M.gguf", "17.3 GB", "in use", false, false),
        row("gemma-3-12b-it-Q4_K_M.gguf", "6.8 GB", "", true, true),
        row("mmproj-gemma-3-12b-f16.gguf", "851 MB", "", true, false),
    ])));
    w.set_can_delete(true);
    w.set_repo("unsloth/gemma-3-4b-it-GGUF".into());
    w.set_hf_rows(ModelRc::new(VecModel::from(vec![
        row("gemma-3-4b-it-Q4_K_M.gguf", "2.5 GB", "", true, true),
        row("gemma-3-4b-it-Q8_0.gguf", "4.1 GB", "", true, false),
    ])));
    w.set_can_download(true);
    w.set_downloading(true);
    w.set_dl_status("1.2 of 2.5 GB · 48% · 41 MB/s · about 32 s left".into());
    shoot(win, &ui, 330, 700, &dir.join(format!("models-{t}.bmp")));
    // the delete question, in place
    w.set_question("Delete gemma-3-12b-it-Q4_K_M.gguf (6.8 GB) for good? It does not go to the Recycle Bin.".into());
    w.set_downloading(false);
    w.set_dl_status("Download failed: the repo is private or gated".into());
    w.set_dl_tone(2);
    shoot(win, &ui, 330, 700, &dir.join(format!("models-delete-{t}.bmp")));
    // empty
    w.set_question("".into());
    w.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
    w.set_hint("No .gguf files in this folder yet · download one below".into());
    w.set_hf_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
    w.set_repo("".into());
    w.set_can_delete(false);
    w.set_can_download(false);
    w.set_dl_status("".into());
    shoot(win, &ui, 330, 700, &dir.join(format!("models-empty-{t}.bmp")));
}

fn settings(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, light: bool) {
    let t = if light { "light" } else { "dark" };
    let ui = AppWindow::new().unwrap();
    scheme(&ui, light);
    ui.set_view(3);
    let w = ui.global::<SettingsData>();
    let row =
        |label: &str, choices: &[&str], index: i32| ChoiceRow { label: label.into(), choices: strs(choices), index };
    let act = ["Turn llama.cpp off", "Ask", "Do nothing"];
    w.set_choices(ModelRc::new(VecModel::from(vec![
        row("A game starts", &act, 0),
        row("Memory runs low", &act, 1),
        row("That app closes", &["Ask", "Turn llama.cpp on", "Do nothing"], 0),
        row("Idle with no requests", &["Keep running", "15 min", "30 min", "1 hour", "2 hours"], 2),
    ])));
    w.set_reopen_after(true);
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
    w.set_data_folder(r"C:\Users\me\AppData\Roaming\AgentStart".into());
    w.set_saved_flash(true);
    shoot(win, &ui, 330, 700, &dir.join(format!("settings-{t}.bmp")));
    // scrolled down to the engine, with a refused argument under its field
    w.set_last_field("args".into());
    w.set_message("Not saved: --port needs a number".into());
    w.set_message_error(true);
    w.set_running_open(true);
    w.set_running(strs(&["chrome.exe", "Code.exe", "Spotify.exe"]));
    win.set_size(slint::PhysicalSize::new(330, 700));
    ui.show().unwrap();
    win.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(160.0, 300.0), delta_x: 0.0, delta_y: -560.0,
    });
    ui.hide().unwrap();
    shoot(win, &ui, 330, 700, &dir.join(format!("settings-error-{t}.bmp")));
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
    w.set_total_label("Last 30 days".into());
    w.set_total(strs(&["1,204", "3.42 M", "418 K", "41.7", "61 h 05 m", "842", "1,108"]));
    let row = |d: bool, l: &str, c: &[&str]| HistRow { is_day: d, label: l.into(), cells: strs(c) };
    w.set_rows(ModelRc::new(VecModel::from(vec![
        row(true, "Today", &["38", "120 K", "14.2 K", "44.0", "2 h 10 m", "31.2", "1,240"]),
        row(false, "Qwen3-30B-A3B-Q4_K_M", &["30", "98.1 K", "11.0 K", "46.3", "1 h 40 m", "24.0", "1,310"]),
        row(false, "gemma-3-12b-it", &["8", "21.9 K", "3,204", "36.1", "30 m", "7.20", "980"]),
        row(true, "Yesterday", &["112", "402 K", "38.0 K", "40.2", "6 h 02 m", "–", "–"]),
        row(true, "Fri 12 Dec", &["0", "–", "–", "–", "< 1 m", "–", "–"]),
    ])));
    w.set_note(agent_start_core::history_view::NOTE.into());
    shoot(win, &ui, 330, 700, &dir.join(format!("history-{t}.bmp")));
    // a bar under the pointer: its day in the caption's place, the other bars dimmed
    let caps: Vec<String> = (0..30).map(|i| format!("Day {i}: {} tokens out", 1000 + i)).collect();
    w.set_captions(ModelRc::new(VecModel::from(caps.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    win.set_size(slint::PhysicalSize::new(330, 700));
    ui.show().unwrap();
    win.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(150.0, 90.0) });
    let mut buf = vec![Rgb565Pixel(0); 330 * 700];
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, 330);
    });
    std::fs::write(dir.join(format!("history-hover-{t}.bmp")), bmp(&buf, 330, 700)).unwrap();
    ui.hide().unwrap();
    // nothing yet
    w.set_bars(ModelRc::new(VecModel::from(vec![0.0f32; 30])));
    w.set_rows(ModelRc::new(VecModel::from(Vec::<HistRow>::new())));
    w.set_total(strs(&["0", "–", "–", "–", "–", "–", "–"]));
    w.set_table_note("No requests in the last 30 days".into());
    w.set_captions(strs(&[]));
    shoot(win, &ui, 330, 700, &dir.join(format!("history-empty-{t}.bmp")));
}

fn floats(v: &[f32]) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

/// The light or dark set for a picture, and no motion (a picture is the end state, not a frame of a fade).
fn scheme(ui: &AppWindow, light: bool) {
    ui.global::<Theme>().invoke_force_scheme(light);
    ui.global::<Theme>().set_motion(false);
}

/// The figures every Overview picture shares: 32 GB of RAM, 16 GB of video memory, the last 7 requests.
fn overview_figures(ui: &AppWindow) {
    ui.set_model_name("Qwen3-30B-A3B-Q4_K_M".into());
    ui.set_mem_number("21.0 of 32 GB".into());
    ui.set_mem_engine(0.30);
    ui.set_mem_apps(0.356);
    ui.set_legend_engine("Strata 9.6".into());
    ui.set_legend_apps("Apps 11.4".into());
    ui.set_legend_free("Free 11.0".into());
    ui.set_vram_number("12.4 of 16.0 GB".into());
    ui.set_vram_frac(0.775);
    ui.set_decode(floats(&[0.62, 0.8, 0.71, 0.9, 0.55, 0.84, 1.0]));
    ui.set_decode_value("41 tok/s".into());
    ui.set_prompt(floats(&[0.4, 0.75, 1.0, 0.6, 0.82, 0.5, 0.7]));
    ui.set_prompt_value("880 tok/s".into());
    ui.set_ctx_number("96K of 128K".into());
    ui.set_ctx_a(0.62);
    ui.set_ctx_b(0.14);
    ui.set_ctx_split(true);
    ui.set_ctx_legend_a("Prompt 79K".into());
    ui.set_ctx_legend_b("Replies 17K".into());
    ui.set_ctx_shown(true);
}

fn serving(ui: &AppWindow) {
    ui.set_state_title("Serving".into());
    ui.set_state_tone(1);
    ui.set_status_detail("· Strata · up 2h 14m".into());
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
    for (k, on) in [("memory", true), ("vram", true), ("context", true), ("decode", true), ("prompt", true)] {
        match k {
            "memory" => ui.set_pin_memory(on),
            "vram" => ui.set_pin_vram(on),
            "context" => ui.set_pin_context(on),
            "decode" => ui.set_pin_decode(on),
            _ => ui.set_pin_prompt(on),
        }
    }
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-serving-{t}.bmp")));
    // the default pins (memory only), More stats open
    ui.set_pin_vram(false);
    ui.set_pin_context(false);
    ui.set_pin_decode(false);
    ui.set_pin_prompt(false);
    ui.set_expanded(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-fold-{t}.bmp")));
    ui.set_expanded(false);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-default-{t}.bmp")));
    // loading: Cancel, the waiting line
    ui.set_pin_vram(true);
    ui.set_pin_decode(true);
    ui.set_serving(false);
    ui.set_busy(true);
    ui.set_state_title("Loading".into());
    ui.set_state_tone(2);
    ui.set_status_detail("· Strata · 12 s".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-loading-{t}.bmp")));
    // off: Turn on, no engine segment
    ui.set_busy(false);
    ui.set_state_title("Off".into());
    ui.set_state_tone(0);
    ui.set_status_detail("· Strata".into());
    ui.set_mem_engine(0.0);
    ui.set_mem_number("11.4 of 32 GB".into());
    ui.set_legend_engine("".into());
    ui.set_legend_free("Free 20.6".into());
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-off-{t}.bmp")));
    // an error: the state says so in a word, the full message wraps under the block
    ui.set_state_title("Can't turn on".into());
    ui.set_state_tone(3);
    ui.set_message("The launcher C:\\Strata\\run-qwen.bat names a Python that is not there any more · choose the \
                    launcher again in Settings".into());
    ui.set_message_is_error(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-error-{t}.bmp")));
    ui.set_message("".into());
    // closing apps before a start
    ui.set_state_title("Preparing".into());
    ui.set_state_tone(2);
    ui.set_status_detail("· choose apps to close".into());
    ui.set_busy(true);
    ui.set_sweep_title("Close 2 apps to free 6.1 GB?".into());
    ui.set_sweep_note("Strata needs about 9.6 GB; 3.5 GB is free.".into());
    let rows = [("Google Chrome", "3.9 GB", true), ("Discord", "1.2 GB", true), ("Spotify", "1.0 GB", false)];
    ui.set_sweep_rows(ModelRc::new(VecModel::from(
        rows.iter().map(|(n, d, c)| SweepRow { name: (*n).into(), detail: (*d).into(), checked: *c }).collect::<Vec<_>>(),
    )));
    ui.set_sweep_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-sweep-{t}.bmp")));
    ui.set_sweep_open(false);
    // serving with the card nearly full: the warning line, the amber bar, and an update question
    serving(&ui);
    ui.set_message("".into());
    ui.set_vram_number("15.6 of 16.0 GB".into());
    ui.set_vram_frac(0.975);
    ui.set_warning(crate::fit_probe::GPU_FIT_SERVING.into());
    ui.set_update_note("Install v1.14.0 (19 MB)? The app restarts; Strata keeps running".into());
    ui.set_update_action("Install".into());
    ui.set_update_asking(true);
    ui.set_ctx_split(false);
    ui.set_ctx_legend_a("Used 96K".into());
    ui.set_ctx_tone(1);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-warn-{t}.bmp")));
    // the per-app RAM list open
    ui.set_warning("".into());
    ui.set_update_note("".into());
    ui.set_update_asking(false);
    ui.set_pin_vram(false);
    ui.set_pin_decode(false);
    ui.set_ram_caption("By app".into());
    ui.set_ram_total("21.0 GB in use".into());
    let tint = |hex: u32| slint::Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
    let ram = [("Strata", "", "9.6 GB", 1.0, 0x6e8fc4), ("Google Chrome", "×24", "3.9 GB", 0.4, 0xc0925a),
               ("Code", "×9", "1.8 GB", 0.19, 0x9a7bc0), ("System / kernel", "", "2.7 GB", 0.28, 0x36373d)];
    ui.set_ram_rows(ModelRc::new(VecModel::from(
        ram.iter()
            .map(|(n, c, v, f, h)| RamRow { name: (*n).into(), count: (*c).into(), value: (*v).into(), frac: *f,
                                             tint: tint(*h) })
            .collect::<Vec<_>>(),
    )));
    ui.set_ram_open(true);
    shoot(win, &ui, 330, 900, &dir.join(format!("overview-ram-{t}.bmp")));
}

#[test]
#[ignore]
fn window_pictures() {
    let Ok(dir) = std::env::var("AGENT_START_SHOT_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(win.clone()))).unwrap();
    for light in [false, true] {
        overview(&win, &dir, light);
        picker(&win, &dir, light);
        models(&win, &dir, light);
        history(&win, &dir, light);
        settings(&win, &dir, light);
    }
}
