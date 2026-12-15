//! Reading Hermes' context breakdown: what is said to Hermes and how its answers are judged. Pure; the bytes travel
//! in `system::hermes_link`. Not a port: the Python app does not read Hermes. The protocol is Hermes' own, read
//! from its source (`hermes_cli/gateway_client.py`, `gateway/control_socket.py`, `gateway/runtime_bootstrap.py`):
//!
//! 1. Hermes' private control pipe `\\.\pipe\hermes-gateway-<16 hex>` (the first 16 hex digits of the SHA-256 of
//!    the Hermes home, lower-cased) takes one JSON line and answers one. `identify` (read-only) names the gateway:
//!    its instance, its profiles and its loopback `api_origin`.
//! 2. `session-ticket` on the same pipe mints a one-use ticket (Hermes keeps it 30 s; redeeming deletes it).
//! 3. The WebSocket `<api_origin>/api/ws` with the subprotocols `hermes-gateway-v1` and
//!    `hermes-gateway-ticket.<ticket>` redeems it; the connection then lives until either side closes it.
//! 4. JSON-RPC on that socket: `session.active_list` finds the live session, `session.context_breakdown` reads its
//!    split. Both are reads. Nothing else can be encoded here (`Read`), and only those two control verbs exist here.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The gateway's WebSocket protocol name (Hermes' `CANONICAL_GATEWAY_PROTOCOL`).
pub const GATEWAY_PROTOCOL: &str = "hermes-gateway-v1";
/// The subprotocol that carries the ticket: this prefix and the ticket.
pub const TICKET_PREFIX: &str = "hermes-gateway-ticket.";
pub const WS_PATH: &str = "/api/ws";
/// Read the breakdown at most this often (seconds), and only while the window is on screen.
pub const POLL_S: f64 = 5.0;
/// A breakdown older than this is not shown (the engine's figures stand in).
pub const STALE_S: f64 = 20.0;
/// No read asked for this long (the window hidden): the connection is closed, so a Hermes that ends itself when no
/// client is attached (its idle exit) can do so. The next read connects again with a new ticket.
pub const IDLE_DROP_S: f64 = 600.0;
/// While connected and idle the socket is read this often, to answer Hermes' pings (it sends one every 20 s and
/// drops a client that has not answered 20 s later).
pub const KEEPALIVE_S: f64 = 10.0;
/// Waiting after a failed connect: 5 s, doubling, at most 60 s.
pub const BACKOFF_MIN_S: f64 = 5.0;
pub const BACKOFF_MAX_S: f64 = 60.0;

/// The Hermes home as Hermes compares it (`os.path.normcase`): lower case, backslashes, no trailing separator.
pub fn home_key(home: &str) -> String {
    let mut k = home.replace('/', "\\").to_lowercase();
    while k.len() > 3 && k.ends_with('\\') {
        k.pop();
    }
    k
}

/// The control pipe of the Hermes home `home` (already resolved: absolute, no `\\?\`).
pub fn pipe_name(home: &str) -> String {
    let d = Sha256::digest(home_key(home).as_bytes());
    let hex: String = d.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\hermes-gateway-{hex}")
}

/// The one control request that only reads.
pub const IDENTIFY_REQUEST: &str = "{\"protocol\":1,\"verb\":\"identify\",\"id\":1}\n";

/// The ticket request for `ep` (purpose "interactive": the only purpose the gateway's socket takes from a native
/// client; Hermes has no read-only purpose). `refuse_restart_wait`: Hermes then refuses this socket while a restart
/// waits for its turns to end, as it asks of machine pollers (they would hold the restart); an older Hermes does
/// not know the key (`unknown_params`), and the request is made again without it, as Hermes' own client does.
pub fn ticket_request(ep: &Endpoint, refuse_restart_wait: bool) -> String {
    let mut params = json!({"profile_id": ep.profile_id, "instance_id": ep.instance_id, "purpose": "interactive"});
    if refuse_restart_wait {
        params["restart_wait"] = json!("refuse");
    }
    let req = json!({"protocol": 1, "id": 1, "verb": "session-ticket", "params": params});
    format!("{req}\n")
}

/// The answer of a Hermes too old for `restart_wait` (gateway_client.py `_UNKNOWN_TICKET_PARAMS`).
pub fn unknown_params(bytes: &[u8]) -> bool {
    let line = bytes.split(|b| *b == b'\n').next().unwrap_or(&[]);
    serde_json::from_slice::<Value>(line)
        .is_ok_and(|v| v["ok"] == Value::Bool(false) && v["error"] == "PermissionError: invalid bootstrap parameters")
}

/// Why Hermes' split is not shown. Fixed words: nothing Hermes sent is ever repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// no control pipe: Hermes' gateway is not running
    NotRunning,
    /// the gateway is starting, draining or restarting
    NotReady,
    /// Hermes said no (a refused ticket, a closed socket, an error answer)
    Refused,
    /// an answer this app does not understand
    Odd,
    /// connected, but no live session
    NoSession,
    /// not connected yet (or waiting after a failure)
    Connecting,
}

impl Why {
    pub fn words(self) -> &'static str {
        match self {
            Why::NotRunning => "Hermes not running",
            Why::NotReady => "Hermes not ready",
            Why::Refused => "Hermes refused",
            Why::Odd => "Hermes answered oddly",
            Why::NoSession => "no Hermes session",
            Why::Connecting => "connecting to Hermes",
        }
    }
}

/// The gateway to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub profile_id: String,
    pub instance_id: String,
    /// a loopback IP literal ("127.0.0.1", "[::1]")
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    /// "127.0.0.1:9119": the Host header and the address to dial.
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// A control answer's `result`, when the envelope is Hermes' (`ok: true`, protocol 1, id 1).
fn control_result(bytes: &[u8]) -> Result<Value, Why> {
    let line = bytes.split(|b| *b == b'\n').next().unwrap_or(&[]);
    let v: Value = serde_json::from_slice(line).map_err(|_| Why::Odd)?;
    if v["ok"] == Value::Bool(false) {
        return Err(Why::Refused);
    }
    if v["ok"] != Value::Bool(true) || v["protocol"] != json!(1) || v["id"] != json!(1) || !v["result"].is_object() {
        return Err(Why::Odd);
    }
    let mut v = v;
    Ok(v["result"].take()) // moved, not copied: a ticket inside has one copy only
}

/// A loopback `http://ip:port` with nothing else, as Hermes itself requires of `api_origin`; (host, port).
fn loopback_origin(origin: &str) -> Option<(String, u16)> {
    let rest = origin.strip_prefix("http://")?;
    let (host, port) = rest.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let ip: std::net::IpAddr = bare.parse().ok()?;
    if !ip.is_loopback() || (ip.is_ipv6() && !host.starts_with('[')) {
        return None;
    }
    Some((host.to_string(), port))
}

/// Judge `identify`'s answer for the Hermes home `home`: a ready gateway that serves this home over loopback HTTP.
pub fn parse_identify(bytes: &[u8], home: &str) -> Result<Endpoint, Why> {
    let r = control_result(bytes)?;
    if r["runtime_protocol"] != json!(1) {
        return Err(Why::Odd);
    }
    if r["state"] != json!("ready") {
        return Err(Why::NotReady);
    }
    let caps = r["capabilities"].as_array().ok_or(Why::Odd)?;
    if !caps.iter().any(|c| c == "session-authority-v1") {
        return Err(Why::NotReady);
    }
    let instance = r["instance_id"].as_str().filter(|s| !s.is_empty()).ok_or(Why::Odd)?;
    let want = home_key(home);
    let profiles = r["served_profiles"].as_array().ok_or(Why::Odd)?;
    let mine: Vec<&str> = profiles
        .iter()
        .filter(|p| p["home"].as_str().is_some_and(|h| home_key(h) == want))
        .filter_map(|p| p["profile_id"].as_str().filter(|s| !s.is_empty()))
        .collect();
    let [profile] = mine[..] else { return Err(Why::Odd) };
    let (host, port) = r["api_origin"].as_str().and_then(loopback_origin).ok_or(Why::Odd)?;
    Ok(Endpoint { profile_id: profile.into(), instance_id: instance.into(), host, port })
}

/// A ticket. Held in memory only: its Debug never shows it, it is never written anywhere, and its bytes are
/// overwritten when it is dropped. `expose` is for the one place that puts it on the wire.
pub struct Ticket(String);

impl Ticket {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(<redacted>)")
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        wipe(std::mem::take(&mut self.0));
    }
}

/// Overwrite a secret's bytes before they are freed.
pub fn wipe(s: String) {
    let mut b = s.into_bytes();
    wipe_bytes(&mut b);
}

/// Overwrite bytes that held a secret (the whole allocation, spare room included).
pub fn wipe_bytes(b: &mut Vec<u8>) {
    let cap = b.capacity();
    b.clear();
    b.resize(cap, 0); // every byte of the allocation written with 0
    std::hint::black_box(&*b);
    b.clear();
}

/// Judge `session-ticket`'s answer for `ep`: the same instance and profile, and a ticket of Hermes' own shape
/// (`secrets.token_urlsafe(32)`: URL-safe base64, so nothing that could break the handshake's header).
pub fn parse_ticket(bytes: &[u8], ep: &Endpoint) -> Result<Ticket, Why> {
    let mut r = control_result(bytes)?;
    if r["instance_id"] != json!(ep.instance_id) || r["profile_id"] != json!(ep.profile_id)
        || r["runtime_protocol"] != json!(1)
    {
        return Err(Why::Refused); // the gateway restarted under us: identify again
    }
    // the ticket's String is moved out of the answer, not copied; a malformed one is wiped too
    let Value::String(t) = r["ticket"].take() else { return Err(Why::Odd) };
    let shape =
        !t.is_empty() && t.len() <= 256 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !shape {
        wipe(t);
        return Err(Why::Odd);
    }
    Ok(Ticket(t))
}

/// The reads this app makes on the gateway's socket. Nothing else can be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// `session.active_list`: the live sessions and whether each is mid-turn
    ActiveList,
    /// `session.context_breakdown` of one session
    Breakdown(String),
}

/// The JSON-RPC request for `read`, id `id`.
pub fn rpc_text(id: u64, read: &Read) -> String {
    let (method, params) = match read {
        Read::ActiveList => ("session.active_list", json!({})),
        Read::Breakdown(sid) => ("session.context_breakdown", json!({"session_id": sid})),
    };
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// The id of an answer frame (one with an `id` and no `method`); None for events.
pub fn answer_id(text: &str) -> Option<u64> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("method").is_some() {
        return None;
    }
    v["id"].as_u64()
}

/// The session whose context is shown, and whether it is mid-turn (then its split is not read: the transcript
/// moves, and each read would make Hermes rebuild the prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub session_id: String,
    pub busy: bool,
}

/// From `session.active_list`'s answer: a session mid-turn first (working, waiting for an answer, starting), else
/// the one active last. Ok(None): no live session.
pub fn pick_session(text: &str) -> Result<Option<Pick>, Why> {
    let v: Value = serde_json::from_str(text).map_err(|_| Why::Odd)?;
    if v.get("error").is_some() {
        return Err(Why::Refused);
    }
    let rows = v["result"]["sessions"].as_array().ok_or(Why::Odd)?;
    let busy = |r: &Value| matches!(r["status"].as_str(), Some("working" | "waiting" | "starting"));
    let at = |r: &Value| r["last_active"].as_f64().unwrap_or(0.0);
    let best = rows
        .iter()
        .filter(|r| r["id"].as_str().is_some_and(|s| !s.is_empty()))
        .max_by(|a, b| busy(a).cmp(&busy(b)).then(at(a).total_cmp(&at(b))));
    Ok(best.map(|r| Pick { session_id: r["id"].as_str().unwrap_or_default().to_string(), busy: busy(r) }))
}

/// The wait before the next connect after failures: 5 s, 10 s, 20 s, 40 s, then 60 s.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    fails: u32,
}

impl Backoff {
    /// A connect failed: how long to wait before the next one (seconds).
    pub fn fail(&mut self) -> f64 {
        let d = (BACKOFF_MIN_S * 2f64.powi(self.fails.min(8) as i32)).min(BACKOFF_MAX_S);
        self.fails = self.fails.saturating_add(1);
        d
    }

    pub fn reset(&mut self) {
        self.fails = 0;
    }
}

/// When the window asks for a read: the switch is on, the window is on screen, the engine serves (the Context
/// section shows only then), no reply is being read or written, and POLL_S has passed since the last ask.
pub fn due(on: bool, visible: bool, serving: bool, generating: bool, since_last_s: Option<f64>) -> bool {
    on && visible && serving && !generating && since_last_s.is_none_or(|s| s >= POLL_S)
}

#[cfg(test)]
mod tests;
