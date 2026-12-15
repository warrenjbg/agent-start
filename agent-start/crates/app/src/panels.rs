//! Pinned stats panels and the expanded look (main.py's `pinned` / `stats_expanded`, main_view.toggle_pin /
//! _visible_panels), saved in state.json as the Python app saves them, so either app reads the other's choice.
//! The Rust window has no separate context panel (the context is on the detail line); a "context" pin the Python
//! app saved is kept in the list untouched.

use agent_start_core::pyjson::PyValue;

/// app_consts.PANELS: top to bottom.
pub const PANELS: [&str; 5] = ["memory", "context", "vram", "decode", "prompt"];
/// main.DEFAULT_PINNED: the v1.x collapsed look.
pub const DEFAULT_PINNED: [&str; 1] = ["memory"];

/// main.py: `[p for p in PANELS if p in pins] if isinstance(pins, list) else list(DEFAULT_PINNED)`.
pub fn pinned_of(state: &PyValue) -> Vec<String> {
    match state.get("pinned") {
        Some(PyValue::List(pins)) => PANELS
            .iter()
            .filter(|p| pins.iter().any(|v| matches!(v, PyValue::Str(s) if s == *p)))
            .map(|p| p.to_string())
            .collect(),
        _ => DEFAULT_PINNED.iter().map(|p| p.to_string()).collect(),
    }
}

/// main.py: `bool(saved.get("stats_expanded"))` (Python truthiness).
pub fn expanded_of(state: &PyValue) -> bool {
    state.get("stats_expanded").is_some_and(agent_start_core::llama_models::truthy)
}

/// main_view.toggle_pin: unpin, or pin in PANELS order.
pub fn toggle(pinned: &[String], key: &str) -> Vec<String> {
    if pinned.iter().any(|p| p == key) {
        return pinned.iter().filter(|p| *p != key).cloned().collect();
    }
    PANELS.iter().filter(|p| **p == key || pinned.iter().any(|q| q == *p)).map(|p| p.to_string()).collect()
}

/// The state.json value: a list of strings.
pub fn to_state(pinned: &[String]) -> PyValue {
    PyValue::List(pinned.iter().map(|p| PyValue::Str(p.clone())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn read_as_python_reads_it() {
        assert_eq!(pinned_of(&loads("{}").unwrap()), v(&["memory"]));
        assert_eq!(pinned_of(&loads(r#"{"pinned": "vram"}"#).unwrap()), v(&["memory"]), "not a list: default");
        assert_eq!(pinned_of(&loads(r#"{"pinned": []}"#).unwrap()), Vec::<String>::new());
        let s = loads(r#"{"pinned": ["prompt", "bogus", 3, "context", "memory", "prompt"]}"#).unwrap();
        assert_eq!(pinned_of(&s), v(&["memory", "context", "prompt"]), "PANELS order, unknowns dropped");
        assert!(expanded_of(&loads(r#"{"stats_expanded": true}"#).unwrap()));
        assert!(!expanded_of(&loads(r#"{"stats_expanded": 0}"#).unwrap()));
        assert!(!expanded_of(&loads("{}").unwrap()));
    }

    #[test]
    fn toggle_keeps_panels_order_and_python_pins() {
        let p = v(&["context", "prompt"]);
        assert_eq!(toggle(&p, "memory"), v(&["memory", "context", "prompt"]));
        assert_eq!(toggle(&p, "prompt"), v(&["context"]), "the Python app's context pin stays");
        assert_eq!(to_state(&v(&["vram"])), loads(r#"["vram"]"#).unwrap());
    }
}
