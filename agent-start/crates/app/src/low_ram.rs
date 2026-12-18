//! What the window says about Strata's slower Low-RAM mode, and the lines a start leaves behind. The status block's
//! corner and its amber dot name the mode; the reason is in Memory's open list. Settings' "Ignore Low-RAM mode" takes
//! the corner, the dot and the warnings away. It changes only what is said: Strata itself decides how it loads.

use agent_start_core::config_store;
use agent_start_core::pyjson::PyValue;

/// state.json: the warnings are hidden (off by default).
const KEY: &str = "ignore_low_ram";

pub fn ignored_of(state: &PyValue) -> bool {
    state.get(KEY) == Some(&PyValue::Bool(true))
}

pub fn save(state_path: &std::path::Path, on: bool) {
    if let Err(e) = config_store::save_state(state_path, &[(KEY, PyValue::Bool(on))]) {
        eprintln!("state.json: could not save {KEY}: {e}");
    }
}

/// The load view's words as they are shown: ignored, a Low-RAM load looks like any other. Waiting for RAM is not
/// that: it stays.
pub fn load(label: &mut String, line: &mut String, warn: &mut bool, ignored: bool) {
    if ignored && label == "Low-RAM mode" {
        *label = "Loading experts".into();
        line.clear();
        *warn = false;
    }
}

/// The message line without a start's own notes once they are old news: "Closed Brave · freed 3.1 GB" and "… will
/// run in its slower Low-RAM mode" show while it loads, not while it serves. An app that would not close stays said.
pub fn start_note(message: String, serving: bool, ignored: bool) -> String {
    let closed = message.starts_with("Closed ") && message.contains(" · freed ") && message.ends_with(" GB");
    let slower = message.contains("will run in its slower Low-RAM mode");
    if (serving && (closed || slower)) || (ignored && slower) { String::new() } else { message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;

    #[test]
    fn the_setting_is_off_until_it_is_switched_on() {
        assert!(!ignored_of(&loads("{}").unwrap()));
        assert!(!ignored_of(&loads(r#"{"ignore_low_ram": "yes"}"#).unwrap()));
        assert!(ignored_of(&loads(r#"{"ignore_low_ram": true}"#).unwrap()));
    }

    #[test]
    fn a_starts_notes_go_once_it_serves() {
        let closed = "Closed Discord, Spotify · freed 2.4 GB";
        assert_eq!(start_note(closed.into(), false, false), closed, "while it loads");
        assert_eq!(start_note(closed.into(), true, false), "");
        // an app that did not close, and any other note, stay
        for keep in ["Closed Discord · freed 1.0 GB · Spotify: access denied", "Spotify: access denied",
                     "Hermes now uses qwen4", "Closed port"] {
            assert_eq!(start_note(keep.into(), true, true), keep);
        }
        let slower = "Strata will run in its slower Low-RAM mode: not enough free RAM";
        assert_eq!(start_note(slower.into(), false, false), slower);
        assert_eq!(start_note(slower.into(), false, true), "", "ignored");
        assert_eq!(start_note(slower.into(), true, false), "", "the corner says it");
    }

    #[test]
    fn an_ignored_low_ram_load_looks_like_any_other() {
        let shown = |label: &str, ignored: bool| {
            let mut v = (label.to_string(), "reading experts from SSD · slower".to_string(), true);
            load(&mut v.0, &mut v.1, &mut v.2, ignored);
            v
        };
        assert_eq!(shown("Low-RAM mode", true), ("Loading experts".into(), String::new(), false));
        assert!(shown("Low-RAM mode", false).2);
        assert!(shown("Waiting for RAM", true).2, "it may never start: still said");
    }
}
