//! The install path on recorders (tests/test_update_controller.py test_install): a fake GitHub on 127.0.0.1 (port 0)
//! serves the release listing and the installer; the download goes into a fresh temporary folder; the installer is
//! checked by the real system::updater::launch_installer, whose spawner only records the argv (or fails). The
//! single-instance mutex, state.json and the exit are recorders. Nothing is started, nothing reaches GitHub, and the
//! real data and updates folders are never named.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::pyjson::PyValue;
use agent_start_core::update_controller::CheckNow;
use agent_start_core::updater::{Policy, REPO, UpdateInfo, sha256_hex};

use super::{DlEvent, InstallHost, SaveState, UpdateAction, UpdateCtl, VERSION, download_job};

const NAME: &str = "AgentStart-Setup-9.9.0.exe";
const INSTALL_DIR: &str = r"C:\Users\Some One\AppData\Local\Programs\Agent Start";
/// The Ed25519 base point: a valid public key, so the policy wants a signature (the "unsigned" case).
const SOME_KEY: [u8; 32] = [
    0x58, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
];

/// A host for the schedule tests: no download starts, nothing launches.
pub(super) fn inert_host() -> InstallHost {
    InstallHost {
        download: Box::new(|_, _, _| false),
        launch: Box::new(|_, _, _, _| Err("not in this test".into())),
        release_singleton: Box::new(|| {}),
        acquire_singleton: Box::new(|| {}),
        exit_later: Box::new(|_| {}),
        install_dir: None,
        cleanup: Box::new(|_| {}),
        toast: Box::new(|_, _| {}),
    }
}

// ------------------------------------------------------------------------------------------------ fake GitHub

#[derive(Clone)]
struct Route {
    body: Vec<u8>,
    /// write the body in pieces this big, sleeping between them (0: at once)
    chunk: usize,
    chunk_sleep_ms: u64,
}

struct Server {
    base: String,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    paths: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::default();
        let paths: Arc<Mutex<Vec<String>>> = Arc::default();
        let (r2, p2) = (routes.clone(), paths.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (r, p) = (r2.clone(), p2.clone());
                std::thread::spawn(move || serve(s, &r, &p));
            }
        });
        Server { base, routes, paths }
    }

    fn set(&self, path: &str, body: &[u8], chunk: usize, chunk_sleep_ms: u64) {
        self.routes.lock().unwrap().insert(path.into(), Route { body: body.to_vec(), chunk, chunk_sleep_ms });
    }

    fn asked(&self, path: &str) -> bool {
        self.paths.lock().unwrap().iter().any(|p| p == path)
    }
}

fn serve(s: TcpStream, routes: &Mutex<HashMap<String, Route>>, paths: &Mutex<Vec<String>>) {
    let mut rd = BufReader::new(s.try_clone().unwrap());
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if rd.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    paths.lock().unwrap().push(path.clone());
    let route = routes.lock().unwrap().get(&path).cloned();
    let mut w = s;
    let Some(r) = route else {
        let _ = w.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let out = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", r.body.len());
    if w.write_all(out.as_bytes()).is_err() {
        return;
    }
    if r.chunk == 0 {
        let _ = w.write_all(&r.body);
        return;
    }
    for c in r.body.chunks(r.chunk) {
        if w.write_all(c).and_then(|_| w.flush()).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(r.chunk_sleep_ms));
    }
}

fn asset_path(version: &str) -> String {
    format!("/{REPO}/releases/download/v{version}/AgentStart-Setup-{version}.exe")
}

/// The listing GitHub's API would give for `version`, its installer `size` bytes with digest `sha`.
fn listing(srv: &Server, version: &str, size: usize, sha: &str) -> Vec<u8> {
    serde_json::json!({
        "tag_name": format!("v{version}"), "draft": false, "prerelease": false,
        "html_url": format!("https://github.com/{REPO}/releases/tag/v{version}"),
        "assets": [{"name": format!("AgentStart-Setup-{version}.exe"), "size": size, "state": "uploaded",
                    "digest": format!("sha256:{sha}"),
                    "browser_download_url": format!("{}{}", srv.base, asset_path(version))}]
    })
    .to_string()
    .into_bytes()
}

fn info(srv: &Server, version: &str, b: &[u8]) -> UpdateInfo {
    UpdateInfo {
        version: version.into(),
        tag: format!("v{version}"),
        asset_name: format!("AgentStart-Setup-{version}.exe"),
        asset_url: format!("{}{}", srv.base, asset_path(version)),
        size: b.len() as u64,
        sha256: sha256_hex(b),
        page_url: format!("https://github.com/{REPO}/releases/tag/v{version}"),
        signature: String::new(),
    }
}

fn installer_bytes() -> Vec<u8> {
    let mut b = b"MZ".to_vec();
    b.extend((0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    b
}

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "agentstart-updctl-rs-{}-{}-{tag}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// system::updater::download is one-at-a-time per process: the tests that download take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------------------------------------ the rig

type Log = Rc<RefCell<Vec<String>>>;

struct Rig {
    u: UpdateCtl,
    log: Log,
    argv: Rc<RefCell<Vec<Vec<String>>>>,
    downloads: Rc<RefCell<u32>>,
    dir: PathBuf,
    srv: Server,
}

/// An UpdateCtl whose downloads go to the fake server (into a temporary folder) and whose installer start is the
/// real launch_installer with a spawner that records (or fails with `spawn_error`).
fn rig(available: bool, keys: Vec<[u8; 32]>, spawn_error: Option<&'static str>) -> Rig {
    let srv = Server::start();
    let dir = tmp("updates");
    let log: Log = Rc::default();
    let argv: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let downloads = Rc::new(RefCell::new(0u32));
    let policy = Policy {
        repo: REPO.into(),
        api_url: format!("{}/api", srv.base),
        download_base: srv.base.clone(),
        allow_local_http: true,
        keys,
    };
    let (l1, l2, l3, l4, l5) = (log.clone(), log.clone(), log.clone(), log.clone(), log.clone());
    let (d, n, av) = (dir.clone(), downloads.clone(), argv.clone());
    let host = InstallHost {
        download: Box::new(move |expected, stop, tx| {
            *n.borrow_mut() += 1;
            let (p, d) = (policy.clone(), d.clone());
            std::thread::spawn(move || {
                let ev = download_job(&p, VERSION, &expected, &d, &stop, &tx);
                let _ = tx.send(ev);
            });
            true
        }),
        launch: Box::new(move |path, sha, dest, a| {
            l1.borrow_mut().push("launch".into());
            let opts = agent_start_system::updater::LaunchOpts {
                install_dir: a.install_dir.as_deref(),
                log_path: Some(&a.log_path),
                wait_pid: Some(a.wait_pid),
            };
            let spawn = |v: &[String]| match spawn_error {
                Some(e) => Err(std::io::Error::other(e)),
                None => {
                    av.borrow_mut().push(v.to_vec());
                    Ok(())
                }
            };
            agent_start_system::updater::launch_installer(path, sha, dest, &opts, &spawn).map_err(|e| e.0)
        }),
        release_singleton: Box::new(move || l2.borrow_mut().push("release".into())),
        acquire_singleton: Box::new(move || l3.borrow_mut().push("acquire".into())),
        exit_later: Box::new(move |ms| l4.borrow_mut().push(format!("exit:{ms}"))),
        install_dir: Some(INSTALL_DIR.into()),
        cleanup: Box::new(|_| {}),
        toast: Box::new(|_, _| {}),
    };
    let save: SaveState = Box::new(move |k, v| {
        let what = if v == PyValue::Null { "null" } else { "set" };
        l5.borrow_mut().push(format!("save:{k}:{what}"));
    });
    // daily off: the schedule itself never asks the fake server; the tests set the offer
    let state = agent_start_core::pyjson::loads(r#"{"update_check": false}"#).unwrap();
    let u = UpdateCtl::with(&state, available, save, Box::new(|_, _| false), host);
    Rig { u, log, argv, downloads, dir, srv }
}

/// The rig's temporary download folder goes with it.
impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    /// Serve release `version` (listing and installer); the installer's listed digest is `sha` (None: the real one).
    fn serve(&self, version: &str, body: &[u8], sha: Option<&str>, chunk: usize, sleep_ms: u64) {
        let sha = sha.map_or_else(|| sha256_hex(body), str::to_string);
        self.srv.set("/api", &listing(&self.srv, version, body.len(), &sha), 0, 0);
        self.srv.set(&asset_path(version), body, chunk, sleep_ms);
    }

    fn offer(&mut self, version: &str, body: &[u8]) {
        self.u.sched.offer = Some(info(&self.srv, version, body));
    }

    /// Tick (with `quiet`) until `done` or 10 s.
    fn until(&mut self, quiet: bool, done: impl Fn(&UpdateCtl) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            self.u.tick(quiet);
            if done(&self.u) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

fn plain(p: &Path) -> String {
    let s = std::fs::canonicalize(p).unwrap().to_string_lossy().into_owned();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

// ------------------------------------------------------------------------------------------------ tests

#[test]
fn install_downloads_verifies_waits_for_a_quiet_moment_then_releases_launches_and_exits() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    r.serve("9.9.0", &body, None, 0, 0);
    r.offer("9.9.0", &body);
    assert_eq!(r.u.action(), UpdateAction::Install);
    r.u.install(false, "Strata");
    assert_eq!(r.u.line(), "Downloading update 9.9.0…");
    assert_eq!(r.u.action(), UpdateAction::Cancel);
    assert!(r.u.sched.updating && r.u.sched.offer_version().is_none(), "updating: the offer is hidden");
    assert_eq!(r.u.sched.check_now(), CheckNow::Busy, "no check while an update downloads");
    r.u.install(false, "Strata");
    assert_eq!(*r.downloads.borrow(), 1, "a second click starts nothing more");

    // downloaded and verified while the engine is starting: never launched mid-start, tried again each tick
    assert!(r.until(false, |u| u.ready.is_some()), "downloaded: {}", r.u.line());
    assert!(r.srv.asked("/api") && r.srv.asked(&asset_path("9.9.0")), "GitHub re-checked, then the installer");
    assert!(r.u.line().starts_with("Downloading update · "), "{}", r.u.line());
    for _ in 0..3 {
        r.u.tick(false);
    }
    assert!(r.log().is_empty(), "nothing saved, released or launched while busy: {:?}", r.log());
    assert_eq!(r.files(), [NAME], "the verified installer only (no .part)");

    // a quiet moment: pending saved, mutex released, installer launched, exit scheduled - in that order
    r.u.tick(true);
    assert_eq!(r.log(), ["save:update_pending:set", "release", "launch", "exit:400"]);
    let exe = plain(&r.dir.join(NAME));
    let log_path = r.dir.join("install.log").to_string_lossy().into_owned();
    assert_eq!(*r.argv.borrow(), [vec![
        exe,
        "/SILENT".into(),
        "/SUPPRESSMSGBOXES".into(),
        "/NORESTART".into(),
        "/RELAUNCH=1".into(),
        format!("/WAITPID={}", std::process::id()),
        format!("/DIR={INSTALL_DIR}"),
        format!("/LOG={log_path}"),
    ]]);
    assert!(r.u.sched.installing);
    assert!(r.u.installing_flag.get(), "the engine controller is told: no Turn on / off until the exit");
    assert_eq!(r.u.action(), UpdateAction::None);
    assert_eq!(r.u.line(), "Installing update · Agent Start restarts in a moment");
    assert_eq!(r.u.sched.check_now(), CheckNow::Busy);
    r.u.tick(true);
    assert_eq!(r.log().len(), 4, "launched once");
}

#[test]
fn a_download_whose_digest_does_not_match_never_installs() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    let wrong = "ab".repeat(32);
    r.serve("9.9.0", &body, Some(&wrong), 0, 0);
    r.u.sched.offer = Some(UpdateInfo { sha256: wrong.clone(), ..info(&r.srv, "9.9.0", &body) });
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| !u.sched.updating), "{}", r.u.line());
    assert_eq!(r.u.line(), "Update failed · sha256 mismatch");
    assert!(r.log().is_empty(), "nothing saved, released or launched: {:?}", r.log());
    assert!(r.argv.borrow().is_empty());
    assert!(r.files().is_empty(), "the .part is removed, nothing is kept: {:?}", r.files());
    assert_eq!(r.u.action(), UpdateAction::Install, "the offer stays: the user may try again");
}

#[test]
fn an_unsigned_release_is_never_downloaded() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, vec![SOME_KEY], None); // a build with release keys; the release has no .sig
    r.serve("9.9.0", &body, None, 0, 0);
    r.offer("9.9.0", &body);
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| !u.sched.updating), "{}", r.u.line());
    assert!(r.u.line().starts_with("Update failed · The update's signature"), "{}", r.u.line());
    assert!(!r.srv.asked(&asset_path("9.9.0")), "the installer was never asked for");
    assert!(r.log().is_empty() && r.files().is_empty(), "{:?} {:?}", r.log(), r.files());
}

#[test]
fn an_installer_that_does_not_start_takes_the_mutex_back_and_the_app_stays() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), Some("access denied"));
    r.serve("9.9.0", &body, None, 0, 0);
    r.offer("9.9.0", &body);
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| !u.sched.updating), "{}", r.u.line());
    assert_eq!(r.log(), ["save:update_pending:set", "release", "launch", "acquire", "save:update_pending:null"]);
    assert!(!r.log().iter().any(|e| e.starts_with("exit")), "no exit after a failed start");
    assert!(!r.u.sched.installing);
    assert!(!r.u.installing_flag.get(), "the app stays: the engine controller is not blocked");
    assert!(r.u.line().starts_with("Update failed · could not start installer"), "{}", r.u.line());
    assert_eq!(r.u.action(), UpdateAction::Install);
}

#[test]
fn nothing_starts_while_the_engine_starts_or_stops_or_in_a_workspace_build() {
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    r.offer("9.9.0", &body);
    r.u.install(true, "Strata");
    assert_eq!(r.u.line(), "Update waits until Strata has started or stopped");
    assert_eq!(*r.downloads.borrow(), 0);
    assert!(!r.u.sched.updating);
    assert_eq!(r.u.action(), UpdateAction::Install);

    let mut dev = rig(false, Vec::new(), None);
    dev.offer("9.9.0", &body); // cannot happen (no check runs), but even then
    assert_eq!(dev.u.action(), UpdateAction::None, "no Install action in a workspace build");
    dev.u.install(false, "Strata");
    dev.u.tick(true);
    assert_eq!(*dev.downloads.borrow(), 0, "a workspace build never downloads");
    assert!(dev.log().is_empty() && !dev.srv.asked("/api"));
}

#[test]
fn another_version_out_now_is_offered_instead_of_installed() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    r.serve("9.9.1", &body, None, 0, 0);
    r.offer("9.9.0", &body);
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| !u.sched.updating), "{}", r.u.line());
    assert_eq!(r.u.line(), "Update failed · 9.9.1 is out now - click again");
    assert!(!r.srv.asked(&asset_path("9.9.1")) && r.log().is_empty());
    assert_eq!(r.u.sched.offer.as_ref().map(|o| o.version.as_str()), Some("9.9.1"));
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| u.sched.installing), "{}", r.u.line());
    assert!(r.argv.borrow()[0][0].ends_with("AgentStart-Setup-9.9.1.exe"));
}

#[test]
fn cancel_stops_the_download_or_the_waiting_installer() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    r.serve("9.9.0", &body, None, 4096, 20); // a slow transfer
    r.offer("9.9.0", &body);
    r.u.install(false, "Strata");
    assert!(r.until(true, |u| u.line().starts_with("Downloading update · ")), "{}", r.u.line());
    r.u.cancel();
    assert!(r.until(true, |u| !u.sched.updating), "{}", r.u.line());
    assert_eq!(r.u.line(), "Update cancelled");
    assert!(r.log().is_empty() && r.files().is_empty(), "{:?} {:?}", r.log(), r.files());
    assert_eq!(r.u.action(), UpdateAction::Install);

    // downloaded, waiting for a quiet moment: Cancel means it is never started
    r.serve("9.9.0", &body, None, 0, 0);
    r.u.install(false, "Strata");
    assert!(r.until(false, |u| u.ready.is_some()), "{}", r.u.line());
    r.u.cancel();
    r.u.tick(true);
    assert_eq!(r.u.line(), "Update cancelled");
    assert!(r.log().is_empty() && r.argv.borrow().is_empty(), "{:?}", r.log());
}

#[test]
fn progress_is_shown_and_a_late_event_after_a_failure_changes_nothing() {
    let mut r = rig(true, Vec::new(), None);
    r.u.sched.offer = Some(UpdateInfo { version: "9.9.0".into(), ..Default::default() });
    // the recorded download host is replaced: events are fed by hand
    r.u.host.download = Box::new(|_, _, _| true);
    r.u.install(false, "Strata");
    r.u.dl_tx.send(DlEvent::Progress(25, 100)).unwrap();
    assert_eq!(r.u.tick(true), "Downloading update · 25%");
    r.u.dl_tx.send(DlEvent::Failed("download failed: HTTP 404".into(), None)).unwrap();
    assert_eq!(r.u.tick(true), "Update failed · download failed: HTTP 404");
    r.u.dl_tx.send(DlEvent::Progress(50, 100)).unwrap();
    assert_eq!(r.u.tick(true), "Update failed · download failed: HTTP 404");
    assert!(r.log().is_empty());
}

#[test]
fn the_first_click_asks_and_only_install_on_the_question_downloads() {
    let _s = serial();
    let body = installer_bytes();
    let mut r = rig(true, Vec::new(), None);
    r.offer("9.9.0", &body);
    r.u.ask(false, Some("Strata"), "Strata");
    assert_eq!(r.u.action(), UpdateAction::Confirm);
    let q = r.u.line();
    assert!(q.starts_with("Install v9.9.0 (") && q.ends_with("MB)? The app restarts; Strata keeps running"), "{q}");
    assert_eq!(*r.downloads.borrow(), 0, "asking downloads nothing");
    r.u.decline();
    assert_eq!(r.u.action(), UpdateAction::Install);
    assert!(!r.u.line().starts_with("Install v"), "the question is gone: {}", r.u.line());
    assert_eq!(*r.downloads.borrow(), 0, "Not now: nothing");
    // busy: no question, the line says to wait
    r.u.ask(true, None, "Strata");
    assert_eq!(r.u.action(), UpdateAction::Install);
    assert!(r.u.line().starts_with("Update waits until Strata"));
    // asked, then the offer changes: the answer does not install another version
    r.u.ask(false, None, "Strata");
    r.offer("9.9.1", &body);
    r.u.confirm(false, "Strata");
    assert_eq!(*r.downloads.borrow(), 0, "the question was about 9.9.0");
    // asked and confirmed: the download starts
    r.u.ask(false, None, "Strata");
    r.u.confirm(false, "Strata");
    assert_eq!(*r.downloads.borrow(), 1);
    assert_eq!(r.u.action(), UpdateAction::Cancel);
    r.u.cancel();
}
