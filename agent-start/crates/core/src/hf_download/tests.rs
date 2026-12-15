//! The pure checks of tests/test_hf_download.py (repo input, host policy, listing, selections, sidecar rules, answer
//! checks). The network and disk checks are in agent-start-system against a local fake hub.

use super::*;
use serde_json::json;

#[test]
fn parse_repo_accepts() {
    let x96 = format!("{}/{}", "x".repeat(96), "y".repeat(96));
    let good: Vec<(&str, &str)> = vec![
        ("acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("  acme/tiny.model_v2  ", "acme/tiny.model_v2"),
        ("a/b", "a/b"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF/", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF?library=gguf", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF#files", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF/tree/main", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF/tree/main/sub/dir", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF/blob/main/x-Q4_K_M.gguf", "acme/Tiny-Model-GGUF"),
        ("https://huggingface.co/acme/Tiny-Model-GGUF/resolve/main/x.gguf?download=true", "acme/Tiny-Model-GGUF"),
        ("huggingface.co/acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("https://hf.co/acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("hf.co/acme/Tiny-Model-GGUF/tree/main", "acme/Tiny-Model-GGUF"),
        ("https://www.huggingface.co/acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("HTTPS://HuggingFace.co/acme/Tiny-Model-GGUF", "acme/Tiny-Model-GGUF"),
        ("http://huggingface.co/acme/m", "acme/m"),
        ("acme/x\n", "acme/x"),
        (&x96, &x96),
    ];
    for (text, want) in good {
        assert_eq!(parse_repo(text).as_deref(), Ok(want), "accepts {text:?}");
    }
}

#[test]
fn parse_repo_rejects() {
    let long_owner = format!("{}/y", "x".repeat(97));
    let long_name = format!("a/{}", "b".repeat(97));
    let huge = format!("a/b{}", "c".repeat(5000));
    let huge_url = format!("https://huggingface.co/{}/b", "a".repeat(3000));
    let bad = [
        "", "   ", "acme", "acme/", "/acme/x", "acme/x/y", "acme//x", "acme/x y", "ac me/x", "acme/'x'", "acme/\"x\"",
        "acme/..", "../acme/x", "acme/a..b", "acme/a--b", "acme/x.git", "acme/X.GIT", "acme/-x", "acme/x-",
        "acme/.x", "acme/x.", "acme\\x", "acme/x\\y", "acme/x\ny", "acme/x\0", "acme/x\u{e9}", "acme/x;rm",
        &long_owner, &long_name, &huge,
        "datasets/acme/x", "spaces/acme/x", "datasets/x", "spaces/x", "models/x", "api/models",
        "https://huggingface.co/datasets/acme/x", "https://huggingface.co/spaces/acme/x",
        "https://huggingface.co/api/models/acme/x", "https://huggingface.co/acme",
        "https://huggingface.co/", "https://huggingface.co", "https://huggingface.co/acme/x/discussions",
        "https://huggingface.co/acme/x/tree", "https://huggingface.co/acme/x/blob/main",
        "https://huggingface.co/acme/x/resolve/main", "https://user:pw@huggingface.co/acme/x",
        "https://user@huggingface.co/acme/x", "https://huggingface.co:443/acme/x", "https://huggingface.co:8443/acme/x",
        "https://evil.com/acme/x", "https://huggingface.co.evil.com/acme/x", "https://evilhuggingface.co/acme/x",
        "https://hf.co.evil.com/acme/x", "ftp://huggingface.co/acme/x", "file:///C:/acme/x",
        "https://huggingface.co/acme/x%2F..%2Fy", "https://huggingface.co/acme/..", "https://huggingface.co/../x/y",
        "https://huggingface.co\\@evil.com/acme/x", "https://huggingface.co/acme/x y", &huge_url,
    ];
    for text in bad {
        let e = parse_repo(text).expect_err(&format!("rejects {text:?}"));
        assert_eq!(e.kind, Kind::BadRepo);
    }
}

#[test]
fn host_policy() {
    let later = [
        ("https://huggingface.co/a/b/resolve/c/x.gguf", true),
        ("https://huggingface.co:443/a", true),
        ("https://HuggingFace.CO/a", true),
        ("https://us.aws.cdn.hf.co/xet-bridge-us/1/2?Expires=1", true),
        ("https://eu-west-3.aws.cdn.hf.co/x", true),
        ("https://cas-bridge.xethub.hf.co/x", true),
        ("https://cdn-lfs.hf.co/x", true),
        ("https://cas-server.xethub.hf.co/v1/reconstructions/x", false),
        ("https://transfer.xethub.hf.co/x", false),
        ("https://transfer.xethub-eu.hf.co/x", false),
        ("https://hf.co/x", false),
        ("https://evilhf.co/x", false),
        ("https://hf.co.evil.com/x", false),
        ("https://huggingface.co.evil.com/x", false),
        ("https://evilhuggingface.co/x", false),
        ("https://huggingface.co./x", false),
        ("https://us..cdn.hf.co/x", false),
        ("https://-x.hf.co/x", false),
        ("https://s3.us-east-1.amazonaws.com/x", false),
        ("http://huggingface.co/x", false),
        ("http://us.aws.cdn.hf.co/x", false),
        ("https://huggingface.co:8443/x", false),
        ("https://us.aws.cdn.hf.co:8443/x", false),
        ("https://huggingface.co:80/x", false),
        ("https://huggingface.co:abc/x", false),
        ("https://user:pw@huggingface.co/x", false),
        ("https://user@us.aws.cdn.hf.co/x", false),
        ("https://huggingface.co\\@evil.com/x", false),
        ("https://xn--hgging-xxa.hf.co/x", true),
        ("https://h\u{fc}ggingface.co/x", false),
        ("ftp://huggingface.co/x", false),
        ("//huggingface.co/x", false),
        ("https://huggingface.co/a b", false),
        ("http://127.0.0.1:5555/x", false),
        ("", false),
    ];
    for (url, want) in later {
        assert_eq!(url_allowed(url, false, false), want, "later hop {url:?}");
    }
    for (url, want) in [("https://huggingface.co/api/models/a/b", true), ("https://us.aws.cdn.hf.co/x", false),
                        ("https://hf.co/a/b", false), ("https://cas-bridge.xethub.hf.co/x", false)] {
        assert_eq!(url_allowed(url, true, false), want, "first hop {url:?}");
    }
    assert!(url_allowed("http://127.0.0.1:5555/x", true, true), "local http with the test switch");
    assert!(!url_allowed("http://localhost:5555/x", false, true));
    assert!(!url_allowed("http://127.0.0.2:5555/x", false, true));
    assert!(!url_allowed("http://huggingface.co/x", false, true));
    assert_eq!(Hub::default(), Hub { api_base: "https://huggingface.co".into(),
        resolve_base: "https://huggingface.co".into(), allow_local_http: false }, "the app's hub");
}

fn sib(path: &str, size: u64, sha: &str) -> Value {
    json!({"rfilename": path, "blobId": "0".repeat(40), "size": size, "lfs": {"sha256": sha, "size": size}})
}

fn plain(path: &str) -> Value {
    json!({"rfilename": path, "size": 100})
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn info(repo: &str, siblings: Vec<Value>) -> Value {
    json!({"id": repo, "sha": COMMIT.to_uppercase(), "gated": false, "private": false, "siblings": siblings})
}

#[test]
fn listing() {
    let ab = "ab".repeat(32);
    let mut sibs = vec![
        plain(".gitattributes"), plain("README.md"),
        sib("tiny-Q8_0.gguf", 2000, &"cd".repeat(32)),
        sib("tiny-Q4_K_M.gguf", 1000, &"AB".repeat(32)),
        sib("mmproj-tiny-f16.gguf", 3000, &"ef".repeat(32)),
        sib("Big/Big-Q2_K-00002-of-00003.gguf", 200, &"12".repeat(32)),
        sib("Big/Big-Q2_K-00001-of-00003.gguf", 100, &"11".repeat(32)),
        sib("Big/Big-Q2_K-00003-of-00003.gguf", 300, &"13".repeat(32)),
        plain("config.json"),
    ];
    let long = format!("{}.gguf", "a".repeat(600));
    for p in ["../evil.gguf", "sub/../../evil.gguf", "/abs.gguf", "C:/x.gguf", "C:x.gguf", "a\\b.gguf", "sub//x.gguf",
              "./x.gguf", "con.gguf", "sub/NUL.q4.gguf", "x\0.gguf", "x\n.gguf", "x\u{202e}gguf.gguf", "x /y.gguf",
              "dot./y.gguf", ".gguf", "x?.gguf", "x\".gguf", &long, "x.gguf.exe", "COM\u{b9}.gguf"] {
        sibs.push(sib(p, 1000, &ab));
    }
    sibs.push(plain("nosha.gguf"));
    sibs.push(sib("badsha.gguf", 1000, &"zz".repeat(32)));
    sibs.push(sib("shortsha.gguf", 1000, &"ab".repeat(31)));
    sibs.push(sib("zero.gguf", 0, &ab));
    sibs.push(sib("huge.gguf", MAX_FILE_BYTES + 1, &ab));
    sibs.push(json!({"rfilename": "boolsize.gguf", "size": true, "lfs": {"sha256": ab, "size": true}}));
    sibs.push(json!({"rfilename": "strsize.gguf", "size": "1000", "lfs": {"sha256": ab, "size": "1000"}}));
    sibs.push(json!({"rfilename": "floatsize.gguf", "lfs": {"sha256": ab, "size": 1000.0}}));
    sibs.push(json!({"rfilename": "disagree.gguf", "size": 999, "lfs": {"sha256": ab, "size": 1000}}));
    sibs.push(json!({"rfilename": 123, "size": 1, "lfs": {"sha256": ab, "size": 1}}));
    sibs.extend([json!("not a dict"), Value::Null, json!(["x.gguf"])]);
    let lst = parse_listing(&info("acme/Tiny-Model-GGUF", sibs)).unwrap();
    assert_eq!(lst.repo_id, "acme/Tiny-Model-GGUF");
    assert_eq!(lst.commit, COMMIT, "commit lower-cased");
    let names: Vec<&str> = lst.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["mmproj-tiny-f16.gguf", "tiny-Q4_K_M.gguf", "tiny-Q8_0.gguf", "Big-Q2_K-00001-of-00003.gguf"]);
    assert_eq!(lst.files[1], HfFile { path: "tiny-Q4_K_M.gguf".into(), name: "tiny-Q4_K_M.gguf".into(), size: 1000,
        sha256: ab.clone(), kind: FileKind::Model, supported: true, note: String::new() });
    assert_eq!(lst.files[0].kind, FileKind::Vision);
    let sp = &lst.files[3];
    assert!(sp.kind == FileKind::Split && sp.path == "Big/Big-Q2_K-00001-of-00003.gguf" && sp.size == 600
        && !sp.supported && sp.sha256 == "11".repeat(32));
    assert!(sp.note.contains("3 parts") && sp.note.contains("not supported"));

    let gated =
        |g: Value| parse_listing(&json!({"id": "a/b", "sha": COMMIT, "gated": g, "siblings": [sib("x.gguf", 1, &ab)]}));
    assert_eq!(gated(json!("manual")).unwrap_err().kind, Kind::Gated);
    assert_eq!(gated(json!("auto")).unwrap_err().kind, Kind::Gated);
    assert_eq!(gated(json!(true)).unwrap_err().kind, Kind::Gated);
    assert!(gated(Value::Null).is_ok());
    let mut d = info("a/b", vec![sib("x.gguf", 1, &ab)]);
    d["disabled"] = json!(true);
    assert_eq!(parse_listing(&d).unwrap_err().kind, Kind::NotFound);
    d["disabled"] = json!(false);
    d["private"] = json!(true);
    assert_eq!(parse_listing(&d).unwrap_err().kind, Kind::NotFound);
    for junk in [json!([1, 2, 3]), json!("str"), Value::Null, json!({"id": "acme/j", "siblings": []}),
                 json!({"id": "acme/j", "sha": "xyz", "siblings": []}), info("../etc", vec![sib("x.gguf", 1, &ab)]),
                 json!({"id": "acme/j", "sha": COMMIT, "siblings": {"x.gguf": 1}})] {
        assert_eq!(parse_listing(&junk).unwrap_err().kind, Kind::Network, "{junk}");
    }
    assert_eq!(parse_listing(&info("a/b", vec![plain("README.md"), sib("m.safetensors", 1, &ab)])).unwrap_err().kind,
        Kind::NoGguf);
    assert_eq!(parse_listing(&info("a/b", vec![sib("../x.gguf", 1, &ab), plain("y.gguf")])).unwrap_err().kind,
        Kind::NoGguf);
}

#[test]
fn split_names() {
    assert_eq!(split_name("Big-Q2_K-00001-of-00003.gguf"), Some(("Big-Q2_K", 1, 3)));
    assert_eq!(split_name("x-00001-OF-00002.GGUF"), Some(("x", 1, 2)));
    assert_eq!(split_name("-00001-of-00002.gguf"), None, "an empty stem");
    assert_eq!(split_name("x-0001-of-00002.gguf"), None);
    assert_eq!(split_name("\u{e9}-00001-of-00002.gguf"), Some(("\u{e9}", 1, 2)));
}

fn listing_with(files: Vec<HfFile>) -> RepoListing {
    RepoListing { repo_id: "acme/Tiny".into(), commit: COMMIT.into(), files }
}

fn file(path: &str) -> HfFile {
    HfFile { path: path.into(), name: path.rsplit('/').next().unwrap().into(), size: 10, sha256: "ab".repeat(32),
             kind: FileKind::Model, supported: true, note: String::new() }
}

#[test]
fn selections() {
    let f = file("Q4/model.gguf");
    let l = listing_with(vec![f.clone()]);
    assert!(check_inputs(&l, &f).is_ok());
    assert_eq!(check_inputs(&l, &file("other.gguf")).unwrap_err().kind, Kind::Refused, "not in the listing");
    let mut bad = f.clone();
    bad.name = "x.gguf".into();
    assert_eq!(check_inputs(&l, &bad).unwrap_err().message, "This file name is not safe to save.");
    let mut split = f.clone();
    split.kind = FileKind::Split;
    split.supported = false;
    split.note = "Split into 3 parts".into();
    let l2 = listing_with(vec![split.clone()]);
    assert_eq!(check_inputs(&l2, &split).unwrap_err().message, "Split into 3 parts");
    let e = check_batch(&[file("Q4/model.gguf"), file("Q8/MODEL.gguf")]).unwrap_err();
    assert!(e.kind == Kind::Refused && e.message.contains("Q4/model.gguf") && e.message.contains("Q8/MODEL.gguf"));
    assert!(check_batch(&[file("a.gguf"), file("a.gguf"), file("b.gguf")]).is_ok(), "the same file twice is fine");
    assert!((deadline_for(30 * 1024 * 1024 * 1024) / 3600.0 - 23.07).abs() < 0.01);
    assert_eq!(quote_path("sub dir/x+y.gguf"), "sub%20dir/x%2By.gguf");
    assert_eq!(quote("\u{e9}~a_b.c-d"), "%C3%A9~a_b.c-d");
}

#[test]
fn retry_after_and_http_errors() {
    let h = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_string())
    };
    let e = http_error(429, &h(&[("RateLimit", "\"api\";r=0;t=41")]), "repo");
    assert!(e.kind == Kind::RateLimited && e.retry_after_s == Some(41) && e.message.contains("41 seconds"));
    assert_eq!(http_error(429, &h(&[("Retry-After", " 120 ")]), "repo").retry_after_s, Some(120));
    assert_eq!(http_error(429, &h(&[]), "repo").retry_after_s, None);
    assert_eq!(http_error(429, &h(&[("Retry-After", "999999")]), "repo").retry_after_s, Some(86400));
    assert_eq!(http_error(429, &h(&[("RateLimit", "t=5x")]), "repo").retry_after_s, None);
    assert_eq!(http_error(401, &h(&[("X-Error-Code", "GatedRepo")]), "repo").kind, Kind::Gated);
    assert_eq!(http_error(403, &h(&[("X-Error-Code", " GatedRepo ")]), "repo").kind, Kind::Gated);
    let e = http_error(401, &h(&[]), "repo");
    assert!(e.kind == Kind::NotFound && e.message.contains("does not exist or is private"));
    assert!(http_error(404, &h(&[]), "file").message.contains("no longer available"));
    assert!(http_error(404, &h(&[]), "repo").message.contains("does not exist on Hugging Face"));
    assert_eq!(http_error(500, &h(&[]), "repo").kind, Kind::Network);
    assert!(http_error(418, &h(&[]), "repo").message.contains("HTTP 418"));
}

#[test]
fn sidecar_rules() {
    let f = file("model.gguf");
    let l = listing_with(vec![f.clone()]);
    let id = Identity { ino: 77, dev: 5, birth_ns: Some(1_700_000_000_000_000_000) };
    let text = sidecar_text(&l, &f, Some(id));
    let note = parse_sidecar(text.as_bytes()).unwrap();
    assert!(sidecar_matches(Some(&note), &l, &f), "the note names this file at this commit");
    assert_eq!(proven_identity(Some(&note)), Some(id));
    let bare = parse_sidecar(sidecar_text(&l, &f, None).as_bytes()).unwrap();
    assert!(sidecar_matches(Some(&bare), &l, &f) && proven_identity(Some(&bare)).is_none(),
        "a note without the identity matches but proves nothing");
    let other_commit = RepoListing { commit: "f".repeat(40), ..l.clone() };
    assert!(!sidecar_matches(Some(&note), &other_commit, &f));
    for bad_part in [json!({"ino": 0, "dev": 5, "birth_ns": null}), json!({"ino": 7, "dev": 5}),
                     json!({"ino": 7, "dev": 5, "birth_ns": null, "x": 1}),
                     json!({"ino": true, "dev": 5, "birth_ns": 1}),
                     json!({"ino": 7, "dev": "5", "birth_ns": 1}), json!({"ino": 7, "dev": 5, "birth_ns": 1.5}),
                     json!("x")] {
        let mut n = note.clone();
        n.insert("part".into(), bad_part.clone());
        assert!(proven_identity(Some(&n)).is_none(), "{bad_part}");
    }
    let mut n = note.clone();
    n.insert("size".into(), json!(10.0));
    assert!(!sidecar_matches(Some(&n), &l, &f), "a float size is not a size");
    assert!(parse_sidecar(br#"{"app": "someone-else", "path": "model.gguf"}"#).is_none(), "another app's note");
    assert!(parse_sidecar(&vec![b' '; 5000]).is_none() && parse_sidecar(b"\xff").is_none());
    assert!(parse_sidecar(b"[1]").is_none());

    // another file's kept progress under the same local name
    let q8 = file("Q8/model.gguf");
    let e = other_job(Some(&note), &q8, Some(&l)).unwrap();
    assert!(e.kind == Kind::Exists && e.message.contains("model.gguf from acme/Tiny"), "{}", e.message);
    assert!(other_job(Some(&note), &f, Some(&l)).is_none(), "the same file (any commit) is not another job");
    let other_repo = RepoListing { repo_id: "else/where".into(), ..l.clone() };
    assert!(other_job(Some(&note), &f, Some(&other_repo)).is_some(), "the same path in another repo is");
    assert!(other_job(Some(&note), &f, None).is_none(), "without a listing only the path counts");
    let mut odd = note.clone();
    odd.insert("repo".into(), json!("../x"));
    assert!(other_job(Some(&odd), &q8, None).unwrap().message.contains("of another file"));
    assert!(other_job(None, &f, Some(&l)).is_none());
}

#[test]
fn answer_checks() {
    let f = file("model.gguf");
    let l = listing_with(vec![f.clone()]);
    let hdr = |pairs: Vec<(&'static str, String)>| {
        move |k: &str| pairs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone())
    };
    let ok = hdr(vec![("X-Repo-Commit", COMMIT.to_uppercase()), ("X-Linked-Size", "10".into()),
                      ("X-Linked-ETag", format!("\"{}\"", "ab".repeat(32)))]);
    assert!(check_hub(Some(&ok), &l, &f).is_ok());
    assert!(check_hub(Some(&hdr(vec![("X-Repo-Commit", COMMIT.into())])), &l, &f).is_ok(), "no size / etag: fine");
    for bad in [vec![], vec![("X-Repo-Commit", "f".repeat(40))],
                vec![("X-Repo-Commit", COMMIT.into()), ("X-Linked-Size", "11".into())],
                vec![("X-Repo-Commit", COMMIT.into()), ("X-Linked-Size", "ten".into())],
                vec![("X-Repo-Commit", COMMIT.into()), ("X-Linked-ETag", "\"abc\"".into())]] {
        let e = check_hub(Some(&hdr(bad.clone())), &l, &f).unwrap_err();
        assert_eq!(e.kind, Kind::Mismatch, "{bad:?}");
    }
    assert_eq!(check_hub(None, &l, &f).unwrap_err().kind, Kind::Mismatch, "no hub answer at all");

    assert_eq!(check_response(200, None, Some("100"), 0, 100), Ok(100));
    assert_eq!(check_response(200, None, None, 40, 100), Ok(100), "a 200 to a range request: from zero");
    assert_eq!(check_response(206, Some("bytes 40-99/100"), Some("60"), 40, 100), Ok(60));
    assert_eq!(check_response(206, Some("BYTES  40-99/100"), None, 40, 100), Ok(60));
    for cr in [None, Some("bytes 41-99/100"), Some("bytes 40-98/100"), Some("bytes 40-99/101"), Some("bytes 40-99/*"),
               Some("bytes=40-99/100"), Some("bytes40-99/100")] {
        assert_eq!(check_response(206, cr, None, 40, 100), Err(None), "{cr:?}: start from zero");
    }
    assert_eq!(check_response(206, None, None, 0, 100).unwrap_err().unwrap().kind, Kind::Network, "206 unasked");
    assert_eq!(check_response(204, None, None, 0, 100).unwrap_err().unwrap().kind, Kind::Network);
    assert_eq!(check_response(200, None, Some("99"), 0, 100).unwrap_err().unwrap().kind, Kind::Mismatch);
    assert_eq!(check_response(200, None, Some("x"), 0, 100).unwrap_err().unwrap().kind, Kind::Mismatch);
}
