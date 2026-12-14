//! Agent Start (Rust): the real window and tray, fed by real RAM figures, the real per-app RAM breakdown (read from
//! the kernel's process table), the real VRAM (NVML) and a FAKE engine.
//!
//! Nothing here starts, stops or contacts a model server, or touches a file: the engine below is a simulation so
//! the window can be judged (feel, size, RAM, no VRAM) before the engine logic is ported. Reading the process table
//! is read-only (no process is opened).
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::ram_breakdown::{self, Kind, RamScan};
use agent_start_core::text_util::{gb, short};
use agent_start_core::vram_sampler::{self, VramSampler};
use agent_start_system::{Memory, Nvml, ProcessTable, WinMemory, WinProcessTable};
use slint::{Color, ModelRc, SharedString, Timer, TimerMode, VecModel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

slint::include_modules!();

const BARS: usize = 30;
const FAKE_ENGINE_MB: f64 = 20.0 * 1024.0; // the simulated model's RAM while serving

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
/// points: (time, 0..1 of the card); x is the time within the last `window` seconds before `now`.
fn vram_paths(points: &[(f64, f64)], now: f64, window: f64) -> (String, String) {
    if points.is_empty() {
        return (String::new(), String::new());
    }
    let xy: Vec<(f64, f64)> = points
        .iter()
        .map(|(t, v)| ((600.0 * (1.0 - (now - t) / window)).clamp(0.0, 600.0), 100.0 - 92.0 * v.clamp(0.0, 1.0) - 4.0))
        .collect();
    let mut line = format!("M {:.2} {:.2}", xy[0].0, xy[0].1);
    for (x, y) in &xy[1..] {
        line.push_str(&format!(" L {x:.2} {y:.2}"));
    }
    let last_x = xy.last().map(|p| p.0).unwrap_or(0.0);
    let area = format!("{line} L {last_x:.2} 100 L {:.2} 100 Z", xy[0].0);
    (line, area)
}

/// The VRAM worker: one NVML reading every INTERVAL_S (5 minutes kept), each handed to the window through the event
/// loop. Without an NVIDIA driver the graph says "unavailable" and NVML is looked for again every RETRY_S.
fn start_vram_worker(ui: slint::Weak<AppWindow>) {
    std::thread::Builder::new()
        .name("vram".into())
        .spawn(move || {
            let t0 = Instant::now();
            let mut sampler = VramSampler::new(Nvml::default());
            let mut trimmed = false;
            loop {
                let now = t0.elapsed().as_secs_f64();
                sampler.sample_once(now);
                if !trimmed && now >= 4.0 {
                    // start-up (the first frames, NVML's init) touched pages it will not need again
                    trimmed = true;
                    agent_start_system::trim_own_working_set();
                }
                let snap = sampler.snapshot(now);
                let (value, line, area) = match (snap.available, snap.total_mb) {
                    (Some(true), Some(total)) => {
                        let pts: Vec<(f64, f64)> = snap.samples.iter().map(|(t, mb)| (*t, mb / total)).collect();
                        let (line, area) = vram_paths(&pts, now, vram_sampler::WINDOW_S);
                        let used = snap.samples.last().map_or(0.0, |s| s.1);
                        (format!("{:.1} / {:.1} GB", used / 1024.0, total / 1024.0), line, area)
                    }
                    (None, _) => ("–".to_string(), String::new(), String::new()),
                    _ => ("VRAM unavailable".to_string(), String::new(), String::new()),
                };
                if ui
                    .upgrade_in_event_loop(move |ui| {
                        ui.set_vram_value(SharedString::from(value));
                        ui.set_vram_line(line.into());
                        ui.set_vram_area(area.into());
                    })
                    .is_err()
                {
                    return; // the event loop is gone: the app is closing
                }
                std::thread::sleep(Duration::from_secs_f64(vram_sampler::INTERVAL_S));
            }
        })
        .expect("vram thread");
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

// the memory list's colours (theme.py): a muted categorical ramp by rank, grey for Other, darker grey for System
const SEGMENT_COLORS: [u32; 8] = [0x6e8fc4, 0xc0925a, 0x9a7bc0, 0x4fa3a0, 0xc27480, 0xa6a25e, 0xb57aae, 0xc98a6a];
const OTHER_COLOR: u32 = 0x4b4d55;
const SYSTEM_COLOR: u32 = 0x36373d; // theme.mix(APPS_SEG, SURFACE, 0.55)

/// The list's lines for one scan and the RAM in use now (ram_breakdown.breakdown + main_view._fill_ram_rows).
/// The engine is simulated, so nothing of the real RAM is booked to it. None = no scan yet.
fn ram_rows(scan: Option<&RamScan>, used_mb: Option<f64>) -> (Vec<RamRow>, String) {
    let Some(scan) = scan else {
        let row = RamRow { name: "Collecting…".into(), count: "".into(), value: "".into(), frac: 0.0,
                           tint: rgb(0x26282d) };
        return (vec![row], String::new());
    };
    let rows = ram_breakdown::breakdown(Some(scan), used_mb, Some(0.0), ram_breakdown::TOP_N);
    let peak = rows.iter().map(|r| r.mb).fold(0.0, f64::max);
    let peak = if peak > 0.0 { peak } else { 1.0 };
    let total: f64 = rows.iter().map(|r| r.mb).sum();
    let out = rows
        .iter()
        .map(|r| {
            let app = r.kind == Kind::App;
            let tint = match r.kind {
                Kind::App => SEGMENT_COLORS.get(r.rank as usize).copied().unwrap_or(OTHER_COLOR),
                Kind::Other => OTHER_COLOR,
                Kind::System => SYSTEM_COLOR,
            };
            RamRow {
                name: if app { short(&r.label, 26) } else { r.label.clone() }.into(),
                count: if app && r.count > 1 { format!("×{}", r.count) } else { String::new() }.into(),
                value: ram_breakdown::fmt_mb(r.mb).into(),
                frac: (r.mb / peak).clamp(0.0, 1.0) as f32,
                tint: rgb(tint),
            }
        })
        .collect();
    let caption = if rows.is_empty() { String::new() } else { format!("{} in use", ram_breakdown::fmt_mb(total)) };
    (out, caption)
}

/// Fill the RAM list from the last scan (UI thread).
fn show_ram_rows(ui: &AppWindow, scan: Option<&RamScan>, mem: &WinMemory) {
    let used = mem.status().map(|m| (m.total_mb - m.avail_mb).max(0.0));
    let (rows, total) = ram_rows(scan, used);
    ui.set_ram_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_ram_total(total.into());
}

/// The breakdown worker: waits for a request (the window asks only while it is visible), reads the process table
/// once, groups it and hands the result to the window through the event loop. Idle (blocked) otherwise.
fn start_ram_worker(ui: slint::Weak<AppWindow>, last: Arc<Mutex<Option<RamScan>>>) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("ram-scan".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                while rx.try_recv().is_ok() {} // several requests queued: one scan answers them all
                let Some(table) = WinProcessTable.snapshot() else { continue };
                // pid 0 (System Idle Process) has no memory of its own; the engine is simulated: no engine pids
                let scan = ram_breakdown::scan(
                    &[],
                    table.iter().filter(|p| p.pid != 0).map(|p| (p.pid, p.name.as_str(), p.wset as f64)),
                );
                drop(table);
                *last.lock().unwrap() = Some(scan);
                let last = last.clone();
                let _ = ui.upgrade_in_event_loop(move |ui| {
                    show_ram_rows(&ui, last.lock().unwrap().as_ref(), &WinMemory);
                });
            }
        })
        .expect("ram-scan thread");
    tx
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let mem = WinMemory;
    let sim = Rc::new(RefCell::new(Sim {
        phase: Phase::Idle,
        rng: 0x9e37_79b9_7f4a_7c15,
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
        s.decode = (0..BARS).map(|i| 0.76 + 0.1 * ((i * 7 % 5) as f32 / 5.0)).collect();
        s.last_rate = 101.3;
    }

    // the per-app RAM list: a worker scans the process table every SCAN_S while the window is visible
    let ram_scan: Arc<Mutex<Option<RamScan>>> = Arc::new(Mutex::new(None));
    let ram_tx = start_ram_worker(ui.as_weak(), ram_scan.clone());
    ui.set_ram_caption("BY APP".into());
    start_vram_worker(ui.as_weak());
    show_ram_rows(&ui, None, &mem);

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
    let mut tick = {
        let weak = ui.as_weak();
        let sim = sim.clone();
        let mut last_scan_ask: Option<Instant> = None;
        move || {
            let Some(ui) = weak.upgrade() else { return };
            // ask for a breakdown scan only while the window is on screen, at most every SCAN_S
            if ui.window().is_visible() && !ui.window().is_minimized()
                && last_scan_ask.is_none_or(|t| t.elapsed().as_secs_f64() >= ram_breakdown::SCAN_S)
            {
                last_scan_ask = Some(Instant::now());
                let _ = ram_tx.send(());
            }
            if ui.get_ram_open() {
                // "System / kernel" follows the RAM in use between two scans
                show_ram_rows(&ui, ram_scan.lock().unwrap().as_ref(), &mem);
            }
            let mut s = sim.borrow_mut();
            if let Phase::Loading(t0) = s.phase
                && t0.elapsed() >= Duration::from_secs(3)
            {
                s.phase = Phase::Serving;
            }
            let phase = s.phase;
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
