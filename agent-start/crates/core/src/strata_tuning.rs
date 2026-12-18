//! Context length and picture reading (vision) for a Strata model, without touching Strata's own files (port of
//! strata_tuning.py).
//!
//! Strata keeps both inside the run config its launcher names (strata-<model>.json: `--max-context N` and
//! `--vision` in "args", plus a "vision" block). Agent Start never edits that file. The user's choice lives in Agent
//! Start's config.json (`strata_tuning`, keyed by the run config's path); at each start a COPY of the run config with
//! only those options changed is written to Agent Start's own data folder (<data>\strata\<stem>.agentstart.json) and
//! handed to Strata with --config.
//!
//! Pure: the copy's text is computed here; reading the original and writing the copy go through the engines' Host.

use serde_json::Value;

use crate::ntpath;
use crate::pyjson::{PyValue, dumps_indent2, loads};
use crate::pyutil::py_repr_value;

pub const TUNING_KEY: &str = "strata_tuning";
pub const CTX_FLAG: &str = "--max-context";
pub const VISION_FLAG: &str = "--vision";
pub const COPY_SUFFIX: &str = ".agentstart.json";
pub const CONTEXT_CHOICES: [(&str, i64); 4] =
    [("32K tokens", 32768), ("64K tokens", 65536), ("128K tokens", 131072), ("256K tokens", 262144)];

/// What a run config says. vision_possible = it has --vision and a "vision" block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    pub context: Option<i64>,
    pub vision: bool,
    pub vision_possible: bool,
}

/// The user's choice for one run config: {} / {"context"} / {"vision": bool}.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Choice {
    pub context: Option<i64>,
    pub vision: Option<bool>,
}

impl Choice {
    pub fn is_empty(&self) -> bool {
        self.context.is_none() && self.vision.is_none()
    }
}

/// normcase(normpath(path)): the key a run config is stored under.
pub fn key(path: &str) -> String {
    ntpath::normcase(&ntpath::normpath(path))
}

/// `str(x)` of one JSON value.
fn py_str(v: &PyValue) -> String {
    match v {
        PyValue::Str(s) => s.clone(),
        PyValue::Int(d) => d.clone(),
        PyValue::Float(f) => crate::pyutil::py_repr(*f),
        PyValue::Bool(b) => if *b { "True" } else { "False" }.into(),
        PyValue::Null => "None".into(),
        other => py_repr_value(&other.to_serde()),
    }
}

/// The run config file's bytes as a dict (UTF-8, an optional BOM); None when unreadable or not a JSON object.
pub fn parse_run_config(bytes: &[u8]) -> Option<PyValue> {
    let b = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(b).ok()?;
    match loads(text).ok()? {
        d @ PyValue::Dict(_) => Some(d),
        _ => None,
    }
}

/// What a run config is set to, or None when it has no engine arguments to read.
pub fn tuning_of(run_cfg: Option<&PyValue>) -> Option<Tuning> {
    let PyValue::List(args) = run_cfg?.get("args")? else { return None };
    let toks: Vec<String> = args.iter().map(py_str).collect();
    let mut ctx = None;
    for i in 0..toks.len().saturating_sub(1) {
        let v = &toks[i + 1];
        // str.isdigit() then int(): ASCII digits only here; Python also reads other decimal digits ("٣" = 3), which
        // Strata never writes - such a value reads as no context, the file's own value then stays in the copy
        if toks[i] == CTX_FLAG && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = v.parse::<i64>() {
                if n > 0 {
                    ctx = Some(n);
                }
            }
        }
    }
    let possible = toks.iter().any(|t| t == VISION_FLAG) && matches!(run_cfg?.get("vision"), Some(PyValue::Dict(_)));
    Some(Tuning { context: ctx, vision: possible, vision_possible: possible })
}

/// A copy of the run config with only these options changed: context (None = as in the file), vision (Some(false)
/// = pictures off: the flag and the "vision" block go; never switched ON). Strata's own "args_written" is dropped.
pub fn tuned(run_cfg: &PyValue, context: Option<i64>, vision: Option<bool>) -> PyValue {
    let mut out = run_cfg.clone();
    let mut args: Vec<String> = match out.get("args") {
        Some(PyValue::List(a)) => a.iter().map(py_str).collect(),
        _ => Vec::new(),
    };
    if let Some(c) = context.filter(|&c| c != 0) {
        let mut new = Vec::new();
        let mut placed = false;
        let mut i = 0;
        while i < args.len() {
            if args[i] == CTX_FLAG && i + 1 < args.len() {
                if !placed {
                    new.push(CTX_FLAG.to_string());
                    new.push(c.to_string());
                    placed = true;
                }
                i += 2;
                continue;
            }
            new.push(args[i].clone());
            i += 1;
        }
        if !placed {
            new.push(CTX_FLAG.to_string());
            new.push(c.to_string());
        }
        args = new;
    }
    if vision == Some(false) {
        args.retain(|a| a != VISION_FLAG);
        out.remove("vision");
    }
    out.set("args", PyValue::List(args.into_iter().map(PyValue::Str).collect()));
    out.remove("args_written");
    out
}

/// `json.dumps(v, indent=2)` (ensure_ascii=True): every char outside printable ASCII inside a string as \uXXXX.
pub fn dumps_ascii_indent2(v: &PyValue) -> String {
    let raw = dumps_indent2(v);
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        // dumps_indent2 already escapes control characters; what is left outside ' '..'~' (but the indent's
        // newlines) is text inside a string
        if (c as u32) < 0x7f {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// The user's choice for that run config from Agent Start's config.
pub fn stored(cfg: &Value, run_config_path: Option<&str>) -> Choice {
    let Some(path) = run_config_path.filter(|p| !p.is_empty()) else { return Choice::default() };
    let Some(entry) = cfg.get(TUNING_KEY).and_then(Value::as_object).and_then(|t| t.get(&key(path))) else {
        return Choice::default();
    };
    let Some(entry) = entry.as_object() else { return Choice::default() };
    let context = entry.get("context").and_then(Value::as_i64).filter(|c| (1024..=4_194_304).contains(c));
    let vision = entry.get("vision").and_then(Value::as_bool);
    Choice { context, vision }
}

/// (context, vision) the next start will use: the user's choice over the file's.
pub fn effective(cfg: &Value, run_config_path: Option<&str>, file: Option<&Tuning>) -> (Option<i64>, bool) {
    let choice = stored(cfg, run_config_path);
    let ctx = choice.context.or(file.and_then(|f| f.context));
    let vis = file.is_some_and(|f| f.vision_possible) && choice.vision != Some(false);
    (ctx, vis)
}

/// <out_dir>\<run config's stem>.agentstart.json
pub fn copy_path(run_config_path: &str, out_dir: &str) -> String {
    let base = ntpath::basename(run_config_path);
    let stem = ntpath::splitext(&base).0.to_string();
    ntpath::join(out_dir, &format!("{stem}{COPY_SUFFIX}"))
}

/// The tuned copy's text for the original's bytes, or why it cannot be made (Python's ValueError text). Python
/// writes it in text mode on Windows: CRLF line ends (a newline inside a string is escaped, so only the indent's).
pub fn copy_text(run_config_path: &str, original: Option<&[u8]>, choice: &Choice) -> Result<String, String> {
    let run_cfg = original.and_then(parse_run_config);
    let Some(run_cfg) = run_cfg.filter(|r| matches!(r.get("args"), Some(PyValue::List(_)))) else {
        return Err(format!("cannot read {}", ntpath::basename(run_config_path)));
    };
    Ok(dumps_ascii_indent2(&tuned(&run_cfg, choice.context, choice.vision)).replace('\n', "\r\n"))
}

pub fn context_label(tokens: Option<i64>) -> String {
    if let Some((label, _)) = CONTEXT_CHOICES.iter().find(|(_, n)| Some(*n) == tokens) {
        return label.to_string();
    }
    match tokens.filter(|&t| t != 0) {
        Some(t) => {
            let s = t.unsigned_abs().to_string();
            let mut out = String::new();
            for (i, ch) in s.chars().enumerate() {
                if i > 0 && (s.len() - i) % 3 == 0 {
                    out.push(',');
                }
                out.push(ch);
            }
            format!("{}{out} tokens", if t < 0 { "-" } else { "" })
        }
        None => "As in the launcher".into(),
    }
}

/// One setting that differs: its path, and its value on each side.
type Difference = (String, Option<Value>, Option<Value>);

/// What tells two run configs apart once the context is left out: the settings besides "args" that differ, each by
/// its path with both values ([`apart`]). None: the engine arguments differ too, or one cannot be read.
/// "log" (each launcher's own file) and Strata's "args_written" do not count.
fn differences(a: &PyValue, b: &PyValue) -> Option<Vec<Difference>> {
    tuning_of(Some(a))?.context?;
    tuning_of(Some(b))?.context?;
    let flat = |c: &PyValue| {
        fn walk(v: &Value, path: &str, out: &mut std::collections::BTreeMap<String, Value>) {
            match v {
                Value::Object(m) if !m.is_empty() || path.is_empty() => {
                    m.iter().for_each(|(k, v)| walk(v, &format!("{path}\u{0}{k}"), out));
                }
                _ => {
                    out.insert(path.to_string(), v.clone());
                }
            }
        }
        let mut v = tuned(c, Some(1), None).to_serde();
        let args = v.as_object_mut().and_then(|m| {
            m.remove("log");
            m.remove("args")
        });
        let mut out = std::collections::BTreeMap::new();
        walk(&v, "", &mut out);
        (args, out)
    };
    let ((args_a, a), (args_b, b)) = (flat(a), flat(b));
    if args_a != args_b {
        return None;
    }
    let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let differ = keys.into_iter().filter(|k| a.get(*k) != b.get(*k));
    Some(differ.map(|k| (k.clone(), a.get(k).cloned(), b.get(k).cloned())).collect())
}

/// Two run configs start the very same thing but for `--max-context` (both name one): the context choice of either
/// does what the other launcher does.
pub fn same_but_context(a: &PyValue, b: &PyValue) -> bool {
    differences(a, b).is_some_and(|d| d.is_empty())
}

/// What `mine` has that its twin `other` has not, for the list: "repetition penalty 1.07", or "no repetition
/// penalty". Only the "sampling" section's numbers and switches, two at most; "" when anything else differs: a run
/// config may hold a secret, so nothing outside that section is ever shown.
pub fn apart(mine: &PyValue, other: &PyValue) -> String {
    let Some(d) = differences(mine, other).filter(|d| (1..=2).contains(&d.len())) else { return String::new() };
    let words: Option<Vec<String>> = d
        .into_iter()
        .map(|(name, mine, other)| {
            let name = name.strip_prefix("\u{0}sampling\u{0}").filter(|n| !n.contains('\u{0}'))?;
            let name = name.to_lowercase().replace(['_', '-'], " ");
            match (mine, other) {
                (Some(v @ (Value::Number(_) | Value::Bool(_))), _) => Some(format!("{name} {v}")),
                (None, Some(_)) => Some(format!("no {name}")),
                _ => None,
            }
        })
        .collect();
    words.map(|w| w.join(" · ")).unwrap_or_default()
}

/// The model files a run config names: its `--pack` folder(s) and every .gguf in its args, each once, absolute paths
/// only. The first part of a split .gguf (`-00001-of-0000N`) stands for all N; a later part named by itself is just
/// that part (its launcher starts from another file). What several launchers share is named by each of them.
pub fn model_parts(run_cfg: &PyValue) -> (Vec<String>, Vec<String>) {
    let args: Vec<String> = match run_cfg.get("args") {
        Some(PyValue::List(a)) => a.iter().map(py_str).collect(),
        _ => Vec::new(),
    };
    let (mut packs, mut files): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut flag = String::new();
    for a in &args {
        let (f, v) = match a.split_once('=') {
            Some((f, v)) if a.starts_with("--") => (f.to_string(), v),
            _ if a.starts_with("--") => {
                flag.clone_from(a);
                continue;
            }
            _ => (std::mem::take(&mut flag), a.as_str()),
        };
        if !ntpath::isabs(v) {
            continue;
        }
        let list = if f == "--pack" {
            &mut packs
        } else if v.to_lowercase().ends_with(".gguf") {
            &mut files
        } else {
            continue;
        };
        for v in split_parts(v) {
            if !list.iter().any(|p| ntpath::normcase(p) == ntpath::normcase(&v)) {
                list.push(v);
            }
        }
    }
    (packs, files)
}

/// The same model files, with every part of a split one its first part stands for (a server is started with that one).
pub fn with_split_parts(paths: &std::collections::BTreeSet<String>) -> std::collections::BTreeSet<String> {
    paths.iter().flat_map(|p| split_parts(p)).collect()
}

/// Every part of a split .gguf named by its first one; any other path is itself.
pub(crate) fn split_parts(path: &str) -> Vec<String> {
    let whole = || vec![path.to_string()];
    let Some(cut) = path.len().checked_sub("-00001-of-00002.gguf".len()) else { return whole() };
    let Some((stem, tail)) = path.split_at_checked(cut) else { return whole() };
    let tail = tail.to_lowercase();
    let count = tail.strip_prefix("-00001-of-").and_then(|t| t.strip_suffix(".gguf"));
    let Some(n) = count.filter(|c| c.bytes().all(|b| b.is_ascii_digit())).and_then(|c| c.parse::<u32>().ok()) else {
        return whole();
    };
    if !(2..=999).contains(&n) {
        return whole();
    }
    let ext = &path[path.len() - ".gguf".len()..];
    whole().into_iter().chain((2..=n).map(|i| format!("{stem}-{i:05}-of-{n:05}{ext}"))).collect()
}

#[cfg(test)]
mod tests {
    //! tests/test_strata_tuning.py t_module, and golden parity with strata_tuning.py.
    use super::*;
    use crate::golden;
    use serde_json::json;

    fn run() -> PyValue {
        loads(r#"{"args": ["--pack", "C:\\packs\\m", "--max-context", "262144", "--kv", "int8", "--vision",
                 "--vram-reserve-mib", "700"], "vision": {"a": 1}, "args_written": ["x"], "model_name": "m"}"#)
            .unwrap()
    }

    fn args(v: &PyValue) -> Vec<String> {
        match v.get("args") {
            Some(PyValue::List(a)) => a.iter().map(py_str).collect(),
            _ => vec![],
        }
    }

    #[test]
    fn launchers_that_differ_only_in_context() {
        let run = |ctx: &str, more: &str| crate::pyjson::loads(&format!(
            r#"{{"args": ["--pack", "P", "--max-context", "{ctx}", "--spec", "2"],
                "log": "{ctx}.log"{more}}}"#
        )).unwrap();
        let a = run("1048576", "");
        assert!(same_but_context(&a, &run("524288", "")), "the context and the log file's name");
        assert_eq!(apart(&a, &run("524288", "")), "");
        // any other setting keeps them apart, and says which
        let b = run("1048576", r#", "sampling": {"repetition_penalty": 1.07, "top_k": 20}"#);
        let c = run("524288", r#", "sampling": {"top_k": 20}"#);
        assert!(!same_but_context(&b, &c));
        assert_eq!((apart(&b, &c), apart(&c, &b)),
                   ("repetition penalty 1.07".to_string(), "no repetition penalty".to_string()));
        // another engine argument, no context of its own, or not a run config
        let d = crate::pyjson::loads(r#"{"args": ["--pack", "P", "--max-context", "524288", "--spec", "3"]}"#).unwrap();
        assert!(!same_but_context(&a, &d) && apart(&a, &d).is_empty());
        let e = crate::pyjson::loads(r#"{"args": ["--pack", "P", "--spec", "2"], "log": "e.log"}"#).unwrap();
        assert!(!same_but_context(&a, &e) && !same_but_context(&e, &e));
        // a secret is neither shown nor named, and still keeps them apart
        let f = run("524288", r#", "api_key": "hunter2""#);
        assert!(!same_but_context(&a, &f) && apart(&f, &a).is_empty() && apart(&a, &f).is_empty());
        let g = run("524288", r#", "credentials": {"pin": 1234}"#);
        assert!(!same_but_context(&a, &g) && apart(&g, &a).is_empty() && apart(&a, &g).is_empty());
    }

    #[test]
    fn module_checks() {
        let r = run();
        assert_eq!(tuning_of(Some(&r)), Some(Tuning { context: Some(262144), vision: true, vision_possible: true }));
        let t = |s: &str| tuning_of(Some(&loads(s).unwrap()));
        let no_vision = |context| Some(Tuning { context, vision: false, vision_possible: false });
        assert_eq!(t(r#"{"args": ["--max-context", "8192"]}"#), no_vision(Some(8192)));
        assert_eq!(t(r#"{"args": ["--vision"]}"#), no_vision(None), "vision needs the flag AND the block");
        assert_eq!(t(r#"{"args": ["--max-context", "x"], "vision": {}}"#), no_vision(None), "a bad context is None");
        assert!(tuning_of(None).is_none() && t("{}").is_none() && t(r#"{"args": "x"}"#).is_none() && t("[]").is_none());
        let before = r.clone();
        let new = tuned(&r, Some(131072), None);
        assert_eq!(args(&new), ["--pack", "C:\\packs\\m", "--max-context", "131072", "--kv", "int8", "--vision",
                                "--vram-reserve-mib", "700"]);
        assert!(new.get("vision").is_some() && new.get("args_written").is_none() && r == before);
        let off = tuned(&r, None, Some(false));
        assert!(!args(&off).contains(&"--vision".into()) && off.get("vision").is_none());
        assert_eq!(tuned(&r, None, Some(true)), tuned(&r, None, None));
        let plain = loads(r#"{"args": ["--pack", "p"]}"#).unwrap();
        assert_eq!(args(&tuned(&plain, Some(65536), Some(true))), ["--pack", "p", "--max-context", "65536"]);
        let dup = loads(r#"{"args": ["--max-context", "1", "-x", "--max-context", "2"]}"#).unwrap();
        assert_eq!(args(&tuned(&dup, Some(9), None)), ["--max-context", "9", "-x"]);

        let cfg = json!({"strata_tuning": {key(r"C:\S\strata-a.json"): {"context": 131072}}});
        assert_eq!(stored(&cfg, Some("c:\\s\\strata-a.json")), Choice { context: Some(131072), vision: None });
        assert!(stored(&cfg, Some(r"C:\S\other.json")).is_empty());
        let file = tuning_of(Some(&r)).unwrap();
        assert_eq!(effective(&cfg, Some(r"C:\S\strata-a.json"), Some(&file)), (Some(131072), true));
        for bad in [json!({"strata_tuning": "x"}), json!({"strata_tuning": {"k": 5}}),
                    json!({"strata_tuning": {key(r"C:\S\a.json"): {"context": "big", "vision": "no"}}}),
                    json!({"strata_tuning": {key(r"C:\S\a.json"): {"context": true}}}), json!({})] {
            assert!(stored(&bad, Some(r"C:\S\a.json")).is_empty(), "{bad}");
        }
        assert!(stored(&json!({}), None).is_empty() && effective(&json!({}), None, None) == (None, false));
        assert_eq!(context_label(Some(131072)), "128K tokens");
        assert_eq!(context_label(Some(48000)), "48,000 tokens");
        assert_eq!(context_label(None), "As in the launcher");
        assert!(copy_text("C:\\x\\a.json", Some(b"not json"), &Choice::default()).unwrap_err().contains("a.json"));
    }

    #[test]
    fn a_served_split_model_is_all_its_parts() {
        let served = [r"d:\m\s-00001-of-00002.gguf", r"d:\m\folder\", "*"].map(String::from);
        let all = with_split_parts(&served.into_iter().collect());
        assert!(all.contains(r"d:\m\s-00002-of-00002.gguf") && all.contains("*") && all.contains(r"d:\m\folder\"));
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn the_first_part_of_a_split_gguf_stands_for_all_of_them() {
        let files = |v: &[&str]| {
            let cfg = crate::pyjson::from_serde(&serde_json::json!({ "args": v }));
            model_parts(&cfg).1
        };
        let (one, two) = (r"D:\m\S-00001-of-00002.gguf", r"D:\m\S-00002-of-00002.gguf");
        assert_eq!(files(&["--native", one]), [one, two]);
        assert_eq!(files(&["--native", one, "--ple-gguf", two]), [one, two], "each once");
        assert_eq!(files(&["--native", r"D:\m\trunk.gguf", "--ple-gguf", two]), [r"D:\m\trunk.gguf", two]);
        assert_eq!(files(&["--native", r"D:\m\S-00001-of-00001.gguf"]), [r"D:\m\S-00001-of-00001.gguf"]);
        assert_eq!(files(&["--native", r"D:\é.gguf"]), [r"D:\é.gguf"]);
    }

    #[test]
    fn model_parts_are_the_pack_and_each_gguf_once() {
        let r = loads(r#"{"args": ["--pack", "C:\\packs\\m", "--native", "E:\\M\\a.gguf", "--native-dense-gguf",
            "e:\\m\\A.GGUF", "--ple-gguf=E:\\M\\b.gguf", "--expert-profile", "E:\\M\\p.bin", "--vision",
            "--max-context", "262144", "--mtp", "C:\\mtp\\rt", "rel.gguf"]}"#).unwrap();
        let (packs, files) = model_parts(&r);
        assert_eq!(packs, [r"C:\packs\m"]);
        assert_eq!(files, [r"E:\M\a.gguf", r"E:\M\b.gguf"]);
        assert_eq!(model_parts(&loads("{}").unwrap()), (vec![], vec![]));
    }

    #[test]
    fn golden_strata_tuning() {
        let g = golden::load("strata_tuning");
        let mut n = 0;
        for c in g["copies"].as_array().unwrap() {
            let raw = c["raw"].as_str().unwrap().as_bytes();
            let choice = Choice { context: c["context"].as_i64(), vision: c["vision"].as_bool() };
            let got = copy_text("C:\\S\\strata-a.json", Some(raw), &choice);
            match c["text"].as_str() {
                Some(want) => assert_eq!(got.as_deref(), Ok(want), "{}", c["raw"]),
                None => assert!(got.is_err(), "{} should not be readable", c["raw"]),
            }
            let t = tuning_of(parse_run_config(raw).as_ref());
            let want = &c["tuning"];
            let got_t = t.map(|t| json!([t.context, t.vision, t.vision_possible])).unwrap_or(Value::Null);
            assert_eq!(&got_t, want, "tuning_of {}", c["raw"]);
            n += 1;
        }
        for c in g["stored"].as_array().unwrap() {
            let path = c["path"].as_str();
            let s = stored(&c["cfg"], path);
            assert_eq!(json!([s.context, s.vision]), c["stored"], "{c}");
            n += 1;
        }
        for c in g["labels"].as_array().unwrap() {
            assert_eq!(context_label(c[0].as_i64()), c[1].as_str().unwrap());
        }
        for c in g["copy_paths"].as_array().unwrap() {
            assert_eq!(copy_path(c[0].as_str().unwrap(), c[1].as_str().unwrap()), c[2].as_str().unwrap());
        }
        assert!(n > 100, "{n}");
    }
}
