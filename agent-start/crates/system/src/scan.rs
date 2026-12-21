//! The detector's inputs from the real PC (detector.collect_processes, enum_real_windows, _PdhGpu): the process
//! table with each process's exe path and command line, the real top-level windows per process, and the GPU's
//! dedicated memory per process and per adapter. Read-only: a process is opened with query rights only, to read
//! its image path and command line; nothing is ended, started, signalled or written. The command line is handed
//! to the engine's identity rule only: never logged, never run (AGENTS.md rule 6).

use std::collections::{BTreeMap, HashMap};

use agent_start_core::detector::ProcInfo;

use crate::proc_table::{ProcessTable, SysProc, WinProcessTable};

/// One pass: the kernel table merged with each process's exe and command line (None where Windows refuses).
/// Returns the table too (sessions for the session rule).
pub fn collect_processes() -> Option<(BTreeMap<u32, ProcInfo>, Vec<SysProc>)> {
    let table = WinProcessTable.snapshot()?;
    let mut out = BTreeMap::new();
    for p in &table {
        let (exe, cmdline) = if p.pid == 0 || p.pid == 4 { (None, None) } else { win::exe_and_cmdline(p.pid) };
        out.insert(p.pid, ProcInfo {
            pid: p.pid,
            name: p.name.clone(),
            exe,
            ppid: Some(p.ppid),
            create_time: p.create_time,
            rss: p.wset,
            cmdline,
        });
    }
    Some((out, table))
}

/// The detector's scan as the app runs it (ProcessDetector._build): the configured engine's sweep rule, the
/// supervisor's protected pids (extra_hard_pids) and the apps this app started again (released). Read-only.
pub fn scan_apps(
    cfg: &serde_json::Value,
    engine: &dyn agent_start_core::engines::Engine,
    extra_hard_pids: std::collections::HashSet<u32>,
    released: Vec<(u32, f64)>,
) -> Option<(Vec<agent_start_core::detector::App>, BTreeMap<u32, ProcInfo>)> {
    use agent_start_core::detector::{GraphContext, TREE_PROTECTED, build_apps, norm};
    let strs = |k: &str| -> Vec<String> {
        cfg[k].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let num = |k: &str, d: f64| cfg[k].as_f64().unwrap_or(d);
    let (procs, table) = collect_processes()?;
    let windows = enum_real_windows();
    let (vram, cap) = PdhGpu::new().snapshot();
    let me = std::process::id();
    let ours = table.iter().find(|p| p.pid == me).map(|p| p.session_id);
    let sessions: HashMap<u32, u32> = table.iter().map(|p| (p.pid, p.session_id)).collect();
    let session_ok = move |pid: u32| ours.is_some() && sessions.get(&pid).copied() == ours;
    let host = crate::WinHost;
    let rule = agent_start_core::engines::sweep_rule(engine, cfg, &host);
    let mut tree: std::collections::HashSet<String> = TREE_PROTECTED.iter().map(|s| s.to_string()).collect();
    tree.extend(strs("user_whitelist").iter().map(|n| norm(n)));
    let ctx = GraphContext {
        self_pid: Some(me),
        extra_hard_pids,
        released,
        tree_protected: tree,
        strata_dir: cfg["strata_dir"].as_str().unwrap_or("").into(),
        system_root: std::env::var("SystemRoot").or_else(|_| std::env::var("windir")).unwrap_or_default(),
        game_dirs: strs("game_dirs"),
        min_ram_mb: num("min_ram_mb", 250.0),
        min_vram_mb: num("min_vram_mb", 200.0),
        min_game_ram_mb: num("min_game_ram_mb", 50.0),
        game_exclude: strs("game_exclude").iter().filter(|n| !n.is_empty()).map(|n| norm(n)).collect(),
        windows,
        vram_mb: vram,
        vram_cap_mb: cap,
        session_ok: &session_ok,
        engine_protects: Some(&rule),
        cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
        ..Default::default()
    };
    let mut apps = build_apps(&procs, &ctx);
    apps.sort_by(|a, b| b.ram_mb.total_cmp(&a.ram_mb).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Some((apps, procs))
}

/// The watchers' snapshot (game_watch.take_snapshot + the kernel table in one): every process's name, parent,
/// create time, session and working sets, and its exe path. Read-only: a process is opened with query rights only,
/// once per (pid, create time); later passes reuse the path. None when the table cannot be read.
#[derive(Default)]
pub struct WatchSnapshot {
    exes: HashMap<(u32, u64), Option<String>>,
}

impl WatchSnapshot {
    pub fn take(&mut self) -> Option<Vec<agent_start_core::game_watch::WProc>> {
        let table = WinProcessTable.snapshot()?;
        let mut live = std::collections::HashSet::new();
        let mut out = Vec::with_capacity(table.len());
        for p in table {
            let exe = match p.create_time {
                Some(ct) if p.pid != 0 && p.pid != 4 => {
                    let key = (p.pid, ct.to_bits());
                    live.insert(key);
                    self.exes.entry(key).or_insert_with(|| win::exe_path(p.pid)).clone()
                }
                _ => None,
            };
            out.push(agent_start_core::game_watch::WProc {
                pid: p.pid,
                name: p.name,
                exe,
                create_time: p.create_time,
                ppid: Some(p.ppid),
                session_id: Some(p.session_id),
                wset: p.wset,
                wset_private: p.wset_private,
                dead: false,
            });
        }
        self.exes.retain(|k, _| live.contains(k)); // processes gone: forget their paths
        Some(out)
    }
}

/// One process's command line, read with query rights only (None = unreadable). Handed to the engine's identity
/// rule only: never logged, never run.
pub fn cmdline(pid: u32) -> Option<Vec<String>> {
    win::exe_and_cmdline(pid).1
}

/// One process's exe and command line, read with query rights only (None = unreadable).
pub fn exe_and_cmdline(pid: u32) -> (Option<String>, Option<Vec<String>>) {
    win::exe_and_cmdline(pid)
}

/// One EnumWindows pass -> {pid: [real top-level windows]} (visible, titled, not a tool window, unowned, not
/// cloaked, non-empty). The title is only tested for being non-empty.
pub fn enum_real_windows() -> HashMap<u32, Vec<u64>> {
    win::real_windows()
}

/// GPU dedicated memory from the performance counters, as the Python detector reads it.
pub struct PdhGpu {
    adapter: Option<win::Query>,
    process: Option<win::Query>,
}

impl Default for PdhGpu {
    fn default() -> Self {
        Self::new()
    }
}

impl PdhGpu {
    pub fn new() -> Self {
        Self { adapter: None, process: None }
    }

    /// The busiest adapter's dedicated usage, MB.
    pub fn adapter_used_mb(&mut self) -> Option<f64> {
        if self.adapter.is_none() {
            self.adapter = win::Query::open("\\GPU Adapter Memory(*)\\Dedicated Usage");
        }
        let vals = self.adapter.as_ref()?.read()?;
        vals.into_iter().map(|(_, v)| v / MB).reduce(f64::max)
    }

    /// {pid: dedicated MB} summed over instances (unclamped).
    pub fn process_used_mb(&mut self) -> Option<HashMap<u32, f64>> {
        if self.process.is_none() {
            self.process = win::Query::open("\\GPU Process Memory(*)\\Dedicated Usage");
        }
        let vals = self.process.as_ref()?.read()?;
        let mut out = HashMap::new();
        for (inst, v) in vals {
            if let Some(pid) = pid_of_instance(&inst) {
                *out.entry(pid).or_insert(0.0) += v.max(0.0) / MB;
            }
        }
        Some(out)
    }

    /// {pid: dedicated MB} on the busiest adapter only (the card the engine fills): a process's instances on another
    /// adapter (an integrated GPU) are not added in. None when a counter cannot be read or names no adapter.
    pub fn process_used_mb_busiest(&mut self) -> Option<HashMap<u32, f64>> {
        if self.adapter.is_none() {
            self.adapter = win::Query::open("\\GPU Adapter Memory(*)\\Dedicated Usage");
        }
        let adapters = self.adapter.as_ref()?.read()?;
        let luid = busiest_luid(&adapters)?;
        if self.process.is_none() {
            self.process = win::Query::open("\\GPU Process Memory(*)\\Dedicated Usage");
        }
        let vals = self.process.as_ref()?.read()?;
        Some(per_pid_on(&vals, &luid))
    }

    /// detector._vram_snapshot: per-pid values clamped to the adapter's, and the adapter's.
    pub fn snapshot(&mut self) -> (Option<HashMap<u32, f64>>, Option<f64>) {
        let cap = self.adapter_used_mb();
        let per = self.process_used_mb();
        match (per, cap) {
            (Some(per), Some(cap)) => (Some(per.into_iter().map(|(p, v)| (p, v.min(cap))).collect()), Some(cap)),
            _ => (None, cap),
        }
    }
}

const MB: f64 = 1024.0 * 1024.0;

/// The adapter part of an instance name, "luid_0x00000000_0x0000d3b5" (lower case), from "luid_0x.._0x.._phys_0"
/// or "pid_12_luid_0x.._0x.._phys_0".
fn luid_of(inst: &str) -> Option<String> {
    let low = inst.to_ascii_lowercase();
    let at = low.find("luid_")?;
    let parts: Vec<&str> = low[at + 5..].split('_').take(2).collect();
    let hex = |p: &str| p.len() > 2 && p.starts_with("0x") && p[2..].chars().all(|c| c.is_ascii_hexdigit());
    (parts.len() == 2 && parts.iter().all(|p| hex(p))).then(|| format!("luid_{}_{}", parts[0], parts[1]))
}

/// The adapter with the most dedicated memory in use (the card), from the adapter counter's instances.
fn busiest_luid(adapters: &[(String, f64)]) -> Option<String> {
    adapters.iter().filter(|(i, v)| v.is_finite() && luid_of(i).is_some()).max_by(|a, b| a.1.total_cmp(&b.1))
        .and_then(|(i, _)| luid_of(i))
}

/// {pid: MB} of the process counter's instances on one adapter, summed per pid (unclamped).
fn per_pid_on(vals: &[(String, f64)], luid: &str) -> HashMap<u32, f64> {
    let mut out = HashMap::new();
    for (inst, v) in vals {
        if luid_of(inst).as_deref() != Some(luid) {
            continue;
        }
        if let Some(pid) = pid_of_instance(inst) {
            *out.entry(pid).or_insert(0.0) += v.max(0.0) / MB;
        }
    }
    out
}

/// The pid in a "pid_1234_luid_..." instance name (re.search(r"pid_(\d+)_", re.IGNORECASE)).
fn pid_of_instance(inst: &str) -> Option<u32> {
    let low = inst.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = low[from..].find("pid_") {
        let start = from + i + 4;
        let digits: String = low[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && low[start + digits.len()..].starts_with('_') {
            return digits.parse().ok();
        }
        from = start;
    }
    None
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, HSTRING, PWSTR};

    const PROCESS_COMMAND_LINE_INFORMATION: PROCESSINFOCLASS = PROCESSINFOCLASS(60);

    /// The image path only (no command line), query rights only.
    pub fn exe_path(pid: u32) -> Option<String> {
        // SAFETY: query rights only; the handle is closed below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len u16s; len receives the written length.
        let exe = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]))
            .filter(|s| !s.is_empty());
        // SAFETY: the handle opened above.
        unsafe {
            let _ = CloseHandle(h);
        }
        exe
    }

    pub fn exe_and_cmdline(pid: u32) -> (Option<String>, Option<Vec<String>>) {
        // SAFETY: query rights only; the handle is closed below.
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return (None, None);
        };
        let mut buf = vec![0u16; 32768];                 // the longest Win32 path, like psutil
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len u16s; len receives the written length.
        let exe = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]))
            .filter(|s| !s.is_empty());
        let cmd = command_line(h);
        // SAFETY: the handle opened above.
        unsafe {
            let _ = CloseHandle(h);
        }
        (exe, cmd)
    }

    /// ProcessCommandLineInformation: a UNICODE_STRING followed by its text, split like psutil does
    /// (CommandLineToArgvW rules are not needed for the engine rule, which joins the parts again).
    fn command_line(h: windows::Win32::Foundation::HANDLE) -> Option<Vec<String>> {
        let mut size = 4096u32;
        for _ in 0..3 {
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let mut ret = 0u32;
            // SAFETY: buf is writable for `size` bytes.
            let st = unsafe {
                NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), size, &mut ret)
            };
            if st.0 == 0 {
                // SAFETY: the kernel wrote a UNICODE_STRING at the start whose Buffer points inside buf.
                let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size as usize) };
                let n = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
                let ptr = u64::from_le_bytes(bytes[8..16].try_into().ok()?) as usize;
                let start = ptr.checked_sub(buf.as_ptr() as usize)?;
                let text = bytes.get(start..start.checked_add(n & !1)?)?;
                let units: Vec<u16> = text.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let s = String::from_utf16_lossy(&units);
                // split like CommandLineToArgvW / psutil, so rules reading single arguments see Python's argv
                return Some(agent_start_core::cmdline::split_windows(&s));
            }
            if ret <= size {
                return None;
            }
            size = ret + 64;
        }
        None
    }

    fn is_real_window(hwnd: HWND) -> bool {
        // SAFETY: read-only queries on a window handle EnumWindows gave us; nothing is sent to the window.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return false;
            }
            let mut t = [0u16; 2];
            if GetWindowTextW(hwnd, &mut t) == 0 {
                return false;
            }
            if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
            let mut cloaked = 0i32;
            if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut i32).cast(), 4).is_ok()
                && cloaked != 0
            {
                return false;
            }
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).is_ok() && r.right > r.left && r.bottom > r.top
        }
    }

    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut HashMap real_windows passed in, alive for the EnumWindows call.
        let found = unsafe { &mut *(lp.0 as *mut HashMap<u32, Vec<u64>>) };
        if is_real_window(hwnd) {
            let mut pid = 0u32;
            // SAFETY: out-parameter.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            found.entry(pid).or_default().push(hwnd.0 as usize as u64);
        }
        BOOL(1)
    }

    pub fn real_windows() -> HashMap<u32, Vec<u64>> {
        let mut found: HashMap<u32, Vec<u64>> = HashMap::new();
        // SAFETY: the callback only reads window state and fills `found`, which outlives the call.
        let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) };
        found
    }

    /// One open PDH query with one counter (kept open and reused, as the Python detector does).
    pub struct Query {
        q: PDH_HQUERY,
        c: PDH_HCOUNTER,
    }

    // SAFETY: PDH handles may be used from any thread; one owner at a time.
    unsafe impl Send for Query {}

    impl Query {
        pub fn open(path: &str) -> Option<Query> {
            let mut q = PDH_HQUERY::default();
            let mut c = PDH_HCOUNTER::default();
            // SAFETY: out-parameters; the query is closed on failure and in Drop.
            unsafe {
                if PdhOpenQueryW(None, 0, &mut q) != 0 {
                    return None;
                }
                if PdhAddEnglishCounterW(q, &HSTRING::from(path), 0, &mut c) != 0 {
                    PdhCloseQuery(q);
                    return None;
                }
            }
            Some(Query { q, c })
        }

        /// (instance, value) pairs of one collection; None when PDH fails.
        pub fn read(&self) -> Option<Vec<(String, f64)>> {
            // SAFETY: the buffer is sized by PDH's first call; item names point inside it.
            unsafe {
                if PdhCollectQueryData(self.q) != 0 {
                    return None;
                }
                let (mut size, mut count) = (0u32, 0u32);
                let st = PdhGetFormattedCounterArrayW(self.c, PDH_FMT_LARGE, &mut size, &mut count, None);
                if st != PDH_MORE_DATA {
                    return if st == 0 { Some(Vec::new()) } else { None };
                }
                let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
                let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                if PdhGetFormattedCounterArrayW(self.c, PDH_FMT_LARGE, &mut size, &mut count, Some(items)) != 0 {
                    return None;
                }
                let mut out = Vec::with_capacity(count as usize);
                for i in 0..count as usize {
                    let it = &*items.add(i);
                    let name = it.szName.to_string().unwrap_or_default();
                    out.push((name, it.FmtValue.Anonymous.largeValue as f64));
                }
                Some(out)
            }
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: the query this struct opened.
            unsafe {
                PdhCloseQuery(self.q);
            }
        }
    }
}

#[cfg(not(windows))]
mod win {
    use super::*;
    pub fn exe_path(_: u32) -> Option<String> {
        None
    }
    pub fn exe_and_cmdline(_: u32) -> (Option<String>, Option<Vec<String>>) {
        (None, None)
    }
    pub fn real_windows() -> HashMap<u32, Vec<u64>> {
        HashMap::new()
    }
    pub struct Query;
    impl Query {
        pub fn open(_: &str) -> Option<Query> {
            None
        }
        pub fn read(&self) -> Option<Vec<(String, f64)>> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_is_read_on_the_card_only() {
        let gb = 1024.0 * MB;
        let adapters = vec![
            ("luid_0x00000000_0x0000A1B2_phys_0".to_string(), 0.3 * gb), // the integrated GPU
            ("luid_0x00000000_0x0000D3B5_phys_0".to_string(), 15.3 * gb), // the card
        ];
        let luid = busiest_luid(&adapters).unwrap();
        assert_eq!(luid, "luid_0x00000000_0x0000d3b5");
        let vals = vec![
            ("pid_100_luid_0x00000000_0x0000D3B5_phys_0".to_string(), 12.9 * gb),
            ("pid_100_luid_0x00000000_0x0000A1B2_phys_0".to_string(), 0.2 * gb),
            ("pid_7_luid_0x00000000_0x0000d3b5_phys_0".to_string(), 1.0 * gb),
            ("pid_7_luid_0x00000000_0x0000d3b5_phys_1".to_string(), 0.5 * gb),
            ("pid_9_luid_0x00000000_0x0000A1B2_phys_0".to_string(), 2.0 * gb),
        ];
        let per = per_pid_on(&vals, &luid);
        assert!((per[&100] / 1024.0 - 12.9).abs() < 1e-9, "the integrated GPU's share is not added");
        assert!((per[&7] / 1024.0 - 1.5).abs() < 1e-9, "both instances on the card");
        assert!(!per.contains_key(&9));
        assert_eq!(luid_of("luid_0x0_zz_phys_0"), None);
        assert_eq!(busiest_luid(&[("junk".into(), 1.0)]), None);
    }

    #[test]
    fn pid_of_instance_matches_python_regex() {
        assert_eq!(pid_of_instance("pid_1234_luid_0x00000000_0x0000D3B5_phys_0"), Some(1234));
        assert_eq!(pid_of_instance("PID_7_x"), Some(7));
        assert_eq!(pid_of_instance("pid_x_pid_9_"), Some(9));
        assert_eq!(pid_of_instance("pid_12"), None);
        assert_eq!(pid_of_instance("luid_0x0"), None);
    }

    #[test]
    fn own_process_is_read() {
        // read-only: this test process's own row, exe and command line
        let (procs, _) = collect_processes().expect("table");
        let me = &procs[&std::process::id()];
        let exe = std::env::current_exe().unwrap();
        assert!(me.exe.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&exe.to_string_lossy())), "{me:?}");
        assert!(me.cmdline.as_ref().is_some_and(|c| !c.is_empty()), "{me:?}");
        let mut pdh = PdhGpu::new();
        let (per, cap) = pdh.snapshot();
        println!("windows: {}, pdh per-process: {:?}, adapter: {cap:?}", enum_real_windows().len(),
                 per.map(|p| p.len()));
    }

    #[test]
    fn watch_snapshot_reads_own_row_and_caches_paths() {
        // read-only: this test process's own row; a second pass opens no process it has seen
        let mut snap = WatchSnapshot::default();
        let rows = snap.take().expect("table");
        let me = rows.iter().find(|p| p.pid == std::process::id()).expect("own row");
        let exe = std::env::current_exe().unwrap();
        assert!(me.exe.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&exe.to_string_lossy())), "{me:?}");
        assert!(me.create_time.is_some() && me.session_id.is_some() && me.wset >= me.wset_private, "{me:?}");
        let cached = snap.exes.len();
        assert!(cached > 0 && cached <= rows.len());
        let again = snap.take().expect("table");
        assert!(again.iter().any(|p| p.pid == std::process::id()));
        assert!(cmdline(std::process::id()).is_some_and(|c| !c.is_empty()));
    }
}
