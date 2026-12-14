//! The parsing half of `metrics_store.py`: one Strata `GET /metrics` JSON document -> a `MetricsSample`, the
//! per-request speed cleaning (`decode_rate`, `prompt_rate`), how a request ended, and the context estimate.
//! (`MetricsStore`, the accumulating store, and the HTTP fetchers are not ported yet.) Token counts are i64: a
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
    let mut best: Option<i64> = None;
    if let Some(live) = live.filter(|l| l.is_object())
        && matches!(live.get("state").and_then(Value::as_str), Some("reading" | "generating"))
        && let Some(n) = count(&[live.get("prompt_tokens"), live.get("prompt_total")])
    {
        best = Some(n.saturating_add(count(&[live.get("generated")]).unwrap_or(0)));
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
        if let (true, Some(mut n)) = (recent, count(&[req.get("prompt_tokens"), req.get("prompt_total")])) {
            n = n.saturating_add(count(&[req.get("engine_generated"), req.get("output_tokens")]).unwrap_or(0));
            best = Some(best.map_or(n, |b| b.max(n)));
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
    })
}

/// Whether the context indicator may be shown: only while serving ("ACTIVE") and the latest poll answered.
pub fn context_visible(state: Option<&str>, metrics_fails: u32) -> bool {
    state == Some("ACTIVE") && metrics_fails == 0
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
}
