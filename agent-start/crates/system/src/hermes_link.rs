//! The one place that talks to Hermes' gateway (not to hermes.exe, which `hermes.rs` runs): its private control pipe
//! (`identify`, `session-ticket`) and its WebSocket (`session.active_list`, `session.context_breakdown`). What may be
//! sent and how the answers are judged is core::hermes_ctx; this file only moves the bytes.
//!
//! The ticket lives in memory from the control pipe's answer to the handshake's write, and is wiped then. It is never
//! written to a file, a log, a notification or an error: every failure here is a fixed `Why`, never Hermes' text.
//! One ticket per connection: the connection stays open across reads and a new one is made only when it dropped.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use agent_start_core::hermes_ctx::{
    self, GATEWAY_PROTOCOL, IDENTIFY_REQUEST, Read, TICKET_PREFIX, WS_PATH, Why, answer_id, rpc_text,
};
use agent_start_core::ws_codec::{self, Incoming, OP_CLOSE, OP_PONG, OP_TEXT};

/// A link to Hermes' gateway: the real one, or a fake in tests.
pub trait HermesLink: Send {
    /// One read, connecting first when not connected (identify, a ticket, the handshake). Ok: the JSON-RPC answer.
    /// After an Err the connection is closed (the next read connects again).
    fn read(&mut self, r: &Read) -> Result<String, Why>;
    /// While idle and connected: answer Hermes' pings and take its events off the socket (they are not used).
    /// Closes the connection when Hermes closed it.
    fn keepalive(&mut self);
    fn close(&mut self);
    fn connected(&self) -> bool;
}

/// A boxed link is a link (the app picks the real one or a fake at run time).
impl HermesLink for Box<dyn HermesLink> {
    fn read(&mut self, r: &Read) -> Result<String, Why> {
        (**self).read(r)
    }
    fn keepalive(&mut self) {
        (**self).keepalive()
    }
    fn close(&mut self) {
        (**self).close()
    }
    fn connected(&self) -> bool {
        (**self).connected()
    }
}

/// How long the control pipe may take to answer.
const PIPE_S: u64 = 5;
/// How long a read on the socket may take (a breakdown that rebuilds the prompt takes a few seconds).
const RPC_S: u64 = 20;
/// The largest control answer read (Hermes caps its own at 512 KiB).
const PIPE_MAX: usize = 512 * 1024;
/// The whole opening handshake (connect, request, answer) may take this long.
const HANDSHAKE_S: u64 = 10;
/// The most an idle read takes off the socket at once.
const PUMP_MAX: usize = 256 * 1024;

/// Bytes that may hold a ticket (a control answer, a read buffer): wiped when dropped.
struct Wiped(Vec<u8>);

impl std::ops::Deref for Wiped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Wiped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wiped(<{} bytes>)", self.0.len()) // never the bytes: they may hold a ticket
    }
}

impl Drop for Wiped {
    fn drop(&mut self) {
        hermes_ctx::wipe_bytes(&mut self.0);
    }
}

/// The real link. Holds no secret between reads: only the open socket.
#[derive(Default)]
pub struct WinHermesLink {
    conn: Option<Conn>,
    next_id: u64,
}

struct Conn {
    stream: TcpStream,
    reader: ws_codec::Reader,
    /// how long a read waits for its answer (RPC_S; shorter in tests)
    rpc_wait: Duration,
}

impl WinHermesLink {
    pub fn new() -> Self {
        Self::default()
    }

    fn connect(&mut self) -> Result<Conn, Why> {
        let home = hermes_home().ok_or(Why::NotRunning)?;
        let pipe = hermes_ctx::pipe_name(&home);
        let ep = hermes_ctx::parse_identify(&pipe_query(&pipe, IDENTIFY_REQUEST)?, &home)?;
        let mut answer = pipe_query(&pipe, &hermes_ctx::ticket_request(&ep, true))?;
        if hermes_ctx::unknown_params(&answer) {
            answer = pipe_query(&pipe, &hermes_ctx::ticket_request(&ep, false))?; // an older Hermes
        }
        let ticket = hermes_ctx::parse_ticket(&answer, &ep)?;
        drop(answer); // wiped
        dial(&ep, ticket)
    }
}

/// `identify` alone: which gateway serves this PC's Hermes home, if any. Read-only (no ticket, no socket): for
/// `examples/hermes_identify.rs`, which checks the pipe, its owner and the answer against a running Hermes.
pub fn identify_only() -> Result<hermes_ctx::Endpoint, Why> {
    let home = hermes_home().ok_or(Why::NotRunning)?;
    hermes_ctx::parse_identify(&pipe_query(&hermes_ctx::pipe_name(&home), IDENTIFY_REQUEST)?, &home)
}

/// Open the gateway's socket with `ticket` (spent here: it is wiped as soon as the handshake is written).
fn dial(ep: &hermes_ctx::Endpoint, ticket: hermes_ctx::Ticket) -> Result<Conn, Why> {
    // the endpoint is a loopback IP literal (parse_identify), so this is never a name lookup
    let addr: SocketAddr = ep.authority().parse().map_err(|_| Why::Odd)?;
    let deadline = Instant::now() + Duration::from_secs(HANDSHAKE_S);
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|_| Why::NotRunning)?;
    let _ = stream.set_nodelay(true);
    // a write never waits long: Hermes parks its reader when its queue is full
    stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(|_| Why::Odd)?;
    let key = ws_codec::key_for(random_bytes());
    let offer = format!("{TICKET_PREFIX}{}", ticket.expose());
    let request = ws_codec::handshake_request(&ep.authority(), WS_PATH, &key, &[GATEWAY_PROTOCOL, &offer]);
    hermes_ctx::wipe(offer);
    drop(ticket); // wiped on drop
    let request = request.ok_or(Why::Odd)?;
    let sent = stream.write_all(request.as_bytes());
    hermes_ctx::wipe(request);
    sent.map_err(|_| Why::Refused)?;
    // the answer: 101 with Hermes' protocol echoed, else Hermes refused the ticket; all of it within HANDSHAKE_S
    stream.set_read_timeout(Some(Duration::from_millis(500))).map_err(|_| Why::Odd)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        match ws_codec::check_handshake(&buf, &key, GATEWAY_PROTOCOL) {
            Ok(end) => break end,
            Err(ws_codec::HandshakeError::Incomplete) => {}
            Err(_) => return Err(Why::Refused),
        }
        if Instant::now() >= deadline {
            return Err(Why::NotReady);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Why::Refused),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return Err(Why::Refused),
        }
    };
    let mut reader = ws_codec::Reader::default();
    reader.push(&buf[end..]);
    Ok(Conn { stream, reader, rpc_wait: Duration::from_secs(RPC_S) })
}

impl HermesLink for WinHermesLink {
    fn read(&mut self, r: &Read) -> Result<String, Why> {
        if self.conn.is_none() {
            self.conn = Some(self.connect()?);
        }
        self.next_id += 1;
        let id = self.next_id;
        let conn = self.conn.as_mut().expect("connected above");
        let answer = conn.rpc(id, &rpc_text(id, r));
        // a slow answer (NotReady) keeps the socket: it arrives later and is skipped by its id; anything else
        // leaves the connection in doubt, so it is closed
        if answer.as_ref().is_err_and(|w| *w != Why::NotReady) {
            self.close();
        }
        answer
    }

    fn keepalive(&mut self) {
        let Some(conn) = self.conn.as_mut() else { return };
        if conn.pump().is_err() {
            self.close();
        }
    }

    fn close(&mut self) {
        if let Some(mut conn) = self.conn.take() {
            let _ = conn.send(OP_CLOSE, &1000u16.to_be_bytes()); // a polite close; the socket is dropped anyway
        }
    }

    fn connected(&self) -> bool {
        self.conn.is_some()
    }
}

impl Drop for WinHermesLink {
    fn drop(&mut self) {
        self.close();
    }
}

impl Conn {
    fn send(&mut self, op: u8, payload: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(&ws_codec::client_frame(op, payload, random_bytes()))
    }

    /// Act on what was read: a ping is answered, a close ends the connection; Some(text) for each text message.
    fn handle(&mut self, m: Incoming) -> Result<Option<String>, Why> {
        match m {
            Incoming::Text(t) => return Ok(Some(t)),
            Incoming::Ping(p) => self.send(OP_PONG, &p).map_err(|_| Why::Refused)?,
            Incoming::Close(_) => return Err(Why::Refused),
            Incoming::Pong | Incoming::Binary => {}
        }
        Ok(None)
    }

    /// Send one request and wait for the answer with its id (events that come first are skipped).
    fn rpc(&mut self, id: u64, text: &str) -> Result<String, Why> {
        self.send(OP_TEXT, text.as_bytes()).map_err(|_| Why::Refused)?;
        self.stream.set_read_timeout(Some(Duration::from_millis(500))).map_err(|_| Why::Odd)?;
        let deadline = Instant::now() + self.rpc_wait;
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            while let Some(m) = self.reader.next_message().map_err(|_| Why::Odd)? {
                if let Some(t) = self.handle(m)?
                    && answer_id(&t) == Some(id)
                {
                    self.reader.shrink();
                    return Ok(t);
                }
            }
            if Instant::now() >= deadline {
                return Err(Why::NotReady);
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(Why::Refused),
                Ok(n) => self.reader.push(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return Err(Why::Refused),
            }
        }
    }

    /// Read what is waiting without blocking, at most PUMP_MAX bytes a call (the rest waits for the next one):
    /// answer pings, drop events. Err when Hermes closed the connection.
    fn pump(&mut self) -> Result<(), Why> {
        self.stream.set_nonblocking(true).map_err(|_| Why::Odd)?;
        let got = self.pump_some();
        let _ = self.stream.set_nonblocking(false);
        self.reader.shrink();
        got
    }

    fn pump_some(&mut self) -> Result<(), Why> {
        let mut chunk = vec![0u8; 16 * 1024];
        let mut taken = 0usize;
        while taken < PUMP_MAX {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(Why::Refused),
                Ok(n) => {
                    taken += n;
                    self.reader.push(&chunk[..n]);
                    while let Some(m) = self.reader.next_message().map_err(|_| Why::Odd)? {
                        self.handle(m)?;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(_) => return Err(Why::Refused),
            }
        }
        Ok(())
    }
}

/// Bytes for a WebSocket key and the frame masks (RFC 6455 wants them unpredictable, not secret): std's per-process
/// random hash keys over the time and a counter.
fn random_bytes<const N: usize>() -> [u8; N] {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
    }
    out
}

/// Hermes' home as Hermes finds it: `HERMES_HOME`, else `%LOCALAPPDATA%\hermes` (with `HERMES_DATA_DIR_SUFFIX`),
/// resolved. None when the folder does not exist (no Hermes here).
fn hermes_home() -> Option<String> {
    let set = std::env::var("HERMES_HOME").ok().filter(|h| !h.trim().is_empty());
    let home = match set {
        Some(h) => std::path::PathBuf::from(h.trim()),
        None => {
            let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
            let suffix = std::env::var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default();
            std::path::PathBuf::from(base).join(format!("hermes{suffix}"))
        }
    };
    let full = std::fs::canonicalize(home).ok()?;
    let s = full.to_str()?;
    // canonicalize answers in the \\?\ form; Hermes hashes the plain one
    Some(match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(s).to_string(),
    })
}

/// One request line on the control pipe and its one answer line. Refused unless the pipe's server runs as this user.
fn pipe_query(pipe: &str, line: &str) -> Result<Wiped, Why> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    // SECURITY_IDENTIFICATION: the server may read who we are (Hermes' peer check), never act as us
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_secs(PIPE_S);
    let mut file = loop {
        let mut open = std::fs::OpenOptions::new();
        match open.read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe) {
            Ok(f) => break f,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(Why::NotRunning),
            Err(_) => return Err(Why::Refused),
        }
    };
    let handle = windows::Win32::Foundation::HANDLE(file.as_raw_handle());
    if !sec::server_may_answer(handle) {
        return Err(Why::Refused);
    }
    file.write_all(line.as_bytes()).map_err(|_| Why::Refused)?;
    // sized for the largest answer up front: growing would leave unwiped copies of a ticket behind
    let mut out = Wiped(Vec::with_capacity(PIPE_MAX + 64 * 1024));
    let mut chunk = Wiped(vec![0u8; 64 * 1024]);
    loop {
        let mut avail = 0u32;
        // SAFETY: handle is the open pipe `file` owns for this whole loop; only the byte count is written
        let peek =
            unsafe { windows::Win32::System::Pipes::PeekNamedPipe(handle, None, 0, None, Some(&mut avail), None) };
        if peek.is_err() {
            return Err(Why::Refused); // closed before a whole line
        }
        if avail == 0 {
            if Instant::now() >= deadline {
                return Err(Why::NotReady);
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let want = (avail as usize).min(chunk.0.len());
        let n = file.read(&mut chunk.0[..want]).map_err(|_| Why::Refused)?;
        out.0.extend_from_slice(&chunk.0[..n]);
        if out.contains(&b'\n') {
            return Ok(out);
        }
        if out.len() > PIPE_MAX {
            return Err(Why::Odd);
        }
    }
}

mod sec {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
        TokenElevation, TokenSessionId, TokenUser,
    };
    use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// What a process's token says: its user (a TOKEN_USER in u64-aligned storage), whether it is elevated, its
    /// logon session.
    struct Token {
        user: Vec<u64>,
        elevated: bool,
        session: u32,
    }

    /// One fixed-size token field into `out`.
    ///
    /// SAFETY: `tok` is an open token handle with TOKEN_QUERY; T is the plain struct or integer `class` fills.
    unsafe fn field<T>(tok: HANDLE, class: TOKEN_INFORMATION_CLASS, out: &mut T) -> bool {
        let mut len = 0u32;
        let size = size_of::<T>() as u32;
        // SAFETY: out is a T of `size` bytes, as the caller's class writes
        unsafe { GetTokenInformation(tok, class, Some((out as *mut T).cast()), size, &mut len) }.is_ok()
    }

    /// None when the token cannot be read (another user's process, or an elevated one seen from this one).
    fn token(process: HANDLE) -> Option<Token> {
        // SAFETY: the token handle is closed before returning; the user buffer is sized by the first call and
        // outlives the second, which writes at most its length
        unsafe {
            let mut tok = HANDLE::default();
            OpenProcessToken(process, TOKEN_QUERY, &mut tok).ok()?;
            let mut need = 0u32;
            let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut need);
            let mut user = vec![0u64; (need.max(64) as usize).div_ceil(8)];
            let size = (user.len() * 8) as u32;
            let ok = GetTokenInformation(tok, TokenUser, Some(user.as_mut_ptr().cast()), size, &mut need).is_ok();
            let mut elevation = TOKEN_ELEVATION::default();
            let mut session = 0u32;
            let ok = ok && field(tok, TokenElevation, &mut elevation) && field(tok, TokenSessionId, &mut session);
            let _ = CloseHandle(tok);
            ok.then_some(Token { user, elevated: elevation.TokenIsElevated != 0, session })
        }
    }

    /// The pipe's server may be asked (Hermes' own client checks the same, `judge_pipe_server`): it runs as this
    /// user, in this logon session, and is not elevated unless this app is. A pipe another account made under
    /// Hermes' name is never asked for a ticket or believed.
    pub fn server_may_answer(pipe: HANDLE) -> bool {
        let (mut pid, mut session) = (0u32, 0u32);
        // SAFETY: pipe is an open pipe handle the caller keeps for the call; pid and session are plain out values
        let known = unsafe {
            GetNamedPipeServerProcessId(pipe, &mut pid).is_ok()
                && GetNamedPipeServerSessionId(pipe, &mut session).is_ok()
        };
        if !known || pid == 0 {
            return false;
        }
        // SAFETY: the process handle is closed below and used only for the token read
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
        let theirs = token(process);
        // SAFETY: closing the handle opened above, once
        let _ = unsafe { CloseHandle(process) };
        // SAFETY: the pseudo-handle of this process needs no closing
        let mine = token(unsafe { GetCurrentProcess() });
        let (Some(theirs), Some(mine)) = (theirs, mine) else { return false };
        if session != mine.session || theirs.session != mine.session || (theirs.elevated && !mine.elevated) {
            return false;
        }
        // SAFETY: both buffers hold a TOKEN_USER written by GetTokenInformation (aligned u64 storage), and the SIDs
        // they point to live inside the same buffers, which outlive the comparison
        unsafe {
            let a = &*(theirs.user.as_ptr() as *const TOKEN_USER);
            let b = &*(mine.user.as_ptr() as *const TOKEN_USER);
            EqualSid(a.User.Sid, b.User.Sid).is_ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::hermes_ctx::{Endpoint, Ticket};
    use std::net::TcpListener;

    #[test]
    fn random_bytes_differ() {
        let a: [u8; 16] = random_bytes();
        let b: [u8; 16] = random_bytes();
        assert_ne!(a, b);
    }

    #[test]
    fn a_missing_pipe_is_not_running() {
        // a pipe name no process serves: nothing is contacted
        let r = pipe_query(r"\\.\pipe\agent-start-test-no-such-pipe-7f3a", IDENTIFY_REQUEST);
        assert_eq!(r.unwrap_err(), Why::NotRunning);
    }

    #[test]
    fn a_link_with_nothing_to_reach_is_closed() {
        let mut l = WinHermesLink::new();
        assert!(!l.connected());
        l.keepalive(); // no connection: nothing happens
        l.close();
        assert!(!l.connected());
    }

    /// A fake control pipe served by this test (this user): it reads one line and answers `answer`.
    fn fake_pipe(name: &str, answer: &'static [u8]) -> std::thread::JoinHandle<Vec<u8>> {
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
        let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: w is NUL-terminated and outlives the call; the handle is owned by the File below
        let h = unsafe {
            CreateNamedPipeW(windows::core::PCWSTR(w.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 4096,
                             4096, 0, None)
        };
        assert!(!h.is_invalid());
        let raw = h.0 as usize;
        std::thread::spawn(move || {
            let h = windows::Win32::Foundation::HANDLE(raw as *mut _);
            // SAFETY: h is the pipe created above; ConnectNamedPipe waits for the one client
            let _ = unsafe { ConnectNamedPipe(h, None) };
            // SAFETY: the File takes the handle over and closes it once
            let mut f = unsafe { std::fs::File::from_raw_handle(h.0) };
            let mut got = Vec::new();
            let mut b = [0u8; 1];
            while !got.ends_with(b"\n") && f.read(&mut b).unwrap_or(0) == 1 {
                got.push(b[0]);
            }
            std::thread::sleep(Duration::from_millis(30)); // the answer comes a moment later: the client waits
            f.write_all(answer).unwrap();
            got
        })
    }

    #[test]
    fn the_control_pipe_takes_one_line_and_answers_one() {
        let name = r"\\.\pipe\agent-start-test-hermes-ctl-1";
        let server = fake_pipe(name, b"{\"ok\": true}\n{\"second\": 1}\n");
        let got = pipe_query(name, IDENTIFY_REQUEST).unwrap();
        assert!(got.starts_with(b"{\"ok\": true}\n"));
        assert_eq!(server.join().unwrap(), IDENTIFY_REQUEST.as_bytes(), "exactly the request line was sent");
    }

    fn endpoint(port: u16) -> Endpoint {
        Endpoint { profile_id: "default".into(), instance_id: "i".into(), host: "127.0.0.1".into(), port }
    }

    fn ticket(t: &str) -> Ticket {
        let ep = endpoint(1);
        let a = format!(
            "{{\"ok\":true,\"protocol\":1,\"id\":1,\"result\":{{\"ticket\":\"{t}\",\"instance_id\":\"i\",\
             \"profile_id\":\"default\",\"runtime_protocol\":1}}}}\n"
        );
        hermes_ctx::parse_ticket(a.as_bytes(), &ep).unwrap()
    }

    /// The fake gateway's side: read the handshake, answer with `status` (and the right accept and protocol).
    fn serve_handshake(s: &mut TcpStream, status: &str, protocol: &str) -> String {
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            assert_eq!(s.read(&mut b).unwrap(), 1);
            req.push(b[0]);
        }
        let req = String::from_utf8(req).unwrap();
        let key = req.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().to_string();
        let a = format!(
            "HTTP/1.1 {status}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\
             Sec-WebSocket-Protocol: {protocol}\r\n\r\n",
            ws_codec::accept_for(&key)
        );
        s.write_all(a.as_bytes()).unwrap();
        req
    }

    /// One client frame as the fake gateway reads it: (opcode, unmasked payload).
    fn read_client_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).unwrap();
        assert!(h[1] & 0x80 != 0, "client frames are masked");
        let len = match h[1] & 0x7f {
            126 => {
                let mut l = [0u8; 2];
                s.read_exact(&mut l).unwrap();
                u16::from_be_bytes(l) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).unwrap();
        let mut p = vec![0u8; len];
        s.read_exact(&mut p).unwrap();
        p.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
        (h[0] & 0x0f, p)
    }

    fn server_text(s: &mut TcpStream, text: &str) {
        let mut f = vec![0x81u8, text.len() as u8];
        f.extend_from_slice(text.as_bytes());
        s.write_all(&f).unwrap();
    }

    #[test]
    fn dial_offers_the_ticket_once_and_reads_answers_past_events_and_pings() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let req = serve_handshake(&mut s, "101 Switching Protocols", GATEWAY_PROTOCOL);
            server_text(&mut s, "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{\"type\":\"gateway.ready\"}}");
            let (op, rpc) = read_client_frame(&mut s);
            assert_eq!(op, OP_TEXT);
            let rpc: serde_json::Value = serde_json::from_slice(&rpc).unwrap();
            assert_eq!(rpc["method"], "session.active_list");
            s.write_all(&[0x89, 2, b'h', b'i']).unwrap(); // a ping before the answer
            let answer = format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"sessions\":[]}}}}", rpc["id"]);
            server_text(&mut s, &answer);
            let (op, pong) = read_client_frame(&mut s);
            assert_eq!((op, pong.as_slice()), (OP_PONG, &b"hi"[..]));
            // then Hermes closes (a restart): the idle read notices
            s.write_all(&[0x88, 2, 0x03, 0xF5]).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            req
        });
        let mut link = WinHermesLink { conn: Some(dial(&endpoint(port), ticket("tick-ET_1")).unwrap()), next_id: 0 };
        let answer = link.read(&Read::ActiveList).unwrap();
        assert!(answer.contains("\"sessions\":[]"));
        assert!(link.connected(), "one connection serves many reads");
        // the server sends its close after it read our pong: under a loaded test run that can take longer than a
        // fixed sleep, so keep checking (as the app's idle tick does) until it arrives or 5 s pass
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while link.connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            link.keepalive();
        }
        assert!(!link.connected(), "a close from Hermes ends the connection");
        let req = server.join().unwrap();
        assert!(req.contains("Sec-WebSocket-Protocol: hermes-gateway-v1, hermes-gateway-ticket.tick-ET_1\r\n"));
        assert!(!req.to_ascii_lowercase().contains("origin:"), "a native client sends no Origin");
        assert!(req.starts_with(&format!("GET /api/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n")));
    }

    #[test]
    fn a_slow_answer_keeps_the_connection_and_is_skipped_later() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            serve_handshake(&mut s, "101 Switching Protocols", GATEWAY_PROTOCOL);
            let (_, first) = read_client_frame(&mut s);
            let (_, second) = read_client_frame(&mut s); // the first answer comes only after the second ask
            for rpc in [first, second] {
                let id = serde_json::from_slice::<serde_json::Value>(&rpc).unwrap()["id"].clone();
                server_text(&mut s, &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"n\":{id}}}}}"));
            }
            std::thread::sleep(Duration::from_millis(200));
        });
        let mut conn = dial(&endpoint(port), ticket("t")).unwrap();
        conn.rpc_wait = Duration::from_millis(300);
        let mut link = WinHermesLink { conn: Some(conn), next_id: 0 };
        assert_eq!(link.read(&Read::ActiveList), Err(Why::NotReady));
        assert!(link.connected(), "a slow answer does not drop the connection (no new ticket)");
        link.conn.as_mut().unwrap().rpc_wait = Duration::from_secs(5);
        let second = link.read(&Read::ActiveList).unwrap();
        assert!(second.contains("\"n\":2"), "the late first answer is skipped by its id: {second}");
        server.join().unwrap();
    }

    #[test]
    fn a_refused_handshake_or_wrong_protocol_is_refused() {
        for (status, proto) in [("403 Forbidden", GATEWAY_PROTOCOL), ("101 Switching Protocols", "other")] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                serve_handshake(&mut s, status, proto);
            });
            assert_eq!(dial(&endpoint(port), ticket("t")).err(), Some(Why::Refused), "{status} {proto}");
            server.join().unwrap();
        }
    }

    #[test]
    fn nothing_listening_is_not_running() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // freed again
        assert_eq!(dial(&endpoint(port), ticket("t")).err(), Some(Why::NotRunning));
    }
}
