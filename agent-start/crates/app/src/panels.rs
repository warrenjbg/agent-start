//! The Overview's stats: their order, which are pinned and which unpinned ones the user opened. `pinned` is
//! main.py's key, saved as the Python app saves it, so either app reads the other's choice; `stat_order` and
//! `stats_open` are the Rust app's own. Old files without them keep the design's order with the unpinned stats
//! closed; main.py's `stats_expanded` (the old "More stats" fold) is no longer read.
//!
//! Every stat is always on Overview, in the user's order. A pinned stat shows open; an unpinned one is its header
//! row with a dropdown chevron and opens or closes on its own. A drag (or Move up / Move down) only reorders.

use agent_start_core::pyjson::PyValue;

/// app_consts.PANELS: the names the Python app knows.
pub const PANELS: [&str; 5] = ["memory", "context", "vram", "decode", "prompt"];
/// main.DEFAULT_PINNED: the v1.x collapsed look.
pub const DEFAULT_PINNED: [&str; 1] = ["memory"];
/// The design's order (docs/design.md, Overview): what a file without `stat_order` shows. A stat's index here is
/// its kind in the window (0 Memory, 1 Video memory, 2 Context, 3 Generating, 4 Reading prompt).
pub const DEFAULT_ORDER: [&str; 5] = ["memory", "vram", "context", "decode", "prompt"];

/// main.py: `[p for p in PANELS if p in pins] if isinstance(pins, list) else list(DEFAULT_PINNED)`.
pub fn pinned_of(state: &PyValue) -> Vec<String> {
    match state.get("pinned") {
        Some(PyValue::List(pins)) => names_in(pins, &PANELS),
        _ => DEFAULT_PINNED.iter().map(|p| p.to_string()).collect(),
    }
}

/// state.json `stats_open`: the unpinned stats the user opened (unknown names and non-strings ignored; none when
/// the key is missing or not a list).
pub fn open_of(state: &PyValue) -> Vec<String> {
    match state.get("stats_open") {
        Some(PyValue::List(names)) => names_in(names, &PANELS),
        _ => Vec::new(),
    }
}

/// The known names a saved list holds, in `known`'s order, each once.
fn names_in(list: &[PyValue], known: &[&str]) -> Vec<String> {
    known
        .iter()
        .filter(|p| list.iter().any(|v| matches!(v, PyValue::Str(s) if s == *p)))
        .map(|p| p.to_string())
        .collect()
}

/// state.json `stat_order`: the known names in the saved order (unknown names, repeats and non-strings ignored),
/// then any stat the list does not name in the design's order (a stat added later goes at the end).
pub fn order_of(state: &PyValue) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(PyValue::List(names)) = state.get("stat_order") {
        for v in names {
            if let PyValue::Str(s) = v
                && DEFAULT_ORDER.contains(&s.as_str())
                && !out.iter().any(|o| o == s)
            {
                out.push(s.clone());
            }
        }
    }
    for d in DEFAULT_ORDER {
        if !out.iter().any(|o| o == d) {
            out.push(d.to_string());
        }
    }
    out
}

fn kind(name: &str) -> i32 {
    DEFAULT_ORDER.iter().position(|d| *d == name).map_or(-1, |i| i as i32)
}

fn name(kind: i32) -> Option<&'static str> {
    usize::try_from(kind).ok().and_then(|k| DEFAULT_ORDER.get(k)).copied()
}

/// The window's list: the stats' kinds in the user's order.
pub fn slots(order: &[String]) -> Vec<i32> {
    order.iter().map(|n| kind(n)).filter(|k| *k >= 0).collect()
}

/// The list back to the saved order.
pub fn order_from(slots: &[i32]) -> Vec<String> {
    slots.iter().filter_map(|s| name(*s)).map(str::to_string).collect()
}

/// One flag per kind (DEFAULT_ORDER's index): is the stat in `names`.
pub fn flags(names: &[String]) -> Vec<bool> {
    DEFAULT_ORDER.iter().map(|d| names.iter().any(|n| n == d)).collect()
}

/// Moves the slot at `from` to the gap before `to` (0..=len; `len` is the end); an index out of range changes
/// nothing. Returns the new list and where the moved slot now is.
pub fn move_slot(slots: &[i32], from: usize, to: usize) -> (Vec<i32>, usize) {
    if from >= slots.len() || to > slots.len() {
        return (slots.to_vec(), from);
    }
    let mut out = slots.to_vec();
    let s = out.remove(from);
    let at = if to > from { to - 1 } else { to };
    out.insert(at, s);
    (out, at)
}

/// Adds or removes `key` (a known name) from a set of names kept in PANELS' order (the order main.py saves
/// `pinned` in). An unknown key changes nothing.
pub fn set(names: &[String], key: &str, on: bool) -> Vec<String> {
    if !PANELS.contains(&key) {
        return names.to_vec();
    }
    PANELS
        .iter()
        .filter(|p| if **p == key { on } else { names.iter().any(|n| n == *p) })
        .map(|p| p.to_string())
        .collect()
}

/// The state.json value: a list of strings.
pub fn to_state(names: &[String]) -> PyValue {
    PyValue::List(names.iter().map(|p| PyValue::Str(p.clone())).collect())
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
    }

    #[test]
    fn open_stats_read_back_and_old_files_start_closed() {
        assert_eq!(open_of(&loads("{}").unwrap()), Vec::<String>::new(), "no key: the unpinned ones closed");
        assert_eq!(open_of(&loads(r#"{"stats_expanded": true}"#).unwrap()), Vec::<String>::new(), "old fold ignored");
        assert_eq!(open_of(&loads(r#"{"stats_open": "vram"}"#).unwrap()), Vec::<String>::new());
        let s = loads(r#"{"stats_open": ["decode", "gpu", 1, "vram"]}"#).unwrap();
        assert_eq!(open_of(&s), v(&["vram", "decode"]));
        assert_eq!(flags(&open_of(&s)), vec![false, true, false, true, false], "by kind");
    }

    #[test]
    fn order_reads_old_files_and_ignores_unknowns() {
        let all = v(&DEFAULT_ORDER);
        assert_eq!(order_of(&loads("{}").unwrap()), all, "no key: the design's order");
        assert_eq!(order_of(&loads(r#"{"stat_order": "vram"}"#).unwrap()), all, "not a list: the design's order");
        let s = loads(r#"{"stat_order": ["prompt", "gpu-temp", 7, "vram", "prompt"]}"#).unwrap();
        assert_eq!(order_of(&s), v(&["prompt", "vram", "memory", "context", "decode"]), "missing ones at the end");
        assert_eq!(slots(&order_of(&s)), vec![4, 1, 0, 2, 3]);
        assert_eq!(order_from(&slots(&order_of(&s))), order_of(&s), "and back");
    }

    #[test]
    fn a_drag_reorders() {
        let s = vec![0, 1, 2, 3, 4];
        // vram above memory
        assert_eq!(move_slot(&s, 1, 0), (vec![1, 0, 2, 3, 4], 0));
        // memory to the gap after vram: the same place for the user as dropping vram above it
        assert_eq!(move_slot(&s, 0, 2), (vec![1, 0, 2, 3, 4], 1));
        // dropped in its own gaps: nothing moves
        assert_eq!(move_slot(&s, 1, 1).0, s);
        assert_eq!(move_slot(&s, 1, 2).0, s);
        // out of range changes nothing; the end is a gap too
        assert_eq!(move_slot(&s, 9, 0).0, s);
        assert_eq!(move_slot(&s, 0, 6).0, s);
        assert_eq!(move_slot(&s, 0, 5).0, vec![1, 2, 3, 4, 0]);
    }

    #[test]
    fn pins_and_opens_are_kept_in_panels_order() {
        let p = v(&["memory"]);
        assert_eq!(set(&p, "decode", true), v(&["memory", "decode"]));
        assert_eq!(set(&p, "vram", true), v(&["memory", "vram"]), "PANELS order: vram after context's place");
        assert_eq!(set(&p, "memory", false), Vec::<String>::new());
        assert_eq!(set(&p, "memory", true), p, "twice: once");
        assert_eq!(set(&p, "bogus", true), p);
        assert_eq!(to_state(&v(&["vram"])), loads(r#"["vram"]"#).unwrap());
    }
}
