//! The network and disk checks of tests/test_hf_download.py. Safe by construction: every request goes to a fake hub
//! and a fake download server on 127.0.0.1 port 0 started here (never huggingface.co, never an engine's port), and
//! files are written only in a temporary folder made here.

use super::*;
use agent_start_core::hf_download::FileKind;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;

// ------------------------------------------------------------------------------------------------ fake servers

#[derive(Clone, Default)]
struct Route {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// answer a Range request with 206 (else the whole body with 200)
    ranges: bool,
    /// send only this many body bytes, then close (Content-Length still says the whole)
    cut_at: Option<usize>,
    /// send this many body bytes, then wait this long before the rest
    stall: Option<(usize, u64)>,
    /// no Content-Length header at all
    no_length: bool,
    /// a Content-Range of our own for a 206
    content_range: Option<String>,
}

struct Server {
    base: String,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    seen: Arc<Mutex<Seen>>,
}

impl Server {
    fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::default();
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let (r, s) = (routes.clone(), seen.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (r, s) = (r.clone(), s.clone());
                std::thread::spawn(move || serve(c, &r, &s));
            }
        });
        Server { base, routes, seen }
    }
    fn route(&self, path: &str, r: Route) {
        self.routes.lock().unwrap().insert(path.into(), r);
    }
    fn paths(&self) -> Vec<String> {
        self.seen.lock().unwrap().iter().map(|(p, _)| p.clone()).collect()
    }
}

/// (path, headers) of every request seen
type Seen = Vec<(String, HashMap<String, String>)>;

fn serve(mut c: TcpStream, routes: &Mutex<HashMap<String, Route>>, seen: &Mutex<Seen>) {
    let mut rd = BufReader::new(c.try_clone().unwrap());
    let mut line = String::new();
    if rd.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut hdrs = HashMap::new();
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            hdrs.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    seen.lock().unwrap().push((path.clone(), hdrs.clone()));
    let route = routes.lock().unwrap().get(&path).cloned().unwrap_or(Route { status: 404, ..Route::default() });
    let mut status = route.status;
    let mut body = route.body.clone();
    let mut extra = route.headers.clone();
    let range = hdrs.get("range").and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.strip_suffix('-'));
    if route.ranges && let Some(start) = range.and_then(|n| n.parse::<usize>().ok()) {
        let total = body.len();
        status = 206;
        extra.push(("Content-Range".into(), route.content_range.clone()
            .unwrap_or_else(|| format!("bytes {start}-{}/{total}", total.saturating_sub(1)))));
        body = body[start.min(total)..].to_vec();
    }
    let mut head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n");
    if !route.no_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in &extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = c.write_all(head.as_bytes());
    let send = route.cut_at.map_or(body.len(), |n| n.min(body.len()));
    if let Some((at, ms)) = route.stall {
        let at = at.min(send);
        let _ = c.write_all(&body[..at]);
        let _ = c.flush();
        std::thread::sleep(Duration::from_millis(ms));
        let _ = c.write_all(&body[at..send]);
    } else {
        let _ = c.write_all(&body[..send]);
    }
    let _ = c.flush();
}

// ------------------------------------------------------------------------------------------------ fixtures

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const REPO: &str = "acme/Tiny-Model-GGUF";
const UA: &str = "AgentStart/test";

fn sha(b: &[u8]) -> String {
    hex(Sha256::digest(b).as_slice())
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

struct Env {
    hub: Server,
    cdn: Server,
    h: Hub,
    dir: PathBuf,
}

use std::path::PathBuf;

impl Env {
    fn new(tag: &str) -> Env {
        let hub = Server::start();
        let cdn = Server::start();
        let h = Hub { api_base: hub.base.clone(), resolve_base: hub.base.clone(), allow_local_http: true };
        let dir = std::env::temp_dir().join(format!("agentstart-hf-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Env { hub, cdn, h, dir }
    }
    fn dest(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }
    fn entries(&self) -> Vec<String> {
        let mut v: Vec<String> =
            fs::read_dir(&self.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
    /// The file on the hub: a 302 from huggingface.co (with the commit / size / etag headers) to the CDN.
    fn serve_file(&self, f: &HfFile, data: &[u8], cdn: Route) {
        let path = format!("/acme/Tiny-Model-GGUF/resolve/{COMMIT}/{}", core::quote_path(&f.path));
        let cdn_path = format!("/blob/{}", f.name);
        self.hub.route(&path, Route { status: 302, headers: vec![
            ("Location".into(), format!("{}{cdn_path}", self.cdn.base)),
            ("X-Repo-Commit".into(), COMMIT.into()),
            ("X-Linked-Size".into(), f.size.to_string()),
            ("X-Linked-ETag".into(), format!("\"{}\"", f.sha256))], ..Route::default() });
        self.cdn.route(&cdn_path, Route { status: 200, body: data.to_vec(), ranges: true, ..cdn });
    }
    fn get(&self, l: &RepoListing, f: &HfFile, stop: Option<&AtomicBool>, timeout: f64) -> Result<String, HfError> {
        download(&self.h, l, f, &self.dest(), DownloadOpts { progress: None, stop, timeout_s: timeout,
            deadline_s: None, user_agent: UA })
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn hf_file(name: &str, data: &[u8]) -> HfFile {
    HfFile { path: name.into(), name: name.rsplit('/').next().unwrap().into(), size: data.len() as u64,
             sha256: sha(data), kind: FileKind::Model, supported: true, note: String::new() }
}

fn listing(f: &HfFile) -> RepoListing {
    RepoListing { repo_id: REPO.into(), commit: COMMIT.into(), files: vec![f.clone()] }
}

/// Downloads share one process-wide lock: these tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------------------------------------ listing

#[test]
fn list_files_on_a_local_hub() {
    let e = Env::new("list");
    let ab = "ab".repeat(32);
    let info = serde_json::json!({"id": REPO, "sha": COMMIT.to_uppercase(), "gated": false, "siblings": [
        {"rfilename": "tiny-Q4.gguf", "size": 1000, "lfs": {"sha256": ab, "size": 1000}},
        {"rfilename": "../evil.gguf", "size": 1000, "lfs": {"sha256": ab, "size": 1000}}]});
    let api = "/api/models/acme/Tiny-Model-GGUF?blobs=true";
    e.hub.route(api, Route { status: 200, body: info.to_string().into_bytes(), ..Route::default() });
    let l = list_files(&e.h, REPO, UA, 5.0).unwrap();
    assert_eq!((l.repo_id.as_str(), l.commit.as_str(), l.files.len()), (REPO, COMMIT, 1));
    let (p, h) = e.hub.seen.lock().unwrap()[0].clone();
    assert_eq!(p, api);
    assert!(h.get("user-agent").is_some_and(|u| u == UA));
    assert!(!h.contains_key("authorization") && !h.contains_key("cookie"), "anonymous");
    assert!(list_files(&e.h, &format!("https://huggingface.co/{REPO}/blob/main/x.gguf"), UA, 5.0).is_ok(),
        "a pasted /blob/ link lists the same repo");

    e.hub.route("/api/models/Acme/old-name?blobs=true", Route { status: 307,
        headers: vec![("Location".into(), api.into())], ..Route::default() });
    assert_eq!(list_files(&e.h, "Acme/old-name", UA, 5.0).unwrap().repo_id, REPO, "a relative 307 on the hub");
    e.hub.route("/api/models/acme/offsite?blobs=true", Route { status: 307,
        headers: vec![("Location".into(), format!("{}{api}", e.cdn.base))], ..Route::default() });
    assert_eq!(list_files(&e.h, "acme/offsite", UA, 5.0).unwrap_err().kind, Kind::Refused);
    assert!(e.cdn.paths().is_empty(), "the other origin was never asked");
    e.hub.route("/api/models/acme/evil?blobs=true", Route { status: 302,
        headers: vec![("Location".into(), "https://evil.example.com/x".into())], ..Route::default() });
    assert_eq!(list_files(&e.h, "acme/evil", UA, 5.0).unwrap_err().kind, Kind::Refused);
    e.hub.route("/api/models/acme/gated?blobs=true", Route { status: 401,
        headers: vec![("X-Error-Code".into(), "GatedRepo".into())], ..Route::default() });
    assert_eq!(list_files(&e.h, "acme/gated", UA, 5.0).unwrap_err().kind, Kind::Gated);
    e.hub.route("/api/models/acme/rl?blobs=true", Route { status: 429,
        headers: vec![("RateLimit".into(), "\"api\";r=0;t=41".into())], ..Route::default() });
    assert_eq!(list_files(&e.h, "acme/rl", UA, 5.0).unwrap_err().retry_after_s, Some(41));
    let big = vec![b'a'; MAX_API_BYTES + 10];
    e.hub.route("/api/models/acme/big?blobs=true", Route { status: 200, body: big.clone(), ..Route::default() });
    assert!(list_files(&e.h, "acme/big", UA, 5.0).unwrap_err().message.contains("large"));
    let streamed = Route { status: 200, body: big, no_length: true, ..Route::default() };
    e.hub.route("/api/models/acme/big2?blobs=true", streamed);
    assert!(list_files(&e.h, "acme/big2", UA, 5.0).unwrap_err().message.contains("large"), "streamed, no length");
    let junk = Route { status: 200, body: b"{not json".to_vec(), ..Route::default() };
    e.hub.route("/api/models/acme/junk?blobs=true", junk);
    assert_eq!(list_files(&e.h, "acme/junk", UA, 5.0).unwrap_err().kind, Kind::Network);
    let n = e.hub.paths().len();
    assert_eq!(list_files(&e.h, "datasets/acme/x", UA, 5.0).unwrap_err().kind, Kind::BadRepo);
    assert_eq!(e.hub.paths().len(), n, "bad input: no request made");
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_base = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
    drop(dead);
    let h = Hub { api_base: dead_base, ..e.h.clone() };
    assert_eq!(list_files(&h, REPO, UA, 3.0).unwrap_err().kind, Kind::Network, "connection refused");
    let app = Hub { api_base: e.hub.base.clone(), ..Hub::default() };
    assert_eq!(list_files(&app, REPO, UA, 3.0).unwrap_err().kind, Kind::Refused, "the app's hub: no plain http");
}

// ------------------------------------------------------------------------------------------------ download

#[test]
fn download_basic_and_policy() {
    let _s = serial();
    let e = Env::new("basic");
    let data = payload(300_000);
    let f = hf_file("tiny-Q4.gguf", &data);
    let l = listing(&f);
    e.serve_file(&f, &data, Route::default());
    let mut calls = Vec::new();
    let mut cb = |d: u64, t: u64| calls.push((d, t));
    let fin = download(&e.h, &l, &f, &e.dest(), DownloadOpts { progress: Some(&mut cb), stop: None, timeout_s: 5.0,
        deadline_s: None, user_agent: UA }).unwrap();
    assert_eq!(fs::read(&fin).unwrap(), data, "the file, sha256 verified");
    assert_eq!(e.entries(), ["tiny-Q4.gguf"], "no part, no note, no temp file left");
    assert_eq!(calls.last(), Some(&(300_000, 300_000)), "progress ends at the total");
    let (_, h) = e.hub.seen.lock().unwrap()[0].clone();
    assert!(!h.contains_key("authorization") && h.get("accept-encoding").is_some_and(|v| v == "identity"));
    let ex = e.get(&l, &f, None, 5.0).unwrap_err();
    assert_eq!(ex.kind, Kind::Exists, "an existing file is never replaced");
    assert_eq!(fs::read(&fin).unwrap(), data);

    // the hub says another commit: nothing written, the CDN never asked
    let g = hf_file("other.gguf", &data);
    let lg = listing(&g);
    e.serve_file(&g, &data, Route::default());
    let p = format!("/acme/Tiny-Model-GGUF/resolve/{COMMIT}/other.gguf");
    let mut r = e.hub.routes.lock().unwrap().get(&p).cloned().unwrap();
    r.headers.retain(|(k, _)| k != "X-Repo-Commit");
    r.headers.push(("X-Repo-Commit".into(), "f".repeat(40)));
    e.hub.route(&p, r.clone());
    let n = e.cdn.paths().len();
    assert_eq!(e.get(&lg, &g, None, 5.0).unwrap_err().kind, Kind::Mismatch);
    assert_eq!(e.cdn.paths().len(), n, "the download server was never contacted");
    assert_eq!(e.entries(), ["tiny-Q4.gguf"], "nothing written");
    r.headers.retain(|(k, _)| k != "X-Repo-Commit" && k != "Location");
    r.headers.push(("X-Repo-Commit".into(), COMMIT.into()));
    r.headers.push(("Location".into(), "https://evil.example.com/x".into()));
    e.hub.route(&p, r);
    assert_eq!(e.get(&lg, &g, None, 5.0).unwrap_err().kind, Kind::Refused, "a hop to another host");
    assert_eq!(e.entries(), ["tiny-Q4.gguf"]);

    // a split or a file not in the listing is refused before any request
    let mut sp = g.clone();
    sp.kind = FileKind::Split;
    sp.supported = false;
    assert_eq!(e.get(&listing(&sp), &sp, None, 5.0).unwrap_err().kind, Kind::Refused);
    assert_eq!(e.get(&l, &g, None, 5.0).unwrap_err().kind, Kind::Refused);
    let rel = download(&e.h, &lg, &g, "relative\\dir", DownloadOpts { progress: None, stop: None, timeout_s: 5.0,
        deadline_s: None, user_agent: UA });
    assert_eq!(rel.unwrap_err().kind, Kind::Refused, "a relative models folder");
    let unc = download(&e.h, &lg, &g, r"\\server\share\models", DownloadOpts { progress: None, stop: None,
        timeout_s: 5.0, deadline_s: None, user_agent: UA });
    assert_eq!(unc.unwrap_err().kind, Kind::Refused, "a network share");
}

#[test]
fn bad_data_is_deleted_short_data_is_kept() {
    let _s = serial();
    let e = Env::new("data");
    let data = payload(200_000);
    let f = hf_file("m.gguf", &data);
    let l = listing(&f);
    let mut wrong = data.clone();
    wrong[1000] ^= 1;
    e.serve_file(&f, &wrong, Route::default());
    let err = e.get(&l, &f, None, 5.0).unwrap_err();
    assert!(err.kind == Kind::Mismatch && err.message.contains("checksum"), "{err:?}");
    assert!(e.entries().is_empty(), "a wrong sha256: the part and its note are deleted");

    let mut more = data.clone();
    more.extend_from_slice(b"extra");
    e.serve_file(&f, &more, Route::default());
    let p = format!("/blob/{}", f.name);
    let mut r = e.cdn.routes.lock().unwrap().get(&p).cloned().unwrap();
    r.no_length = true;
    e.cdn.route(&p, r);
    let err = e.get(&l, &f, None, 5.0).unwrap_err();
    assert!(err.kind == Kind::Mismatch && err.message.contains("more data"), "{err:?}");
    assert!(e.entries().is_empty());

    e.serve_file(&f, &data, Route { cut_at: Some(70_000), ..Route::default() });
    let err = e.get(&l, &f, None, 5.0).unwrap_err();
    assert_eq!(err.kind, Kind::Network, "{err:?}");
    assert_eq!(e.entries(), ["m.gguf.part", "m.gguf.part.json"], "the part is kept for a resume");
    assert_eq!(pending_part(&e.dest(), &f, &l), 70_000);

    // the resume asks for the rest with Range and accepts only a 206 from the offset
    e.serve_file(&f, &data, Route::default());
    let fin = e.get(&l, &f, None, 5.0).unwrap();
    assert_eq!(fs::read(&fin).unwrap(), data);
    let last = e.cdn.seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.1.get("range").map(String::as_str), Some("bytes=70000-"));
    assert_eq!(e.entries(), ["m.gguf"]);
}

#[test]
fn resume_falls_back_to_zero_when_the_range_is_not_honoured() {
    let _s = serial();
    let e = Env::new("range");
    let data = payload(150_000);
    let f = hf_file("r.gguf", &data);
    let l = listing(&f);
    for (case, cdn) in [("ignored (200)", Route { ranges: false, ..Route::default() }),
                        ("odd Content-Range",
                         Route { content_range: Some("bytes 0-149999/150000".into()), ..Route::default() })] {
        e.serve_file(&f, &data, Route { cut_at: Some(50_000), ..Route::default() });
        let _ = e.get(&l, &f, None, 5.0).unwrap_err();
        assert_eq!(pending_part(&e.dest(), &f, &l), 50_000, "{case}");
        e.serve_file(&f, &data, cdn);
        let fin = e.get(&l, &f, None, 5.0).unwrap_or_else(|x| panic!("{case}: {x:?}"));
        assert_eq!(fs::read(&fin).unwrap(), data, "{case}: started from zero, whole and right");
        fs::remove_file(&fin).unwrap();
    }
    // a kept part whose bytes are wrong: hashed, the whole file checked, so the result is still right
    e.serve_file(&f, &data, Route { cut_at: Some(50_000), ..Route::default() });
    let _ = e.get(&l, &f, None, 5.0);
    let part = e.dir.join("r.gguf.part");
    let mut b = fs::read(&part).unwrap();
    b[10] ^= 0xff;
    fs::OpenOptions::new().write(true).open(&part).unwrap().write_all(&b).unwrap(); // same file, same identity
    e.serve_file(&f, &data, Route::default());
    let err = e.get(&l, &f, None, 5.0).unwrap_err();
    assert_eq!(err.kind, Kind::Mismatch, "a corrupted kept part fails the whole-file hash");
    assert!(e.entries().is_empty(), "and is deleted");
}

#[test]
fn cancel_and_stall() {
    let _s = serial();
    let e = Env::new("stall");
    let data = payload(400_000);
    let f = hf_file("s.gguf", &data);
    let l = listing(&f);
    e.serve_file(&f, &data, Route { stall: Some((100_000, 4000)), ..Route::default() });
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        s2.store(true, Ordering::SeqCst);
    });
    let t0 = Instant::now();
    let err = e.get(&l, &f, Some(&stop), 30.0).unwrap_err();
    assert_eq!(err.kind, Kind::Cancelled);
    assert!(t0.elapsed() < Duration::from_millis(2500), "Cancel works on a stalled line ({:?})", t0.elapsed());
    assert_eq!(e.entries(), ["s.gguf.part", "s.gguf.part.json"], "the part is kept");
    assert!(pending_part(&e.dest(), &f, &l) > 0);
    assert_eq!(e.get(&l, &f, Some(&stop), 30.0).unwrap_err().kind, Kind::Cancelled, "cancelled before a request");

    // no byte for the stall limit: network error, part kept
    let _ = discard_part(&e.dest(), &f, Some(&l));
    e.serve_file(&f, &data, Route { stall: Some((50_000, 3000)), ..Route::default() });
    let t0 = Instant::now();
    let err = e.get(&l, &f, None, 1.0).unwrap_err();
    assert!(err.kind == Kind::Network && err.message.contains("stopped answering"), "{err:?}");
    assert!(t0.elapsed() < Duration::from_millis(2800), "{:?}", t0.elapsed());
    assert_eq!(e.entries(), ["s.gguf.part", "s.gguf.part.json"]);
}

// ------------------------------------------------------------------------------------------------ ownership

#[test]
fn parts_of_others_are_never_touched() {
    let _s = serial();
    let e = Env::new("own");
    let data = payload(100_000);
    let f = hf_file("o.gguf", &data);
    let l = listing(&f);
    e.serve_file(&f, &data, Route::default());
    let part = e.dir.join("o.gguf.part");
    let side = e.dir.join("o.gguf.part.json");

    // a browser's o.gguf.part, no note
    fs::write(&part, b"someone else's bytes").unwrap();
    let err = e.get(&l, &f, None, 5.0).unwrap_err();
    assert!(err.kind == Kind::Exists && err.message.contains("cannot confirm"), "{err:?}");
    assert_eq!(discard_part(&e.dest(), &f, Some(&l)).unwrap_err().kind, Kind::Exists);
    assert_eq!(fs::read(&part).unwrap(), b"someone else's bytes", "left alone");
    assert_eq!(pending_part(&e.dest(), &f, &l), 0);

    // a note of ours without the identity proves nothing
    fs::write(&side, core::sidecar_text(&l, &f, None)).unwrap();
    assert_eq!(e.get(&l, &f, None, 5.0).unwrap_err().kind, Kind::Exists);
    assert_eq!(fs::read(&part).unwrap(), b"someone else's bytes");
    // a note with an identity that is not this file's
    let fake = Identity { ino: 12345, dev: 1, birth_ns: None };
    fs::write(&side, core::sidecar_text(&l, &f, Some(fake))).unwrap();
    assert_eq!(e.get(&l, &f, None, 5.0).unwrap_err().kind, Kind::Exists);
    assert_eq!(discard_part(&e.dest(), &f, Some(&l)).unwrap_err().kind, Kind::Exists);
    assert!(part.exists() && side.exists());
    // the same name deleted and made again by someone else: a new file index, so not ours
    fs::remove_file(&part).unwrap();
    fs::remove_file(&side).unwrap();
    e.serve_file(&f, &data, Route { cut_at: Some(40_000), ..Route::default() });
    let _ = e.get(&l, &f, None, 5.0).unwrap_err();
    fs::remove_file(&part).unwrap();
    fs::write(&part, vec![0u8; 40_000]).unwrap();
    assert_eq!(pending_part(&e.dest(), &f, &l), 0, "a re-made part is not resumed");
    assert_eq!(e.get(&l, &f, None, 5.0).unwrap_err().kind, Kind::Exists);
    assert_eq!(fs::read(&part).unwrap(), vec![0u8; 40_000]);
    fs::remove_file(&part).unwrap();

    // a note left without its part holds nothing: cleared, the download goes ahead
    e.serve_file(&f, &data, Route::default());
    assert!(side.exists());
    let fin = e.get(&l, &f, None, 5.0).unwrap();
    assert_eq!(fs::read(fin).unwrap(), data);
    assert_eq!(e.entries(), ["o.gguf"]);
    // a foreign note without a part is not ours either: refused, left alone
    let g = hf_file("o2.gguf", &data);
    let gside = e.dir.join("o2.gguf.part.json");
    fs::write(&gside, br#"{"app": "someone-else"}"#).unwrap();
    e.serve_file(&g, &data, Route::default());
    assert_eq!(e.get(&listing(&g), &g, None, 5.0).unwrap_err().kind, Kind::Exists);
    assert!(gside.exists());
}

#[test]
fn same_local_name_and_discard() {
    let _s = serial();
    let e = Env::new("same");
    let data = payload(90_000);
    let q4 = hf_file("Q4/model.gguf", &data);
    let q8 = hf_file("Q8/model.gguf", &data);
    let l = RepoListing { repo_id: REPO.into(), commit: COMMIT.into(), files: vec![q4.clone(), q8.clone()] };
    assert_eq!(core::check_batch(&[q4.clone(), q8.clone()]).unwrap_err().kind, Kind::Refused);
    e.serve_file(&q4, &data, Route { cut_at: Some(30_000), ..Route::default() });
    let _ = download(&e.h, &l, &q4, &e.dest(), DownloadOpts { progress: None, stop: None, timeout_s: 5.0,
        deadline_s: None, user_agent: UA });
    e.serve_file(&q8, &data, Route::default());
    let err = download(&e.h, &l, &q8, &e.dest(), DownloadOpts { progress: None, stop: None, timeout_s: 5.0,
        deadline_s: None, user_agent: UA }).unwrap_err();
    assert!(err.kind == Kind::Exists && err.message.contains("Q4/model.gguf"), "{err:?}");
    assert_eq!(discard_part(&e.dest(), &q8, Some(&l)).unwrap_err().kind, Kind::Exists, "not discarded for Q8");
    assert_eq!(pending_part(&e.dest(), &q4, &l), 30_000, "Q4's progress is untouched");
    discard_part(&e.dest(), &q4, Some(&l)).unwrap();
    assert!(e.entries().is_empty(), "this app's own part and note are discarded");
    discard_part(&e.dest(), &q4, Some(&l)).unwrap();
}

#[test]
fn one_download_at_a_time_and_notes() {
    let _s = serial();
    let e = Env::new("busy");
    let data = payload(50_000);
    let f = hf_file("b.gguf", &data);
    let l = listing(&f);
    let held = Lock::take().unwrap();
    assert_eq!(e.get(&l, &f, None, 5.0).unwrap_err().kind, Kind::Busy);
    assert_eq!(discard_part(&e.dest(), &f, Some(&l)).unwrap_err().kind, Kind::Busy);
    drop(held);
    assert!(Lock::take().is_ok());

    let side = e.dir.join("x.part.json").to_string_lossy().into_owned();
    write_sidecar(&side, "{\"a\": 1}", true).unwrap();
    let err = write_sidecar(&side, "{\"a\": 2}", true).unwrap_err();
    assert!(err.kind() == io::ErrorKind::AlreadyExists || matches!(err.raw_os_error(), Some(80 | 183)), "{err:?}");
    assert_eq!(fs::read_to_string(&side).unwrap(), "{\"a\": 1}", "never replaced when exclusive");
    write_sidecar(&side, "{\"a\": 3}", false).unwrap();
    assert_eq!(fs::read_to_string(&side).unwrap(), "{\"a\": 3}");
    assert_eq!(e.entries(), ["x.part.json"], "no temp file left behind");
    assert!(free_space(&e.dest()).is_some_and(|n| n > 0));
}

/// A kept part of this app's (via a cut download), its path and note path.
fn kept_part(e: &Env, f: &HfFile, data: &[u8], cut: usize) -> (String, String) {
    e.serve_file(f, data, Route { cut_at: Some(cut), ..Route::default() });
    let _ = e.get(&listing(f), f, None, 5.0).unwrap_err();
    let part = e.dir.join(format!("{}.part", f.name)).to_string_lossy().into_owned();
    (part.clone(), format!("{part}.json"))
}

#[test]
fn guards_against_a_part_swapped_meanwhile() {
    let _s = serial();
    let e = Env::new("swap");
    let data = payload(60_000);
    let f = hf_file("w.gguf", &data);
    let (part, side) = kept_part(&e, &f, &data, 20_000);
    // the part is replaced by another file of the same name (as between two checks)
    fs::remove_file(&part).unwrap();
    fs::write(&part, vec![7u8; 20_000]).unwrap();
    discard_ours(&part, &side);
    assert_eq!(fs::read(&part).unwrap(), vec![7u8; 20_000], "discard_ours leaves a part it cannot prove");
    let fin = e.dir.join("w.gguf").to_string_lossy().into_owned();
    assert_eq!(finish(&part, &side, &fin, "w.gguf").unwrap_err().kind, Kind::Exists, "finish refuses it too");
    assert!(!Path::new(&fin).exists() && Path::new(&part).exists());
    let l = listing(&f);
    let dl = Deadline::new(60.0, "late");
    let mut job = Job { hub: &e.h, listing: &l, f: &f, part: &part, side: &side, url: "http://127.0.0.1:1/x".into(),
        timeout_s: 5.0, dl: &dl, stop: None, rep: Progress { cb: None, total: f.size, last: None }, dest: &e.dest(),
        ua: UA, fh: None };
    match job.run(20_000) {
        Err(JobError::Keep(x)) => assert_eq!(x.kind, Kind::Exists, "a resume opens the part, then proves it again"),
        _ => panic!("a swapped part must not be resumed"),
    }
    assert_eq!(fs::read(&part).unwrap(), vec![7u8; 20_000]);

    // a proven part with a second name (a hard link): not resumed, neither name changed
    fs::remove_file(&part).unwrap();
    fs::remove_file(&side).unwrap();
    let (part, side) = kept_part(&e, &f, &data, 20_000);
    let twin = e.dir.join("twin.bin");
    fs::hard_link(&part, &twin).unwrap();
    let before = fs::read(&twin).unwrap();
    let mut job = Job { hub: &e.h, listing: &l, f: &f, part: &part, side: &side, url: "http://127.0.0.1:1/x".into(),
        timeout_s: 5.0, dl: &dl, stop: None, rep: Progress { cb: None, total: f.size, last: None }, dest: &e.dest(),
        ua: UA, fh: None };
    assert!(matches!(job.run(20_000), Err(JobError::Keep(x)) if x.kind == Kind::Exists), "a hard-linked part");
    drop(job);
    assert_eq!(fs::read(&twin).unwrap(), before, "the other name's data is untouched");
    fs::remove_file(&twin).unwrap();

    // a proven part, but a file of the final name appeared: never replaced
    fs::remove_file(&part).unwrap();
    fs::remove_file(&side).unwrap();
    let (part, side) = kept_part(&e, &f, &data, 20_000);
    fs::write(&fin, b"theirs").unwrap();
    assert_eq!(finish(&part, &side, &fin, "w.gguf").unwrap_err().kind, Kind::Exists);
    assert_eq!(fs::read(&fin).unwrap(), b"theirs");
    // and the rename itself never replaces (the check above passed a moment before)
    assert!(rename_no_replace(&part, &fin).is_err());
    assert_eq!(fs::read(&fin).unwrap(), b"theirs");
    fs::remove_file(&fin).unwrap();
    finish(&part, &side, &fin, "w.gguf").unwrap();
    assert!(Path::new(&fin).exists() && !Path::new(&part).exists() && !Path::new(&side).exists());
}

use std::path::Path;

/// A junction at `link` pointing to `target` (text only: the target need not exist).
fn junction(link: &Path, target: &str) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    fs::create_dir(link).unwrap();
    let t: Vec<u16> = target.encode_utf16().collect();
    let sub: Vec<u16> = r"\??\".encode_utf16().chain(t.iter().copied()).collect();
    let mut path = sub.clone();
    path.push(0);
    path.extend(&t);
    path.push(0);
    let mut buf: Vec<u8> = Vec::new();
    buf.extend(0xA000_0003u32.to_le_bytes());
    buf.extend((8 + path.len() as u16 * 2).to_le_bytes());
    buf.extend(0u16.to_le_bytes());
    buf.extend(0u16.to_le_bytes());
    buf.extend((sub.len() as u16 * 2).to_le_bytes());
    buf.extend((sub.len() as u16 * 2 + 2).to_le_bytes());
    buf.extend((t.len() as u16 * 2).to_le_bytes());
    for w in path {
        buf.extend(w.to_le_bytes());
    }
    let f = fs::OpenOptions::new().write(true).custom_flags(0x0200_0000 | 0x0020_0000).open(link).unwrap();
    // SAFETY: the handle belongs to `f`; buf is a complete REPARSE_DATA_BUFFER of the given length.
    unsafe {
        DeviceIoControl(HANDLE(f.as_raw_handle()), FSCTL_SET_REPARSE_POINT, Some(buf.as_ptr().cast()),
            buf.len() as u32, None, 0, None, None)
    }
    .unwrap();
}

#[test]
fn a_models_folder_through_a_link_to_another_drive_is_refused() {
    let _s = serial();
    let e = Env::new("link");
    let Some(letter) = ('D'..='Z').rev().find(|&c| !drive_is_fixed(c)) else {
        eprintln!("skipped: every drive letter is a fixed drive here");
        return;
    };
    let away = e.dir.join("away");
    junction(&away, &format!(r"{letter}:\models"));
    let inside = e.dir.join("ok");
    fs::create_dir(&inside).unwrap();
    let near = e.dir.join("near");
    junction(&near, &inside.to_string_lossy());
    assert!(path_stays_local(&near.to_string_lossy()), "a junction to a local folder stays local");
    let p = away.join("sub").to_string_lossy().into_owned();
    assert!(!path_stays_local(&p), "a junction to {letter}: (not a fixed drive) does not");
    let data = payload(10);
    let f = hf_file("z.gguf", &data);
    let err = download(&e.h, &listing(&f), &f, &away.to_string_lossy(), DownloadOpts { progress: None, stop: None,
        timeout_s: 5.0, deadline_s: None, user_agent: UA }).unwrap_err();
    assert!(err.kind == Kind::Refused && err.message.contains("link"), "{err:?}");
}

#[test]
fn a_ureq_read_timeout_counts_as_a_stall() {
    // ureq's per-read timeout reaches the body reader as ErrorKind::Other wrapping ureq::Error::Timeout; it must read
    // as "stopped answering", not "connection lost" (cancel_and_stall failed now and then when ureq's timer won).
    let e = io::Error::other(ureq::Error::Timeout(ureq::Timeout::PerRead));
    assert_eq!(e.kind(), io::ErrorKind::Other);
    assert!(io_timed_out(&e));
    assert!(io_timed_out(&io::Error::from(io::ErrorKind::TimedOut)));
    assert!(!io_timed_out(&io::Error::from(io::ErrorKind::UnexpectedEof)), "a dropped line is not a stall");
    assert!(!io_timed_out(&io::Error::other(ureq::Error::ConnectionFailed)));
}

/// A .part the Python app left: its note records the identity as Python's os.stat reads it (FILE_ID_INFO: the
/// 64-bit volume serial, the 128-bit file id). It is proven - and resumable - exactly when that is the file's
/// identity now; any other value, or the classic form of another file, proves nothing.
#[test]
fn a_part_the_python_app_left_is_proven_by_its_own_identity() {
    let env = Env::new("pypart");
    let data = b"0123456789abcdef".repeat(4);
    let f = hf_file("tiny.gguf", &data);
    let l = listing(&f);
    let (_, _, part, side) = targets(&env.dest(), &f).unwrap();
    fs::write(&part, &data[..20]).unwrap();
    let fh = File::open(&part).unwrap();
    let (classic, _) = identity_and_links(&fh).unwrap();
    let py = python_identity(&fh, classic).expect("NTFS answers FILE_ID_INFO");
    drop(fh);
    // checked by hand against the Python app's os.stat on this PC (C:\: dev 0x60d286ebd286c52e on both)
    assert_eq!(py.dev & 0xFFFF_FFFF, classic.dev, "the 32-bit serial is the low half of the 64-bit one");
    assert_eq!(py.ino, classic.ino, "an NTFS file id fits 64 bits and is the file index");
    let note = |id: Identity| {
        fs::write(&side, core::sidecar_text(&l, &f, Some(id))).unwrap();
    };
    note(py);
    assert_eq!(pending_part(&env.dest(), &f, &l), 20, "Python's note: resumed from its 20 bytes");
    note(classic);
    assert_eq!(pending_part(&env.dest(), &f, &l), 20, "this app's older notes still prove it");
    for bad in [Identity { dev: py.dev ^ 1, ..py }, Identity { ino: py.ino + 1, ..py },
                Identity { birth_ns: py.birth_ns.map(|b| b + 100), ..py }] {
        note(bad);
        assert_eq!(pending_part(&env.dest(), &f, &l), 0, "not this file: {bad:?}");
    }
    // a file made again under the same name is not the one the note names
    note(py);
    fs::remove_file(&part).unwrap();
    fs::write(&part, &data[..20]).unwrap();
    assert_eq!(pending_part(&env.dest(), &f, &l), 0, "re-created: a new file index");
    // what this app writes now is Python's form, so the Python app can resume this app's part too
    let fh = File::open(&part).unwrap();
    assert_eq!(identity_of(&fh), python_identity(&fh, identity_and_links(&fh).unwrap().0));
}
