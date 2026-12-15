//! A hidden top-level window that hears what only top-level windows hear (tray.py's own window does this in the
//! Python app): Windows signing out or shutting down (WM_QUERYENDSESSION / WM_ENDSESSION, also Restart Manager), a
//! close request aimed at the app (WM_CLOSE), and Explorer coming back after a restart ("TaskbarCreated"). It is
//! never shown and runs its own message loop on a thread of its own. Nothing here acts: the app's hooks decide.
//!
//! Also here: keeping the app's window on the screen (main_view._keep_on_screen / _work_area).

/// What the hidden window heard, besides the session end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    /// Explorer (re)started: the tray icon must be added again.
    TaskbarCreated,
    /// WM_CLOSE (Restart Manager, an installer, `taskkill` without /F): quit, as tray.py's on_quit.
    Close,
}

/// What a message means for the app, and the window procedure's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// save what is not on disk (final: then exit quietly; Windows ends the engine itself)
    EndSession { final_: bool },
    Event(SessionEvent),
}

pub const WM_CLOSE: u32 = 0x0010;
pub const WM_QUERYENDSESSION: u32 = 0x0011;
pub const WM_ENDSESSION: u32 = 0x0016;

/// tray._wndproc's session messages: (what the app does, the result returned to Windows). None = DefWindowProc.
/// A logoff / shutdown is never vetoed (WM_QUERYENDSESSION answers TRUE).
pub fn decide(msg: u32, wparam: usize, taskbar_created: u32) -> Option<(Option<Act>, isize)> {
    match msg {
        WM_QUERYENDSESSION => Some((Some(Act::EndSession { final_: false }), 1)),
        WM_ENDSESSION => Some(((wparam != 0).then_some(Act::EndSession { final_: true }), 0)),
        WM_CLOSE => Some((Some(Act::Event(SessionEvent::Close)), 0)),
        m if taskbar_created != 0 && m == taskbar_created => Some((Some(Act::Event(SessionEvent::TaskbarCreated)), 0)),
        _ => None,
    }
}

/// The hooks the window calls on its own thread. `end_session` may block (bounded by the app) until the save is done:
/// Windows ends the process soon after the message returns.
pub struct Hooks {
    pub event: Box<dyn Fn(SessionEvent) + Send>,
    pub end_session: Box<dyn Fn(bool) + Send>,
}

/// A running hidden window (its handle, for tests).
pub struct SessionWindow {
    pub hwnd: isize,
}

/// Where a window should move so that it stays on the screen (main_view._keep_on_screen, plus a window that is on no
/// monitor at all, e.g. after a monitor was unplugged). `frame`: the window's visible frame (l, t, r, b); `work`:
/// the work area of the nearest monitor; `on_a_monitor`: the frame touches some monitor. None = stays.
pub fn on_screen_pos(frame: (i32, i32, i32, i32), work: (i32, i32, i32, i32), on_a_monitor: bool) -> Option<(i32, i32)> {
    let (l, t, r, b) = frame;
    let (wl, wt, wr, wb) = work;
    let (w, h) = (r - l, b - t);
    if !on_a_monitor {
        let x = l.clamp(wl, wl.max(wr - w));
        let y = t.clamp(wt, wt.max(wb - h));
        return Some((x, y));
    }
    if b > wb {
        return Some((l, wt.max(wb - h))); // grew under the taskbar: slide up (never above the work area)
    }
    if t < wt {
        return Some((l, wt)); // the title bar above the work area could not be grabbed
    }
    None
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect,
        MonitorFromWindow,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
        GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, GetWindowRect, IsIconic, MSG, MSGFLT_ALLOW, RegisterClassW,
        RegisterWindowMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
        TranslateMessage, WM_NCCREATE, WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::{PCWSTR, w};

    struct Ctx {
        hooks: Hooks,
        taskbar: u32,
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: WM_NCCREATE's lParam is the CREATESTRUCTW whose lpCreateParams is the Box<Ctx> leaked in start();
        // the pointer is kept in GWLP_USERDATA for the window's (= the process's) life
        unsafe {
            if msg == WM_NCCREATE {
                let cs = &*(lp.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let ctx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Ctx;
            if ctx.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let ctx = &*ctx;
            match decide(msg, wp.0, ctx.taskbar) {
                Some((act, ret)) => {
                    match act {
                        Some(Act::EndSession { final_ }) => (ctx.hooks.end_session)(final_),
                        Some(Act::Event(e)) => (ctx.hooks.event)(e),
                        None => {}
                    }
                    LRESULT(ret)
                }
                None => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }

    /// Start the hidden window on its own thread; None when it could not be made (the app runs on without it).
    pub fn start(hooks: Hooks) -> Option<SessionWindow> {
        let (tx, rx) = std::sync::mpsc::channel::<Option<isize>>();
        let spawned = std::thread::Builder::new().name("session-window".into()).spawn(move || {
            // SAFETY: plain Win32 window creation on this thread; the class name and Ctx outlive the window
            unsafe {
                let Ok(hinst) = GetModuleHandleW(None) else {
                    let _ = tx.send(None);
                    return;
                };
                let class = w!("AgentStart.SessionWindow");
                let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hinst.into(), lpszClassName: class,
                                     ..Default::default() };
                RegisterClassW(&wc); // 0 when already registered (a second start in tests): the class is the same
                let taskbar = RegisterWindowMessageW(w!("TaskbarCreated"));
                let ctx = Box::into_raw(Box::new(Ctx { hooks, taskbar }));
                // a hidden top-level window (not HWND_MESSAGE: message-only windows get no broadcasts)
                let hwnd = CreateWindowExW(Default::default(), class, PCWSTR::null(), WS_OVERLAPPED, 0, 0, 0, 0,
                                           None, None, Some(hinst.into()), Some(ctx as *const _));
                let Ok(hwnd) = hwnd else {
                    drop(Box::from_raw(ctx));
                    let _ = tx.send(None);
                    return;
                };
                if taskbar != 0 {
                    // an elevated copy gets no TaskbarCreated from Explorer without this
                    let _ = ChangeWindowMessageFilterEx(hwnd, taskbar, MSGFLT_ALLOW, None);
                }
                let _ = tx.send(Some(hwnd.0 as isize));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        spawned.ok()?;
        rx.recv().ok().flatten().map(|hwnd| SessionWindow { hwnd })
    }

    /// Move this process's window `hwnd` back onto the screen when it is (partly) off it. Minimised: left alone.
    pub fn keep_on_screen(hwnd: isize) {
        let h = HWND(hwnd as *mut _);
        // SAFETY: plain reads of a window of this process, then SetWindowPos on it (position only)
        unsafe {
            if IsIconic(h).as_bool() {
                return;
            }
            let mut outer = RECT::default();
            if GetWindowRect(h, &mut outer).is_err() {
                return;
            }
            // the visible frame (GetWindowRect includes the invisible resize borders)
            let mut frame = outer;
            let size = std::mem::size_of::<RECT>() as u32;
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut _ as *mut _, size).is_err() {
                frame = outer;
            }
            let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if mon.is_invalid() || !GetMonitorInfoW(mon, &mut info).as_bool() {
                return;
            }
            let on_a_monitor = !MonitorFromRect(&frame, MONITOR_DEFAULTTONULL).is_invalid();
            let w = info.rcWork;
            let f = (frame.left, frame.top, frame.right, frame.bottom);
            if let Some((x, y)) = on_screen_pos(f, (w.left, w.top, w.right, w.bottom), on_a_monitor) {
                let (dx, dy) = (x - frame.left, y - frame.top);
                let _ = SetWindowPos(h, None, outer.left + dx, outer.top + dy, 0, 0,
                                     SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    /// Ask the tray icon's own window to add its icon again (tray-icon re-adds on "TaskbarCreated": NIM_DELETE,
    /// then NIM_ADD). Used to retry while Explorer is still starting, as tray.py's READD timer does.
    pub fn readd_tray_icon(tray_hwnd: isize) {
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
        // SAFETY: a registered message posted to this process's own tray window
        unsafe {
            let m = RegisterWindowMessageW(w!("TaskbarCreated"));
            if m != 0 {
                let _ = PostMessageW(Some(HWND(tray_hwnd as *mut _)), m, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(windows)]
pub use win::{keep_on_screen, readd_tray_icon, start};

#[cfg(not(windows))]
pub fn start(_hooks: Hooks) -> Option<SessionWindow> {
    None
}
#[cfg(not(windows))]
pub fn keep_on_screen(_hwnd: isize) {}
#[cfg(not(windows))]
pub fn readd_tray_icon(_tray_hwnd: isize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_messages_never_veto_and_say_what_to_do() {
        assert_eq!(decide(WM_QUERYENDSESSION, 0, 0xC123), Some((Some(Act::EndSession { final_: false }), 1)));
        assert_eq!(decide(WM_ENDSESSION, 1, 0xC123), Some((Some(Act::EndSession { final_: true }), 0)));
        assert_eq!(decide(WM_ENDSESSION, 0, 0xC123), Some((None, 0)), "a cancelled session end: nothing");
        assert_eq!(decide(WM_CLOSE, 0, 0xC123), Some((Some(Act::Event(SessionEvent::Close)), 0)));
        assert_eq!(decide(0xC123, 0, 0xC123), Some((Some(Act::Event(SessionEvent::TaskbarCreated)), 0)));
        assert_eq!(decide(0x0001, 0, 0xC123), None);
        assert_eq!(decide(0, 0, 0), None, "no TaskbarCreated id: message 0 is not it");
    }

    #[test]
    fn a_window_stays_on_screen() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(on_screen_pos((100, 100, 476, 600), work, true), None);
        assert_eq!(on_screen_pos((100, 700, 476, 1200), work, true), Some((100, 540)), "slides up");
        assert_eq!(on_screen_pos((100, 100, 476, 1300), work, true), Some((100, 0)), "taller than the screen");
        assert_eq!(on_screen_pos((100, -30, 476, 400), work, true), Some((100, 0)));
        // a monitor that is gone: into the nearest one's work area
        assert_eq!(on_screen_pos((2500, 300, 2876, 800), work, false), Some((1544, 300)));
        assert_eq!(on_screen_pos((-900, -500, -524, 0), work, false), Some((0, 0)));
    }

    /// The real hidden window, sent the messages Windows would send (to this process's own window only).
    #[cfg(windows)]
    #[test]
    fn the_hidden_window_calls_the_hooks() {
        use std::sync::mpsc;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{RegisterWindowMessageW, SendMessageW};
        let (etx, erx) = mpsc::channel();
        let (stx, srx) = mpsc::channel();
        let etx = std::sync::Mutex::new(etx);
        let stx = std::sync::Mutex::new(stx);
        let w = start(Hooks {
            event: Box::new(move |e| etx.lock().unwrap().send(e).unwrap()),
            end_session: Box::new(move |f| stx.lock().unwrap().send(f).unwrap()),
        })
        .expect("window");
        let h = Some(HWND(w.hwnd as *mut _));
        // SAFETY: messages sent to the window this test made
        unsafe {
            let r = SendMessageW(h.unwrap(), WM_QUERYENDSESSION, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(r.0, 1, "never vetoes");
            SendMessageW(h.unwrap(), WM_ENDSESSION, Some(WPARAM(1)), Some(LPARAM(0)));
            let tb = RegisterWindowMessageW(windows::core::w!("TaskbarCreated"));
            SendMessageW(h.unwrap(), tb, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert_eq!(srx.try_recv(), Ok(false));
        assert_eq!(srx.try_recv(), Ok(true));
        assert_eq!(erx.try_recv(), Ok(SessionEvent::TaskbarCreated));
    }
}
