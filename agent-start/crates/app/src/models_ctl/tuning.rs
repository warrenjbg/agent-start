//! Per-row context, vision, and Strata sampling tuning picks, pick settlement after shelf reloads, and Check fit
//! orchestration for [`ModelsCtl`].

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use agent_start_core::fit_answer::Shown;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_sampling::{self, Values};

use crate::fit_ctl;
use crate::picker_ctl::{Sampling, ShelfRow};

use super::ModelsCtl;

impl ModelsCtl {
    pub fn ctx_picks(&self) -> &HashMap<String, Option<i64>> {
        &self.ctx_picks
    }

    pub fn vision_picks(&self) -> &HashMap<String, bool> {
        &self.vision_picks
    }

    /// The context menu of a row opens: what it lists, and the one that is picked or set now.
    pub fn open_context(&mut self, id: &str) {
        self.ctx_row = id.to_string();
    }

    pub fn context_menu(&self) -> (Vec<Option<i64>>, usize) {
        let row = self.shelf().and_then(|(s, _)| s.iter().find(|s| s.id == self.ctx_row));
        let Some(row) = row else { return (Vec::new(), 0) };
        let now = self.ctx_picks.get(&row.id).copied().unwrap_or(row.ctx_now);
        (row.ctx.clone(), row.ctx.iter().position(|c| *c == now).unwrap_or(0))
    }

    /// A context of that menu: kept for the row until Use (or Restart) puts it in place.
    pub fn pick_context(&mut self, i: usize) {
        let row = self.shelf().and_then(|(s, _)| s.iter().find(|s| s.id == self.ctx_row));
        let Some((id, pick, now)) = row.and_then(|r| Some((r.id.clone(), *r.ctx.get(i)?, r.ctx_now))) else { return };
        self.note.clear();
        if pick == now {
            self.ctx_picks.remove(&id);
        } else {
            self.ctx_picks.insert(id, pick);
        }
        self.dirty.set(true);
    }

    /// Pictures for a row: kept until Use (or Restart) puts the picked state in place.
    pub fn pick_vision(&mut self, id: &str, on: bool) {
        let row = self.shelf().and_then(|(s, _)| s.iter().find(|r| r.id == id));
        let Some((id, now)) = row.filter(|r| r.vision_possible).map(|r| (r.id.clone(), r.vision_on)) else { return };
        self.note.clear();
        if on == now {
            self.vision_picks.remove(&id);
        } else {
            self.vision_picks.insert(id, on);
        }
        self.dirty.set(true);
    }

    pub fn word_picks(&self) -> &HashMap<String, Values> {
        &self.word_picks
    }

    /// The row whose Tuning is open ("": none).
    pub fn tuning_row(&self) -> &str {
        &self.tuning_row
    }

    /// The Tuning button: its row's values unfold, or fold away again (what was set there waits for Use).
    pub fn toggle_tuning(&mut self, id: &str) {
        let open = self.tuning_row != id;
        self.tuning_row = if open { id.to_string() } else { String::new() };
        self.tuning_wrong.clear();
        self.dirty.set(true);
    }

    /// The open row: its values as they are, and as they are set in the list.
    fn tuned(&self) -> Option<(&ShelfRow, &Sampling, Values)> {
        let row = self.shelf()?.0.iter().find(|s| s.id == self.tuning_row)?;
        let s = row.sampling.as_ref()?;
        Some((row, s, self.word_picks.get(&row.id).copied().unwrap_or(s.now)))
    }

    /// Tuning's lines: (the setting, its value as typed, what is wrong with it). Value "": the model's own default.
    pub fn tuning_lines(&self) -> Vec<(&'static str, String, String)> {
        let Some((_, s, v)) = self.tuned() else { return Vec::new() };
        s.keys
            .iter()
            .enumerate()
            .map(|(line, i)| {
                let (text, wrong) = match self.tuning_wrong.get(&line) {
                    Some((t, e)) => (t.clone(), e.clone()),
                    None => (strata_sampling::text(v[*i]), String::new()),
                };
                (strata_sampling::KEYS[*i].label, text, wrong)
            })
            .collect()
    }

    /// ... and what each of them takes ("Above 0, up to 1").
    pub fn tuning_ranges(&self) -> Vec<String> {
        self.tuned().map_or_else(Vec::new, |(_, s, _)| s.keys.iter().map(|i| strata_sampling::range(*i)).collect())
    }

    /// What the model uses on each of Tuning's lines while nothing is set there ("": not known).
    pub fn tuning_defaults(&self) -> Vec<String> {
        let Some((_, s, v)) = self.tuned() else { return Vec::new() };
        let known = s.card.map(|c| c.shown(&v)).unwrap_or_default();
        s.keys.iter().map(|i| strata_sampling::text(known[*i])).collect()
    }

    /// Some line of Tuning has a value (one that is wrong counts): "Reset all to defaults" does something.
    pub fn tuning_set(&self) -> bool {
        !self.tuning_wrong.is_empty() || self.tuned().is_some_and(|(_, s, v)| s.keys.iter().any(|i| v[*i].is_some()))
    }

    /// The launcher's file has values of its own, and Tuning shows something else: going back to them is not the
    /// same as going back to the defaults.
    pub fn tuning_leaves_file(&self) -> bool {
        self.tuning_changed() && self.tuned().is_some_and(|(_, s, _)| s.keys.iter().any(|i| s.file[*i].is_some()))
    }

    /// What is wrong with a value typed for this row (None: every value shown is one it can start with).
    pub fn tuning_error(&self, id: &str) -> Option<&str> {
        self.tuning_wrong.values().next().filter(|_| self.tuning_row == id).map(|(_, e)| e.as_str())
    }

    /// Tuning shows something else than the launcher's file has.
    pub fn tuning_changed(&self) -> bool {
        !self.tuning_wrong.is_empty() || self.tuned().is_some_and(|(_, s, v)| v != s.file)
    }

    /// A value typed on a line: set when it is one Strata takes, else said under it (the value before stays).
    pub fn type_tuning(&mut self, line: usize, text: &str) {
        let Some((_, s, mut v)) = self.tuned() else { return };
        let Some(i) = s.keys.get(line).copied() else { return };
        match strata_sampling::parse(i, text) {
            Ok(n) => {
                v[i] = n;
                self.tuning_wrong.remove(&line);
                self.set_words(v);
            }
            Err(e) => {
                self.tuning_wrong.insert(line, (text.to_string(), e));
                self.dirty.set(true);
            }
        }
    }

    pub fn step_tuning(&mut self, line: usize, up: bool) {
        let Some((_, s, mut v)) = self.tuned() else { return };
        let Some(i) = s.keys.get(line).copied() else { return };
        let default = s.card.and_then(|c| c.shown(&v)[i]);
        v[i] = strata_sampling::step(i, v[i].or(default), up);
        self.tuning_wrong.remove(&line);
        self.set_words(v);
    }

    /// Back to what the launcher's file says.
    pub fn reset_tuning(&mut self) {
        if let Some(file) = self.tuned().map(|(_, s, _)| s.file) {
            self.tuning_wrong.clear();
            self.set_words(file);
        }
    }

    /// Every line back to the model's own default, whatever the launcher's file says.
    pub fn default_tuning(&mut self) {
        if let Some(v) = self.tuned().map(|(_, s, mut v)| {
            s.keys.iter().for_each(|i| v[*i] = None);
            v
        }) {
            self.tuning_wrong.clear();
            self.set_words(v);
        }
    }

    fn set_words(&mut self, v: Values) {
        let Some((id, now)) = self.tuned().map(|(r, s, _)| (r.id.clone(), s.now)) else { return };
        self.note.clear();
        if v == now {
            self.word_picks.remove(&id);
        } else {
            self.word_picks.insert(id, v);
        }
        self.dirty.set(true);
    }

    /// A list just read: a picked context or picture state that is in place now is done with, and so is one of a row
    /// that went; the same for sampling values. Tuning stays open on a row another of its launchers stands for now.
    pub(super) fn settle_picks(&mut self, engine: &str, rows: &[ShelfRow]) {
        let before: &[ShelfRow] = self.shelves.get(engine).map_or(&[], |(s, _)| s);
        self.ctx_picks.retain(|id, pick| match rows.iter().find(|r| r.id == *id) {
            Some(r) => r.ctx_now != *pick,
            None => !before.iter().any(|r| r.id == *id),
        });
        self.vision_picks.retain(|id, pick| match rows.iter().find(|r| r.id == *id) {
            Some(r) => r.vision_possible && r.vision_on != *pick,
            None => !before.iter().any(|r| r.id == *id),
        });
        self.word_picks.retain(|id, pick| match rows.iter().find(|r| r.id == *id) {
            Some(r) => r.sampling.as_ref().is_some_and(|s| s.now != *pick),
            None => !before.iter().any(|r| r.id == *id),
        });
        if before.iter().any(|r| r.id == self.tuning_row) && !rows.iter().any(|r| r.id == self.tuning_row) {
            let now = rows.iter().find(|r| r.folded.contains(&self.tuning_row));
            self.tuning_row = now.map(|r| r.id.clone()).unwrap_or_default();
            self.tuning_wrong.clear();
        }
    }

    /// An answer with what only the page knows in its Details: when it was given, and the pictures' file.
    pub(super) fn checked(&self, key: &fit_ctl::Key, answer: &Shown) -> Shown {
        let mut s = answer.clone();
        // said once, beside the time: the reason under the headline is about the model
        let before = s.note.contains(fit_ctl::BEFORE_START);
        s.note = s.note.lines().filter(|l| *l != fit_ctl::BEFORE_START).collect::<Vec<_>>().join("\n");
        let when = [self.fit_at.as_str(), if before { "before the engine started" } else { "" }];
        let when = when.iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(", ");
        if !when.is_empty() {
            s.details.push(("Checked".into(), when));
        }
        let row = self.shelf().and_then(|(rows, _)| rows.iter().find(|r| r.id == key.id));
        if let Some(file) = row.map(|r| r.projector.as_str()).filter(|p| key.vision && !p.is_empty()) {
            s.details.push(("Pictures".into(), file.to_string()));
        }
        s
    }

    /// What a row of the tab shown is set to now, as far as memory goes (None: no such row).
    pub(super) fn fit_key(&self, id: &str) -> Option<fit_ctl::Key> {
        let row = self.shelf()?.0.iter().find(|r| r.id == id)?;
        Some(fit_ctl::Key {
            engine: self.engine(),
            id: row.id.clone(),
            ctx: self.ctx_picks.get(id).copied().unwrap_or(row.ctx_now),
            vision: self.vision_picks.get(id).copied().unwrap_or(row.vision_on),
        })
    }

    /// Check fit on a row, with `cfg` (config.json as it is) and its picks not used yet. Never while an engine is
    /// on (`engine_on`), and one at a time.
    pub fn check_fit(&mut self, cfg: &PyValue, id: &str, engine_on: bool,
                     vram: Arc<std::sync::Mutex<Option<(Instant, f64, f64)>>>) {
        let Some(key) = self.fit_key(id).filter(|_| !engine_on && !self.fit.busy()) else { return };
        self.fit_at.clear();
        if self.shelf().is_some_and(|(rows, _)| rows.iter().any(|r| r.id == id && r.missing)) {
            // it cannot start: neither its settings nor its past runs say anything
            self.fit.start(key, Box::new(|_: &AtomicBool| Err("The model's files are missing".to_string())));
            self.dirty.set(true);
            return;
        }
        let engine = self.engine();
        let (ctx, vision) = (self.ctx_picks.get(id).copied(), self.vision_picks.get(id).copied());
        // the settings this row would start with, as a copy: nothing is saved
        let row_cfg = match crate::picker_ctl::shelf_write(cfg, engine, id, ctx, None, vision) {
            Some((write, _)) => {
                let mut c = cfg.clone();
                write(&mut c);
                Some(c)
            }
            None if self.is_current(id) => Some(crate::picker_ctl::cfg_for(cfg, engine)),
            None => None,
        };
        let configured = agent_start_core::basalt_launch::configured_program(&crate::picker_ctl::cfg_for(cfg, "basalt"));
        let work = match row_cfg {
            Some(cfg) => fit_ctl::work(fit_ctl::Ask { engine, cfg, configured, vram }),
            None => Box::new(|_: &AtomicBool| Err("This model cannot start with these settings".to_string())) as fit_ctl::Work,
        };
        self.fit.start(key, work);
        self.dirty.set(true);
    }

    pub fn cancel_fit(&mut self) {
        self.fit.cancel();
        self.dirty.set(true);
    }

    /// The page's timer: what the workers answered, and an engine that is on, starting or stopping (`on`): Check fit
    /// waits, and a planner's answer goes. True: draw again. One call, so the page is borrowed once.
    pub fn tick(&mut self, on: bool) -> bool {
        let polled = self.poll();
        self.fit.engine(on) || polled
    }
}
