//! Port of engine_profiles.py: each engine keeps its own launch settings in config.json, so switching engines and
//! back restores them. `engine_profiles` = {engine id: {launch keys}}, the parked settings of the engines NOT in
//! use. Pure functions on the config as Python loaded it (key order kept); never fails.

use crate::pyjson::PyValue;

pub const PROFILES_KEY: &str = "engine_profiles";
/// Everything that says how ONE engine is started and reached.
pub const PROFILE_KEYS: [&str; 8] =
    ["launch_cmd", "launch_cwd", "launcher_bat", "strata_dir", "model_name", "endpoint_url", "port", "api_key"];

fn profiles(cfg: &PyValue) -> Vec<(String, PyValue)> {
    match cfg.get(PROFILES_KEY) {
        Some(PyValue::Dict(items)) => items.iter().filter(|(_, v)| matches!(v, PyValue::Dict(_))).cloned().collect(),
        _ => Vec::new(),
    }
}

/// The live launch settings (top level), as a profile.
pub fn profile_of(cfg: &PyValue) -> PyValue {
    PyValue::Dict(PROFILE_KEYS.iter().filter_map(|k| cfg.get(k).map(|v| (k.to_string(), v.clone()))).collect())
}

fn truthy_dict(v: Option<&PyValue>) -> bool {
    matches!(v, Some(PyValue::Dict(d)) if !d.is_empty())
}

/// engine_profiles.port_choices: the Port dropdown of an engine whose port is an argument, as (label, port). First
/// the port each OTHER installed engine uses (its parked settings here, else its default), so clients set up for
/// that engine reach this one unchanged; last the engine's own default. installed: (id, name, default port).
pub fn port_choices(cfg: &PyValue, engine_id: &str, own: u16, installed: &[(&str, &str, u16)]) -> Vec<(String, u16)> {
    let parked = profiles(cfg);
    let mut out: Vec<(String, u16)> = Vec::new();
    for (eid, name, default) in installed {
        if *eid == engine_id {
            continue;
        }
        let saved = parked.iter().find(|(k, _)| k == eid).and_then(|(_, p)| match p.get("port") {
            Some(PyValue::Int(n)) => n.parse::<u32>().ok().filter(|n| (1..=65535).contains(n)),
            _ => None,
        });
        let port = saved.map_or(*default, |n| n as u16);
        if port >= 1 && port != own && out.iter().all(|(_, p)| *p != port) {
            out.push((format!("Same as {name} · {port}"), port));
        }
    }
    out.push((format!("Own port · {own}"), own));
    out
}

pub fn has_profile(cfg: &PyValue, engine_id: &str) -> bool {
    truthy_dict(profiles(cfg).iter().find(|(k, _)| k == engine_id).map(|(_, v)| v))
}

/// A copy of cfg for running `new_id`: the live settings are parked under `old_id`, `new_id`'s parked settings (if
/// any) become live, else the launch settings go back to `defaults` (nothing configured). `backend` is set.
pub fn switch(cfg: &PyValue, old_id: &str, new_id: &str, defaults: Option<&PyValue>) -> PyValue {
    let mut out = cfg.clone();
    if !matches!(out, PyValue::Dict(_)) {
        out = PyValue::Dict(Vec::new());
    }
    let mut table = profiles(&out);
    if old_id != new_id {
        let parked = profile_of(&out);
        match table.iter_mut().find(|(k, _)| k == old_id) {
            Some(slot) => slot.1 = parked,
            None => table.push((old_id.to_string(), parked)),
        }
        let incoming = table.iter().position(|(k, _)| k == new_id).map(|i| table.remove(i).1);
        for k in PROFILE_KEYS {
            out.remove(k);
        }
        let mut base: Vec<(String, PyValue)> = PROFILE_KEYS
            .iter()
            .filter_map(|k| defaults.and_then(|d| d.get(k)).map(|v| (k.to_string(), v.clone())))
            .collect();
        let set = |base: &mut Vec<(String, PyValue)>, k: &str, v: PyValue| match base.iter_mut().find(|(n, _)| n == k) {
            Some(slot) => slot.1 = v,
            None => base.push((k.to_string(), v)),
        };
        let incoming_set = truthy_dict(incoming.as_ref());
        if !incoming_set {
            set(&mut base, "launch_cmd", PyValue::List(Vec::new()));
            set(&mut base, "model_name", PyValue::Str(String::new()));
            for k in ["launch_cwd", "launcher_bat", "strata_dir"] {
                if base.iter().any(|(n, _)| n == k) {
                    set(&mut base, k, PyValue::Str(String::new()));
                }
            }
        }
        for (k, v) in base {
            out.set(&k, v);
        }
        if let (true, Some(PyValue::Dict(items))) = (incoming_set, incoming) {
            for (k, v) in items {
                if PROFILE_KEYS.contains(&k.as_str()) {
                    out.set(&k, v);
                }
            }
        }
    }
    out.set("backend", PyValue::Str(new_id.to_string()));
    if table.is_empty() {
        out.remove(PROFILES_KEY);
    } else {
        out.set(PROFILES_KEY, PyValue::Dict(table));
    }
    out
}

/// Settings each engine keeps for itself in the Rust app only (Python's switch leaves them global, and its golden
/// cases are left as they are): a Basalt pack takes minutes to load, a Strata model seconds.
pub const OWN_KEYS: [&str; 1] = ["ready_timeout_s"];

/// [`switch`], and each of [`OWN_KEYS`] parked with `old_id` and brought back for `new_id` (its parked value, else
/// the value in `defaults`, else the one in place stays). The Python app reading this config ignores the extra key
/// in a profile.
pub fn switch_own(cfg: &PyValue, old_id: &str, new_id: &str, defaults: Option<&PyValue>) -> PyValue {
    let mut out = switch(cfg, old_id, new_id, defaults);
    if old_id == new_id {
        return out;
    }
    let incoming = profiles(cfg).into_iter().find(|(k, _)| k == new_id).map(|(_, v)| v);
    let mut table = profiles(&out);
    for key in OWN_KEYS {
        if let (Some(now), Some((_, parked))) = (cfg.get(key), table.iter_mut().find(|(k, _)| k == old_id)) {
            parked.set(key, now.clone());
        }
        let back = incoming.as_ref().and_then(|p| p.get(key)).or_else(|| defaults.and_then(|d| d.get(key)));
        if let Some(v) = back {
            out.set(key, v.clone());
        }
    }
    if !table.is_empty() {
        out.set(PROFILES_KEY, PyValue::Dict(table));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;
    use crate::pyjson::{dumps_indent2, loads};

    #[test]
    fn golden_switch() {
        let g = golden::load("model_menu");
        let cases = g["profiles"].as_array().unwrap();
        assert!(cases.len() > 20);
        for c in cases {
            let cfg = loads(c[0].as_str().unwrap()).unwrap();
            let defaults = c[3].as_str().map(|s| loads(s).unwrap());
            let out = switch(&cfg, c[1].as_str().unwrap(), c[2].as_str().unwrap(), defaults.as_ref());
            assert_eq!(dumps_indent2(&out), c[4].as_str().unwrap(), "{c}");
        }
    }

    #[test]
    fn each_engine_keeps_its_own_ready_wait() {
        let defaults = loads(r#"{"ready_timeout_s": 180, "launch_cmd": [], "port": 8080}"#).unwrap();
        let strata = loads(r#"{"backend": "strata", "launch_cmd": ["py.exe"], "port": 8080, "ready_timeout_s": 240,
                              "unknown": true}"#).unwrap();
        // first switch to Basalt: no profile yet, the default wait; Strata's own wait is parked with it
        let mut basalt = switch_own(&strata, "strata", "basalt", Some(&defaults));
        assert_eq!(basalt.get("ready_timeout_s"), Some(&PyValue::Int("180".into())));
        assert_eq!(basalt.get("unknown"), Some(&PyValue::Bool(true)), "unknown keys are kept");
        let parked = basalt.get(PROFILES_KEY).and_then(|t| t.get("strata")).unwrap();
        assert_eq!(parked.get("ready_timeout_s"), Some(&PyValue::Int("240".into())));
        // Basalt set up with its long wait, then back to Strata and back again: each gets its own
        basalt.set("ready_timeout_s", PyValue::Int("1200".into()));
        let back = switch_own(&basalt, "basalt", "strata", Some(&defaults));
        assert_eq!(back.get("ready_timeout_s"), Some(&PyValue::Int("240".into())));
        assert_eq!(back.get("launch_cmd"), strata.get("launch_cmd"));
        let again = switch_own(&back, "strata", "basalt", Some(&defaults));
        assert_eq!(again.get("ready_timeout_s"), Some(&PyValue::Int("1200".into())));
        // the same engine: nothing moves
        assert_eq!(switch_own(&strata, "strata", "strata", Some(&defaults)), switch(&strata, "strata", "strata",
                                                                                     Some(&defaults)));
        // a profile parked by Python (no ready_timeout_s): the default
        let py = loads(r#"{"backend": "strata", "ready_timeout_s": 240,
                           "engine_profiles": {"basalt": {"launch_cmd": ["b.exe"], "port": 8090}}}"#).unwrap();
        let out = switch_own(&py, "strata", "basalt", Some(&defaults));
        assert_eq!(out.get("ready_timeout_s"), Some(&PyValue::Int("180".into())));
        assert_eq!(out.get("port"), Some(&PyValue::Int("8090".into())));
    }

    #[test]
    fn switch_and_back_restores() {
        let cfg = loads(r#"{"backend": "strata", "launch_cmd": ["py.exe"], "port": 8080}"#).unwrap();
        let there = switch(&cfg, "strata", "llama_cpp", None);
        assert_eq!(there.get("launch_cmd"), Some(&PyValue::List(Vec::new())));
        assert!(has_profile(&there, "strata"));
        let back = switch(&there, "llama_cpp", "strata", None);
        assert_eq!(back.get("launch_cmd"), cfg.get("launch_cmd"));
        assert!(has_profile(&back, "llama_cpp"));
    }
}
