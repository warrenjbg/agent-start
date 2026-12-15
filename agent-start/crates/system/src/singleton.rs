//! One running copy (main.py's main(): the AgentStart.Singleton mutex and the named events). The first start takes
//! the mutex and creates one auto-reset event per core::protocol::Action; a second start sets the event of its
//! action (a plain start: Show) and exits. No text crosses from the second start to the first: only which of the
//! fixed events was set (AGENTS.md rule 6). The installer's AppMutex waits on the same mutex.

use agent_start_core::protocol::{self, Action};

/// The object names (the real ones; tests use their own so they never meet a running app).
#[derive(Clone, Debug)]
pub struct Names {
    pub mutex: String,
    pub events: Vec<(Action, String)>,
}

impl Names {
    pub fn real() -> Self {
        Self {
            mutex: protocol::MUTEX.into(),
            events: Action::ALL.iter().map(|a| (*a, a.event().to_string())).collect(),
        }
    }
}

/// What this start does.
pub enum Start {
    /// the first copy: keep the instance (it holds the mutex and the events) for the life of the process
    First(Instance),
    /// another copy runs (it was told, or there was nothing to tell it): exit now
    Exit,
}

/// The mutex and the events, held for the life of the process (closed by Windows at exit). An update lets go of
/// the mutex just before it starts the installer ([`Instance::release_singleton`]: Setup's AppMutex check must not
/// see this copy) and takes it back when the installer did not start ([`Instance::acquire_singleton`]). The events
/// stay open throughout, as in Python.
pub struct Instance {
    mutex: isize,
    events: Vec<(Action, isize)>,
    /// the mutex's name (for taking it back)
    name: String,
    /// the mutex was held and let go by release_singleton (only then does acquire_singleton create it again)
    released: bool,
}

/// True when a copy holds the mutex (opened for SYNCHRONIZE only and closed again).
#[cfg(windows)]
pub fn running(names: &Names) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    use windows::core::HSTRING;
    // SAFETY: a plain open by name; the handle is closed at once
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(names.mutex.as_str())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

/// The start-up decision (main.py main()): `action` from core::protocol::parse, `tray` for --tray.
/// * an agentstart: URL and no copy running: exit (a toast button after Exit opens nothing);
/// * the first copy: take the mutex, create the events;
/// * a second copy: with --tray exit quietly (a second autostart); else set the action's event (Show for a plain
///   start) and exit. When that fails (an older copy without the events): a plain start says so in a box, a URL
///   exits silently.
#[cfg(windows)]
pub fn start(names: &Names, action: Option<Action>, tray: bool) -> Start {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MessageBoxW};
    use windows::core::{HSTRING, w};
    if action.is_some() && !running(names) {
        return Start::Exit;
    }
    // SAFETY: plain Win32 calls with NUL-terminated names that outlive each call; handles are closed or kept
    unsafe {
        // the name is bound first: nothing (not even freeing a temporary) runs between the call and GetLastError
        let mutex_name = HSTRING::from(names.mutex.as_str());
        let created = CreateMutexW(None, false, &mutex_name);
        let err = GetLastError();
        let m = match created {
            Ok(m) => m,
            // held by a copy started as administrator (its default DACL): that copy runs; this one must not
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() || err == ERROR_ACCESS_DENIED => {
                if action.is_none() && !tray {
                    MessageBoxW(None, w!("Agent Start is already running."), w!("Agent Start"), MB_ICONINFORMATION);
                }
                return Start::Exit;
            }
            Err(_) => return Start::First(Instance::new(0, Vec::new(), names)), // no mutex: run as before
        };
        if err == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(m);
            if tray {
                return Start::Exit;
            }
            let want = action.unwrap_or(Action::Show);
            // this start was the user's (a click): let the running copy take the foreground for its window
            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
            );
            let told = names.events.iter().find(|(a, _)| *a == want).is_some_and(|(_, n)| {
                match OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(n.as_str())) {
                    Ok(e) => {
                        let ok = SetEvent(e).is_ok();
                        let _ = CloseHandle(e);
                        ok
                    }
                    Err(_) => false,
                }
            });
            if !told && action.is_none() {
                MessageBoxW(None, w!("Agent Start is already running."), w!("Agent Start"), MB_ICONINFORMATION);
            }
            return Start::Exit;
        }
        let events = names
            .events
            .iter()
            .filter_map(|(a, n)| {
                let h = CreateEventW(None, false, false, &HSTRING::from(n.as_str())).ok()?;
                Some((*a, h.0 as isize))
            })
            .collect();
        Start::First(Instance::new(m.0 as isize, events, names))
    }
}

/// Bring this process's own window titled `title` to the front (after a second start asked for it). Only windows
/// of this process are looked at.
#[cfg(windows)]
pub fn bring_forward(title: &str) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
    if let Some(h) = own_window(title) {
        let h = HWND(h as *mut _);
        // SAFETY: a window of this process, just found
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE); // minimised: restored, as Python's SW_RESTORE
            }
            let _ = SetForegroundWindow(h);
        }
    }
}

/// The handle of this process's visible top-level window titled `title`, if any (only this process's windows).
#[cfg(windows)]
pub fn own_window(title: &str) -> Option<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;
    struct Find {
        pid: u32,
        title: Vec<u16>,
        hit: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: l is the &mut Find passed below, alive for the whole EnumWindows call
        let f = unsafe { &mut *(l.0 as *mut Find) };
        let mut pid = 0u32;
        let mut buf = [0u16; 64];
        // SAFETY: a query of a window handle EnumWindows gave
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid != f.pid {
            return BOOL(1); // another process's window: its text is never asked for
        }
        // SAFETY: as above; buf outlives the call
        let n = unsafe { GetWindowTextW(h, &mut buf) };
        let visible = unsafe { IsWindowVisible(h) }.as_bool();
        if pid == f.pid && visible && buf[..n.max(0) as usize] == f.title[..] {
            f.hit = Some(h);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut f = Find { pid: std::process::id(), title: title.encode_utf16().collect(), hit: None };
    // SAFETY: the callback only reads window facts and writes into f
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
    }
    f.hit.map(|h| h.0 as isize)
}

/// This window is the one in front (the "Reply finished" toast is for when it is not). Read-only.
#[cfg(windows)]
pub fn is_foreground(hwnd: isize) -> bool {
    // SAFETY: GetForegroundWindow takes nothing and only returns a handle, compared here and never used
    let h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    !h.is_invalid() && h.0 as isize == hwnd
}

#[cfg(not(windows))]
pub fn is_foreground(_hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn bring_forward(_title: &str) {}

#[cfg(not(windows))]
pub fn own_window(_title: &str) -> Option<isize> {
    None
}

#[cfg(not(windows))]
pub fn running(_names: &Names) -> bool {
    false
}

#[cfg(not(windows))]
pub fn start(_names: &Names, _action: Option<Action>, _tray: bool) -> Start {
    Start::First(Instance::new(0, Vec::new(), _names))
}

impl Instance {
    fn new(mutex: isize, events: Vec<(Action, isize)>, names: &Names) -> Instance {
        Instance { mutex, events, name: names.mutex.clone(), released: false }
    }

    /// Close the mutex handle (main.py _release_singleton): the installer's AppMutex check must not see this copy;
    /// it waits for our pid instead. The events stay open. A copy that never held the mutex does nothing.
    pub fn release_singleton(&mut self) {
        let m = std::mem::take(&mut self.mutex);
        if m == 0 {
            return;
        }
        self.released = true;
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            // SAFETY: the mutex handle start() created and kept; taken out of self above, so closed once
            unsafe {
                let _ = CloseHandle(HANDLE(m as *mut _));
            }
        }
    }

    /// Take the mutex back after release_singleton (main.py _acquire_singleton: the installer did not start, so
    /// this copy runs on and is the single instance again). Only after a real release: a copy that never held the
    /// mutex (a review run, a failed create) does not create it here.
    pub fn acquire_singleton(&mut self) {
        if self.mutex != 0 || !self.released {
            return;
        }
        self.released = false;
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::CreateMutexW;
            use windows::core::HSTRING;
            // SAFETY: a plain create by name; the handle is kept in self until release or exit
            if let Ok(m) = unsafe { CreateMutexW(None, false, &HSTRING::from(self.name.as_str())) } {
                self.mutex = m.0 as isize;
            }
        }
    }

    /// The mutex is held by this copy.
    pub fn holds_mutex(&self) -> bool {
        self.mutex != 0
    }

    /// A thread that waits on the events and hands each one set to `on` (which must not block). Runs for the life
    /// of the process.
    pub fn watch(&self, on: impl Fn(Action) + Send + 'static) {
        if self.events.is_empty() {
            return;
        }
        let events = self.events.clone();
        let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
            #[cfg(windows)]
            {
                use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
                use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};
                let handles: Vec<HANDLE> = events.iter().map(|(_, h)| HANDLE(*h as *mut _)).collect();
                loop {
                    // SAFETY: the handles stay open for the life of the process (Instance never closes them)
                    let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if r == WAIT_FAILED {
                        return; // cannot happen while the handles stay open; never spin on it
                    }
                    let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
                    if let Some((a, _)) = events.get(i) {
                        on(*a);
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (events, on);
            }
        });
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Names of this test run only: a running Agent Start (or the installer) never sees them.
    fn names(tag: &str) -> Names {
        let p = format!("AgentStartTest.{}.{tag}", std::process::id());
        Names {
            mutex: format!("{p}.Singleton"),
            events: Action::ALL.iter().map(|a| (*a, format!("{p}.{a:?}"))).collect(),
        }
    }

    #[test]
    fn a_second_start_hands_its_action_over_and_exits() {
        let n = names("hand");
        assert!(!running(&n));
        assert!(matches!(start(&n, Some(Action::GameOff), false), Start::Exit), "a URL with nobody running: exit");
        let Start::First(inst) = start(&n, None, false) else { panic!("the first start keeps running") };
        assert!(running(&n));
        let (tx, rx) = mpsc::channel();
        inst.watch(move |a| {
            let _ = tx.send(a);
        });
        assert!(matches!(start(&n, Some(Action::NotGame), false), Start::Exit));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Action::NotGame));
        assert!(matches!(start(&n, Some(Action::Show), false), Start::Exit));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Action::Show));
        // a second autostart (--tray) tells nothing
        assert!(matches!(start(&n, None, true), Start::Exit));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn an_update_lets_go_of_the_mutex_and_takes_it_back() {
        let n = names("release");
        let Start::First(mut inst) = start(&n, None, false) else { panic!("the first start keeps running") };
        assert!(inst.holds_mutex() && running(&n));
        let (tx, rx) = mpsc::channel();
        inst.watch(move |a| {
            let _ = tx.send(a);
        });
        inst.release_singleton();
        assert!(!inst.holds_mutex());
        assert!(!running(&n), "released: the installer's AppMutex check no longer sees this copy");
        inst.release_singleton(); // twice: nothing more to close
        // the events stay open: a start in this window finds no mutex, so it would be a first copy itself; the
        // running copy still hears an event set by name
        {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
            use windows::core::HSTRING;
            let ev = &n.events.iter().find(|(a, _)| *a == Action::Show).unwrap().1;
            // SAFETY: an event of this test's own names, closed at once
            unsafe {
                let e = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(ev.as_str())).expect("event kept");
                let _ = SetEvent(e);
                let _ = CloseHandle(e);
            }
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Action::Show));
        inst.acquire_singleton();
        assert!(inst.holds_mutex() && running(&n), "the installer did not start: the single instance again");
        assert!(matches!(start(&n, None, true), Start::Exit), "a second start sees it again");
        inst.acquire_singleton(); // held: nothing more
        assert!(inst.holds_mutex());
    }

    #[test]
    fn a_copy_that_never_held_the_mutex_does_not_create_it() {
        let n = names("never");
        let mut inst = Instance::new(0, Vec::new(), &n);
        inst.release_singleton();
        inst.acquire_singleton();
        assert!(!inst.holds_mutex() && !running(&n));
    }
}
