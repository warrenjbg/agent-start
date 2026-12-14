//! Closing the apps the user ticked, and starting them again (the Windows side of core::sweep; detector._kill_apps,
//! capture_launch_record and reopen.launch).
//!
//! A member is only ever touched through a handle opened on its pid whose create time matched the scan the user
//! saw; the handle is held until the end, so the pid cannot be reused meanwhile. Windows get WM_CLOSE only while
//! they still belong to one of those processes. Then TerminateProcess on the same handles: roots first, then the
//! rest, a second time for survivors. No tree kill, nothing by name, no shell.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_start_core::server_manager::{ProcessIdentity, child_env};
use agent_start_core::sweep::{LaunchPlan, LaunchRecord, Target};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{
    OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
use windows::core::PWSTR;

use crate::engine_sys::{Handle, create_time, exited, matches, open};

/// What a sweep did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CloseResult {
    pub closed: Vec<String>,
    pub freed_mb: f64,
    /// (name, pid, why)
    pub failed: Vec<(String, u32, String)>,
    /// launch records of the apps that really closed (captured before anything was closed)
    pub records: Vec<LaunchRecord>,
}

fn elevated(h: &Handle) -> bool {
    // anything unreadable counts as elevated (the safe side: it is then never started again)
    let mut tok = HANDLE::default();
    // SAFETY: a valid process handle, an out pointer to a local
    if unsafe { OpenProcessToken(h.0, TOKEN_QUERY, &mut tok) }.is_err() {
        return true;
    }
    let mut e = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    // SAFETY: e is a TOKEN_ELEVATION of the size given
    let ok = unsafe {
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        GetTokenInformation(tok, TokenElevation, Some((&raw mut e).cast()), size, &mut len)
    }
    .is_ok();
    // SAFETY: the token opened above
    unsafe {
        let _ = CloseHandle(tok);
    }
    !ok || e.TokenIsElevated != 0
}

fn aumid(h: &Handle) -> Option<String> {
    let mut buf = vec![0u16; 131];
    let mut len = buf.len() as u32;
    // SAFETY: buf holds len u16s
    let rc = unsafe { GetApplicationUserModelId(h.0, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if rc.0 != 0 {
        return None; // unpackaged, or unreadable
    }
    let s = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())]);
    (!s.is_empty()).then_some(s)
}

/// How to start `t` again, read from its root process while it still runs (None when the root is gone or changed).
pub fn capture(t: &Target) -> Option<LaunchRecord> {
    let h = open(t.pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    // holding the handle pins the pid; the create time proves it is still the app the user ticked
    if !matches(&h, &ProcessIdentity { pid: t.pid, create_time: t.create_time }) {
        return None;
    }
    let (exe, cmdline) = crate::scan::exe_and_cmdline(t.pid);
    Some(LaunchRecord {
        name: t.name.clone(),
        exe: exe.unwrap_or_default(),
        cmdline: cmdline.unwrap_or_default(),
        cwd: String::new(), // not read (another process's working folder): such a record starts in the exe's folder
        category: t.category.to_string(),
        create_time: t.create_time,
        elevated: elevated(&h),
        aumid: aumid(&h),
        sealed: true,
    })
}

fn wait_all(handles: &[(usize, u32, Handle)], secs: f64) {
    let deadline = Instant::now() + Duration::from_secs_f64(secs);
    for (_, _, h) in handles {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
        exited(h, left);
    }
}

/// Close the targets (only their listed members and windows). Records are captured first.
pub fn close(targets: &[Target]) -> CloseResult {
    let mut res = CloseResult::default();
    let records: Vec<Option<LaunchRecord>> = targets.iter().map(capture).collect();
    // every member through a handle that matched the shown scan; held until the end
    let mut held: Vec<(usize, u32, Handle)> = Vec::new();
    for (i, t) in targets.iter().enumerate() {
        for &(pid, ct) in &t.members {
            let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
            match open(pid, access) {
                Ok(h) if matches(&h, &ProcessIdentity { pid, create_time: ct }) && !exited(&h, 0) => {
                    held.push((i, pid, h));
                }
                Ok(_) => {}
                Err(e) => {
                    if open(pid, PROCESS_QUERY_LIMITED_INFORMATION).is_ok() {
                        res.failed.push((t.name.clone(), pid, format!("access denied: {e}")));
                    }
                }
            }
        }
    }
    let ours: Vec<u32> = held.iter().map(|(_, p, _)| *p).collect();
    let mut posted = false;
    for t in targets {
        for &hw in &t.hwnds {
            let hwnd = HWND(hw as usize as *mut _);
            let mut owner = 0u32;
            // SAFETY: a plain query; a stale handle just yields 0
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
            if owner != 0 && ours.contains(&owner) {
                // SAFETY: posting WM_CLOSE to a window of a process we hold and verified
                if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
                    posted = true;
                }
            }
        }
    }
    if posted {
        wait_all(&held, 3.0);
    }
    let terminate = |pass: &[&(usize, u32, Handle)]| {
        for (i, pid, h) in pass {
            if !exited(h, 0) {
                // SAFETY: the same verified handle with PROCESS_TERMINATE
                if let Err(e) = unsafe { TerminateProcess(h.0, 1) } {
                    let _ = (i, pid, e);
                }
            }
        }
    };
    let roots: Vec<&(usize, u32, Handle)> = held.iter().filter(|(i, p, _)| targets[*i].pid == *p).collect();
    let rest: Vec<&(usize, u32, Handle)> = held.iter().filter(|(i, p, _)| targets[*i].pid != *p).collect();
    terminate(&roots);
    terminate(&rest);
    wait_all(&held, 3.0);
    let survivors: Vec<&(usize, u32, Handle)> = held.iter().filter(|(_, _, h)| !exited(h, 0)).collect();
    if !survivors.is_empty() {
        terminate(&survivors);
        wait_all(&held, 2.0);
    }
    for (i, t) in targets.iter().enumerate() {
        let mine: Vec<&(usize, u32, Handle)> = held.iter().filter(|(j, _, _)| *j == i).collect();
        if mine.is_empty() {
            // nothing of it was still the process the user saw: left alone, and not reported as closed
            res.failed.push((t.name.clone(), t.pid, "changed since the list was shown; left running".into()));
            continue;
        }
        if mine.iter().all(|(_, _, h)| exited(h, 0)) {
            res.closed.push(t.name.clone());
            res.freed_mb += t.ram_mb;
            if let Some(r) = &records[i] {
                res.records.push(r.clone());
            }
        } else {
            res.failed.push((t.name.clone(), t.pid, "still running after kill".into()));
        }
    }
    res.freed_mb = (res.freed_mb * 10.0).round() / 10.0;
    res
}

/// The exe paths (lower case) of every process now running: "already reopened by hand" is not started twice.
pub fn running_exes() -> std::collections::HashSet<String> {
    use crate::ProcessTable;
    let Some(table) = crate::WinProcessTable.snapshot() else { return Default::default() };
    table
        .iter()
        .filter(|p| p.pid > 4)
        .filter_map(|p| crate::scan::exe_and_cmdline(p.pid).0)
        .map(|e| e.to_lowercase())
        .collect()
}

/// Start one reopen plan (core::sweep::launch_plan): detached, no window of ours, no shell. Returns its identity.
pub fn launch(plan: &LaunchPlan) -> Result<ProcessIdentity, String> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let env: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .collect();
    let env = child_env(&env);
    let run = |flags: u32| {
        let mut c = Command::new(&plan.program);
        c.args(plan.argv.iter().skip(1)).env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(flags);
        if let Some(d) = &plan.cwd {
            c.current_dir(d);
        }
        c.spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // a job that forbids breaking away refuses the flag: start inside it then
    let child = run(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| run(base)).map_err(|e| e.to_string())?;
    let pid = child.id();
    // the create time from the child's own handle (no pid lookup); unreadable = 0.0, which matches nothing, so the
    // app stays protected as this app's child (the safe side)
    use std::os::windows::io::AsRawHandle;
    let h = Handle(HANDLE(child.as_raw_handle()));
    let ct = create_time(&h);
    std::mem::forget(h); // the handle belongs to `child`
    drop(child); // detached: not waited for, not ended by us
    Ok(ProcessIdentity { pid, create_time: ct.unwrap_or(0.0) })
}

#[cfg(test)]
mod tests {
    //! Processes this test starts itself (ping), never the user's apps.
    use super::*;

    fn ping(secs: u32) -> (std::process::Child, f64) {
        let exe = format!(r"{}\System32\PING.EXE", std::env::var("SystemRoot").unwrap());
        let c = Command::new(exe).args(["-n", &secs.to_string(), "127.0.0.1"]).stdout(Stdio::null())
            .creation_flags(0x0800_0000).spawn().unwrap();
        let ct = create_time(&open(c.id(), PROCESS_QUERY_LIMITED_INFORMATION).unwrap()).unwrap();
        (c, ct)
    }

    fn target(name: &str, members: &[(u32, f64)]) -> Target {
        Target {
            name: name.into(),
            pid: members[0].0,
            create_time: members[0].1,
            category: "background",
            ram_mb: 1.0,
            members: members.to_vec(),
            hwnds: vec![],
        }
    }

    #[test]
    fn closes_only_verified_members_and_captures_first() {
        let (mut a, act) = ping(30);
        let (mut b, bct) = ping(30);
        // b is listed with a wrong create time (a reused pid): it is never touched
        let res = close(&[target("a", &[(a.id(), act)]), target("b", &[(b.id(), bct - 5.0)])]);
        assert_eq!(res.closed, vec!["a".to_string()], "{res:?}");
        assert!(res.failed.iter().any(|f| f.0 == "b" && f.2.contains("changed")), "b is reported, not closed");
        assert!(a.try_wait().unwrap().is_some(), "a was closed");
        assert!(b.try_wait().unwrap().is_none(), "b, not verified, still runs");
        assert_eq!(res.records.len(), 1, "a record only for the verified root: {:?}", res.records);
        assert!(res.records[0].exe.to_lowercase().ends_with("ping.exe") && res.records[0].sealed);
        assert!(res.records[0].cmdline.iter().any(|x| x == "127.0.0.1"));
        let _ = b.kill();
        let _ = b.wait();
        // reopen plan: the program alone (unsealed) starts and is ours to end
        let exe = res.records[0].exe.clone();
        let argv = vec![exe.clone(), "-n".into(), "30".into(), "127.0.0.1".into()];
        let plan = LaunchPlan { program: exe, argv, cwd: None };
        let id = launch(&plan).unwrap();
        let h = open(id.pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE).unwrap();
        assert!(matches(&h, &id) && !exited(&h, 0));
        // SAFETY: the test's own ping
        unsafe { TerminateProcess(h.0, 1).unwrap() };
        assert!(exited(&h, 5000));
    }
}
