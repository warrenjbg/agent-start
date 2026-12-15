//! The tray's "Switch model" submenu, decided here (tray.py set_models / _submenu_spec / _on_model_pick; main_tray
//! _sync_tray). The rows come from the model picker's own list (picker_ctl::tray_list) and a pick goes through the
//! picker's write and engine_ctl::apply_config, the same path as "Use this model" in the picker window.

/// tray.MAX_MODELS: at most this many models are offered.
pub const MAX_MODELS: usize = 100;
/// tray.MODEL_LABEL_MAX: a menu label is cut to this many characters.
pub const MODEL_LABEL_MAX: usize = 40;
/// tray.MODELS_TEXT
pub const MODELS_TEXT: &str = "Switch model";

/// tray._model_label: one line, at most MODEL_LABEL_MAX characters (an ellipsis when cut).
pub fn model_label(label: &str) -> String {
    let text = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= MODEL_LABEL_MAX {
        return text;
    }
    let cut: String = text.chars().take(MODEL_LABEL_MAX - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// What the submenu shows: (label, key) per model, the current model's key, and whether picks are taken now.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TrayModels {
    pub items: Vec<(String, String)>,
    pub current: Option<String>,
    pub enabled: bool,
}

impl TrayModels {
    /// set_models: labels cut, at most MAX_MODELS kept.
    pub fn new(items: Vec<(String, String)>, current: Option<String>, enabled: bool) -> Self {
        let items = items.into_iter().take(MAX_MODELS).map(|(l, k)| (model_label(&l), k)).collect();
        Self { items, current, enabled }
    }

    /// Fewer than two models: no submenu at all.
    pub fn shown(&self) -> bool {
        self.items.len() >= 2
    }

    /// (label, key, item enabled, checked) per row: the current model is ticked and greyed.
    pub fn rows(&self) -> Vec<(String, String, bool, bool)> {
        if !self.shown() {
            return Vec::new();
        }
        self.items
            .iter()
            .map(|(l, k)| {
                let cur = self.current.as_deref() == Some(k.as_str());
                (l.clone(), k.clone(), self.enabled && !cur, cur)
            })
            .collect()
    }

    /// _on_model_pick: the key of a row in the menu that was shown, checked against the list as it is now. Some(key)
    /// = switch to it; None = ignored (with the reason, for the log).
    pub fn pick(&self, shown_key: Option<&str>) -> Result<String, &'static str> {
        let Some(key) = shown_key else { return Err("not in the menu that was shown") };
        if !self.shown() || !self.enabled {
            return Err("submenu hidden/disabled now");
        }
        if !self.items.iter().any(|(_, k)| k == key) {
            return Err("no longer offered");
        }
        if self.current.as_deref() == Some(key) {
            return Err("already current");
        }
        Ok(key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tm(enabled: bool) -> TrayModels {
        let items = vec![("a  model".into(), "A".into()), ("b".into(), "B".into()), ("c".into(), "C".into())];
        TrayModels::new(items, Some("B".into()), enabled)
    }

    #[test]
    fn labels_are_one_line_and_cut() {
        assert_eq!(model_label("  Qwen3\n  32B  "), "Qwen3 32B");
        let long = "x".repeat(38) + " yyyy";
        let cut = model_label(&long);
        assert_eq!(cut, "x".repeat(38) + "\u{2026}", "39 kept, the space trimmed, then the ellipsis");
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(model_label(&"z".repeat(40)), "z".repeat(40));
    }

    #[test]
    fn current_is_ticked_and_greyed() {
        let rows = tm(true).rows();
        assert_eq!(rows[0], ("a model".into(), "A".into(), true, false));
        assert_eq!(rows[1], ("b".into(), "B".into(), false, true));
        assert!(tm(false).rows().iter().all(|r| !r.2), "disabled: every row greyed");
    }

    #[test]
    fn one_model_has_no_submenu() {
        let one = TrayModels::new(vec![("a".into(), "A".into())], Some("A".into()), true);
        assert!(!one.shown() && one.rows().is_empty());
        assert!(one.pick(Some("A")).is_err());
    }

    #[test]
    fn at_most_max_models() {
        let many = (0..150).map(|i| (format!("m{i}"), format!("k{i}"))).collect();
        assert_eq!(TrayModels::new(many, None, true).items.len(), MAX_MODELS);
    }

    #[test]
    fn a_pick_is_checked_against_the_list_now() {
        assert_eq!(tm(true).pick(Some("C")), Ok("C".into()));
        assert_eq!(tm(true).pick(Some("B")), Err("already current"));
        assert_eq!(tm(true).pick(Some("Z")), Err("no longer offered"));
        assert_eq!(tm(true).pick(None), Err("not in the menu that was shown"));
        assert_eq!(tm(false).pick(Some("C")), Err("submenu hidden/disabled now"));
    }
}
