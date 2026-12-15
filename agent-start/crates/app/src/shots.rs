//! Pictures of the windows for review, drawn offscreen by Slint's software renderer (no window, no process, no
//! data folder). Run on demand:
//!   AGENT_START_SHOT_DIR=<folder> cargo test -p agent-start window_pictures -- --ignored
//! One test draws every window in turn (Slint takes one platform per process).

use crate::{AppWindow, ChoiceRow, HistRow, HistoryWindow, PickRow, PickerWindow, SettingsWindow};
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

fn picker(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    let ui = PickerWindow::new().unwrap();
    ui.set_engines(strs(&["Strata", "llama.cpp"]));
    ui.set_engine_index(1);
    ui.set_source(r"Models in C:\Users\me\Downloads\llama-models".into());
    let rows = [("Qwen3-30B-A3B-Q4_K_M · 17.3 GB", true), ("gemma-3-12b-it-Q4_K_M · 6.8 GB", false),
                ("Qwen3-30B-A3B-Q4_K_M · 17.3 GB · Other", false)];
    ui.set_rows(ModelRc::new(VecModel::from(
        rows.iter().map(|(l, c)| PickRow { label: (*l).into(), current: *c }).collect::<Vec<_>>(),
    )));
    ui.set_chosen(1);
    ui.set_ctx_labels(strs(&["Auto (llama.cpp decides)", "8K tokens", "16K tokens", "32K tokens"]));
    ui.set_ctx_index(3);
    ui.set_vision_possible(true);
    ui.set_vision_on(true);
    ui.set_vision_label("Pictures · mmproj-gemma-3-12b-f16".into());
    ui.set_message("llama.cpp is on: switching turns it off and starts the new model".into());
    ui.set_can_apply(true);
    ui.set_apply_label("Switch (restarts it)".into());
    ui.set_can_search(true);
    shoot(win, &ui, 460, 520, &dir.join("picker.bmp"));
    // after "Search this PC": the builds found, and the models found beside the models folder's
    ui.set_source("Models in the models folder and on this PC".into());
    ui.set_builds(strs(&["CUDA · b5123 · llama-b5123-bin-win-cuda-x64", "Vulkan · winget", "CPU · b4800 · bin"]));
    ui.set_build_index(0);
    ui.set_message("Found 3 models and CUDA · b5123 · llama-b5123-bin-win-cuda-x64 (best of 3 builds).".into());
    ui.set_apply_label("Use this model".into());
    shoot(win, &ui, 460, 560, &dir.join("picker-search.bmp"));
    // "Largest that fits the GPU" measured
    ui.set_ctx_labels(strs(&["Auto (llama.cpp decides)", "Largest that fits the GPU", "8K tokens", "16K tokens",
                             "32K tokens", "26,112 tokens (fits the GPU)"]));
    ui.set_ctx_index(5);
    ui.set_message("Fits the GPU at 26,112 tokens".into());
    shoot(win, &ui, 460, 560, &dir.join("picker-fit.bmp"));
    ui.set_searching(true);
    ui.set_builds(strs(&[]));
    ui.set_message("Searching this PC for llama.cpp and .gguf models…".into());
    shoot(win, &ui, 460, 520, &dir.join("picker-searching.bmp"));
    // Strata: a launcher the whole-PC search found (nobody picked it), and another engine asked while serving
    ui.set_searching(false);
    ui.set_engine_index(0);
    ui.set_source("".into());
    ui.set_rows(ModelRc::new(VecModel::from(vec![PickRow { label: "Qwen3-235B  ·  run-qwen.bat  · found in Strata".into(),
                                                          current: false }])));
    ui.set_chosen(0);
    ui.set_ctx_labels(strs(&["Auto"]));
    ui.set_ctx_index(0);
    ui.set_vision_possible(false);
    ui.set_message(r"Found on this PC in D:\AI\Strata · Use this model starts D:\AI\Strata\.venv\Scripts\python.exe as \
                     run-qwen.bat says".into());
    ui.set_apply_label("Use this model".into());
    shoot(win, &ui, 460, 420, &dir.join("picker-strata-found.bmp"));
    ui.set_engine_index(1);
    ui.set_message("Strata is running. Turn it off and switch to llama.cpp? Its apps come back; llama.cpp is not \
                     started.".into());
    ui.set_apply_label("Turn off and switch".into());
    shoot(win, &ui, 460, 420, &dir.join("picker-engine-ask.bmp"));
}

fn settings(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    let ui = SettingsWindow::new().unwrap();
    let row =
        |label: &str, choices: &[&str], index: i32| ChoiceRow { label: label.into(), choices: strs(choices), index };
    let act = ["Turn llama.cpp off", "Ask", "Do nothing"];
    ui.set_choices(ModelRc::new(VecModel::from(vec![
        row("A game starts", &act, 0),
        row("Memory runs low", &act, 1),
        row("That app closes", &["Ask", "Turn llama.cpp on", "Do nothing"], 0),
        row("Idle with no requests", &["Keep running", "15 min", "30 min", "1 hour", "2 hours"], 2),
    ])));
    ui.set_reopen_after(true);
    ui.set_autostart(true);
    ui.set_autostart_hint(
        "On for another copy of Agent Start (the Python app) · switching it on here starts this one instead".into(),
    );
    ui.set_alias_supported(true);
    ui.set_alias(true);
    ui.set_alias_label("Keep Hermes' \u{201c}llama\u{201d} alias in step".into());
    ui.set_protected(strs(&["obs64.exe", "Discord.exe"]));
    ui.set_not_game(strs(&[]));
    ui.set_engine_name("llama.cpp".into());
    ui.set_is_llama(true);
    ui.set_program(r"C:\llama.cpp\llama-server.exe".into());
    ui.set_args(r#"-m "C:\My Models\Qwen3-30B-A3B-Q4_K_M.gguf" --port 9931 -c 32768 --alias qwen3"#.into());
    ui.set_port_labels(strs(&["Same as Strata · 8080", "Own port · 9931"]));
    ui.set_port_index(1);
    ui.set_models_folder(r"C:\Users\me\Downloads\llama-models".into());
    ui.set_message("Discord.exe is protected: it is never closed for the engine".into());
    ui.set_tray(true);
    ui.set_updates_daily(true);
    ui.set_updates_available(true);
    ui.set_version("v1.9.0".into());
    ui.set_update_text("Up to date · v1.9.0".into());
    ui.set_api_url("http://127.0.0.1:9931/v1".into());
    ui.set_data_folder(r"C:\Users\me\AppData\Roaming\AgentStart".into());
    shoot(win, &ui, 500, 1300, &dir.join("settings.bmp"));
    // "Add a running app…" open, the tray switched off
    ui.set_running_open(true);
    ui.set_running(strs(&["chrome.exe", "Code.exe", "Spotify.exe", "steamwebhelper.exe"]));
    ui.set_tray(false);
    ui.set_updates_available(false);
    ui.set_update_text("".into());
    shoot(win, &ui, 500, 1340, &dir.join("settings-running.bmp"));
}

fn history(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    let ui = HistoryWindow::new().unwrap();
    let bars: Vec<f32> = (0..30).map(|i| if i % 7 == 3 { 0.0 } else { ((i * 37) % 100) as f32 / 100.0 }).collect();
    ui.set_bars(ModelRc::new(VecModel::from(bars)));
    ui.set_axis(strs(&["16 Nov", "Tokens out per day", "Today"]));
    ui.set_columns(strs(&["Day", "Requests", "Tokens in", "Tokens out", "Tok/s", "Served", "GPU Wh", "Tok/Wh"]));
    ui.set_total_label("Last 30 days".into());
    ui.set_total(strs(&["1,204", "3.42 M", "418 K", "41.7", "61 h 05 m", "842", "1,108"]));
    let row = |d: bool, l: &str, c: &[&str]| HistRow { is_day: d, label: l.into(), cells: strs(c) };
    ui.set_rows(ModelRc::new(VecModel::from(vec![
        row(true, "Today", &["38", "120 K", "14.2 K", "44.0", "2 h 10 m", "31.2", "1,240"]),
        row(false, "Qwen3-30B-A3B-Q4_K_M", &["30", "98.1 K", "11.0 K", "46.3", "1 h 40 m", "24.0", "1,310"]),
        row(false, "gemma-3-12b-it", &["8", "21.9 K", "3,204", "36.1", "30 m", "7.20", "980"]),
        row(true, "Yesterday", &["112", "402 K", "38.0 K", "40.2", "6 h 02 m", "–", "–"]),
        row(true, "Fri 12 Dec", &["0", "–", "–", "–", "< 1 m", "–", "–"]),
    ])));
    ui.set_note(agent_start_core::history_view::NOTE.into());
    shoot(win, &ui, 744, 640, &dir.join("history.bmp"));
    // a bar under the pointer: its day in the caption's place, the other bars dimmed
    let caps: Vec<String> = (0..30).map(|i| format!("Day {i}: {} tokens out", 1000 + i)).collect();
    ui.set_captions(ModelRc::new(VecModel::from(caps.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    win.set_size(slint::PhysicalSize::new(744, 640));
    ui.show().unwrap();
    let pos = slint::LogicalPosition::new(300.0, 120.0);
    win.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: pos });
    let mut buf = vec![Rgb565Pixel(0); 744 * 640];
    win.request_redraw();
    win.draw_if_needed(|r| {
        r.render(&mut buf, 744);
    });
    std::fs::write(dir.join("history-hover.bmp"), bmp(&buf, 744, 640)).unwrap();
    ui.hide().unwrap();
}

/// The main window serving, with the live GPU-fit check's amber line.
fn main_window(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    let ui = AppWindow::new().unwrap();
    ui.set_state_title("Generating".into());
    ui.set_state_color(slint::Color::from_rgb_u8(0x3e, 0xcf, 0x8e));
    ui.set_summary("Qwen3-30B-A3B-Q4_K_M · 41 tok/s".into());
    ui.set_serving(true);
    ui.set_detail(crate::fit_probe::GPU_FIT_SERVING.into());
    ui.set_detail_color(slint::Color::from_rgb_u8(0xe0, 0xa6, 0x3c));
    ui.set_mem_title("RAM 21.4 / 32 GB".into());
    ui.set_mem_engine(0.3);
    ui.set_mem_apps(0.35);
    ui.set_vram_value("15.6 / 16.0 GB".into());
    shoot(win, &ui, 420, 300, &dir.join("main-gpu-fit.bmp"));
}

/// Pinned panels: memory and decode pinned (collapsed), then everything shown (expanded, vram pinned too).
fn main_pins(win: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path) {
    let ui = AppWindow::new().unwrap();
    ui.set_state_title("Ready".into());
    ui.set_state_color(slint::Color::from_rgb_u8(0x3e, 0xcf, 0x8e));
    ui.set_summary("Qwen3-30B-A3B-Q4_K_M".into());
    ui.set_mem_title("Memory · 32 GB".into());
    ui.set_mem_engine(0.3);
    ui.set_mem_apps(0.35);
    ui.set_legend_engine("Strata ~9.6 GB".into());
    ui.set_legend_apps("Apps 11.2 GB".into());
    ui.set_legend_free("Free 11.2 GB".into());
    ui.set_vram_value("15.6 / 16.0 GB".into());
    ui.set_vram_line("M 0 60 L 200 40 L 400 30 L 600 20".into());
    ui.set_vram_area("M 0 60 L 200 40 L 400 30 L 600 20 L 600 100 L 0 100 Z".into());
    let bars: Vec<f32> = (0..30).map(|i| if i < 18 { 0.0 } else { 0.4 + (i % 4) as f32 * 0.15 }).collect();
    ui.set_decode(ModelRc::new(VecModel::from(bars.clone())));
    ui.set_decode_value("41 tok/s".into());
    ui.set_prompt(ModelRc::new(VecModel::from(bars)));
    ui.set_prompt_value("880 tok/s".into());
    ui.set_pin_memory(true);
    ui.set_pin_decode(true);
    shoot(win, &ui, 376, 420, &dir.join("main-pinned.bmp"));
    ui.set_pin_vram(true);
    ui.set_expanded(true);
    shoot(win, &ui, 376, 560, &dir.join("main-pinned-expanded.bmp"));
    ui.set_pin_memory(false);
    ui.set_pin_vram(false);
    ui.set_pin_decode(false);
    ui.set_expanded(false);
    shoot(win, &ui, 376, 200, &dir.join("main-nothing-pinned.bmp"));
    ui.set_update_note("Install v1.14.0 (19 MB)? The app restarts; Strata keeps running".into());
    ui.set_update_action("Install".into());
    ui.set_update_asking(true);
    shoot(win, &ui, 376, 220, &dir.join("main-update-ask.bmp"));
}

#[test]
#[ignore]
fn window_pictures() {
    let Ok(dir) = std::env::var("AGENT_START_SHOT_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(win.clone()))).unwrap();
    picker(&win, &dir);
    settings(&win, &dir);
    history(&win, &dir);
    main_window(&win, &dir);
    main_pins(&win, &dir);
}
