//! The model menu's pure half for Strata (app_workers._launcher_list, StrataEngine.list_launchers /
//! apply_launcher / launcher_controls) and strata_tuning.store. The launcher files themselves are read by the
//! caller through launcher_bat (parsed, never run).

use crate::launcher_bat::{self, LauncherInfo};
use crate::llama_models::{py_str, truthy};
use crate::ntpath;
use crate::pyjson::PyValue;
use crate::strata_sampling::{self, Values};
use crate::strata_tuning::{self, TUNING_KEY, Tuning};

/// The folders whose run-*.bat files the menu lists: strata_dir, and the folder of the launcher in use (a launcher
/// kept outside the install must not hide its siblings).
pub fn strata_folders(cfg: &PyValue) -> Vec<String> {
    let s = |k: &str| cfg.get(k).filter(|v| truthy(v)).map(py_str).unwrap_or_default();
    let mut out = vec![s("strata_dir")];
    let bat = s("launcher_bat");
    if !bat.is_empty() && ntpath::isabs(&bat) {
        out.push(ntpath::dirname(&bat));
    }
    out.retain(|f| !f.is_empty());
    out
}

/// `glob("run-*.bat")` on one folder's file names (Windows: case-insensitive), sorted by name, casefolded.
pub fn launcher_names(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = names
        .iter()
        .filter(|n| {
            let low = n.to_lowercase();
            low.starts_with("run-") && low.ends_with(".bat") && low.len() >= 8
        })
        .cloned()
        .collect();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Paths from several folders' listings, each once (normcase(abspath)), in order.
pub fn dedupe(paths: Vec<String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    paths
        .into_iter()
        .filter(|p| {
            let k = ntpath::normcase(&ntpath::normpath(p));
            if seen.contains(&k) {
                false
            } else {
                seen.push(k);
                true
            }
        })
        .collect()
}

/// The menu rows: (label, path). rows = (path, Some((model name, file name)) for a usable launcher, None else).
/// Same model + file name in two folders get "  (<folder>)"; the current launcher ends with "  ✓".
pub fn launcher_labels(rows: &[(String, Option<(String, String)>)], current: Option<&str>) -> Vec<(String, String)> {
    let cur = current.map(|c| ntpath::normcase(&ntpath::normpath(c))).unwrap_or_default();
    let usable: Vec<(String, &String)> = rows
        .iter()
        .filter_map(|(p, i)| i.as_ref().map(|(m, f)| (format!("{m}  ·  {f}"), p)))
        .collect();
    usable
        .iter()
        .map(|(label, path)| {
            let mut label = label.clone();
            if usable.iter().filter(|(l, _)| *l == label).count() > 1 {
                let folder = ntpath::dirname(&ntpath::normpath(path));
                let base = ntpath::basename(&folder);
                label += &format!("  ({})", if base.is_empty() { &folder } else { &base });
            }
            if !cur.is_empty() && ntpath::normcase(&ntpath::normpath(path)) == cur {
                label += "  ✓";
            }
            (label, path.to_string())
        })
        .collect()
}

/// strata_tuning.store on the config as loaded (key order kept): a value equal to the file's is not stored, an
/// empty choice removes the entry.
pub fn store(cfg: &mut PyValue, run_config_path: &str, file: Option<&Tuning>, context: Option<i64>,
             vision: Option<bool>) {
    let key = strata_tuning::key(run_config_path);
    let mut entry: Vec<(String, PyValue)> = Vec::new();
    if let Some(c) = context.filter(|&c| c != 0 && file.is_none_or(|f| f.context != Some(c))) {
        entry.push(("context".into(), PyValue::Int(c.to_string())));
    }
    if vision == Some(false) && file.is_none_or(|f| f.vision_possible) {
        entry.push(("vision".into(), PyValue::Bool(false)));
    }
    // the sampling values are set by themselves (store_sampling)
    if let Some(s) = cfg.get(TUNING_KEY).and_then(|t| t.get(&key)).and_then(|e| e.get("sampling")) {
        entry.push(("sampling".into(), s.clone()));
    }
    put_entry(cfg, &key, entry);
}

/// The sampling values a run config starts with from now on: what differs from its file is kept, beside the context
/// and vision stored for it.
pub fn store_sampling(cfg: &mut PyValue, run_config_path: &str, file: &Values, want: &Values) {
    let key = strata_tuning::key(run_config_path);
    let mut entry = match cfg.get(TUNING_KEY).and_then(|t| t.get(&key)) {
        Some(PyValue::Dict(e)) => e.clone(),
        _ => Vec::new(),
    };
    entry.retain(|(k, _)| k != "sampling");
    if let Some(s) = strata_sampling::to_config(&strata_sampling::choice(file, want)) {
        entry.push(("sampling".into(), s));
    }
    put_entry(cfg, &key, entry);
}

fn put_entry(cfg: &mut PyValue, key: &str, entry: Vec<(String, PyValue)>) {
    let mut table = match cfg.get(TUNING_KEY) {
        Some(t @ PyValue::Dict(_)) => t.clone(),
        _ => PyValue::Dict(Vec::new()),
    };
    if entry.is_empty() {
        table.remove(key);
    } else {
        table.set(key, PyValue::Dict(entry));
    }
    if matches!(&table, PyValue::Dict(d) if d.is_empty()) {
        cfg.remove(TUNING_KEY);
    } else {
        cfg.set(TUNING_KEY, table);
    }
}

/// StrataEngine.apply_launcher: the launcher's keys (launcher_bat.config_values' order), then the context /
/// vision choice when one was made in the menu (`tuned`: the run config file's own tuning, context, vision).
pub fn apply_strata(
    cfg: &mut PyValue,
    info: &LauncherInfo,
    tuned: Option<(Option<&Tuning>, Option<i64>, Option<bool>)>,
) {
    let vals = launcher_bat::config_values(info);
    for k in ["launcher_bat", "launch_cmd", "launch_cwd", "strata_dir", "port", "endpoint_url", "model_name"] {
        if let Some(v) = vals.get(k) {
            cfg.set(k, crate::pyjson::from_serde(v));
        }
    }
    if let (Some((file, ctx, vis)), Some(path)) = (tuned, info.config_path.as_deref()) {
        store(cfg, path, file, ctx, vis);
    }
}

/// The context / vision controls of one Strata launcher (StrataEngine.launcher_controls), or None.
#[derive(Debug, Clone, PartialEq)]
pub struct Controls {
    /// (label, tokens), by size
    pub context_choices: Vec<(String, i64)>,
    pub context: Option<i64>,
    pub vision: bool,
    pub vision_possible: bool,
}

pub fn strata_controls(cfg: &serde_json::Value, run_config_path: Option<&str>, file: Option<&Tuning>)
    -> Option<Controls> {
    let path = run_config_path.filter(|p| !p.is_empty())?;
    let ft = file?;
    if ft.context.is_none() && !ft.vision_possible {
        return None;
    }
    let (ctx, vis) = strata_tuning::effective(cfg, Some(path), Some(ft));
    let mut choices: Vec<(String, i64)> =
        strata_tuning::CONTEXT_CHOICES.iter().map(|(l, n)| (l.to_string(), *n)).collect();
    for n in [ft.context, ctx].into_iter().flatten() {
        if n != 0 && !choices.iter().any(|(_, c)| *c == n) {
            choices.push((strata_tuning::context_label(Some(n)), n));
        }
    }
    choices.sort_by_key(|c| c.1);
    Some(Controls { context_choices: choices, context: ctx, vision: vis, vision_possible: ft.vision_possible })
}

/// A context size the short way: "512K context", "1M context" (whole K / M), else "40,000 context" style digits.
pub fn context_short(tokens: i64) -> String {
    const K: i64 = 1024;
    if tokens > 0 && tokens % (K * K) == 0 {
        return format!("{}M context", tokens / (K * K));
    }
    if tokens > 0 && tokens % K == 0 {
        return format!("{}K context", tokens / K);
    }
    format!("{}K context", (tokens as f64 / 1000.0).round() as i64)
}

/// Launchers of one model (the same model name twice or more): what tells each apart, shown muted beside the name.
/// rows: (model name, launcher file name, the run config's context). Among twins whose contexts are all known and
/// all differ: the context ("512K context"); else the words of the file name the other twins lack ("512k"). Empty
/// for a row without a twin (and for a twin whose file name adds nothing).
pub fn twin_hints(rows: &[(String, String, Option<i64>)]) -> Vec<String> {
    let words = |f: &str| -> Vec<String> {
        let stem = f.rsplit_once('.').map_or(f, |(s, _)| s);
        stem.split(['-', '_', '.', ' ']).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
    };
    rows.iter()
        .map(|(name, file, ctx)| {
            let twins: Vec<&(String, String, Option<i64>)> = rows.iter().filter(|r| &r.0 == name).collect();
            if twins.len() < 2 {
                return String::new();
            }
            let ctxs: Vec<i64> = twins.iter().filter_map(|r| r.2).collect();
            let distinct =
                ctxs.len() == twins.len() && ctxs.iter().all(|c| ctxs.iter().filter(|d| *d == c).count() == 1);
            if let (true, Some(c)) = (distinct, ctx) {
                return context_short(*c);
            }
            let others: Vec<Vec<String>> =
                twins.iter().filter(|r| &r.1 != file).map(|r| words(&r.1)).collect();
            words(file).into_iter().filter(|w| others.iter().any(|o| !o.contains(w))).collect::<Vec<_>>().join(" ")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twin_launchers_are_told_apart() {
        let r = |n: &str, f: &str, c: Option<i64>| (n.to_string(), f.to_string(), c);
        let q = "qwen4-35b-a3b-ud-q4_k_xl";
        // the owner's two launchers of one model: the run configs' contexts
        let rows = [r(q, "run-qwen4-512k.bat", Some(524_288)), r(q, "run-qwen4.bat", Some(262_144)),
                    r("glm", "run-glm.bat", None)];
        assert_eq!(twin_hints(&rows), ["512K context", "256K context", ""]);
        // contexts unknown (or the same): the file name's extra words; the plain one says nothing
        let rows = [r(q, "run-qwen4-512k.bat", None), r(q, "run-qwen4.bat", None)];
        assert_eq!(twin_hints(&rows), ["512k", ""]);
        let rows = [r(q, "run-a-fast.bat", Some(1)), r(q, "run-a-slow.bat", Some(1))];
        assert_eq!(twin_hints(&rows), ["fast", "slow"]);
        assert_eq!(context_short(1_048_576), "1M context");
        assert_eq!(context_short(40_000), "40K context");
    }
    use crate::golden;
    use crate::pyjson::{dumps_indent2, loads};

    /// The context / vision choice and the sampling values are stored by themselves: one leaves the other.
    #[test]
    fn a_choice_leaves_the_sampling_values_and_the_other_way_round() {
        let (path, none) = (r"C:\S\a.json", Values::default());
        let mut want = none;
        want[4] = Some(1.1);
        let mut cfg = loads("{}").unwrap();
        store_sampling(&mut cfg, path, &none, &want);
        store(&mut cfg, path, None, Some(65_536), Some(false));
        let c = strata_tuning::stored(&cfg.to_serde(), Some(path));
        assert_eq!((c.context, c.vision, c.sampling[4]), (Some(65_536), Some(false), Some(Some(1.1))));
        store_sampling(&mut cfg, path, &none, &none);
        let c = strata_tuning::stored(&cfg.to_serde(), Some(path));
        assert_eq!((c.context, c.vision, c.sampling), (Some(65_536), Some(false), Default::default()));
        store(&mut cfg, path, None, None, None);
        assert!(cfg.get(TUNING_KEY).is_none(), "nothing chosen, nothing kept");
    }

    #[test]
    fn golden_store() {
        let g = golden::load("model_menu");
        for c in g["store"].as_array().unwrap() {
            let mut cfg = loads(c[0].as_str().unwrap()).unwrap();
            let ft = c[1].as_array().map(|a| Tuning {
                context: a[0].as_i64(),
                vision: a[1].as_bool().unwrap(),
                vision_possible: a[2].as_bool().unwrap(),
            });
            store(&mut cfg, r"C:\S\Cfg.json", ft.as_ref(), c[2].as_i64(), c[3].as_bool());
            assert_eq!(dumps_indent2(&cfg), c[4].as_str().unwrap(), "{c}");
        }
    }

    #[test]
    fn golden_launcher_labels() {
        let g = golden::load("model_menu");
        for c in g["launcher_labels"].as_array().unwrap() {
            let rows: Vec<(String, Option<(String, String)>)> = c[0]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    let info = r[1].as_array().map(|i| (i[0].as_str().unwrap().into(), i[1].as_str().unwrap().into()));
                    (r[0].as_str().unwrap().to_string(), info)
                })
                .collect();
            let got = launcher_labels(&rows, c[1].as_str());
            let want: Vec<(String, String)> = c[2]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| (x[0].as_str().unwrap().into(), x[1].as_str().unwrap().into()))
                .collect();
            assert_eq!(got, want, "{c}");
        }
        for c in g["launcher_names"].as_array().unwrap() {
            let names: Vec<String> = serde_json::from_value(c[0].clone()).unwrap();
            let want: Vec<String> = serde_json::from_value(c[1].clone()).unwrap();
            assert_eq!(launcher_names(&names), want);
        }
    }

    #[test]
    fn folders_and_dedupe() {
        let cfg = loads(r#"{"strata_dir": "C:\\S", "launcher_bat": "D:\\T\\run-a.bat"}"#).unwrap();
        assert_eq!(strata_folders(&cfg), vec![r"C:\S".to_string(), r"D:\T".to_string()]);
        let cfg = loads(r#"{"strata_dir": "", "launcher_bat": "run-a.bat"}"#).unwrap();
        assert!(strata_folders(&cfg).is_empty());
        let d = dedupe(vec![r"C:\S\run-a.bat".into(), r"c:\s\RUN-A.bat".into(), r"C:\S\run-b.bat".into()]);
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn controls_offer_the_files_context() {
        let ft = Tuning { context: Some(100_000), vision: true, vision_possible: true };
        let c = strata_controls(&serde_json::json!({}), Some(r"C:\S\c.json"), Some(&ft)).unwrap();
        assert_eq!(c.context, Some(100_000));
        assert!(c.context_choices.iter().any(|(_, n)| *n == 100_000));
        assert!(c.context_choices.windows(2).all(|w| w[0].1 <= w[1].1));
        let none = Tuning { context: None, vision: false, vision_possible: false };
        assert!(strata_controls(&serde_json::json!({}), Some("x"), Some(&none)).is_none());
    }
}
