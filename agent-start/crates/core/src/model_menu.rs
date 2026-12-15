//! The model menu's pure half for Strata (app_workers._launcher_list, StrataEngine.list_launchers /
//! apply_launcher / launcher_controls) and strata_tuning.store. The launcher files themselves are read by the
//! caller through launcher_bat (parsed, never run).

use crate::launcher_bat::{self, LauncherInfo};
use crate::llama_models::{py_str, truthy};
use crate::ntpath;
use crate::pyjson::PyValue;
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
    let mut entry: Vec<(String, PyValue)> = Vec::new();
    if let Some(c) = context.filter(|&c| c != 0 && file.is_none_or(|f| f.context != Some(c))) {
        entry.push(("context".into(), PyValue::Int(c.to_string())));
    }
    if vision == Some(false) && file.is_none_or(|f| f.vision_possible) {
        entry.push(("vision".into(), PyValue::Bool(false)));
    }
    let mut table = match cfg.get(TUNING_KEY) {
        Some(t @ PyValue::Dict(_)) => t.clone(),
        _ => PyValue::Dict(Vec::new()),
    };
    let key = strata_tuning::key(run_config_path);
    if entry.is_empty() {
        table.remove(&key);
    } else {
        table.set(&key, PyValue::Dict(entry));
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
            cfg.set(k, json_to_py(v));
        }
    }
    if let (Some((file, ctx, vis)), Some(path)) = (tuned, info.config_path.as_deref()) {
        store(cfg, path, file, ctx, vis);
    }
}

fn json_to_py(v: &serde_json::Value) -> PyValue {
    use serde_json::Value;
    match v {
        Value::Null => PyValue::Null,
        Value::Bool(b) => PyValue::Bool(*b),
        Value::Number(n) if n.is_f64() => PyValue::Float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => PyValue::Int(n.to_string()),
        Value::String(s) => PyValue::Str(s.clone()),
        Value::Array(a) => PyValue::List(a.iter().map(json_to_py).collect()),
        Value::Object(o) => PyValue::Dict(o.iter().map(|(k, v)| (k.clone(), json_to_py(v))).collect()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;
    use crate::pyjson::{dumps_indent2, loads};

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
