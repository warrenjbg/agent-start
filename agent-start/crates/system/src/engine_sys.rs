//! The real [`EngineSys`]: what the supervisor (core::server_manager) does on the PC.
//!
//! - HTTP goes to 127.0.0.1:<port> only: the host is a constant here, the caller gives a port.
//! - A process is ended only as a ProcessIdentity: OpenProcess, GetProcessTimes on THAT handle, compare the create
//!   time, TerminateProcess on the SAME handle. While the handle is open the pid cannot be reused, so the process
//!   that is ended is the one that was checked. No taskkill, no tree kill, no kill by name.
//! - A start is a CreateProcess of an existing .exe (std::process::Command with an argument list), no window, no
//!   shell, stdout and stderr into the run's log file.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agent_start_core::engines::{HttpReply, ProcFacts};
use agent_start_core::server_manager::{EngineSys, LOG_KEEP, ProcessIdentity};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use crate::{Memory, ProcessTable, WinMemory, WinProcessTable};

const LOOPBACK: [u8; 4] = [127, 0, 0, 1];
const EPOCH_DELTA_S: f64 = 11_644_473_600.0;
/// The same FILETIME read twice gives the same seconds; this only absorbs float rounding.
const CT_TOLERANCE: f64 = 0.001;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// The data folder (Python config_store.DATA_DIR of the installed build): AGENT_START_HOME, else
/// %APPDATA%\AgentStart.
pub fn data_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("AGENT_START_HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(h);
    }
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    let d = appdata.join("AgentStart");
    // AGENTS.md rule 3: a test never reaches the real data folder
    #[cfg(test)]
    panic!("a test resolved the real data folder {d:?}: set AGENT_START_HOME");
    #[allow(unreachable_code)]
    d
}

pub(crate) struct Handle(pub(crate) HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened, closed once
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Handle, windows::core::Error> {
    // SAFETY: plain OpenProcess; the handle is owned by the returned guard
    unsafe { OpenProcess(access, false, pid) }.map(Handle)
}

/// Create time (Unix seconds) of the process behind this handle.
pub(crate) fn create_time(h: &Handle) -> Option<f64> {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: four out pointers to locals, a valid process handle
    unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    let t = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
    (t > 0).then(|| t as f64 / 1e7 - EPOCH_DELTA_S)
}

pub(crate) fn exited(h: &Handle, wait_ms: u32) -> bool {
    // SAFETY: a valid handle with SYNCHRONIZE access
    unsafe { WaitForSingleObject(h.0, wait_ms) == WAIT_OBJECT_0 }
}

pub(crate) fn matches(h: &Handle, id: &ProcessIdentity) -> bool {
    create_time(h).is_some_and(|ct| (ct - id.create_time).abs() <= CT_TOLERANCE)
}

/// The CPU seconds (kernel + user) these processes used so far, summed; None unless every one was read (a partial
/// sum would read as a change of share). Read-only:
/// each process is opened for PROCESS_QUERY_LIMITED_INFORMATION and only asked for its times (the live GPU-fit
/// check's CPU share).
pub fn cpu_seconds(pids: &[u32]) -> Option<f64> {
    let mut total = 0.0;
    let mut seen = false;
    for &pid in pids {
        let Ok(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return None };
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: four out pointers to locals, a valid process handle
        if unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.is_ok() {
            let t = |f: windows::Win32::Foundation::FILETIME| {
                ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 1e7
            };
            total += t(k) + t(u);
            seen = true;
        } else {
            return None;
        }
    }
    seen.then_some(total)
}

/// Parse a `GetExtendedTcpTable(..., TCP_TABLE_OWNER_PID_LISTENER)` buffer into `(pid, port)` pairs.
/// Returns `None` if `buf` is too small for the header or `dwNumEntries` rows.
fn parse_listeners(family: u32, buf: &[u32]) -> Option<Vec<(u32, u16)>> {
    const {
        assert!(std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, dwNumEntries) == 0);
        assert!(std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, dwNumEntries) == 0);
        assert!(align_of::<MIB_TCPROW_OWNER_PID>() <= align_of::<u32>());
        assert!(align_of::<MIB_TCP6ROW_OWNER_PID>() <= align_of::<u32>());
        assert!(std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table) % align_of::<MIB_TCPROW_OWNER_PID>() == 0);
        assert!(std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table) % align_of::<MIB_TCP6ROW_OWNER_PID>() == 0);
    }
    let count = *buf.first()? as usize;
    let byte_len = std::mem::size_of_val(buf);
    if family == AF_INET.0 as u32 {
        let header = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let needed = header.checked_add(count.checked_mul(size_of::<MIB_TCPROW_OWNER_PID>())?)?;
        if needed > byte_len {
            return None;
        }
        // SAFETY: `buf` is 4-byte aligned (>= align_of::<MIB_TCPROW_OWNER_PID>()), `header` is a multiple of that
        // alignment, and `needed <= byte_len` guarantees all `count` rows lie within `buf`.
        let rows = unsafe {
            let ptr = buf.as_ptr().cast::<u8>().add(header).cast::<MIB_TCPROW_OWNER_PID>();
            std::slice::from_raw_parts(ptr, count)
        };
        Some(rows.iter().map(|r| (r.dwOwningPid, u16::from_be(r.dwLocalPort as u16))).collect())
    } else if family == AF_INET6.0 as u32 {
        let header = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let needed = header.checked_add(count.checked_mul(size_of::<MIB_TCP6ROW_OWNER_PID>())?)?;
        if needed > byte_len {
            return None;
        }
        // SAFETY: `buf` is 4-byte aligned (>= align_of::<MIB_TCP6ROW_OWNER_PID>()), `header` is a multiple of that
        // alignment, and `needed <= byte_len` guarantees all `count` rows lie within `buf`.
        let rows = unsafe {
            let ptr = buf.as_ptr().cast::<u8>().add(header).cast::<MIB_TCP6ROW_OWNER_PID>();
            std::slice::from_raw_parts(ptr, count)
        };
        Some(rows.iter().map(|r| (r.dwOwningPid, u16::from_be(r.dwLocalPort as u16))).collect())
    } else {
        None
    }
}

/// Local ports in the listener tables (IPv4 and IPv6), as (pid, port).
fn listeners() -> Option<Vec<(u32, u16)>> {
    let mut out = Vec::new();
    for family in [AF_INET.0 as u32, AF_INET6.0 as u32] {
        let mut size = 0u32;
        // SAFETY: size query with no buffer
        unsafe { GetExtendedTcpTable(None, &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
        let bytes = (size as usize).saturating_add(4096);
        // u32 words: MIB_TCP{,6}TABLE_OWNER_PID require 4-byte alignment
        let mut buf = vec![0u32; bytes.div_ceil(size_of::<u32>())];
        let mut size = u32::try_from(std::mem::size_of_val(buf.as_slice())).ok()?;
        // SAFETY: buf is 4-byte aligned and writable for `size` bytes
        let rc = unsafe {
            let table = Some(buf.as_mut_ptr().cast());
            GetExtendedTcpTable(table, &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0)
        };
        if rc != 0 {
            return None;
        }
        out.extend(parse_listeners(family, &buf)?);
    }
    Some(out)
}

/// One HTTP/1.1 request to 127.0.0.1:<port>: Connection: close, a JSON body for POST, the response read to the
/// end (Content-Length or chunked). Never panics: any failure is "no answer".
pub fn loopback_http(port: u16, method: &str, path: &str, timeout: f64, headers: &[(String, String)]) -> HttpReply {
    request(port, method, path, timeout, headers).unwrap_or_default()
}

fn request(port: u16, method: &str, path: &str, timeout: f64, headers: &[(String, String)]) -> Option<HttpReply> {
    if !path.starts_with('/') || path.contains(['\r', '\n', ' ']) || !matches!(method, "GET" | "POST") {
        return None;
    }
    let t = Duration::from_secs_f64(timeout.clamp(0.05, 120.0));
    let deadline = Instant::now() + t;
    let addr = SocketAddr::from((LOOPBACK, port));
    let mut s = TcpStream::connect_timeout(&addr, t).ok()?;
    s.set_write_timeout(Some(t)).ok()?;
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    req.push_str("Accept: application/json\r\n");
    for (k, v) in headers {
        if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
            return None; // a header never splits into two
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if method == "POST" {
        req.push_str("Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{}");
    } else {
        req.push_str("\r\n");
    }
    s.write_all(req.as_bytes()).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        s.set_read_timeout(Some(left)).ok()?;
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > 16 * 1024 * 1024 {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Option<HttpReply> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?;
    let code: u16 = status.split(' ').nth(1)?.parse().ok()?;
    let mut headers = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let mut body = raw[head_end + 4..].to_vec();
    if headers.get("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
        body = dechunk(&body)?;
    } else if let Some(n) = headers.get("content-length").and_then(|n| n.parse::<usize>().ok()) {
        body.truncate(n);
    }
    let json = if body.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&String::from_utf8_lossy(&body)).unwrap_or(serde_json::Value::Null)
    };
    Some(HttpReply { code: Some(code), json, headers })
}

fn dechunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n")?;
        let size_txt = std::str::from_utf8(&b[..eol]).ok()?;
        let size = usize::from_str_radix(size_txt.split(';').next()?.trim(), 16).ok()?;
        b = &b[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(b.get(..size)?);
        b = b.get(size + 2..)?;
    }
}

/// The PC. Children this app started are kept here (their exit code; the handle keeps the pid from being reused).
pub struct WinEngineSys {
    log_dir: PathBuf,
    children: Mutex<HashMap<u32, (f64, Child)>>,
}

impl WinEngineSys {
    pub fn new(log_dir: PathBuf) -> Self {
        Self { log_dir, children: Mutex::new(HashMap::new()) }
    }
}

impl EngineSys for WinEngineSys {
    /// A connect, as Python does (a listening socket can be missing from the listener table); 0.2 s at most.
    fn port_open(&self, port: u16) -> bool {
        port != 0 && TcpStream::connect_timeout(&SocketAddr::from((LOOPBACK, port)), Duration::from_millis(200)).is_ok()
    }

    fn listener_pids(&self, port: u16) -> Option<Vec<u32>> {
        let rows = listeners()?.into_iter();
        let mut pids: Vec<u32> = rows.filter(|&(pid, p)| p == port && pid != 0).map(|(pid, _)| pid).collect();
        pids.sort_unstable();
        pids.dedup();
        Some(pids)
    }

    fn table(&self) -> Option<Vec<ProcFacts>> {
        Some(
            WinProcessTable
                .snapshot()?
                .into_iter()
                .map(|p| ProcFacts {
                    pid: p.pid,
                    ppid: Some(p.ppid),
                    create_time: p.create_time,
                    name: Some(p.name),
                    exe: None,
                    cmdline: None,
                    cwd: None,
                    rss: p.wset,
                })
                .collect(),
        )
    }

    fn details(&self, row: &ProcFacts) -> Option<ProcFacts> {
        let ct = row.create_time?;
        if row.pid == 0 || row.pid == 4 {
            return None;
        }
        // hold a handle while reading: the pid cannot be reused meanwhile, so exe and command line belong to the
        // process whose create time was checked
        let h = open(row.pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
        if !matches(&h, &ProcessIdentity { pid: row.pid, create_time: ct }) {
            return None;
        }
        let (exe, cmdline) = crate::scan::exe_and_cmdline(row.pid);
        drop(h);
        Some(ProcFacts { exe, cmdline, cwd: None, ..row.clone() })
    }

    fn alive(&self, id: &ProcessIdentity) -> bool {
        match open(id.pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
            Ok(h) => matches(&h, id) && !exited(&h, 0),
            Err(_) => false,
        }
    }

    fn kill(&self, ids: &[ProcessIdentity]) -> (Vec<u32>, Vec<String>) {
        let mut errors = Vec::new();
        let mut held: Vec<(ProcessIdentity, Handle)> = Vec::new();
        for id in ids {
            let h = match open(id.pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
                Ok(h) => h,
                Err(e) => {
                    // gone already is fine; anything else is reported
                    if open(id.pid, PROCESS_QUERY_LIMITED_INFORMATION).is_ok() {
                        errors.push(format!("pid {}: access denied ({e})", id.pid));
                    }
                    continue;
                }
            };
            if !matches(&h, id) || exited(&h, 0) {
                continue; // another process now has this pid, or it ended: not ours to touch
            }
            // SAFETY: the handle was opened with PROCESS_TERMINATE and verified above
            if let Err(e) = unsafe { TerminateProcess(h.0, 1) } {
                errors.push(format!("pid {}: {e}", id.pid));
            }
            held.push((*id, h));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut survivors = Vec::new();
        for (id, h) in held {
            let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
            if exited(&h, left) {
                survivors.push((id, h, true));
            } else {
                // SAFETY: the same verified handle
                unsafe {
                    let _ = TerminateProcess(h.0, 1);
                }
                survivors.push((id, h, false));
            }
        }
        let mut killed = Vec::new();
        for (id, h, done) in survivors {
            if done || exited(&h, 5000) {
                killed.push(id.pid);
            } else {
                errors.push(format!("pid {} survived kill", id.pid));
            }
        }
        (killed, errors)
    }

    fn spawn(&self, cmd: &[String], cwd: &str, env: &[(String, String)], log: &str) -> Result<ProcessIdentity, String> {
        let (prog, args) = cmd.split_first().ok_or("empty command")?;
        let out = std::fs::OpenOptions::new().create(true).append(true).open(log).map_err(|e| format!("{log}: {e}"))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let mut c = Command::new(prog);
        c.args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let mut child = c.spawn().map_err(|e| e.to_string())?;
        let h = Handle(HANDLE(child.as_raw_handle()));
        let ct = create_time(&h);
        std::mem::forget(h); // the handle belongs to `child`
        let Some(ct) = ct else {
            let _ = child.kill(); // our own, just started, unidentifiable: never left running untracked
            return Err("the new process has no create time".into());
        };
        let id = ProcessIdentity { pid: child.id(), create_time: ct };
        self.children.lock().unwrap().insert(child.id(), (ct, child));
        Ok(id)
    }

    fn exit_code(&self, id: &ProcessIdentity) -> Option<i64> {
        let mut ch = self.children.lock().unwrap();
        let (ct, child) = ch.get_mut(&id.pid)?;
        if (*ct - id.create_time).abs() > CT_TOLERANCE {
            return None;
        }
        match child.try_wait() {
            Ok(Some(st)) => Some(st.code().map_or(-1, i64::from)),
            _ => None,
        }
    }

    fn http(&self, port: u16, method: &str, path: &str, timeout: f64, headers: &[(String, String)]) -> HttpReply {
        loopback_http(port, method, path, timeout, headers)
    }

    fn avail_mb(&self) -> Option<f64> {
        WinMemory.status().map(|m| m.avail_mb)
    }

    fn env(&self) -> Vec<(String, String)> {
        std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
    }

    fn new_log(&self, prefix: &str) -> Result<String, String> {
        std::fs::create_dir_all(&self.log_dir).map_err(|e| format!("{}: {e}", self.log_dir.display()))?;
        let stamp = local_stamp();
        let mut path = self.log_dir.join(format!("{prefix}-{stamp}.log"));
        let mut n = 1;
        while path.exists() {
            path = self.log_dir.join(format!("{prefix}-{stamp}-{n}.log"));
            n += 1;
        }
        Ok(path.to_string_lossy().into_owned())
    }

    fn prune_logs(&self, prefix: &str, keep_path: &str) {
        // only <prefix>-*.log files this app names this way; the newest LOG_KEEP stay
        let Ok(rd) = std::fs::read_dir(&self.log_dir) else { return };
        let mut files: Vec<(std::time::SystemTime, String, PathBuf)> = rd
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let ours = name.starts_with(&format!("{prefix}-")) && name.ends_with(".log") && e.path().is_file();
                ours.then(|| (e.metadata().and_then(|m| m.modified()).ok(), name, e.path()))
            })
            .filter_map(|(m, n, p)| m.map(|m| (m, n, p)))
            .collect();
        files.sort_by(|a, b| b.cmp(a));
        let keep = PathBuf::from(keep_path);
        let mut survivors: Vec<PathBuf> = vec![keep.clone()];
        survivors.extend(files.into_iter().map(|(_, _, p)| p).filter(|p| *p != keep));
        for p in survivors.into_iter().skip(LOG_KEEP) {
            let _ = std::fs::remove_file(p);
        }
    }

    fn sleep(&self, secs: f64) {
        std::thread::sleep(Duration::from_secs_f64(secs.max(0.0)));
    }
}

/// YYYYMMDD-HHMMSS in local time (the Python log names).
fn local_stamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: plain call returning a struct
    let t = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    //! Fake servers on port 0 and processes this test starts itself; the engine's ports are never contacted.
    use super::*;
    use std::net::TcpListener;

    fn fake_server(reply: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(port != 8080 && port != 9931);
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (port, t)
    }

    #[test]
    fn http_goes_to_loopback_with_the_key_and_reads_json() {
        let ok = "HTTP/1.1 200 OK\r\nServer: llama.cpp\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}";
        let (port, t) = fake_server(ok);
        let r = loopback_http(port, "GET", "/health", 2.0, &[("Authorization".into(), "Bearer k".into())]);
        let seen = t.join().unwrap();
        assert!(seen.starts_with("GET /health HTTP/1.1\r\n") && seen.contains(&format!("Host: 127.0.0.1:{port}")));
        assert!(seen.contains("Authorization: Bearer k"));
        assert_eq!(r.code, Some(200));
        assert_eq!(r.json["status"], "ok");
        assert_eq!(r.header("server"), "llama.cpp");

        let chunked =
            "HTTP/1.1 409 Conflict\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n4\r\n:1}x\r\n0\r\n\r\n";
        let (port, t) = fake_server(chunked);
        let r = loopback_http(port, "POST", "/unload?wait=10", 2.0, &[]);
        let seen = t.join().unwrap();
        assert!(seen.starts_with("POST /unload?wait=10 HTTP/1.1") && seen.ends_with("\r\n\r\n{}"));
        assert_eq!(r.code, Some(409));
        assert!(r.json.is_null(), "a broken body is no JSON");
        // a header that would split, or a path with a line break, is never sent
        assert_eq!(loopback_http(port, "GET", "/x\r\nHost: evil", 0.2, &[]).code, None);
        assert_eq!(loopback_http(port, "GET", "/x", 0.2, &[("A".into(), "b\r\nX: y".into())]).code, None);
        // nothing listening: no answer, quickly
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let free = l.local_addr().unwrap().port();
        drop(l);
        let t0 = Instant::now();
        assert_eq!(loopback_http(free, "GET", "/health", 0.3, &[]).code, None);
        assert!(!WinEngineSys::new(PathBuf::new()).port_open(free) && t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn listeners_and_port_open_see_our_own_socket() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let sys = WinEngineSys::new(PathBuf::new());
        assert_eq!(sys.listener_pids(port), Some(vec![std::process::id()]));
        assert!(sys.port_open(port));
    }

    #[test]
    fn parse_listeners_bounds_checks_and_decodes_rows() {
        let v4 = AF_INET.0 as u32;
        let v6 = AF_INET6.0 as u32;
        // empty buffer or dwNumEntries past the buffer: rejected without reading out of bounds
        assert_eq!(parse_listeners(v4, &[]), None);
        assert_eq!(parse_listeners(v6, &[]), None);
        assert_eq!(parse_listeners(v4, &[0]), Some(vec![]));
        assert_eq!(parse_listeners(v6, &[0]), Some(vec![]));
        assert_eq!(parse_listeners(v4, &[1]), None);
        assert_eq!(parse_listeners(v6, &[1]), None);
        assert_eq!(parse_listeners(v4, &[u32::MAX, 0, 0, 0]), None);
        assert_eq!(parse_listeners(v6, &[u32::MAX, 0, 0, 0]), None);

        // one valid IPv4 row (dwNumEntries = 1 + 1 MIB_TCPROW_OWNER_PID)
        let row4 = MIB_TCPROW_OWNER_PID {
            dwLocalPort: u16::to_be(8080) as u32,
            dwOwningPid: 1234,
            ..Default::default()
        };
        let row4_words = size_of::<MIB_TCPROW_OWNER_PID>() / size_of::<u32>();
        let mut buf4 = vec![0u32; 1 + row4_words];
        buf4[0] = 1;
        // SAFETY: buf4[1..] has size_of::<MIB_TCPROW_OWNER_PID>() bytes and 4-byte alignment
        unsafe {
            std::ptr::write(buf4.as_mut_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), row4);
        }
        assert_eq!(parse_listeners(v4, &buf4), Some(vec![(1234, 8080)]));
        // claiming 2 rows when only 1 fits is rejected
        buf4[0] = 2;
        assert_eq!(parse_listeners(v4, &buf4), None);

        // one valid IPv6 row (dwNumEntries = 1 + 1 MIB_TCP6ROW_OWNER_PID)
        let row6 = MIB_TCP6ROW_OWNER_PID {
            dwLocalPort: u16::to_be(9931) as u32,
            dwOwningPid: 5678,
            ..Default::default()
        };
        let row6_words = size_of::<MIB_TCP6ROW_OWNER_PID>() / size_of::<u32>();
        let mut buf6 = vec![0u32; 1 + row6_words];
        buf6[0] = 1;
        // SAFETY: buf6[1..] has size_of::<MIB_TCP6ROW_OWNER_PID>() bytes and 4-byte alignment
        unsafe {
            std::ptr::write(buf6.as_mut_ptr().add(1).cast::<MIB_TCP6ROW_OWNER_PID>(), row6);
        }
        assert_eq!(parse_listeners(v6, &buf6), Some(vec![(5678, 9931)]));
        buf6[0] = 2;
        assert_eq!(parse_listeners(v6, &buf6), None);
    }

    #[test]
    fn spawn_kill_by_identity_only() {
        // a process this test starts itself (ping waits ~30 s): never the user's engine or apps
        let dir = std::env::temp_dir().join(format!("agentstart-sys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sys = WinEngineSys::new(dir.join("logs"));
        let log = sys.new_log("test").unwrap();
        assert!(log.contains("test-") && log.ends_with(".log"));
        let ping = format!(r"{}\System32\PING.EXE", std::env::var("SystemRoot").unwrap());
        let cmd = vec![ping, "-n".into(), "30".into(), "127.0.0.1".into()];
        let env = sys.env();
        let id = sys.spawn(&cmd, dir.to_str().unwrap(), &env, &log).unwrap();
        assert!(sys.alive(&id) && sys.exit_code(&id).is_none());
        let row = sys.table().unwrap().into_iter().find(|p| p.pid == id.pid).unwrap();
        let full = sys.details(&row).unwrap();
        assert!(full.cmdline.unwrap().iter().any(|a| a == "127.0.0.1"));
        // a wrong create time ends nothing
        let wrong = ProcessIdentity { pid: id.pid, create_time: id.create_time - 5.0 };
        let (k, e) = sys.kill(&[wrong]);
        assert!(k.is_empty() && e.is_empty() && sys.alive(&id), "a reused pid is never ended");
        let old_row = ProcFacts { create_time: Some(wrong.create_time), ..row };
        assert!(!sys.alive(&wrong) && sys.details(&old_row).is_none());
        let (k, e) = sys.kill(&[id]);
        assert_eq!((k, e), (vec![id.pid], vec![]));
        assert!(!sys.alive(&id) && sys.exit_code(&id).is_some());
        // pruning keeps the newest LOG_KEEP and only our own name pattern
        for i in 0..8 {
            std::fs::write(dir.join("logs").join(format!("test-2026010{i}-000000.log")), "x").unwrap();
        }
        std::fs::write(dir.join("logs").join("other.log"), "x").unwrap();
        sys.prune_logs("test", &log);
        let names = std::fs::read_dir(dir.join("logs")).unwrap();
        let left: Vec<String> = names.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left.iter().filter(|n| n.starts_with("test-")).count(), LOG_KEEP);
        assert!(left.contains(&"other.log".to_string()) && left.iter().any(|n| log.ends_with(n.as_str())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
