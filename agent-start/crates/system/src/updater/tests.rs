//! Port of tests/test_updater.py's network, download, cleanup and launch checks. Safe by construction: every
//! request goes to a fake HTTP server on 127.0.0.1 port 0 started here; files only in a temp folder made here; the
//! installer is never started (a recorder takes the argv). Release keys are throwaway keys generated here.

use super::*;
use agent_start_core::update_sig::{self, NAMESPACE};
use ed25519_dalek::{Signer, SigningKey};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

// ------------------------------------------------------------------------------------------------ fake server

#[derive(Clone, Default)]
struct Route {
    status: u16,
    body: Vec<u8>,
    /// None: Content-Length = body length; Some(None): no header (body ends at close); Some(Some(n)): that value
    clen: Option<Option<usize>>,
    location: Option<String>,
    chunk: usize,
    chunk_sleep_ms: u64,
    delay_ms: u64,
    raw: Option<Vec<u8>>,
}

fn body(b: &[u8]) -> Route {
    Route { status: 200, body: b.to_vec(), ..Default::default() }
}

fn redirect(to: &str) -> Route {
    Route { status: 302, location: Some(to.into()), ..Default::default() }
}

fn status(code: u16) -> Route {
    Route { status: code, ..Default::default() }
}

struct Server {
    base: String,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::default();
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let (r2, h2) = (routes.clone(), heads.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (r, h) = (r2.clone(), h2.clone());
                std::thread::spawn(move || serve(s, &r, &h));
            }
        });
        Server { base, routes, heads }
    }

    fn set(&self, path: &str, r: Route) {
        self.routes.lock().unwrap().insert(path.into(), r);
    }

    fn remove(&self, path: &str) {
        self.routes.lock().unwrap().remove(path);
    }

    fn json(&self, path: &str, v: &serde_json::Value) {
        self.set(path, body(v.to_string().as_bytes()));
    }

    fn last_head(&self) -> String {
        self.heads.lock().unwrap().last().cloned().unwrap_or_default()
    }
}

fn serve(s: TcpStream, routes: &Mutex<HashMap<String, Route>>, heads: &Mutex<Vec<String>>) {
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
    heads.lock().unwrap().push(head.clone());
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    let route = routes.lock().unwrap().get(&path).cloned();
    let mut w = s;
    let Some(r) = route else {
        let _ = w.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    std::thread::sleep(Duration::from_millis(r.delay_ms));
    if let Some(raw) = &r.raw {
        let _ = w.write_all(raw);
        return;
    }
    let mut out = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", r.status);
    if let Some(loc) = &r.location {
        out.push_str(&format!("Location: {loc}\r\n"));
    }
    match r.clen {
        None => out.push_str(&format!("Content-Length: {}\r\n", r.body.len())),
        Some(Some(n)) => out.push_str(&format!("Content-Length: {n}\r\n")),
        Some(None) => {}
    }
    out.push_str("\r\n");
    if w.write_all(out.as_bytes()).is_err() {
        return;
    }
    if r.chunk > 0 {
        for c in r.body.chunks(r.chunk) {
            if w.write_all(c).and_then(|_| w.flush()).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(r.chunk_sleep_ms));
        }
    } else {
        let _ = w.write_all(&r.body);
    }
}

// ------------------------------------------------------------------------------------------------ helpers

/// download() is one-at-a-time per process: the tests that download take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "agentstart-updater-rs-{}-{}-{tag}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

const NAME: &str = "AgentStart-Setup-9.9.0.exe";

fn canon_path() -> String {
    format!("/{}/releases/download/v9.9.0/{NAME}", core::REPO)
}

fn policy(srv: &Server, keys: Vec<[u8; 32]>) -> Policy {
    Policy {
        repo: core::REPO.into(),
        api_url: format!("{}/api", srv.base),
        download_base: srv.base.clone(),
        allow_local_http: true,
        keys,
    }
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn release(srv: &Server, size: usize, digest: &str, extra: Vec<serde_json::Value>) -> serde_json::Value {
    let mut assets = extra;
    assets.push(serde_json::json!({"name": NAME, "size": size, "state": "uploaded", "digest": digest,
                                   "browser_download_url": format!("{}{}", srv.base, canon_path())}));
    serde_json::json!({"tag_name": "v9.9.0", "draft": false, "prerelease": false,
                       "html_url": format!("https://github.com/{}/releases/tag/v9.9.0", core::REPO),
                       "assets": assets})
}

fn info_for(srv: &Server, b: &[u8]) -> UpdateInfo {
    UpdateInfo {
        version: "9.9.0".into(),
        tag: "v9.9.0".into(),
        asset_name: NAME.into(),
        asset_url: format!("{}{}", srv.base, canon_path()),
        size: b.len() as u64,
        sha256: sha_hex(b),
        page_url: "https://github.com/x".into(),
        signature: String::new(),
    }
}

fn local() -> Option<Vec<String>> {
    Some(vec!["127.0.0.1".into()])
}

fn dl(p: &Policy, info: &UpdateInfo, dest: &Path, opts: &DownloadOpts) -> Result<PathBuf, UpdateError> {
    download(p, info, dest, &mut |_, _| {}, opts)
}

fn listing(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn noise(n: usize, seed: u8) -> Vec<u8> {
    let mut x = seed as u32 | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// An SSHSIG over the release manifest, made with a throwaway key generated here.
fn sshsig(sk: &SigningKey, version: &str, size: u64, sha: &str, ns: &str) -> String {
    let m = update_sig::manifest(core::REPO, version, &format!("AgentStart-Setup-{version}.exe"), size as i64, sha)
        .unwrap();
    let sig = sk.sign(&update_sig::signed_blob(ns, "sha512", &m).unwrap()).to_bytes();
    let s = |b: &[u8]| {
        let mut v = (b.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(b);
        v
    };
    let mut pk = s(b"ssh-ed25519");
    pk.extend(s(sk.verifying_key().as_bytes()));
    let mut sg = s(b"ssh-ed25519");
    sg.extend(s(&sig));
    let mut blob = b"SSHSIG".to_vec();
    blob.extend(1u32.to_be_bytes());
    for f in [&pk[..], ns.as_bytes(), b"", b"sha512", &sg[..]] {
        blob.extend(s(f));
    }
    use base64::Engine;
    let t = base64::engine::general_purpose::STANDARD.encode(blob);
    let lines: Vec<&str> = t.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", lines.join("\n"))
}

// ------------------------------------------------------------------------------------------------ check

#[test]
fn check_against_the_fake_server() {
    let srv = Server::start();
    let p = policy(&srv, vec![]);
    let sha = "ab".repeat(32);
    srv.json("/api", &release(&srv, 1234, &format!("sha256:{sha}"), vec![]));
    let (st, info) = check(&p, "1.6.0", 8.0);
    assert_eq!(st, Status::Newer);
    let i = info.unwrap();
    assert_eq!((i.version.as_str(), i.tag.as_str(), i.asset_name.as_str(), i.size, i.sha256.as_str()),
               ("9.9.0", "v9.9.0", NAME, 1234, sha.as_str()));
    assert_eq!(i.asset_url, format!("{}{}", srv.base, canon_path()));
    let head = srv.last_head().to_ascii_lowercase();
    assert!(head.contains("user-agent: agentstart/1.6.0"), "{head}");
    assert!(head.contains("accept: application/vnd.github+json"), "{head}");

    srv.json("/api", &release(&srv, 1234, &format!("SHA256:{}", sha.to_uppercase()), vec![]));
    assert_eq!(check(&p, "1.6.0", 8.0).1.unwrap().sha256, sha, "upper-case digest normalised");
    assert_eq!(check(&p, "9.9.0", 8.0), (Status::Current, None));
    assert_eq!(check(&p, "banana", 8.0), (Status::Error, None));
    srv.json("/api", &release(&srv, 1234, "md5:abcd", vec![]));
    assert_eq!(check(&p, "1.6.0", 8.0), (Status::Error, None), "no sha256 digest");
}

#[test]
fn check_errors() {
    let srv = Server::start();
    let p = policy(&srv, vec![]);
    let ok = release(&srv, 1234, &format!("sha256:{}", "ab".repeat(32)), vec![]);
    let mut over = ok.to_string().into_bytes(); // valid JSON, one byte too long
    over.resize(MAX_API_BYTES + 1, b' ');
    for (label, r) in [
        ("HTTP 500", status(500)),
        ("HTTP 404", status(404)),
        ("garbage JSON", body(b"{not json")),
        ("non-UTF8", body(b"\xff\xfe\x00")),
        ("redirect to a foreign host", redirect("https://evil.example.com/latest")),
        ("redirect https -> http github", redirect("http://github.com/latest")),
        ("not HTTP", Route { raw: Some(b"HTTX/9 garbage\r\n\r\n".to_vec()), ..Default::default() }),
        ("over MAX_API_BYTES", body(&over)),
        ("over MAX_API_BYTES, no length", Route { clen: Some(None), ..body(&over) }),
    ] {
        srv.set("/api", r);
        assert_eq!(check(&p, "1.6.0", 3.0), (Status::Error, None), "{label}");
    }
    // a body exactly MAX_API_BYTES long is read
    let mut padded = ok.to_string().into_bytes();
    padded.resize(MAX_API_BYTES, b' ');
    srv.set("/api", body(&padded));
    assert_eq!(check(&p, "1.6.0", 8.0).0, Status::Newer, "at the limit");
    // a redirect to an allowed host is followed
    srv.json("/api2", &ok);
    srv.set("/api", redirect("/api2"));
    assert_eq!(check(&p, "1.6.0", 8.0).0, Status::Newer, "allowed redirect");
    // per-operation timeout
    srv.set("/api", Route { delay_ms: 3000, ..body(ok.to_string().as_bytes()) });
    let t0 = Instant::now();
    assert_eq!(check(&p, "1.6.0", 0.5), (Status::Error, None));
    assert!(t0.elapsed() < Duration::from_millis(2500), "{:?}", t0.elapsed());
    // connection refused, bad URL, plain http without the test flag
    assert_eq!(check(&Policy { api_url: "http://127.0.0.1:1/x".into(), ..p.clone() }, "1.6.0", 1.0).0, Status::Error);
    assert_eq!(check(&Policy { api_url: "not a url".into(), ..p.clone() }, "1.6.0", 1.0).0, Status::Error);
    srv.json("/api", &ok);
    assert_eq!(check(&Policy { allow_local_http: false, ..p.clone() }, "1.6.0", 1.0).0, Status::Error);
}

#[test]
fn check_trickle_hits_the_overall_deadline() {
    let srv = Server::start();
    let p = policy(&srv, vec![]);
    let mut r = release(&srv, 1234, &format!("sha256:{}", "ab".repeat(32)), vec![]);
    r["pad"] = "x".repeat(3000).into();
    srv.set("/api", Route { chunk: 1, chunk_sleep_ms: 20, ..body(r.to_string().as_bytes()) });
    let t0 = Instant::now();
    assert_eq!(check_with(&p, "1.6.0", 5.0, 1.0, SIG_DEADLINE_S), (Status::Error, None));
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
}

// ------------------------------------------------------------------------------------------------ signatures

#[test]
fn signed_releases() {
    let _g = serial();
    let srv = Server::start();
    let signer = SigningKey::from_bytes(&[21u8; 32]);
    let stranger = SigningKey::from_bytes(&[22u8; 32]);
    let primary = SigningKey::from_bytes(&[23u8; 32]);
    let p = policy(&srv, vec![primary.verifying_key().to_bytes(), signer.verifying_key().to_bytes()]);
    let inst = noise(60_000, 3);
    let sha = sha_hex(&inst);
    let size = inst.len() as u64;
    let sig_path = format!("{}.sig", canon_path());
    let sig_url = format!("{}{sig_path}", srv.base);
    let dest = tmp("signed");
    let serve = |sig: Option<&[u8]>, over: serde_json::Value| {
        srv.remove(&sig_path);
        let mut extra = vec![];
        if let Some(s) = sig {
            let mut a = serde_json::json!({"name": format!("{NAME}.sig"), "size": s.len(), "state": "uploaded",
                                           "browser_download_url": sig_url});
            for (k, v) in over.as_object().unwrap() {
                a[k] = v.clone();
            }
            extra.push(a);
            srv.set(&sig_path, body(s));
        }
        srv.json("/api", &release(&srv, inst.len(), &format!("sha256:{sha}"), extra));
        srv.set(&canon_path(), body(&inst));
    };
    let none = serde_json::json!({});
    let good = sshsig(&signer, "9.9.0", size, &sha, NAMESPACE);

    // a build without keys: SHA-256 only, a junk .sig is not even looked at
    let nokeys = Policy { keys: vec![], ..p.clone() };
    serve(Some(b"junk"), none.clone());
    let (st, info) = check(&nokeys, "1.6.0", 8.0);
    assert_eq!((st, info.as_ref().map(|i| i.signature.as_str())), (Status::Newer, Some("")));
    let f = dl(&nokeys, &info.unwrap(), &dest, &DownloadOpts { allowed_hosts: local(), ..Default::default() }).unwrap();
    fs::remove_file(f).unwrap();

    serve(Some(good.as_bytes()), none.clone());
    let (st, info) = check(&p, "1.6.0", 8.0);
    assert_eq!(st, Status::Newer);
    let info = info.unwrap();
    assert_eq!(info.signature, good, "the signature rides with the info");
    let f = dl(&p, &info, &dest, &DownloadOpts { allowed_hosts: local(), ..Default::default() }).unwrap();
    assert_eq!(sha_hex(&fs::read(&f).unwrap()), sha);
    fs::remove_file(f).unwrap();

    let other = |v: &str, z: u64, s: &str, ns: &str| sshsig(&signer, v, z, s, ns);
    let refused: Vec<(&str, Option<Vec<u8>>, serde_json::Value)> = vec![
        ("no .sig asset", None, none.clone()),
        ("a stranger's key", Some(sshsig(&stranger, "9.9.0", size, &sha, NAMESPACE).into_bytes()), none.clone()),
        ("replay of 9.8.0", Some(other("9.8.0", size, &sha, NAMESPACE).into_bytes()), none.clone()),
        ("another size", Some(other("9.9.0", size + 1, &sha, NAMESPACE).into_bytes()), none.clone()),
        ("another sha256", Some(other("9.9.0", size, &"cd".repeat(32), NAMESPACE).into_bytes()), none.clone()),
        ("namespace file", Some(other("9.9.0", size, &sha, "file").into_bytes()), none.clone()),
        ("junk", Some(b"hello".to_vec()), none.clone()),
        ("non-ASCII", Some(b"\xff\xfe".repeat(40)), none.clone()),
        (".sig on another path", Some(good.clone().into_bytes()),
         serde_json::json!({"browser_download_url": format!("{}/elsewhere.sig", srv.base)})),
        (".sig on another host", Some(good.clone().into_bytes()),
         serde_json::json!({"browser_download_url": format!("https://example.com{sig_path}")})),
        (".sig not uploaded", Some(good.clone().into_bytes()), serde_json::json!({"state": "new"})),
        (".sig listed too large", Some(good.clone().into_bytes()),
         serde_json::json!({"size": update_sig::MAX_SIG_BYTES + 1})),
        (".sig size 0", Some(good.clone().into_bytes()), serde_json::json!({"size": 0})),
        (".sig size true", Some(good.clone().into_bytes()), serde_json::json!({"size": true})),
        (".sig longer than listed", Some(good.clone().into_bytes()), serde_json::json!({"size": good.len() - 5})),
    ];
    srv.set("/elsewhere.sig", body(good.as_bytes()));
    for (why, sig, over) in refused {
        serve(sig.as_deref(), over);
        let (st, info) = check(&p, "1.6.0", 8.0);
        assert_eq!(st, Status::Unsigned, "{why}");
        let info = info.unwrap();
        assert!(info.signature.is_empty() && info.page_url.starts_with(&format!("https://github.com/{}/", core::REPO)));
        srv.remove(&canon_path()); // the installer is not even asked for
        let e = dl(&p, &info, &dest, &DownloadOpts { allowed_hosts: local(), ..Default::default() }).unwrap_err();
        assert!(e.0.contains("signature"), "{why}: {e}");
    }
    for (code, want) in [(404, Status::Unsigned), (403, Status::Unsigned), (500, Status::Error), (503, Status::Error),
                         (429, Status::Error), (408, Status::Error)] {
        serve(Some(good.as_bytes()), none.clone());
        srv.set(&sig_path, status(code));
        assert_eq!(check(&p, "1.6.0", 8.0).0, want, ".sig answers {code}");
    }
    serve(Some(good.as_bytes()), none.clone());
    srv.set(&sig_path, redirect("https://example.com/x.sig"));
    assert_eq!(check(&p, "1.6.0", 8.0).0, Status::Unsigned, "redirect off the allowed hosts");
    srv.set(&sig_path, Route { clen: Some(Some(good.len())), ..body(&good.as_bytes()[..100]) });
    assert_eq!(check(&p, "1.6.0", 8.0), (Status::Error, None), "ended before its Content-Length");
    srv.set(&sig_path, Route { raw: Some(b"this is not HTTP\r\n\r\n".to_vec()), ..Default::default() });
    assert_eq!(check(&p, "1.6.0", 8.0), (Status::Error, None), "not HTTP");
    srv.set(&sig_path, Route { delay_ms: 2000, ..body(good.as_bytes()) });
    let t0 = Instant::now();
    assert_eq!(check(&p, "1.6.0", 0.5), (Status::Error, None), "silent past the per-request timeout");
    assert!(t0.elapsed() < Duration::from_millis(1800), "{:?}", t0.elapsed());
    srv.set(&sig_path, Route { chunk: 20, chunk_sleep_ms: 200, ..body(good.as_bytes()) });
    let t0 = Instant::now();
    assert_eq!(check_with(&p, "1.6.0", 8.0, CHECK_DEADLINE_S, 0.5), (Status::Error, None), "trickle");
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    srv.set(&sig_path, Route { delay_ms: 600, ..body(good.as_bytes()) });
    assert_eq!(check_with(&p, "1.6.0", 8.0, 0.3, SIG_DEADLINE_S).0, Status::Newer,
               "the signature's deadline is its own");

    // the info is checked again at download time, on the values the download will use
    serve(Some(good.as_bytes()), none.clone());
    let info = check(&p, "1.6.0", 8.0).1.unwrap();
    srv.remove(&canon_path());
    for bad in [
        UpdateInfo { size: info.size + 1, ..info.clone() },
        UpdateInfo { sha256: "ef".repeat(32), ..info.clone() },
        UpdateInfo { version: "9.9.1".into(), ..info.clone() },
        UpdateInfo { signature: String::new(), ..info.clone() },
        UpdateInfo { signature: sshsig(&stranger, "9.9.0", size, &sha, NAMESPACE), ..info.clone() },
    ] {
        let e = dl(&p, &bad, &dest, &DownloadOpts { allowed_hosts: local(), ..Default::default() }).unwrap_err();
        assert!(e.0.contains("signature"), "{e}");
    }
    assert!(listing(&dest).is_empty(), "{:?}", listing(&dest));
    let _ = fs::remove_dir_all(dest);
}

// ------------------------------------------------------------------------------------------------ download

#[test]
fn download_paths() {
    let _g = serial();
    let srv = Server::start();
    let p = policy(&srv, vec![]);
    let b = noise(300_000, 7);
    let info = info_for(&srv, &b);
    srv.set(&canon_path(), body(&b));
    let dest = tmp("dl");
    let opts = DownloadOpts { allowed_hosts: local(), ..Default::default() };

    let mut calls = vec![];
    let f = download(&p, &info, &dest, &mut |d, t| calls.push((d, t)), &opts).unwrap();
    assert_eq!(f, plain(&fs::canonicalize(&dest).unwrap()).join(NAME));
    assert_eq!(fs::read(&f).unwrap(), b);
    assert_eq!(listing(&dest), [NAME], "no .part left");
    assert!(calls.len() >= 2 && *calls.last().unwrap() == (b.len() as u64, b.len() as u64));
    assert!(calls.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(!download_running(), "lock released");
    fs::remove_file(&f).unwrap();

    srv.set("/dl/real", body(&b));
    srv.set(&canon_path(), redirect(&format!("{}/dl/real", srv.base)));
    assert_eq!(fs::read(dl(&p, &info, &dest, &opts).unwrap()).unwrap(), b, "allowed redirect followed");
    fs::remove_file(dest.join(NAME)).unwrap();

    let refused = |label: &str, srv_route: Option<Route>, inf: &UpdateInfo, o: &DownloadOpts| -> String {
        if let Some(r) = srv_route {
            srv.set(&canon_path(), r);
        }
        let e = dl(&p, inf, &dest, o).expect_err(label);
        assert!(listing(&dest).is_empty(), "{label}: {:?}", listing(&dest));
        assert!(!download_running(), "{label}: lock");
        e.0
    };
    let ok = Some(body(&b));
    assert!(refused("sha256 empty", ok.clone(), &UpdateInfo { sha256: String::new(), ..info.clone() }, &opts)
        .contains("sha256"));
    refused("sha256 malformed", ok.clone(), &UpdateInfo { sha256: "zz".repeat(32), ..info.clone() }, &opts);
    refused("URL not canonical", ok.clone(), &UpdateInfo { asset_url: format!("{}/dl/real", srv.base), ..info.clone() },
            &opts);
    refused("junk tag", ok.clone(), &UpdateInfo { tag: "v9.9.0/../x".into(), ..info.clone() }, &opts);
    refused("bigger", ok.clone(), &UpdateInfo { size: info.size + 10, ..info.clone() }, &opts);
    refused("smaller", ok.clone(), &UpdateInfo { size: info.size - 10, ..info.clone() }, &opts);
    refused("truncated", Some(Route { clen: Some(Some(b.len())), ..body(&b[..1000]) }), &info,
            &DownloadOpts { timeout_s: 3.0, allowed_hosts: local(), ..Default::default() });
    let mut longer = b.clone();
    longer.extend(b"EXTRA".repeat(100));
    assert!(refused("over-length, no length", Some(Route { clen: Some(None), ..body(&longer) }), &info, &opts)
        .contains("size mismatch: more than"));
    // shorter than listed, no Content-Length, and the listed sha256 is the short body's: only the size check sees it
    let short = &b[..1000];
    let e = refused("short body, sha of it", Some(Route { clen: Some(None), ..body(short) }),
                    &UpdateInfo { sha256: sha_hex(short), ..info.clone() }, &opts);
    assert!(e.starts_with("size mismatch: got 1000"), "{e}");
    refused("wrong sha256", ok.clone(), &UpdateInfo { sha256: "00".repeat(32), ..info.clone() }, &opts);
    srv.remove(&canon_path());
    refused("HTTP 404", None, &info, &opts);
    assert!(refused("not HTTP", Some(Route { raw: Some(b"HTTX/9 garbage\r\n\r\n".to_vec()), ..Default::default() }),
                    &info, &opts).contains("download failed"));
    assert!(refused("redirect to a disallowed host", Some(redirect("https://evil.example.com/x.exe")), &info, &opts)
        .contains("redirect"));
    let port = srv.base.rsplit(':').next().unwrap().to_string();
    refused("redirect to localhost", Some(redirect(&format!("http://localhost:{port}/dl/real"))), &info, &opts);
    refused("redirect to file://", Some(redirect("file:///C:/Windows/win.ini")), &info, &opts);
    refused("redirect https -> http", Some(redirect(&format!("http://github.com{}", canon_path()))), &info,
            &DownloadOpts { allowed_hosts: Some(vec!["127.0.0.1".into(), "github.com".into()]), ..Default::default() });
    refused("redirect to https on another port", Some(redirect(&format!("https://127.0.0.1:{port}/dl/real"))), &info,
            &opts);
    refused("127.0.0.1 not in the default hosts", ok.clone(), &info, &DownloadOpts::default());
    let e = dl(&Policy { allow_local_http: false, ..p.clone() }, &info, &dest, &opts).unwrap_err();
    assert!(e.0.contains("refusing"), "plain http without the test flag: {e}");
    for bad in ["../AgentStart-Setup-9.9.0.exe", "..\\AgentStart-Setup-9.9.0.exe", "sub/AgentStart-Setup-9.9.0.exe",
                "C:AgentStart-Setup-9.9.0.exe", "evil.exe", "AgentStart-Setup-9..9.exe", "AgentStart-Setup-9.9.0.exe\n"]
    {
        refused(bad, ok.clone(), &UpdateInfo { asset_name: bad.into(), ..info.clone() }, &opts);
    }
    assert!(!dest.parent().unwrap().join(NAME).exists(), "nothing written outside dest");

    // dest_dir is a file / under a file
    let afile = dest.join("a-file");
    fs::write(&afile, b"x").unwrap();
    assert!(dl(&p, &info, &afile, &opts).is_err());
    assert!(dl(&p, &info, &afile.join("sub"), &opts).is_err());
    fs::remove_file(&afile).unwrap();

    // a stale .part of ours is replaced
    srv.set(&canon_path(), body(&b));
    fs::write(dest.join(format!("{NAME}.part")), b"stale junk").unwrap();
    assert_eq!(fs::read(dl(&p, &info, &dest, &opts).unwrap()).unwrap(), b);
    assert_eq!(listing(&dest), [NAME]);
    fs::remove_file(dest.join(NAME)).unwrap();

    // a .part held open by someone else is neither deleted nor shared
    {
        let held = dest.join(format!("{NAME}.part"));
        let mut o = OpenOptions::new();
        o.write(true).create(true);
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0x1 | 0x2); // read + write, no delete (what Python's open() allows)
        }
        let mut hf = o.open(&held).unwrap();
        hf.write_all(b"someone else's data").unwrap();
        assert!(dl(&p, &info, &dest, &opts).is_err());
        drop(hf);
        assert_eq!(fs::read(&held).unwrap(), b"someone else's data");
        fs::remove_file(held).unwrap();
    }
    let _ = fs::remove_dir_all(dest);
}

#[test]
fn download_cancel_deadline_and_one_at_a_time() {
    let _g = serial();
    let srv = Server::start();
    let p = policy(&srv, vec![]);
    let dest = tmp("dl2");
    let big = noise(4_000_000, 9);
    let big_info = info_for(&srv, &big);
    srv.set(&canon_path(), Route { chunk: 64 * 1024, chunk_sleep_ms: 10, ..body(&big) });

    // cancel mid-stream
    let stop = AtomicBool::new(false);
    let mut seen = vec![];
    let e = download(&p, &big_info, &dest, &mut |d, _| {
        seen.push(d);
        if seen.len() == 3 {
            stop.store(true, Ordering::SeqCst);
        }
    }, &DownloadOpts { stop: Some(&stop), allowed_hosts: local(), ..Default::default() })
    .unwrap_err();
    assert_eq!(e.0, "cancelled");
    assert!(seen.len() >= 3 && seen.len() < 10 && *seen.last().unwrap() < big_info.size, "{}", seen.len());
    assert!(listing(&dest).is_empty());
    let set = AtomicBool::new(true);
    let e = dl(&p, &big_info, &dest, &DownloadOpts { stop: Some(&set), allowed_hosts: local(), ..Default::default() });
    assert_eq!(e.unwrap_err().0, "cancelled", "pre-set");

    // overall deadline vs a trickling server, and vs a stall shorter than the per-read timeout
    let trickle = noise(20_000, 5);
    srv.set(&canon_path(), Route { chunk: 16, chunk_sleep_ms: 20, ..body(&trickle) });
    let t0 = Instant::now();
    let e = dl(&p, &info_for(&srv, &trickle), &dest,
               &DownloadOpts { timeout_s: 10.0, deadline_s: 1.0, allowed_hosts: local(), ..Default::default() });
    assert_eq!(e.unwrap_err().0, "timed out");
    assert!(t0.elapsed() < Duration::from_secs(5));
    let stall = noise(300, 4);
    srv.set(&canon_path(), Route { chunk: 100, chunk_sleep_ms: 15_000, ..body(&stall) });
    let t0 = Instant::now();
    let e = dl(&p, &info_for(&srv, &stall), &dest,
               &DownloadOpts { timeout_s: 30.0, deadline_s: 1.0, allowed_hosts: local(), ..Default::default() });
    assert_eq!(e.unwrap_err().0, "timed out", "stall");
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    assert!(listing(&dest).is_empty());

    // one download at a time; the refused one leaves the first one's .part alone
    srv.set(&canon_path(), Route { chunk: 64 * 1024, chunk_sleep_ms: 10, ..body(&big) });
    let stop_a = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let (p2, info2, dest2, s2, st2) = (p.clone(), big_info.clone(), dest.clone(), stop_a.clone(), started.clone());
    let a = std::thread::spawn(move || {
        download(&p2, &info2, &dest2, &mut |_, _| st2.store(true, Ordering::SeqCst),
                 &DownloadOpts { stop: Some(&s2), allowed_hosts: local(), ..Default::default() })
    });
    let t0 = Instant::now();
    while !started.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = listing(&dest);
    let e = dl(&p, &info_for(&srv, b"x"), &dest, &DownloadOpts { allowed_hosts: local(), ..Default::default() });
    assert_eq!(e.unwrap_err().0, "another download is running");
    assert_eq!(before, [format!("{NAME}.part")]);
    assert_eq!(listing(&dest), before);
    // cleanup leaves the running download's .part alone
    assert_eq!(cleanup_old(&dest, "1.0"), 0);
    stop_a.store(true, Ordering::SeqCst);
    assert_eq!(a.join().unwrap().unwrap_err().0, "cancelled");
    assert!(listing(&dest).is_empty() && !download_running());
    let _ = fs::remove_dir_all(dest);
}

// ------------------------------------------------------------------------------------------------ cleanup

#[test]
fn cleanup() {
    let _g = serial();
    let d = tmp("cleanup");
    for n in ["AgentStart-Setup-1.5.0.exe", "AgentStart-Setup-1.6.0.exe", "AgentStart-Setup-1.6.exe",
              "AgentStart-Setup-1.7.0.exe", "AgentStart-Setup-1.6.0.exe.part", "AgentStart-Setup-2.0.0.exe.part",
              "evil.exe", "random.part", "AgentStart-Setup-1.0.0.exe.bak", "agentstart-setup-1.0.0.exe.txt",
              "AgentStart-Setup-1.0.0.exe.part.exe"]
    {
        fs::write(d.join(n), b"x").unwrap();
    }
    let sub = d.join("AgentStart-Setup-1.0.0.exe"); // a DIRECTORY with an installer-like name
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("AgentStart-Setup-1.0.0.exe"), b"nested").unwrap();
    assert_eq!(cleanup_old(&d, "1.6.0"), 5);
    assert_eq!(listing(&d), ["AgentStart-Setup-1.0.0.exe", "AgentStart-Setup-1.0.0.exe.bak",
                             "AgentStart-Setup-1.0.0.exe.part.exe", "AgentStart-Setup-1.7.0.exe",
                             "agentstart-setup-1.0.0.exe.txt", "evil.exe", "random.part"]);
    assert!(sub.join("AgentStart-Setup-1.0.0.exe").exists(), "no recursion");
    fs::write(d.join("AgentStart-Setup-1.0.0.exe.part"), b"x").unwrap();
    assert_eq!(cleanup_old(&d, "banana"), 1, "junk current version: installers kept, .part removed");
    assert!(d.join("AgentStart-Setup-1.7.0.exe").exists());
    {
        let mut o = OpenOptions::new();
        o.read(true);
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0x1);
        let _held = o.open(d.join("AgentStart-Setup-1.7.0.exe")).unwrap();
        assert_eq!(cleanup_old(&d, "9.0"), 0, "a file in use is skipped");
    }
    // while a download runs, .part files stay
    fs::write(d.join("AgentStart-Setup-1.0.0.exe.part"), b"x").unwrap();
    DOWNLOADING.store(true, Ordering::SeqCst);
    let n = cleanup_old(&d, "1.0");
    DOWNLOADING.store(false, Ordering::SeqCst);
    assert_eq!(n, 0);
    assert!(d.join("AgentStart-Setup-1.0.0.exe.part").exists());
    // a link with an installer name is skipped, its target untouched (needs Developer Mode or admin to make)
    let outside = tmp("cleanup-outside").join("keep.exe");
    fs::write(&outside, b"keep me").unwrap();
    if std::os::windows::fs::symlink_file(&outside, d.join("AgentStart-Setup-1.1.0.exe")).is_ok() {
        assert_eq!(cleanup_old(&d, "9.0"), 2, "1.7.0 (no longer in use) and the .part, not the link");
        assert!(fs::symlink_metadata(d.join("AgentStart-Setup-1.1.0.exe")).is_ok(), "link kept");
    } else {
        eprintln!("NOTE: cannot create symlinks here; the link case is skipped");
        assert_eq!(cleanup_old(&d, "9.0"), 2, "1.7.0 (no longer in use) and the .part");
    }
    assert_eq!(fs::read(&outside).unwrap(), b"keep me");
    assert_eq!(cleanup_old(&d.join("nope"), "1.0"), 0);
    assert_eq!(cleanup_old(&d.join("evil.exe"), "1.0"), 0);
    let _ = fs::remove_dir_all(d);
}

#[test]
fn download_dir_layout() {
    let base = tmp("lad");
    let d = download_dir_in(&base).unwrap();
    assert_eq!(d, base.join("AgentStart").join("updates"));
    assert!(d.is_dir());
    let _ = fs::remove_dir_all(base);
}

// ------------------------------------------------------------------------------------------------ launch

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

fn recorder(calls: &Calls) -> impl Fn(&[String]) -> std::io::Result<()> + '_ {
    move |argv: &[String]| {
        calls.lock().unwrap().push(argv.to_vec());
        Ok(())
    }
}

#[test]
fn launch() {
    let dest = tmp("launch");
    let good = dest.join(NAME);
    let mut content = b"MZ".to_vec();
    content.extend(noise(3_000_000, 11));
    fs::write(&good, &content).unwrap();
    let sha = sha_hex(&content);
    let real = plain(&fs::canonicalize(&good).unwrap()).to_string_lossy().into_owned();
    let calls: Calls = Arc::default();
    let rec = recorder(&calls);
    launch_installer(&good, &sha, &dest, &LaunchOpts::default(), &rec).unwrap();
    let base_argv: Vec<String> =
        [real.as_str(), "/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"].iter().map(|s| s.to_string()).collect();
    assert_eq!(*calls.lock().unwrap(), std::slice::from_ref(&base_argv), "exact argv, spawned once");

    let idir = r"C:\Users\Some One\AppData\Local\Programs\Agent Start";
    let lpath = r"C:\Users\Some One\AppData\Local\AgentStart\updates\setup log.txt";
    calls.lock().unwrap().clear();
    let full_dir = format!("{idir}\\");
    launch_installer(&good, &sha.to_uppercase(), &dest,
                     &LaunchOpts { install_dir: Some(&full_dir), log_path: Some(lpath), wait_pid: Some(4242) }, &rec)
        .unwrap();
    let mut full = base_argv.clone();
    full.extend(["/WAITPID=4242".to_string(), format!("/DIR={idir}"), format!("/LOG={lpath}")]);
    assert_eq!(calls.lock().unwrap().last().unwrap(), &full, "argv order; trailing separator stripped");

    // the handle is held (deny write / delete) while the spawner runs; reading stays allowed
    let probe: Arc<Mutex<HashMap<&str, bool>>> = Arc::default();
    let pr = probe.clone();
    let sha2 = sha.clone();
    let during = move |argv: &[String]| {
        let p = PathBuf::from(&argv[0]);
        let mut m = pr.lock().unwrap();
        m.insert("write", OpenOptions::new().write(true).open(&p).is_ok());
        m.insert("append", OpenOptions::new().append(true).open(&p).is_ok());
        m.insert("remove", fs::remove_file(&p).is_ok());
        m.insert("rename", fs::rename(&p, p.with_extension("moved")).is_ok());
        m.insert("read", fs::read(&p).map(|b| sha_hex(&b)).ok().as_deref() == Some(sha2.as_str()));
        Ok(())
    };
    launch_installer(&good, &sha, &dest, &LaunchOpts::default(), &during).unwrap();
    let m = probe.lock().unwrap().clone();
    assert_eq!((m["write"], m["append"], m["remove"], m["rename"], m["read"]), (false, false, false, false, true),
               "{m:?}");
    assert!(OpenOptions::new().write(true).open(&good).is_ok(), "released after return");

    calls.lock().unwrap().clear();
    for s in ["", "xyz", &"00".repeat(32), &sha_hex(b"MZ")] {
        assert!(launch_installer(&good, s, &dest, &LaunchOpts::default(), &rec).is_err(), "sha {s:?}");
    }
    assert!(OpenOptions::new().write(true).open(&good).is_ok(), "released after a mismatch");
    for o in [
        LaunchOpts { wait_pid: Some(0), ..Default::default() },
        LaunchOpts { install_dir: Some("Programs\\Agent Start"), ..Default::default() },
        LaunchOpts { install_dir: Some("C:\\a\" /LOG=C:\\x"), ..Default::default() },
        LaunchOpts { install_dir: Some("C:\\a\nb"), ..Default::default() },
        LaunchOpts { log_path: Some(""), ..Default::default() },
    ] {
        assert!(launch_installer(&good, &sha, &dest, &o, &rec).is_err());
    }
    let outside_dir = tmp("launch-outside");
    let outside = outside_dir.join(NAME);
    fs::write(&outside, b"MZ").unwrap();
    fs::write(dest.join("evil.exe"), b"MZ").unwrap();
    fs::create_dir_all(dest.join("sub")).unwrap();
    fs::write(dest.join("sub").join(NAME), b"MZ").unwrap();
    fs::write(dest.join(format!("{NAME}.part")), b"MZ").unwrap();
    let ms = sha_hex(b"MZ");
    for p in [outside.clone(), dest.join("evil.exe"), dest.join("sub").join(NAME), dest.join("AgentStart-Setup-9.9.1.exe"),
              dest.join("..").join(NAME), dest.join(format!("{NAME}.part"))]
    {
        assert!(launch_installer(&p, &ms, &dest, &LaunchOpts::default(), &rec).is_err(), "{}", p.display());
    }
    assert!(calls.lock().unwrap().is_empty(), "nothing spawned for any refusal");

    let boom = |_: &[String]| Err(std::io::Error::other("nope"));
    let e = launch_installer(&good, &sha, &dest, &LaunchOpts::default(), &boom).unwrap_err();
    assert!(e.0.contains("could not start installer"), "{e}");
    assert!(OpenOptions::new().write(true).open(&good).is_ok(), "released after a spawn failure");
    let _ = fs::remove_dir_all(dest);
    let _ = fs::remove_dir_all(outside_dir);
}
