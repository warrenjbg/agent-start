use super::*;

/// From Basalt's documentation, not from a real run (tests/fixtures/fit/README.md).
const DOCS: &str = include_str!("../../../../../tests/fixtures/fit/basalt_plan_docs.json");

fn v(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

const LAUNCH: &str = r"serve D:\m\Nano.basalt --host 127.0.0.1 --port 8090 --max-context 262144
    --conversation-cache-mib 768 --spec 0 --ram-reserve-mib 6144 --kv int8 --vram-reserve-mib 256 --pool-workers 8
    --vision dynamic";

fn call(reserve_gib: f64) -> PlanCall {
    PlanCall { args: vec![], notes: vec![], reserve_gib }
}

fn changed(f: impl FnOnce(&mut Value)) -> String {
    let mut p: Value = serde_json::from_str(DOCS).unwrap();
    f(&mut p);
    p.to_string()
}

#[test]
fn the_rows_launch_becomes_the_planners_arguments() {
    let c = plan_call(&v(LAUNCH)).unwrap();
    assert_eq!(c.args, v(r"--model D:\m\Nano.basalt --serve --max-context 262144 --conversation-cache-mib 768 --spec 0
        --ram-reserve-mib 6144 --kv int8 --vram-reserve-mib 256 --vision --gpu-plan"));
    assert_eq!(c.reserve_gib, 6.0);
    // --flag=value, the pack by --model, pictures off, Basalt's own reserve
    let c = plan_call(&v(r"serve --model D:\m\a.basalt --kv=fp16 --vision off")).unwrap();
    assert_eq!(c.args, v(r"--model D:\m\a.basalt --serve --kv fp16 --gpu-plan"));
    assert_eq!(c.reserve_gib, 2.0);
    let c = plan_call(&v(r"serve D:\m\a.basalt --vision cpu")).unwrap();
    assert!(!c.args.contains(&"--vision".to_string()));
    assert_eq!(c.notes, ["The picture reader's own memory is not counted"]);
}

#[test]
fn a_key_never_reaches_the_planner_and_an_unknown_flag_means_no_answer() {
    for launch in [r"serve D:\m\a.basalt --api-key s3cret --kv int8", r"serve D:\m\a.basalt --api-key=s3cret"] {
        assert!(!plan_call(&v(launch)).unwrap().args.join(" ").contains("s3cret"));
    }
    let e = plan_call(&v(r"serve D:\m\a.basalt --new-thing s3cret")).unwrap_err();
    assert_eq!(e, "--new-thing is not known here, so a plan could be wrong");
    for bad in [r"serve D:\m\a.basalt s3cret", r"serve D:\m\a.basalt --kv s3cret/x", r"serve D:\m\a.basalt --s3=cret",
                r"serve D:\m\a.basalt --kv", r"serve D:\m\a.basalt --ram-reserve-mib lots", "serve", "run x.basalt"] {
        let e = plan_call(&v(bad)).unwrap_err();
        assert!(!e.contains("cret"), "{bad}: {e}");
    }
}

#[test]
fn the_documented_answer_is_read_in_gib() {
    let a = read_plan(DOCS, &call(2.0));
    assert_eq!(a.verdict, Verdict::Ram);
    assert!((a.vram.need.unwrap() - 14.851).abs() < 0.001 && (a.vram.free.unwrap() - 15.382).abs() < 0.001, "{a:?}");
    assert!((a.ram.need.unwrap() - (18.052 + 2.0)).abs() < 0.001, "what it holds and what it leaves free {a:?}");
    assert!((a.ram.free.unwrap() - 113.851).abs() < 0.001, "{a:?}");
    assert_eq!((a.largest, a.source.clone()), (Some(977_920), Source::Basalt), "the largest for the --kv in use");
    assert!(a.vram.about && a.ram.about);
}

#[test]
fn vision_alone_leaves_the_next_flag() {
    let c = plan_call(&v(r"serve D:\m\a.basalt --vision --mmap-experts --kv int8")).unwrap();
    assert_eq!(c.args, v(r"--model D:\m\a.basalt --serve --mmap-experts --kv int8 --vision --gpu-plan"));
    let c = plan_call(&v(r"serve D:\m\a.basalt --vision")).unwrap();
    assert_eq!(c.args, v(r"--model D:\m\a.basalt --serve --vision --gpu-plan"));
}

#[test]
fn a_failed_run_is_never_a_fit() {
    let fits = changed(|p| p["memory"]["verdict"] = "fits".into());
    assert_eq!(read_plan(&fits, &call(2.0)).verdict, Verdict::Vram);
    assert_eq!(read_refusal(&fits).verdict, Verdict::Unknown);
    assert_eq!(read_refusal(r#"{"error": "no such card"}"#).notes, ["Basalt: no such card"]);
}

#[test]
fn a_figure_no_pc_has_is_not_read() {
    let huge = changed(|p| p["memory"]["host"]["total"] = 1e300.into());
    let a = read_plan(&huge, &call(2.0));
    assert!(a.verdict == Verdict::Unknown || a.ram.need.is_none(), "{a:?}");
}

#[test]
fn each_verdict() {
    let fits = changed(|p| p["memory"]["verdict"] = "fits".into());
    assert_eq!(read_plan(&fits, &call(2.0)).verdict, Verdict::Vram);
    let no = changed(|p| {
        p["memory"]["verdict"] = "no".into();
        p["memory"]["why"] = "2.1 GiB short".into();
        p["memory"]["host"] = Value::Null;
    });
    let a = read_plan(&no, &call(2.0));
    assert_eq!((a.verdict, a.ram.need), (Verdict::No, None));
    assert_eq!(a.notes, ["2.1 GiB short"]);
}

#[test]
fn ram_that_is_not_enough_is_said() {
    // 18.052 GiB held + the reserve against 20 GiB available: enough with 1 GiB kept free, short with 6
    let at = changed(|p| p["memory"]["host"]["available"] = (20.0 * GIB).into());
    assert_eq!(read_plan(&at, &call(1.0)).verdict, Verdict::Ram);
    let Verdict::Short(gib) = read_plan(&at, &call(6.0)).verdict else { panic!("the reserve was not counted") };
    assert!((gib - 4.052).abs() < 0.001, "{gib}");
}

#[test]
fn no_plan_for_the_model_gives_its_reason() {
    let null = r#"{"memory": null, "memory_reason": "this model's start sizes its memory as it allocates"}"#;
    let a = read_plan(null, &call(2.0));
    assert_eq!(a.verdict, Verdict::Unknown);
    assert!(a.notes[0].ends_with("sizes its memory as it allocates"), "{a:?}");
    assert_eq!(read_plan(r#"{"error": "no such card"}"#, &call(2.0)).notes, ["Basalt: no such card"]);
}

#[test]
fn anything_else_is_never_a_guess() {
    let missing = |path: &[&str]| {
        changed(|p| {
            let (last, up) = path.split_last().unwrap();
            let mut at = &mut p["memory"];
            for k in up {
                at = if *k == "0" { &mut at[0] } else { &mut at[*k] };
            }
            at.as_object_mut().unwrap().remove(*last).unwrap();
        })
    };
    let mut bad = vec![
        String::new(), "{".into(), "null".into(), "{}".into(), "not json".into(), r#"{"memory": 5}"#.into(),
        format!("{DOCS}\n{DOCS}"),
        changed(|p| p["memory"]["verdict"] = "maybe".into()),
        changed(|p| p["memory"]["cards"] = serde_json::json!([])),
        changed(|p| p["memory"]["cards"][0]["used"] = "15 GB".into()),
        changed(|p| p["memory"]["host"]["total"] = (-1).into()),
        DOCS[..DOCS.len() / 2].to_string(),
    ];
    for path in [&["verdict"][..], &["cards"], &["host"], &["cards", "0", "used"], &["cards", "0", "free"],
                 &["host", "total"], &["host", "available"]] {
        bad.push(missing(path));
    }
    for b in bad {
        let a = read_plan(&b, &call(2.0));
        assert_eq!((a.verdict, a.vram.need), (Verdict::Unknown, None), "{b}");
    }
    // a context it does not state is left out, not guessed
    assert_eq!(read_plan(&missing(&["largest_context"]), &call(2.0)).largest, None);
}
