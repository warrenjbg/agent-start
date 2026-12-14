//! Strata as an engine (port of `engines/strata.py`): the only place that knows what a Strata server looks like.
//!
//! Identity: a python interpreter whose script token ends in serve\server.py, verified by that script living under
//! the configured `strata_dir` (not too wide a folder: `wide_dir`) or by GET /health answering service "strata".

use serde_json::Value;

use super::{
    Engine, Host, Http, LaunchError, LaunchPlan, ProcFacts, ServiceState, UNLOAD_BUSY, UNLOAD_OK, UNLOAD_UNAVAILABLE,
    abspath, cfg_list, cfg_str, dir_prefix, explicit_port, path_under, strip_quotes, wide_dir,
};
use crate::ntpath;
use crate::pyutil::{py_isspace, py_repr_str, py_repr_value, py_strip};

pub const SERVER_MARK: &str = "serve\\server.py";
const PY_NAMES: [&str; 4] = ["python", "pythonw", "py", "pyw"];

use super::casefold;

fn strip_exe(n: &str) -> &str {
    n.strip_suffix(".exe").unwrap_or(n)
}

/// The file name of a python interpreter (python.exe, pythonw.exe, python3.14.exe, py.exe, pyw.exe).
pub fn is_python_exe(path: &str) -> bool {
    let b = casefold(&ntpath::basename(py_strip(path)));
    let n = strip_exe(&b);
    PY_NAMES.contains(&n) || n.starts_with("python")
}

fn is_server_token(tok: &str) -> bool {
    let t = ntpath::normcase(strip_quotes(tok));
    t == SERVER_MARK || t.ends_with(&format!("\\{SERVER_MARK}")) // whole path segments only
}

/// `re.match(r"-[A-Za-z]*[cm]", tok)`: among the letters right after the '-', a c or an m.
fn runs_code_or_module(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix('-') else { return false };
    rest.chars().take_while(char::is_ascii_alphabetic).any(|c| c == 'c' || c == 'm')
}

/// Index of the script this python command line RUNS: the first token after argv[0] that is not an interpreter
/// option. None when python runs something else (-c code, -m module) or nothing.
pub fn run_script_index(cmd: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < cmd.len() {
        let tok = strip_quotes(&cmd[i]);
        if tok.starts_with("-X") || tok.starts_with("-W") {
            i += if tok.chars().count() == 2 { 2 } else { 1 };
            continue;
        }
        if tok.starts_with('-') && tok.chars().count() > 1 {
            if tok.starts_with("--") || runs_code_or_module(tok) {
                return None; // -c / -m (also clustered, -Bm); no long option runs a script
            }
            i += 1;
            continue;
        }
        return Some(i);
    }
    None
}

/// STRICT identity for the kill path: a python interpreter that RUNS serve\server.py.
pub fn is_strata_cmd(name: Option<&str>, cmd: Option<&[String]>) -> bool {
    let n = casefold(name.unwrap_or(""));
    let n = strip_exe(&n);
    if !PY_NAMES.contains(&n) && !n.starts_with("python") {
        return false;
    }
    let cmd = cmd.unwrap_or(&[]);
    run_script_index(cmd).is_some_and(|i| is_server_token(&cmd[i]))
}

/// Absolute path of the serve\server.py that proc RUNS (0 or 1 items); a relative one is resolved against its
/// working folder, and is no proof when that cannot be read.
pub fn strata_scripts(proc: &ProcFacts, h: &dyn Host) -> Vec<String> {
    let Some(cmd) = proc.cmdline.as_deref() else { return Vec::new() };
    let Some(i) = run_script_index(cmd) else { return Vec::new() };
    let t = strip_quotes(&cmd[i]);
    if !is_server_token(t) {
        return Vec::new();
    }
    if ntpath::isabs(t) {
        return vec![t.to_string()];
    }
    let _ = h;
    match proc.cwd.as_deref().filter(|c| !c.is_empty()) {
        Some(cwd) => vec![ntpath::join(cwd, t)],
        None => Vec::new(),
    }
}

/// dir_prefix(strata_dir) for the identity rules, or '' when strata_dir is empty or far too wide (wide_dir).
pub fn identity_prefix(cfg: &Value, h: &dyn Host) -> String {
    let s = cfg_str(cfg, "strata_dir");
    let sdir = py_strip(&s);
    if sdir.is_empty() || wide_dir(h, sdir) {
        return String::new();
    }
    dir_prefix(h, sdir)
}

fn is_ws(c: char) -> bool {
    py_isspace(c)
}

fn ci_at(s: &[char], i: usize, lit: &str) -> bool {
    let l: Vec<char> = lit.chars().collect();
    i + l.len() <= s.len() && s[i..i + l.len()].iter().zip(&l).all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
}

/// The last ".bat" (any case) that starts at or after `from` inside s[from..end]; its end index.
fn last_bat(s: &[char], from: usize, end: usize) -> Option<usize> {
    (from..end.saturating_sub(3)).rev().find(|&k| k + 4 <= end && ci_at(s, k, ".bat")).map(|k| k + 4)
}

/// `_RUN_BAT_ABS_RE.finditer`: absolute run-*.bat paths, quoted (whole quoted text) or bare.
fn run_bat_abs(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    // [A-Za-z] under re.IGNORECASE also takes the Kelvin sign, the long s and the dotted / dotless i
    let letter = |c: char| c.is_ascii_alphabetic() || matches!(c, '\u{212a}' | '\u{17f}' | '\u{130}' | '\u{131}');
    let drive =
        |i: usize| i + 2 < s.len() && letter(s[i]) && s[i + 1] == ':' && (s[i + 2] == '\\' || s[i + 2] == '/');
    let mut out = Vec::new();
    let mut p = 0;
    while p < s.len() {
        // alternative 1: "D:\...run-*.bat"
        if s[p] == '"' && drive(p + 1) {
            let start = p + 1;
            if let Some(close) = (start..s.len()).find(|&k| s[k] == '"') {
                let ok = close >= start + 11
                    && ci_at(&s, close - 4, ".bat")
                    && (start + 3..=close - 8).any(|j| {
                        ci_at(&s, j, "run-") && s[j + 4..close - 4].iter().all(|&c| c != '\\' && c != '/')
                    });
                if ok {
                    out.push(s[start..close].iter().collect());
                    p = close + 1;
                    continue;
                }
            }
        }
        // alternative 2: D:\...run-*.bat without spaces or quotes
        if drive(p) {
            let mut found = None;
            let mut j = p + 3;
            loop {
                if j >= s.len() {
                    break;
                }
                if ci_at(&s, j, "run-") {
                    let k0 = j + 4;
                    let e = (k0..s.len()).find(|&k| is_ws(s[k]) || matches!(s[k], '"' | '\\' | '/')).unwrap_or(s.len());
                    if let Some(end) = last_bat(&s, k0, e) {
                        found = Some(end);
                        break;
                    }
                }
                if is_ws(s[j]) || s[j] == '"' {
                    break; // the lazy part may not cross a space or a quote
                }
                j += 1;
            }
            if let Some(end) = found {
                out.push(s[p..end].iter().collect());
                p = end;
                continue;
            }
        }
        p += 1;
    }
    out
}

/// `_RUN_BAT_REL_RE.finditer`: run-*.bat names at the start or after a space / quote.
fn run_bat_rel(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    let group = |at: usize| -> Option<usize> {
        if !ci_at(&s, at, "run-") {
            return None;
        }
        let k0 = at + 4;
        let e = (k0..s.len())
            .find(|&k| is_ws(s[k]) || matches!(s[k], '"' | '\\' | '/' | '<' | '>' | '|' | '*' | '?'))
            .unwrap_or(s.len());
        last_bat(&s, k0, e)
    };
    let mut out = Vec::new();
    let mut p = 0;
    while p < s.len() {
        let mut hit = None;
        if p == 0 {
            hit = group(0).map(|e| (0, e));
        }
        if hit.is_none() && (is_ws(s[p]) || s[p] == '"') {
            hit = group(p + 1).map(|e| (p + 1, e));
        }
        if let Some((a, e)) = hit {
            out.push(s[a..e].iter().collect());
            p = e;
        } else {
            p += 1;
        }
    }
    out
}

/// `re.search(r"(^|\s)/c(\s|$)", joined, re.IGNORECASE)`
fn has_slash_c(joined: &str) -> bool {
    let s: Vec<char> = joined.chars().collect();
    (0..s.len().saturating_sub(1)).any(|i| {
        s[i] == '/'
            && (s[i + 1] == 'c' || s[i + 1] == 'C')
            && (i == 0 || is_ws(s[i - 1]))
            && (i + 2 == s.len() || is_ws(s[i + 2]))
    })
}

pub struct StrataEngine;

impl Engine for StrataEngine {
    fn id(&self) -> &'static str {
        "strata"
    }
    fn name(&self) -> &'static str {
        "Strata"
    }
    fn default_port(&self) -> u16 {
        8080
    }
    fn log_prefix(&self) -> &'static str {
        "strata"
    }
    fn can_unload(&self) -> bool {
        true
    }
    fn can_nudge_load(&self) -> bool {
        true
    }
    fn has_launcher_files(&self) -> bool {
        true
    }

    fn is_server_process(&self, name: Option<&str>, cmdline: Option<&[String]>) -> bool {
        is_strata_cmd(name, cmdline)
    }

    fn verified_by_process(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let prefix = identity_prefix(cfg, h);
        !prefix.is_empty() && strata_scripts(proc, h).iter().any(|s| path_under(h, Some(s), &prefix))
    }

    fn claims_port(&self, cmdline: &[String], port: u16, cfg: &Value, h: &dyn Host) -> bool {
        let sdir_n = identity_prefix(cfg, h);
        let ep = explicit_port(cmdline, "--port");
        let port_ok = ep == Some(i64::from(port));
        let in_dir = !sdir_n.is_empty()
            && cmdline.iter().skip(1).filter(|t| casefold(t).ends_with(".py")).any(|t| {
                ntpath::normcase(&abspath(h, strip_quotes(t))).starts_with(&sdir_n)
            });
        port_ok || (in_dir && (ep.is_none() || ep == Some(i64::from(port))) && port == self.default_port())
    }

    fn probe(&self, http: Http, timeout: f64) -> ServiceState {
        let r = http("GET", "/health", timeout);
        let Some(body) = r.json.as_object().filter(|_| r.code == Some(200)) else { return super::NO_ANSWER };
        let model = body
            .get("model")
            .filter(|m| truthy(m))
            .map(|m| m.as_str().map_or_else(|| py_repr_value(m), str::to_string));
        ServiceState {
            answered: true,
            is_engine: body.get("service").and_then(Value::as_str) == Some("strata"),
            loaded: Some(body.get("loaded") == Some(&Value::Bool(true))),
            model,
        }
    }

    fn plan_launch(&self, cfg: &Value, h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        let cmd = cfg_list(cfg, "launch_cmd");
        if cmd.is_empty() {
            return Err(LaunchError(
                "No Strata launcher chosen yet · open Settings (gear) and pick your run-*.bat".into(),
            ));
        }
        if !casefold(py_strip(&cmd[0])).ends_with(".exe") {
            let b = ntpath::basename(&cmd[0]);
            let shown = if b.is_empty() { py_repr_str(&cmd[0]) } else { py_repr_str(&b) };
            return Err(LaunchError(format!(
                "Launch command must start with python.exe (the Strata venv interpreter), not {shown} - re-select \
                 the run-*.bat in Settings"
            )));
        }
        if !is_python_exe(&cmd[0]) {
            return Err(LaunchError(format!(
                "Launch command must start with python.exe (the Strata venv interpreter), not {} - re-select the \
                 run-*.bat in Settings",
                ntpath::basename(&cmd[0])
            )));
        }
        if !h.is_file(&cmd[0]) {
            return Err(LaunchError(format!("launcher not found: {}", cmd[0])));
        }
        let sdir = cfg_str(cfg, "strata_dir");
        if sdir.is_empty() || !h.is_dir(&sdir) {
            let shown = if sdir.is_empty() { "(empty)" } else { &sdir };
            return Err(LaunchError(format!("strata_dir not found: {shown}")));
        }
        let mut cwd = cfg_str(cfg, "launch_cwd");
        if cwd.is_empty() || !h.is_dir(&cwd) {
            cwd = sdir;
        }
        Ok(LaunchPlan {
            cmd,
            cwd,
            env: vec![("PYTHONUTF8".into(), "1".into()), ("PYTHONUNBUFFERED".into(), "1".into())],
        })
    }

    /// A context / vision choice for this run config: write the tuned copy into Agent Start's data folder
    /// (<data>\\strata\\<stem>.agentstart.json) and start Strata with it. No choice: Strata's own file, as always.
    /// Strata's own file is only read.
    fn before_launch(&self, cfg: &Value, plan: LaunchPlan, h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        let Some(path) = config_path(cfg).filter(|p| !p.is_empty()) else { return Ok(plan) };
        let choice = crate::strata_tuning::stored(cfg, Some(&path));
        if choice.is_empty() {
            return Ok(plan);
        }
        let fail = |e: String| {
            LaunchError(format!("Could not prepare Strata's config with your context / vision choice: {e}"))
        };
        let dir = h.data_dir().filter(|d| !d.is_empty()).ok_or_else(|| fail("no data folder".into()))?;
        let out_dir = ntpath::join(&dir, "strata");
        let text = crate::strata_tuning::copy_text(&path, h.read_file(&path).as_deref(), &choice).map_err(fail)?;
        let copy_file = crate::strata_tuning::copy_path(&path, &out_dir);
        h.write_replace(&out_dir, &copy_file, &text).map_err(fail)?;
        let mut cmd = plan.cmd;
        for i in 0..cmd.len() {
            if cmd[i] == "--config" && i + 1 < cmd.len() {
                cmd[i + 1] = copy_file.clone();
            } else if cmd[i].starts_with("--config=") {
                cmd[i] = format!("--config={copy_file}"); // the form launcher_bat keeps when the .bat used it
            }
        }
        Ok(LaunchPlan { cmd, cwd: plan.cwd, env: plan.env })
    }

    fn protects_process(&self, cmdline: Option<&[String]>, exe: Option<&str>, cfg: &Value, h: &dyn Host) -> bool {
        if let Some(c) = cmdline.filter(|c| !c.is_empty()) {
            if ntpath::normcase(&c.join(" ")).contains(SERVER_MARK) {
                return true;
            }
        }
        let prefix = identity_prefix(cfg, h);
        let Some(exe) = exe.filter(|e| !e.is_empty()) else { return false };
        if prefix.is_empty() {
            return false;
        }
        ntpath::normcase(&abspath(h, exe)).starts_with(&prefix)
    }

    fn owns_child(&self, proc: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let mut prefix = identity_prefix(cfg, h);
        let wide = prefix.is_empty();
        if wide {
            let mut sdir = py_strip(&cfg_str(cfg, "strata_dir")).to_string();
            let sc: Vec<char> = sdir.chars().collect();
            if sc.len() == 2 && sc[1] == ':' {
                sdir.push('\\'); // "c:" is the drive root here, not c:'s current folder
            }
            prefix = if sdir.is_empty() { String::new() } else { dir_prefix(h, &sdir) };
        }
        if prefix.is_empty() {
            return false;
        }
        let exe = proc.exe.as_deref().unwrap_or("");
        if exe.is_empty() || !path_under(h, Some(exe), &prefix) {
            return false;
        }
        if path_under(h, Some(exe), &format!("{prefix}engine\\")) {
            return true;
        }
        let base = casefold(&ntpath::basename(strip_quotes(exe)));
        (base.starts_with("strata") && base.ends_with(".exe")) || (!wide && is_python_exe(&base))
    }

    fn launcher_process(&self, root: &ProcFacts, par: &ProcFacts, cfg: &Value, h: &dyn Host) -> bool {
        let prefix = identity_prefix(cfg, h);
        let bat = py_strip(&cfg_str(cfg, "launcher_bat")).to_string();
        let own_bat =
            (!bat.is_empty() && ntpath::isabs(&bat)).then(|| ntpath::normcase(&abspath(h, &bat)));
        if prefix.is_empty() && own_bat.is_none() {
            return false;
        }
        match (par.create_time, root.create_time) {
            (Some(pc), Some(rc)) if pc <= rc => {}
            _ => return false,
        }
        let Some(name) = par.name.as_deref() else { return false };
        if strip_exe(&casefold(name)) != "cmd" {
            return false;
        }
        let Some(cmd) = par.cmdline.as_deref() else { return false };
        let joined = cmd.join(" ");
        if !has_slash_c(&joined) {
            return false;
        }
        let mut cands = run_bat_abs(&joined);
        if cands.is_empty() {
            if let Some(cwd) = par.cwd.as_deref().filter(|c| !c.is_empty()) {
                cands = run_bat_rel(&joined).iter().map(|m| ntpath::join(cwd, m)).collect();
            }
        }
        cands.iter().any(|cand| {
            let full = ntpath::normcase(&abspath(h, py_strip(cand)));
            (!prefix.is_empty() && full.starts_with(&prefix)) || own_bat.as_deref() == Some(full.as_str())
        })
    }

    fn nudge_load(&self, http: Http) -> Option<u16> {
        http("POST", "/load", 3.0).code
    }

    fn unload(&self, http: Http, force: bool) -> &'static str {
        let code = if force { http("POST", "/unload", 5.0).code } else { http("POST", "/unload?wait=10", 15.0).code };
        match code {
            Some(200) => UNLOAD_OK,
            Some(409) => UNLOAD_BUSY,
            _ => UNLOAD_UNAVAILABLE,
        }
    }

    fn is_configured(&self, cfg: &Value) -> bool {
        cfg_list(cfg, "launch_cmd").first().is_some_and(|c| is_python_exe(c))
    }
}

/// The Strata run config from launch_cmd's --config (its "log" field names the engine log).
pub fn config_path(cfg: &Value) -> Option<String> {
    let cmd = cfg_list(cfg, "launch_cmd");
    for (i, a) in cmd.iter().enumerate() {
        if a == "--config" && i + 1 < cmd.len() {
            return Some(cmd[i + 1].clone());
        }
        if let Some(v) = a.strip_prefix("--config=").filter(|v| !v.is_empty()) {
            return Some(v.to_string());
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_ports() {
        assert_eq!(run_bat_abs(r#"cmd.exe /c "C:\AI\Strata\run-swift.bat""#), vec![r"C:\AI\Strata\run-swift.bat"]);
        assert_eq!(run_bat_abs(r"cmd.exe /c C:\AI\Strata\run-swift.bat x"), vec![r"C:\AI\Strata\run-swift.bat"]);
        assert_eq!(run_bat_abs(r"cmd /c C:\x\myrun-a.bat.bat"), vec![r"C:\x\myrun-a.bat.bat"]);
        assert!(run_bat_abs(r"cmd /c C:\x\run.bat").is_empty());
        assert_eq!(run_bat_rel("cmd.exe /c run-swift.bat"), vec!["run-swift.bat"]);
        assert_eq!(run_bat_rel(r#"run-a.bat "run-b.bat""#), vec!["run-a.bat", "run-b.bat"]);
        assert!(has_slash_c("cmd /C x") && has_slash_c("cmd /c") && !has_slash_c("cmd /k x") && !has_slash_c("a/c"));
    }

    #[test]
    fn before_launch_writes_the_tuned_copy() {
        // tests/test_strata_tuning.py t_engine / t_write_copy: the copy goes to <data>\strata, only --config changes,
        // Strata's own file is only read
        use super::super::testhost::FakeHost;
        use serde_json::json;
        let cfgp = r"C:\S\strata-a.json";
        let mut h = FakeHost { data: Some(r"C:\Data".into()), ..Default::default() };
        let run = r#"{"args": ["--pack", "p", "--max-context", "262144", "--vision"], "vision": {"a": 1}, "log": "l"}"#;
        h.contents.insert(cfgp.into(), run.as_bytes().to_vec());
        let key = crate::strata_tuning::key(cfgp);
        let cmd: Vec<String> =
            ["py.exe", "s.py", "--config", cfgp, "--port", "8080"].iter().map(|s| s.to_string()).collect();
        let cfg = json!({"launch_cmd": cmd, "strata_tuning": {key.clone(): {"context": 131072, "vision": false}}});
        let plan = LaunchPlan { cmd: cmd.clone(), cwd: "C:\\S".into(), env: vec![("A".into(), "1".into())] };
        let new = StrataEngine.before_launch(&cfg, plan.clone(), &h).unwrap();
        let copy = r"C:\Data\strata\strata-a.agentstart.json";
        assert_eq!(new.cmd[3], copy);
        assert!(new.cmd[..3] == cmd[..3] && new.cmd[4..] == cmd[4..] && new.cwd == plan.cwd && new.env == plan.env);
        let w = h.written.lock().unwrap().clone();
        assert_eq!((w[0].0.as_str(), w[0].1.as_str()), (r"C:\Data\strata", copy));
        assert!(w[0].2.contains("\"131072\"") && !w[0].2.contains("--vision") && !w[0].2.contains("\"vision\""));
        assert_eq!(config_path(&cfg).as_deref(), Some(cfgp), "the engine log is still found through Strata's file");

        // --config=<path>: the same swap
        let eq: Vec<String> = vec!["py.exe".into(), "s.py".into(), format!("--config={cfgp}")];
        let cfg_eq = json!({"launch_cmd": eq, "strata_tuning": {key.clone(): {"context": 65536}}});
        let p_eq = LaunchPlan { cmd: eq.clone(), cwd: String::new(), env: vec![] };
        let n = StrataEngine.before_launch(&cfg_eq, p_eq, &h);
        assert_eq!(n.unwrap().cmd[2], format!("--config={copy}"));
        assert!(config_path(&json!({"launch_cmd": ["p", "s", "--config"]})).is_none()
            && config_path(&json!({"launch_cmd": ["p", "s", "--config="]})).is_none());

        // no choice: the plan as it is, nothing written
        let before = h.written.lock().unwrap().len();
        let plain = json!({"launch_cmd": cmd});
        assert_eq!(StrataEngine.before_launch(&plain, plan.clone(), &h).unwrap(), plan);
        assert_eq!(h.written.lock().unwrap().len(), before);

        // an unreadable run config refuses the start with a reason
        h.contents.insert(cfgp.into(), b"not json".to_vec());
        let e = StrataEngine.before_launch(&cfg, plan.clone(), &h).unwrap_err();
        assert!(e.0.contains("context / vision") && e.0.contains("strata-a.json"), "{e:?}");
        // no data folder: refused, never written somewhere else
        h.data = None;
        assert!(StrataEngine.before_launch(&cfg, plan, &h).is_err());
    }

    #[test]
    fn script_index() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(run_script_index(&v(&["py", "-u", "-X", "utf8", "a.py"])), Some(4));
        assert_eq!(run_script_index(&v(&["py", "-Xutf8", "a.py"])), Some(2));
        assert_eq!(run_script_index(&v(&["py", "-Bm", "x"])), None);
        assert_eq!(run_script_index(&v(&["py", "-c", "x"])), None);
        assert_eq!(run_script_index(&v(&["py", "-3.14", "a.py"])), Some(2));
        assert_eq!(run_script_index(&v(&["py", "--version"])), None);
    }
}
