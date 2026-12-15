//! Upgrade from the last Python version: the Rust app must read the config.json, state.json and usage.json the
//! Python app (1.13.x) left in the data folder, and write them back byte for byte as the Python app would, so a
//! user can go back to the Python build (or keep using a Python tool) without losing a setting.
//!
//! The fixtures in tests/upgrade_from_python/ are written by the Python app's own writers
//! (xtask/upgrade_fixtures.py, with --check to see they are current), never copied from a real PC. Each has an
//! ".after" twin: what the Python app writes after one ordinary change; this test makes the same change through the
//! Rust code and compares bytes. Everything happens in a temporary AGENT_START_HOME (AGENTS.md rule 3); nothing is
//! started and no engine is contacted.

use std::path::{Path, PathBuf};

use agent_start_core::config_store::{self, ConfigError};
use agent_start_core::pyjson::{PyValue, loads};
use agent_start_core::usage_history::{self, Days, History};
use agent_start_system::engine_sys;
use agent_start_system::usage_file::{self, UsageFile};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("upgrade_from_python")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join(name)).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

/// fixture.json: the generator's "today", the change it made to each file, and the days of usage.json.
fn meta() -> serde_json::Value {
    serde_json::from_slice(&fixture("fixture.json")).expect("fixture.json")
}

/// The data folder of this test run: AGENT_START_HOME points at it, set once before any test reads it.
fn base() -> &'static Path {
    static BASE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("agentstart-upgrade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: set once, inside get_or_init, before any test of this file reads the variable
        unsafe { std::env::set_var("AGENT_START_HOME", &dir) };
        dir
    })
}

/// A fresh folder inside the data folder holding the three files as the Python app left them (one per test, as
/// the tests run in parallel).
fn home(tag: &str) -> PathBuf {
    let dir = base().join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["config.json", "state.json", "usage.json"] {
        std::fs::write(dir.join(f), fixture(f)).unwrap();
    }
    dir
}

/// Names in `dir` that are neither the three data files nor expected: a temp file left behind, a .bad copy.
fn strays(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !["config.json", "state.json", "usage.json"].contains(&n.as_str()))
        .collect();
    v.sort();
    v
}

fn py(v: &serde_json::Value) -> PyValue {
    agent_start_core::pyjson::from_serde(v)
}

#[test]
fn data_folder_is_agent_start_home() {
    let dir = base();
    assert_eq!(engine_sys::data_dir(), dir, "the app's data folder follows AGENT_START_HOME");
}

#[test]
fn config_json_reads_and_writes_back_byte_identical() {
    let dir = home("config");
    let path = dir.join("config.json");
    let cfg = config_store::load_config(&path).expect("the Python config.json loads");
    assert_eq!(cfg.get("backend"), Some(&PyValue::Str("llama".into())));
    assert_eq!(cfg.get("fit_watch_vram_pct"), Some(&PyValue::Float(92.5)));
    assert!(cfg.get("vision").is_some(), "a key the Rust app does not use is kept");
    assert_eq!(config_store::serialize_config(&cfg), fixture("config.json"), "an unchanged config, same bytes");
    config_store::save_config(&cfg, &path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), fixture("config.json"), "save_config of the loaded config");

    // the same change the Python app made (config_store.update) gives the same file
    let change = meta()["config_after"].as_object().unwrap().clone();
    config_store::update(&path, |c| {
        for (k, v) in &change {
            c.set(k, py(v));
        }
        Ok::<(), ConfigError>(())
    })
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), fixture("config.after.json"), "config.json after one change");
    assert_eq!(strays(&dir), Vec::<String>::new(), "no temp file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn state_json_reads_and_merges_byte_identical() {
    let dir = home("state");
    let path = dir.join("state.json");
    let state = config_store::load_state(&path);
    assert_eq!(state.get("idle_off_min"), Some(&PyValue::Int("30".into())));
    assert_eq!(state.get("game_action"), Some(&PyValue::Str("off".into())));
    assert!(matches!(state.get("reopen"), Some(PyValue::Dict(_))), "the apps waiting to be reopened are read");
    config_store::save_state(&path, &[]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), fixture("state.json"), "an empty merge writes the same bytes");

    let change: Vec<(String, PyValue)> =
        meta()["state_after"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), py(v))).collect();
    let refs: Vec<(&str, PyValue)> = change.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    config_store::save_state(&path, &refs).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), fixture("state.after.json"), "state.json after one merged save");
    assert_eq!(strays(&dir), Vec::<String>::new(), "no temp file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

fn parse_usage(bytes: &[u8]) -> (Days, Vec<usage_history::Ident>) {
    let text = config_store::decode(bytes).expect("usage.json is UTF-8");
    usage_history::parse_doc(&loads(&text).expect("usage.json is JSON")).expect("usage.json is a usage history")
}

#[test]
fn usage_json_reads_and_writes_back_byte_identical() {
    // On the day the Python app wrote it (fixture.json "today"), so no day falls out of the kept window.
    let m = meta();
    let today = m["today"].as_str().unwrap();
    let (days, recent) = parse_usage(&fixture("usage.json"));
    let want_days: Vec<&str> = m["days"].as_array().unwrap().iter().map(|d| d.as_str().unwrap()).collect();
    assert_eq!(days.keys().map(String::as_str).collect::<Vec<_>>(), want_days);
    let mut h = History::new(usage_history::DEFAULT_RETENTION_DAYS, usage_history::MAX_SEEN,
                             usage_history::RECENT_PERSIST);
    h.load(days, recent, today);
    assert!(!h.dirty, "nothing to prune on the day it was written");
    assert_eq!((h.take_text(today) + "\r\n").into_bytes(), fixture("usage.json"), "usage.json written back");

    h.add_served(Some(m["after_model"].as_str().unwrap()), m["after_served_s"].as_f64().unwrap(),
                 m["after_day"].as_str().unwrap());
    assert_eq!((h.take_text(today) + "\r\n").into_bytes(), fixture("usage.after.json"), "after one more minute");
}

#[test]
fn usage_file_opens_the_python_file_and_saves_it() {
    // Through the file layer the app uses, on the real today: the days still inside the kept window survive.
    let dir = home("usage");
    let path = dir.join(usage_history::FILE_NAME);
    let mut f = UsageFile::open(path.clone());
    assert_eq!(strays(&dir), Vec::<String>::new(), "the Python file is not set aside as unusable");
    let (mut want, _) = parse_usage(&fixture("usage.json"));
    let cutoff = usage_history::retention_cutoff(&usage_file::today(), usage_history::DEFAULT_RETENTION_DAYS);
    want.retain(|day, _| day.as_str() >= cutoff.as_str());
    assert_eq!(f.hist.days, want, "every kept day is read");
    f.hist.dirty = true;
    assert!(f.flush(), "the history is saved");
    assert_eq!(parse_usage(&std::fs::read(&path).unwrap()).0, want, "and reads back the same");
    assert_eq!(strays(&dir), Vec::<String>::new(), "no temp file is left");
    let _ = std::fs::remove_dir_all(&dir);
}
