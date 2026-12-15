//! End to end with everything real except the server: the Rust supervisor, the Windows side and the Strata rules
//! start tests/fixtures/fake_strata_server.py (copied to <temp>\serve\server.py, so it looks like Strata) on a
//! spare port, wait for it, read its status, stop it and check the port is free and its processes are gone.
//! The engine's real ports are never used; nothing but the fake (and the venv's interpreter it runs in) is started.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use agent_start_core::engines::StrataEngine;
use agent_start_core::metrics_store::{MAX_REQUESTS, MetricsStore, StrataPoller};
use agent_start_core::server_manager::{EndpointManager, EngineSys, Phase};
use agent_start_system::WinHost;
use agent_start_system::engine_sys::WinEngineSys;
use serde_json::json;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").canonicalize().unwrap()
}

fn engine_running() -> bool {
    // AGENTS.md rule 2: never next to the user's engine (fail closed when the table cannot be read)
    use agent_start_system::ProcessTable;
    let Some(t) = agent_start_system::WinProcessTable.snapshot() else { return true };
    t.iter().any(|p| p.name.eq_ignore_ascii_case("strata.exe") || p.name.eq_ignore_ascii_case("llama-server.exe"))
}

#[test]
fn start_status_stop_a_fake_strata() {
    let root = repo();
    let python = root.join(".venv").join("Scripts").join("python.exe");
    let fake = root.join("tests").join("fixtures").join("fake_strata_server.py");
    if !python.is_file() || !fake.is_file() {
        eprintln!("skipped: no .venv interpreter or fake server");
        return;
    }
    assert!(!engine_running(), "a real engine runs: refusing to start anything next to it");
    let tmp = std::env::temp_dir().join(format!("agentstart-e2e-{}", std::process::id()));
    let sdir = tmp.join("strata");
    std::fs::create_dir_all(sdir.join("serve")).unwrap();
    let serve = sdir.join("serve").join("server.py");
    std::fs::copy(&fake, &serve).unwrap();
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    assert!(port != 8080 && port != 9931);
    let cfg = json!({
        "backend": "strata", "strata_dir": sdir, "port": port, "ready_timeout_s": 60, "stop_timeout_s": 20,
        "launch_cmd": [python, serve, "--port", port.to_string(), "--model", "fake-e2e", "--load-delay", "1"],
        "user_whitelist": [],
    });
    let sys = Arc::new(WinEngineSys::new(tmp.join("logs")));
    let toasts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = toasts.clone();
    let m = EndpointManager::with_options(
        cfg,
        Box::new(StrataEngine),
        sys.clone(),
        Arc::new(WinHost),
        Some(Box::new(move |_t: &str, msg: &str| {
            seen.lock().unwrap().push(msg.to_string());
            true
        })),
        0.2,
        15.0,
    );
    assert!(!m.is_running());

    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    let (t1, t2) = (tx.clone(), tx);
    let (ready, failed) = (Box::new(move || t1.send(Ok(())).unwrap()), Box::new(move |e| t2.send(Err(e)).unwrap()));
    assert!(m.start_endpoint(ready, failed));
    assert_eq!(m.status().state, Phase::Starting);
    let got = rx.recv_timeout(Duration::from_secs(60)).expect("start callback");
    assert_eq!(got, Ok(()), "the fake Strata became ready");
    let st = m.status();
    assert_eq!(st.state, Phase::Active, "{st:?}");
    assert_eq!(st.model_id.as_deref(), Some("fake-e2e"));
    assert!(!st.adopted && st.log_path.as_deref().is_some_and(|p| p.contains("strata-")), "{st:?}");
    let pids = m.engine_pids();
    assert!(!pids.is_empty() && m.protected_pids().is_superset(&pids), "{pids:?}");
    assert!(m.engine_memory_mb().is_some_and(|mb| mb > 1.0));

    // the metrics path the window uses: the supervisor's engine_http (loopback, the engine's port) feeding the
    // ported poller and store
    let mut poller = StrataPoller::default();
    let mut store = MetricsStore::new(MAX_REQUESTS);
    let first = poller.poll(&|meth, path, t| m.engine_http(meth, path, t), true).expect("a /metrics answer");
    store.ingest(Some(&first), None);
    assert_eq!(store.model.as_deref(), Some("fake-e2e"));
    let added = m.engine_http("GET", "/_fake/add?n=3", 2.0);
    assert_eq!(added.code, Some(200), "the fake's test hook");
    let next = poller.poll(&|meth, path, t| m.engine_http(meth, path, t), false).expect("a second answer");
    assert_eq!(store.ingest(Some(&next), None), 3, "three finished requests reach the store");
    assert_eq!(store.decode_series().len(), 3);

    let (tx, rx) = mpsc::channel();
    assert!(m.stop_endpoint(Box::new(move |r| tx.send(r).unwrap()), false));
    let res = rx.recv_timeout(Duration::from_secs(60)).expect("stop callback");
    assert!(res.ok && res.released && res.port_released && res.unload == "ok", "{res:?}");
    let mut killed = res.killed_pids.clone();
    killed.sort_unstable();
    let mut want: Vec<u32> = pids.into_iter().collect();
    want.sort_unstable();
    assert_eq!(killed, want, "exactly the engine's processes were ended");
    assert!(!m.is_running() && m.status().state == Phase::Idle);
    for pid in &killed {
        let rows = sys.table().unwrap();
        let is_python = |n: &str| n.starts_with("python");
        let python_left = rows.iter().any(|r| r.pid == *pid && r.name.as_deref().is_some_and(is_python));
        assert!(!python_left, "pid {pid} is gone");
    }
    assert!(toasts.lock().unwrap().iter().any(|t| t.contains("fake-e2e unloaded")), "{:?}", toasts.lock().unwrap());
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Crash recovery end to end: the fake Strata this test started is ended by the test itself (the supervisor's own
/// spawn, by its proven pid + create time, never by name or port); the supervisor then reports its exit code, as
/// the window's crash state reads it, and a normal start brings it back.
#[test]
fn a_crashed_fake_strata_is_reported_and_restarts() {
    let root = repo();
    let python = root.join(".venv").join("Scripts").join("python.exe");
    let fake = root.join("tests").join("fixtures").join("fake_strata_server.py");
    if !python.is_file() || !fake.is_file() {
        eprintln!("skipped: no .venv interpreter or fake server");
        return;
    }
    assert!(!engine_running(), "a real engine runs: refusing to start anything next to it");
    let tmp = std::env::temp_dir().join(format!("agentstart-e2e-crash-{}", std::process::id()));
    let sdir = tmp.join("strata");
    std::fs::create_dir_all(sdir.join("serve")).unwrap();
    let serve = sdir.join("serve").join("server.py");
    std::fs::copy(&fake, &serve).unwrap();
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    assert!(port != 8080 && port != 9931);
    let cfg = json!({
        "backend": "strata", "strata_dir": sdir, "port": port, "ready_timeout_s": 60, "stop_timeout_s": 20,
        "launch_cmd": [python, serve, "--port", port.to_string(), "--model", "fake-crash", "--load-delay", "1"],
        "user_whitelist": [],
    });
    let sys = Arc::new(WinEngineSys::new(tmp.join("logs")));
    let m = EndpointManager::with_options(cfg, Box::new(StrataEngine), sys.clone(), Arc::new(WinHost), None, 0.2, 15.0);
    let start = |m: &EndpointManager| {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let (t1, t2) = (tx.clone(), tx);
        let (ready, failed) = (Box::new(move || t1.send(Ok(())).unwrap()), Box::new(move |e| t2.send(Err(e)).unwrap()));
        let ok = m.start_endpoint(ready, failed);
        assert!(ok);
        rx.recv_timeout(Duration::from_secs(60)).expect("start callback")
    };
    assert_eq!(start(&m), Ok(()));
    assert_eq!(m.spawn_exit(), None, "running: no exit");
    let own = m.own_spawn().expect("the fake this test started");
    // the "crash": this test ends its own fake, by its identity
    let (killed, errors) = sys.kill(&[own]);
    assert!(killed == vec![own.pid] && errors.is_empty(), "{killed:?} {errors:?}");
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while m.is_running() || m.spawn_exit().is_none() {
        assert!(std::time::Instant::now() < until, "the exit is seen");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(m.status().state, Phase::Idle);
    assert!(m.spawn_exit().is_some(), "the supervisor reports how its own child ended");
    // Restart: a normal start
    assert_eq!(start(&m), Ok(()));
    assert_eq!(m.status().state, Phase::Active);
    let (tx, rx) = mpsc::channel();
    assert!(m.stop_endpoint(Box::new(move |r| tx.send(r).unwrap()), false));
    let res = rx.recv_timeout(Duration::from_secs(60)).expect("stop callback");
    assert!(res.ok && res.released, "{res:?}");
    assert_eq!(m.spawn_exit(), None, "after our stop: no crash");
    let _ = std::fs::remove_dir_all(&tmp);
}
