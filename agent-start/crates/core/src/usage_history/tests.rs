//! usage_history against the golden data of xtask/golden_usage_history.py (the Python module's own answers).

use super::*;
use crate::golden;
use crate::metrics_store::RequestSample;
use crate::pyjson::loads;
use serde_json::Value;

fn py_repr_key(t: f64) -> String {
    crate::pyutil::py_repr(t)
}

#[test]
fn golden_parse_and_text() {
    let g = golden::load("usage_history");
    for c in g["parse"].as_array().unwrap() {
        let doc = loads(c[0].as_str().unwrap()).unwrap();
        let got = parse_doc(&doc).ok().map(|(d, r)| doc_text(&d, &r));
        assert_eq!(got.as_deref(), c[1].as_str(), "{}", c[0]);
    }
}

#[test]
fn golden_sequence() {
    let g = golden::load("usage_history");
    let today = g["today"].as_str().unwrap().to_string();
    let days_of = g["days_of"].as_object().unwrap().clone();
    let day_of = |t: f64| -> String {
        days_of.get(&py_repr_key(t)).and_then(Value::as_str).unwrap_or_else(|| panic!("no day for {t}")).to_string()
    };
    let mut h = History::new(DEFAULT_RETENTION_DAYS, 40, 25);
    let model = |v: &Value| v.as_str().map(str::to_string);
    let mut flushes = 0;
    for s in g["steps"].as_array().unwrap() {
        match s[0].as_str().unwrap() {
            "record" => {
                let reqs = s[2]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| RequestSample {
                        key: r["key"].as_str().unwrap().into(),
                        time: if r["nan"].as_bool().unwrap() { Some(f64::NAN) } else { r["time"].as_f64() },
                        decode_tps: r["decode_tps"].as_f64(),
                        prompt_tps: None,
                        prompt_tokens: r["prompt_tokens"].as_i64(),
                        generated_tokens: r["generated_tokens"].as_i64(),
                        first_token_s: None,
                    })
                    .collect();
                let sample = MetricsSample { model: model(&s[1]), requests: reqs, ..Default::default() };
                let n = h.record(Some(&sample), s[3].as_f64().unwrap(), s[4].as_bool().unwrap(), &today, &day_of);
                assert_eq!(n as i64, s[5].as_i64().unwrap(), "{s}");
            }
            "served" => {
                let now = s[3].as_f64().unwrap();
                h.add_served(model(&s[1]).as_deref(), s[2].as_f64().unwrap(), &day_of(now));
            }
            "energy" => {
                let now = s[4].as_f64().unwrap();
                h.add_energy(model(&s[1]).as_deref(), s[2].as_f64().unwrap(), s[3].as_f64().unwrap(), &day_of(now));
            }
            "session" => h.begin_session(),
            "flush" => {
                flushes += 1;
                if h.dirty {
                    let text = h.take_text(&today) + "\r\n";
                    assert_eq!(text, s[1].as_str().unwrap(), "flush {flushes}");
                }
            }
            other => panic!("{other}"),
        }
    }
    assert!(flushes > 3);
    assert_eq!(h.take_text(&today) + "\r\n", g["final"].as_str().unwrap());
    // reading the file back gives the same history
    let doc = loads(g["final"].as_str().unwrap().trim_end()).unwrap();
    let (days, recent) = parse_doc(&doc).unwrap();
    assert_eq!(doc_text(&days, &recent) + "\r\n", g["final"].as_str().unwrap());
    // the views
    let v = &g["view"];
    let dv = h.days_view(Some(5));
    for (d, w) in dv.iter().zip(v["days"].as_array().unwrap()) {
        assert_eq!(d.date, w[0].as_str().unwrap());
        assert_eq!(d.total.requests as i64, w[1].as_i64().unwrap());
        assert_eq!(d.total.decode_tps(), w[2].as_f64());
        let models: Vec<(String, i64)> = d.models.iter().map(|(m, r)| (m.clone(), r.requests as i64)).collect();
        let want: Vec<(String, i64)> = serde_json::from_value(w[3].clone()).unwrap();
        assert_eq!(models, want);
    }
    for w in v["totals"].as_array().unwrap() {
        let s = h.totals(w[0].as_i64(), &today);
        assert_eq!(s.total.requests as i64, w[1].as_i64().unwrap());
        assert_eq!(s.total.generated_tokens as i64, w[2].as_i64().unwrap());
        let close = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * y.abs().max(1.0),
            (None, None) => true,
            _ => false,
        };
        assert!(close(s.total.decode_tps(), w[3].as_f64()), "{w}");
        assert!(close(s.total.tokens_per_wh(), w[4].as_f64()), "{w}");
        assert_eq!(s.active_days as i64, w[5].as_i64().unwrap());
        assert_eq!(s.first.as_deref(), w[6].as_str());
        let order: Vec<String> = s.models.iter().map(|(m, _)| m.clone()).collect();
        let want: Vec<String> = w[7].as_array().unwrap().iter().map(|x| x[0].as_str().unwrap().into()).collect();
        assert_eq!(order, want);
    }
}

#[test]
fn golden_energy_meter() {
    let g = golden::load("usage_history");
    let mut em = EnergyMeter::default();
    for s in g["meter"].as_array().unwrap() {
        let j = if s[1].as_bool().unwrap() { Some(f64::INFINITY) } else { s[0].as_f64() };
        let added = em.step(j, s[2].as_f64().unwrap(), s[3].as_bool().unwrap(), s[4].as_bool().unwrap());
        assert_eq!(added, s[5].as_f64().unwrap(), "{s}");
        assert_eq!(em.metering(), s[6].as_bool().unwrap());
        if let Some(t) = s[7].as_array() {
            let (a, b) = em.take();
            assert_eq!((a, b), (t[0].as_f64().unwrap(), t[1].as_f64().unwrap()));
        }
    }
}

#[test]
fn calendar() {
    assert_eq!(parse_day("1970-01-01"), Some(0));
    assert_eq!(day_string(parse_day("2024-02-29").unwrap() + 1), "2024-03-01");
    assert_eq!(parse_day("2023-02-29"), None);
    assert_eq!(parse_day("0000-01-01"), None);
    assert_eq!(retention_cutoff("2025-01-01", 1), "2025-01-01");
    assert_eq!(retention_cutoff("2025-01-01", 2), "2024-12-31");
}

fn timed(key: &str, read: i64, prompt_tps: Option<f64>, first_token_s: Option<f64>) -> RequestSample {
    RequestSample { key: key.into(), time: None, decode_tps: None, prompt_tps, prompt_tokens: Some(read),
                    generated_tokens: Some(10), first_token_s }
}

#[test]
fn prompt_speed_and_first_token_are_counted_kept_and_optional() {
    let day = "2026-12-19";
    let mut h = History::default();
    let mut rec = |model: &str, requests| {
        let s = MetricsSample { model: Some(model.into()), requests, ..Default::default() };
        h.record(Some(&s), 0.0, false, day, &|_| day.to_string())
    };
    // 1000 tokens at 1000 tok/s and 9000 at 3000: 10,000 in 4 s, so 2500 (the two speeds' own average is 2000)
    rec("a", vec![timed("1", 1000, Some(1000.0), Some(0.5)), timed("2", 9000, Some(3000.0), Some(1.5)),
                  timed("3", 9, None, None), timed("4", 9, Some(f64::NAN), Some(-1.0))]);
    rec("a", vec![timed("1", 1000, Some(1000.0), Some(0.5))]); // reported again: counted once
    rec("b", vec![timed("5", 50, None, None)]);
    let a = h.days[day]["a"];
    assert_eq!((a.read_tps(), a.first_token_avg()), (Some(2500.0), Some(1.0)));
    let b = h.days[day]["b"];
    assert_eq!((b.read_tps(), b.first_token_avg()), (None, None), "not measured is not 0");
    let text = h.take_text(day);
    assert_eq!(text.matches("read_tokens").count(), 1, "only where something was counted: {text}");
    let (days, _) = parse_doc(&loads(&text).unwrap()).unwrap();
    assert_eq!(days, h.days);
    let bad = text.replace("10000", "-1");
    assert!(bad != text && parse_doc(&loads(&bad).unwrap()).is_err());
    // one model's own history
    assert_eq!(h.totals(None, day).total.requests, 5.0);
    let only = h.only("b");
    assert_eq!((only.totals(None, day).total.requests, only.days[day].len()), (1.0, 1));
    assert!(h.only("gone").days.is_empty());
}
