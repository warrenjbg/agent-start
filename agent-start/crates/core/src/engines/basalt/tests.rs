//! BasaltEngine with fake processes, fake files and fake HTTP: nothing is started, contacted or ended.

use std::cell::RefCell;

use serde_json::{Value, json};

use super::*;
use crate::engines::testhost::FakeHost;
use crate::engines::{HttpReply, NO_ANSWER, get_engine};

const ROOT: &str = r"D:\basalt-nano\basalt-nemochonk-nano";
const EXE: &str = r"D:\basalt-nano\basalt-nemochonk-nano\bin\basalt.exe";
const PY: &str = r"D:\basalt-nano\basalt-nemochonk-nano\.venv\Scripts\python.exe";
const PACK: &str = r"D:\basalt-nano\models\nano\Nano.basalt";
const OTHER_EXE: &str = r"C:\Basalt\bin\basalt.exe";
/// Where uv keeps the interpreter the .venv trampoline starts (seen live, 2026-12-18)
const UV_PY: &str = r"C:\Users\me\AppData\Roaming\uv\python\cpython-3.14-windows-x86_64-none\python.exe";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn cmd() -> Vec<String> {
    s(&[EXE, "serve", PACK, "--host", "127.0.0.1", "--port", "8090", "--max-context", "32768"])
}

fn cfg_with(cmd: &[String]) -> Value {
    json!({"backend": "basalt", "launch_cmd": cmd, "port": 8090, "launch_cwd": ROOT})
}

fn cfg() -> Value {
    cfg_with(&cmd())
}

fn host() -> FakeHost {
    let mut h = FakeHost { cwd: r"C:\cwd".into(), ..Default::default() };
    h.env.insert("USERPROFILE".into(), r"C:\Users\me".into());
    h.env.insert("SystemDrive".into(), "C:".into());
    h.files.extend([EXE, PACK, OTHER_EXE].map(String::from));
    h.dirs.insert(ROOT.into());
    h
}

fn proc(name: &str, exe: &str, cmdline: &[&str]) -> ProcFacts {
    ProcFacts {
        pid: 10,
        name: Some(name.into()),
        exe: Some(exe.into()),
        cmdline: Some(s(cmdline)),
        ..Default::default()
    }
}

fn reply(code: Option<u16>, body: Value) -> HttpReply {
    HttpReply { code, json: body, headers: Default::default() }
}

#[test]
fn registered_under_its_backend_id() {
    assert_eq!(get_engine(&json!({"backend": "basalt"})).id(), "basalt");
    assert_eq!(get_engine(&json!({"backend": " Basalt "})).id(), "basalt");
    assert_eq!(get_engine(&json!({"backend": "strata"})).id(), "strata", "Strata unchanged");
    assert_eq!(get_engine(&json!({})).id(), "strata");
    let e = BasaltEngine;
    assert_eq!((e.default_port(), e.log_prefix(), e.probe_proves_identity(), e.can_unload()), (8090, "basalt", false,
                                                                                               true));
    assert!(!e.can_nudge_load(), "Basalt loads at start: no /load nudge");
}

#[test]
fn server_identity_is_basalt_serve_only() {
    let e = BasaltEngine;
    let c = cmd();
    assert!(e.is_server_process(Some("basalt.exe"), Some(&c)));
    assert!(e.is_server_process(Some("BASALT.EXE"), Some(&c)));
    // look-alikes: never the server
    assert!(!e.is_server_process(Some("basalt.exe"), Some(&s(&[EXE, "doctor"]))));
    assert!(!e.is_server_process(Some("basalt.exe"), Some(&s(&[EXE]))));
    assert!(!e.is_server_process(Some("basalt.exe"), None));
    assert!(!e.is_server_process(Some("basalt-bench.exe"), Some(&c)));
    assert!(!e.is_server_process(Some("python.exe"), Some(&s(&[PY, "-m", "serve.server"]))));
    assert!(!e.is_server_process(Some("cmd.exe"), Some(&s(&["cmd", "/c", "basalt.exe serve x.basalt"]))));
    assert!(!e.is_server_process(None, Some(&c)));
}

#[test]
fn verified_needs_the_configured_exe_on_the_configured_port() {
    let (e, h, cf) = (BasaltEngine, host(), cfg());
    let c = cmd();
    let cr: Vec<&str> = c.iter().map(String::as_str).collect();
    assert!(e.verified_by_process(&proc("basalt.exe", EXE, &cr), &cf, &h));
    // another install's basalt.exe on the same port
    assert!(!e.verified_by_process(&proc("basalt.exe", OTHER_EXE, &cr), &cf, &h));
    // the user's basalt on another port (a second server they started)
    let other_port: Vec<&str> = cr.iter().map(|t| if *t == "8090" { "8091" } else { t }).collect();
    assert!(!e.verified_by_process(&proc("basalt.exe", EXE, &other_port), &cf, &h));
    // not serve
    assert!(!e.verified_by_process(&proc("basalt.exe", EXE, &[EXE, "doctor", "--port", "8090"]), &cf, &h));
    // facts missing: no proof
    let mut p = proc("basalt.exe", EXE, &cr);
    p.exe = None;
    assert!(!e.verified_by_process(&p, &cf, &h));
    // no basalt.exe configured (Strata's command left in config): nothing is verified
    let strata = json!({"launch_cmd": [PY, "serve\\server.py"], "port": 8090});
    assert!(!e.verified_by_process(&proc("basalt.exe", EXE, &cr), &strata, &h));
}

#[test]
fn claims_port_reads_the_command_line() {
    let (e, h, cf) = (BasaltEngine, host(), cfg());
    assert!(e.claims_port(&cmd(), 8090, &cf, &h));
    assert!(!e.claims_port(&cmd(), 8080, &cf, &h));
    assert!(e.claims_port(&s(&[EXE, "serve", PACK, "--port=8090"]), 8090, &cf, &h));
    assert!(!e.claims_port(&s(&[EXE, "doctor", "--port", "8090"]), 8090, &cf, &h));
    assert!(!e.claims_port(&s(&[EXE, "serve", PACK]), 8090, &cf, &h), "no port: no claim");
}

#[test]
fn probe_reads_basalt_health() {
    let e = BasaltEngine;
    let probe = |r: HttpReply| {
        let seen = RefCell::new(Vec::new());
        let http = |m: &str, p: &str, _t: f64| {
            seen.borrow_mut().push(format!("{m} {p}"));
            r.clone()
        };
        let st = e.probe(&http, 1.0);
        assert_eq!(seen.borrow().as_slice(), ["GET /health"]);
        st
    };
    let loaded = probe(reply(Some(200), json!({"status": "ok", "service": "basalt", "loaded": true, "model": "nano"})));
    let want = ServiceState { answered: true, is_engine: true, loaded: Some(true), model: Some("nano".into()) };
    assert_eq!(loaded, want);
    let loading =
        probe(reply(Some(200), json!({"status": "ok", "service": "basalt", "loaded": false, "loading": true})));
    assert_eq!((loading.is_engine, loading.loaded), (true, Some(false)));
    let starting = probe(reply(Some(503), json!({"status": "starting", "service": "basalt"})));
    assert_eq!((starting.answered, starting.is_engine, starting.loaded), (true, true, Some(false)));
    // "loaded": "true" is not true
    let odd = probe(reply(Some(200), json!({"service": "basalt", "loaded": "true"})));
    assert_eq!(odd.loaded, Some(false));
    // Strata on this port: something else, never Basalt
    let strata = probe(reply(Some(200), json!({"status": "ok", "service": "strata", "loaded": true})));
    assert_eq!((strata.answered, strata.is_engine, strata.loaded), (true, false, None));
    // llama-server, garbage, an error code
    assert!(!probe(reply(Some(200), json!({"status": "ok"}))).is_engine);
    assert!(!probe(reply(Some(200), Value::Null)).is_engine);
    assert!(!probe(reply(Some(500), json!({"service": "basalt"}))).is_engine);
    assert_eq!(probe(reply(None, Value::Null)), NO_ANSWER);
}

#[test]
fn unload_posts_unload_and_maps_busy() {
    let e = BasaltEngine;
    for (code, want) in [(Some(200), UNLOAD_OK), (Some(409), UNLOAD_BUSY), (Some(415), UNLOAD_UNAVAILABLE),
                         (Some(503), UNLOAD_UNAVAILABLE), (None, UNLOAD_UNAVAILABLE)] {
        for force in [false, true] {
            let seen = RefCell::new(Vec::new());
            let http = |m: &str, p: &str, _t: f64| {
                seen.borrow_mut().push(format!("{m} {p}"));
                reply(code, json!({}))
            };
            assert_eq!(e.unload(&http, force), want, "{code:?} force={force}");
            assert_eq!(seen.borrow().as_slice(), ["POST /unload"], "one request, never a stop or shutdown route");
        }
    }
}

#[test]
fn plan_launch_accepts_the_recommended_command_unchanged() {
    let (e, h) = (BasaltEngine, host());
    let plan = e.plan_launch(&cfg(), &h).expect("launchable");
    assert_eq!(plan.cmd, cmd());
    assert_eq!(plan.cwd, ROOT);
    assert!(plan.env.is_empty());
    // a missing launch_cwd: the install root
    let mut c = cfg();
    c["launch_cwd"] = json!("");
    assert_eq!(e.plan_launch(&c, &h).unwrap().cwd, ROOT);
    // --model FILE and --port=N are Basalt's own spellings too
    let alt = s(&[EXE, "serve", "--model", PACK, "--port=8090"]);
    assert!(e.plan_launch(&cfg_with(&alt), &h).is_ok());
}

#[test]
fn plan_launch_refuses_what_it_cannot_run_safely() {
    let (e, h) = (BasaltEngine, host());
    let refused = |cmd: Vec<String>| e.plan_launch(&cfg_with(&cmd), &h).unwrap_err().0;
    let with = |extra: &[&str]| {
        let mut c = cmd();
        c.extend(s(extra));
        c
    };
    assert!(refused(Vec::new()).contains("choose basalt.exe"));
    assert!(refused(s(&[PY, "serve", PACK, "--port", "8090"])).contains("must be basalt.exe"));
    assert!(refused(s(&[r"D:\x\run-nano.bat", "serve"])).contains("must be basalt.exe"), "never a .bat");
    assert!(refused(s(&["basalt.exe", "serve", PACK, "--port", "8090"])).contains("full path"));
    assert!(refused(s(&[r"D:\missing\bin\basalt.exe", "serve", PACK, "--port", "8090"])).contains("not found"));
    assert!(refused(s(&[EXE, "doctor"])).contains("start with serve"));
    assert!(refused(s(&[EXE, "serve", "--port", "8090"])).contains("No pack"));
    assert!(refused(s(&[EXE, "serve", r"D:\m\x.gguf", "--port", "8090"])).contains(".basalt"));
    assert!(refused(s(&[EXE, "serve", "Nano.basalt", "--port", "8090"])).contains("full path"));
    assert!(refused(s(&[EXE, "serve", r"D:\m\gone.basalt", "--port", "8090"])).contains("Pack not found"));
    assert!(refused(s(&[EXE, "serve", PACK])).contains("Add --port"));
    assert!(refused(with(&["--port", "8091"])).contains("more than once"));
    assert!(refused(s(&[EXE, "serve", PACK, "--port", "x"])).contains("number"));
    assert!(refused(s(&[EXE, "serve", PACK, "--port", "8080"])).contains("does not match"));
    assert!(refused(s(&[EXE, "serve", PACK, "--port", "8090", "--host", "192.168.1.5"])).contains("127.0.0.1"));
    for flag in ["--lazy", "--web-port", "--config", "--health-loading", "--web-port=9000"] {
        assert!(!refused(with(&[flag])).is_empty(), "{flag}");
    }
}

#[test]
fn sweep_protection_is_loose_and_owns_child_is_strict() {
    let (e, h, cf) = (BasaltEngine, host(), cfg());
    let p = |exe: &str, cmd: &[&str]| proc(&ntpath::basename(exe), exe, cmd);
    // protected: any basalt.exe, and the install's python server
    assert!(e.protects_process(Some(&s(&[OTHER_EXE, "serve"])), Some(OTHER_EXE), &cf, &h));
    assert!(e.protects_process(Some(&s(&[PY, "-m", "serve.server"])), Some(PY), &cf, &h));
    assert!(!e.protects_process(Some(&s(&[r"C:\Games\game.exe"])), Some(r"C:\Games\game.exe"), &cf, &h));
    // owned children of a verified server: this install's python server (the .venv trampoline and the interpreter
    // uv keeps outside the root, as seen live), a basalt*.exe beside the configured one
    let server = |py: &str| p(py, &[py, "-m", "serve.server", "--engine-bin", EXE, "--model", PACK, "--port", "8090"]);
    assert!(e.owns_child(&server(PY), &cf, &h));
    assert!(e.owns_child(&server(UV_PY), &cf, &h));
    assert!(e.owns_child(&p(PY, &[PY, "-m", "serve.server", "--engine-bin", &EXE.to_uppercase()]), &cf, &h));
    assert!(e.owns_child(&p(EXE, &[EXE, "engine"]), &cf, &h));
    assert!(e.owns_child(&p(&format!(r"{ROOT}\bin\basalt-vision.exe"), &[]), &cf, &h));
    // not owned: another install's basalt, a tool in the root, a python elsewhere, unknown exe
    assert!(!e.owns_child(&p(OTHER_EXE, &[OTHER_EXE, "engine"]), &cf, &h));
    assert!(!e.owns_child(&p(&format!(r"{ROOT}\tools\notepad.exe"), &[]), &cf, &h));
    assert!(!e.owns_child(&p(r"C:\Python314\python.exe", &[]), &cf, &h));
    // not owned: the install's python running anything but its server for THIS basalt.exe
    assert!(!e.owns_child(&p(PY, &[PY, "tool.py"]), &cf, &h), "a script run with the install's python");
    assert!(!e.owns_child(&p(PY, &[PY, "-m", "serve.server"]), &cf, &h), "no --engine-bin: not provably ours");
    assert!(!e.owns_child(&p(PY, &[PY, "-m", "serve.server", "--engine-bin", OTHER_EXE]), &cf, &h));
    assert!(!e.owns_child(&p(PY, &[PY, "-m", "serve.server_x", "--engine-bin", EXE]), &cf, &h));
    assert!(!e.owns_child(&p(PY, &[PY, "-c", "-m serve.server --engine-bin x", "--engine-bin", EXE]), &cf, &h));
    assert!(!e.owns_child(&p(r"C:\Apps\tool.exe", &[r"C:\Apps\tool.exe", "-m", "serve.server", "--engine-bin", EXE]),
                          &cf, &h), "not a python");
    let mut unknown = p(PY, &[]);
    unknown.exe = None;
    assert!(!e.owns_child(&unknown, &cf, &h));
}

#[test]
fn the_port_helper_is_only_this_installs_python_server() {
    let (e, h, cf) = (BasaltEngine, host(), cfg());
    let full = |py: &str, bin: &str| proc("python.exe", py, &[py, "-m", "serve.server", "--engine-bin", bin]);
    assert!(e.listener_helper(&full(UV_PY, EXE), &cf, &h), "the live listener");
    assert!(e.listener_helper(&full(PY, EXE), &cf, &h));
    assert!(!e.listener_helper(&full(UV_PY, OTHER_EXE), &cf, &h), "another install's server");
    assert!(!e.listener_helper(&proc("python.exe", UV_PY, &[UV_PY, "app.py"]), &cf, &h));
    assert!(!e.listener_helper(&proc("basalt.exe", EXE, &[EXE, "serve", PACK]), &cf, &h), "the server itself is not");
    let tool = r"C:\Apps\tool.exe";
    assert!(!e.listener_helper(&proc("tool.exe", tool, &[tool, "-m", "serve.server", "--engine-bin", EXE]), &cf, &h),
            "the server's arguments in a program that is not a python");
    let strata_py = r"C:\AI\Strata\.venv\Scripts\python.exe";
    assert!(!e.listener_helper(&proc("python.exe", strata_py, &[strata_py, r"C:\AI\Strata\serve\server.py"]), &cf, &h));
    let mut hidden = full(UV_PY, EXE);
    hidden.cmdline = None;
    assert!(!e.listener_helper(&hidden, &cf, &h), "unreadable: no");
    assert!(!e.listener_helper(&full(UV_PY, EXE), &json!({"launch_cmd": [], "port": 8090}), &h), "no basalt.exe set");
}

#[test]
fn a_root_too_wide_to_prove_anything_owns_no_python() {
    // basalt.exe kept in a drive root's bin: the "root" is C:\ itself, so "python under the root" proves nothing
    let (e, h) = (BasaltEngine, host());
    let exe = r"C:\bin\basalt.exe";
    let cf = cfg_with(&s(&[exe, "serve", PACK, "--port", "8090"]));
    let py = proc("python.exe", r"C:\Python314\python.exe", &[]);
    assert!(!e.owns_child(&py, &cf, &h));
    assert!(!e.protects_process(None, Some(r"C:\Games\game.exe"), &cf, &h));
    assert!(e.owns_child(&proc("basalt.exe", exe, &[]), &cf, &h), "the engine beside it still ends with it");
}

#[test]
fn api_key_header_only_when_clean() {
    let e = BasaltEngine;
    assert!(e.request_headers(&json!({})).is_empty());
    assert_eq!(e.request_headers(&json!({"api_key": " k "})), vec![("Authorization".into(), "Bearer k".into())]);
    assert!(e.request_headers(&json!({"api_key": "a\r\nX: y"})).is_empty());
}
