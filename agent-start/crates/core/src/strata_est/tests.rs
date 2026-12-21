use super::*;
use crate::engine_log::fixtures::text;
use crate::ncx_log::fixtures::{TUNED, ULTRA};
use serde_json::{Value, json};

/// The Python rules' own answers (xtask/strata_rules.py).
fn recorded() -> Value {
    serde_json::from_str(include_str!("../../../../../tests/fixtures/fit/strata_rules.json")).unwrap()
}

fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or_else(|| panic!("{k} in {v}"))
}

#[test]
fn the_recorded_answers_are_of_the_version_the_rules_name() {
    assert_eq!(recorded()["control"], RULES_VERSION);
}

#[test]
fn nemochonk_answers_as_stratas_rule() {
    let all = recorded();
    let cases = all["nemochonk"].as_array().unwrap();
    assert!(cases.len() > 300);
    for c in cases {
        let start = nemochonk::Start {
            file_bytes: c["bytes"].as_u64().unwrap(),
            ctx: c["ctx"].as_i64().unwrap(),
            dmtp5: c["dmtp5"] == true,
            pictures: nemochonk::pictures(c["vision"] != "", "", num(c, "vram")),
        };
        let p = nemochonk::plan(&start, num(c, "vram"), num(c, "free"), num(c, "keep"));
        let got = [p.experts_vram, p.vram_use, p.ram_use, p.ssd, p.short_to_start];
        let want = ["experts_vram", "vram_use", "ram_use", "ssd", "need_more"].map(|k| num(c, k));
        assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.0051), "{got:?} for {c}");
        assert_eq!(p.short_to_start <= 0.0, c["fits"] == true, "{c}");
    }
}

#[test]
fn qwen4_answers_as_stratas_rule() {
    let all = recorded();
    for c in all["qwen4"].as_array().unwrap() {
        let q = quant_of(c["build"].as_str().unwrap()).unwrap();
        let p = qwen4::plan(q, num(c, "vram"), c["ctx"].as_i64().unwrap(), c["kv"].as_str().unwrap(), c["mtp"] == true);
        let p = p.unwrap();
        assert!((p.vram_all - num(c, "need")).abs() < 1e-6 && (p.ram_need() - num(c, "ram")).abs() < 1e-6, "{p:?} {c}");
    }
    assert_eq!(qwen4::plan(&qwen4::QUANTS[0], 15.0, 4096, "int3", true), None, "a format it has no figure for");
}

#[test]
fn flash_next_answers_as_stratas_rule() {
    let all = recorded();
    let f = &all["flash_next"];
    assert!((num(f, "needed") - flash_next::NEEDED_MIB).abs() < 1e-9);
    for (name, gb) in flash_next::SIZES {
        assert_eq!(num(&f["arena_gb"], name), gb);
    }
    for c in f["starts"].as_array().unwrap() {
        let s = flash_next::Start {
            ctx: c["ctx"].as_i64().unwrap(),
            kv: c["kv"].as_str().unwrap(),
            kv_resident: c["kv_resident"].as_i64().unwrap(),
            reserve_mib: c["reserve"].as_i64().unwrap(),
            prefill: c["prefill"].as_str().unwrap(),
            mtp: c["mtp"] == true,
        };
        let got = flash_next::slack_mib(&s, num(c, "vram"));
        assert!((got - num(c, "slack")).abs() < 1e-6, "{got} for {c}");
    }
}

// ---- the sources

const ULTRA_BYTES: u64 = 50_699_124_736;

fn nemo(args: &[&str]) -> Setup {
    let mut a = vec!["--model", r"C:\m\NemoChonk-Nano-95B-A7B-Ultra.strata"];
    a.extend(args);
    setup(json!({"args": a, "arch": "nemochonk", "family": "nemochonk"}))
}

fn setup(v: Value) -> Setup {
    setup_of(&crate::pyjson::from_serde(&v)).unwrap()
}

fn facts<'a>(log: &'a str, keep: Option<f64>) -> Facts<'a> {
    let vision = Some(902_822_144);
    Facts { log, model_bytes: Some(ULTRA_BYTES), vision_bytes: vision, keep, installed: Some(RULES_VERSION) }
}

fn pc(ram_free: f64, vram_free: f64) -> Pc {
    Pc { ram_free, ram_total: 63.7, vram_free: Some(vram_free), vram_total: Some(15.89) }
}

fn close(a: Option<f64>, b: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() < 0.02)
}

#[test]
fn nemochonk_is_measured_then_adjusted_then_estimated() {
    let s = nemo(&["--ctx", "262144"]);
    let on = Some(Day { year: 2026, month: 12, day: 21 });
    // experts 42.17 less the 6.11 on the card, and the 10 GiB that stay free: 46.06
    let a = check(&s, &facts(TUNED, Some(10.0)), &pc(49.1, 15.89));
    assert_eq!((a.verdict, a.source.clone()), (Verdict::Ram, Source::Measured { runs: 1, on }));
    assert!(close(a.ram.need, 46.06) && close(a.vram.need, 15.89), "{a:?}");
    // the pinned 39.12 GiB of that run is not taken for the need: with less free it reads from the SSD
    assert_eq!(check(&s, &facts(TUNED, Some(10.0)), &pc(45.0, 15.89)).verdict, Verdict::Ssd);
    // 1 GiB less free on the card: that much more in RAM
    let a = check(&s, &facts(TUNED, Some(10.0)), &pc(49.1, 14.89));
    assert!(close(a.ram.need, 47.06) && close(a.vram.need, 14.89), "{a:?}");

    // a smaller context: the card holds less of it, so more experts
    let a = check(&nemo(&["--ctx", "32768"]), &facts(TUNED, Some(10.0)), &pc(49.1, 15.89));
    assert_eq!(a.source, Source::Adjusted { runs: 1, on });
    let kv = nemochonk::kv_on_card(262_144, false) - nemochonk::kv_on_card(32_768, false);
    assert!(kv > 0.5 && close(a.ram.need, 46.06 - kv), "{a:?}");
    // pictures on a card under 24 GiB are read by the processor: in RAM
    let a = check(&nemo(&["--ctx", "262144", "--vision", r"C:\m\v.strata"]), &facts(TUNED, Some(10.0)), &pc(49.1, 15.89));
    assert_eq!(a.source, Source::Adjusted { runs: 1, on });
    assert!(close(a.ram.need, 46.06 + nemochonk::VISION_GIB), "{a:?}");

    // no run: the rule
    let a = check(&s, &facts("", None), &pc(49.1, 15.89));
    assert_eq!((a.verdict, a.source), (Verdict::Ram, Source::Strata { older: false }));
    // Strata keeps 2 GiB free by itself
    assert!(a.ram.need.unwrap() > 33.0 && a.ram.need.unwrap() < 36.0, "{:?}", a.ram);
}

#[test]
fn an_unfinished_run_or_another_model_is_no_proof() {
    let s = nemo(&["--ctx", "262144"]);
    let cut = &TUNED[..TUNED.find("[ncx] READY").unwrap()];
    let other = TUNED.replace("-Ultra.strata", "-Compact.strata");
    for log in [cut, other.as_str()] {
        assert_eq!(check(&s, &facts(log, None), &pc(49.1, 15.89)).source, Source::Strata { older: false });
    }
    // two runs: the latest date, the careful middle
    let a = check(&s, &facts(&format!("{ULTRA}{TUNED}{cut}"), Some(10.0)), &pc(49.1, 15.89));
    assert!(matches!(a.source, Source::Measured { runs: 2, .. }), "{a:?}");
}

#[test]
fn one_odd_nemochonk_run_does_not_decide() {
    let odd = TUNED.replace("+ experts 6.11 GiB (pool)", "+ experts 0.40 GiB (pool)");
    let a = check(&nemo(&["--ctx", "262144"]), &facts(&format!("{TUNED}{TUNED}{odd}"), Some(10.0)), &pc(49.1, 15.89));
    assert!(close(a.ram.need, 46.06), "{a:?}");
}

#[test]
fn a_card_too_small_to_start_does_not_fit() {
    let a = check(&nemo(&["--ctx", "262144"]), &facts("", None), &pc(60.0, 4.0));
    assert_eq!(a.verdict, Verdict::No);
    assert!(a.notes[0].starts_with("The card needs 1."), "{a:?}");
    // a run on this PC does not hide it
    assert_eq!(check(&nemo(&["--ctx", "262144"]), &facts(TUNED, None), &pc(60.0, 4.0)).verdict, Verdict::No);
    let blind = Pc { vram_free: None, ..pc(60.0, 0.0) };
    assert_eq!(check(&nemo(&[]), &facts("", None), &blind).verdict, Verdict::Unknown);
}

#[test]
fn settings_the_rules_do_not_know_are_not_judged() {
    for extra in [&["--max-context", "4096"][..], &["--ram-gib", "20"], &["--peer-device", "1"]] {
        assert_eq!(check(&nemo(extra), &facts(TUNED, None), &pc(49.1, 15.89)).verdict, Verdict::Unknown, "{extra:?}");
    }
    let other = setup(json!({"args": ["--native", r"C:\m\Ling-3.2.gguf"], "arch": "ling32"}));
    let a = check(&other, &facts("", None), &pc(49.1, 15.89));
    assert_eq!((a.verdict, a.notes), (Verdict::Unknown, vec![NOT_KNOWN.to_string()]));
    assert!(setup_of(&crate::pyjson::from_serde(&json!({"model": 1}))).is_none());
}

/// A start line as the owner's logs have it, with the fixture's runs of the Q4 model below it.
fn q4_log(flags: &str) -> String {
    let t = text("ple_q4.log");
    t.lines()
        .map(|l| match l.find(" engine started:") {
            Some(i) => format!("{} engine started: strata.exe --serve --native {Q4} {flags}\n", &l[..i]),
            None => format!("{l}\n"),
        })
        .collect()
}

const Q4: &str = r"E:\M\UD-Q4_K_XL\trunk40.gguf";
const Q4_FLAGS: &str = "--kv int8 --vision --max-context 262144 --kv-resident 4096 --spec 3";

fn q4(ctx: &str, vision: bool) -> Setup {
    let mut a = vec!["--native", r"C:\Other\UD-Q4_K_XL\trunk40.gguf", "--kv", "int8", "--max-context", ctx,
                     "--kv-resident", "4096", "--mtp", "x"];
    if vision {
        a.push("--vision");
    }
    setup(json!({"args": a, "arch": "qwen4exp_q4_lite", "vision": {"gpu": false, "mmproj": "m.gguf"}}))
}

#[test]
fn the_other_engines_are_measured_as_the_badge_learned_them() {
    let log = q4_log(Q4_FLAGS);
    let needs = fit_badge::learn_strata(&log, Some(0.0)).unwrap();
    let a = check(&q4("262144", true), &facts(&log, Some(0.0)), &pc(39.8, 15.0));
    assert!(matches!(a.source, Source::Measured { runs: 7, on: Some(_) }), "{a:?}");
    assert_eq!((a.verdict, a.vram.need), (Verdict::Ram, None), "the card's share is not in the log");
    assert!(close(a.ram.need, needs.need_gib(true)));
    let a = check(&q4("262144", true), &facts(&log, Some(0.0)), &pc(25.0, 15.0));
    let Verdict::Short(gib) = a.verdict else { panic!("{a:?}") };
    assert!(close(a.ram.need, 25.0 + gib), "the missing part and the figures agree");
}

#[test]
fn another_context_or_pictures_change_only_what_the_rule_can_work_out() {
    let log = q4_log(Q4_FLAGS);
    let need = |s: &Setup| {
        let a = check(s, &facts(&log, Some(0.0)), &pc(60.0, 15.0));
        (a.ram.need.unwrap(), a.source)
    };
    let (base, _) = need(&q4("262144", true));
    // int8: 10,560 bytes a token, in RAM beside a 4096-token window
    let (longer, source) = need(&q4("524288", true));
    assert!(matches!(source, Source::Adjusted { runs: 7, .. }), "{source:?}");
    assert!(close(Some(longer - base), 262_144.0 * 10_560.0 / GIB), "{longer} {base}");
    let (blind, source) = need(&q4("262144", false));
    assert!(matches!(source, Source::Adjusted { .. }));
    assert!(close(Some(base - blind), 902_822_144.0 / GIB));
    // reading the table another way is nothing the rule has a figure for: the estimate
    let mut direct = q4("262144", true);
    direct.ple_io = "direct".into();
    assert_eq!(need(&direct).1, Source::Strata { older: false });
}

#[test]
fn runs_of_another_file_or_that_never_came_up_do_not_teach() {
    let s = q4("262144", true);
    let est = Source::Strata { older: false };
    for log in [q4_log(Q4_FLAGS).replace("session is up", "session ended"),
                q4_log(Q4_FLAGS).replace("UD-Q4_K_XL", "UD-Q8_K_XL")] {
        assert_eq!(check(&s, &facts(&log, None), &pc(60.0, 15.0)).source, est);
    }
}

#[test]
fn the_estimates_of_the_other_families() {
    let a = check(&q4("1048576", true), &facts("", Some(0.0)), &pc(45.0, 15.0));
    // the table, what does not fit the card, and the 2.5 GiB floor
    assert_eq!((a.verdict, a.vram.need), (Verdict::Ram, Some(15.0)));
    assert!(a.ram.need.is_some_and(|n| (34.0..37.0).contains(&n)), "{a:?}");
    let a = check(&q4("1048576", true), &facts("", None), &pc(20.0, 15.0));
    assert!(matches!(a.verdict, Verdict::Short(gib) if close(a.ram.need, 20.0 + gib)), "{a:?}");
    assert_eq!(check(&q4("32768", true), &facts("", None), &pc(60.0, 90.0)).verdict, Verdict::Vram);

    let swift = |ctx: &str| {
        setup(json!({"args": ["--native", r"C:\m\Swift-Qwen3.8-Flash-Next-GSQ-RCO-IQ3_S-00001-of-00002.gguf",
                              "--mtp", "x", "--max-context", ctx, "--kv", "int8", "--vram-reserve-mib", "700"]}))
    };
    let a = check(&swift("262144"), &facts("", None), &pc(55.0, 15.0));
    assert_eq!(a.verdict, Verdict::Ram);
    assert!(close(a.ram.need, 46.84 + 2.5), "all its experts, as its log asks: {a:?}");
    assert_eq!(check(&swift("262144"), &facts("", None), &pc(55.0, 6.0)).verdict, Verdict::No);
}

#[test]
fn a_newer_strata_marks_the_estimate() {
    for (v, older) in [("0.1.85", false), ("0.1.86", true), ("0.2.0", true), ("0.1.9", false), ("1.0", true), ("x", false)] {
        assert_eq!(rules_are_older(Some(v)), older, "{v}");
    }
    assert!(!rules_are_older(None));
    let f = Facts { installed: Some("0.1.99"), ..facts("", None) };
    assert_eq!(check(&nemo(&[]), &f, &pc(49.1, 15.89)).source, Source::Strata { older: true });
}

#[test]
fn a_low_ram_runs_speed_is_said_when_about_as_much_is_missing() {
    let log = text("low_ram_iq3_s.log");
    // its first reply alone: nine tokens
    let end = log.find("(20.1 tok/s)").unwrap() + "(20.1 tok/s)".len();
    assert!(low_ram_speeds(&engine_log::runs(&log[..end])).is_empty(), "nine tokens are no measurement");
    // the middle of the four long ones (14.9, 15.1, 19.5, 20.3), as core takes it everywhere
    let [s] = low_ram_speeds(&engine_log::runs(&log))[..] else { panic!("one run") };
    assert!(s.tps == 19.5 && s.missing == 7.53, "{s:?}");
    let full = text("full_ram_iq3_s.log");
    assert!(low_ram_speeds(&engine_log::runs(&full)).is_empty(), "a full load's speed is not what a short one has");
}

#[test]
fn the_running_start_says_where_the_model_went() {
    let l = loaded(&text("low_ram_iq3_s.log"), None).unwrap();
    assert_eq!((l.short, l.ram, l.ssd, l.set), (Some(7.53), None, None, false), "how much is read is not in the log");
    let l = loaded(&text("full_ram_iq3_s.log"), None).unwrap();
    assert!(l.short.is_none() && l.ram.is_some_and(|r| r > 40.0) && l.tps.is_some_and(|t| t > 50.0), "{l:?}");
    let cut = text("full_ram_iq3_s.log").replace("session is up", "session ended");
    assert_eq!(loaded(&cut, None), None, "not up");
    // NemoChonk: all its experts pinned is a full load; fewer say nothing about the rest
    let l = loaded(ULTRA, facts("", None).model_bytes).unwrap();
    assert_eq!((l.vram, l.ram), (Some(15.89), Some(42.17)));
    assert_eq!(loaded(TUNED, facts("", None).model_bytes), None);
    assert_eq!(loaded(ULTRA, None), None, "the file's size is not known");
    assert_eq!(loaded("", None), None);
}
