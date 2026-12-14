//! Agent Start (Rust): milestone 1 - the real window and tray, fed by real RAM figures and a FAKE engine.
//!
//! Nothing here starts, stops or contacts a model server, reads another process, or touches a file: the engine
//! below is a simulation so the window can be judged (feel, size, RAM, no VRAM) before any real logic is ported.
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use agent_start_core::text_util::gb;
use agent_start_system::{Memory, WinMemory};
use slint::{Color, ModelRc, SharedString, Timer, TimerMode, VecModel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

slint::include_modules!();

const BARS: usize = 30;
const VRAM_POINTS: usize = 60;
const FAKE_ENGINE_MB: f64 = 20.0 * 1024.0; // the simulated model's RAM while serving
const FAKE_VRAM_TOTAL_GB: f64 = 16.0;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Loading(Instant),
    Serving,
}

/// The simulated engine and its history (replaced by the real ports later).
struct Sim {
    phase: Phase,
    rng: u64,
    vram: Vec<f32>,   // 0..1 of the card
    decode: Vec<f32>, // 0..1 of 120 tok/s
    last_rate: f32,
}

impl Sim {
    fn rand(&mut self) -> f32 {
        // xorshift: no extra crate for a demo's jitter
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % 10_000) as f32 / 10_000.0
    }
}

fn rgb(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// SVG path commands for the VRAM line (a 600 x 100 box, the graph's own shape; y down) and the area under it.
fn vram_paths(points: &[f32]) -> (String, String) {
    if points.is_empty() {
        return (String::new(), String::new());
    }
    let n = points.len().max(2) - 1;
    let xy: Vec<(f32, f32)> = points
        .iter()
        .enumerate()
        .map(|(i, v)| (600.0 * i as f32 / n as f32, 100.0 - 92.0 * v.clamp(0.0, 1.0) - 4.0))
        .collect();
    let mut line = format!("M {:.2} {:.2}", xy[0].0, xy[0].1);
    for (x, y) in &xy[1..] {
        line.push_str(&format!(" L {x:.2} {y:.2}"));
    }
    let last_x = xy.last().map(|p| p.0).unwrap_or(0.0);
    let area = format!("{line} L {last_x:.2} 100 L {:.2} 100 Z", xy[0].0);
    (line, area)
}

/// A small green-dot tray icon drawn in code (no image files or decoders needed).
fn tray_icon_image(on: bool) -> tray_icon::Icon {
    const S: u32 = 32;
    let (r, g, b) = if on { (0x3e, 0xcf, 0x8e) } else { (0x8b, 0x8f, 0x99) };
    let mut rgba = Vec::with_capacity((S * S * 4) as usize);
    for y in 0..S {
        for x in 0..S {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let d = (dx * dx + dy * dy).sqrt();
            let a = (13.0 - d).clamp(0.0, 1.0); // anti-aliased edge
            rgba.extend_from_slice(&[r, g, b, (a * 255.0) as u8]);
        }
    }
    tray_icon::Icon::from_rgba(rgba, S, S).expect("tray icon")
}

fn sample_rows() -> Vec<RamRow> {
    // FAKE rows until the process-table port (Phase 2) lands
    let tints = [0x5b8def, 0xd09a4e, 0x9b7fd0, 0x3fb0a8, 0xc9707d];
    let rows = [("chrome", "×12", 3.5, 1.0), ("Code", "×6", 1.5, 0.43), ("Discord", "×4", 0.7, 0.2),
                ("explorer", "", 0.2, 0.06), ("Steam", "×3", 0.18, 0.05)];
    let mut out: Vec<RamRow> = rows
        .iter()
        .zip(tints)
        .map(|((n, c, g, f), t)| RamRow {
            name: (*n).into(),
            count: (*c).into(),
            value: format!("{g:.1} GB").into(),
            frac: *f,
            tint: rgb(t),
        })
        .collect();
    out.push(RamRow { name: "System / kernel".into(), count: "".into(), value: "16.6 GB".into(), frac: 1.0,
                      tint: rgb(0x3a3c43) });
    out
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let mem = WinMemory;
    let sim = Rc::new(RefCell::new(Sim {
        phase: Phase::Idle,
        rng: 0x9e37_79b9_7f4a_7c15,
        vram: vec![0.2; VRAM_POINTS],
        decode: vec![0.0; BARS],
        last_rate: 0.0,
    }));

    // screenshot / review flags: open the app in a given look without clicking
    let args: Vec<String> = std::env::args().collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    ui.set_expanded(flag("--expanded"));
    ui.set_ram_open(flag("--ram-open"));
    if flag("--demo-serving") {
        let mut s = sim.borrow_mut();
        s.phase = Phase::Serving;
        s.vram = (0..VRAM_POINTS).map(|i| if i < 20 { 0.2 } else { 0.73 }).collect();
        s.decode = (0..BARS).map(|i| 0.76 + 0.1 * ((i * 7 % 5) as f32 / 5.0)).collect();
        s.last_rate = 101.3;
    }

    ui.set_ram_rows(ModelRc::new(VecModel::from(sample_rows())));
    ui.set_ram_caption("BY APP (SAMPLE)".into());
    ui.set_ram_total("".into());

    // tray icon + menu
    let menu = Menu::new();
    let open_item = MenuItem::new("Open Agent Start", true, None);
    let toggle_item = MenuItem::new("Turn on", true, None);
    let quit_item = MenuItem::new("Exit", true, None);
    menu.append_items(&[&open_item, &toggle_item, &PredefinedMenuItem::separator(), &quit_item])
        .expect("tray menu");
    let tray: TrayIcon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Agent Start · Idle")
        .with_icon(tray_icon_image(false))
        .build()
        .expect("tray icon");

    // closing the window keeps the app in the tray
    ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);

    let toggle = {
        let sim = sim.clone();
        move || {
            let mut s = sim.borrow_mut();
            s.phase = match s.phase {
                Phase::Idle => Phase::Loading(Instant::now()),
                Phase::Loading(_) | Phase::Serving => Phase::Idle,
            };
        }
    };
    ui.on_toggle_engine({
        let toggle = toggle.clone();
        move || toggle()
    });

    // tray events (polled on the UI thread: the tray lives on it)
    let tray_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let (open_id, toggle_id, quit_id) = (open_item.id().clone(), toggle_item.id().clone(), quit_item.id().clone());
        let toggle = toggle.clone();
        tray_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == open_id {
                    if let Some(ui) = weak.upgrade() {
                        let _ = ui.show();
                    }
                } else if ev.id == toggle_id {
                    toggle();
                } else if ev.id == quit_id {
                    let _ = slint::quit_event_loop();
                }
            }
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click { button: MouseButton::Left, .. } = ev
                    && let Some(ui) = weak.upgrade()
                {
                    let _ = ui.show();
                }
            }
        });
    }

    // the once-a-second refresh: real RAM, the simulated engine and its graphs
    let tick = {
        let weak = ui.as_weak();
        let sim = sim.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = sim.borrow_mut();
            if let Phase::Loading(t0) = s.phase
                && t0.elapsed() >= Duration::from_secs(3)
            {
                s.phase = Phase::Serving;
            }
            let phase = s.phase;
            let jitter = s.rand();
            let target_vram = match phase {
                Phase::Idle => 0.2,
                Phase::Loading(_) => 0.2 + 0.5 * jitter,
                Phase::Serving => 0.73,
            };
            s.vram.remove(0);
            s.vram.push(target_vram);
            if phase == Phase::Serving {
                let rate = 92.0 + 18.0 * s.rand();
                s.last_rate = rate;
                s.decode.remove(0);
                s.decode.push(rate / 120.0);
            }

            let (title, color, summary) = match phase {
                Phase::Idle => ("Idle", rgb(0x8b8f99), "Ready to turn on".to_string()),
                Phase::Loading(t0) => ("Loading", rgb(0xe0a63c),
                                       format!("Loading the model · {}s", t0.elapsed().as_secs())),
                Phase::Serving => ("Generating", rgb(0x3ecf8e), format!("{:.1} tok/s (simulated)", s.last_rate)),
            };
            ui.set_state_title(title.into());
            ui.set_state_color(color);
            ui.set_summary(summary.into());
            ui.set_serving(phase == Phase::Serving);
            ui.set_busy(matches!(phase, Phase::Loading(_)));

            if let Some(m) = mem.status() {
                // real usage is "apps"; the simulated engine sits on top of it (taken from free memory)
                let apps = (m.total_mb - m.avail_mb).max(0.0);
                let engine = if phase == Phase::Serving { FAKE_ENGINE_MB.min(m.avail_mb) } else { 0.0 };
                let free = (m.avail_mb - engine).max(0.0);
                ui.set_mem_title(format!("Memory · {}", gb(Some(m.total_mb), 0)).into());
                ui.set_mem_engine((engine / m.total_mb) as f32);
                ui.set_mem_apps((apps / m.total_mb) as f32);
                ui.set_legend_engine(if engine > 0.0 { format!("Strata ~{}", gb(Some(engine), 1)) }
                                     else { "Strata off".into() }.into());
                ui.set_legend_apps(format!("Apps {}", gb(Some(apps), 1)).into());
                ui.set_legend_free(format!("Free {}", gb(Some(free), 1)).into());
            }

            let (line, area) = vram_paths(&s.vram);
            ui.set_vram_line(line.into());
            ui.set_vram_area(area.into());
            let used_gb = FAKE_VRAM_TOTAL_GB * *s.vram.last().unwrap_or(&0.0) as f64;
            ui.set_vram_value(SharedString::from(format!("{used_gb:.1} / {FAKE_VRAM_TOTAL_GB:.1} GB")));
            ui.set_decode(ModelRc::new(VecModel::from(s.decode.clone())));
            ui.set_decode_value(if s.last_rate > 0.0 { format!("{:.1} tok/s", s.last_rate) }
                                else { "–".into() }.into());
        }
    };
    tick();
    let data_timer = Timer::default();
    data_timer.start(TimerMode::Repeated, Duration::from_secs(1), tick);

    // keep the tray's icon and menu text in step with the state
    let tray_sync = Timer::default();
    {
        let sim = sim.clone();
        let mut last: Option<bool> = None;
        tray_sync.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            let on = sim.borrow().phase != Phase::Idle;
            if last != Some(on) {
                last = Some(on);
                let _ = tray.set_icon(Some(tray_icon_image(on)));
                let _ = tray.set_tooltip(Some(if on { "Agent Start · On" } else { "Agent Start · Idle" }));
                toggle_item.set_text(if on { "Turn off" } else { "Turn on" });
            }
        });
    }

    ui.show()?;
    slint::run_event_loop_until_quit()
}
