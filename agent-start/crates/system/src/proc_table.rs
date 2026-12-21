//! The kernel's process table in one call (mem_watch.system_process_table in Python): every process's parent,
//! create time, session, working set, private working set and image name, without opening any process (so it works
//! for elevated and protected processes too). Read-only: nothing here can end, start or signal a process.

use std::sync::atomic::{AtomicUsize, Ordering};

/// One row of the table. `create_time` is Unix seconds (None when the kernel gives none: Idle, System).
#[derive(Debug, Clone, PartialEq)]
pub struct SysProc {
    pub pid: u32,
    pub ppid: u32,
    pub create_time: Option<f64>,
    pub session_id: u32,
    /// working set, bytes (== psutil memory_info().rss on Windows)
    pub wset: u64,
    /// private working set, bytes: the part only this process holds (mapped files excluded)
    pub wset_private: u64,
    pub threads: u32,
    /// image name as the kernel keeps it ("chrome.exe"); "System Idle Process" for pid 0, as psutil names it
    pub name: String,
}

/// Read-only process table source: the real PC, or a fake in tests.
pub trait ProcessTable: Send + Sync {
    fn snapshot(&self) -> Option<Vec<SysProc>>;
}

/// The real PC (NtQuerySystemInformation(SystemProcessInformation)).
pub struct WinProcessTable;

impl ProcessTable for WinProcessTable {
    fn snapshot(&self) -> Option<Vec<SysProc>> {
        win::query()
    }
}

// x64 layout of SYSTEM_PROCESS_INFORMATION (the offsets mem_watch.py reads, plus the image name and thread count)
const OFF_NEXT: usize = 0;
const OFF_THREADS: usize = 4;
const OFF_WSET_PRIVATE: usize = 8; // WorkingSetPrivateSize (LARGE_INTEGER), Windows 7 and later
const OFF_CT: usize = 32;
const OFF_NAME_LEN: usize = 56; // UNICODE_STRING ImageName: Length (bytes) at 56, Buffer pointer at 64
const OFF_NAME_PTR: usize = 64;
const OFF_PID: usize = 80;
const OFF_PPID: usize = 88;
const OFF_SID: usize = 100;
const OFF_WSET: usize = 144;
const EPOCH_DELTA_S: f64 = 11_644_473_600.0;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Walk the entries of one SystemProcessInformation buffer. `base` is the address the buffer had when the kernel
/// filled it: an image name's pointer is turned back into an offset and only read when it lies inside `raw`.
pub fn parse(raw: &[u8], base: usize) -> Vec<SysProc> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + OFF_WSET + 8 <= raw.len() {
        let e = &raw[off..];
        let nxt = u32_at(e, OFF_NEXT) as usize;
        let ct100 = u64_at(e, OFF_CT) as i64;
        let pid = u64_at(e, OFF_PID) as u32;
        let name_len = u16_at(e, OFF_NAME_LEN) as usize;
        let name_ptr = u64_at(e, OFF_NAME_PTR) as usize;
        let mut name = String::new();
        if name_len > 0 && name_ptr >= base {
            let start = name_ptr - base;
            if let Some(bytes) = raw.get(start..start.saturating_add(name_len & !1)) {
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                name = String::from_utf16_lossy(&units);
            }
        }
        if pid == 0 && name.is_empty() {
            name = "System Idle Process".into();
        }
        out.push(SysProc {
            pid,
            ppid: u64_at(e, OFF_PPID) as u32,
            create_time: (ct100 > 0).then(|| ct100 as f64 / 1e7 - EPOCH_DELTA_S),
            session_id: u32_at(e, OFF_SID),
            wset: u64_at(e, OFF_WSET),
            wset_private: (u64_at(e, OFF_WSET_PRIVATE) as i64).max(0) as u64,
            threads: u32_at(e, OFF_THREADS),
            name,
        });
        if nxt == 0 {
            break;
        }
        off += nxt;
    }
    out
}

/// The buffer size that worked last time (the table grows and shrinks a little between calls).
static LAST_SIZE: AtomicUsize = AtomicUsize::new(1 << 20);

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};

    const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xC000_0004;

    pub fn query() -> Option<Vec<SysProc>> {
        if size_of::<usize>() != 8 {
            return None; // the offsets above are the x64 layout
        }
        let mut size = LAST_SIZE.load(Ordering::Relaxed);
        for _ in 0..6 {
            // u64 words: the kernel wants the buffer 8-byte aligned
            let mut buf = vec![0u64; size.div_ceil(8)];
            let mut ret = 0u32;
            // SAFETY: buf is writable for `size` bytes (rounded up to whole words); ret receives the needed size.
            let status = unsafe {
                NtQuerySystemInformation(SystemProcessInformation, buf.as_mut_ptr().cast(), size as u32, &mut ret)
            }
            .0 as u32;
            if status == 0 {
                LAST_SIZE.store(size, Ordering::Relaxed);
                let base = buf.as_ptr() as usize;
                // SAFETY: viewing the same initialised u64 buffer as bytes; it outlives the slice.
                let raw = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size) };
                return Some(parse(raw, base));
            }
            if status != STATUS_INFO_LENGTH_MISMATCH {
                return None;
            }
            size = (size * 2).max(ret as usize + (64 << 10));
        }
        None
    }
}

#[cfg(not(windows))]
mod win {
    pub fn query() -> Option<Vec<super::SysProc>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(buf: &mut [u8], off: usize, next: u32, pid: u64, name_at: Option<(usize, &str)>, base: usize) {
        let e = &mut buf[off..];
        e[OFF_NEXT..OFF_NEXT + 4].copy_from_slice(&next.to_le_bytes());
        e[OFF_THREADS..OFF_THREADS + 4].copy_from_slice(&7u32.to_le_bytes());
        e[OFF_WSET_PRIVATE..OFF_WSET_PRIVATE + 8].copy_from_slice(&(-5i64).to_le_bytes());
        let ct: i64 = (EPOCH_DELTA_S as i64 + 1_000) * 10_000_000;
        e[OFF_CT..OFF_CT + 8].copy_from_slice(&ct.to_le_bytes());
        e[OFF_PID..OFF_PID + 8].copy_from_slice(&pid.to_le_bytes());
        e[OFF_PPID..OFF_PPID + 8].copy_from_slice(&(pid + 1).to_le_bytes());
        e[OFF_SID..OFF_SID + 4].copy_from_slice(&3u32.to_le_bytes());
        e[OFF_WSET..OFF_WSET + 8].copy_from_slice(&4096u64.to_le_bytes());
        if let Some((at, s)) = name_at {
            let units: Vec<u16> = s.encode_utf16().collect();
            e[OFF_NAME_LEN..OFF_NAME_LEN + 2].copy_from_slice(&((units.len() * 2) as u16).to_le_bytes());
            e[OFF_NAME_PTR..OFF_NAME_PTR + 8].copy_from_slice(&((base + at) as u64).to_le_bytes());
            for (i, u) in units.iter().enumerate() {
                buf[at + 2 * i..at + 2 * i + 2].copy_from_slice(&u.to_le_bytes());
            }
        }
    }

    #[test]
    fn parse_walks_entries_and_reads_names_inside_the_buffer() {
        let base = 0x1000_0000usize;
        let mut buf = vec![0u8; 1024];
        entry(&mut buf, 0, 256, 0, None, base);
        entry(&mut buf, 256, 256, 42, Some((900, "chrome.exe")), base);
        entry(&mut buf, 512, 0, 43, None, base);
        // a name pointer outside the buffer is ignored, never followed
        buf[512 + OFF_NAME_LEN] = 8;
        buf[512 + OFF_NAME_PTR..512 + OFF_NAME_PTR + 8].copy_from_slice(&((base + 4096) as u64).to_le_bytes());
        let t = parse(&buf, base);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].name, "System Idle Process");
        assert_eq!((t[1].pid, t[1].ppid, t[1].session_id, t[1].wset, t[1].threads), (42, 43, 3, 4096, 7));
        assert_eq!(t[1].name, "chrome.exe");
        assert_eq!(t[1].wset_private, 0, "a negative private size is clamped at 0, as in Python");
        assert!((t[1].create_time.unwrap() - 1000.0).abs() < 1e-6);
        assert_eq!(t[2].name, "");
        // a truncated buffer stops the walk instead of reading past it
        assert_eq!(parse(&buf[..300], base).len(), 1);
    }

    /// Port of tests/test_mem_watch.py's "kernel table" checks against this process (read-only).
    #[cfg(windows)]
    #[test]
    fn real_table_matches_own_process() {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        };
        use windows::Win32::System::ProcessStatus::{
            K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        let t0 = std::time::Instant::now();
        let table = WinProcessTable.snapshot().expect("NtQuerySystemInformation");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let me = std::process::id();

        // every process: compare with EnumProcesses (within 5, processes come and go)
        let mut pids = vec![0u32; 8192];
        let mut needed = 0u32;
        // SAFETY: pids is writable for its whole byte length.
        unsafe { K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) }.ok().unwrap();
        let n = needed as usize / 4;
        assert!(table.len() + 5 >= n, "{} vs {}", table.len(), n);

        let row = table.iter().find(|p| p.pid == me).expect("own row");
        // ppid from an independent source (the Toolhelp snapshot)
        let mut ppid = None;
        // SAFETY: snapshot handle closed below; entry sized as required.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
            let mut pe = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut pe).is_ok();
            while ok {
                if pe.th32ProcessID == me {
                    ppid = Some(pe.th32ParentProcessID);
                }
                ok = Process32NextW(snap, &mut pe).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        assert_eq!(Some(row.ppid), ppid);
        let mut sid = 0u32;
        // SAFETY: plain out-parameter.
        unsafe { ProcessIdToSessionId(me, &mut sid) }.unwrap();
        assert_eq!(row.session_id, sid);
        let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(),
                                            FILETIME::default());
        // SAFETY: pseudo-handle of this process; out-parameters.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut x, &mut k, &mut u) }.unwrap();
        let ct = (((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64) as f64 / 1e7 - EPOCH_DELTA_S;
        assert!((row.create_time.unwrap() - ct).abs() < 0.01, "{row:?} vs {ct}");
        let mut pmc = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        // SAFETY: pseudo-handle of this process; pmc sized as cb says.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) }.ok().unwrap();
        const MB64: u64 = 64 << 20;
        assert!(row.wset.abs_diff(pmc.WorkingSetSize as u64) < MB64, "{row:?}");
        assert!(row.wset_private > 0 && row.wset_private <= row.wset, "{row:?}");
        let exe = std::env::current_exe().unwrap();
        assert!(exe.file_name().unwrap().to_string_lossy().eq_ignore_ascii_case(&row.name), "{row:?}");
        assert!(table.iter().any(|p| p.pid == 4 && p.name == "System"), "pid 4 is System");
        assert!(row.threads >= 1);
        println!("kernel table: {} processes in {ms:.1} ms", table.len());
    }
}
