use super::*;

const HOME: &str = r"C:\Users\me\AppData\Local\hermes";

fn identify(extra: Value) -> Vec<u8> {
    let mut result = json!({
        "protocol": 1, "kind": "gateway", "pid": 4242, "runtime_protocol": 1, "state": "ready",
        "instance_id": "inst-1", "authority_epoch": 3, "api_origin": "http://127.0.0.1:9119",
        "capabilities": ["session-authority-v1", "other"], "supervisor": "none",
        "served_profiles": [{"home": "c:/users/me/appdata/local/hermes/", "profile_id": "default"},
                            {"home": "C:\\Users\\me\\AppData\\Local\\hermes\\profiles\\work", "profile_id": "work"}],
    });
    for (k, v) in extra.as_object().unwrap() {
        result[k] = v.clone();
    }
    format!("{}\n", json!({"ok": true, "protocol": 1, "id": 1, "result": result})).into_bytes()
}

#[test]
fn pipe_name_is_hermes_hash_of_the_home() {
    // Python: hashlib.sha256(os.path.normcase(r"C:\Users\guest\AppData\Local\hermes").encode()).hexdigest()[:16]
    assert_eq!(pipe_name(r"C:\Users\guest\AppData\Local\hermes"), r"\\.\pipe\hermes-gateway-d7168adc1c7e7ecf");
    assert_eq!(pipe_name("c:/users/guest/appdata/local/hermes/"), pipe_name(r"C:\Users\guest\AppData\Local\hermes"));
    assert_eq!(home_key(r"C:\"), r"c:\");
}

#[test]
fn only_read_verbs_and_methods_are_encoded() {
    assert_eq!(serde_json::from_str::<Value>(IDENTIFY_REQUEST).unwrap()["verb"], "identify");
    assert!(IDENTIFY_REQUEST.ends_with('\n') && IDENTIFY_REQUEST.matches('\n').count() == 1);
    let ep = parse_identify(&identify(json!({})), HOME).unwrap();
    let t = ticket_request(&ep, false);
    let v: Value = serde_json::from_str(t.trim_end()).unwrap();
    assert_eq!(v["verb"], "session-ticket");
    assert_eq!(v["params"], json!({"profile_id": "default", "instance_id": "inst-1", "purpose": "interactive"}));
    assert_eq!(v.as_object().unwrap().len(), 4, "Hermes refuses any other key in the envelope");
    let a: Value = serde_json::from_str(&rpc_text(7, &Read::ActiveList)).unwrap();
    assert_eq!(
        (a["method"].as_str(), a["id"].as_u64(), &a["params"]),
        (Some("session.active_list"), Some(7), &json!({}))
    );
    let b: Value = serde_json::from_str(&rpc_text(8, &Read::Breakdown("s\"1".into()))).unwrap();
    assert_eq!(b["method"], "session.context_breakdown");
    assert_eq!(b["params"], json!({"session_id": "s\"1"}), "the id is JSON-escaped, never spliced");
}

#[test]
fn identify_is_judged() {
    let ep = parse_identify(&identify(json!({})), HOME).unwrap();
    assert_eq!(ep, Endpoint { profile_id: "default".into(), instance_id: "inst-1".into(), host: "127.0.0.1".into(),
                              port: 9119 });
    assert_eq!(ep.authority(), "127.0.0.1:9119");
    let v6 = parse_identify(&identify(json!({"api_origin": "http://[::1]:9200"})), HOME).unwrap();
    assert_eq!(v6.authority(), "[::1]:9200");
    let not = |extra: Value| parse_identify(&identify(extra), HOME).unwrap_err();
    assert_eq!(not(json!({"state": "starting"})), Why::NotReady);
    assert_eq!(not(json!({"state": "draining", "capabilities": []})), Why::NotReady);
    assert_eq!(not(json!({"capabilities": ["other"]})), Why::NotReady);
    assert_eq!(not(json!({"runtime_protocol": 2})), Why::Odd);
    assert_eq!(not(json!({"instance_id": ""})), Why::Odd);
    for origin in ["http://192.168.1.5:9119", "https://127.0.0.1:9119", "http://localhost:9119",
                   "http://127.0.0.1:9119/x", "http://127.0.0.1", "http://u@127.0.0.1:1", "http://::1:9119",
                   "http://127.0.0.1:0"] {
        assert_eq!(not(json!({"api_origin": origin})), Why::Odd, "{origin}");
    }
    // this home not served, or served twice
    assert_eq!(not(json!({"served_profiles": [{"home": "D:\\other", "profile_id": "x"}]})), Why::Odd);
    let twice = json!([{"home": HOME, "profile_id": "a"}, {"home": HOME, "profile_id": "b"}]);
    assert_eq!(not(json!({"served_profiles": twice})), Why::Odd);
    // a refusal, a broken envelope, no answer
    let refusal = b"{\"ok\": false, \"error\": \"x\", \"protocol\": 1, \"id\": 1}\n";
    assert_eq!(parse_identify(refusal, HOME), Err(Why::Refused));
    assert_eq!(parse_identify(b"{\"ok\": true, \"protocol\": 1, \"id\": 2, \"result\": {}}\n", HOME), Err(Why::Odd));
    assert_eq!(parse_identify(b"", HOME), Err(Why::Odd));
}

#[test]
fn ticket_is_judged_and_never_shown() {
    let ep = parse_identify(&identify(json!({})), HOME).unwrap();
    let answer = |r: Value| format!("{}\n", json!({"ok": true, "protocol": 1, "id": 1, "result": r})).into_bytes();
    let good = json!({"ticket": "Ab-_09xYZ", "expires_in_seconds": 30, "instance_id": "inst-1",
                      "profile_id": "default", "runtime_protocol": 1});
    let t = parse_ticket(&answer(good.clone()), &ep).unwrap();
    assert_eq!(t.expose(), "Ab-_09xYZ");
    assert_eq!(format!("{t:?}"), "Ticket(<redacted>)");
    assert!(!format!("{:?}", Some(&t)).contains("Ab-_"));
    let mut other = good.clone();
    other["instance_id"] = json!("inst-2");
    assert_eq!(parse_ticket(&answer(other), &ep).unwrap_err(), Why::Refused);
    for bad in ["", "a b", "a\r\nX: 1", "a,b", "ä", &"x".repeat(257)] {
        let mut r = good.clone();
        r["ticket"] = json!(bad);
        assert_eq!(parse_ticket(&answer(r), &ep).unwrap_err(), Why::Odd, "{bad:?}");
    }
}

#[test]
fn wipe_overwrites_the_whole_allocation() {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(b"secret-ticket");
    let ptr = b.as_ptr();
    wipe_bytes(&mut b);
    assert!(b.is_empty());
    assert_eq!(b.as_ptr(), ptr, "same allocation, not a new one");
    // SAFETY (test): the allocation is still owned by b (cleared, capacity kept); its bytes are initialised
    let after = unsafe { std::slice::from_raw_parts(ptr, 64) };
    assert!(after.iter().all(|x| *x == 0), "{after:?}");
}

#[test]
fn an_old_hermes_refusing_restart_wait_is_recognised() {
    let ep = parse_identify(&identify(json!({})), HOME).unwrap();
    let with: Value = serde_json::from_str(ticket_request(&ep, true).trim_end()).unwrap();
    assert_eq!(with["params"]["restart_wait"], "refuse");
    let without: Value = serde_json::from_str(ticket_request(&ep, false).trim_end()).unwrap();
    assert!(without["params"].get("restart_wait").is_none());
    let old: &[u8] =
        b"{\"ok\": false, \"error\": \"PermissionError: invalid bootstrap parameters\", \"protocol\": 1, \"id\": 1}\n";
    assert!(unknown_params(old));
    assert!(!unknown_params(b"{\"ok\": false, \"error\": \"PermissionError: stale runtime instance\"}\n"));
}

#[test]
fn answers_and_events_are_told_apart() {
    assert_eq!(answer_id("{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{}}"), Some(3));
    assert_eq!(answer_id("{\"jsonrpc\":\"2.0\",\"id\":4,\"error\":{\"code\":1}}"), Some(4));
    assert_eq!(answer_id("{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{\"type\":\"gateway.ready\"}}"), None);
    assert_eq!(answer_id("{\"method\":\"x\",\"id\":5}"), None, "a server request is not our answer");
    assert_eq!(answer_id("not json"), None);
}

#[test]
fn session_is_picked() {
    let list = |rows: Value| json!({"jsonrpc": "2.0", "id": 1, "result": {"sessions": rows}}).to_string();
    let row = |id: &str, status: &str, at: f64| json!({"id": id, "status": status, "last_active": at});
    assert_eq!(pick_session(&list(json!([]))), Ok(None));
    let idle = list(json!([row("old", "idle", 10.0), row("new", "idle", 20.0)]));
    assert_eq!(pick_session(&idle), Ok(Some(Pick { session_id: "new".into(), busy: false })));
    let turn = list(json!([row("old", "working", 10.0), row("new", "idle", 20.0)]));
    assert_eq!(pick_session(&turn), Ok(Some(Pick { session_id: "old".into(), busy: true })));
    let asks = list(json!([row("a", "waiting", 1.0)]));
    assert!(pick_session(&asks).unwrap().unwrap().busy);
    let no_id = list(json!([{"status": "idle", "last_active": 99.0}, row("x", "idle", 1.0)]));
    assert_eq!(pick_session(&no_id).unwrap().unwrap().session_id, "x");
    assert_eq!(pick_session("{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":4064}}"), Err(Why::Refused));
    assert_eq!(pick_session("{\"result\":{}}"), Err(Why::Odd));
}

#[test]
fn backoff_doubles_to_a_minute() {
    let mut b = Backoff::default();
    let waits: Vec<f64> = (0..7).map(|_| b.fail()).collect();
    assert_eq!(waits, [5.0, 10.0, 20.0, 40.0, 60.0, 60.0, 60.0]);
    b.reset();
    assert_eq!(b.fail(), 5.0);
}

#[test]
fn reads_only_when_shown_serving_and_quiet() {
    assert!(due(true, true, true, false, None));
    assert!(due(true, true, true, false, Some(5.0)));
    assert!(!due(true, true, true, false, Some(4.9)), "at most every 5 s");
    assert!(!due(false, true, true, false, None), "switched off");
    assert!(!due(true, false, true, false, None), "window hidden");
    assert!(!due(true, true, false, false, None), "engine not serving");
    assert!(!due(true, true, true, true, None), "a reply is being generated");
}

#[test]
fn messages_are_fixed_words() {
    for w in [Why::NotRunning, Why::NotReady, Why::Refused, Why::Odd, Why::NoSession, Why::Connecting] {
        assert!(w.words().starts_with("Hermes") || w.words().contains("Hermes"), "{w:?}");
    }
}
