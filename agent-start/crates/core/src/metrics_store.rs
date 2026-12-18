//! The parsing half of `metrics_store.py`: one Strata `GET /metrics` JSON document -> a `MetricsSample`, the
//! per-request speed cleaning (`decode_rate`, `prompt_rate`), how a request ended, and the context estimate.
//! `MetricsStore` (the accumulating store), `StrataPoller` (GET /metrics, GET /status when a request just ended) and
//! the status line's activity texts follow below the parsing. Token counts are i64: a
//! count beyond its range saturates where Python keeps an exact big int.
//!
//! Input is a `serde_json::Value` as parsed from the response body; Python's checks on value types map onto it
//! one to one (a bool is never a number, a non-finite number cannot occur in parsed JSON).

use crate::pyutil::{py_repr, py_repr_value};
use serde_json::Value;

pub const MAX_REQUESTS: usize = 30;
pub const MIN_PROMPT_TOKENS: f64 = 256.0;
pub const MIN_DECODE_TOKENS: f64 = 16.0;
pub const MIN_PROMPT_MS: f64 = 50.0;
pub const CONTEXT_RECENT_S: f64 = 120.0;
const MB: f64 = 1024.0 * 1024.0;
const TOOL_WRITING: &str = "writing a tool call";
const TOOL_DONE: &str = "tool call complete";

/// One finished request (engines.base.RequestSample).
#[derive(Debug, Clone, PartialEq)]
pub struct RequestSample {
    pub key: String,
    pub time: Option<f64>,
    pub decode_tps: Option<f64>,
    pub prompt_tps: Option<f64>,
    pub prompt_tokens: Option<i64>,
    pub generated_tokens: Option<i64>,
    /// seconds until the answer's first token, as the engine measured it (None: it does not say). Strata counts the
    /// wait for other requests too; Basalt and llama.cpp count from when the request starts
    pub first_token_s: Option<f64>,
}

/// What the model is doing at the moment of one poll (engines.base.LiveSample).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LiveSample {
    pub state: Option<String>,
    pub queued: i64,
    pub phase: Option<String>,
    pub in_tool_call: bool,
    pub tool: Option<String>,
    pub prompt_read: Option<f64>,
    pub prompt_total: Option<f64>,
    pub prompt_tokens: Option<f64>,
    pub generated: Option<f64>,
    pub max_tokens: Option<f64>,
    pub decode_tps: Option<f64>,
    pub decode_tps_mean: Option<f64>,
    pub prompt_tps_mean: Option<f64>,
}

/// How the most recent request ended (engines.base.RequestEnd).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RequestEnd {
    pub tool_call: bool,
    pub tool: Option<String>,
}

/// One poll in engine-neutral form (engines.base.MetricsSample).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MetricsSample {
    pub model: Option<String>,
    pub requests: Vec<RequestSample>,
    pub live: Option<LiveSample>,
    pub clock: Option<f64>,
    pub vram_mb: Option<(f64, f64)>,
    pub last_end: Option<RequestEnd>,
    pub context_tokens: Option<i64>,
    pub context_window: Option<i64>,
    /// the replies' share of context_tokens (the rest is the prompt), where the engine reports the two apart
    pub context_replies: Option<i64>,
}

/// `_num`: a finite number (never a bool), else None.
fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

/// Decode tok/s of one finished request; None for no rate or fewer than MIN_DECODE_TOKENS generated.
pub fn decode_rate(req: &Value) -> Option<f64> {
    let v = num(req.get("decode_tok_s")).filter(|v| *v > 0.0)?;
    let n = num(req.get("engine_generated")).or_else(|| num(req.get("output_tokens")));
    if n.is_some_and(|n| n < MIN_DECODE_TOKENS) {
        return None;
    }
    Some(v)
}

/// Prompt-reading tok/s: tokens read / prompt seconds; None when the timing is missing/tiny or too few were read.
pub fn prompt_rate(req: &Value) -> Option<f64> {
    let ms = num(req.get("prompt_ms")).filter(|ms| *ms >= MIN_PROMPT_MS)?;
    let read = match num(req.get("prompt_read")) {
        Some(r) => r,
        None => num(req.get("prompt_total"))? - num(req.get("reused")).filter(|r| *r != 0.0).unwrap_or(0.0),
    };
    if read < MIN_PROMPT_TOKENS {
        return None;
    }
    Some(read / (ms / 1000.0))
}

/// A request's identity across polls: its id, else "t<time>/<output_tokens>" (Python reprs); None = untrackable.
fn req_key(req: &Value) -> Option<String> {
    match req.get("id") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(Value::String(s)) => return Some(s.clone()),
        Some(other) => return Some(py_repr_value(other)),
    }
    let t = num(req.get("time"))?;
    let out = req.get("output_tokens").map_or("None".to_string(), py_repr_value);
    Some(format!("t{}/{out}", py_repr(t)))
}

/// (ends in a tool call, tool name) from one Strata phase string.
fn phase_tool(phase: Option<&str>) -> (bool, Option<String>) {
    let Some(p) = phase.filter(|p| p.starts_with(TOOL_WRITING) || *p == TOOL_DONE) else { return (false, None) };
    let name = p.split_once(':').map_or("", |(_, rest)| py_strip(rest));
    (true, (!name.is_empty()).then(|| name.to_string()))
}

/// Python's `str.strip()` (Unicode whitespace).
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// How a request ended, from GET /status `phase` / `tool`; a named `tool` wins over the name in the phase.
pub fn strata_request_end(phase: Option<&Value>, tool: Option<&Value>) -> RequestEnd {
    let (tool_call, name) = phase_tool(phase.and_then(Value::as_str));
    if !tool_call {
        return RequestEnd::default();
    }
    let tool = tool.and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
    RequestEnd { tool_call: true, tool: tool.or(name) }
}

fn strata_live(live: Option<&Value>) -> Option<LiveSample> {
    let live = live.filter(|l| l.is_object())?;
    let phase = text(live.get("phase"));
    let (in_tool_call, tool) = phase_tool(phase.as_deref());
    let tok_s = num(live.get("tok_s"));
    Some(LiveSample {
        state: text(live.get("state")),
        queued: num(live.get("queued")).filter(|q| *q != 0.0).map_or(0, |q| q as i64),
        phase,
        in_tool_call,
        tool,
        prompt_read: num(live.get("prompt_read")),
        prompt_total: num(live.get("prompt_total")),
        prompt_tokens: num(live.get("prompt_tokens")),
        generated: num(live.get("generated")),
        max_tokens: num(live.get("max_tokens")),
        decode_tps: tok_s.filter(|t| *t > 0.0),
        decode_tps_mean: num(live.get("tok_s_mean")),
        prompt_tps_mean: num(live.get("prefill_tok_s_mean")),
    })
}

/// The first value that is a whole, non-negative token count.
fn count(values: &[Option<&Value>]) -> Option<i64> {
    values.iter().find_map(|v| num(*v).filter(|n| *n >= 0.0)).map(|n| n as i64)
}

/// Prompt tokens actually read: `prompt_read`, else the whole prompt minus the reused prefix.
fn prompt_read(req: &Value) -> Option<i64> {
    if let Some(r) = count(&[req.get("prompt_read")]) {
        return Some(r);
    }
    let total = count(&[req.get("prompt_total")])?;
    Some(0.max(total.saturating_sub(count(&[req.get("reused")]).unwrap_or(0))))
}

/// An ESTIMATE of the context the engine holds: the largest prompt + output of the running request and of the
/// requests that finished within CONTEXT_RECENT_S of the newest finished one (without times: the first listed).
pub fn context_used(live: Option<&Value>, reqs: Option<&Value>) -> Option<i64> {
    context_parts(live, reqs).map(|(prompt, replies)| prompt.saturating_add(replies))
}

/// context_used split into (prompt, replies): the prompt and the generated tokens of the request it picks (a
/// request's output, a running one's tokens generated so far).
pub fn context_parts(live: Option<&Value>, reqs: Option<&Value>) -> Option<(i64, i64)> {
    let mut best: Option<(i64, i64)> = None;
    if let Some(live) = live.filter(|l| l.is_object())
        && matches!(live.get("state").and_then(Value::as_str), Some("reading" | "generating"))
        && let Some(n) = count(&[live.get("prompt_tokens"), live.get("prompt_total")])
    {
        best = Some((n, count(&[live.get("generated")]).unwrap_or(0)));
    }
    let done: Vec<&Value> = reqs.and_then(Value::as_array).map_or(vec![], |a| a.iter().filter(|r| r.is_object()).collect());
    let newest = done.iter().filter_map(|r| num(r.get("time"))).fold(None, |m: Option<f64>, t| {
        Some(match m {
            Some(m) if m >= t => m,
            _ => t,
        })
    });
    for (i, req) in done.iter().enumerate() {
        let t = num(req.get("time"));
        let recent = match newest {
            Some(nw) => t.is_some_and(|t| nw - t <= CONTEXT_RECENT_S),
            None => i == 0,
        };
        if let (true, Some(n)) = (recent, count(&[req.get("prompt_tokens"), req.get("prompt_total")])) {
            let out = count(&[req.get("engine_generated"), req.get("output_tokens")]).unwrap_or(0);
            let sum = |p: (i64, i64)| p.0.saturating_add(p.1);
            if best.is_none_or(|b| sum((n, out)) > sum(b)) {
                best = Some((n, out));
            }
        }
    }
    best
}

/// One Strata GET /metrics document -> MetricsSample (None for a non-object). Never fails on junk. A `_last_end`
/// object ({"phase", "tool"} from GET /status) becomes `last_end`.
pub fn strata_sample(doc: &Value) -> Option<MetricsSample> {
    if !doc.is_object() {
        return None;
    }
    let engine = doc.get("engine").filter(|e| e.is_object());
    let reqs = doc.get("requests");
    let mut requests = Vec::new();
    for req in reqs.and_then(Value::as_array).into_iter().flatten().filter(|r| r.is_object()) {
        let Some(key) = req_key(req) else { continue };
        requests.push(RequestSample {
            key,
            time: num(req.get("time")),
            decode_tps: decode_rate(req),
            prompt_tps: prompt_rate(req),
            prompt_tokens: prompt_read(req),
            generated_tokens: count(&[req.get("engine_generated"), req.get("output_tokens")]),
            first_token_s: num(req.get("first_engine_token_s")).filter(|s| *s >= 0.0),
        });
    }
    let hw = doc.get("hardware").filter(|h| h.is_object());
    let used = hw.and_then(|h| num(h.get("gpu_mem_used")));
    let total = hw.and_then(|h| num(h.get("gpu_mem_total")));
    let vram_mb = match (used, total) {
        (Some(u), Some(t)) if t != 0.0 && t > 0.0 => Some((u / MB, t / MB)),
        _ => None,
    };
    let end = doc.get("_last_end").filter(|e| e.is_object());
    Some(MetricsSample {
        model: engine.and_then(|e| text(e.get("model"))),
        requests,
        live: strata_live(doc.get("live")),
        clock: num(doc.get("time")),
        vram_mb,
        last_end: end.map(|e| strata_request_end(e.get("phase"), e.get("tool"))),
        context_tokens: context_used(doc.get("live"), reqs),
        context_window: engine.and_then(|e| count(&[e.get("max_context")])),
        context_replies: context_parts(doc.get("live"), reqs).map(|p| p.1),
    })
}

/// Whether the context indicator may be shown: only while serving ("ACTIVE") and the latest poll answered.
pub fn context_visible(state: Option<&str>, metrics_fails: u32) -> bool {
    state == Some("ACTIVE") && metrics_fails == 0
}

// ------------------------------------------------------------------------------------------------ neutral store
/// What the model is doing right now, for the status line (MetricsStore.activity()).
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    /// "reading" | "generating" | "queued"
    pub kind: &'static str,
    pub queued: i64,
    pub frac: Option<f64>,
    pub read: Option<f64>,
    pub total: Option<f64>,
    pub tokens: Option<f64>,
    pub rate: Option<f64>,
    pub phase: Option<String>,
    pub tool_call: bool,
    pub tool: Option<String>,
}

/// Accumulated per-request speeds + the live values of the latest poll (metrics_store.MetricsStore). UI thread only.
#[derive(Debug, Clone, Default)]
pub struct MetricsStore {
    max_requests: usize,
    /// ((time or -inf, key), decode, prompt, seconds to the first token), oldest -> newest
    reqs: Vec<(f64, String, Option<f64>, Option<f64>, Option<f64>)>,
    pub live_state: Option<String>,
    pub live: Option<LiveSample>,
    pub live_decode: Option<f64>,
    pub live_prompt: Option<f64>,
    pub model: Option<String>,
    pub hw_vram: Option<(f64, f64)>,
    pub context_tokens: Option<i64>,
    pub context_window: Option<i64>,
    pub context_replies: Option<i64>,
    pub polls: u64,
    read_prev: Option<(f64, f64, f64)>,
    read_seen: Option<(Option<f64>, Option<f64>)>,
    read_fresh: bool,
}

impl MetricsStore {
    pub fn new(max_requests: usize) -> Self {
        Self { max_requests: max_requests.max(1), ..Default::default() }
    }

    pub fn reset(&mut self) {
        self.reqs.clear();
        self.polls = 0;
        self.model = None;
        self.clear_live();
    }

    /// Forget what the latest poll said (a failed poll, the engine stopped).
    pub fn clear_live(&mut self) {
        self.context_tokens = None;
        self.context_window = None;
        self.context_replies = None;
        self.live_state = None;
        self.live = None;
        self.live_decode = None;
        self.live_prompt = None;
        self.hw_vram = None;
        self.read_prev = None;
        self.read_seen = None;
        self.read_fresh = false;
    }

    /// Merge one poll; returns how many new finished requests it added to the kept window. A different model resets
    /// the history first. `now`: the clock for the live reading rate (default: the sample's own clock).
    pub fn ingest(&mut self, sample: Option<&MetricsSample>, now: Option<f64>) -> usize {
        let Some(sample) = sample else { return 0 };
        if let Some(m) = &sample.model {
            if self.model.as_ref().is_some_and(|old| old != m) {
                self.reset();
            }
            self.model = Some(m.clone());
        }
        self.polls += 1;
        let mut new: Vec<String> = Vec::new();
        for r in &sample.requests {
            if r.key.is_empty() || self.reqs.iter().any(|x| x.1 == r.key) || new.contains(&r.key) {
                continue;
            }
            let t = r.time.filter(|t| t.is_finite()).unwrap_or(f64::NEG_INFINITY);
            self.reqs.push((t, r.key.clone(), r.decode_tps, r.prompt_tps, r.first_token_s));
            new.push(r.key.clone());
        }
        if !new.is_empty() {
            self.reqs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            if self.reqs.len() > self.max_requests {
                self.reqs.drain(..self.reqs.len() - self.max_requests);
            }
        }
        let added = new.iter().filter(|k| self.reqs.iter().any(|x| &x.1 == *k)).count();
        self.ingest_live(sample.live.as_ref(), now.or(sample.clock));
        self.hw_vram = sample.vram_mb.filter(|(u, t)| u.is_finite() && t.is_finite() && *t > 0.0);
        self.context_tokens = sample.context_tokens;
        self.context_window = sample.context_window;
        self.context_replies = sample.context_replies;
        added
    }

    fn ingest_live(&mut self, live: Option<&LiveSample>, clock: Option<f64>) {
        self.live_decode = None;
        self.live_prompt = None;
        let Some(live) = live else {
            self.live_state = None;
            self.read_prev = None;
            return;
        };
        let state = live.state.clone();
        self.live_state = state.clone();
        self.live = Some(LiveSample { tool: live.tool.clone().filter(|t| !t.is_empty()), ..live.clone() });
        if state.as_deref() == Some("generating") {
            let mut v = live.decode_tps;
            if v.is_none_or(|v| v <= 0.0) {
                v = live.decode_tps_mean;
            }
            self.live_decode = v.filter(|&v| v > 0.0);
        }
        if state.as_deref() != Some("reading") {
            self.read_prev = None;
            self.read_seen = None;
            self.read_fresh = false;
            return;
        }
        let (read, total) = (live.prompt_read, live.prompt_total);
        let seen = (read, total);
        if read.is_some() && self.read_seen.is_some_and(|s| s != seen) {
            self.read_fresh = true;
        }
        self.read_seen = Some(seen);
        let mut v = if self.read_fresh { live.prompt_tps_mean } else { None };
        let tot0 = total.unwrap_or(0.0);
        if v.is_none_or(|v| v <= 0.0) {
            if let (Some(read), Some(clock), Some(prev)) = (read, clock, self.read_prev) {
                if prev.2 == tot0 && clock - prev.0 > 0.2 && read > prev.1 {
                    v = Some((read - prev.1) / (clock - prev.0));
                }
            }
        }
        if let (Some(read), Some(clock)) = (read, clock) {
            if self.read_prev.is_none_or(|p| p.2 != tot0 || read != p.1) {
                self.read_prev = Some((clock, read, tot0));
            }
        }
        self.live_prompt = v.filter(|&v| v > 0.0);
    }

    /// What the model is doing right now, or None when idle / unknown.
    pub fn activity(&self) -> Option<Activity> {
        let lv = self.live.as_ref()?;
        let queued = lv.queued;
        let blank = |kind| Activity {
            kind,
            queued,
            frac: None,
            read: None,
            total: None,
            tokens: None,
            rate: None,
            phase: None,
            tool_call: false,
            tool: None,
        };
        match lv.state.as_deref() {
            Some("reading") => {
                let (read, total) = (lv.prompt_read, lv.prompt_total);
                let frac = match (read, total) {
                    (Some(r), Some(t)) if t != 0.0 => Some((r / t).clamp(0.0, 1.0)),
                    _ => None,
                };
                let (tokens, rate) = (lv.prompt_tokens, self.live_prompt);
                Some(Activity { frac, read, total, tokens, rate, ..blank("reading") })
            }
            Some("generating") => Some(Activity {
                tokens: lv.generated,
                rate: self.live_decode,
                phase: lv.phase.clone(),
                tool_call: lv.in_tool_call,
                tool: if lv.in_tool_call { lv.tool.clone() } else { None },
                ..blank("generating")
            }),
            Some("idle") if queued > 0 => Some(blank("queued")),
            _ => None,
        }
    }

    /// (context tokens held, window) for the indicator, or None.
    pub fn context_readout(&self) -> Option<(i64, i64)> {
        match (self.context_tokens, self.context_window) {
            (Some(u), Some(w)) if w > 0 => Some((u, w)),
            _ => None,
        }
    }

    /// The context readout's (prompt, replies), where the engine reports them apart (Strata); None otherwise.
    pub fn context_split(&self) -> Option<(i64, i64)> {
        let (used, _) = self.context_readout()?;
        let replies = self.context_replies?.clamp(0, used);
        Some((used - replies, replies))
    }

    pub fn len(&self) -> usize {
        self.reqs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.reqs.is_empty()
    }

    /// Decode tok/s per finished request, oldest -> newest.
    pub fn decode_series(&self) -> Vec<f64> {
        self.reqs.iter().filter_map(|r| r.2).collect()
    }

    /// Prompt-reading tok/s per finished request, oldest -> newest.
    pub fn prompt_series(&self) -> Vec<f64> {
        self.reqs.iter().filter_map(|r| r.3).collect()
    }

    /// Seconds to the first token per finished request, oldest -> newest.
    pub fn first_token_series(&self) -> Vec<f64> {
        self.reqs.iter().filter_map(|r| r.4).collect()
    }
}

/// "0.42 s", "3.1 s", "48 s", "2m 05s": a time to the first token.
pub fn fmt_wait(s: f64) -> String {
    if s < 0.995 {
        format!("{s:.2} s")
    } else if s < 9.95 {
        format!("{s:.1} s")
    } else if s < 59.5 {
        format!("{s:.0} s")
    } else {
        let n = s.round() as u64;
        format!("{}m {:02}s", n / 60, n % 60)
    }
}

/// Python's `f"{x:,.0f}"`.
pub fn fmt_thousands(x: f64) -> String {
    let s = format!("{:.0}", x.abs());
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if x.is_sign_negative() { format!("-{out}") } else { out }
}

/// (status-line summary, detail line, bar fraction) for one activity (main_view._activity_texts).
pub fn activity_texts(act: &Activity, model: &str) -> (String, String, Option<f64>) {
    let q = if act.queued != 0 { format!(" · {} queued", act.queued) } else { String::new() };
    let rate = act.rate.filter(|&r| r != 0.0);
    match act.kind {
        "reading" => {
            let summary = match (act.read, act.total.filter(|&t| t != 0.0)) {
                (Some(read), Some(total)) => format!(
                    "{:.0}% · {} / {}",
                    100.0 * act.frac.unwrap_or(0.0),
                    fmt_thousands(read),
                    fmt_thousands(total)
                ),
                _ => match act.tokens.filter(|&t| t != 0.0) {
                    Some(t) => format!("{} tokens", fmt_thousands(t)),
                    None => "prompt".into(),
                },
            };
            let detail = match rate {
                Some(r) => format!("{model} · reading {} tok/s", fmt_thousands(r)),
                None => model.to_string(),
            };
            (summary + &q, detail, Some(act.frac.unwrap_or(0.0)))
        }
        "generating" => {
            let mut parts = Vec::new();
            if let Some(t) = act.tokens {
                parts.push(format!("{} tokens", fmt_thousands(t)));
            }
            if let Some(r) = rate {
                parts.push(format!("{r:.1} tok/s"));
            }
            let summary = if parts.is_empty() { "…".to_string() } else { parts.join(" · ") };
            let detail = match act.phase.as_deref().filter(|p| !p.is_empty()) {
                Some(p) => format!("{model} · {p}"),
                None => model.to_string(),
            };
            (summary + &q, detail, None)
        }
        _ => (format!("{} waiting", act.queued), model.to_string(), None),
    }
}

// ------------------------------------------------------------------------------------------------ Strata poller
/// One Strata poll (metrics_store.StrataPoller): GET /metrics (all kept requests on a catch-up), and GET /status for
/// how a request ended when the finished-request counter grew while the (non-parallel) server is idle. `http` is the
/// supervisor's engine_http: 127.0.0.1:<port> only, the engine's headers only to a port that identified itself.
#[derive(Debug, Default)]
pub struct StrataPoller {
    done_n: Option<i64>,
    /// Basalt's server: its requests name the whole prompt `prompt_tokens` (see `name_prompt_total`), and GET /status
    /// is never asked how a request ended (its idle /status has dropped the phase, which would read as "no tool call"
    /// over the ending the live polls saw)
    basalt: bool,
}

impl StrataPoller {
    /// The reader for Basalt's server: Strata's /metrics document, the request's ending from the live polls only.
    pub fn basalt() -> Self {
        StrataPoller { done_n: None, basalt: true }
    }

    pub fn reset(&mut self) {
        self.done_n = None;
    }

    pub fn poll(&mut self, http: crate::engines::Http, catch_up: bool) -> Option<MetricsSample> {
        let path = if catch_up { "/metrics?requests=all" } else { "/metrics" };
        let r = http("GET", path, 1.5);
        if r.code != Some(200) || !r.json.is_object() {
            return None;
        }
        let mut data = r.json;
        if self.basalt {
            name_as_strata(&mut data);
        }
        let n = data.get("totals").and_then(|t| t.get("requests"));
        let n = n.filter(|v| v.is_i64() || v.is_u64()).and_then(Value::as_i64);
        let live = data.get("live").filter(|l| l.is_object());
        let parallel = live.and_then(|l| l.get("parallel")).is_some_and(truthy);
        let idle = live.and_then(|l| l.get("state")).and_then(Value::as_str) == Some("idle");
        let mut end = None;
        if let (Some(n), Some(prev)) = (n, self.done_n) {
            if n > prev && !parallel && idle && !self.basalt {
                let st = http("GET", "/status", 1.5);
                if st.code == Some(200) && st.json.is_object() && !st.json.get("busy").is_some_and(truthy) {
                    end = Some(strata_request_end(st.json.get("phase"), st.json.get("tool")));
                }
            }
        }
        if n.is_some() {
            self.done_n = n;
        }
        let mut sample = strata_sample(&data)?;
        if end.is_some() {
            sample.last_end = end;
        }
        Some(sample)
    }
}

/// Basalt's finished requests carry the whole prompt, the reused part included, as `prompt_tokens`
/// (serve/service_finish.py): Strata's `prompt_total`, which the prompt-reading speed needs; their `ttft_s` is Strata's
/// `first_engine_token_s`. One that is there stays.
fn name_as_strata(doc: &mut Value) {
    let reqs = doc.get_mut("requests").and_then(Value::as_array_mut);
    for req in reqs.into_iter().flatten().filter_map(Value::as_object_mut) {
        if let Some(n) = req.get("prompt_tokens").cloned() {
            req.entry("prompt_total").or_insert(n);
        }
        if let Some(s) = req.get("ttft_s").cloned() {
            req.entry("first_engine_token_s").or_insert(s);
        }
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A step that keeps failing is logged at WARNING at most once per `every_s` (metrics_worker._failed).
#[derive(Debug, Default)]
pub struct WarnLimiter {
    last: std::collections::HashMap<String, f64>,
}

impl WarnLimiter {
    /// True when this failure of `step` at monotonic `now` should be logged at WARNING.
    pub fn should_warn(&mut self, step: &str, now: f64, every_s: f64) -> bool {
        match self.last.get(step) {
            Some(&t) if now - t < every_s => false,
            _ => {
                self.last.insert(step.to_string(), now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(i: i64, extra: Value) -> Value {
        let mut r = json!({"id": format!("r{i:04}"), "time": 1000.0 + i as f64, "duration_s": 2.0, "finish": "stop",
            "prompt_tokens": 2000, "reused": 0, "output_tokens": 200, "prompt_total": 2000, "prompt_read": 2000,
            "prompt_ms": 500.0, "decode_ms": 2000.0, "decode_tok_s": 100.0 + i as f64});
        for (k, v) in extra.as_object().unwrap() {
            r[k] = v.clone();
        }
        r
    }

    /// Basalt's GET /metrics, with the fields its server writes (serve/service_status.py metrics(), run_state(); a
    /// finished request from serve/service_finish.py): Strata's parser reads its speeds, model and context.
    #[test]
    fn basalt_metrics_read_as_strata() {
        let d = json!({"engine": {"model": "NemoChonk-Nano-95B-A7B", "max_context": 32768, "version": "x"},
            "live": {"state": "generating", "prompt_tokens": 31, "generated": 120, "elapsed_s": 3.4, "tok_s": 34.9,
                     "phase": null, "prefill_tok_s_mean": 47.7, "load": null, "queued": 0,
                     "slots": {"total": 1, "active": 1, "queue_depth": 0}, "queue": [], "kv": null, "preempted": null},
            "requests": [{"id": "req-2", "time": 1766064548.0, "duration_s": 7.5, "finish": "stop",
                          "prompt_tokens": 3100, "reused": 1100, "output_tokens": 239, "prompt_ms": 500.0,
                          "ttft_s": 0.62,
                          "decode_tok_s": 34.9}],
            "best": {}, "started": 1766064530, "totals": {"since": 1766064530, "requests": 2},
            "hardware": {}, "history": {}});
        let http = |_: &str, _: &str, _: f64| crate::engines::HttpReply {
            code: Some(200), json: d.clone(), headers: Default::default() };
        let s = StrataPoller::basalt().poll(&http, true).unwrap();
        assert_eq!(s.model.as_deref(), Some("NemoChonk-Nano-95B-A7B"));
        assert_eq!(s.requests.len(), 1);
        assert_eq!(s.requests[0].decode_tps, Some(34.9));
        assert_eq!(s.requests[0].prompt_tps, Some(4000.0), "2000 tokens read (1100 of 3100 reused) in 0.5 s");
        assert_eq!(s.requests[0].prompt_tokens, Some(2000));
        assert_eq!(s.requests[0].first_token_s, Some(0.62));
        let strata = StrataPoller::default().poll(&http, true).unwrap();
        assert_eq!(strata.requests[0].prompt_tps, None, "Strata's reader takes its own field names only");
        let live = s.live.unwrap();
        assert_eq!((live.state.as_deref(), live.decode_tps), (Some("generating"), Some(34.9)));
        assert_eq!(s.context_window, Some(32768));
        // the context indicator: the larger of the running request (31 + 120) and the recent finished one (3100 + 239)
        assert_eq!((s.context_tokens, s.context_replies), (Some(3339), Some(239)));
        assert_eq!(s.vram_mb, None, "no GPU memory figures: none shown rather than a guess");
    }

    /// After a request that ended in a tool call, Basalt's idle /status has no phase: its reader never asks it, so
    /// no "no tool call" ending overrides what the live polls saw. Strata's reader still asks.
    #[test]
    fn basalt_reader_never_asks_status_for_the_ending() {
        use std::cell::RefCell;
        let polls = |p: &mut StrataPoller| {
            let n = RefCell::new(0_i64);
            let asked = RefCell::new(Vec::new());
            let http = |m: &str, path: &str, _t: f64| {
                asked.borrow_mut().push(format!("{m} {path}"));
                let body = if path.starts_with("/status") {
                    json!({"busy": false, "phase": null})
                } else {
                    json!({"engine": {"model": "m"}, "totals": {"requests": *n.borrow()},
                           "live": {"state": "idle", "queued": 0}, "requests": []})
                };
                crate::engines::HttpReply { code: Some(200), json: body, headers: Default::default() }
            };
            let first = p.poll(&http, true).unwrap();
            *n.borrow_mut() = 1; // a request finished
            let second = p.poll(&http, false).unwrap();
            (first.last_end, second.last_end, asked.into_inner())
        };
        let (_, end, asked) = polls(&mut StrataPoller::basalt());
        assert_eq!(end, None, "the live polls' ending stands");
        assert!(!asked.iter().any(|a| a.starts_with("GET /status")), "{asked:?}");
        let (_, end, asked) = polls(&mut StrataPoller::default());
        assert_eq!(end, Some(RequestEnd::default()), "Strata unchanged: /status says how it ended");
        assert!(asked.iter().any(|a| a == "GET /status"));
    }

    #[test]
    fn mapping() {
        let d = json!({"engine": {"model": "m", "max_context": 1048576}, "time": 1234.5,
            "hardware": {"gpu_mem_used": 8192.0 * MB, "gpu_mem_total": 16384.0 * MB},
            "live": {"state": "generating", "queued": 2, "phase": "thinking", "tok_s": 0, "tok_s_mean": 88.0},
            "requests": [{"time": 77.0, "output_tokens": 50}, req(2, json!({})), req(1, json!({})), 5, {"id": ""}]});
        let s = strata_sample(&d).unwrap();
        let keys: Vec<&str> = s.requests.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["t77.0/50", "r0002", "r0001"]);
        assert_eq!((s.model.as_deref(), s.clock, s.vram_mb), (Some("m"), Some(1234.5), Some((8192.0, 16384.0))));
        assert_eq!(s.requests[2].decode_tps, Some(101.0));
        assert_eq!(s.requests[2].prompt_tps, Some(4000.0));
        let lv = s.live.unwrap();
        assert_eq!((lv.queued, lv.decode_tps, lv.decode_tps_mean), (2, None, Some(88.0)));
        assert_eq!(strata_sample(&json!([1])), None);
    }

    #[test]
    fn seconds_to_the_first_token() {
        let doc = json!({"engine": {"model": "m"}, "requests": [
            req(5, json!({"first_engine_token_s": 3.25})),
            req(4, json!({"first_engine_token_s": null})), // cancelled before its first token
            req(3, json!({})),                             // an older engine: unknown, not guessed from prompt_ms
            req(2, json!({"first_engine_token_s": -1.0})),
            req(1, json!({"first_engine_token_s": 0.4}))]});
        let mut store = MetricsStore::new(30);
        store.ingest(strata_sample(&doc).as_ref(), None);
        assert_eq!(store.first_token_series(), [0.4, 3.25], "oldest first, the unknown ones left out");
        assert_eq!(store.decode_series().len(), 5);
        let text: Vec<String> = [0.0, 0.42, 0.996, 3.14, 9.96, 48.2, 59.6, 125.0].map(fmt_wait).into();
        assert_eq!(text, ["0.00 s", "0.42 s", "1.0 s", "3.1 s", "10 s", "48 s", "1m 00s", "2m 05s"]);
    }

    #[test]
    fn tool_calls_and_rates() {
        let end = |p: Value, t: Value| strata_request_end(Some(&p), Some(&t));
        assert_eq!(end(json!("writing a tool call: web_search"), json!(null)),
                   RequestEnd { tool_call: true, tool: Some("web_search".into()) });
        assert_eq!(end(json!("tool call complete"), json!("x")), RequestEnd { tool_call: true, tool: Some("x".into()) });
        assert_eq!(end(json!("answering"), json!("x")), RequestEnd::default());
        assert_eq!(decode_rate(&json!({"decode_tok_s": 900.0, "output_tokens": 3})), None);
        assert_eq!(decode_rate(&json!({"decode_tok_s": 90.0})), Some(90.0));
        assert_eq!(prompt_rate(&json!({"prompt_ms": 1000.0, "prompt_total": 1000, "reused": 900})), None);
        assert_eq!(prompt_rate(&json!({"prompt_ms": 1000.0, "prompt_total": 1000, "reused": 500})), Some(500.0));
    }

    #[test]
    fn context_estimate() {
        let live_busy = json!({"state": "generating", "prompt_tokens": 3000, "generated": 50});
        assert_eq!(context_used(Some(&live_busy), Some(&json!([]))), Some(3050));
        let reqs = json!([{"time": 1000.0, "prompt_tokens": 2000, "output_tokens": 12},
                          {"time": 990.0, "prompt_tokens": 490000, "output_tokens": 900},
                          {"time": 800.0, "prompt_tokens": 900000, "output_tokens": 1}]);
        assert_eq!(context_used(Some(&json!({"state": "idle"})), Some(&reqs)), Some(490900));
        let untimed = json!([{"prompt_tokens": 9000}, {"prompt_tokens": 90000}]);
        assert_eq!(context_used(None, Some(&untimed)), Some(9000));
        assert_eq!(context_used(Some(&json!("x")), Some(&json!({}))), None);
        // the split: the prompt and the replies of the request picked (the largest recent one)
        assert_eq!(context_parts(Some(&live_busy), Some(&json!([]))), Some((3000, 50)));
        assert_eq!(context_parts(Some(&json!({"state": "idle"})), Some(&reqs)), Some((490000, 900)));
        assert_eq!(context_parts(None, Some(&untimed)), Some((9000, 0)));
        assert!(context_visible(Some("ACTIVE"), 0) && !context_visible(Some("ACTIVE"), 1) && !context_visible(None, 0));
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;
    use serde_json::json;

    pub fn sample_json(s: &Option<MetricsSample>) -> Value {
        let Some(s) = s else { return Value::Null };
        let reqs: Vec<Value> = s.requests.iter()
            .map(|r| json!([r.key, r.time, r.decode_tps, r.prompt_tps, r.prompt_tokens, r.generated_tokens]))
            .collect();
        let live = s.live.as_ref().map(|l| json!([l.state, l.queued, l.phase, l.in_tool_call, l.tool, l.prompt_read,
            l.prompt_total, l.prompt_tokens, l.generated, l.max_tokens, l.decode_tps, l.decode_tps_mean,
            l.prompt_tps_mean]));
        let end = s.last_end.as_ref().map(|e| json!([e.tool_call, e.tool]));
        json!([s.model, reqs, live, s.clock, s.vram_mb.map(|(u, t)| json!([u, t])), end, s.context_tokens,
               s.context_window])
    }

    #[test]
    fn parity_with_python() {
        let g = load("metrics_store");
        for c in g["sample"].as_array().unwrap() {
            assert_eq!(sample_json(&strata_sample(&c["doc"])), c["out"], "doc {}", c["doc"]);
        }
        for c in g["end"].as_array().unwrap() {
            let e = strata_request_end(c["phase"].as_array().and_then(|a| a.first()), c["tool"].as_array().and_then(|a| a.first()));
            assert_eq!(json!([e.tool_call, e.tool]), c["out"], "end {c}");
        }
        for c in g["visible"].as_array().unwrap() {
            assert_eq!(json!(context_visible(c[0].as_str(), c[1].as_u64().unwrap() as u32)), c[2]);
        }
    }

    #[test]
    fn golden_store_poller_and_texts() {
        // MetricsStore + StrataPoller + main_view._activity_texts on seeded random poll sequences (Python)
        use crate::engines::HttpReply;
        let g = crate::golden::load("metrics_live");
        let close = |a: &Value, b: Option<f64>| match (a.as_f64(), b) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
            (None, None) => a.is_null(),
            _ => false,
        };
        let mut n = 0;
        for run in g["runs"].as_array().unwrap() {
            let mut store = MetricsStore::new(MAX_REQUESTS);
            let mut poller = StrataPoller::default();
            for st in run.as_array().unwrap() {
                let doc = st["doc"].clone();
                let status = st["status"].clone();
                let catch_up = st["catch_up"].as_bool().unwrap();
                let status_asked = std::cell::Cell::new(false);
                let http = |_m: &str, path: &str, _t: f64| -> HttpReply {
                    if path.starts_with("/metrics") {
                        assert_eq!(path == "/metrics?requests=all", catch_up);
                        return HttpReply { code: Some(200), json: doc.clone(), ..Default::default() };
                    }
                    assert_eq!(path, "/status");
                    status_asked.set(true);
                    assert!(status != "none", "Python did not ask /status here");
                    match &status {
                        Value::Null => HttpReply::default(),
                        s => HttpReply { code: Some(200), json: s.clone(), ..Default::default() },
                    }
                };
                let sample = poller.poll(&http, catch_up);
                assert_eq!(status_asked.get(), st["status"] != "none", "status asked: {st}");
                let end = sample.as_ref().and_then(|s| s.last_end.clone()).map(|e| json!([e.tool_call, e.tool]));
                assert_eq!(end.unwrap_or(Value::Null), st["last_end"], "{}", st["doc"]);
                let added = store.ingest(sample.as_ref(), None);
                assert_eq!(added as u64, st["added"].as_u64().unwrap(), "added: {}", st["doc"]);
                assert_eq!(store.len() as u64, st["len"].as_u64().unwrap());
                let series = |v: &Value, got: Vec<f64>| {
                    let want = v.as_array().unwrap();
                    want.len() == got.len() && want.iter().zip(&got).all(|(a, b)| close(a, Some(*b)))
                };
                assert!(series(&st["decode"], store.decode_series()), "decode {}", st["decode"]);
                assert!(series(&st["prompt"], store.prompt_series()), "prompt {}", st["prompt"]);
                assert!(close(&st["live_decode"], store.live_decode), "live_decode {}", st["live_decode"]);
                assert!(close(&st["live_prompt"], store.live_prompt), "live_prompt {}", st["live_prompt"]);
                assert_eq!(store.context_readout().map(|(a, b)| json!([a, b])).unwrap_or(Value::Null), st["context"]);
                assert_eq!(store.model.as_deref(), st["model"].as_str());
                let act = store.activity();
                let got = act.as_ref().map(|a| json!([a.kind, a.queued, a.frac, a.rate]));
                let want = &st["activity"];
                match (&got, want.as_array()) {
                    (Some(g), Some(w)) => {
                        assert_eq!(g[0], w[0]);
                        assert_eq!(g[1], w[1]);
                        assert!(close(&w[2], g[2].as_f64()) && close(&w[3], g[3].as_f64()), "{g} vs {w:?}");
                    }
                    (None, None) => {}
                    _ => panic!("activity {got:?} vs {want}"),
                }
                let texts = act.map(|a| {
                    let (s, d, f) = activity_texts(&a, "Model");
                    json!([s, d, f])
                });
                match (texts, st["texts"].as_array()) {
                    (Some(t), Some(w)) => {
                        assert_eq!((&t[0], &t[1]), (&w[0], &w[1]), "texts");
                        assert!(close(&w[2], t[2].as_f64()));
                    }
                    (None, None) => {}
                    (t, _) => panic!("texts {t:?} vs {}", st["texts"]),
                }
                n += 1;
            }
        }
        for c in g["thousands"].as_array().unwrap() {
            assert_eq!(fmt_thousands(c[0].as_f64().unwrap()), c[1].as_str().unwrap(), "{c}");
        }
        assert!(n > 300, "{n}");
    }

    #[test]
    fn warn_limiter_once_per_period() {
        let mut w = WarnLimiter::default();
        assert!(w.should_warn("poll", 0.0, 60.0) && !w.should_warn("poll", 59.0, 60.0));
        assert!(w.should_warn("fit", 1.0, 60.0), "each step has its own period");
        assert!(w.should_warn("poll", 60.0, 60.0));
    }

}
