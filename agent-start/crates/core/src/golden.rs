//! Test helpers for the golden files that `xtask/golden.py` writes from the Python modules.

use serde_json::Value;

/// The golden JSON of one module, from `crates/core/tests/golden/<name>.json`.
pub fn load(name: &str) -> Value {
    let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e} (run xtask/golden.py)"));
    serde_json::from_str(&text).unwrap()
}

pub fn opt_f64(v: &Value) -> Option<f64> {
    v.as_f64()
}

pub fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}
