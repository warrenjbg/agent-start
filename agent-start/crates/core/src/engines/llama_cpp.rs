//! llama.cpp's llama-server as an engine (`engines/llama_cpp.py`): the identity half (the stop path and the sweep
//! protection) and plan_launch, which checks the command as typed and starts it unchanged. The GPU fit pre-check
//! (llama-fit-params) is not ported: a start runs without it.
//!
//! Other apps ship their own llama-server.exe and it answers /health the same way: the probe only says "a
//! llama-server is ready", never "the user's own one" (probe_proves_identity = false). A stop or an adopt needs the
//! process this app started, or verified_by_process: the configured exe on the configured port.

use serde_json::Value;

use super::{
    Engine, Host, Http, LaunchError, LaunchPlan, ProcFacts, ServiceState, abspath, dir_prefix, path_under, realpath,
    strip_quotes,
};
use crate::ntpath;
use crate::pyutil::py_strip;

pub const SERVER_EXE: &str = "llama-server.exe";
pub const SERVER_HEADER: &str = "llama.cpp";
pub const DEFAULT_PORT: u16 = 9931;
const HELPER_EXES: [&str; 1] = ["llama-connect.exe"];
const MODEL_FLAGS: [&str; 7] = ["-m", "--model", "-hf", "-hfr", "--hf-repo", "-dr", "--docker-repo"];
/// --host values that the app's 127.0.0.1 reaches
const REACHES_LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "0.0.0.0"];

/// An argv token as llama.cpp's parser sees it: in a `--` option, '_' means '-'.
fn flag(tok: &str) -> String {
    if tok.starts_with("--") { tok.replace('_', "-") } else { tok.to_string() }
}

/// The value after every occurrence of one of `names` (None: the option is the last token).
fn values<'a>(args: &'a [String], names: &[&str]) -> Vec<Option<&'a str>> {
    let mut out = Vec::new();
    for (i, tok) in args.iter().enumerate() {
        if names.contains(&flag(tok).as_str()) {
            out.push(args.get(i + 1).map(String::as_str));
        }
    }
    out
}

/// A port number written plainly (1..65535), else None.
fn port_value(text: Option<&str>) -> Option<u16> {
    let t = py_strip(text?);
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = t.parse().ok()?;
    (1..=65535).contains(&n).then_some(n as u16)
}

/// The port the server binds, read from argv: the LAST `--port N` wins; `--port=N` is not a port.
pub fn effective_port(args: &[String]) -> Option<u16> {
    values(args, &["--port"]).last().and_then(|v| port_value(*v))
}

/// argv names a model (-m / -hf / -dr with a value): single-model mode, not a router.
pub fn has_model(args: &[String]) -> bool {
    values(args, &MODEL_FLAGS).iter().any(|v| v.is_some_and(|s| !py_strip(s).is_empty()))
}

fn base(path: &str) -> String {
    super::casefold(&ntpath::basename(strip_quotes(py_strip(path))))
}

/// Two paths name the same file (case, separators, `..` and links ignored).
fn same_file(h: &dyn Host, a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a.filter(|s| !s.is_empty()), b.filter(|s| !s.is_empty())) else { return false };
    let forms = |p: &str| {
        let p = strip_quotes(p);
        [ntpath::normcase(&abspath(h, p)), ntpath::normcase(&realpath(h, p))]
    };
    let (ca, cb) = (forms(a), forms(b));
    ca.iter().any(|x| cb.contains(x))
}

/// launch_cmd[0] when it is an absolute path to a file named llama-server.exe, else None.
pub fn configured_program(cfg: &Value) -> Option<String> {
    let first = cfg.get("launch_cmd")?.as_array()?.first()?;
    let raw = first.as_str().map_or_else(|| crate::pyutil::py_repr_value(first), str::to_string);
    let prog = strip_quotes(py_strip(&raw)).to_string();
    (base(&prog) == SERVER_EXE && ntpath::isabs(&prog)).then_some(prog)
}

/// `int(cfg.get("port"))` within 1..65535.
fn cfg_port(cfg: &Value) -> Option<u16> {
    let n: i64 = match cfg.get("port")? {
        Value::Bool(b) => i64::from(*b),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))?,
        Value::String(s) => super::py_int(s)?,
        _ => return None,
    };
    (1..=65535).contains(&n).then_some(n as u16)
}

pub struct LlamaCppEngine;

impl Engine for LlamaCppEngine {
    fn id(&self) -> &'static str {
        "llama_cpp"
    }
    fn name(&self) -> &'static str {
        "llama.cpp"
    }
    /// llama-server cannot tell a tool call from an answer (it ends with the client's response): wait longer.
    fn idle_grace_s(&self) -> Option<f64> {
        Some(60.0)
    }
    fn default_port(&self) -> u16 {
        DEFAULT_PORT
    }
    fn log_prefix(&self) -> &'static str {
        "llama"
    }
    fn probe_proves_identity(&self) -> bool {
        false
    }
    fn unverified_text(&self) -> String {
        "not the configured llama-server".into()
    }

    fn is_server_process(&self, name: Option<&str>, cmdline: Option<&[String]>) -> bool {
        if super::casefold(py_strip(name.unwrap_or(""))) != SERVER_EXE {
            return false;
        }
        has_model(cmdline.unwrap_or(&[]).get(1..).unwrap_or(&[]))
    }

    fn verified_by_process(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let (Some(prog), Some(port)) = (configured_program(cfg), cfg_port(cfg)) else { return false };
        let (Some(name), Some(exe), Some(cmd)) = (proc.name.as_deref(), proc.exe.as_deref(), proc.cmdline.as_deref())
        else {
            return false;
        };
        self.is_server_process(Some(name), Some(cmd))
            && same_file(h, Some(exe), Some(&prog))
            && effective_port(cmd.get(1..).unwrap_or(&[])) == Some(port)
    }

    fn claims_port(&self, cmdline: &[String], port: u16, _cfg: &Value, _h: &dyn Host) -> bool {
        effective_port(cmdline.get(1..).unwrap_or(&[])) == Some(port)
    }

    fn probe(&self, http: Http, timeout: f64) -> ServiceState {
        let r = http("GET", "/health", timeout);
        if r.code.is_none() {
            return super::NO_ANSWER;
        }
        if py_strip(r.header("server")) == SERVER_HEADER {
            if r.code == Some(200) && r.json.get("status").and_then(Value::as_str) == Some("ok") && r.json.is_object() {
                return ServiceState { answered: true, is_engine: true, loaded: Some(true), model: None };
            }
            if let Some(err) = r.json.get("error").filter(|e| e.is_object()) {
                let msg = match err.get("message") {
                    Some(Value::String(s)) => s.to_lowercase(),
                    Some(Value::Null) | None => String::new(),
                    Some(v) => crate::pyutil::py_repr_value(v).to_lowercase(),
                };
                if r.code == Some(503)
                    && (msg.starts_with("loading model")
                        || err.get("type").and_then(Value::as_str) == Some("unavailable_error"))
                {
                    return ServiceState { answered: true, is_engine: true, loaded: Some(false), model: None };
                }
            }
        }
        ServiceState { answered: true, is_engine: false, loaded: None, model: None }
    }

    /// The command as the user typed it (Settings), checked: the program is an existing llama-server.exe given with
    /// its full path, one plain `--port N` matching config.json's port, a model (-m file that exists, or -hf / -dr),
    /// a --host that includes loopback, no --api-prefix. Nothing is added or changed; the message says what to fix.
    fn plan_launch(&self, cfg: &Value, h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        let err = |m: String| Err(LaunchError(m));
        let cmd = super::cfg_list(cfg, "launch_cmd");
        if cmd.is_empty() || py_strip(&cmd[0]).is_empty() {
            return err("No llama-server chosen yet · open Settings (gear) and choose llama-server.exe".into());
        }
        let prog = strip_quotes(py_strip(&cmd[0])).to_string();
        if base(&prog) != SERVER_EXE {
            let b = ntpath::basename(&prog);
            return err(format!("The program must be llama-server.exe, not {}", if b.is_empty() { &prog } else { &b }));
        }
        if !ntpath::isabs(&prog) {
            return err("Choose llama-server.exe with its full path (Browse…)".into());
        }
        if !h.is_file(&prog) {
            return err(format!("llama-server.exe not found: {prog}"));
        }
        let args = &cmd[1..];
        let mut cwd = super::cfg_str(cfg, "launch_cwd");
        if cwd.is_empty() || !h.is_dir(&cwd) {
            cwd = ntpath::dirname(&prog);
        }

        if args.iter().any(|a| flag(a).starts_with("--port=")) {
            return err("Write the port as --port 9931 · llama-server does not accept --port=9931".into());
        }
        let ports = values(args, &["--port"]);
        if ports.is_empty() {
            return err(format!("Add --port {DEFAULT_PORT} to the arguments · Agent Start needs a fixed port"));
        }
        if ports.len() > 1 {
            return err("--port is given more than once · keep one".into());
        }
        let Some(port) = port_value(ports[0]) else {
            return err("--port needs a number from 1 to 65535 after it".into());
        };
        if let Some(want) = cfg_port(cfg)
            && want != port
        {
            return err(format!(
                "--port {port} does not match the port in config.json ({want}) · save the command again in Settings"
            ));
        }

        if !has_model(args) {
            if !values(args, &MODEL_FLAGS).is_empty() {
                return err("-m needs a model file after it".into());
            }
            return err("Add a model: -m <file.gguf> or -hf <user>/<model> · router mode (no model) is not supported"
                .into());
        }
        for v in values(args, &["-m", "--model"]) {
            let Some(v) = v.filter(|v| !py_strip(v).is_empty()) else {
                return err("-m needs a model file after it".into());
            };
            let path = strip_quotes(py_strip(v));
            let full = if ntpath::isabs(path) { path.to_string() } else { ntpath::join(&cwd, path) };
            if !h.is_file(&full) {
                return err(format!("Model file not found: {path}"));
            }
        }

        for v in values(args, &["--host"]) {
            let reaches = v.unwrap_or("").split(',').map(|x| super::casefold(py_strip(x))).any(|x| {
                !x.is_empty() && REACHES_LOOPBACK.contains(&x.as_str())
            });
            if !reaches {
                return err("Agent Start reaches the server on 127.0.0.1 · use --host 127.0.0.1 or leave --host out"
                    .into());
            }
        }
        if !values(args, &["--api-prefix"]).is_empty() {
            return err("Remove --api-prefix · Agent Start checks the server at /health".into());
        }
        let mut out = vec![prog];
        out.extend(args.iter().cloned());
        Ok(LaunchPlan { cmd: out, cwd, env: Vec::new() })
    }

    fn protects_process(&self, cmdline: Option<&[String]>, exe: Option<&str>, cfg: &Value, h: &dyn Host) -> bool {
        if base(exe.unwrap_or("")) == SERVER_EXE {
            return true;
        }
        if cmdline.and_then(<[String]>::first).is_some_and(|f| base(f) == SERVER_EXE) {
            return true;
        }
        let Some(prog) = configured_program(cfg) else { return false };
        let Some(exe) = exe.filter(|e| !e.is_empty()) else { return false };
        let folder = ntpath::dirname(&prog);
        if ntpath::splitdrive(&folder).1.trim_matches(['\\', '/']).is_empty() {
            return same_file(h, Some(exe), Some(&prog)); // a drive root: only the program itself
        }
        path_under(h, Some(exe), &dir_prefix(h, &folder))
    }

    fn owns_child(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let Some(prog) = configured_program(cfg) else { return false };
        let Some(exe) = proc.exe.as_deref().filter(|e| !e.is_empty()) else { return false };
        if !HELPER_EXES.contains(&base(exe).as_str()) {
            return false;
        }
        same_file(h, Some(&ntpath::dirname(exe)), Some(&ntpath::dirname(&prog)))
    }

    fn fetch_model_id(&self, http: Http, state: &ServiceState) -> Option<String> {
        let r = http("GET", "/v1/models", 2.0);
        let mut found = state.model.clone();
        if r.code == Some(200) {
            let id = r.json.get("data").and_then(|d| d.get(0)).and_then(|m| m.get("id")).and_then(Value::as_str);
            if let Some(id) = id {
                if !id.is_empty() {
                    found = Some(id.to_string());
                }
            }
        }
        found.filter(|f| !f.is_empty()).map(|f| model_label(&f))
    }

    fn is_configured(&self, cfg: &Value) -> bool {
        configured_program(cfg).is_some()
    }

    fn request_headers(&self, cfg: &Value) -> Vec<(String, String)> {
        let Some(key) = cfg.get("api_key").and_then(Value::as_str) else { return Vec::new() };
        let key = py_strip(key);
        if key.is_empty() || key.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
            return Vec::new(); // never build a header that splits into two
        }
        vec![("Authorization".into(), format!("Bearer {key}"))]
    }
}

/// A model named after its file path is shown by its file name without .gguf.
pub fn model_label(model_id: &str) -> String {
    let text = py_strip(model_id);
    if text.to_lowercase().ends_with(".gguf") {
        let last = text.rsplit(['\\', '/']).next().unwrap_or("");
        let cut: String = last.chars().take(last.chars().count().saturating_sub(5)).collect();
        if !cut.is_empty() {
            return cut;
        }
        return model_id.to_string();
    }
    if text.is_empty() { model_id.to_string() } else { text.to_string() }
}
