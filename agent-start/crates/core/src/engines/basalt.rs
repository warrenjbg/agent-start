//! Basalt as an engine (no Python counterpart). Read from the Basalt source (the NemoChonk fork at
//! D:\basalt-nano\basalt-nemochonk-nano; the official Basalt has the same serve command):
//!
//! - `basalt.exe serve PACK [flags]` (src/program/cli/serve.cpp) checks the PC, enters its install root (the folder
//!   above `bin`), then starts `<root>\.venv\...\python.exe -m serve.server --engine-bin <basalt.exe> ...` and WAITS
//!   for it. The child runs in a kill-on-close job (src/platform/process.cpp): when the root ends, the server and the
//!   engine it started end with it.
//! - GET /health (serve/handler.py): 503 `{"status":"starting","service":"basalt"}` before the model is registered,
//!   then 200 `{"status":"ok","service":"basalt","model":..,"loaded":bool,"loading":bool,..}`. Without `--lazy` the
//!   model loads at start.
//! - POST /unload releases the model: 200, or 409 while a request runs or waits (Strata's semantics). It takes a
//!   JSON body only (415 otherwise; the app sends `{}` as application/json). No `?wait=`: busy is answered at once.
//!
//! Identity (stop path, STRICT): an image named basalt.exe whose first argument is `serve`. Any Basalt answers
//! /health with `service: "basalt"`, so the probe only says "a Basalt is up", never "the user's own one"
//! (probe_proves_identity = false): a stop or an adopt needs the process this app started, or verified_by_process
//! (the configured basalt.exe serving the configured port).

use serde_json::Value;

use super::{
    Engine, Host, Http, LaunchError, LaunchPlan, ProcFacts, ServiceState, UNLOAD_BUSY, UNLOAD_OK, UNLOAD_UNAVAILABLE,
    abspath, dir_prefix, path_under, realpath, strip_quotes, wide_dir,
};
use crate::basalt_launch as bl;
use crate::ntpath;
use crate::pyutil::py_strip;

pub use crate::basalt_launch::{DEFAULT_PORT, SERVER_EXE};
pub const SERVICE: &str = "basalt";
/// --host values that the app's 127.0.0.1 reaches
const REACHES_LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "0.0.0.0"];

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

/// launch_cmd[0] when it is an absolute path to a file named basalt.exe, else None.
pub fn configured_program(cfg: &Value) -> Option<String> {
    let first = cfg.get("launch_cmd")?.as_array()?.first()?;
    let raw = first.as_str().map_or_else(|| crate::pyutil::py_repr_value(first), str::to_string);
    let prog = strip_quotes(py_strip(&raw)).to_string();
    (base(&prog) == SERVER_EXE && ntpath::isabs(&prog)).then_some(prog)
}

/// `int(cfg.get("port"))` within 1..65535.
fn cfg_port(cfg: &Value) -> Option<u16> {
    let n: i64 = match cfg.get("port")? {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => super::py_int(s)?,
        _ => return None,
    };
    (1..=65535).contains(&n).then_some(n as u16)
}

/// The configured install's root folder as a dir_prefix, or None when there is no basalt.exe set or the root is far
/// too wide to prove anything (a drive root, the user profile: base::wide_dir).
fn root_prefix(cfg: &Value, h: &dyn Host) -> Option<String> {
    let root = bl::install_root(&configured_program(cfg)?);
    if root.is_empty() || wide_dir(h, &root) || ntpath::splitdrive(&root).1.trim_matches(['\\', '/']).is_empty() {
        return None;
    }
    Some(dir_prefix(h, &root))
}

/// The server's own arguments (argv after basalt.exe) start with `serve`.
fn runs_serve(cmdline: &[String]) -> bool {
    cmdline.get(1).is_some_and(|a| strip_quotes(py_strip(a)).eq_ignore_ascii_case(bl::SUBCOMMAND))
}

/// The command line `basalt serve` gives its python server: `-m serve.server` (adjacent tokens) and an
/// `--engine-bin` naming the configured basalt.exe (the last one, as argparse reads it). Exact tokens only.
fn runs_our_server(cmdline: &[String], cfg: &Value, h: &dyn Host) -> bool {
    let Some(prog) = configured_program(cfg) else { return false };
    let toks: Vec<&str> = cmdline.iter().map(|t| strip_quotes(py_strip(t))).collect();
    let module = toks.windows(2).any(|w| w[0] == "-m" && w[1] == "serve.server");
    let engine_bin = bl::values(cmdline, "--engine-bin").into_iter().last().flatten();
    module && engine_bin.is_some_and(|b| same_file(h, Some(strip_quotes(py_strip(&b))), Some(&prog)))
}

/// A python interpreter's file name (python.exe, pythonw.exe, python3.12.exe).
fn is_python(exe: &str) -> bool {
    let n = base(exe);
    let n = n.strip_suffix(".exe").unwrap_or(&n);
    n == "python" || n == "pythonw" || n.starts_with("python3")
}

pub struct BasaltEngine;

impl Engine for BasaltEngine {
    fn id(&self) -> &'static str {
        "basalt"
    }
    fn name(&self) -> &'static str {
        "Basalt"
    }
    fn default_port(&self) -> u16 {
        DEFAULT_PORT
    }
    fn log_prefix(&self) -> &'static str {
        "basalt"
    }
    fn probe_proves_identity(&self) -> bool {
        false
    }
    fn unverified_text(&self) -> String {
        "not the configured Basalt".into()
    }
    fn can_unload(&self) -> bool {
        true
    }

    fn is_server_process(&self, name: Option<&str>, cmdline: Option<&[String]>) -> bool {
        super::casefold(py_strip(name.unwrap_or(""))) == SERVER_EXE && runs_serve(cmdline.unwrap_or(&[]))
    }

    fn verified_by_process(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let (Some(prog), Some(port)) = (configured_program(cfg), cfg_port(cfg)) else { return false };
        let (Some(name), Some(exe), Some(cmd)) = (proc.name.as_deref(), proc.exe.as_deref(), proc.cmdline.as_deref())
        else {
            return false;
        };
        self.is_server_process(Some(name), Some(cmd))
            && same_file(h, Some(exe), Some(&prog))
            && bl::port_of(cmd.get(1..).unwrap_or(&[])) == Some(port)
    }

    fn claims_port(&self, cmdline: &[String], port: u16, _cfg: &Value, _h: &dyn Host) -> bool {
        runs_serve(cmdline) && bl::port_of(cmdline.get(1..).unwrap_or(&[])) == Some(port)
    }

    /// GET /health. A reply naming `service: "basalt"` is a Basalt (200: `loaded` says whether it can serve; 503
    /// while it starts or loads: not loaded yet). Any other reply is something else on the port.
    fn probe(&self, http: Http, timeout: f64) -> ServiceState {
        let r = http("GET", "/health", timeout);
        let Some(code) = r.code else { return super::NO_ANSWER };
        let Some(body) = r.json.as_object() else {
            return ServiceState { answered: true, is_engine: false, loaded: None, model: None };
        };
        if body.get("service").and_then(Value::as_str) != Some(SERVICE) {
            return ServiceState { answered: true, is_engine: false, loaded: None, model: None };
        }
        let model = body.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()).map(str::to_string);
        match code {
            200 => ServiceState {
                answered: true,
                is_engine: true,
                loaded: Some(body.get("loaded") == Some(&Value::Bool(true))),
                model,
            },
            503 => ServiceState { answered: true, is_engine: true, loaded: Some(false), model },
            _ => ServiceState { answered: true, is_engine: false, loaded: None, model: None },
        }
    }

    /// The command from config.json, checked: an existing basalt.exe given with its full path, `serve` and an
    /// existing .basalt pack, one --port matching config.json's port, a --host that includes loopback, and none of
    /// the flags Agent Start cannot work with (basalt_launch::REFUSED). Nothing is added or changed.
    fn plan_launch(&self, cfg: &Value, h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        let err = |m: String| Err(LaunchError(m));
        let cmd = super::cfg_list(cfg, "launch_cmd");
        if cmd.is_empty() || py_strip(&cmd[0]).is_empty() {
            return err("No Basalt chosen yet · open Settings (gear) and choose basalt.exe".into());
        }
        let prog = strip_quotes(py_strip(&cmd[0])).to_string();
        if base(&prog) != SERVER_EXE {
            let b = ntpath::basename(&prog);
            return err(format!("The program must be basalt.exe, not {}", if b.is_empty() { &prog } else { &b }));
        }
        if !ntpath::isabs(&prog) {
            return err("Choose basalt.exe with its full path (Browse…)".into());
        }
        if !h.is_file(&prog) {
            return err(format!("basalt.exe not found: {prog}"));
        }
        let args = &cmd[1..];
        if args.first().is_none_or(|a| !a.eq_ignore_ascii_case(bl::SUBCOMMAND)) {
            return err("The arguments must start with serve · choose a pack in Model…".into());
        }
        for tok in args {
            if let Some((_, why)) = bl::REFUSED.iter().find(|(f, _)| *f == bl::flag_name(tok)) {
                return err((*why).to_string());
            }
        }
        let Some(pack) = bl::pack_of(args) else {
            return err("No pack chosen yet · choose a .basalt file in Model…".into());
        };
        if !pack.to_lowercase().ends_with(bl::PACK_EXT) {
            return err(format!("The pack must be a .basalt file, not {}", ntpath::basename(&pack)));
        }
        if !ntpath::isabs(&pack) {
            return err("Give the pack with its full path (Model…)".into());
        }
        if !h.is_file(&pack) {
            return err(format!("Pack not found: {pack}"));
        }

        let ports = bl::values(args, bl::PORT_FLAG);
        if ports.is_empty() {
            return err(format!("Add --port {DEFAULT_PORT} · Agent Start needs a fixed port"));
        }
        if ports.len() > 1 {
            return err("--port is given more than once · keep one".into());
        }
        let Some(port) = bl::port_value(ports[0].as_deref()) else {
            return err("--port needs a number from 1 to 65535 after it".into());
        };
        if let Some(want) = cfg_port(cfg)
            && want != port
        {
            return err(format!(
                "--port {port} does not match the port in config.json ({want}) · choose the port again in Settings"
            ));
        }
        for v in bl::values(args, bl::HOST_FLAG) {
            let host = super::casefold(py_strip(v.as_deref().unwrap_or("")));
            if !REACHES_LOOPBACK.contains(&host.as_str()) {
                return err("Agent Start reaches Basalt on 127.0.0.1 · use --host 127.0.0.1".into());
            }
        }

        let mut cwd = super::cfg_str(cfg, "launch_cwd");
        if cwd.is_empty() || !h.is_dir(&cwd) {
            cwd = bl::install_root(&prog);
        }
        let mut out = vec![prog];
        out.extend(args.iter().cloned());
        Ok(LaunchPlan { cmd: out, cwd, env: Vec::new() })
    }

    /// Loose on purpose (the sweep only ever PROTECTS with it): any basalt.exe, and anything whose program lives in
    /// the configured install (its python server among them).
    fn protects_process(&self, cmdline: Option<&[String]>, exe: Option<&str>, cfg: &Value, h: &dyn Host) -> bool {
        if base(exe.unwrap_or("")) == SERVER_EXE {
            return true;
        }
        if cmdline.and_then(<[String]>::first).is_some_and(|f| base(f) == SERVER_EXE) {
            return true;
        }
        let Some(exe) = exe.filter(|e| !e.is_empty()) else { return false };
        match root_prefix(cfg, h) {
            Some(prefix) => path_under(h, Some(exe), &prefix),
            None => configured_program(cfg).is_some_and(|p| same_file(h, Some(exe), Some(&p))),
        }
    }

    /// Members of a verified server's own tree that belong to it: a basalt*.exe in the configured basalt.exe's
    /// folder (the engine `serve` starts), or a python running this install's server (`-m serve.server
    /// --engine-bin <configured basalt.exe>`): the .venv trampoline under the root and the interpreter it starts,
    /// which uv keeps outside the root. Nothing else: a script run with the install's python is not the engine's.
    fn owns_child(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let Some(prog) = configured_program(cfg) else { return false };
        let Some(exe) = proc.exe.as_deref().filter(|e| !e.is_empty()) else { return false };
        let b = base(exe);
        if b.starts_with("basalt") && b.ends_with(".exe") {
            return same_file(h, Some(&ntpath::dirname(exe)), Some(&ntpath::dirname(&prog)));
        }
        is_python(exe) && proc.cmdline.as_deref().is_some_and(|c| runs_our_server(c, cfg, h))
    }

    /// The port's listener is the python server `basalt serve` started (it, not basalt.exe, holds the socket).
    fn listener_helper(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let (Some(exe), Some(cmd)) = (proc.exe.as_deref(), proc.cmdline.as_deref()) else { return false };
        is_python(exe) && runs_our_server(cmd, cfg, h)
    }

    /// POST /unload: 200 released, 409 a request is running (asked before forcing). Basalt answers at once either
    /// way, so `force` changes nothing here.
    fn unload(&self, http: Http, _force: bool) -> &'static str {
        match http("POST", "/unload", 15.0).code {
            Some(200) => UNLOAD_OK,
            Some(409) => UNLOAD_BUSY,
            _ => UNLOAD_UNAVAILABLE,
        }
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

#[cfg(test)]
mod tests;
