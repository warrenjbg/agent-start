//! The Overview's stats: their order, which are pinned, and whether the unpinned ones' group is open. `pinned` and
//! `stats_expanded` are main.py's keys, saved as the Python app saves them, so either app reads the other's choice;
//! `stat_order` is the Rust app's own (the order the user dragged the stats into). Old files without it keep the
//! design's order; a `stats_open` key (per-stat folds, briefly in a build of this app) is ignored.
//!
//! The window draws one list of slots: the pinned stats in order (always open), the group's header row (a chevron),
//! then the unpinned ones in order, shown in full while the group is open. A drag (or Move up / Move down) moves a
//! stat to another place in that list; past the header it is unpinned, above it pinned.

use agent_start_core::pyjson::PyValue;

/// app_consts.PANELS, the names the Python app knows, then the Rust app's own (which the Python app ignores).
pub const PANELS: [&str; 6] = ["memory", "context", "vram", "decode", "prompt", "first_token"];
/// main.DEFAULT_PINNED: the v1.x collapsed look.
pub const DEFAULT_PINNED: [&str; 1] = ["memory"];
/// The design's order (docs/design.md, Overview): what a file without `stat_order` shows.
pub const DEFAULT_ORDER: [&str; 6] = ["memory", "vram", "context", "decode", "prompt", "first_token"];
/// The unpinned group's header row's slot in the window's list (the stats are 0..=5, their index in DEFAULT_ORDER).
pub const MORE: i32 = 6;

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

/// main.py: `bool(saved.get("stats_expanded"))` (Python truthiness).
pub fn expanded_of(state: &PyValue) -> bool {
    state.get("stats_expanded").is_some_and(agent_start_core::llama_models::truthy)
}

fn kind(name: &str) -> i32 {
    DEFAULT_ORDER.iter().position(|d| *d == name).map_or(-1, |i| i as i32)
}

fn name(kind: i32) -> Option<&'static str> {
    usize::try_from(kind).ok().and_then(|k| DEFAULT_ORDER.get(k)).copied()
}

/// The window's list: the pinned stats in order, MORE, the others in order.
pub fn slots(order: &[String], pinned: &[String]) -> Vec<i32> {
    let is_pinned = |n: &String| pinned.iter().any(|p| p == n);
    let mut out: Vec<i32> = order.iter().filter(|n| is_pinned(n)).map(|n| kind(n)).collect();
    out.push(MORE);
    out.extend(order.iter().filter(|n| !is_pinned(n)).map(|n| kind(n)));
    out
}

/// The list back to (order, pinned): the stats above MORE are the pinned ones.
pub fn from_slots(slots: &[i32]) -> (Vec<String>, Vec<String>) {
    let more = slots.iter().position(|s| *s == MORE).unwrap_or(slots.len());
    let order: Vec<String> = slots.iter().filter_map(|s| name(*s)).map(str::to_string).collect();
    let pinned: Vec<String> = slots[..more].iter().filter_map(|s| name(*s)).map(str::to_string).collect();
    (order, pinned)
}

/// Moves the slot at `from` to the gap before `to` (0..=len; `len` is the end). The MORE row itself never moves;
/// an index out of range changes nothing. Returns the new list and where the moved slot now is.
pub fn move_slot(slots: &[i32], from: usize, to: usize) -> (Vec<i32>, usize) {
    if from >= slots.len() || to > slots.len() || slots[from] == MORE {
        return (slots.to_vec(), from);
    }
    let mut out = slots.to_vec();
    let s = out.remove(from);
    let at = if to > from { to - 1 } else { to };
    out.insert(at, s);
    (out, at)
}

/// The pin button: pinning puts the stat last above the group's header, unpinning first in the group.
pub fn toggle(slots: &[i32], key: &str) -> Vec<i32> {
    let k = kind(key);
    let (Some(at), Some(more)) = (slots.iter().position(|s| *s == k), slots.iter().position(|s| *s == MORE)) else {
        return slots.to_vec();
    };
    let to = if at < more { more + 1 } else { more };
    move_slot(slots, at, to).0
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
        assert!(expanded_of(&loads(r#"{"stats_expanded": true}"#).unwrap()));
        assert!(!expanded_of(&loads(r#"{"stats_expanded": 0}"#).unwrap()));
        assert!(!expanded_of(&loads("{}").unwrap()));
    }

    #[test]
    fn a_file_with_per_stat_folds_still_loads() {
        let s = loads(r#"{"pinned": ["memory"], "stats_open": ["vram", "decode"], "stats_expanded": false}"#).unwrap();
        assert_eq!(slots(&order_of(&s), &pinned_of(&s)), vec![0, MORE, 1, 2, 3, 4, 5]);
        assert!(!expanded_of(&s), "the group as saved; stats_open is not read");
    }

    #[test]
    fn order_reads_old_files_and_ignores_unknowns() {
        let all = v(&DEFAULT_ORDER);
        assert_eq!(order_of(&loads("{}").unwrap()), all, "no key: the design's order");
        assert_eq!(order_of(&loads(r#"{"stat_order": "vram"}"#).unwrap()), all, "not a list: the design's order");
        let s = loads(r#"{"stat_order": ["prompt", "gpu-temp", 7, "vram", "prompt"]}"#).unwrap();
        assert_eq!(order_of(&s), v(&["prompt", "vram", "memory", "context", "decode", "first_token"]),
                   "missing ones at the end");
        // a file from before First token: the user's order stands, the new stat comes last, unpinned
        let old = r#"{"stat_order": ["prompt", "decode", "context", "vram", "memory"], "pinned": ["prompt"]}"#;
        let s = loads(old).unwrap();
        assert_eq!(slots(&order_of(&s), &pinned_of(&s)), vec![4, MORE, 3, 2, 1, 0, 5]);
    }

    #[test]
    fn old_files_keep_todays_look() {
        let s = loads(r#"{"pinned": ["memory", "decode"]}"#).unwrap();
        // memory, decode pinned in the design's order; the rest in the group
        assert_eq!(slots(&order_of(&s), &pinned_of(&s)), vec![0, 3, MORE, 1, 2, 4, 5]);
        let none = loads("{}").unwrap();
        assert_eq!(slots(&order_of(&none), &pinned_of(&none)), vec![0, MORE, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_drag_reorders_and_crosses_the_more_row() {
        let s = vec![0, 1, MORE, 2, 3, 4];
        // vram above memory
        assert_eq!(move_slot(&s, 1, 0), (vec![1, 0, MORE, 2, 3, 4], 0));
        // memory to the gap after vram: the same place for the user as dropping vram above it
        assert_eq!(move_slot(&s, 0, 2), (vec![1, 0, MORE, 2, 3, 4], 1));
        // dropped in its own gaps: nothing moves
        assert_eq!(move_slot(&s, 1, 1).0, s);
        assert_eq!(move_slot(&s, 1, 2).0, s);
        // past the More row: unpinned, first under it
        let (now, at) = move_slot(&s, 0, 3);
        assert_eq!((now.clone(), at), (vec![1, MORE, 0, 2, 3, 4], 2));
        assert_eq!(from_slots(&now), (v(&["vram", "memory", "context", "decode", "prompt"]), v(&["vram"])));
        // the last unpinned one to the top: pinned
        let (now, _) = move_slot(&s, 5, 0);
        assert_eq!(from_slots(&now).1, v(&["prompt", "memory", "vram"]));
        // the More row does not move; out of range changes nothing
        assert_eq!(move_slot(&s, 2, 0).0, s);
        assert_eq!(move_slot(&s, 9, 0).0, s);
        assert_eq!(move_slot(&s, 0, 7).0, s);
        assert_eq!(move_slot(&s, 0, 6).0, vec![1, MORE, 2, 3, 4, 0], "the end is a gap too");
    }

    #[test]
    fn pin_button_moves_across_the_row() {
        let s = vec![0, 1, MORE, 2, 3, 4];
        assert_eq!(toggle(&s, "memory"), vec![1, MORE, 0, 2, 3, 4], "unpinned: first in the group");
        assert_eq!(toggle(&s, "decode"), vec![0, 1, 3, MORE, 2, 4], "pinned: last above it");
        assert_eq!(toggle(&s, "bogus"), s);
    }

    #[test]
    fn saving_splits_at_the_more_row() {
        let (order, pinned) = from_slots(&[2, MORE, 0, 1, 3, 4]);
        assert_eq!(order, v(&["context", "memory", "vram", "decode", "prompt"]));
        assert_eq!(pinned, v(&["context"]));
        assert_eq!(to_state(&v(&["vram"])), loads(r#"["vram"]"#).unwrap());
    }
}
