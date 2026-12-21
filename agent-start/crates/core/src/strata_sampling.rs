//! How a Strata model picks its words: the run config's "sampling" block (temperature, penalties, …), the defaults
//! for a request that sends none of its own. As the context and vision (strata_tuning), the user's choice is kept in
//! Agent Start's config.json and goes into the COPY of the run config a start uses; Strata's file is never changed.
//!
//! Strata does not start with a value it refuses (serve/server_parts/http_api.py sampling_defaults_from_config), so
//! one is never stored and never written.

use serde_json::Value;

use crate::pyjson::PyValue;

pub const COUNT: usize = 9;

pub struct Key {
    pub id: &'static str,
    /// llama.cpp's name for it, which Strata reads too (both at once: it does not start)
    alias: Option<&'static str>,
    pub label: &'static str,
    /// the name in a sentence ("repetition penalty 1.07")
    word: &'static str,
    whole: bool,
    min: f64,
    /// `min` itself is refused
    above: bool,
    /// Strata's own upper limit, if it has one; what can be typed here ends at `max`
    hard_max: bool,
    max: f64,
    step: f64,
    /// where the first step starts from when nothing is set: the value that changes nothing, or the usual one
    from: f64,
    /// Ling-3.2-Air answers every request with an error when this is set
    not_ling: bool,
}

#[rustfmt::skip]
pub const KEYS: [Key; COUNT] = [
    Key { id: "temperature", alias: None, label: "Temperature", word: "temperature", whole: false,
          min: 0.0, above: false, hard_max: false, max: 5.0, step: 0.1, from: 1.0, not_ling: false },
    Key { id: "top_p", alias: None, label: "Top P", word: "top P", whole: false,
          min: 0.0, above: true, hard_max: true, max: 1.0, step: 0.05, from: 0.95, not_ling: false },
    Key { id: "top_k", alias: None, label: "Top K", word: "top K", whole: true,
          min: 1.0, above: false, hard_max: true, max: 64.0, step: 1.0, from: 20.0, not_ling: false },
    Key { id: "min_p", alias: None, label: "Min P", word: "min P", whole: false,
          min: 0.0, above: false, hard_max: true, max: 1.0, step: 0.01, from: 0.0, not_ling: true },
    Key { id: "repetition_penalty", alias: Some("repeat_penalty"), label: "Repetition penalty",
          word: "repetition penalty", whole: false,
          min: 0.0, above: true, hard_max: false, max: 5.0, step: 0.01, from: 1.0, not_ling: true },
    Key { id: "presence_penalty", alias: None, label: "Presence penalty", word: "presence penalty", whole: false,
          min: 0.0, above: false, hard_max: false, max: 5.0, step: 0.1, from: 0.0, not_ling: true },
    Key { id: "frequency_penalty", alias: None, label: "Frequency penalty", word: "frequency penalty", whole: false,
          min: 0.0, above: false, hard_max: false, max: 5.0, step: 0.1, from: 0.0, not_ling: true },
    Key { id: "penalty_last_n", alias: Some("repeat_last_n"), label: "Penalty window", word: "penalty window",
          whole: true, min: 0.0, above: false, hard_max: false, max: 1_000_000.0, step: 16.0, from: 64.0,
          not_ling: true },
    Key { id: "seed", alias: None, label: "Seed", word: "seed", whole: true,
          min: 1.0, above: false, hard_max: false, max: 2_147_483_647.0, step: 1.0, from: 0.0, not_ling: false },
];

/// One value per key; None: Strata's own default for the model.
pub type Values = [Option<f64>; COUNT];
/// What the user changed: None: as in the launcher's file; Some(None): Strata's own default, whatever the file says.
pub type Choice = [Option<Option<f64>>; COUNT];

/// Strata starts with this value.
pub(crate) fn valid(k: &Key, v: f64) -> bool {
    v.is_finite()
        && if k.above { v > k.min } else { v >= k.min }
        && (!k.hard_max || v <= k.max)
        && (!k.whole || (v.fract() == 0.0 && v <= 9_007_199_254_740_992.0))
}

/// A float without the noise of adding steps (0.1 + 0.2).
fn tidy(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// The run config's values. One that is not a number Strata takes is left out (it is never changed either).
pub fn of_file(run: &PyValue) -> Values {
    let run = run.to_serde();
    let block = run.get("sampling").and_then(Value::as_object);
    std::array::from_fn(|i| {
        let k = &KEYS[i];
        let one = |name: &str| block?.get(name)?.as_f64().filter(|v| valid(k, *v));
        one(k.id).or_else(|| one(k.alias?))
    })
}

/// The user's choice in one entry of config.json's strata_tuning; a value Strata would refuse counts as none.
pub fn stored(entry: &serde_json::Map<String, Value>) -> Choice {
    let block = entry.get("sampling").and_then(Value::as_object);
    std::array::from_fn(|i| match block?.get(KEYS[i].id)? {
        Value::Null => Some(None),
        v => v.as_f64().filter(|v| valid(&KEYS[i], *v)).map(Some),
    })
}

/// What a start uses: the choice over the file.
pub fn effective(file: &Values, choice: &Choice) -> Values {
    std::array::from_fn(|i| choice[i].unwrap_or(file[i]))
}

/// The choice that makes `want` of `file`: only what differs.
pub fn choice(file: &Values, want: &Values) -> Choice {
    std::array::from_fn(|i| (want[i] != file[i]).then_some(want[i]))
}

fn number(k: &Key, v: f64) -> PyValue {
    if k.whole { PyValue::Int(format!("{v:.0}")) } else { PyValue::Float(v) }
}

/// The choice as config.json keeps it; None when it changes nothing.
pub fn to_config(c: &Choice) -> Option<PyValue> {
    let set: Vec<(String, PyValue)> = KEYS
        .iter()
        .zip(c)
        .filter_map(|(k, v)| Some((k.id.to_string(), (*v)?.map_or(PyValue::Null, |v| number(k, v)))))
        .collect();
    (!set.is_empty()).then_some(PyValue::Dict(set))
}

/// The choice put into (a copy of) a run config; every other key of its "sampling" block stays.
pub fn apply(run: &mut PyValue, c: &Choice) {
    if c.iter().all(Option::is_none) {
        return;
    }
    let mut block = match run.get("sampling") {
        Some(b @ PyValue::Dict(_)) => b.clone(),
        _ => PyValue::Dict(Vec::new()),
    };
    for (k, v) in KEYS.iter().zip(c) {
        let Some(v) = v else { continue };
        block.remove(k.id);
        if let Some(a) = k.alias {
            block.remove(a);
        }
        if let Some(v) = v.filter(|v| valid(k, *v)) {
            block.set(k.id, number(k, v));
        }
    }
    if matches!(&block, PyValue::Dict(d) if d.is_empty()) {
        run.remove("sampling");
    } else {
        run.set("sampling", block);
    }
}

/// The run config without the values the user can set here, for comparing two of them. A value Strata refuses stays.
pub fn strip(run: &mut Value) {
    let Some(block) = run.get_mut("sampling").and_then(Value::as_object_mut) else { return };
    for k in &KEYS {
        // both names at once: Strata does not start with it
        if k.alias.is_some_and(|a| block.contains_key(a) && block.contains_key(k.id)) {
            continue;
        }
        for name in [Some(k.id), k.alias].into_iter().flatten() {
            if block.get(name).is_some_and(|v| v.is_null() || v.as_f64().is_some_and(|v| valid(k, v))) {
                block.remove(name);
            }
        }
    }
    if block.is_empty() {
        run.as_object_mut().map(|m| m.remove("sampling"));
    }
}

/// The keys a model of this family ("arch") takes.
pub fn keys_for(arch: &str) -> Vec<usize> {
    (0..COUNT).filter(|i| arch != "ling32" || !KEYS[*i].not_ling).collect()
}

/// A value as it is typed and shown: "1.07", "64".
pub fn text(v: Option<f64>) -> String {
    v.map(|v| tidy(v).to_string()).unwrap_or_default()
}

/// What was typed for key `i` (empty: the default), or what it may be.
pub fn parse(i: usize, typed: &str) -> Result<Option<f64>, String> {
    let k = &KEYS[i];
    let t = typed.trim().replace(',', ".");
    if t.is_empty() {
        return Ok(None);
    }
    let plain = t.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let v = t.parse::<f64>().ok().filter(|_| plain).map(tidy);
    v.filter(|v| valid(k, *v) && *v <= k.max).map(Some).ok_or_else(|| {
        let kind = if k.whole { "a whole number" } else { "a number" };
        if k.above {
            format!("{} takes {kind} above {} and up to {}", k.label, k.min, k.max)
        } else {
            format!("{} takes {kind} from {} to {}", k.label, k.min, k.max)
        }
    })
}

/// What can be typed for key `i` (`valid`), in a few words under its field: "Above 0, up to 1", "0 or more", "Whole
/// number, 1 to 64". The end of the steps is not one of what can be typed.
pub fn range(i: usize) -> String {
    let k = &KEYS[i];
    let what = match (k.above, k.hard_max) {
        (true, true) => format!("Above {}, up to {}", k.min, k.max),
        (true, false) => format!("Above {}", k.min),
        (false, true) => format!("{} to {}", k.min, k.max),
        (false, false) => format!("{} or more", k.min),
    };
    if k.whole { format!("Whole number, {what}") } else { what }
}

/// One step up or down from `now` (nothing set: the model's default, when it is known), inside what can be set.
pub fn step(i: usize, now: Option<f64>, up: bool) -> Option<f64> {
    let k = &KEYS[i];
    let least = if k.above { k.step } else { k.min };
    let to = |v: f64| tidy((v + if up { k.step } else { -k.step }).clamp(least, k.max));
    // a value already past the ends of the steps (typed, or the file's) does not turn back
    Some(match now {
        Some(n) if up => to(n).max(n),
        Some(n) => to(n).min(n),
        None => to(k.from),
    })
}

/// What is set, in a few words for the list: "repetition penalty 1.07", "temperature 0.7 · top P 0.95 · 3 more".
pub fn summary(v: &Values) -> String {
    let mut set: Vec<String> =
        KEYS.iter().zip(v).filter(|(_, v)| v.is_some()).map(|(k, v)| format!("{} {}", k.word, text(*v))).collect();
    if set.len() > 2 {
        let more = set.len() - 2;
        set.truncate(2);
        set.push(format!("{more} more"));
    }
    set.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson::loads;

    const REP: usize = 4;
    const WINDOW: usize = 7;

    fn run(block: &str) -> PyValue {
        loads(&format!(r#"{{"args": ["--pack", "P"]{block}}}"#)).unwrap()
    }

    #[test]
    fn a_value_strata_refuses_is_never_stored_or_written() {
        // http_api.sampling_defaults_from_config: each of these ends the server's start
        for (i, bad) in [(0, "-1"), (1, "0"), (1, "1.1"), (2, "0"), (2, "65"), (2, "1.5"), (3, "-0.1"), (3, "2"),
                         (REP, "0"), (REP, "-1"), (5, "-1"), (6, "-2"), (WINDOW, "-1"), (WINDOW, "1.5"), (8, "0"),
                         (8, "1.5"), (0, "x"), (0, "inf"), (0, "NaN"), (0, "1e3"), (0, "1.2.3"), (0, "-")] {
            assert!(parse(i, bad).is_err(), "{} {bad}", KEYS[i].id);
            if let Ok(v) = bad.parse::<f64>().map(|v| if v.is_finite() { v } else { -1.0 }) {
                let entry = serde_json::json!({ "sampling": { KEYS[i].id: v } });
                if bad != "1e3" {
                    assert_eq!(stored(entry.as_object().unwrap())[i], None, "{} {bad}", KEYS[i].id);
                    let mut r = run("");
                    let mut c = Choice::default();
                    c[i] = Some(Some(v));
                    apply(&mut r, &c);
                    assert!(r.get("sampling").is_none(), "{} {bad}", KEYS[i].id);
                }
            }
        }
        assert_eq!(parse(REP, " 1,07 "), Ok(Some(1.07)));
        assert_eq!((parse(REP, ""), parse(0, "0")), (Ok(None), Ok(Some(0.0))));
        assert_eq!(parse(1, "2").unwrap_err(), "Top P takes a number above 0 and up to 1");
        assert_eq!(parse(2, "99").unwrap_err(), "Top K takes a whole number from 1 to 64");
        assert_eq!((range(1).as_str(), range(2).as_str()), ("Above 0, up to 1", "Whole number, 1 to 64"));
        // past the end of the steps is allowed where Strata has no limit, and it is not said to be wrong
        assert!(valid(&KEYS[6], 9.0) && !valid(&KEYS[6], -1.0));
        assert_eq!((range(6).as_str(), range(8).as_str()), ("0 or more", "Whole number, 1 or more"));
    }

    #[test]
    fn every_step_stays_inside_what_strata_takes() {
        for (i, k) in KEYS.iter().enumerate() {
            for up in [true, false] {
                let mut v = None;
                for _ in 0..700 {
                    v = step(i, v, up);
                    assert!(valid(k, v.unwrap()) && parse(i, &text(v)) == Ok(v), "{} {v:?}", k.id);
                }
            }
        }
        assert_eq!((step(REP, None, true), step(REP, Some(1.07), false)), (Some(1.01), Some(1.06)));
        assert_eq!((step(1, Some(0.02), false), step(0, Some(7.0), true)), (Some(0.02), Some(7.0)), "never back");
        assert_eq!((step(0, Some(0.2), true), step(8, None, true)), (Some(0.3), Some(1.0)));
    }

    #[test]
    fn the_choice_goes_over_the_file_and_the_rest_stays() {
        let r = run(r#", "sampling": {"repeat_penalty": 1.07, "top_k": 20, "loop_passes": 2, "min_p": "x"}"#);
        let file = of_file(&r);
        assert_eq!((file[REP], file[2], file[3], file[0]), (Some(1.07), Some(20.0), None, None));
        let mut want = file;
        (want[REP], want[2], want[WINDOW]) = (Some(1.1), None, Some(128.0));
        let c = choice(&file, &want);
        assert_eq!(effective(&file, &c), want);
        // through config.json and back
        let entry = PyValue::Dict(vec![("sampling".into(), to_config(&c).unwrap())]).to_serde();
        assert_eq!(entry["sampling"],
                   serde_json::json!({"top_k": null, "repetition_penalty": 1.1, "penalty_last_n": 128}));
        assert_eq!(stored(entry.as_object().unwrap()), c);
        let mut out = r.clone();
        apply(&mut out, &c);
        assert_eq!(out.to_serde()["sampling"],
                   serde_json::json!({"loop_passes": 2, "min_p": "x", "repetition_penalty": 1.1,
                                      "penalty_last_n": 128}),
                   "one name for the penalty, whole numbers whole, the other keys as they were");
        assert_eq!(of_file(&out), want);
        // nothing changed: nothing kept, nothing touched; the last value gone: no empty block
        assert!(to_config(&choice(&file, &file)).is_none());
        let mut same = r.clone();
        apply(&mut same, &Choice::default());
        assert_eq!(same, r);
        let mut one = run(r#", "sampling": {"repetition_penalty": 1.07}"#);
        let c = choice(&of_file(&one), &Values::default());
        apply(&mut one, &c);
        assert!(one.get("sampling").is_none());
    }

    #[test]
    fn words_for_the_list() {
        let mut v = Values::default();
        assert_eq!(summary(&v), "");
        v[REP] = Some(1.07);
        assert_eq!(summary(&v), "repetition penalty 1.07");
        (v[0], v[1], v[2]) = (Some(0.7), Some(0.95), Some(20.0));
        assert_eq!(summary(&v), "temperature 0.7 · top P 0.95 · 2 more");
        assert_eq!((keys_for("qwen4exp").len(), keys_for("ling32")), (COUNT, vec![0, 1, 2, 8]));
    }
}
