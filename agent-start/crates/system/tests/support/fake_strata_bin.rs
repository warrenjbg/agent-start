//! Tiny fake Strata HTTP server for `crates/system/tests/e2e_fake_strata.rs`.
//!
//! Copied to `<temp>\python-fake.exe` and invoked with `<temp>\strata\serve\server.py` as its first positional
//! argument so it satisfies `StrataEngine`'s strict process-identity rules without requiring a Python interpreter.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const GPU_TOTAL: u64 = 16 * 1024 * 1024 * 1024;

struct State {
    model: String,
    loaded: bool,
    history: Vec<Value>,
    requests: u64,
    prompt_tokens: u64,
    reused: u64,
    output_tokens: u64,
    prompt_ms: f64,
    decode_ms: f64,
}

impl State {
    fn new(model: String) -> Self {
        Self {
            model,
            loaded: false,
            history: Vec::new(),
            requests: 0,
            prompt_tokens: 0,
            reused: 0,
            output_tokens: 0,
            prompt_ms: 0.0,
            decode_ms: 0.0,
        }
    }

    fn finish_request(&mut self) {
        let i = self.history.len() as u64;
        let cache_hit = i % 4 == 3;
        let prompt_total = 1800 + 350 * (i % 7);
        let prompt_read = if cache_hit { 12 } else { prompt_total - 200 * (i % 3) };
        let prompt_ms = if cache_hit {
            9.0
        } else {
            ((prompt_read as f64 / (3400.0 + 60.0 * (i % 5) as f64) * 1000.0) * 10.0).round() / 10.0
        };
        let generated = if i % 9 == 8 { 0 } else { 120 + 40 * (i % 6) };
        let decode_tok_s =
            (generated >= 2).then(|| ((92.0 + 3.5 * ((i * 7) % 6) as f64) * 10.0).round() / 10.0);
        let decode_ms = decode_tok_s.map(|s| ((generated as f64 / s * 1000.0) * 10.0).round() / 10.0);
        let now = now_unix();
        let rec = json!({
            "id": format!("req{i:09}"),
            "projection": Value::Null,
            "time": now - 1.0,
            "duration_s": 2.4,
            "finish": "stop",
            "prompt_tokens": prompt_total,
            "reused": prompt_total - prompt_read,
            "output_tokens": generated,
            "first_engine_token_s": 0.4,
            "prompt_total": prompt_total,
            "prompt_read": prompt_read,
            "reasoning_recoveries": 0,
            "reasoning_repeat_coverage": 0.0,
            "engine_generated": generated,
            "prompt_ms": prompt_ms,
            "decode_ms": decode_ms,
            "decode_tok_s": decode_tok_s,
            "hit_rate": 0.93,
            "pcie_share": 0.5,
            "ram_blobs": 0,
            "file_blobs": 0,
            "file_mb": 0.0,
            "drafts_offered": Value::Null,
            "drafts_accepted": Value::Null,
        });
        self.history.push(rec);
        self.requests += 1;
        self.prompt_tokens += prompt_total;
        self.reused += prompt_total - prompt_read;
        self.output_tokens += generated;
        self.prompt_ms += prompt_ms;
        self.decode_ms += decode_ms.unwrap_or(0.0);
    }

    fn metrics_doc(&self, all_requests: bool) -> Value {
        let st = if self.loaded { "idle" } else { "unloaded" };
        let gpu_used: u64 = (if self.loaded { 11 } else { 2 }) * 1024 * 1024 * 1024 + 300 * 1024 * 1024;
        let mut reqs: Vec<Value> = self.history.iter().rev().cloned().collect();
        if !all_requests {
            reqs.truncate(12);
        }
        json!({
            "engine": {"model": self.model, "max_context": 262144, "images": true},
            "live": {
                "state": st, "queued": 0, "phase": Value::Null, "prompt_tokens": Value::Null,
                "prompt_read": Value::Null, "prompt_total": Value::Null, "generated": Value::Null,
                "max_tokens": Value::Null, "elapsed_s": Value::Null, "tok_s": Value::Null,
                "tok_s_mean": Value::Null, "prefill_tok_s_mean": Value::Null, "tok_s_window_s": Value::Null,
            },
            "requests": reqs,
            "conversation_cache": {},
            "requests_kept": self.history.len(),
            "totals": {
                "requests": self.requests,
                "prompt_tokens": self.prompt_tokens,
                "reused": self.reused,
                "output_tokens": self.output_tokens,
                "prompt_ms": self.prompt_ms,
                "decode_ms": self.decode_ms,
            },
            "hardware": {
                "gpu_util": 71,
                "gpu_mem_used": gpu_used,
                "gpu_mem_total": GPU_TOTAL,
                "gpu_temp": 61,
                "gpu_power": 212.0,
                "cpu": 23.5,
                "ram_used": 41u64 * 1024 * 1024 * 1024,
                "ram_total": 64u64 * 1024 * 1024 * 1024,
            },
            "hardware_static": {"gpu_name": "Fake RTX", "gpu_count": 1},
            "history": {},
            "time": now_unix(),
        })
    }
}

fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn send_json(stream: &mut TcpStream, code: u16, reason: &str, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&bytes);
}

fn handle(mut stream: TcpStream, state: Arc<Mutex<State>>, load_delay: f64) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut content_len: usize = 0;
    let mut content_type = String::new();
    let mut has_origin = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                content_len = v.parse().unwrap_or(0);
            } else if k == "content-type" {
                content_type = v.to_string();
            } else if k == "origin" && !v.is_empty() {
                has_origin = true;
            }
        }
    }
    if content_len > 0 && content_len <= 1024 * 1024 {
        let mut buf = vec![0u8; content_len];
        let _ = reader.read_exact(&mut buf);
    }

    match method {
        "GET" => match path {
            "/health" => {
                let s = state.lock().unwrap();
                send_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"status": "ok", "loaded": s.loaded, "model": s.model, "service": "strata"}),
                );
            }
            "/v1/models" => {
                let s = state.lock().unwrap();
                send_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"object": "list", "data": [{"id": s.model, "object": "model"}]}),
                );
            }
            "/metrics" => {
                let doc = state.lock().unwrap().metrics_doc(query.contains("requests=all"));
                send_json(&mut stream, 200, "OK", &doc);
            }
            "/_fake/add" => {
                let n = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("n="))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(200);
                let mut s = state.lock().unwrap();
                for _ in 0..n {
                    s.finish_request();
                }
                send_json(&mut stream, 200, "OK", &json!({"requests_kept": s.history.len()}));
            }
            _ => send_json(&mut stream, 404, "Not Found", &json!({"error": "not found"})),
        },
        "POST" => {
            if has_origin {
                send_json(&mut stream, 403, "Forbidden", &json!({"error": "origin not allowed"}));
                return;
            }
            let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if ct != "application/json" {
                send_json(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({"error": "content-type must be application/json"}),
                );
                return;
            }
            match path {
                "/unload" => {
                    state.lock().unwrap().loaded = false;
                    send_json(&mut stream, 200, "OK", &json!({"status": "unloaded"}));
                }
                "/load" => {
                    if load_delay > 0.0 {
                        std::thread::sleep(Duration::from_secs_f64(load_delay));
                    }
                    state.lock().unwrap().loaded = true;
                    send_json(&mut stream, 200, "OK", &json!({"status": "loaded"}));
                }
                _ => send_json(&mut stream, 404, "Not Found", &json!({"error": "not found"})),
            }
        }
        _ => send_json(&mut stream, 405, "Method Not Allowed", &json!({"error": "method not allowed"})),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut port: Option<u16> = None;
    let mut model = String::from("fake-model");
    let mut load_delay = 0.0f64;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse().ok();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model = args[i + 1].clone();
                i += 2;
            }
            "--load-delay" if i + 1 < args.len() => {
                load_delay = args[i + 1].parse().unwrap_or(0.0);
                i += 2;
            }
            _ => i += 1,
        }
    }
    let Some(port) = port else {
        eprintln!("fake_strata: --port is required");
        std::process::exit(2);
    };
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("fake strata: port {port} in use: {e}");
            std::process::exit(2);
        }
    };
    println!("fake strata listening on {port}");
    let state = Arc::new(Mutex::new(State::new(model)));
    let loader = state.clone();
    std::thread::spawn(move || {
        if load_delay > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(load_delay));
        }
        loader.lock().unwrap().loaded = true;
        println!("fake strata: model loaded");
    });
    for conn in listener.incoming().flatten() {
        let st = state.clone();
        std::thread::spawn(move || handle(conn, st, load_delay));
    }
}
