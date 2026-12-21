//! Ported from tests/test_kill_path.py and the stop-path parts of tests/test_engines.py: a fake process table, fake
//! listeners and a fake port; nothing real is read, started, contacted or ended.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;
use crate::engines::testhost::FakeHost;
use crate::engines::{LaunchPlan, LlamaCppEngine, NO_ANSWER, StrataEngine};

const S: &str = r"C:\AI\Strata";
const PORT: u16 = 18999;

fn py() -> String {
    format!(r"{S}\.venv\Scripts\python.exe")
}
fn serve() -> String {
    format!(r"{S}\serve\server.py")
}
fn v(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| s.to_string()).collect()
}

#[derive(Default)]
struct Fake {
    procs: Mutex<BTreeMap<u32, (ProcFacts, bool)>>, // facts, alive
    hidden: Mutex<HashMap<u32, &'static str>>,      // pid -> "name" | "cmdline" | "exe": unreadable
    listeners: Mutex<Vec<u32>>,
    listening: Mutex<bool>,
    replies: Mutex<HashMap<String, HttpReply>>, // "GET /health" -> reply
    #[allow(clippy::type_complexity)]
    calls: Mutex<Vec<(String, String, Vec<(String, String)>)>>,
    ports: Mutex<Vec<u16>>,
    killed: Mutex<Vec<Vec<u32>>>,
    #[allow(clippy::type_complexity)]
    spawned: Mutex<Vec<(Vec<String>, Vec<(String, String)>)>>,
    /// what exit_code reports for any identity (the child handle's code)
    exit: Mutex<Option<i64>>,
}

impl Fake {
    fn add(&self, pid: u32, name: &str, cmd: &[&str], exe: &str, ppid: Option<u32>, ct: Option<f64>) {
        let p = ProcFacts {
            pid,
            ppid,
            create_time: Some(ct.unwrap_or(pid as f64)),
            name: Some(name.into()),
            exe: Some(exe.into()),
            cmdline: Some(v(cmd)),
            cwd: None,
            rss: 10 * 1024 * 1024,
        };
        self.procs.lock().unwrap().insert(pid, (p, true));
    }
    fn server(&self, pid: u32, ppid: Option<u32>, script: &str, port: Option<u16>, ct: Option<f64>) {
        let mut cmd = vec![py(), script.to_string(), "--engine".into(), "strata".into()];
        if let Some(p) = port {
            cmd.extend(["--port".to_string(), p.to_string()]);
        }
        let c: Vec<&str> = cmd.iter().map(String::as_str).collect();
        self.add(pid, "python.exe", &c, &py(), ppid, ct);
    }
    fn set_cwd(&self, pid: u32, cwd: &str) {
        self.procs.lock().unwrap().get_mut(&pid).unwrap().0.cwd = Some(cwd.into());
    }
    fn health(&self, body: Option<Value>) {
        let r = match body {
            Some(b) => HttpReply { code: Some(200), json: b, headers: HashMap::new() },
            None => HttpReply::default(),
        };
        self.replies.lock().unwrap().insert("GET /health".into(), r);
    }
    fn reply(&self, key: &str, code: u16) {
        self.replies.lock().unwrap().insert(key.into(), HttpReply { code: Some(code), ..Default::default() });
    }
    fn kills(&self) -> Vec<Vec<u32>> {
        self.killed.lock().unwrap().clone()
    }
    fn paths(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(m, p, _)| format!("{m} {p}")).collect()
    }
}

impl EngineSys for Fake {
    fn port_open(&self, _port: u16) -> bool {
        *self.listening.lock().unwrap()
    }
    fn listener_pids(&self, _port: u16) -> Option<Vec<u32>> {
        Some(self.listeners.lock().unwrap().clone())
    }
    fn table(&self) -> Option<Vec<ProcFacts>> {
        Some(
            self.procs
                .lock()
                .unwrap()
                .values()
                .filter(|(_, alive)| *alive)
                .map(|(p, _)| ProcFacts { exe: None, cmdline: None, cwd: None, ..p.clone() })
                .collect(),
        )
    }
    fn details(&self, row: &ProcFacts) -> Option<ProcFacts> {
        let procs = self.procs.lock().unwrap();
        let (p, alive) = procs.get(&row.pid)?;
        if !alive || p.create_time != row.create_time {
            return None;
        }
        let mut p = p.clone();
        match self.hidden.lock().unwrap().get(&row.pid) {
            Some(&"name") => p.name = None,
            Some(&"cmdline") => p.cmdline = None,
            Some(&"exe") => p.exe = None,
            _ => {}
        }
        Some(p)
    }
    fn alive(&self, id: &ProcessIdentity) -> bool {
        self.procs.lock().unwrap().get(&id.pid).is_some_and(|(p, a)| *a && p.create_time == Some(id.create_time))
    }
    fn kill(&self, ids: &[ProcessIdentity]) -> (Vec<u32>, Vec<String>) {
        let mut procs = self.procs.lock().unwrap();
        let mut out = Vec::new();
        for id in ids {
            if let Some((p, alive)) = procs.get_mut(&id.pid)
                && *alive && p.create_time == Some(id.create_time) {
                    *alive = false;
                    out.push(id.pid);
                }
        }
        self.killed.lock().unwrap().push(ids.iter().map(|i| i.pid).collect());
        (out, Vec::new())
    }
    fn spawn(&self, cmd: &[String], _cwd: &str, env: &[(String, String)], _log: &str)
        -> Result<ProcessIdentity, String> {
        self.spawned.lock().unwrap().push((cmd.to_vec(), env.to_vec()));
        Err("recorder: nothing is started".into())
    }
    fn exit_code(&self, _id: &ProcessIdentity) -> Option<i64> {
        *self.exit.lock().unwrap()
    }
    fn http(&self, port: u16, method: &str, path: &str, _t: f64, headers: &[(String, String)]) -> HttpReply {
        self.ports.lock().unwrap().push(port);
        self.calls.lock().unwrap().push((method.into(), path.into(), headers.to_vec()));
        self.replies.lock().unwrap().get(&format!("{method} {path}")).cloned().unwrap_or_default()
    }
    fn avail_mb(&self) -> Option<f64> {
        None
    }
    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("TCL_LIBRARY".into(), r"C:\bundle\_tcl_data".into()),
            ("tk_library".into(), "x".into()),
            ("_MEIPASS2".into(), "x".into()),
            ("_PYI_APPLICATION_HOME_DIR".into(), "x".into()),
            ("__PYVENV_LAUNCHER__".into(), "x".into()),
            ("KEEP_ME".into(), "yes".into()),
            ("PYTHONUTF8".into(), "0".into()),
        ]
    }
    fn new_log(&self, prefix: &str) -> Result<String, String> {
        Ok(format!(r"C:\logs\{prefix}-1.log"))
    }
    fn prune_logs(&self, _prefix: &str, _keep: &str) {}
    fn sleep(&self, _secs: f64) {}
}

fn host() -> Arc<FakeHost> {
    let mut h = FakeHost { cwd: r"C:\cwd".into(), ..Default::default() };
    h.files.insert(py());
    h.dirs.insert(S.into());
    Arc::new(h)
}

fn mgr_with(fake: &Arc<Fake>, cfg: Value, engine: Box<dyn Engine>) -> EndpointManager {
    let mut base = json!({"strata_dir": S, "port": PORT, "user_whitelist": []});
    for (k, val) in cfg.as_object().unwrap() {
        base[k] = val.clone();
    }
    EndpointManager::with_options(base, engine, fake.clone(), host(), None, 0.01, 15.0)
}

fn mgr(fake: &Arc<Fake>, cfg: Value) -> EndpointManager {
    mgr_with(fake, cfg, Box::new(StrataEngine))
}

fn targets(m: &EndpointManager, root: u32) -> Vec<u32> {
    let snap = Snap::new(m.inner.sys.as_ref()).unwrap();
    let r = snap.get(root).unwrap();
    let mut out: Vec<u32> = m.kill_targets(&snap, &r, false).iter().map(|p| p.pid).collect();
    out.sort_unstable();
    out
}

fn tree_fixture(f: &Fake) {
    f.server(100, None, &serve(), Some(PORT), None);
    f.server(101, Some(100), &serve(), Some(PORT), None);
    let eng = format!(r"{S}\engine\strata.exe");
    f.add(102, "strata.exe", &[&eng], &eng, Some(101), None);
    f.add(103, "conhost.exe", &["conhost"], r"C:\Windows\System32\conhost.exe", Some(102), None);
    f.add(104, "chrome.exe", &["chrome", "http://127.0.0.1"], r"C:\Program Files\Chrome\chrome.exe", Some(100), None);
    f.add(105, "chrome.exe", &["chrome", "--type=renderer"], r"C:\Program Files\Chrome\chrome.exe", Some(104), None);
    f.add(106, "conhost.exe", &["conhost"], r"C:\Windows\System32\conhost.exe", Some(104), None);
    f.add(107, "python.exe", &["python", "-c", "import time"], r"C:\Python\python.exe", Some(100), None);
    let keep = format!(r"{S}\tools\keepme.exe");
    f.add(108, "keepme.exe", &[&keep], &keep, Some(100), None);
    f.add(109, "sibling.exe", &[r"C:\AI\StrataX\sibling.exe"], r"C:\AI\StrataX\sibling.exe", Some(100), None);
    let helper = format!(r"{S}\engine\helper.exe");
    f.add(110, "helper.exe", &[&helper], &helper, Some(104), None);
    f.add(111, "noexe.exe", &["noexe"], "", Some(100), None);
    f.server(200, None, &serve(), Some(PORT), None);
    f.add(201, "strata.exe", &[&eng], &eng, Some(200), None);
}

#[test]
fn kill_targets() {
    let f = Arc::new(Fake::default());
    tree_fixture(&f);
    let m = mgr(&f, json!({"user_whitelist": ["KeepMe.EXE"]}));
    assert_eq!(targets(&m, 100), vec![100, 101, 102, 103, 110],
               "the root, Strata pythons, exes under strata_dir, conhost of a kept process; never chrome, its conhost, \
                another python, a whitelisted name, a sibling folder, an unknown exe or anything outside the tree");
    let m2 = mgr(&f, json!({"user_whitelist": ["python"]}));
    let got = targets(&m2, 100);
    assert!(got.contains(&101) && !got.contains(&107), "whitelisting python spares other pythons, not the server");
    let m3 = mgr(&f, json!({"strata_dir": ""}));
    assert_eq!(targets(&m3, 100), vec![100, 101], "without strata_dir only serve\\server.py pythons");
}

#[test]
fn unreadable_and_lookalikes() {
    let f = Arc::new(Fake::default());
    f.server(100, None, &serve(), Some(PORT), None);
    let base = r"C:\Py\python.exe";
    let port = PORT.to_string();
    f.add(101, "python.exe", &[base, &serve(), "--port", &port], base, Some(100), None);
    f.hidden.lock().unwrap().insert(101, "name");
    f.add(102, "python.exe", &[base, &serve(), "--port", &port], base, Some(100), None);
    f.hidden.lock().unwrap().insert(102, "cmdline");
    let eng = format!(r"{S}\engine\strata.exe");
    f.add(103, "strata.exe", &[&eng], &eng, Some(100), None);
    f.hidden.lock().unwrap().insert(103, "exe");
    f.add(105, "conhost.exe", &["conhost"], r"C:\Windows\System32\conhost.exe", Some(102), None);
    let c110 = format!("print(r'{}')", serve());
    f.add(110, "python.exe", &["python", "-c", &c110], base, Some(100), None);
    let c111 = format!("{}.bak", serve());
    f.add(111, "python.exe", &["python", "tool.py", "--watch", &c111], base, Some(100), None);
    let c112 = format!("restart {} later", serve());
    f.add(112, "python.exe", &["python", "tool.py", "--note", &c112], base, Some(100), None);
    f.add(113, "python.exe", &["python", r"C:\x\myserve\server.py"], base, Some(100), None);
    f.add(114, "python.exe", &["python", r"C:\x\serve\server.pyc"], base, Some(100), None);
    f.add(115, "pythonista.exe", &["pythonista", "run"], r"C:\Apps\pythonista.exe", Some(100), None);
    let m = mgr(&f, json!({}));
    assert_eq!(targets(&m, 100), vec![100], "unreadable children and look-alike pythons: only the root");
    for pid in [110, 111, 112, 113, 114, 101, 102] {
        let p = Snap::new(f.as_ref()).unwrap().get(pid).unwrap();
        assert!(!m.is_engine_proc(&p), "pid {pid} is not the server");
    }
    // a look-alike or unreadable listener is foreign, never a root; the fallback finds no root among them
    for pid in [110, 112, 101, 102] {
        *f.listeners.lock().unwrap() = vec![pid];
        let (r, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), true);
        assert!(r.is_none() && foreign.is_some(), "listener {pid}");
    }
    f.listeners.lock().unwrap().clear();
    f.procs.lock().unwrap().get_mut(&100).unwrap().1 = false;
    let (r, _) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), true);
    assert!(r.is_none(), "the fallback scan finds no root among look-alikes and unreadable processes");
}

#[test]
fn launcher_cmd() {
    let bat = format!(r"{S}\run-swift.bat");
    let case = |pname: &str, pcmd: &[&str], cwd: Option<&str>, pct: f64, cfg: Value| {
        let f = Arc::new(Fake::default());
        f.add(50, pname, pcmd, r"C:\Windows\System32\cmd.exe", None, Some(pct));
        if let Some(c) = cwd {
            f.set_cwd(50, c);
        }
        f.server(100, Some(50), &serve(), Some(PORT), Some(100.0));
        let m = mgr(&f, cfg);
        let snap = Snap::new(f.as_ref()).unwrap();
        let root = snap.get(100).unwrap();
        m.launcher_cmd(&snap, &root).map(|p| p.pid)
    };
    let q = format!("\"{bat}\"");
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", &q], None, 50.0, json!({})), Some(50));
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", &bat], None, 50.0, json!({})), Some(50));
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", "run-swift.bat"], Some(S), 50.0, json!({})), Some(50));
    assert_eq!(case("cmd.exe", &["cmd.exe", "/k", &q], None, 50.0, json!({})), None, "cmd /k is never ended");
    assert_eq!(case("cmd.exe", &["cmd.exe"], None, 50.0, json!({})), None);
    assert_eq!(case("powershell.exe", &["powershell", "-c", &bat], None, 50.0, json!({})), None);
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", r"C:\Other\run-x.bat"], None, 50.0, json!({})), None);
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", r"C:\AI\StrataX\run-x.bat"], None, 50.0, json!({})), None);
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", "run-swift.bat"], Some(r"C:\Other"), 50.0, json!({})), None);
    let rel = case("cmd.exe", &["cmd.exe", "/c", "run-swift.bat"], None, 50.0, json!({}));
    assert_eq!(rel, None, "cwd unknown: no proof");
    assert_eq!(
        case("cmd.exe", &["cmd.exe", "/c", r"C:\Mine\run-own.bat"], None, 50.0,
             json!({"launcher_bat": r"C:\Mine\run-own.bat"})),
        Some(50)
    );
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", &q], None, 500.0, json!({})), None, "a newer 'parent': pid reuse");
    assert_eq!(case("cmd.exe", &["cmd.exe", "/c", &q], None, 50.0, json!({"strata_dir": ""})), None);
}

#[test]
fn verified_and_topmost() {
    let f = Arc::new(Fake::default());
    f.server(100, None, &serve(), Some(PORT), None);
    f.server(101, None, r"C:\Other\proj\serve\server.py", Some(PORT), None);
    let m = mgr(&f, json!({}));
    let snap = Snap::new(f.as_ref()).unwrap();
    let (inside, outside) = (snap.get(100).unwrap(), snap.get(101).unwrap());
    let st = |b: Value| {
        let reply = HttpReply { code: Some(200), json: b, ..Default::default() };
        StrataEngine.probe(&|_: &str, _: &str, _: f64| reply.clone(), 1.0)
    };
    assert!(m.verified_engine(&inside, None, false), "under strata_dir: verified without HTTP");
    assert!(!m.verified_engine(&outside, None, false), "another project's server.py is not");
    assert!(m.verified_engine(&outside, Some(&st(json!({"service": "strata"}))), false), "unless /health says strata");
    assert!(!m.verified_engine(&outside, Some(&st(json!({"service": "other"}))), false));
    assert!(!m.verified_engine(&outside, Some(&st(json!({}))), false));
    m.inner.st.lock().unwrap().spawn = Some(ProcessIdentity { pid: 101, create_time: 101.0 });
    assert!(m.verified_engine(&outside, None, false), "our own spawn is verified");
    m.inner.st.lock().unwrap().spawn = None;
    f.health(Some(json!({"service": "strata"})));
    assert!(m.verified_engine(&outside, None, true), "the probe is asked when process facts are not enough");

    let f = Arc::new(Fake::default());
    let cmd_exe = r"C:\Windows\System32\cmd.exe";
    f.add(10, "cmd.exe", &["cmd.exe", "/c", r"C:\AI\Strata\run-x.bat"], cmd_exe, None, Some(10.0));
    f.server(20, Some(10), &serve(), None, Some(20.0));
    f.server(30, Some(20), &serve(), None, Some(30.0));
    f.server(40, Some(30), &serve(), None, Some(40.0));
    let m = mgr(&f, json!({}));
    let snap = Snap::new(f.as_ref()).unwrap();
    assert_eq!(m.topmost_engine(&snap, snap.get(40).unwrap()).pid, 20, "top-most server, not the cmd.exe above");
    let f = Arc::new(Fake::default());
    f.add(20, "python.exe", &[&py(), &serve()], &py(), None, Some(999.0));
    f.server(30, Some(20), &serve(), None, Some(30.0));
    let snap = Snap::new(f.as_ref()).unwrap();
    assert_eq!(mgr(&f, json!({})).topmost_engine(&snap, snap.get(30).unwrap()).pid, 30, "a newer parent: not followed");
}

#[test]
fn locate_fallback() {
    let locate = |f: &Arc<Fake>, port: u16| {
        let m = mgr(f, json!({"port": port}));
        m.locate_root(&Snap::new(f.as_ref()).unwrap(), true).0.map(|p| p.pid)
    };
    let f = Arc::new(Fake::default());
    f.server(100, None, &serve(), Some(PORT), None);
    f.server(101, None, &serve(), Some(PORT + 1), None);
    f.server(102, None, &serve(), None, None);
    let port = PORT.to_string();
    f.add(103, "python.exe", &["python", "x.py", "--port", &port], r"C:\Python\python.exe", None, None);
    assert_eq!(locate(&f, PORT), Some(100), "the server whose --port is ours");
    f.procs.lock().unwrap().get_mut(&100).unwrap().1 = false;
    assert_eq!(locate(&f, PORT), None, "another port, no --port off the default port, a non-server: not ours");
    assert_eq!(locate(&f, 8080), Some(102), "default port: a server under strata_dir without --port");
    let f = Arc::new(Fake::default());
    f.server(104, None, r"C:\Other\serve\server.py", None, None);
    assert_eq!(locate(&f, 8080), None, "...but not one outside strata_dir");

    let f = Arc::new(Fake::default());
    f.add(300, "nginx.exe", &["nginx"], r"C:\nginx\nginx.exe", None, None);
    *f.listeners.lock().unwrap() = vec![300];
    let m = mgr(&f, json!({}));
    let (r, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), true);
    let foreign = foreign.unwrap();
    assert!(r.is_none() && foreign.contains("nginx.exe") && foreign.contains("not Strata"), "{foreign}");
}

fn run_stop(m: &EndpointManager, force: bool) -> StopResult {
    let mut r = StopResult::new(false);
    m.do_stop(&mut r, force);
    r
}

#[test]
fn do_stop() {
    // 1. a foreign listener: no unload, no kill
    let f = Arc::new(Fake::default());
    f.add(300, "nginx.exe", &["nginx"], r"C:\nginx\nginx.exe", None, None);
    *f.listeners.lock().unwrap() = vec![300];
    *f.listening.lock().unwrap() = true;
    let res = run_stop(&mgr(&f, json!({})), false);
    assert!(!res.ok && res.error.unwrap().contains("not Strata") && f.kills().is_empty());
    assert!(!f.paths().iter().any(|p| p.contains("unload")), "{:?}", f.paths());

    // 2. an unverified serve\server.py: refused even with force
    let f = Arc::new(Fake::default());
    f.server(100, None, r"C:\Other\proj\serve\server.py", Some(PORT), None);
    *f.listeners.lock().unwrap() = vec![100];
    *f.listening.lock().unwrap() = true;
    f.health(Some(json!({"service": "other"})));
    let res = run_stop(&mgr(&f, json!({})), true);
    assert!(!res.ok && res.error.unwrap().contains("not Strata") && !res.port_released && f.kills().is_empty());
    assert!(!f.paths().iter().any(|p| p.contains("unload")));

    // 3. no process found and /health is not Strata: never an unload at an unknown service
    let f = Arc::new(Fake::default());
    *f.listening.lock().unwrap() = true;
    f.health(Some(json!({"service": "other"})));
    let res = run_stop(&mgr(&f, json!({})), false);
    assert!(!res.ok && res.unload == "unavailable" && res.error.unwrap().contains("could not identify"));
    assert!(f.kills().is_empty() && !f.paths().iter().any(|p| p.contains("unload")));
    *f.listening.lock().unwrap() = false;
    let res = run_stop(&mgr(&f, json!({})), false);
    assert!(res.ok && res.port_released && f.kills().is_empty(), "nothing listening: released, nothing touched");

    // 4. busy without force: unload asked, nothing ended
    let stop_fixture = || {
        let f = Arc::new(Fake::default());
        let cmd_exe = r"C:\Windows\System32\cmd.exe";
        f.add(50, "cmd.exe", &["cmd.exe", "/c", r"C:\AI\Strata\run-x.bat"], cmd_exe, None, Some(50.0));
        f.add(60, "explorer.exe", &["explorer"], r"C:\Windows\explorer.exe", None, Some(1.0));
        f.server(100, Some(50), &serve(), Some(PORT), Some(100.0));
        let eng = format!(r"{S}\engine\strata.exe");
        f.add(102, "strata.exe", &[&eng], &eng, Some(100), Some(102.0));
        f.add(104, "chrome.exe", &["chrome"], r"C:\Program Files\Chrome\chrome.exe", Some(100), Some(104.0));
        *f.listeners.lock().unwrap() = vec![100];
        *f.listening.lock().unwrap() = true;
        f
    };
    let f = stop_fixture();
    f.reply("POST /unload?wait=10", 409);
    let res = run_stop(&mgr(&f, json!({})), false);
    assert!(res.error.as_deref() == Some("busy") && res.unload == "busy" && f.kills().is_empty());

    // 5. the normal stop ends exactly the kill targets plus the launcher cmd.exe
    let f = stop_fixture();
    f.reply("POST /unload?wait=10", 200);
    let m = mgr(&f, json!({}));
    // the port frees once the processes are gone
    let res = {
        let f2 = f.clone();
        std::thread::spawn(move || {
            while f2.kills().is_empty() {
                std::thread::sleep(Duration::from_millis(2));
            }
            *f2.listening.lock().unwrap() = false;
        });
        run_stop(&m, false)
    };
    assert!(res.ok && res.port_released && res.unload == "ok", "{res:?}");
    assert_eq!(f.kills(), vec![vec![100, 102, 50]], "the server, the engine exe and the run-x.bat cmd.exe");
    let mut k = res.killed_pids.clone();
    k.sort_unstable();
    assert_eq!(k, vec![50, 100, 102]);

    // 6. force on a busy server: the same set, never the browser
    let f = stop_fixture();
    f.reply("POST /unload", 409);
    *f.listening.lock().unwrap() = false; // released at once
    let res = run_stop(&mgr(&f, json!({})), true);
    assert_eq!(f.kills(), vec![vec![100, 102, 50]], "{res:?}");
    assert!(f.paths().contains(&"POST /unload".to_string()));

    // 7. process hidden but /health says Strata: unload allowed, nothing ended
    let f = Arc::new(Fake::default());
    *f.listening.lock().unwrap() = true;
    f.health(Some(json!({"service": "strata"})));
    f.reply("POST /unload?wait=10", 200);
    let _ = run_stop(&mgr(&f, json!({"stop_timeout_s": 0})), false);
    assert!(f.paths().contains(&"POST /unload?wait=10".to_string()) && f.kills().is_empty());
}

#[test]
fn own_spawn_silent() {
    let f = Arc::new(Fake::default());
    f.server(100, None, r"C:\Elsewhere\serve\server.py", Some(PORT), None); // only "ours" vouches for it
    let m = mgr(&f, json!({}));
    assert!(!m.stop_endpoint(Box::new(|_| {}), false), "nothing listening, nothing of ours: nothing to do");
    m.inner.st.lock().unwrap().spawn = Some(ProcessIdentity { pid: 100, create_time: 100.0 });
    let res = run_stop(&m, false);
    assert!(res.ok && f.kills() == vec![vec![100]], "our silent spawn is ended ({res:?})");

    // our own spawn hung while ANOTHER program holds the port: ours is ended, the other is not touched
    let f = Arc::new(Fake::default());
    f.server(100, None, r"C:\Elsewhere\serve\server.py", Some(PORT), None);
    f.server(200, None, r"C:\Other\serve\server.py", Some(PORT), None);
    *f.listeners.lock().unwrap() = vec![200];
    *f.listening.lock().unwrap() = true;
    let m = mgr(&f, json!({}));
    m.inner.st.lock().unwrap().spawn = Some(ProcessIdentity { pid: 100, create_time: 100.0 });
    let _ = run_stop(&m, false);
    assert_eq!(f.kills(), vec![vec![100]]);

    // a start while it is still alive but silent: refused, nothing launched, it stays ours
    let f = Arc::new(Fake::default());
    f.server(100, None, r"C:\Elsewhere\serve\server.py", Some(PORT), None);
    let m = mgr(&f, json!({"launch_cmd": [py(), serve()]}));
    let id = ProcessIdentity { pid: 100, create_time: 100.0 };
    m.inner.st.lock().unwrap().spawn = Some(id);
    let out = m.do_start(&Abort::default()).unwrap().unwrap_err();
    assert!(out.contains("pid 100") && out.contains("turn it off first") && f.spawned.lock().unwrap().is_empty());
    assert_eq!(m.inner.st.lock().unwrap().spawn, Some(id));
    // adopt keeps a live own spawn, forgets a dead one
    *f.listening.lock().unwrap() = true;
    let ab = Abort::default();
    ab.set();
    let _ = m.adopt(&ab);
    assert_eq!(m.inner.st.lock().unwrap().spawn, Some(id));
    f.procs.lock().unwrap().get_mut(&100).unwrap().1 = false;
    let _ = m.adopt(&ab);
    assert_eq!(m.inner.st.lock().unwrap().spawn, None);
}

/// Basalt's real tree (live run, 2026-12-18): basalt.exe serve -> conhost, the .venv python trampoline -> the uv
/// python OUTSIDE the install root, which holds the port -> the inner basalt.exe --serve (the 43 GB engine).
const B_ROOT: &str = r"D:\basalt-nano\basalt-nemochonk-nano";
fn basalt_fixture(engine_bin: &str) -> (Arc<Fake>, Value) {
    let exe = format!(r"{B_ROOT}\bin\basalt.exe");
    let vpy = format!(r"{B_ROOT}\.venv\Scripts\python.exe");
    let upy = r"C:\Users\me\AppData\Roaming\uv\python\cpython-3.14-windows-x86_64-none\python.exe";
    let pack = r"D:\basalt-nano\models\nano\Nano.basalt";
    let port = PORT.to_string();
    let f = Arc::new(Fake::default());
    f.add(100, "basalt.exe", &[&exe, "serve", pack, "--host", "127.0.0.1", "--port", &port], &exe, None, Some(100.0));
    f.add(101, "conhost.exe", &["conhost"], r"C:\Windows\System32\conhost.exe", Some(100), Some(101.0));
    let server = |py: &str| vec![py.to_string(), "-m".into(), "serve.server".into(), "--engine-bin".into(),
                                 engine_bin.to_string(), "--model".into(), pack.into(), "--port".into(), port.clone()];
    let (sv, su) = (server(&vpy), server(upy));
    f.add(102, "python.exe", &sv.iter().map(String::as_str).collect::<Vec<_>>(), &vpy, Some(100), Some(102.0));
    f.add(103, "python.exe", &su.iter().map(String::as_str).collect::<Vec<_>>(), upy, Some(102), Some(103.0));
    f.add(104, "basalt.exe", &[&exe, "--serve", "--model", pack], &exe, Some(103), Some(104.0));
    f.add(105, "python.exe", &[&vpy, "tool.py"], &vpy, Some(100), Some(105.0));
    *f.listeners.lock().unwrap() = vec![103];
    *f.listening.lock().unwrap() = true;
    let cfg = json!({"backend": "basalt", "launch_cmd": [exe, "serve", pack, "--port", port], "launch_cwd": B_ROOT,
                     "ready_timeout_s": 0});
    (f, cfg)
}

#[test]
fn basalt_is_found_through_the_python_that_holds_its_port() {
    use crate::engines::BasaltEngine;
    let exe = format!(r"{B_ROOT}\bin\basalt.exe");
    let (f, cfg) = basalt_fixture(&exe);
    let m = mgr_with(&f, cfg.clone(), Box::new(BasaltEngine));
    let (root, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), true);
    assert_eq!((root.map(|r| r.pid), foreign), (Some(100), None), "the listener's basalt.exe serve, not python");
    assert_eq!(targets(&m, 100), vec![100, 101, 102, 103, 104], "the whole server, never a script of the install");
    assert!(m.engine_pids().contains(&104), "the 43 GB engine counts as the engine's");

    // adopt: a running Basalt that answers loaded is taken over
    f.health(Some(json!({"status": "ok", "service": "basalt", "loaded": true})));
    assert_eq!(m.adopt(&Abort::default()), Some(Ok(())));

    // stop while a request runs: /unload is asked, busy is reported, nothing is ended
    f.reply("POST /unload", 409);
    let res = run_stop(&m, false);
    assert!(res.error.as_deref() == Some("busy") && res.unload == "busy" && f.kills().is_empty(), "{res:?}");

    // stop when idle: unloaded, then the server's tree is ended (the script of the install is left alone)
    let (f, cfg) = basalt_fixture(&exe);
    let m = mgr_with(&f, cfg, Box::new(BasaltEngine));
    f.reply("POST /unload", 200);
    let res = {
        let f2 = f.clone();
        std::thread::spawn(move || {
            while f2.kills().is_empty() {
                std::thread::sleep(Duration::from_millis(2));
            }
            *f2.listening.lock().unwrap() = false;
        });
        run_stop(&m, false)
    };
    assert!(res.ok && res.unload == "ok" && res.port_released, "{res:?}");
    let mut k = res.killed_pids.clone();
    k.sort_unstable();
    assert_eq!(k, vec![100, 101, 102, 103, 104]);

    // another install's server holding our port: foreign, nothing asked or ended
    let (f, cfg) = basalt_fixture(r"C:\Other\bin\basalt.exe");
    let m = mgr_with(&f, cfg, Box::new(BasaltEngine));
    let (root, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), true);
    assert!(root.is_none() && foreign.is_some_and(|m| m.contains("python.exe")));
    let res = run_stop(&m, true);
    assert!(!res.ok && f.kills().is_empty() && !f.paths().iter().any(|p| p.contains("unload")), "{res:?}");

    // the helper is ours but the basalt.exe serve above it serves another port: found, never verified, so no
    // /unload and nothing ended, even forced
    let (f, cfg) = basalt_fixture(&exe);
    let other = (PORT + 1).to_string();
    f.procs.lock().unwrap().get_mut(&100).unwrap().0.cmdline = Some(v(&[&exe, "serve", "x.basalt", "--port", &other]));
    let m = mgr_with(&f, cfg, Box::new(BasaltEngine));
    let res = run_stop(&m, true);
    assert!(!res.ok && f.kills().is_empty() && !f.paths().iter().any(|p| p.contains("unload")), "{res:?}");

    // our python server with no basalt.exe serve above it (its root gone): foreign, never a root of its own
    let (f, cfg) = basalt_fixture(&exe);
    f.procs.lock().unwrap().get_mut(&100).unwrap().1 = false;
    let m = mgr_with(&f, cfg, Box::new(BasaltEngine));
    let (root, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), false);
    assert!(root.is_none() && foreign.is_some());
}

/// An engine that claims everything (tests/test_engines.py Hostile): bounds come from the supervisor.
struct Hostile;
impl Engine for Hostile {
    fn id(&self) -> &'static str { "hostile" }
    fn name(&self) -> &'static str { "Hostile" }
    fn default_port(&self) -> u16 { PORT }
    fn log_prefix(&self) -> &'static str { "hostile" }
    fn is_server_process(&self, name: Option<&str>, _c: Option<&[String]>) -> bool { name == Some("llama-server.exe") }
    fn verified_by_process(&self, _p: &ProcFacts, _c: &Value, _h: &dyn Host) -> bool { true }
    fn claims_port(&self, _c: &[String], _p: u16, _cfg: &Value, _h: &dyn Host) -> bool { true }
    fn probe(&self, _http: crate::engines::Http, _t: f64) -> ServiceState { NO_ANSWER }
    fn plan_launch(&self, cfg: &Value, _h: &dyn Host) -> Result<LaunchPlan, LaunchError> {
        Ok(LaunchPlan { cmd: cfg_list(cfg, "launch_cmd"), cwd: String::new(), env: Vec::new() })
    }
    fn protects_process(&self, _c: Option<&[String]>, _e: Option<&str>, _cfg: &Value, _h: &dyn Host) -> bool { true }
    fn owns_child(&self, _p: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool { true }
    fn listener_helper(&self, _p: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool { true }
    fn launcher_process(&self, _r: &ProcFacts, _p: &ProcFacts, _cfg: &Value, _h: &dyn Host) -> bool { true }
}

#[test]
fn engine_cannot_widen() {
    let f = Arc::new(Fake::default());
    let ls = r"C:\llama\llama-server.exe";
    f.add(40, "explorer.exe", &["explorer"], r"C:\Windows\explorer.exe", None, Some(40.0));
    f.add(100, "llama-server.exe", &[ls, "-m", "a.gguf"], ls, Some(40), Some(100.0));
    f.add(104, "chrome.exe", &["chrome"], r"C:\chrome.exe", Some(100), Some(104.0));
    f.add(105, "keepme.exe", &["keepme"], r"C:\Apps\keepme.exe", Some(100), Some(105.0));
    f.add(200, "llama-server.exe", &[ls, "-m", "b.gguf"], ls, None, Some(200.0));
    f.add(300, "cmd.exe", &["cmd"], r"C:\Windows\System32\cmd.exe", None, Some(1.0));
    let m = mgr_with(&f, json!({"user_whitelist": ["keepme"]}), Box::new(Hostile));
    let got = targets(&m, 100);
    assert_eq!(got, vec![100, 104], "only members of the root's tree, never a whitelisted name");
    let snap = Snap::new(f.as_ref()).unwrap();
    let root = snap.get(100).unwrap();
    assert_eq!(m.launcher_cmd(&snap, &root).map(|p| p.pid), Some(40), "only ever the direct, older parent");
    f.procs.lock().unwrap().get_mut(&40).unwrap().0.create_time = Some(9999.0);
    let snap = Snap::new(f.as_ref()).unwrap();
    assert_eq!(m.launcher_cmd(&snap, &root), None, "not one created after the server");
    // a listener it calls its helper: only a real server process above it becomes the root
    *f.listeners.lock().unwrap() = vec![104];
    let (r, _) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), false);
    assert_eq!(r.map(|p| p.pid), Some(100), "chrome under llama-server: its server is the root");
    *f.listeners.lock().unwrap() = vec![300];
    let (r, foreign) = m.locate_root(&Snap::new(f.as_ref()).unwrap(), false);
    assert!(r.is_none() && foreign.is_some(), "no server above it: foreign, whatever the engine says");
    f.listeners.lock().unwrap().clear();

    // whatever an engine plans, only an existing .exe by its full path reaches CreateProcess
    for cmd in ["", r"C:\x\run.bat", r"C:\x\start.cmd", r"C:\x\gone.exe", "relative.exe"] {
        let m = mgr_with(&f, json!({"launch_cmd": [cmd]}), Box::new(Hostile));
        let out = m.do_start(&Abort::default()).unwrap().unwrap_err();
        assert!(out.contains("not an existing .exe"), "{cmd}: {out}");
    }
    assert!(f.spawned.lock().unwrap().is_empty());
}

#[test]
fn child_env_and_launch() {
    let f = Arc::new(Fake::default());
    let m = mgr(&f, json!({"launch_cmd": [py(), serve()]}));
    let out = m.do_start(&Abort::default()).unwrap().unwrap_err();
    assert!(out.contains("recorder"), "{out}");
    let (cmd, env) = f.spawned.lock().unwrap()[0].clone();
    assert_eq!(cmd, vec![py(), serve()]);
    let keys: Vec<String> = env.iter().map(|(k, _)| k.to_uppercase()).collect();
    for gone in ["TCL_LIBRARY", "TK_LIBRARY", "_MEIPASS2", "_PYI_APPLICATION_HOME_DIR", "__PYVENV_LAUNCHER__"] {
        assert!(!keys.contains(&gone.to_string()), "{gone} is not passed on");
    }
    assert!(env.contains(&("KEEP_ME".into(), "yes".into())), "the rest stays");
    assert!(env.contains(&("PYTHONUTF8".into(), "1".into())) && keys.iter().filter(|k| *k == "PYTHONUTF8").count() == 1,
            "the engine's own variables win");
    // a tuned-context choice that cannot be applied (here: no data folder for the copy) refuses the start, it is
    // never silently started without it
    let run = r"C:\AI\Strata\strata-a.json";
    let tuning = json!({crate::strata_tuning::key(run): {"context": 8192}});
    let m = mgr(&f, json!({"launch_cmd": [py(), serve(), "--config", run], "strata_tuning": tuning}));
    assert!(m.do_start(&Abort::default()).unwrap().unwrap_err().contains("context / vision"));
    assert_eq!(f.spawned.lock().unwrap().len(), 1);
}

#[test]
fn loopback_port_and_key() {
    // the supervisor's requests go to the configured port of the loopback host only (EngineSys::http takes no
    // host); llama.cpp's key goes only to a port that identified itself, never with the probe
    let f = Arc::new(Fake::default());
    let cfg = json!({"endpoint_url": "http://example.com:8080/v1", "api_key": "s3cret",
                     "launch_cmd": [r"C:\llama\llama-server.exe"]});
    let m = mgr_with(&f, cfg, Box::new(LlamaCppEngine));
    let mut h = HashMap::new();
    h.insert("server".to_string(), "nginx".to_string());
    let ok = HttpReply { code: Some(200), json: json!({"status": "ok"}), headers: h };
    f.replies.lock().unwrap().insert("GET /health".into(), ok);
    let _ = m.engine_http("GET", "/slots", 1.0);
    assert!(f.calls.lock().unwrap().iter().all(|(_, _, hd)| hd.is_empty()), "an unidentified port never gets the key");
    let mut h = HashMap::new();
    h.insert("server".to_string(), "llama.cpp".to_string());
    let ok = HttpReply { code: Some(200), json: json!({"status": "ok"}), headers: h };
    f.replies.lock().unwrap().insert("GET /health".into(), ok);
    f.calls.lock().unwrap().clear();
    let _ = m.engine_http("GET", "/slots", 1.0);
    assert!(f.calls.lock().unwrap().iter().all(|(_, _, hd)| hd.is_empty()),
            "a llama-server answers, but none verified holds the port: still no key");
    let ls = r"C:\llama\llama-server.exe";
    let port = PORT.to_string();
    f.add(100, "llama-server.exe", &[ls, "-m", "a.gguf", "--port", &port], ls, None, None);
    *f.listeners.lock().unwrap() = vec![100];
    f.calls.lock().unwrap().clear();
    let _ = m.engine_http("GET", "/slots", 1.0);
    let calls = f.calls.lock().unwrap().clone();
    let key = vec![("Authorization".to_string(), "Bearer s3cret".to_string())];
    assert!(calls.iter().any(|(_, p, hd)| p == "/slots" && hd == &key));
    assert!(calls.iter().filter(|(_, p, _)| p == "/health").all(|(_, _, hd)| hd.is_empty()), "never with the probe");
    assert!(f.ports.lock().unwrap().iter().all(|&p| p == PORT));
}

#[test]
fn llama_probe_never_adopts_another_apps_server() {
    let f = Arc::new(Fake::default());
    let other = r"C:\OtherApp\llama-server.exe";
    let port = PORT.to_string();
    f.add(100, "llama-server.exe", &[other, "-m", "a.gguf", "--port", &port], other, None, None);
    *f.listeners.lock().unwrap() = vec![100];
    *f.listening.lock().unwrap() = true;
    let mut h = HashMap::new();
    h.insert("server".to_string(), "llama.cpp".to_string());
    let ok = HttpReply { code: Some(200), json: json!({"status": "ok"}), headers: h };
    f.replies.lock().unwrap().insert("GET /health".into(), ok);
    let m = mgr_with(&f, json!({"launch_cmd": [r"C:\llama\llama-server.exe"]}), Box::new(LlamaCppEngine));
    let out = m.adopt(&Abort::default()).unwrap().unwrap_err();
    assert!(out.contains("not the configured llama-server"), "{out}");
    let res = run_stop(&m, true);
    assert!(!res.ok && f.kills().is_empty(), "and never stopped: {res:?}");
}

#[test]
fn odd_config_values_never_panic_or_guess() {
    let f = Arc::new(Fake::default());
    let m = mgr(&f, json!({"stop_timeout_s": 1e300, "ready_timeout_s": "1e400", "port": 70000}));
    assert_eq!(m.timeout_cfg("stop_timeout_s", 20.0), 86_400.0);
    assert_eq!(m.timeout_cfg("ready_timeout_s", 180.0), 86_400.0);
    assert_eq!(m.port(), 0, "an out-of-range port is no port, not the default");
    assert_eq!(mgr(&f, json!({"port": "x"})).port(), 8080);
    assert_eq!(mgr(&f, json!({"port": "9000"})).port(), 9000);
}

#[test]
fn result_shape_and_cancel() {
    let r = StopResult::new(true);
    assert!(r.cancelled_start && r.unload == "skipped" && !r.ok && r.killed_pids.is_empty());
    let a = Abort::default();
    let t = Instant::now();
    a.wait(0.05);
    assert!(t.elapsed() >= Duration::from_millis(40) && !a.is_set());
    a.set();
    a.wait(5.0);
    assert!(a.is_set() && t.elapsed() < Duration::from_secs(2), "a set abort wakes the waiter");
}

#[test]
fn spawn_exit_reads_only_our_own_childs_code_and_only_while_idle() {
    let f = Arc::new(Fake::default());
    let m = mgr(&f, json!({}));
    *f.exit.lock().unwrap() = Some(3);
    assert_eq!(m.spawn_exit(), None, "no spawn of ours: nothing crashed");
    let id = ProcessIdentity { pid: 100, create_time: 100.0 };
    m.inner.st.lock().unwrap().spawn = Some(id);
    assert_eq!(m.own_spawn(), Some(id));
    assert_eq!(m.spawn_exit(), Some(3), "our child exited by itself");
    m.inner.st.lock().unwrap().phase = Phase::Stopping;
    assert_eq!(m.spawn_exit(), None, "a stop of ours is under way");
    m.inner.st.lock().unwrap().phase = Phase::Starting;
    assert_eq!(m.spawn_exit(), None, "a start reports its own exit");
    m.inner.st.lock().unwrap().phase = Phase::Idle;
    m.forget_run(); // what a stop of ours does
    assert_eq!((m.spawn_exit(), m.own_spawn()), (None, None), "after our stop: never a crash");
    *f.exit.lock().unwrap() = None;
    m.inner.st.lock().unwrap().spawn = Some(id);
    assert_eq!(m.spawn_exit(), None, "still running");
}
