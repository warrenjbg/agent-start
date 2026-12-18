//! The metrics half of `engines/llama_cpp.py`: `LogRequests` (finished requests from the run's own log),
//! `live_from_slots` (GET /slots -> what the model does now) and `LlamaCppPoller`.
//!
//! llama-server keeps no request history over HTTP: each request's speeds are only in its log (the three
//! `print_timings` lines), so a run this app started is read from its log file, incrementally. The log is opened
//! through `LogOpen` (the app passes a plain file open; the tests a memory buffer), so this module does no I/O of its
//! own. The live state comes from /slots through the supervisor's engine_http (127.0.0.1:<port> only).
//!
//! The Python matches with two regular expressions; here the same grammar is matched by hand (`match_timing`), with
//! the same anchors: found anywhere in the line, the 12-character function name not captured.

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};

use serde_json::Value;

use super::llama_cpp::model_label;
use super::Http;
use crate::metrics_store::{
    LiveSample, MIN_DECODE_TOKENS, MIN_PROMPT_MS, MIN_PROMPT_TOKENS, MetricsSample, RequestSample,
};

/// tools/server/server-http.cpp: set_default_headers({{"Server", "llama.cpp"}})
pub const SERVER_HEADER: &str = "llama.cpp";
/// finished requests remembered for a catch-up poll
pub const MAX_KEPT_REQUESTS: usize = 500;
/// returned on a normal poll (the store keeps 30)
pub const RECENT_REQUESTS: usize = 30;
/// log bytes read per poll (a long backlog is read over several polls)
pub const MAX_READ_BYTES: usize = 4 * 1024 * 1024;
/// prompt lines waiting for their eval line
pub const MAX_PENDING: usize = 256;
const HTTP_TIMEOUT_S: f64 = 1.5;

/// A file opened for reading (std::fs::File in the app, io::Cursor in the tests).
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Opens the run's log; None when it cannot be opened (missing, a folder, no access).
pub type LogOpen<'a> = &'a dyn Fn(&str) -> Option<Box<dyn ReadSeek>>;

/// printf output to float; nan / inf / MSVC's '-nan(ind)' -> None.
fn float(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|f| f.is_finite())
}

fn clean_decode(tokens: Option<i64>, tps: Option<f64>) -> Option<f64> {
    match (tokens, tps) {
        (Some(n), Some(t)) if t > 0.0 && n as f64 >= MIN_DECODE_TOKENS => Some(t),
        _ => None,
    }
}

fn clean_prompt(tokens: Option<i64>, ms: Option<f64>) -> Option<f64> {
    match (tokens, ms) {
        (Some(n), Some(ms)) if ms >= MIN_PROMPT_MS && n as f64 >= MIN_PROMPT_TOKENS => Some(n as f64 / (ms / 1000.0)),
        _ => None,
    }
}

/// Strip `\x1b\[[0-9;]*[A-Za-z]` (colour codes).
fn strip_ansi(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] == 0x1b && b.get(i + 1) == Some(&b'[') {
            let mut j = i + 2;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b';') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_alphabetic() {
                out.push_str(&s[last..i]);
                i = j + 1;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

/// The text of one log line: colour codes removed; a --log-jsonl record gives its "msg".
pub fn log_message(line: &str) -> String {
    let s = strip_ansi(line);
    let st = s.trim_start();
    if st.starts_with('{')
        && let Ok(Value::Object(o)) = serde_json::from_str::<Value>(st)
        && let Some(Value::String(m)) = o.get("msg")
    {
        return m.clone();
    }
    s
}

/// A small cursor over one line for the hand-written match.
struct Cur<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Cur<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }
    /// `\s*` (min 0) or `\s+` (min 1)
    fn ws(&mut self, min: usize) -> bool {
        let mut n = 0;
        for c in self.rest().chars() {
            if !c.is_whitespace() {
                break;
            }
            self.i += c.len_utf8();
            n += 1;
        }
        n >= min
    }
    fn lit(&mut self, t: &str) -> bool {
        if self.rest().starts_with(t) {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    /// `\S+` as a whole run (every use is followed by whitespace or a fixed end, see the callers)
    fn nonspace(&mut self) -> Option<&'a str> {
        let r = self.rest();
        let end = r.find(char::is_whitespace).unwrap_or(r.len());
        if end == 0 {
            return None;
        }
        self.i += end;
        Some(&r[..end])
    }
    /// `-?\d+` / `\d+` (ASCII digits)
    fn int(&mut self, signed: bool) -> Option<&'a str> {
        let r = self.rest();
        let neg = usize::from(signed && r.starts_with('-'));
        let digits = r[neg..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        self.i += neg + digits;
        Some(&r[..neg + digits])
    }
}

/// One timing line: (slot, task, ms, n, tps). `prompt`: the "prompt eval time" line, else the "eval time" line.
#[derive(Debug, Clone, PartialEq)]
struct Timing {
    slot: i64,
    task: i64,
    ms: Option<f64>,
    n: i64,
    tps: Option<f64>,
    end: usize,
}

/// `slot\s+\S+:\s+id\s+(\d+)\s+\|\s+task\s+(-?\d+)\s+\|\s+` + (`prompt eval ` | `eval `) +
/// `time\s*=\s*(\S+)\s+ms\s*/\s*(\d+)\s+tokens\s*\(\s*(\S+)\s+ms per token,\s*(\S+)\s+tokens per second\)`
/// tried at byte `at`.
fn match_at(s: &str, at: usize, prompt: bool) -> Option<Timing> {
    let mut c = Cur { s, i: at };
    if !c.lit("slot") || !c.ws(1) {
        return None;
    }
    // `\S+:` then `\s+`: the colon ends the non-space run (whatever follows the colon inside the run cannot be \s)
    let func = c.nonspace()?;
    if func.len() < 2 || !func.ends_with(':') || !c.ws(1) || !c.lit("id") || !c.ws(1) {
        return None;
    }
    let slot = c.int(false)?.parse().ok()?;
    if !c.ws(1) || !c.lit("|") || !c.ws(1) || !c.lit("task") || !c.ws(1) {
        return None;
    }
    let task = c.int(true)?.parse().ok()?;
    if !c.ws(1) || !c.lit("|") || !c.ws(1) {
        return None;
    }
    if !c.lit(if prompt { "prompt eval " } else { "eval " }) || !c.lit("time") {
        return None;
    }
    c.ws(0);
    if !c.lit("=") {
        return None;
    }
    c.ws(0);
    let ms = c.nonspace()?;
    if !c.ws(1) || !c.lit("ms") {
        return None;
    }
    c.ws(0);
    if !c.lit("/") {
        return None;
    }
    c.ws(0);
    let n = c.int(false)?.parse().ok()?;
    if !c.ws(1) || !c.lit("tokens") {
        return None;
    }
    c.ws(0);
    if !c.lit("(") {
        return None;
    }
    c.ws(0);
    c.nonspace()?; // ms per token (not used)
    if !c.ws(1) || !c.lit("ms per token,") {
        return None;
    }
    c.ws(0);
    let tps = c.nonspace()?;
    if !c.ws(1) || !c.lit("tokens per second)") {
        return None;
    }
    Some(Timing { slot, task, ms: float(ms), n, tps: float(tps), end: c.i })
}

/// re.finditer: every non-overlapping match, left to right.
fn find_all(s: &str, prompt: bool) -> Vec<Timing> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(k) = s[i..].find("slot") {
        let at = i + k;
        if let Some(t) = match_at(s, at, prompt) {
            i = t.end.max(at + 1);
            out.push(t);
        } else {
            i = at + 1;
        }
    }
    out
}

/// (slot, task) of a timing line, and a prompt line's (ms, tokens) waiting for its eval line.
type SlotTask = (i64, i64);
type PromptLine = (Option<f64>, i64);

/// Incremental parser of one run's log: finished requests with stable keys.
///
/// The log only grows, so a request's key is the log's file name plus the byte offset of its `eval time` line: the
/// same request gets the same key on every read, two requests never share one, and keys of one run sort in the order
/// the requests finished. A line without its final newline is left for the next read.
#[derive(Debug, Default)]
pub struct LogRequests {
    pub path: Option<String>,
    tag: String,
    pos: u64,
    pending: VecDeque<(SlotTask, PromptLine)>,
    pub done: VecDeque<RequestSample>,
    done_keys: HashSet<String>,
}

impl LogRequests {
    pub fn new(path: Option<&str>) -> Self {
        let tag = path.map(|p| p.rsplit(['\\', '/']).next().unwrap_or("").to_string()).unwrap_or_default();
        Self { path: path.map(str::to_string), tag, ..Self::default() }
    }

    /// Parse `data`, which begins at file offset `start` (must equal the parse position). Returns the requests that
    /// finished in it. Unterminated trailing text is not consumed.
    pub fn feed(&mut self, data: &[u8], start: u64) -> Vec<RequestSample> {
        let mut out = Vec::new();
        let Some(end) = data.iter().rposition(|&b| b == b'\n') else { return out };
        let mut off = start;
        for raw in data[..end].split(|&b| b == b'\n') {
            let line_off = off;
            off += raw.len() as u64 + 1;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            let text = log_message(&String::from_utf8_lossy(raw));
            for m in find_all(&text, true) {
                let st = (m.slot, m.task);
                self.pending.retain(|(k, _)| *k != st);
                self.pending.push_back((st, (m.ms, m.n)));
                while self.pending.len() > MAX_PENDING {
                    self.pending.pop_front();
                }
            }
            for m in find_all(&text, false) {
                let st = (m.slot, m.task);
                let (p_ms, p_n) = match self.pending.iter().position(|(k, _)| *k == st) {
                    Some(i) => {
                        let (_, v) = self.pending.remove(i).expect("index from position");
                        (v.0, Some(v.1))
                    }
                    None => (None, None), // no prompt line: no prompt figures
                };
                let key = format!("{}#{:012}/s{}t{}", self.tag, line_off, m.slot, m.task);
                if self.done_keys.contains(&key) {
                    continue;
                }
                let req = RequestSample {
                    key: key.clone(),
                    time: None,
                    decode_tps: clean_decode(Some(m.n), m.tps),
                    prompt_tps: clean_prompt(p_n, p_ms),
                    prompt_tokens: p_n,
                    generated_tokens: Some(m.n),
                    first_token_s: p_ms.filter(|ms| *ms >= 0.0).map(|ms| ms / 1000.0),
                };
                self.done_keys.insert(key);
                self.done.push_back(req.clone());
                out.push(req);
            }
        }
        while self.done.len() > MAX_KEPT_REQUESTS {
            if let Some(r) = self.done.pop_front() {
                self.done_keys.remove(&r.key);
            }
        }
        self.pos = start + end as u64 + 1;
        out
    }

    /// Read what the file gained since the last call. Never fails (an unreadable file = nothing new).
    pub fn read(&mut self, open: LogOpen, max_bytes: usize) -> Vec<RequestSample> {
        let Some(path) = self.path.clone() else { return Vec::new() };
        let Some(data) = self.read_new(open, &path, max_bytes) else { return Vec::new() };
        let out = self.feed(&data, self.pos);
        if out.is_empty() && data.len() == max_bytes && !data.contains(&b'\n') {
            self.pos += data.len() as u64; // one line longer than a whole read: skip it
        }
        out
    }

    fn read_new(&mut self, open: LogOpen, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let mut fh = open(path)?;
        let size = fh.seek(SeekFrom::End(0)).ok()?;
        if size < self.pos {
            // the file was replaced: start over
            self.pos = 0;
            self.pending.clear();
        }
        if size == self.pos {
            return None;
        }
        fh.seek(SeekFrom::Start(self.pos)).ok()?;
        let mut data = Vec::new();
        fh.take(max_bytes as u64).read_to_end(&mut data).ok()?;
        Some(data)
    }
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.filter(|x| x.is_number()).and_then(Value::as_f64).filter(|f| f.is_finite())
}

/// GET /slots (tools/server/server-context.cpp server_slot::to_json) -> what the model does now.
///
/// A slot is busy when `is_processing` is true. `next_token[0].n_decoded` is 0 from the start of a task until its
/// first generated token, so a busy slot with n_decoded == 0 is reading the prompt and one with n_decoded > 0 is
/// generating. None = not a slot list.
pub fn live_from_slots(slots: &Value) -> Option<LiveSample> {
    let list = slots.as_array()?;
    if !list.iter().all(Value::is_object) {
        return None;
    }
    let busy: Vec<&Value> = list.iter().filter(|s| s.get("is_processing") == Some(&Value::Bool(true))).collect();
    if busy.is_empty() {
        return Some(LiveSample { state: Some("idle".into()), ..LiveSample::default() });
    }
    let decoded = |s: &Value| -> Option<f64> {
        let nt = s.get("next_token")?.as_array()?;
        let first = nt.first()?;
        if !first.is_object() {
            return None;
        }
        num(first.get("n_decoded"))
    };
    let generating: Vec<f64> = busy.iter().filter_map(|s| decoded(s)).filter(|d| *d > 0.0).collect();
    if !generating.is_empty() {
        let max = generating.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        return Some(LiveSample { state: Some("generating".into()), generated: Some(max), ..LiveSample::default() });
    }
    if busy.iter().all(|s| decoded(s) == Some(0.0)) {
        let known: Vec<f64> = busy.iter().filter_map(|s| num(s.get("n_prompt_tokens_processed"))).collect();
        let read = (!known.is_empty()).then(|| known.iter().copied().fold(f64::NEG_INFINITY, f64::max));
        return Some(LiveSample { state: Some("reading".into()), prompt_read: read, ..LiveSample::default() });
    }
    // busy, but the phase is not readable: say generating (busy) without figures, never "idle"
    Some(LiveSample { state: Some("generating".into()), ..LiveSample::default() })
}

fn is_llama_reply(r: &super::HttpReply) -> bool {
    r.header("server").trim() == SERVER_HEADER
}

/// One serving session of llama-server (engines/llama_cpp.LlamaCppPoller). With an `http` it asks /slots (live
/// state) and /v1/models (the model's name); without one it reads only the run's log. It never opens a connection
/// itself: `http` is the supervisor's engine_http.
#[derive(Debug, Default)]
pub struct LlamaCppPoller {
    log: LogRequests,
    model: Option<String>,
    model_tries: u32,
}

impl LlamaCppPoller {
    /// A new server run. log_path: this run's log when the app started the server (None for one it adopted).
    pub fn reset(&mut self, log_path: Option<&str>) {
        self.log = LogRequests::new(log_path.filter(|p| !p.is_empty()));
        self.model = None;
        self.model_tries = 0;
    }

    fn fetch_model(http: Http) -> Option<String> {
        let r = http("GET", "/v1/models", HTTP_TIMEOUT_S);
        if r.code != Some(200) || !is_llama_reply(&r) || !r.json.is_object() {
            return None;
        }
        let first = r.json.get("data")?.as_array()?.first()?;
        if !first.is_object() {
            return None;
        }
        let id = first.get("id")?;
        let truthy = match id {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
        };
        if !truthy {
            return None;
        }
        // str(data[0]["id"]): a string as it is, anything else as Python prints it
        let id = id.as_str().map_or_else(|| crate::pyutil::py_repr_value(id), str::to_string);
        Some(model_label(&id))
    }

    /// One poll: None when the server does not answer /slots (a failed poll); never panics on odd input.
    pub fn poll(&mut self, http: Option<Http>, open: LogOpen, catch_up: bool) -> Option<MetricsSample> {
        self.log.read(open, MAX_READ_BYTES);
        let done = &self.log.done;
        let skip = if catch_up { 0 } else { done.len().saturating_sub(RECENT_REQUESTS) };
        let requests: Vec<RequestSample> = done.iter().skip(skip).cloned().collect();
        let mut live = None;
        if let Some(http) = http {
            let r = http("GET", "/slots", HTTP_TIMEOUT_S);
            r.code?; // the server does not answer: a failed poll
            if r.code == Some(200) && is_llama_reply(&r) {
                live = live_from_slots(&r.json);
            }
            if self.model.is_none() && self.model_tries.is_multiple_of(30) {
                // one model may not change; a 401 is not asked again every second
                self.model = Self::fetch_model(http);
            }
            self.model_tries = self.model_tries.wrapping_add(1);
        }
        Some(MetricsSample { model: self.model.clone(), requests, live, ..MetricsSample::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::HttpReply;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::rc::Rc;

    fn slt(func: &str, slot: i64, task: i64, msg: &str) -> String {
        let f: String = func.chars().take(12).collect();
        format!("slot {f:>12}: id {slot:>2} | task {task} | {msg}")
    }

    fn srvl(func: &str, msg: &str) -> String {
        let f: String = func.chars().take(12).collect();
        format!("srv  {f:>12}: {msg}")
    }

    fn per(ms: f64, n: i64) -> (String, String) {
        if n == 0 {
            ("     nan".into(), "     nan".into())
        } else {
            (format!("{:8.2}", ms / n as f64), format!("{:8.2}", 1000.0 * n as f64 / ms))
        }
    }

    fn timing(slot: i64, task: i64, p_ms: f64, p_n: i64, g_ms: f64, g_n: i64) -> Vec<String> {
        let (pt, ps) = per(p_ms, p_n);
        let (gt, gs) = per(g_ms, g_n);
        vec![
            slt("print_timings", slot, task, &format!(
                "prompt eval time = {p_ms:10.2} ms / {p_n:5} tokens ({pt} ms per token, {ps} tokens per second)")),
            slt("print_timings", slot, task, &format!(
                "       eval time = {g_ms:10.2} ms / {g_n:5} tokens ({gt} ms per token, {gs} tokens per second)")),
            slt("print_timings", slot, task, &format!(
                "      total time = {:10.2} ms / {:5} tokens", p_ms + g_ms, p_n + g_n)),
        ]
    }

    fn realistic_log() -> Vec<String> {
        let mut lines = vec![
            "main: n_parallel is set to auto, using n_parallel = 4 and kv_unified = true".to_string(),
            srvl("load_model", r"loading model 'C:\AI\models\qwen.gguf'"),
            "load_tensors: loading model tensors, this can take a while... (load_mode = mmap)".into(),
            "llama_kv_cache:      CUDA0 KV buffer size =   512.00 MiB".into(),
            srvl("server_run", "model loaded"),
            slt("launch_slot_", 0, 0, "processing task, is_child = 0"),
            slt("launch_slot_", 1, 3, "processing task, is_child = 0"),
            slt("print_timings_pp", 0, 0,
                "prompt processing, n_tokens =   1024, progress = 0.50, t =   3.10 s / 330.32 tokens per second"),
        ];
        let a = timing(0, 0, 812.33, 1532, 4210.10, 256);
        let b = timing(1, 3, 20.5, 12, 300.0, 9); // short: both speeds are dropped by the cleaning rules
        lines.extend([
            a[0].clone(),
            b[0].clone(),
            "W srv  log_server_r: request: POST /v1/chat/completions 127.0.0.1 200".into(),
            a[1].clone(),
            a[2].clone(),
            slt("release", 0, 0, "stop processing: n_tokens = 1788, truncated = 0"),
            b[1].clone(),
            b[2].clone(),
        ]);
        lines
    }

    /// An in-memory "file system" for LogRequests::read: path -> bytes; a path not in it cannot be opened.
    #[derive(Clone, Default)]
    struct Mem(Rc<RefCell<HashMap<String, Vec<u8>>>>);

    impl Mem {
        fn set(&self, p: &str, b: Vec<u8>) {
            self.0.borrow_mut().insert(p.into(), b);
        }
        fn append(&self, p: &str, b: &[u8]) {
            self.0.borrow_mut().entry(p.into()).or_default().extend_from_slice(b);
        }
        fn open(&self) -> impl Fn(&str) -> Option<Box<dyn ReadSeek>> + '_ {
            move |p: &str| {
                let b = self.0.borrow().get(p).cloned()?;
                Some(Box::new(Cursor::new(b)) as Box<dyn ReadSeek>)
            }
        }
    }

    fn joined(lines: &[String]) -> Vec<u8> {
        (lines.join("\n") + "\n").into_bytes()
    }

    #[test]
    fn log_parsing() {
        let lines = realistic_log();
        let data = joined(&lines);
        let mut lr = LogRequests::new(Some(r"C:\tmp\llama-20261113-101500.log"));
        let got = lr.feed(&data, 0);
        assert_eq!(got.len(), 2, "two finished requests in a log with interleaved slots");
        let r0 = got.iter().find(|r| r.generated_tokens == Some(256)).unwrap();
        assert_eq!(r0.prompt_tokens, Some(1532));
        assert!((r0.prompt_tps.unwrap() - 1532.0 / 0.81233).abs() < 0.01);
        assert!((r0.first_token_s.unwrap() - 0.81233).abs() < 1e-9);
        assert!((r0.decode_tps.unwrap() - 60.81).abs() < 0.01, "{r0:?}");
        let r1 = got.iter().find(|r| r.generated_tokens == Some(9)).unwrap();
        assert!(r1.prompt_tokens == Some(12) && r1.prompt_tps.is_none() && r1.decode_tps.is_none(), "{r1:?}");
        let keys: Vec<&str> = got.iter().map(|r| r.key.as_str()).collect();
        assert!(keys[0] != keys[1] && keys.iter().all(|k| k.starts_with("llama-20261113-101500.log#")), "{keys:?}");
        let p = lines.iter().filter(|l| !find_all(l, true).is_empty()).count();
        let e = lines.iter().filter(|l| !find_all(l, false).is_empty()).count();
        assert_eq!((p, e), (2, 2), "a prompt eval line is never read as an eval line, nor the total time line");
        let again = LogRequests::new(lr.path.as_deref()).feed(&data, 0);
        assert_eq!(again, got, "the same log read again gives the same keys");
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(sorted, keys, "keys of one run sort in finishing order");
    }

    #[test]
    fn log_reading() {
        let fs = Mem::default();
        let path = "C:\\tmp\\llama-run2.log";
        let lines = realistic_log();
        let a = timing(0, 4, 1500.0, 3000, 2000.0, 120);
        let mut blob = (lines[..3].join("\r\n") + "\r\n").into_bytes();
        blob.extend_from_slice(b"\xff\xfe garbage \x80\x81\n");
        blob.extend_from_slice((a[0].clone() + "\n").as_bytes());
        blob.extend_from_slice(&a[1].as_bytes()[..30]);
        fs.set(path, blob);
        let open = fs.open();
        let mut lr = LogRequests::new(Some(path));
        assert!(lr.read(&open, MAX_READ_BYTES).is_empty(), "a half-written eval line is not parsed yet");
        fs.append(path, &[&a[1].as_bytes()[30..], b"\n"].concat());
        let got = lr.read(&open, MAX_READ_BYTES);
        assert!(got.len() == 1 && got[0].generated_tokens == Some(120) && got[0].prompt_tokens == Some(3000));
        assert!(lr.read(&open, MAX_READ_BYTES).is_empty(), "nothing new: nothing returned");
        let b = timing(2, 9, 900.0, 600, 1000.0, 50);
        fs.append(path, format!("0.01.234.567 I {}\n", b[0]).as_bytes());
        fs.append(path, format!("\x1b[32mI \x1b[0m{}\n", b[1]).as_bytes());
        let got = lr.read(&open, MAX_READ_BYTES);
        assert!(got.len() == 1 && got[0].prompt_tokens == Some(600) && got[0].generated_tokens == Some(50),
            "timestamp / level / colour prefixes are skipped ({got:?})");
        let c = timing(3, 11, 800.0, 400, 500.0, 40);
        for ln in &c[..2] {
            let rec = json!({"type": "log", "time": 1, "level": "info", "msg": format!("{ln}\n")});
            fs.append(path, format!("{rec}\n").as_bytes());
        }
        let got = lr.read(&open, MAX_READ_BYTES);
        assert!(got.len() == 1 && got[0].generated_tokens == Some(40), "--log-jsonl records are read ({got:?})");
        fs.append(path, format!("{}\n", slt("print_timings", 0, 99,
            "       eval time =       0.00 ms /     0 tokens (     nan ms per token,      nan tokens per second)"))
            .as_bytes());
        fs.append(path, format!("{}\n", slt("print_timings", 0, 98,
            "       eval time =       5.00 ms /    20 tokens (-nan(ind) ms per token, -nan(ind) tokens per second)"))
            .as_bytes());
        let got = lr.read(&open, MAX_READ_BYTES);
        assert!(got.len() == 2 && got.iter().all(|r| r.decode_tps.is_none() && r.prompt_tokens.is_none()),
            "an eval line without its prompt line, and nan / -nan(ind) speeds: counted, nothing plotted");
        let d = timing(0, 5, 900.0, 512, 1000.0, 64);
        fs.append(path, format!("{}\n", d[0]).as_bytes()); // a prompt line whose eval line never comes
        assert!(lr.read(&open, MAX_READ_BYTES).is_empty());
        fs.set(path, Vec::new());
        assert!(lr.read(&open, MAX_READ_BYTES).is_empty(), "a log that was replaced (shorter) starts over");
        fs.append(path, format!("{}\n", d[1]).as_bytes());
        let got = lr.read(&open, MAX_READ_BYTES);
        assert!(got.len() == 1 && got[0].prompt_tokens.is_none(),
            "...reads the new log from its start, without the old log's waiting prompt ({got:?})");
        assert!(LogRequests::new(Some("C:\\tmp\\missing.log")).read(&open, MAX_READ_BYTES).is_empty());
        assert!(LogRequests::new(None).read(&open, MAX_READ_BYTES).is_empty());
    }

    #[test]
    fn overlong_line_is_skipped_and_caps_hold() {
        let fs = Mem::default();
        let path = "x.log";
        let mut blob = vec![b'a'; 64];
        blob.extend_from_slice(&joined(&timing(0, 1, 900.0, 512, 1000.0, 64)));
        fs.set(path, blob);
        let open = fs.open();
        let mut lr = LogRequests::new(Some(path));
        assert!(lr.read(&open, 32).is_empty(), "a line longer than a whole read: skipped");
        assert_eq!(lr.pos, 32);
        let mut n = 0;
        for _ in 0..40 {
            n += lr.read(&open, 4096).len();
        }
        assert_eq!(n, 1, "...and the next line is still read");
        // the caps: pending prompts and kept requests
        let mut lr = LogRequests::new(Some(path));
        let mut text = Vec::new();
        for t in 0..300 {
            text.push(timing(0, t, 900.0, 512, 1.0, 1)[0].clone());
        }
        lr.feed(&joined(&text), 0);
        assert_eq!(lr.pending.len(), MAX_PENDING);
        let mut text = Vec::new();
        for t in 0..520 {
            text.extend(timing(t % 4, 1000 + t, 900.0, 512, 1000.0, 64));
        }
        lr.feed(&joined(&text), 0);
        assert_eq!(lr.done.len(), MAX_KEPT_REQUESTS);
        assert_eq!(lr.done_keys.len(), MAX_KEPT_REQUESTS);
    }

    fn llama(code: u16, body: Value) -> HttpReply {
        HttpReply { code: Some(code), json: body, headers: HashMap::from([("server".into(), "llama.cpp".into())]) }
    }

    fn busy_slots(n_decoded: i64) -> Value {
        json!([{"id": 0, "is_processing": true, "id_task": 7, "n_prompt_tokens_processed": 900,
                "next_token": [{"has_next_token": true, "n_remain": -1, "n_decoded": n_decoded}]},
               {"id": 1, "is_processing": false}])
    }

    #[test]
    fn poller() {
        let fs = Mem::default();
        let path = "C:\\tmp\\llama-poll.log";
        fs.set(path, joined(&realistic_log()));
        let open = fs.open();
        let mut p = LlamaCppPoller::default();
        p.reset(Some(path));
        let s = p.poll(None, &open, false).unwrap();
        assert!(s.requests.len() == 2 && s.live.is_none() && s.model.is_none(), "without http: the log only");
        let mut more = Vec::new();
        for i in 0..40 {
            more.extend(timing(i % 4, 100 + i, 900.0, 512, 1000.0, 64));
        }
        fs.append(path, &joined(&more));
        assert_eq!(p.poll(None, &open, false).unwrap().requests.len(), 30, "a normal poll returns the newest 30");
        assert_eq!(p.poll(None, &open, true).unwrap().requests.len(), 42, "a catch-up poll returns all it kept");
        p.reset(None);
        let s = p.poll(None, &open, false).unwrap();
        assert!(s.requests.is_empty() && s.live.is_none(), "an adopted server (no log): an empty sample");

        let calls = RefCell::new(Vec::<String>::new());
        let replies = RefCell::new(HashMap::from([
            ("/slots".to_string(), llama(200, busy_slots(12))),
            ("/v1/models".to_string(), llama(200, json!({"data": [{"id": "qwen.gguf", "owned_by": "llamacpp"}]}))),
        ]));
        let http = |_m: &str, path: &str, _t: f64| {
            calls.borrow_mut().push(path.into());
            replies.borrow().get(path).cloned().unwrap_or_default()
        };
        let mut p = LlamaCppPoller::default();
        p.reset(Some(path));
        let s = p.poll(Some(&http), &open, false).unwrap();
        let generating =
            LiveSample { state: Some("generating".into()), generated: Some(12.0), ..LiveSample::default() };
        assert_eq!(s.live.as_ref(), Some(&generating));
        assert_eq!(s.model.as_deref(), Some("qwen"));
        p.poll(Some(&http), &open, false);
        let n = |w: &str| calls.borrow().iter().filter(|c| *c == w).count();
        assert_eq!((n("/v1/models"), n("/slots")), (1, 2), "the model is asked once");
        replies.borrow_mut().insert("/slots".into(), llama(200, busy_slots(0)));
        let s = p.poll(Some(&http), &open, false).unwrap();
        let rd = LiveSample { state: Some("reading".into()), prompt_read: Some(900.0), ..LiveSample::default() };
        assert_eq!(s.live, Some(rd), "n_decoded 0 = reading the prompt");
        replies.borrow_mut().insert("/slots".into(),
            llama(200, json!([{"id": 0, "is_processing": false}, {"id": 1, "is_processing": false}])));
        let s = p.poll(Some(&http), &open, false).unwrap();
        assert_eq!(s.live, Some(LiveSample { state: Some("idle".into()), ..LiveSample::default() }));
        replies.borrow_mut().insert("/slots".into(), llama(501, json!({"error": {"message": "not supported"}})));
        let s = p.poll(Some(&http), &open, false).unwrap();
        assert!(s.live.is_none() && s.requests.len() == 30, "--no-slots: no live state, the log still counts");
        replies.borrow_mut().insert("/slots".into(),
            HttpReply { code: Some(200), json: busy_slots(12), headers: HashMap::new() });
        assert!(p.poll(Some(&http), &open, false).unwrap().live.is_none(), "no Server header: not used");
        replies.borrow_mut().insert("/slots".into(), HttpReply::default());
        assert!(p.poll(Some(&http), &open, false).is_none(), "the port does not answer: a failed poll (None)");

        assert_eq!(live_from_slots(&json!([{"is_processing": true}])),
            Some(LiveSample { state: Some("generating".into()), ..LiveSample::default() }),
            "busy with an unreadable phase is still busy, never idle");
        assert!(live_from_slots(&Value::Null).is_none() && live_from_slots(&json!([1, 2])).is_none());
    }

    #[test]
    fn model_asked_again_every_30_polls_when_missing() {
        let calls = RefCell::new(0);
        let http = |_m: &str, path: &str, _t: f64| {
            if path == "/v1/models" {
                *calls.borrow_mut() += 1;
                return HttpReply { code: Some(401), ..HttpReply::default() };
            }
            llama(200, json!([]))
        };
        let open = |_: &str| None;
        let mut p = LlamaCppPoller::default();
        p.reset(None);
        for _ in 0..61 {
            p.poll(Some(&http), &open, false).unwrap();
        }
        assert_eq!(*calls.borrow(), 3, "polls 0, 30 and 60 ask for the model");
    }
}

#[cfg(test)]
mod golden_tests {
    use super::*;
    use crate::golden::{load, opt_f64, opt_str};

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn close(a: Option<f64>, b: Option<f64>) -> bool {
        match (a, b) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
            (None, None) => true,
            _ => false,
        }
    }

    #[test]
    fn log_requests_match_python() {
        let g = load("llama_poller");
        let mut n = 0;
        for run in g["runs"].as_array().unwrap() {
            let buf = hex(run["log"].as_str().unwrap());
            let mut lr = LogRequests::new(Some("C:\\AgentStart\\logs\\llama-g.log"));
            for st in run["steps"].as_array().unwrap() {
                let upto = st["upto"].as_u64().unwrap() as usize;
                let pos = lr.pos;
                let got = lr.feed(&buf[pos as usize..upto], pos);
                let want = st["got"].as_array().unwrap();
                assert_eq!(got.len(), want.len(), "requests at {upto}: {got:?} vs {want:?}");
                for (r, w) in got.iter().zip(want) {
                    assert_eq!(r.key, w[0].as_str().unwrap());
                    assert!(close(r.decode_tps, opt_f64(&w[1])) && close(r.prompt_tps, opt_f64(&w[2])), "{r:?} {w}");
                    assert_eq!((r.prompt_tokens, r.generated_tokens), (w[3].as_i64(), w[4].as_i64()), "{r:?}");
                    n += 1;
                }
                assert_eq!(lr.pos, st["pos"].as_u64().unwrap(), "parse position at {upto}");
            }
            assert_eq!(lr.done.len() as u64, run["done"].as_u64().unwrap());
        }
        assert!(n > 100, "the golden runs hold requests ({n})");
    }

    #[test]
    fn live_from_slots_matches_python() {
        let g = load("llama_poller");
        for case in g["slots"].as_array().unwrap() {
            let got = live_from_slots(&case["doc"]);
            let want = &case["live"];
            match got {
                None => assert!(want.is_null(), "{}: {want}", case["doc"]),
                Some(l) => {
                    assert_eq!(l.state, opt_str(&want[0]), "{}", case["doc"]);
                    assert_eq!(l.queued, want[1].as_i64().unwrap());
                    assert!(close(l.generated, opt_f64(&want[2])) && close(l.prompt_read, opt_f64(&want[3])),
                        "{}: {l:?} vs {want}", case["doc"]);
                }
            }
        }
    }
}
