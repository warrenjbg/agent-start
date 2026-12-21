//! Whole-PC search, found-launcher vetting, GPU-fit measurement polling, and llama.cpp build/model row rebuilding
//! for [`PickerCtl`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use agent_start_core::engines::llama_fit::{self, Largest};
use agent_start_core::launcher_bat::LauncherInfo;
use agent_start_core::llama_finder::{self, Build};
use agent_start_core::llama_models;
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_system::launchers;

use super::shelf::llama_rows;
use super::{Pick, PickerCtl, Row, Twins, fit_label};

/// The whole-PC Strata search on its worker: the installs found (trust-checked), each launcher vetted again and
/// read (best launcher first within an install, installs newest first).
pub(super) fn strata_search(stop: &Arc<AtomicBool>) -> Vec<LauncherInfo> {
    use agent_start_system::strata_finder::{self, Search};
    let mut out = Vec::new();
    for f in strata_finder::find_strata(&Search::whole_pc(), stop) {
        let best = strata_finder::best_launcher(&f);
        let mut paths = f.launchers.clone();
        paths.sort_by_key(|p| *p != best);
        for p in &paths {
            if stop.load(Ordering::SeqCst) {
                return out; // the window was closed
            }
            out.extend(strata_finder::vet_launcher(p).ok());
        }
    }
    out
}

impl PickerCtl {
    /// "Search this PC" (llama.cpp): llama_finder's bounded, read-only walk on a worker thread (8 s at most; the
    /// models folder first). poll() takes its answer.
    pub fn start_search(&mut self) {
        if self.engine_id == "strata" {
            self.start_strata_search();
            return;
        }
        if self.engine_id != "llama_cpp" || self.search.is_some() {
            return;
        }
        let Some(search) = self.search_fn.clone() else { return };
        let folder = crate::settings_ctl::models_folder(&self.cfg.to_serde());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let st = stop.clone();
        let spawned = std::thread::Builder::new().name("llama-search".into()).spawn(move || {
            let _ = tx.send(search(folder, &st));
        });
        if spawned.is_ok() {
            self.search = Some((rx, stop));
            self.message = String::new(); // the list (or the Search link) says it is looking
        }
    }

    /// "Search this PC" (Strata): strata_finder's bounded, read-only walk on a worker thread (8 s at most).
    fn start_strata_search(&mut self) {
        if self.strata_job.is_some() {
            return;
        }
        let Some(search) = self.strata_search_fn.clone() else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let st = stop.clone();
        let spawned = std::thread::Builder::new().name("strata-search".into()).spawn(move || {
            let _ = tx.send(search(&st));
        });
        if spawned.is_ok() {
            self.strata_job = Some((rx, stop));
            self.message = String::new(); // the list (or the Search link) says it is looking
        }
    }

    fn poll_strata(&mut self) -> bool {
        let got = match &self.strata_job {
            Some((rx, _)) => match rx.try_recv() {
                Ok(found) => found,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Vec::new(),
            },
            None => return false,
        };
        self.strata_job = None;
        let listed: Vec<String> = self
            .rows
            .iter()
            .flat_map(|r| match &r.pick {
                Pick::Strata { info, twins, .. } => {
                    let mut v = twins.folded.clone();
                    v.push(ntpath::normcase(&info.bat_path));
                    v
                }
                Pick::Llama { .. } | Pick::Basalt { .. } => Vec::new(),
            })
            .collect();
        let json = self.cfg.to_serde();
        let mut added = 0;
        for info in got {
            if listed.contains(&ntpath::normcase(&info.bat_path)) {
                continue; // already offered from the install in use
            }
            let file = info.config_path.as_deref().and_then(launchers::run_config_tuning);
            let controls = model_menu::strata_controls(&json, info.config_path.as_deref(), file.as_ref());
            let label = format!("{}  ·  {}  · found in {}", info.model_name, info.file_name(),
                                ntpath::basename(&info.strata_dir));
            self.rows.push(Row { label, current: false,
                                 pick: Pick::Strata { info: Box::new(info), file, controls, found: true,
                                                       twins: Twins::default(), sampling: None } });
            added += 1;
        }
        // a found row is never chosen for the user: nothing is used until they click it (and then Use this model)
        self.message = if added == 0 {
            "No Strata install was found on this PC · set one up in Settings (Launcher)".into()
        } else {
            format!("Found {added} Strata launcher{} on this PC · click one to see what it would start",
                    if added == 1 { "" } else { "s" })
        };
        true
    }

    /// The chosen row is a launcher the search found (nobody picked it): it must be checked again before use.
    pub fn needs_vet(&self) -> bool {
        self.chosen.is_some_and(|i| matches!(self.rows[i].pick, Pick::Strata { found: true, .. }))
    }

    /// Use this model on a found launcher (main._ask_adopt_found / _found_vetted): only while the engine is off,
    /// then the search's checks again on a worker (strata_finder.vet_launcher; the files may have changed since the
    /// search, and reading owners can be slow). poll() takes the answer; a pass sets take_ready_apply().
    pub fn start_vet(&mut self, engine_idle: bool) {
        let Some(i) = self.chosen.filter(|_| self.needs_vet() && self.vet_job.is_none()) else { return };
        if !engine_idle {
            self.message = "Turn Strata off first: a launcher found on this PC is set up only while it is off".into();
            return;
        }
        let Pick::Strata { info, .. } = &self.rows[i].pick else { return };
        let (path, vet) = (info.bat_path.clone(), self.vet_fn.clone());
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("strata-vet".into()).spawn(move || {
            let _ = tx.send(vet(&path));
        });
        if spawned.is_ok() {
            self.vet_job = Some((rx, i));
            self.message = format!("Checking {} again…", info.file_name());
        }
    }

    fn poll_vet(&mut self) -> bool {
        let got = match &self.vet_job {
            Some((rx, _)) => match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Err("the launcher could not be checked".into()),
            },
            None => return false,
        };
        let Some((_, row)) = self.vet_job.take() else { return false };
        if self.chosen != Some(row) {
            return true; // another row was chosen meanwhile: nothing is applied
        }
        match got {
            Ok(fresh) => {
                if let Pick::Strata { info, .. } = &mut self.rows[row].pick {
                    **info = fresh;
                }
                self.ready_apply = true;
            }
            Err(e) => self.message = format!("Strata not set up: {e}"),
        }
        true
    }

    /// A found launcher passed the second check: apply it now (once).
    pub fn take_ready_apply(&mut self) -> bool {
        std::mem::take(&mut self.ready_apply)
    }

    /// The window was closed: a search still running is told to stop, and its answer is not waited for.
    pub fn stop_search(&mut self) {
        if let Some((_, stop)) = self.search.take() {
            stop.store(true, Ordering::SeqCst);
            self.message.clear();
        }
        if let Some((_, stop)) = self.strata_job.take() {
            stop.store(true, Ordering::SeqCst);
            self.message.clear();
        }
    }

    /// The search's or the fit check's answer, once: true when the view changed.
    pub fn poll(&mut self) -> bool {
        let fit = self.poll_fit();
        let strata = self.poll_strata();
        let vet = self.poll_vet();
        self.poll_search() || fit || strata || vet
    }

    fn poll_fit(&mut self) -> bool {
        let got = match &self.fit_job {
            Some((rx, _, _)) => match rx.try_recv() {
                Ok(ans) => ans,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Largest::Failed,
            },
            None => return false,
        };
        let Some((_, row, prev)) = self.fit_job.take() else { return false };
        if self.chosen != Some(row) {
            return true; // another model was chosen meanwhile: the answer is for a launch no longer shown
        }
        self.message = llama_fit::largest_text(got);
        match got {
            Largest::Ok(n) => {
                let label = fit_label(n);
                self.ctx.retain(|(l, _)| !l.ends_with("(fits the GPU)"));
                let at = match self.ctx.iter().position(|(_, c)| *c == Some(n)) {
                    Some(i) => {
                        self.ctx[i].0 = label;
                        i
                    }
                    None => {
                        self.ctx.push((label, Some(n)));
                        self.ctx.len() - 1
                    }
                };
                self.ctx_index = at;
                self.fit_mark = Some(n);
            }
            Largest::Full => self.ctx_index = 0,
            _ => self.ctx_index = prev,
        }
        true
    }

    fn poll_search(&mut self) -> bool {
        let got = match &self.search {
            Some((rx, _)) => match rx.try_recv() {
                Ok(found) => Some(found),
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => None,
            },
            None => return false,
        };
        self.search = None;
        let found = got.unwrap_or_default();
        self.message = llama_finder::summary(&found.builds, found.models.len());
        self.found = Some(found);
        // the build in use stays chosen when the search found it; else the best one
        let prog = llama_models::configured_program(&self.cfg).map(|p| ntpath::normcase(&p));
        self.build_index = self
            .builds()
            .iter()
            .position(|b| prog.as_deref() == Some(ntpath::normcase(&b.program).as_str()))
            .unwrap_or(0);
        self.rebuild_llama_rows();
        true
    }

    pub(super) fn builds(&self) -> &[Build] {
        self.found.as_ref().map_or(&[], |f| f.builds.as_slice())
    }

    /// The program the llama.cpp rows start: the build chosen among those found, else the configured one.
    pub(super) fn chosen_program(&self) -> Option<String> {
        self.builds().get(self.build_index).map(|b| b.program.clone())
    }

    /// The models folder's models and those the search found, each file once.
    fn all_models(&self) -> Vec<llama_models::Model> {
        let mut out = self.folder_models.clone();
        for m in self.found.iter().flat_map(|f| &f.models) {
            if !out.iter().any(|o| ntpath::normcase(&o.path) == ntpath::normcase(&m.path)) {
                out.push(m.clone());
            }
        }
        out.sort_by_key(|m| (m.name.to_lowercase(), m.size_bytes, m.path.to_lowercase()));
        out
    }

    fn rebuild_llama_rows(&mut self) {
        let keep = self.chosen.and_then(|i| self.rows.get(i)).map(|r| r.label.clone());
        let msg = std::mem::take(&mut self.message);
        self.rows = llama_rows(&self.cfg, &self.all_models(), self.chosen_program().as_deref());
        if self.found.as_ref().is_some_and(|f| !f.models.is_empty()) {
            self.source = "Models in the models folder and on this PC".into();
        }
        self.chosen = None;
        match keep.and_then(|k| self.rows.iter().position(|r| r.label == k)) {
            Some(i) => self.choose(i),
            None => self.choose_current(),
        }
        self.message = msg;
    }

    /// A build chosen in the Build list (llama.cpp, after a search).
    pub fn choose_build(&mut self, i: usize) {
        if i < self.builds().len() && i != self.build_index {
            self.build_index = i;
            self.rebuild_llama_rows();
            self.message.clear();
        }
    }
}
