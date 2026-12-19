//! The model picker: which engine, and which model / launcher it starts, with the context and vision choice for
//! that model. The Python app's model menu (app_workers._launcher_list, main.switch_model) and Settings' engine row
//! in one small window. Everything is decided here; the window only draws the view and forwards clicks. The result
//! is a [`ConfigWrite`] that engine_ctl applies to config.json (the Python app's format) and then reloads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use agent_start_core::basalt_launch as bl;
use agent_start_core::config_store;
use agent_start_core::engine_profiles;
use agent_start_core::engines::llama_fit::{self, Largest};
use agent_start_core::engines::backend_of;
use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::llama_finder::{self, Build};
use agent_start_core::llama_models::{self, LlamaLaunch};
use agent_start_core::model_menu::{self, Controls};
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_defaults::{Card, Table};
use agent_start_core::strata_sampling::{self, Values};
use agent_start_core::strata_tuning::{self, Tuning};
use agent_start_system::launchers;
use agent_start_system::llama_finder::{Found, Search};

use crate::engine_ctl::ConfigWrite;

/// (id, name) of the engines the Rust app runs (engines.choices()).
pub const ENGINES: [(&str, &str); 3] = [("strata", "Strata"), ("llama_cpp", "llama.cpp"), ("basalt", "Basalt")];

enum Pick {
    /// `found`: a launcher the whole-PC search found by itself (nobody picked it): vetted again before it is used
    /// `sampling`: how it picks its words (None: its run config was not read)
    Strata { info: Box<LauncherInfo>, file: Option<Tuning>, controls: Option<Controls>, found: bool, twins: Twins,
             sampling: Option<Box<Sampling>> },
    Llama { launch: LlamaLaunch },
    /// Basalt: basalt.exe and its whole argument list for this pack (the flags Settings set are kept)
    /// `vision`: its pictures can be set (the pack has a vision part, or it is not known, or pictures are on)
    Basalt { program: String, args: Vec<String>, vision: bool },
}

/// A run config's sampling values: the file's own, and those a start uses (the user's choice over them).
#[derive(Debug, Clone, PartialEq)]
pub struct Sampling {
    pub file: Values,
    pub now: Values,
    /// the ones its model takes (indices of strata_sampling::KEYS)
    pub keys: Vec<usize>,
    /// what its Strata uses for the values nobody set (None: not known)
    pub card: Option<Card>,
}

/// The launcher a row's choices are kept for: it, its run config's own context / vision, its own sampling values.
type Main = (LauncherInfo, Option<Tuning>, Values);

/// The other launchers of a Strata row: those that differ only in what can be set here (the context, the sampling
/// values) are one row with it: its choices do what each of them does.
#[derive(Default)]
struct Twins {
    /// the launchers folded into this row (normcased paths)
    folded: Vec<String>,
    /// the one of them every choice is kept for, when it is not the row's own (the row is the launcher in use then):
    /// a context picked here is still there once another model was used
    main: Option<Box<Main>>,
}

struct Row {
    label: String,
    current: bool,
    pick: Pick,
}

/// What the window shows.
pub struct PickerView {
    pub engine_index: i32,
    pub source: String,
    pub rows: Vec<(String, bool)>,
    /// beside each row's name: what tells two launchers of one model apart ("512K context"; "" for none)
    pub hints: Vec<String>,
    pub chosen: i32,
    pub ctx_labels: Vec<String>,
    pub ctx_index: i32,
    pub vision_possible: bool,
    pub vision_on: bool,
    pub vision_label: String,
    pub message: String,
    pub can_apply: bool,
    /// the chosen row is the model in use and its context / vision are unchanged (the button is a status then);
    /// `current_changed`: it is the model in use with other settings (the button restarts it with them)
    pub current_same: bool,
    pub current_changed: bool,
    /// llama.cpp: the builds the search found (empty: no Build choice shown) and the one chosen
    pub builds: Vec<String>,
    pub build_index: i32,
    pub can_search: bool,
    pub searching: bool,
}

pub struct PickerCtl {
    cfg: PyValue,
    engine_id: String,
    source: String,
    rows: Vec<Row>,
    chosen: Option<usize>,
    ctx: Vec<(String, Option<i64>)>,
    ctx_index: usize,
    vision_possible: bool,
    vision_on: bool,
    vision_label: String,
    /// the sampling values the chosen Strata row starts with
    sampling: Values,
    projector: Option<String>,
    pub message: String,
    /// another engine chosen while this one runs: the question "turn it off and switch?" waits for Apply
    pub engine_ask: Option<usize>,
    /// the models folder's models (llama.cpp), before any search
    folder_models: Vec<llama_models::Model>,
    /// what the whole-PC search found, and the build chosen among its builds
    found: Option<Found>,
    build_index: usize,
    search: Option<(mpsc::Receiver<Found>, Arc<AtomicBool>)>,
    /// llama.cpp: where "Largest that fits the GPU" sits in the context list, why it cannot run now (shown in its
    /// label), the context the check found for the chosen row, and a check under way (its row; the index before)
    fit_entry: Option<usize>,
    fit_reason: Option<String>,
    fit_mark: Option<i64>,
    fit_job: Option<(mpsc::Receiver<Largest>, usize, usize)>,
    /// test seams: the reason, the check and the search (the real ones read the PC, run llama-fit-params.exe and
    /// walk the disk; until load() sets them nothing is measured or searched)
    fit_reason_of: FitReasonFn,
    fit_run: FitRunFn,
    search_fn: Option<SearchFn>,
    /// Strata: the whole-PC search for installs (strata_finder; its answer: the launchers it found, vetted) and the
    /// check run again on a found launcher right before it is used
    strata_job: Option<(mpsc::Receiver<Vec<LauncherInfo>>, Arc<AtomicBool>)>,
    strata_search_fn: Option<StrataSearchFn>,
    vet_fn: VetFn,
    /// the check of a found launcher running on a worker (its row), and a vetted launcher waiting to be applied
    vet_job: Option<(mpsc::Receiver<Result<LauncherInfo, String>>, usize)>,
    ready_apply: bool,
}

type StrataSearchFn = Arc<dyn Fn(&Arc<AtomicBool>) -> Vec<LauncherInfo> + Send + Sync>;
type VetFn = Arc<dyn Fn(&str) -> Result<LauncherInfo, String> + Send + Sync>;

type SearchFn = Arc<dyn Fn(String, &Arc<AtomicBool>) -> Found + Send + Sync>;

type FitReasonFn = Arc<dyn Fn(&PyValue) -> Option<String> + Send + Sync>;
type FitRunFn = Arc<dyn Fn(&PyValue) -> Largest + Send + Sync>;

impl Drop for PickerCtl {
    /// A search still running is told to stop (the window was closed or opened again).
    fn drop(&mut self) {
        if let Some((_, stop)) = &self.search {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some((_, stop)) = &self.strata_job {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

/// The whole-PC Strata search on its worker: the installs found (trust-checked), each launcher vetted again and
/// read (best launcher first within an install, installs newest first).
fn strata_search(stop: &Arc<AtomicBool>) -> Vec<LauncherInfo> {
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

fn is_dir(p: &str) -> bool {
    std::path::Path::new(p).is_dir()
}

fn exists(p: &str) -> bool {
    std::path::Path::new(p).is_file()
}

/// "131,072 tokens (custom)"
fn custom_label(tokens: i64) -> String {
    format!("{} tokens (custom)", agent_start_core::text_util::thousands(tokens))
}

/// "26,112 tokens (fits the GPU)": the context the fit check found
fn fit_label(tokens: i64) -> String {
    format!("{} tokens (fits the GPU)", agent_start_core::text_util::thousands(tokens))
}

impl PickerCtl {
    /// Read config.json and list what the engine in it can start (launcher files are parsed, never run).
    pub fn load(cfg_path: &std::path::Path) -> Self {
        let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
        let mut me = Self::from_cfg(cfg, &|c| list_rows(c));
        me.fit_reason_of = Arc::new(agent_start_system::fit_run::largest_reason);
        me.fit_run = Arc::new(agent_start_system::fit_run::largest);
        me.search_fn = Some(Arc::new(|folder: String, stop: &Arc<AtomicBool>| {
            agent_start_system::llama_finder::find_all(&Search::whole_pc(vec![folder]), stop)
        }));
        me.strata_search_fn = Some(Arc::new(strata_search));
        me.vet_fn = Arc::new(agent_start_system::strata_finder::vet_launcher);
        me.choose_current(); // the fit entry's label with the real reason
        if me.engine_id == "llama_cpp" {
            me.folder_models = launchers::list_models(&crate::settings_ctl::models_folder(&me.cfg.to_serde()));
        }
        // llama.cpp not set up yet, or nothing in the models folder: look on the whole PC at once
        if me.engine_id == "llama_cpp"
            && (me.rows.is_empty() || llama_models::configured_program(&me.cfg).is_none())
        {
            me.start_search();
        }
        // Strata with no launcher to offer (not set up yet): look for an install on the whole PC at once, as the
        // Python app does at its first start (main._maybe_find_strata)
        if me.engine_id == "strata" && me.rows.is_empty() {
            me.start_search();
        }
        me
    }

    fn from_cfg(cfg: PyValue, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>)) -> Self {
        let engine_id = backend_of(&cfg.to_serde());
        let (source, rows) = rows_of(&cfg);
        let mut me = Self {
            cfg,
            engine_id,
            source,
            rows,
            chosen: None,
            ctx: Vec::new(),
            ctx_index: 0,
            vision_possible: false,
            vision_on: false,
            vision_label: String::new(),
            sampling: Values::default(),
            projector: None,
            message: String::new(),
            engine_ask: None,
            folder_models: Vec::new(),
            found: None,
            build_index: 0,
            search: None,
            fit_entry: None,
            fit_reason: None,
            fit_mark: None,
            fit_job: None,
            // until load() sets the real ones: nothing is measured
            fit_reason_of: Arc::new(|_| Some("not available".into())),
            fit_run: Arc::new(|_| Largest::Failed),
            search_fn: None,
            strata_job: None,
            strata_search_fn: None,
            vet_fn: Arc::new(|_| Err("not checked".into())),
            vet_job: None,
            ready_apply: false,
        };
        me.choose_current();
        me
    }

    fn choose_current(&mut self) {
        let cur = self.rows.iter().position(|r| r.current).unwrap_or(0);
        if !self.rows.is_empty() {
            self.choose(cur);
        }
    }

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

    fn builds(&self) -> &[Build] {
        self.found.as_ref().map_or(&[], |f| f.builds.as_slice())
    }

    /// The program the llama.cpp rows start: the build chosen among those found, else the configured one.
    fn chosen_program(&self) -> Option<String> {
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

    pub fn view(&self) -> PickerView {
        let engine_index = ENGINES.iter().position(|(id, _)| *id == self.engine_id).unwrap_or(0) as i32;
        let empty = self.rows.is_empty();
        PickerView {
            engine_index,
            source: self.source.clone(),
            rows: self.rows.iter().map(|r| (r.label.clone(), r.current)).collect(),
            hints: row_hints(&self.rows),
            chosen: self.chosen.map_or(-1, |c| c as i32),
            ctx_labels: self.ctx.iter().map(|(l, _)| l.clone()).collect(),
            ctx_index: self.ctx_index as i32,
            vision_possible: self.vision_possible,
            vision_on: self.vision_on,
            vision_label: self.vision_label.clone(),
            message: if empty && self.message.is_empty() { self.empty_text() } else { self.message.clone() },
            can_apply: self.fit_job.is_none() && self.vet_job.is_none() && self.write().is_some(),
            current_same: self.chosen_current() && self.write().is_none(),
            current_changed: self.chosen_current() && self.write().is_some(),
            builds: llama_finder::unique_build_labels(self.builds()),
            build_index: self.build_index as i32,
            can_search: self.engine_id == "llama_cpp" || self.engine_id == "strata",
            searching: self.search.is_some() || self.strata_job.is_some(),
        }
    }

    /// Each row's fit-badge source (its run config, or its .gguf and arguments), in row order.
    pub fn row_sources(&self) -> Vec<Option<crate::fit_read::Source>> {
        use crate::fit_read::Source;
        self.rows
            .iter()
            .map(|r| match &r.pick {
                Pick::Strata { info, .. } => info.config_path.clone().map(Source::Strata),
                Pick::Llama { launch } => llama_models::last_model(&launch.args)
                    .filter(|m| agent_start_core::ntpath::isabs(m))
                    .map(|model| Source::Llama { model, args: launch.args.clone() }),
                Pick::Basalt { .. } => None,
            })
            .collect()
    }

    fn chosen_current(&self) -> bool {
        self.chosen.and_then(|c| self.rows.get(c)).is_some_and(|r| r.current)
    }

    fn empty_text(&self) -> String {
        match self.engine_id.as_str() {
            "llama_cpp" if self.found.is_some() => "No .gguf model was found · download one in Models…".into(),
            "llama_cpp" => "No .gguf model in this folder · search this PC, or download one in Models…".into(),
            "basalt" if bl::configured_program(&self.cfg).is_none() => {
                "Choose basalt.exe in Settings (Engine) first".into()
            }
            "basalt" => "No .basalt pack in this folder · choose the packs folder in Settings (Engine)".into(),
            _ => "No run-*.bat launcher found · set Strata up in the Python app first".into(),
        }
    }

    /// One row chosen: its context / vision controls.
    pub fn choose(&mut self, i: usize) {
        if i >= self.rows.len() {
            return;
        }
        self.chosen = Some(i);
        self.message.clear();
        self.vet_job = None; // a check for another row is dropped
        self.ready_apply = false;
        self.ctx.clear();
        self.ctx_index = 0;
        self.vision_possible = false;
        self.vision_on = false;
        self.vision_label.clear();
        self.sampling = match &self.rows[i].pick {
            Pick::Strata { sampling: Some(s), .. } => s.now,
            _ => Values::default(),
        };
        self.projector = None;
        self.fit_entry = None;
        self.fit_reason = None;
        self.fit_mark = None;
        self.fit_job = None; // an answer for another row is dropped
        match &self.rows[i].pick {
            Pick::Strata { controls: Some(c), .. } => {
                self.ctx = c.context_choices.iter().map(|(l, n)| (l.clone(), Some(*n))).collect();
                if c.context.is_none() {
                    // a run config without a context: it stays so until one is picked
                    self.ctx.insert(0, (strata_tuning::context_label(None), None));
                }
                self.ctx_index = self.ctx.iter().position(|(_, n)| *n == c.context).unwrap_or(0);
                self.vision_possible = c.vision_possible;
                self.vision_on = c.vision;
                self.vision_label = "Pictures (vision)".into();
            }
            Pick::Strata { controls: None, .. } | Pick::Llama { .. } | Pick::Basalt { .. } => {}
        }
        if let Pick::Strata { info, found: true, .. } = &self.rows[i].pick {
            // found by the search, not picked by the user (main._ask_adopt_found): say what Use this model starts
            let exe = info.argv.first().cloned().unwrap_or_else(|| "?".into());
            let mut m = format!("Found on this PC in {} · Use this model starts {exe} as {} says",
                                info.strata_dir, info.file_name());
            let warn = agent_start_core::strata_trust::exposed_warning("Strata", info);
            if !warn.is_empty() {
                m = format!("{m} · {warn}");
            }
            self.message = m;
        }
        match &self.rows[i].pick {
            // Speculative decoding stays in Settings; Basalt's context and pictures are handled here.
            Pick::Strata { .. } => {}
            Pick::Basalt { args, vision, .. } => {
                let (ctx, ctx_index) = bl::context_choices(args);
                self.ctx = ctx;
                self.ctx_index = ctx_index;
                self.vision_possible = *vision;
                self.vision_on = bl::vision_of(args).is_some();
                self.vision_label = "Pictures (vision)".into();
            }
            Pick::Llama { launch } => {
                self.ctx = llama_models::CONTEXT_CHOICES.iter().map(|(l, n)| (l.to_string(), *n)).collect();
                // "Largest that fits the GPU" second, as in Python's Settings (its reason in the label when it
                // cannot run for this launch)
                let mut trial = self.cfg.clone();
                llama_models::apply_launch(&mut trial, launch);
                self.fit_reason = (self.fit_reason_of)(&trial);
                let entry = match &self.fit_reason {
                    Some(r) => format!("{} · {r}", llama_fit::FIT_LARGEST_LABEL),
                    None => llama_fit::FIT_LARGEST_LABEL.to_string(),
                };
                self.ctx.insert(1, (entry, None));
                self.fit_entry = Some(1);
                let cur = llama_models::context_of(&launch.args);
                let base = ntpath::dirname(&launch.program);
                self.fit_mark = llama_models::fit_of(&self.cfg, &launch.models, &launch.args, &base);
                if let Some(n) = cur {
                    let label = if self.fit_mark == Some(n) { fit_label(n) } else { custom_label(n) };
                    match self.ctx.iter().position(|(_, c)| *c == Some(n)) {
                        Some(i) if self.fit_mark == Some(n) => self.ctx[i].0 = label,
                        Some(_) => {}
                        None => self.ctx.push((label, Some(n))),
                    }
                }
                self.ctx_index = self.ctx.iter().position(|(_, n)| *n == cur).unwrap_or(0);
                let (projector, possible, on) = llama_vision(&launch.args);
                self.projector = projector;
                self.vision_possible = possible;
                self.vision_on = on;
                self.vision_label = match &self.projector {
                    Some(p) => format!("Pictures · {}", ntpath::splitext(&ntpath::basename(p)).0),
                    None => String::new(),
                };
            }
        }
    }

    /// A context entry picked. "Largest that fits the GPU" starts the measurement (two runs of llama-fit-params
    /// on a worker thread; poll() takes the answer) unless it cannot run now: then the entry before stays and the
    /// reason is shown. `engine_on`: never while the engine runs (its own video memory would be counted).
    pub fn set_context(&mut self, i: usize, engine_on: bool) {
        if i >= self.ctx.len() {
            return;
        }
        if Some(i) != self.fit_entry {
            self.ctx_index = i;
            self.fit_job = None;
            self.message.clear();
            return;
        }
        // the tool runs only beside the program the user set up (config.json), never beside a build the search
        // found and nobody chose and saved yet
        let unsaved = self.chosen_program().is_some_and(|p| {
            llama_models::configured_program(&self.cfg).is_none_or(|c| ntpath::normcase(&c) != ntpath::normcase(&p))
        });
        let why = if engine_on {
            Some(format!("turn {} off first", self.engine_name()))
        } else if unsaved {
            Some("use this build first (Use this model), then measure".into())
        } else {
            self.fit_reason.clone()
        };
        if let Some(why) = why {
            self.message = format!("{}: {why}", llama_fit::FIT_LARGEST_LABEL);
            return; // ctx_index unchanged: the window shows the entry before again
        }
        let (Some(row), Some(Pick::Llama { launch })) = (self.chosen, self.chosen.map(|c| &self.rows[c].pick)) else {
            return;
        };
        if self.fit_job.is_some() {
            return;
        }
        let mut trial = self.cfg.clone();
        llama_models::apply_launch(&mut trial, launch);
        let (tx, rx) = mpsc::channel();
        let run = self.fit_run.clone();
        let spawned = std::thread::Builder::new().name("fit-largest".into()).spawn(move || {
            let _ = tx.send(run(&trial));
        });
        if spawned.is_ok() {
            self.fit_job = Some((rx, row, self.ctx_index));
            self.ctx_index = i;
            self.message = "Measuring the largest context that fits the GPU (a few seconds)…".into();
        }
    }

    fn engine_name(&self) -> &'static str {
        ENGINES.iter().find(|(id, _)| *id == self.engine_id).map_or("the engine", |(_, n)| *n)
    }

    pub fn set_vision(&mut self, on: bool) {
        self.vision_on = on && self.vision_possible;
        self.message.clear();
    }

    /// The change for config.json and the model's name, or None when the config already starts exactly that.
    pub fn write(&self) -> Option<(ConfigWrite, String)> {
        let row = &self.rows[self.chosen?];
        let ctx = self.ctx.get(self.ctx_index).and_then(|(_, n)| *n);
        let (write, same): (ConfigWrite, bool) = match &row.pick {
            Pick::Strata { info: base, file, controls, twins, sampling, .. } => {
                let vis = self.vision_on;
                let want = self.sampling;
                let changed = controls.as_ref().is_some_and(|c| c.context != ctx || c.vision != vis)
                    || sampling.as_ref().is_some_and(|s| s.now != want);
                let (info, file, words) = match &twins.main {
                    Some(m) if changed => (Box::new(m.0.clone()), m.1, Some(m.2)),
                    _ => (base.clone(), *file, sampling.as_ref().map(|s| s.file)),
                };
                let tuned = controls.is_some();
                let target = info.clone();
                let write: ConfigWrite = Arc::new(move |c: &mut PyValue| {
                    model_menu::apply_strata(c, &info, tuned.then_some((file.as_ref(), ctx, Some(vis))));
                    if let Some((own, path)) = words.as_ref().zip(info.config_path.as_deref()) {
                        model_menu::store_sampling(c, path, own, &want);
                    }
                });
                // StrataEngine.same_launch: the same launcher, and the same stored context / vision choice
                let mut trial = self.cfg.clone();
                write(&mut trial);
                let (now, after) = (self.cfg.to_serde(), trial.to_serde());
                let path = target.config_path.as_deref();
                let same = now.as_object().is_some_and(|m| launcher_bat::same_launch(m, &target))
                    && strata_tuning::stored(&now, path) == strata_tuning::stored(&after, path);
                (write, same)
            }
            Pick::Llama { launch } => {
                let mut args = llama_models::with_context(&launch.args, ctx);
                if self.vision_possible {
                    let named = llama_models::vision_of(&args);
                    if self.vision_on != named.is_some() {
                        if self.vision_on {
                            args = llama_models::with_vision(&args, self.projector.as_deref());
                        } else {
                            args = llama_models::with_vision(&args, None);
                        }
                    }
                }
                let mut models = launch.models.clone();
                if let Some(n) = self.fit_mark.filter(|n| ctx == Some(*n)) {
                    // the measured context is remembered for this model (llama_models fit_context)
                    llama_models::mark_fit(&self.cfg, &mut models, &args, &ntpath::dirname(&launch.program), n);
                }
                let info = LlamaLaunch { program: launch.program.clone(), args, models };
                let same = llama_models::same_launch(&self.cfg, &info);
                (Arc::new(move |c: &mut PyValue| llama_models::apply_launch(c, &info)), same)
            }
            Pick::Basalt { program, args, .. } => {
                let mut args = args.clone();
                if ctx != bl::context_of(&args) {
                    args = bl::with_context(&args, ctx);
                }
                if self.vision_on != bl::vision_of(&args).is_some() {
                    args = bl::with_vision(&args, self.vision_on);
                }
                let program = program.clone();
                let same = bl::same_launch(&self.cfg, &program, &args);
                (Arc::new(move |c: &mut PyValue| bl::apply_launch(c, &program, &args)), same)
            }
        };
        if same {
            return None;
        }
        let write = match self.left_behind() {
            Some(keep) if !row.current => Arc::new(move |c: &mut PyValue| {
                keep(c);
                write(c);
            }),
            _ => write,
        };
        let name = match &row.pick {
            Pick::Strata { info, .. } => info.model_name.clone(),
            Pick::Llama { launch } => launch.model_name(),
            Pick::Basalt { args, .. } => bl::pack_of(args).map(|p| bl::pack_label(&p)).unwrap_or_default(),
        };
        Some((write, name))
    }

    /// The launcher in use is folded into a row that another launcher stands for once it is not in use any more: its
    /// context, vision and sampling values are kept for that one, so the model comes back as it was left.
    fn left_behind(&self) -> Option<ConfigWrite> {
        let row = self.rows.iter().find(|r| r.current)?;
        let Pick::Strata { controls: Some(now), twins: Twins { main: Some(main), .. }, sampling, .. } = &row.pick
        else {
            return None;
        };
        let (path, file, ctx, vision) = (main.0.config_path.clone()?, main.1, now.context, now.vision);
        let (own, words) = (main.2, sampling.as_ref().map(|s| s.now));
        Some(Arc::new(move |c: &mut PyValue| {
            model_menu::store(c, &path, file.as_ref(), ctx, Some(vision));
            if let Some(words) = &words {
                model_menu::store_sampling(c, &path, &own, words);
            }
        }))
    }

    /// The engine switch (engine_profiles.switch_own): this engine's launch settings and its own ready wait are
    /// parked, the other's come back.
    pub fn engine_write(&self, new_id: &str) -> Option<ConfigWrite> {
        if new_id == self.engine_id || !ENGINES.iter().any(|(id, _)| *id == new_id) {
            return None;
        }
        let (old, new) = (self.engine_id.clone(), new_id.to_string());
        Some(Arc::new(move |c: &mut PyValue| {
            *c = engine_profiles::switch_own(c, &old, &new, Some(&config_store::defaults()));
        }))
    }
}

/// The tray's "Switch model" list: (label, key) per model the picker offers (no search), and the current one's key.
/// The key is the label without its "  ✓" (picker labels are unique within one list).
pub fn tray_list(cfg_path: &std::path::Path) -> (Vec<(String, String)>, Option<String>) {
    let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
    tray_items(&list_rows(&cfg).1)
}

/// Where a row's size comes from when the folder view does not know it (read on a worker).
#[derive(Debug, Clone, PartialEq)]
pub enum SizeOf {
    /// a Strata run config: the pack and .gguf files it names
    RunConfig(String),
    File(String),
}

/// One model an engine can start, for the Models page.
#[derive(Debug, Clone, PartialEq)]
pub struct ShelfRow {
    /// the model file's (Strata: the launcher's) path, normcased: what [`shelf_write`] takes (two packs in different
    /// folders can have one name)
    pub id: String,
    pub name: String,
    /// Strata: the launcher's file name
    pub detail: String,
    pub hint: String,
    /// the model this engine is set to (in use, or parked while another engine is)
    pub current: bool,
    pub size_of: Option<SizeOf>,
    /// Strata: a model file its run config names is not there / at least one is
    pub missing: bool,
    pub left: bool,
    /// the drive its model files are on ("E:"; "": unknown)
    pub drive: String,
    /// Strata: the launchers folded into this row, and the sampling values it starts with, in words
    pub folded: Vec<String>,
    pub note: String,
    /// the contexts to choose from (None: the engine decides; empty: not chosen here), and the one it starts with
    pub ctx: Vec<Option<i64>>,
    pub ctx_now: Option<i64>,
    /// Whether this row's model can read pictures, and whether they are on now.
    pub vision_possible: bool,
    pub vision_on: bool,
    /// llama.cpp: the file name of the projector its pictures use ("": none, or another engine)
    pub projector: String,
    /// Strata: its sampling values (None: not set here)
    pub sampling: Option<Sampling>,
}

/// config.json as it would be with `engine` in use: that engine's parked launch settings come back
/// (engine_profiles::switch_own). Unchanged when it is the one in use.
pub fn cfg_for(cfg: &PyValue, engine: &str) -> PyValue {
    let old = backend_of(&cfg.to_serde());
    if old == engine {
        return cfg.clone();
    }
    engine_profiles::switch_own(cfg, &old, engine, Some(&config_store::defaults()))
}

/// The models `engine` can start, whichever engine is in use, and whether that engine is set up at all.
pub fn shelf(cfg: &PyValue, engine: &str) -> (Vec<ShelfRow>, bool) {
    let there = cfg_for(cfg, engine);
    let ready = match engine {
        "basalt" => bl::configured_program(&there).is_some(),
        "llama_cpp" => llama_models::configured_program(&there).is_some(),
        _ => !model_menu::strata_folders(&there).is_empty(),
    };
    (shelf_rows(&all_rows(&there).1), ready)
}

/// A row's id, its quiet detail, and where its size comes from. None: it names no model file.
fn shelf_id(pick: &Pick) -> Option<(String, String, Option<SizeOf>)> {
    use agent_start_core::ntpath::normcase;
    // as the folder view names its files: every link resolved
    let real = |p: &str| agent_start_system::model_files::realpath(p).unwrap_or_else(|| p.to_string());
    Some(match pick {
        Pick::Strata { info, .. } => {
            (normcase(&info.bat_path), info.bat_name(), info.config_path.clone().map(SizeOf::RunConfig))
        }
        Pick::Llama { launch } => {
            let p = real(&llama_models::last_model(&launch.args)?);
            (normcase(&p), String::new(), Some(SizeOf::File(p)))
        }
        Pick::Basalt { args, .. } => {
            let p = real(&bl::pack_of(args)?);
            (normcase(&p), String::new(), Some(SizeOf::File(p)))
        }
    })
}

/// The projector a llama.cpp launch can use, and the picture state derived from its arguments and model folder.
fn llama_vision(args: &[String]) -> (Option<String>, bool, bool) {
    let model = llama_models::last_model(args).unwrap_or_default();
    let named = llama_models::vision_of(args);
    let files = launchers::vision_files(model.trim_matches('"'));
    let projector = named.clone().or_else(|| llama_models::projector_for(model.trim_matches('"'), &files));
    let possible = projector.is_some();
    let on = named.is_some();
    (projector, possible, on)
}

fn shelf_rows(rows: &[Row]) -> Vec<ShelfRow> {
    let hints = row_hints(rows);
    rows.iter()
        .zip(hints)
        .filter_map(|(r, hint)| {
            let key = tray_key(&r.label);
            let name = key.split_once(" · ").map_or(key.as_str(), |p| p.0).trim().to_string();
            let (id, detail, size_of) = shelf_id(&r.pick)?;
            let there = match &size_of {
                Some(SizeOf::RunConfig(c)) => launchers::strata_model_there(c),
                _ => None,
            };
            let (missing, left) = there.unwrap_or_default();
            let drive = match &size_of {
                Some(SizeOf::RunConfig(c)) => launchers::strata_model_files(c).and_then(|f| f.into_iter().next()),
                Some(SizeOf::File(p)) => Some(p.clone()),
                None => None,
            };
            let drive = drive.map(|p| agent_start_core::model_sort::drive(&p)).unwrap_or_default();
            let (mut folded, mut note, mut ctx, mut ctx_now) = (Vec::new(), String::new(), Vec::new(), None);
            let (mut vision_possible, mut vision_on, mut projector) = (false, false, String::new());
            let (mut hint, mut words) = (hint, None);
            match &r.pick {
                Pick::Strata { controls, twins, sampling, .. } => {
                    folded = twins.folded.clone();
                    note = sampling.as_ref().map(|s| strata_sampling::summary(&s.now)).unwrap_or_default();
                    words = sampling.as_deref().cloned();
                    if let Some(c) = controls {
                        ctx = c.context_choices.iter().map(|(_, n)| Some(*n)).collect();
                        ctx_now = c.context;
                        vision_possible = c.vision_possible;
                        vision_on = c.vision;
                        if ctx_now.is_none() {
                            ctx.insert(0, None);
                        }
                        hint = c.context.map(model_menu::context_short).unwrap_or(hint);
                    }
                }
                Pick::Llama { launch } => {
                    ctx = llama_models::CONTEXT_CHOICES.iter().map(|(_, n)| *n).collect();
                    ctx_now = llama_models::context_of(&launch.args);
                    let (file, possible, on) = llama_vision(&launch.args);
                    projector = file.map(|p| ntpath::basename(&p)).unwrap_or_default();
                    vision_possible = possible;
                    vision_on = on;
                    if !ctx.contains(&ctx_now) {
                        ctx.push(ctx_now);
                        ctx.sort();
                    }
                }
                Pick::Basalt { args, vision, .. } => {
                    let (choices, index) = bl::context_choices(args);
                    ctx_now = choices[index].1;
                    ctx = choices.into_iter().map(|(_, tokens)| tokens).collect();
                    vision_possible = *vision;
                    vision_on = bl::vision_of(args).is_some();
                }
            }
            Some(ShelfRow { id, name, detail, hint, current: r.current, size_of, missing, left, drive, folded, note,
                            ctx, ctx_now, vision_possible, vision_on, projector, sampling: words })
        })
        .collect()
}

/// The config change that starts the model `id` of `engine`'s shelf, and its name: the picker's own write, after
/// the engine switch when another engine is in use. `ctx`, `words`, `vision`: the context, sampling values and
/// pictures picked for it (None: as they are set). None when the model is no longer listed, has no such context,
/// cannot take the picked picture setting, or is in use just so.
pub fn shelf_write(cfg: &PyValue, engine: &str, id: &str, ctx: Option<Option<i64>>, words: Option<Values>,
                   vision: Option<bool>) -> Option<(ConfigWrite, String)> {
    shelf_write_from(cfg, engine, id, ctx, words, vision, &|c| list_rows(c))
}

/// Settings names another launcher (`bat`): what the one in use is left with is kept for its row, as a pick in the
/// lists does ([`PickerCtl::left_behind`]). None: nothing to keep, or `bat` is in that same row: the user named that
/// very launcher, so its own values count.
pub fn leaving(cfg: &PyValue, bat: &str) -> Option<ConfigWrite> {
    leaving_from(cfg, bat, &|c| list_rows(c))
}

fn leaving_from(cfg: &PyValue, bat: &str, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>)) -> Option<ConfigWrite> {
    let p = PickerCtl::from_cfg(cfg.clone(), rows_of);
    let Pick::Strata { info, twins, .. } = &p.rows.iter().find(|r| r.current)?.pick else { return None };
    let bat = ntpath::normcase(bat);
    if ntpath::normcase(&info.bat_path) == bat || twins.folded.contains(&bat) {
        return None;
    }
    p.left_behind()
}

fn shelf_write_from(cfg: &PyValue, engine: &str, id: &str, ctx: Option<Option<i64>>, words: Option<Values>,
                    vision: Option<bool>, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>)) -> Option<(ConfigWrite, String)> {
    let mut p = PickerCtl::from_cfg(cfg_for(cfg, engine), rows_of);
    let is = |r: &Row| {
        shelf_id(&r.pick).is_some_and(|(x, ..)| x == id)
            || matches!(&r.pick, Pick::Strata { twins, .. } if twins.folded.iter().any(|f| f == id))
    };
    let i = p.rows.iter().position(|r| is(r) && !files_gone(r))?;
    p.choose(i);
    if let Some(on) = vision {
        if !p.vision_possible {
            return None;
        }
        p.vision_on = on;
    }
    if let Some(want) = ctx {
        let fit = p.fit_entry; // an entry without tokens of its own
        p.ctx_index = p.ctx.iter().enumerate().position(|(i, (_, n))| Some(i) != fit && *n == want)?;
    }
    if let Some(words) = words {
        p.sampling = words;
    }
    if backend_of(&cfg.to_serde()) == engine {
        return p.write();
    }
    let key = tray_key(&p.rows[i].label);
    let name = key.split_once(" · ").map_or(key.as_str(), |k| k.0).trim().to_string();
    let model = p.write().map(|(w, _)| w); // None: the model that engine was parked with
    let engine = engine.to_string();
    Some((
        Arc::new(move |c: &mut PyValue| {
            *c = cfg_for(c, &engine);
            if let Some(w) = &model {
                w(c);
            }
        }),
        name,
    ))
}

/// For each row: Strata's twins (one model, two launchers) told apart by their run config's context or file name;
/// llama.cpp's labels are unique already (nothing).
fn row_hints(rows: &[Row]) -> Vec<String> {
    let keys: Vec<(String, String, Option<i64>)> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| match &r.pick {
            Pick::Strata { info, file, .. } => {
                (info.model_name.clone(), info.file_name(), file.as_ref().and_then(|t| t.context))
            }
            Pick::Llama { .. } | Pick::Basalt { .. } => (format!("\u{0}{i}"), String::new(), None),
        })
        .collect();
    model_menu::twin_hints(&keys)
}

fn tray_key(label: &str) -> String {
    label.trim_end_matches('✓').trim_end().to_string()
}

fn tray_items(rows: &[Row]) -> (Vec<(String, String)>, Option<String>) {
    let items: Vec<(String, String)> = rows.iter().map(|r| (tray_key(&r.label), tray_key(&r.label))).collect();
    let cur = rows.iter().find(|r| r.current).map(|r| tray_key(&r.label));
    (items, cur)
}

/// A tray pick: the config change for the model `key`, chosen as the picker chooses it (its stored context and
/// vision choice kept). None when the model is no longer listed or already the one configured.
pub fn tray_write(cfg_path: &std::path::Path, key: &str) -> Option<(ConfigWrite, String)> {
    let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
    tray_write_from(PickerCtl::from_cfg(cfg, &|c| list_rows(c)), key)
}

fn tray_write_from(mut p: PickerCtl, key: &str) -> Option<(ConfigWrite, String)> {
    let i = p.rows.iter().position(|r| tray_key(&r.label) == key)?;
    p.choose(i);
    p.write()
}

/// llama.cpp: one row per model. A program without a model yet (set in Settings, or a build the search found)
/// gets each model's first set-up (`-m <model> --port 9931 --alias <name>`), as Python's not-configured branch
/// does. `build`: the program chosen among the builds found, in place of the configured one; None keeps it.
fn llama_rows(cfg: &PyValue, models: &[llama_models::Model], build: Option<&str>) -> Vec<Row> {
    let cmd = llama_models::launch_cmd(cfg);
    let configured = llama_models::configured_program(cfg);
    let Some(program) = build.map(str::to_string).or_else(|| configured.clone()) else { return Vec::new() };
    let unset = configured.is_none() || llama_models::last_model(&cmd[1..]).is_none();
    if unset {
        let base = ntpath::dirname(&program);
        return llama_models::unique_labels(models)
            .into_iter()
            .zip(models)
            .map(|(label, m)| {
                let (args, snap) = llama_models::first_setup(cfg, &m.path, llama_models::DEFAULT_PORT, &base);
                let launch = LlamaLaunch { program: program.clone(), args, models: snap };
                Row { label, current: false, pick: Pick::Llama { launch } }
            })
            .collect();
    }
    llama_models::switch_choices(cfg, models, &is_dir, &exists)
        .into_iter()
        .map(|(label, mut launch, current)| {
            launch.program = program.clone(); // the same arguments with the build chosen
            Row { label, current, pick: Pick::Llama { launch } }
        })
        .collect()
}

/// Basalt: one row per pack in the folder, plus the pack in use when it lives elsewhere. A pack gets the
/// configured arguments with the pack swapped (the flags Settings set stay), or a first set-up when no pack is set
/// yet. No basalt.exe set: no rows (Settings first). Pictures are off for another pack that cannot read them: Basalt
/// would refuse to start.
fn basalt_rows(cfg: &PyValue, packs: &[String]) -> Vec<Row> {
    let Some(program) = bl::configured_program(cfg) else { return Vec::new() };
    let args = bl::configured_args(cfg);
    let cur = bl::pack_of(&args).map(|p| ntpath::normcase(&p));
    let mut list: Vec<String> = packs.to_vec();
    if let Some(p) = bl::pack_of(&args).filter(|p| !list.iter().any(|l| ntpath::normcase(l) == ntpath::normcase(p))) {
        list.insert(0, p);
    }
    list.into_iter()
        .map(|pack| {
            let current = cur.as_deref() == Some(ntpath::normcase(&pack).as_str());
            let no_vision = launchers::basalt_has_vision(&pack) == Some(false);
            let args = match (&cur, current) {
                (_, true) => args.clone(),
                (Some(_), false) if no_vision => bl::with_vision(&bl::with_pack(&args, &pack), false),
                (Some(_), false) => bl::with_pack(&args, &pack),
                (None, _) => bl::first_setup(&pack, bl::DEFAULT_PORT),
            };
            let label = format!("{}{}", bl::pack_label(&pack), if current { "  ✓" } else { "" });
            // on for a pack that cannot (set elsewhere): the switch stays, to turn them off
            let vision = !no_vision || bl::vision_of(&args).is_some();
            Row { label, current, pick: Pick::Basalt { program: program.clone(), args, vision } }
        })
        .collect()
}

/// The models to choose from: a Strata launcher whose model files are gone is left out (the Models page still shows
/// it), unless it is the one in use.
fn list_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let (source, mut rows) = all_rows(cfg);
    rows.retain(|r| r.current || !files_gone(r));
    (source, rows)
}

/// A Strata launcher whose run config names a model file that is not there: it cannot start.
fn files_gone(r: &Row) -> bool {
    match &r.pick {
        Pick::Strata { info, .. } => {
            info.config_path.as_deref().and_then(launchers::strata_model_there).is_some_and(|(missing, _)| missing)
        }
        _ => false,
    }
}

/// The rows for the engine in `cfg`, and where they come from.
fn all_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let json = cfg.to_serde();
    if backend_of(&json) == "basalt" {
        let folder = crate::settings_ctl::basalt_folder(&json);
        let packs = if folder.is_empty() { Vec::new() } else { launchers::list_basalt_packs(&folder) };
        let shown = agent_start_core::ui_text::mid_path(&folder, 22);
        let source = if folder.is_empty() { String::new() } else { format!("Packs in {shown}") };
        return (source, basalt_rows(cfg, &packs));
    }
    if backend_of(&json) == "llama_cpp" {
        let folder = crate::settings_ctl::models_folder(&json);
        let models = launchers::list_models(&folder);
        // the path cut in the middle: its last folder is the part that tells folders apart
        let shown = agent_start_core::ui_text::mid_path(&folder, 22);
        return (format!("Models in {shown}"), llama_rows(cfg, &models, None));
    }
    let paths = launchers::list_launchers(cfg);
    let mut read: Vec<(String, Option<(String, String)>)> = Vec::new();
    let mut infos: Vec<(String, LauncherInfo)> = Vec::new();
    for p in &paths {
        match launchers::read_launcher(p) {
            Ok(info) => {
                read.push((p.clone(), Some((info.model_name.clone(), info.file_name()))));
                infos.push((p.clone(), info));
            }
            Err(_) => read.push((p.clone(), None)), // not a usable launcher: not offered (as in Python)
        }
    }
    let cur_map = match &json {
        serde_json::Value::Object(m) => launcher_bat::configured_bat(m),
        _ => None,
    };
    let rows = model_menu::launcher_labels(&read, cur_map.as_deref())
        .into_iter()
        .filter_map(|(label, path)| {
            let info = infos.iter().find(|(p, _)| *p == path)?.1.clone();
            let run = info.config_path.as_deref().and_then(launchers::run_config);
            Some((label, info, run))
        })
        .collect();
    // each install's table once: most launchers share one
    let tables = std::cell::RefCell::new(std::collections::HashMap::<String, Option<Table>>::new());
    let card = |info: &LauncherInfo, run: &PyValue| {
        let mut tables = tables.borrow_mut();
        let table = tables
            .entry(ntpath::normcase(&info.strata_dir))
            .or_insert_with(|| launchers::strata_defaults(&info.strata_dir));
        table.as_ref()?.card(run)
    };
    let rows = strata_rows(&json, rows, &launchers::real_folder, &card);
    let folders = model_menu::strata_folders(cfg);
    let each = if folders.len() > 1 { 16 } else { 22 };
    let folders = folders.iter().map(|f| agent_start_core::ui_text::mid_path(f, each)).collect::<Vec<_>>().join(" · ");
    (if folders.is_empty() { String::new() } else { format!("Launchers in {folders}") }, rows)
}

/// Two launchers that run the same program the same way, but for the run config they name. `real`: where a folder
/// really is, so one that goes through a link (terminal\current) is the same as one that names the folder itself.
fn same_program(a: &LauncherInfo, b: &LauncherInfo, real: &dyn Fn(&str) -> String) -> bool {
    if (&a.model_name, a.port, &a.host) != (&b.model_name, b.port, &b.host) || a.argv.len() != b.argv.len() {
        return false;
    }
    let same = |a: &str, b: &str| a == b || ntpath::normcase(&real(a)) == ntpath::normcase(&real(b));
    let is_cfg = |i: &LauncherInfo, arg: &str| {
        i.config_path.as_deref().is_some_and(|c| ntpath::normcase(c) == ntpath::normcase(arg))
    };
    // of a file only its folder is followed: a python.exe that is a link itself belongs to its own venv
    let same_arg = |x: &str, y: &str| {
        x == y
            || (is_cfg(a, x) && is_cfg(b, y))
            || (ntpath::isabs(x) && ntpath::isabs(y)
                && ntpath::normcase(&ntpath::basename(x)) == ntpath::normcase(&ntpath::basename(y))
                && same(&ntpath::dirname(x), &ntpath::dirname(y)))
    };
    same(&a.cwd, &b.cwd) && same(&a.strata_dir, &b.strata_dir)
        && a.argv.iter().zip(&b.argv).all(|(x, y)| same_arg(x, y))
}

/// Strata's rows from its launchers (label, launcher, run config). Launchers that differ only in their context are
/// one row: the one in use, else the one with the largest context; its context choices include every one of theirs.
/// `card`: the sampling defaults a launcher's Strata has for its run config.
fn strata_rows(json: &serde_json::Value, read: Vec<(String, LauncherInfo, Option<PyValue>)>,
               real: &dyn Fn(&str) -> String,
               card: &dyn Fn(&LauncherInfo, &PyValue) -> Option<Card>) -> Vec<Row> {
    let twin = |i: usize, j: usize| {
        let (a, b) = (&read[i], &read[j]);
        same_program(&a.1, &b.1, real)
            && a.2.as_ref().zip(b.2.as_ref()).is_some_and(|(x, y)| strata_tuning::same_but_tuning(x, y))
    };
    let tuning: Vec<Option<Tuning>> = read.iter().map(|r| strata_tuning::tuning_of(r.2.as_ref())).collect();
    let context = |i: usize| tuning[i].and_then(|t| t.context);
    let sampling = |i: usize| {
        tuning[i]?;
        let run = read[i].2.as_ref()?;
        let file = strata_sampling::of_file(run);
        let choice = strata_tuning::stored(json, read[i].1.config_path.as_deref()).sampling;
        let arch = match run.get("arch") {
            Some(PyValue::Str(a)) => a.as_str(),
            _ => "",
        };
        Some(Sampling { file, now: strata_sampling::effective(&file, &choice), keys: strata_sampling::keys_for(arch),
                        card: card(&read[i].1, run) })
    };
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..read.len() {
        match groups.iter_mut().find(|g| twin(g[0], i)) {
            Some(g) => g.push(i),
            None => groups.push(vec![i]),
        }
    }
    groups
        .iter()
        .map(|g| {
            let main = g.iter().copied().reduce(|a, b| if context(b) > context(a) { b } else { a }).unwrap_or(g[0]);
            let row = g.iter().copied().find(|i| read[*i].0.ends_with('✓')).unwrap_or(main);
            // choices are kept by run config: one that shares it needs no other launcher to keep them for
            let config = |i: usize| read[i].1.config_path.as_deref().map(ntpath::normcase);
            let main = if config(row) == config(main) { row } else { main };
            let (label, info, _) = &read[row];
            let file = tuning[row];
            let mut controls = model_menu::strata_controls(json, info.config_path.as_deref(), file.as_ref());
            if let Some(c) = &mut controls {
                for n in g.iter().filter_map(|i| context(*i)) {
                    if !c.context_choices.iter().any(|(_, x)| *x == n) {
                        c.context_choices.push((strata_tuning::context_label(Some(n)), n));
                    }
                }
                c.context_choices.sort_by_key(|c| c.1);
            }
            let twins = Twins {
                folded: g.iter().filter(|i| **i != row).map(|i| ntpath::normcase(&read[*i].1.bat_path)).collect(),
                main: (main != row)
                    .then(|| Box::new((read[main].1.clone(), tuning[main], sampling(main).map(|s| s.file)
                        .unwrap_or_default()))),
            };
            Row { label: label.clone(), current: label.ends_with('✓'),
                  pick: Pick::Strata { info: Box::new(info.clone()), file, controls, found: false, twins,
                                      sampling: sampling(row).map(Box::new) } }
        })
        .collect()
}

/// [`shelf`] and [`shelf_write`] for Basalt with the pack in use alone, for the other modules' tests: no folder is
/// looked up, so the real data folder is never asked for.
#[cfg(test)]
pub(crate) mod test_basalt {
    use super::*;

    pub(crate) fn shelf(cfg: &PyValue) -> Vec<ShelfRow> {
        shelf_rows(&basalt_rows(&cfg_for(cfg, "basalt"), &[]))
    }

    pub(crate) fn write_context(cfg: &PyValue, id: &str, tokens: i64) -> Option<ConfigWrite> {
        let rows_of = |c: &PyValue| (String::new(), basalt_rows(c, &[]));
        shelf_write_from(cfg, "basalt", id, Some(Some(tokens)), None, None, &rows_of).map(|(write, _)| write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;

    fn llama_cfg() -> PyValue {
        loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe", "-m", "C:\\M\\a.gguf",
                  "--port", "9931", "-c", "8192"], "port": 9931, "endpoint_url": "http://127.0.0.1:9931/v1"}"#)
            .unwrap()
    }

    fn fake_rows(cfg: &PyValue) -> (String, Vec<Row>) {
        let models = ["a", "b"]
            .map(|n| llama_models::Model {
                path: format!(r"C:\M\{n}.gguf"),
                name: n.into(),
                size_bytes: 4 << 30,
                folder: r"C:\M".into(),
            })
            .to_vec();
        let rows = llama_models::switch_choices(cfg, &models, &|_| false, &|_| false)
            .into_iter()
            .map(|(label, launch, current)| Row { label, current, pick: Pick::Llama { launch } })
            .collect();
        ("test".into(), rows)
    }

    fn no_card(_: &LauncherInfo, _: &PyValue) -> Option<Card> {
        None
    }

    /// Each row's defaults come from its own launcher's Strata, for its own run config.
    #[test]
    fn a_row_has_its_own_stratas_defaults() {
        let text = include_str!("../../../../tests/fixtures/strata_defaults/http_api_0.1.83.txt");
        let table = agent_start_core::strata_defaults::parse(text).unwrap();
        let read = [("a", r"C:\New", "on"), ("b", r"C:\New", "off"), ("c", r"C:\Old", "on")].map(|(n, dir, thinking)| {
            let mut info = found_info(r"C:\S", &format!("run-{n}.bat"));
            (info.strata_dir, info.config_path) = (dir.into(), Some(format!(r"C:\S\{n}.json")));
            let run = format!(r#"{{"args": ["--pack", "{n}", "--max-context", "8192"], "thinking": "{thinking}"}}"#);
            (n.to_string(), info, loads(&run).ok())
        });
        let card = |i: &LauncherInfo, run: &PyValue| if i.strata_dir == r"C:\New" { table.card(run) } else { None };
        let rows = strata_rows(&serde_json::json!({}), read.to_vec(), &str::to_string, &card);
        let temperature = shelf_rows(&rows).iter()
            .map(|r| r.sampling.as_ref().unwrap().card.map(|c| c.shown(&Values::default())[0]))
            .collect::<Vec<_>>();
        assert_eq!(temperature, [Some(Some(1.0)), Some(Some(0.7)), None]);
    }

    const BEXE: &str = r"D:\B\bin\basalt.exe";

    fn basalt_cfg(args: &[String]) -> PyValue {
        let mut cmd = vec![BEXE.to_string()];
        cmd.extend(args.iter().cloned());
        loads(&format!(r#"{{"backend": "basalt", "launch_cmd": {}, "port": 8090, "ready_timeout_s": 180}}"#,
                       serde_json::to_string(&cmd).unwrap())).unwrap()
    }

    fn basalt_packs(cfg: &PyValue) -> (String, Vec<Row>) {
        ("test".into(), basalt_rows(cfg, &[r"D:\M\a.basalt".into(), r"D:\M\b.basalt".into()]))
    }

    #[test]
    fn basalt_lists_packs_and_keeps_the_flags_on_a_switch() {
        assert!(ENGINES.contains(&("basalt", "Basalt")));
        let tuned = bl::with_vision(&bl::with_context(&bl::first_setup(r"D:\M\a.basalt", 8090), Some(65536)), true);
        let cfg = basalt_cfg(&tuned);
        let mut p = PickerCtl::from_cfg(cfg.clone(), &basalt_packs);
        let v = p.view();
        assert_eq!(v.rows, [("a  ✓".to_string(), true), ("b".to_string(), false)]);
        assert_eq!(v.chosen, 0);
        assert!(v.current_same && !v.can_apply, "the pack in use, unchanged: nothing to write");
        assert!(!v.ctx_labels.is_empty() && v.vision_possible, "Basalt's controls are in the switcher");
        p.choose(1);
        let (write, name) = p.write().expect("another pack");
        assert_eq!(name, "b");
        let mut out = cfg.clone();
        write(&mut out);
        let args = bl::configured_args(&out);
        assert_eq!(bl::pack_of(&args).as_deref(), Some(r"D:\M\b.basalt"));
        assert_eq!(bl::context_of(&args), Some(65536), "Settings' flags go with the pack");
        assert_eq!(bl::vision_of(&args).as_deref(), Some("dynamic"));
        assert_eq!(out.get("model_name"), Some(&PyValue::Str("b".into())));
        assert_eq!(out.get("ready_timeout_s"), Some(&PyValue::Int("1200".into())));
    }

    #[test]
    fn basalt_shelf_rows_expose_picture_state() {
        let pack = r"D:\M\a.basalt";
        let off = basalt_cfg(&bl::first_setup(pack, 8090));
        let rows = shelf_rows(&basalt_packs(&off).1);
        assert!(rows[0].vision_possible);
        assert!(!rows[0].vision_on);
        let on = basalt_cfg(&bl::with_vision(&bl::first_setup(pack, 8090), true));
        let rows = shelf_rows(&basalt_packs(&on).1);
        assert!(rows[0].vision_possible);
        assert!(rows[0].vision_on);
    }

    #[test]
    fn a_basalt_pack_without_vision_never_starts_with_pictures() {
        let tmp = std::env::temp_dir().join(format!("agentstart-pack-vision-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let pack = |name: &str, section: &str| {
            let mut h = b"BASALTMF".to_vec();
            h.extend([3u8, 0, 0, 0, 1, 0, 0, 0]);
            h.resize(64, 0);
            h.extend(section.as_bytes());
            h.resize(64 + 72, 0);
            h.push(1);
            h.resize(64 + 128, 0);
            std::fs::write(tmp.join(name), h).unwrap();
            tmp.join(name).to_string_lossy().into_owned()
        };
        let (eyes, blind) = (pack("eyes.basalt", "vision/mmproj"), pack("blind.basalt", "meta"));
        let rows_of = |c: &PyValue| ("test".into(), basalt_rows(c, &[eyes.clone(), blind.clone()]));
        let on = bl::with_vision(&bl::first_setup(&eyes, 8090), true);
        let cfg = basalt_cfg(&on);
        let s = shelf_rows(&rows_of(&cfg).1);
        assert!(s[0].vision_possible && s[0].vision_on && !s[1].vision_possible && !s[1].vision_on, "{s:?}");
        // the switch from one to the other takes --vision out, and nothing else
        let (write, _) = shelf_write_from(&cfg, "basalt", &s[1].id, None, None, None, &rows_of).unwrap();
        let mut out = cfg.clone();
        write(&mut out);
        assert_eq!(bl::configured_args(&out), bl::with_pack(&bl::with_vision(&on, false), &blind));
        let s = shelf_rows(&rows_of(&out).1);
        assert!(s[1].current && !s[1].vision_possible, "{s:?}");
        assert!(shelf_write_from(&out, "basalt", &s[1].id, None, None, Some(true), &rows_of).is_none());
        // on for the pack in use all the same: what is set is shown, and can be turned off
        let cfg = basalt_cfg(&bl::with_vision(&bl::first_setup(&blind, 8090), true));
        let s = shelf_rows(&rows_of(&cfg).1);
        assert!(s[1].current && s[1].vision_possible && s[1].vision_on, "{s:?}");
        let (write, _) = shelf_write_from(&cfg, "basalt", &s[1].id, None, None, Some(false), &rows_of).unwrap();
        let mut out = cfg.clone();
        write(&mut out);
        assert!(!shelf_rows(&rows_of(&out).1)[1].vision_possible, "then there is nothing left to set");
        // Settings' switch says why instead
        let mut c = crate::settings_ctl::SettingsCtl::load(&out, &PyValue::Dict(vec![]), String::new(),
                                                           Default::default());
        assert!(c.set_vision(true, &|_| Ok(())).is_none(), "nothing is written");
        assert!(c.message.contains("cannot read pictures"), "{}", c.message);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn basalt_shelf_write_applies_context_and_picture_picks() {
        let pack = r"D:\M\a.basalt";
        let base = bl::with_context(&bl::first_setup(pack, 8090), Some(65536));
        let cfg = basalt_cfg(&base);
        let packs = basalt_packs;
        let id = ntpath::normcase(pack);
        let (write, _) = shelf_write_from(&cfg, "basalt", &id, Some(Some(262144)), None, Some(true), &packs)
            .expect("context and pictures changed");
        let mut out = cfg.clone();
        write(&mut out);
        let written = bl::configured_args(&out);
        assert_eq!(bl::context_of(&written), Some(262144));
        assert_eq!(bl::vision_of(&written).as_deref(), Some("dynamic"));
        assert!(shelf_write_from(&out, "basalt", &id, Some(Some(262144)), None, Some(true), &packs).is_none(),
                "both picks are in place");

        let on = basalt_cfg(&written);
        let (write, _) = shelf_write_from(&on, "basalt", &id, None, None, Some(false), &packs)
            .expect("pictures turned off");
        let mut off = on.clone();
        write(&mut off);
        assert_eq!(bl::vision_of(&bl::configured_args(&off)), None);
    }

    #[test]
    fn basalt_context_is_shown_and_writes_only_the_picked_size() {
        let pack = r"D:\M\a.basalt";
        let args = bl::with_context(&bl::first_setup(pack, 8090), Some(262144));
        let cfg = basalt_cfg(&args);
        let mut p = PickerCtl::from_cfg(cfg.clone(), &basalt_packs);
        let v = p.view();
        assert_eq!(v.ctx_labels.get(v.ctx_index as usize).map(String::as_str), Some("256K tokens"));
        let i = p.ctx.iter().position(|(_, n)| *n == Some(131072)).unwrap();
        p.set_context(i, false);
        let (write, _) = p.write().expect("context changed");
        let mut out = cfg.clone();
        write(&mut out);
        let written = bl::configured_args(&out);
        assert_eq!(bl::context_of(&written), Some(131072));
        assert_eq!(written, bl::with_context(&args, Some(131072)), "other arguments kept");

        let custom = bl::with_context(&bl::first_setup(pack, 8090), Some(100000));
        let p = PickerCtl::from_cfg(basalt_cfg(&custom), &basalt_packs);
        assert_eq!(p.ctx.get(p.ctx_index).map(|(_, n)| *n), Some(Some(100000)));
        assert!(p.view().ctx_labels[p.ctx_index as usize].ends_with("tokens (custom)"));
        assert!(p.write().is_none(), "a custom size already in place writes nothing");

        let missing = bl::with_context(&bl::first_setup(pack, 8090), None);
        let p = PickerCtl::from_cfg(basalt_cfg(&missing), &basalt_packs);
        assert_eq!(p.ctx.first().map(|(_, n)| *n), Some(None));
        assert_eq!(p.view().ctx_labels.first().map(String::as_str), Some("Basalt's default (8K tokens)"));
        assert!(p.write().is_none(), "a missing size already in place writes nothing");
    }

    #[test]
    fn basalt_pictures_toggle_writes_only_when_vision_changes() {
        let pack = r"D:\M\a.basalt";
        let base = bl::first_setup(pack, 8090);
        let mut p = PickerCtl::from_cfg(basalt_cfg(&base), &basalt_packs);
        assert!(p.view().vision_possible);
        assert!(!p.view().vision_on);
        p.set_vision(true);
        let (write, _) = p.write().expect("vision turned on");
        let mut out = basalt_cfg(&base);
        write(&mut out);
        let written = bl::configured_args(&out);
        assert_eq!(bl::vision_of(&written).as_deref(), Some("dynamic"));
        assert_eq!(written, bl::with_vision(&base, true), "other arguments kept");

        let dynamic = bl::with_vision(&base, true);
        let mut p = PickerCtl::from_cfg(basalt_cfg(&dynamic), &basalt_packs);
        assert!(p.view().vision_on);
        p.set_vision(false);
        let (write, _) = p.write().expect("vision turned off");
        let mut out = basalt_cfg(&dynamic);
        write(&mut out);
        let written = bl::configured_args(&out);
        assert_eq!(bl::vision_of(&written), None);
        assert_eq!(written, bl::with_vision(&dynamic, false), "other arguments kept");

        let mut cpu = base.clone();
        cpu.extend([bl::VISION_FLAG.to_string(), "cpu".to_string()]);
        let mut p = PickerCtl::from_cfg(basalt_cfg(&cpu), &basalt_packs);
        assert!(p.view().vision_on);
        assert!(p.write().is_none(), "an untouched custom mode writes nothing");
        p.choose(1);
        let (write, _) = p.write().expect("another pack");
        let mut out = basalt_cfg(&cpu);
        write(&mut out);
        let written = bl::configured_args(&out);
        assert_eq!(bl::vision_of(&written).as_deref(), Some("cpu"));
        assert_eq!(written, bl::with_pack(&cpu, r"D:\M\b.basalt"), "the custom mode and other arguments kept");
    }

    #[test]
    fn basalt_first_pack_and_a_pack_outside_the_folder() {
        // basalt.exe set, no pack yet: each pack gets the first set-up on 8090
        let p = PickerCtl::from_cfg(basalt_cfg(&[]), &basalt_packs);
        assert_eq!(p.view().rows.len(), 2);
        let mut out = basalt_cfg(&[]);
        p.write().expect("first set-up").0(&mut out);
        assert_eq!(bl::configured_args(&out), bl::first_setup(r"D:\M\a.basalt", 8090));
        // the pack in use lives elsewhere: still listed (first), marked
        let p = PickerCtl::from_cfg(basalt_cfg(&bl::first_setup(r"E:\X\nano.basalt", 8090)), &basalt_packs);
        assert_eq!(p.view().rows[0], ("nano  ✓".to_string(), true));
        assert_eq!(p.view().rows.len(), 3);
        // no basalt.exe: no rows, Settings first
        let none = loads(r#"{"backend": "basalt", "launch_cmd": []}"#).unwrap();
        let p = PickerCtl::from_cfg(none, &basalt_packs);
        assert!(p.view().rows.is_empty());
        assert!(p.view().message.contains("basalt.exe"));
    }

    #[test]
    fn switching_to_basalt_parks_strata_with_its_wait() {
        let strata = loads(r#"{"backend": "strata", "launch_cmd": ["C:\\py\\python.exe", "serve\\server.py"],
                              "port": 8080, "ready_timeout_s": 180}"#).unwrap();
        let p = PickerCtl::from_cfg(strata.clone(), &|_| (String::new(), Vec::new()));
        let mut out = strata.clone();
        p.engine_write("basalt").expect("a switch")(&mut out);
        assert_eq!(out.get("backend"), Some(&PyValue::Str("basalt".into())));
        let parked = out.get("engine_profiles").and_then(|t| t.get("strata")).unwrap();
        assert_eq!(parked.get("launch_cmd"), strata.get("launch_cmd"));
        assert_eq!(parked.get("ready_timeout_s"), Some(&PyValue::Int("180".into())));
    }

    /// Use on another engine's tab: the engine comes back from where it was parked and starts the model picked; the
    /// engine that was in use is parked whole.
    #[test]
    fn a_model_of_another_engine_is_written_with_its_engine() {
        let basalt = bl::first_setup(r"D:\m\A.basalt", bl::DEFAULT_PORT);
        let start = basalt_cfg(&basalt);
        let llama = cfg_for(&start, "llama_cpp");
        assert_eq!(backend_of(&llama.to_serde()), "llama_cpp");
        assert_eq!(cfg_for(&llama, "llama_cpp"), llama, "the engine in use: unchanged");
        let packs = |c: &PyValue| {
            (String::new(), basalt_rows(c, &[r"D:\m\A.basalt".to_string(), r"D:\m\B.basalt".to_string()]))
        };
        let (a, b) = (r"d:\m\a.basalt", r"d:\m\b.basalt");
        // another pack
        let (write, name) = shelf_write_from(&llama, "basalt", b, None, None, None, &packs).expect("a change");
        assert_eq!(name, "B");
        let mut c = llama.clone();
        write(&mut c);
        assert_eq!(backend_of(&c.to_serde()), "basalt");
        assert_eq!(bl::pack_of(&bl::configured_args(&c)).as_deref(), Some(r"D:\m\B.basalt"));
        assert_eq!(bl::configured_args(&c)[2..], basalt[2..], "the flags Settings set are kept");
        // the pack it was parked with: the engine switch alone
        let (write, _) = shelf_write_from(&llama, "basalt", a, None, None, None, &packs).expect("the engine changes");
        let mut c = llama.clone();
        write(&mut c);
        assert_eq!(bl::configured_args(&c), basalt);
        assert!(shelf_write_from(&llama, "basalt", "gone", None, None, None, &packs).is_none());
        // in use already: nothing to write; another pack of the same engine is the picker's own write
        assert!(shelf_write_from(&start, "basalt", a, None, None, None, &packs).is_none());
        assert!(shelf_write_from(&start, "basalt", b, None, None, None, &packs).is_some());
        // two packs of one name, the one in use listed first: the one clicked is the one written
        let twins = |c: &PyValue| (String::new(), basalt_rows(c, &[r"E:\new\A.basalt".to_string()]));
        for cfg in [&start, &llama] {
            let (write, _) = shelf_write_from(cfg, "basalt", r"e:\new\a.basalt", None, None, None, &twins)
                .expect("the other A");
            let mut c = cfg.clone();
            write(&mut c);
            assert_eq!(bl::pack_of(&bl::configured_args(&c)).as_deref(), Some(r"E:\new\A.basalt"));
        }
        let rows = shelf_rows(&packs(&start).1);
        assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.current)).collect::<Vec<_>>(), [("A", true), ("B", false)]);
    }

    #[test]
    fn current_model_is_chosen_and_unchanged_means_nothing_to_write() {
        let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let v = p.view();
        assert_eq!(v.rows.len(), 2);
        assert_eq!(v.chosen, 0);
        assert!(v.rows[0].1);
        assert_eq!(v.ctx_labels[v.ctx_index as usize], "8K tokens");
        assert!(p.write().is_none(), "the model in use, unchanged: nothing to save");
        assert!(v.current_same && !v.current_changed, "the button is a status: Current model · in use");
    }

    #[test]
    fn the_model_in_use_with_other_settings_can_restart_and_another_model_is_neither() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let i = p.ctx.iter().position(|(_, n)| *n == Some(32768)).unwrap();
        p.set_context(i, true);
        let v = p.view();
        assert!(!v.current_same && v.current_changed && v.can_apply, "Restart with these settings");
        p.choose(1);
        let v = p.view();
        assert!(!v.current_same && !v.current_changed && v.can_apply);
    }

    #[test]
    fn another_model_writes_its_launch_and_remembers_the_old() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        p.choose(1);
        // a never-configured model starts without the old model's context
        assert_eq!(p.view().ctx_index, 0);
        let (write, name) = p.write().expect("a change");
        assert_eq!(name, "b");
        let mut c = llama_cfg();
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(&cmd[1..3], ["-m", r"C:\M\b.gguf"]);
        assert!(cmd.contains(&"--alias".to_string()));
        let table = llama_models::table_of(&c);
        assert!(table.iter().any(|(k, e)| k == r"c:\m\a.gguf" && e.args == ["-c", "8192"]));
    }

    #[test]
    fn tray_list_and_pick_go_through_the_picker() {
        let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let (items, cur) = tray_items(&p.rows);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|(l, k)| !l.contains('✓') && l == k));
        assert_eq!(cur.as_deref(), Some(items[0].1.as_str()), "the model in use is current");
        let key = items[1].1.clone();
        let (write, name) = tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), &key).expect("a change");
        assert_eq!(name, "b");
        let mut c = llama_cfg();
        write(&mut c);
        assert_eq!(&llama_models::launch_cmd(&c)[1..3], ["-m", r"C:\M\b.gguf"]);
        let same = tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), &items[0].1);
        assert!(same.is_none(), "the model in use: nothing to write");
        assert!(tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), "gone").is_none());
    }

    #[test]
    fn context_choice_is_written() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let i = p.ctx.iter().position(|(_, n)| *n == Some(32768)).unwrap();
        p.set_context(i, false);
        let (write, _) = p.write().unwrap();
        let mut c = llama_cfg();
        write(&mut c);
        assert_eq!(llama_models::context_of(&llama_models::launch_cmd(&c)[1..]), Some(32768));
    }

    #[test]
    fn llama_shelf_picture_pick_uses_the_projector_beside_the_model() {
        let tmp = std::env::temp_dir().join(format!("agentstart-vision-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let model_path = tmp.join("a.gguf");
        let projector = tmp.join("mmproj-a.gguf");
        std::fs::write(&model_path, b"x").unwrap();
        std::fs::write(&projector, b"x").unwrap();
        let model = model(model_path.to_string_lossy().as_ref());
        let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, std::slice::from_ref(&model), None));
        let cfg = loads(&serde_json::json!({
            "backend": "llama_cpp",
            "launch_cmd": [r"C:\L\llama-server.exe", "-m", model_path.to_string_lossy(), "--no-mmproj"]
        }).to_string()).unwrap();
        let rows = shelf_rows(&rows_of(&cfg).1);
        assert!(rows[0].vision_possible && !rows[0].vision_on, "{rows:?}");
        assert_eq!(rows[0].projector, "mmproj-a.gguf", "the row can say which file it is");
        let id = rows[0].id.clone();
        assert!(PickerCtl::from_cfg(cfg.clone(), &rows_of).write().is_none(),
                "an already-off launch is unchanged, including --no-mmproj");
        let (write, _) = shelf_write_from(&cfg, "llama_cpp", &id, None, None, Some(true), &rows_of)
            .expect("pictures turned on");
        let mut on = cfg.clone();
        write(&mut on);
        assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&on)[1..]),
                   Some(projector.to_string_lossy().into_owned()));
        assert!(shelf_write_from(&on, "llama_cpp", &id, None, None, Some(true), &rows_of).is_none());

        let (write, _) = shelf_write_from(&on, "llama_cpp", &id, None, None, Some(false), &rows_of)
            .expect("pictures turned off");
        let mut off = on.clone();
        write(&mut off);
        assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&off)[1..]), None);
        assert!(shelf_write_from(&off, "llama_cpp", &id, None, None, Some(false), &rows_of).is_none());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn llama_pictures_take_the_models_own_projector_in_a_shared_folder() {
        let tmp = std::env::temp_dir().join(format!("agentstart-vision-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        for n in ["gemma-3-Q4.gguf", "qwen-vl-Q4.gguf", "mmproj-gemma-3-f16.gguf", "mmproj-qwen-vl-f16.gguf"] {
            std::fs::write(tmp.join(n), b"x").unwrap();
        }
        let path = |n: &str| tmp.join(n).to_string_lossy().into_owned();
        let models = [model(&path("gemma-3-Q4.gguf")), model(&path("qwen-vl-Q4.gguf"))];
        let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, &models, None));
        let cfg = loads(&serde_json::json!({
            "backend": "llama_cpp", "launch_cmd": [r"C:\L\llama-server.exe", "-m", path("gemma-3-Q4.gguf")]
        }).to_string()).unwrap();
        let rows = shelf_rows(&rows_of(&cfg).1);
        let qwen = rows.iter().find(|r| !r.current).unwrap();
        assert_eq!(qwen.projector, "mmproj-qwen-vl-f16.gguf", "{rows:?}");
        let (write, _) = shelf_write_from(&cfg, "llama_cpp", &qwen.id, None, None, Some(true), &rows_of).unwrap();
        let mut on = cfg.clone();
        write(&mut on);
        assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&on)[1..]), Some(path("mmproj-qwen-vl-f16.gguf")),
                   "what is written is what the row named");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn engine_switch_parks_the_settings() {
        let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        assert!(p.engine_write("llama_cpp").is_none());
        assert!(p.engine_write("other").is_none());
        let w = p.engine_write("strata").unwrap();
        let mut c = llama_cfg();
        w(&mut c);
        assert_eq!(backend_of(&c.to_serde()), "strata");
        assert!(engine_profiles::has_profile(&c, "llama_cpp"));
        assert_eq!(c.get("launch_cmd"), Some(&PyValue::List(Vec::new())));
    }

    #[test]
    fn a_program_without_a_model_gets_the_first_setup() {
        let cfg = loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe"]}"#).unwrap();
        let models = [llama_models::Model {
            path: r"C:\M\a.gguf".into(),
            name: "a".into(),
            size_bytes: 1 << 30,
            folder: r"C:\M".into(),
        }];
        let p = PickerCtl::from_cfg(cfg.clone(), &|c| ("x".into(), llama_rows(c, &models, None)));
        let (write, _) = p.write().unwrap();
        let mut c = cfg;
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(cmd[1..], ["-m", r"C:\M\a.gguf", "--port", "9931", "--alias", "a"]);
        assert_eq!(c.get("port"), Some(&PyValue::Int("9931".into())));
    }

    fn found_build(dir: &str, backend: &'static str) -> Build {
        Build {
            program: format!(r"{dir}\llama-server.exe"),
            folder: dir.into(),
            backends: vec![backend],
            build: None,
            source: llama_finder::Source::Folder,
        }
    }

    fn model(path: &str) -> llama_models::Model {
        let name = ntpath::splitext(&ntpath::basename(path)).0.to_string();
        llama_models::Model { path: path.into(), name, size_bytes: 2 << 30, folder: ntpath::dirname(path) }
    }

    /// The search's answer handed in as poll() would take it (the walk itself is tested in system::llama_finder).
    fn give(p: &mut PickerCtl, found: Found) {
        let (tx, rx) = mpsc::channel();
        tx.send(found).unwrap();
        p.search = Some((rx, Arc::new(AtomicBool::new(false))));
        assert!(p.poll());
        assert!(p.search.is_none());
    }

    #[test]
    fn a_search_sets_llama_cpp_up_from_nothing() {
        let cfg = loads(r#"{"backend": "llama_cpp", "launch_cmd": []}"#).unwrap();
        let mut p = PickerCtl::from_cfg(cfg.clone(), &|c| ("x".into(), llama_rows(c, &[], None)));
        assert!(p.view().rows.is_empty());
        assert!(p.view().can_search);
        give(&mut p, Found {
            builds: vec![found_build(r"C:\best", "cuda"), found_build(r"C:\other", "cpu")],
            models: vec![model(r"D:\m\one.gguf")],
        });
        let v = p.view();
        assert_eq!(v.builds.len(), 2);
        assert_eq!(v.build_index, 0);
        assert_eq!(v.rows.len(), 1);
        assert!(v.message.contains("Found 1 model"), "{}", v.message);
        let (write, _) = p.write().expect("a first set-up");
        let mut c = cfg.clone();
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(cmd[0], r"C:\best\llama-server.exe");
        assert_eq!(cmd[1..3], ["-m", r"D:\m\one.gguf"]);
        // another build: the same model with that program
        p.choose_build(1);
        let (write, _) = p.write().unwrap();
        let mut c = cfg;
        write(&mut c);
        assert_eq!(llama_models::launch_cmd(&c)[0], r"C:\other\llama-server.exe");
    }

    #[test]
    fn a_search_keeps_the_build_in_use_and_adds_its_models() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        p.folder_models = vec![model(r"C:\M\a.gguf"), model(r"C:\M\b.gguf")];
        give(&mut p, Found {
            builds: vec![found_build(r"C:\new", "cuda"), found_build(r"C:\L", "cpu")],
            models: vec![model(r"C:\M\a.gguf"), model(r"E:\hf\c.gguf")],
        });
        let v = p.view();
        assert_eq!(v.build_index, 1, "the configured program stays chosen");
        assert_eq!(v.rows.len(), 3, "a.gguf once: {:?}", v.rows);
        assert!(v.rows[0].1, "the model in use stays marked and chosen");
        assert!(p.write().is_none(), "nothing changed yet");
        p.choose_build(0);
        let (write, _) = p.write().expect("a build change is a change");
        let mut c = llama_cfg();
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(cmd[0], r"C:\new\llama-server.exe");
        assert!(cmd.contains(&"8192".to_string()), "the model keeps its own arguments: {cmd:?}");
    }

    /// A picker whose fit check answers `ans` (a recorder: nothing is run).
    fn fit_picker(ans: Largest, reason: Option<&'static str>) -> PickerCtl {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        p.fit_reason_of = Arc::new(move |_| reason.map(str::to_string));
        p.fit_run = Arc::new(move |_| ans);
        p.choose(0);
        p
    }

    fn wait_fit(p: &mut PickerCtl) {
        for _ in 0..200 {
            if p.fit_job.is_none() {
                return;
            }
            p.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no answer");
    }

    #[test]
    fn largest_that_fits_writes_and_remembers_the_size() {
        let mut p = fit_picker(Largest::Ok(26112), None);
        let v = p.view();
        assert_eq!(v.ctx_labels[1], "Largest that fits the GPU");
        p.set_context(1, false);
        assert!(p.fit_job.is_some() && !p.view().can_apply, "no saving while it measures");
        wait_fit(&mut p);
        let v = p.view();
        assert_eq!(v.ctx_labels[v.ctx_index as usize], "26,112 tokens (fits the GPU)");
        assert_eq!(v.message, "Fits the GPU at 26,112 tokens");
        let (write, _) = p.write().unwrap();
        let mut c = llama_cfg();
        write(&mut c);
        assert_eq!(llama_models::context_of(&llama_models::launch_cmd(&c)[1..]), Some(26112));
        let t = llama_models::table_of(&c);
        let e = t.iter().find(|(k, _)| k == r"c:\m\a.gguf").map(|(_, e)| e).unwrap();
        assert_eq!(e.fit_context, Some(26112), "the size is remembered for the model");
        // opened again: the stored size is shown as the one that fits
        let mut again = PickerCtl::from_cfg(c, &fake_rows);
        again.choose(0);
        let v = again.view();
        assert_eq!(v.ctx_labels[v.ctx_index as usize], "26,112 tokens (fits the GPU)");
    }

    #[test]
    fn largest_that_fits_when_it_cannot_or_does_not() {
        let mut p = fit_picker(Largest::Ok(1), Some("no NVIDIA card"));
        assert_eq!(p.view().ctx_labels[1], "Largest that fits the GPU · no NVIDIA card");
        let before = p.view().ctx_index;
        p.set_context(1, false);
        assert!(p.fit_job.is_none(), "nothing is run");
        assert_eq!(p.view().ctx_index, before);
        assert!(p.view().message.ends_with("no NVIDIA card"));
        let mut on = fit_picker(Largest::Ok(1), None);
        on.set_context(1, true);
        assert!(on.fit_job.is_none() && on.view().message.ends_with("turn llama.cpp off first"));
        let mut nofit = fit_picker(Largest::NoFit, None);
        nofit.set_context(1, false);
        wait_fit(&mut nofit);
        assert_eq!(nofit.view().ctx_index, before, "the entry before comes back");
        assert!(nofit.view().message.starts_with("Does not fit"));
        let mut full = fit_picker(Largest::Full, None);
        full.set_context(1, false);
        wait_fit(&mut full);
        assert_eq!(full.view().ctx_index, 0, "the whole context fits: Auto");
    }

    #[test]
    fn largest_that_fits_never_runs_beside_an_unsaved_build() {
        let mut p = fit_picker(Largest::Ok(1), None);
        give(&mut p, Found { builds: vec![found_build(r"C:\found", "cuda")], models: Vec::new() });
        p.set_context(1, false);
        assert!(p.fit_job.is_none(), "nothing is run");
        assert!(p.view().message.contains("use this build first"), "{}", p.view().message);
    }

    fn found_info(dir: &str, bat: &str) -> LauncherInfo {
        LauncherInfo {
            bat_path: format!(r"{dir}\{bat}"),
            argv: vec![format!(r"{dir}\.venv\Scripts\python.exe"), format!(r"{dir}\serve\server.py")],
            cwd: dir.into(),
            strata_dir: dir.into(),
            port: 8080,
            config_path: None,
            model_name: "Qwen3".into(),
            host: None,
        }
    }

    /// Launchers as all_rows reads them: (file name, its context, more of its run config).
    fn launchers_of(cfg: &PyValue, list: &[(&str, i64, &str)]) -> Vec<Row> {
        let json = cfg.to_serde();
        let cur = launcher_bat::configured_bat(json.as_object().unwrap()).map(|c| ntpath::normcase(&c));
        let read = list.iter().map(|(bat, ctx, more)| {
            let mut info = found_info(r"C:\S", bat);
            let run = format!(r"C:\S\{bat}.json");
            info.argv.extend(["--config".to_string(), run.clone()]);
            (info.config_path, info.model_name) = (Some(run), "qwen-q4".into());
            let tick = if cur.as_deref() == Some(ntpath::normcase(&info.bat_path).as_str()) { "  ✓" } else { "" };
            let run = loads(&format!(r#"{{"args": ["--pack", "P", "--max-context", "{ctx}"], "log": "{bat}"{more}}}"#));
            (format!("qwen-q4  ·  {bat}{tick}"), info, run.ok())
        }).collect();
        strata_rows(&json, read, &str::to_string, &no_card)
    }

    /// Strata's own installer and Strata itself each wrote a launcher for one run config, one through
    /// terminal\current: one row, and what is picked there keeps the launcher in use.
    #[test]
    fn launchers_that_reach_strata_through_a_link_are_one_row() {
        const T: &str = r"C:\S\terminal";
        let cfg_path = r"C:\S\install\q4.json";
        let info = |bat: &str, dir: &str| LauncherInfo {
            bat_path: bat.into(),
            argv: vec![format!(r"{T}\current\python\python.exe"), format!(r"{T}\{dir}\serve\server.py"),
                       "--config".into(), cfg_path.into()],
            config_path: Some(cfg_path.into()),
            ..found_info(&format!(r"{T}\{dir}"), "x")
        };
        let (inner, own) = (r"C:\S\terminal\0.1.83\run-q4.bat", r"C:\S\install\run-q4.bat");
        let rows_of = |c: &PyValue, leads_to: &str| {
            let cur = launcher_bat::configured_bat(c.to_serde().as_object().unwrap()).unwrap_or_default();
            let read = [(inner, "current"), (own, "0.1.83")].iter().map(|(bat, dir)| {
                let tick = if cur.eq_ignore_ascii_case(bat) { "  ✓" } else { "" };
                let run = loads(r#"{"args": ["--pack", "P", "--max-context", "524288"]}"#).ok();
                (format!("q4{tick}"), info(bat, dir), run)
            }).collect();
            let real = |p: &str| p.replace(r"\current", &format!(r"\{leads_to}"));
            ("t".to_string(), strata_rows(&c.to_serde(), read, &real, &no_card))
        };
        let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        model_menu::apply_strata(&mut cfg, &info(own, "0.1.83"), None);
        let now = |c: &PyValue| rows_of(c, "0.1.83");
        let s = shelf_rows(&now(&cfg).1);
        assert_eq!((s.len(), s[0].current, s[0].id.as_str()), (1, true, r"c:\s\install\run-q4.bat"), "{s:?}");
        assert_eq!(s[0].folded, [ntpath::normcase(inner)]);
        let id = s[0].id.clone();
        assert!(shelf_write_from(&cfg, "strata", &id, None, None, None, &now).is_none(), "in use as it is");
        shelf_write_from(&cfg, "strata", &id, Some(Some(262_144)), None, None, &now).expect("a context").0(&mut cfg);
        let s = shelf_rows(&now(&cfg).1);
        assert!(s[0].current && s[0].id == id && s[0].ctx_now == Some(262_144), "the same launcher: {s:?}");
        // current leads to another version: not the same thing
        assert_eq!(rows_of(&cfg, "0.1.84").1.len(), 2);
    }

    #[test]
    fn launchers_that_differ_only_in_context_are_one_row() {
        const K: i64 = 1024;
        let list = [("run-a-512k.bat", 512 * K, ""), ("run-a.bat", 1024 * K, "")];
        let rows_of = |c: &PyValue| ("t".to_string(), launchers_of(c, &list));
        let cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let (big, small) = (r"c:\s\run-a.bat", r"c:\s\run-a-512k.bat");
        // nothing in use: the launcher with the larger context, offering both
        let s = shelf_rows(&rows_of(&cfg).1);
        assert_eq!((s.len(), s[0].id.as_str(), s[0].folded.as_slice()), (1, big, [small.to_string()].as_slice()));
        assert_eq!((s[0].ctx_now, s[0].hint.as_str()), (Some(1024 * K), "1M context"));
        assert!([512 * K, 1024 * K].iter().all(|n| s[0].ctx.contains(&Some(*n))));
        // Use, with the other launcher's context: kept for this one
        let (write, _) = shelf_write_from(&cfg, "strata", big, Some(Some(512 * K)), None, None, &rows_of).expect("a change");
        let mut now = cfg.clone();
        write(&mut now);
        let s = shelf_rows(&rows_of(&now).1);
        assert!(s[0].current && s[0].id == big && s[0].ctx_now == Some(512 * K), "{s:?}");
        assert!(shelf_write_from(&now, "strata", big, Some(Some(512 * K)), None, None, &rows_of).is_none(), "in use just so");
        assert!(shelf_write_from(&now, "strata", big, Some(Some(7)), None, None, &rows_of).is_none(), "no such context");
        // the other launcher in use (set before): its row, its context, nothing to change; a context picked then is
        // kept for the row's main launcher, so it stays once another model was used
        let mut old = cfg.clone();
        let only = |c: &PyValue| ("t".to_string(), launchers_of(c, &list[..1]));
        shelf_write_from(&cfg, "strata", small, None, None, None, &only).unwrap().0(&mut old);
        let s = shelf_rows(&rows_of(&old).1);
        assert!(s.len() == 1 && s[0].current && s[0].id == small && s[0].ctx_now == Some(512 * K), "{s:?}");
        assert!(shelf_write_from(&old, "strata", small, None, None, None, &rows_of).is_none(), "in use as it is");
        assert!(shelf_write_from(&old, "strata", big, None, None, None, &rows_of).is_none(),
                "the same row by its other name");
        let mut then = old.clone();
        shelf_write_from(&old, "strata", small, Some(Some(256 * K)), None, None, &rows_of).unwrap().0(&mut then);
        let s = shelf_rows(&rows_of(&then).1);
        assert!(s[0].current && s[0].id == big && s[0].ctx_now == Some(256 * K), "{s:?}");
    }

    /// The folded launcher in use, with its own context and pictures off: another model, and back.
    #[test]
    fn a_folded_launcher_comes_back_as_it_was_left() {
        let vis = r#", "vision": {"a": 1}"#;
        let run = |bat: &str, name: &str, ctx: i64, tick: bool| {
            let mut info = found_info(r"C:\S", bat);
            (info.config_path, info.model_name) = (Some(format!(r"C:\S\{bat}.json")), name.into());
            let run = format!(r#"{{"args": ["--vision", "--max-context", "{ctx}"]{vis}}}"#);
            (format!("{name}  ·  {bat}{}", if tick { "  ✓" } else { "" }), info, loads(&run).ok())
        };
        let rows_of = |c: &PyValue| {
            let json = c.to_serde();
            let cur = launcher_bat::configured_bat(json.as_object().unwrap()).unwrap_or_default().to_lowercase();
            let on = |bat: &str| cur.ends_with(&format!(r"\{bat}"));
            let list = [("run-a-512k.bat", "a", 524_288), ("run-a.bat", "a", 1_048_576), ("run-b.bat", "b", 65_536)];
            let read = list.iter().map(|(b, n, ctx)| run(b, n, *ctx, on(b))).collect();
            ("t".to_string(), strata_rows(&json, read, &str::to_string, &no_card))
        };
        let (big, small, b) = (r"c:\s\run-a.bat", r"c:\s\run-a-512k.bat", r"c:\s\run-b.bat");
        let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let info = run("run-a-512k.bat", "a", 524_288, false).1;
        let file = Tuning { context: Some(524_288), vision: true, vision_possible: true };
        model_menu::apply_strata(&mut cfg, &info, Some((Some(&file), Some(524_288), Some(false))));
        let s = shelf_rows(&rows_of(&cfg).1);
        assert!(s[0].current && s[0].id == small, "{s:?}");
        // the same through Settings, which names a launcher file
        let mut set = cfg.clone();
        leaving_from(&cfg, r"C:\S\Run-B.bat", &rows_of).expect("kept for the row")(&mut set);
        model_menu::apply_strata(&mut set, &run("run-b.bat", "b", 65_536, false).1, None);
        let rows = rows_of(&set).1;
        assert!(rows[1].current && shelf_rows(&rows)[0].id == big);
        let Pick::Strata { controls: Some(c), .. } = &rows[0].pick else { panic!("controls") };
        assert_eq!((c.context, c.vision), (Some(524_288), false), "kept when Settings names another one");
        assert!(leaving_from(&cfg, big, &rows_of).is_none(), "the row's other launcher, named itself: as it is");
        assert!(leaving_from(&cfg, small, &rows_of).is_none(), "the one in use");
        assert!(leaving_from(&set, big, &rows_of).is_none(), "nothing folded is in use");
        shelf_write_from(&cfg, "strata", b, None, None, None, &rows_of).expect("another model").0(&mut cfg);
        shelf_write_from(&cfg, "strata", big, None, None, None, &rows_of).expect("and back").0(&mut cfg);
        let rows = rows_of(&cfg).1;
        assert!(rows[0].current && shelf_rows(&rows)[0].id == big);
        let Pick::Strata { controls: Some(c), .. } = &rows[0].pick else { panic!("controls") };
        assert_eq!((c.context, c.vision), (Some(524_288), false), "the context and the pictures as they were");
    }

    #[test]
    fn strata_shelf_picture_pick_is_written_and_settles() {
        let mut info = found_info(r"C:\S", "run-v.bat");
        info.config_path = Some(r"C:\S\v.json".into());
        let rows_of = |c: &PyValue| {
            let run = loads(r#"{"args": ["--vision", "--max-context", "65536"], "vision": {"a": 1}}"#).ok();
            ("t".into(), strata_rows(&c.to_serde(), vec![("v  ·  run-v.bat".into(), info.clone(), run)],
                                           &str::to_string, &no_card))
        };
        let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let rows = shelf_rows(&rows_of(&cfg).1);
        assert!(rows[0].vision_possible && rows[0].vision_on);
        let id = rows[0].id.clone();
        let (write, _) = shelf_write_from(&cfg, "strata", &id, None, None, Some(false), &rows_of)
            .expect("pictures turned off");
        write(&mut cfg);
        assert_eq!(strata_tuning::stored(&cfg.to_serde(), Some(r"C:\S\v.json")).vision, Some(false));
        assert!(!shelf_rows(&rows_of(&cfg).1)[0].vision_on);
        assert!(shelf_write_from(&cfg, "strata", &id, None, None, Some(false), &rows_of).is_none());

        let (write, _) = shelf_write_from(&cfg, "strata", &id, None, None, Some(true), &rows_of)
            .expect("pictures turned on");
        write(&mut cfg);
        assert_eq!(strata_tuning::stored(&cfg.to_serde(), Some(r"C:\S\v.json")).vision, None,
                   "back to the run config's own setting");
        assert!(shelf_rows(&rows_of(&cfg).1)[0].vision_on);
    }

    #[test]
    fn strata_shelf_write_applies_context_and_picture_picks_together() {
        let mut info = found_info(r"C:\S", "run-v.bat");
        info.config_path = Some(r"C:\S\v.json".into());
        let rows_of = |c: &PyValue| {
            let run = loads(r#"{"args": ["--vision", "--max-context", "65536"], "vision": {"a": 1}}"#).ok();
            ("t".into(), strata_rows(&c.to_serde(), vec![("v  ·  run-v.bat".into(), info.clone(), run)],
                                           &str::to_string, &no_card))
        };
        let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let id = shelf_rows(&rows_of(&cfg).1)[0].id.clone();
        let (write, _) = shelf_write_from(&cfg, "strata", &id, Some(Some(131072)), None, Some(false), &rows_of)
            .expect("context and pictures changed");
        write(&mut cfg);
        let stored = strata_tuning::stored(&cfg.to_serde(), Some(r"C:\S\v.json"));
        assert_eq!((stored.context, stored.vision), (Some(131072), Some(false)));
        let row = &shelf_rows(&rows_of(&cfg).1)[0];
        assert_eq!((row.ctx_now, row.vision_on), (Some(131072), false));
        assert!(shelf_write_from(&cfg, "strata", &id, Some(Some(131072)), None, Some(false), &rows_of).is_none(),
                "both picks are in place");
    }

    #[test]
    fn llama_shelf_write_applies_context_and_picture_picks_together() {
        let tmp = std::env::temp_dir().join(format!("agentstart-vision-combined-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let model_path = tmp.join("a.gguf");
        let projector = tmp.join("mmproj-a.gguf");
        std::fs::write(&model_path, b"x").unwrap();
        std::fs::write(&projector, b"x").unwrap();
        let model = model(model_path.to_string_lossy().as_ref());
        let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, std::slice::from_ref(&model), None));
        let cfg = loads(&serde_json::json!({
            "backend": "llama_cpp",
            "launch_cmd": [r"C:\L\llama-server.exe", "-m", model_path.to_string_lossy(), "--ctx-size", "8192", "--no-mmproj"]
        }).to_string()).unwrap();
        let id = shelf_rows(&rows_of(&cfg).1)[0].id.clone();
        let (write, _) = shelf_write_from(&cfg, "llama_cpp", &id, Some(Some(16384)), None, Some(true), &rows_of)
            .expect("context and pictures changed");
        let mut out = cfg.clone();
        write(&mut out);
        let args = llama_models::launch_cmd(&out);
        assert_eq!(llama_models::context_of(&args[1..]), Some(16384));
        assert_eq!(llama_models::vision_of(&args[1..]), Some(projector.to_string_lossy().into_owned()));
        assert!(shelf_write_from(&out, "llama_cpp", &id, Some(Some(16384)), None, Some(true), &rows_of).is_none(),
                "both picks are in place");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_launcher_without_a_context_keeps_none() {
        let mut info = found_info(r"C:\S", "run-v.bat");
        info.config_path = Some(r"C:\S\v.json".into());
        let rows_of = |c: &PyValue| {
            let run = loads(r#"{"args": ["--vision"], "vision": {"a": 1}}"#).ok();
            ("t".to_string(), strata_rows(&c.to_serde(), vec![("v  ·  run-v.bat".into(), info.clone(), run)],
                                           &str::to_string, &no_card))
        };
        let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let s = shelf_rows(&rows_of(&cfg).1);
        assert_eq!((s[0].ctx_now, s[0].ctx[0]), (None, None));
        shelf_write_from(&cfg, "strata", &s[0].id, None, None, None, &rows_of).unwrap().0(&mut cfg);
        assert!(cfg.get("strata_tuning").is_none(), "Use picks no context by itself");
    }

    /// Two launchers that differ in their context and their sampling values: one row that says what is set, and
    /// whatever is picked or left there is what starts next.
    #[test]
    fn launchers_that_differ_in_sampling_are_one_row() {
        const REP: usize = 4;
        let list = [("run-b-512k.bat", 524_288, ""),
                    ("run-b.bat", 1_048_576, r#", "sampling": {"repetition_penalty": 1.07}"#),
                    ("run-c.bat", 1_048_576, r#", "effort": "low""#)];
        let rows_of = |c: &PyValue| ("t".to_string(), launchers_of(c, &list));
        let now = |c: &PyValue| shelf_rows(&rows_of(c).1).into_iter().next().unwrap();
        let rep = |r: &ShelfRow| r.sampling.as_ref().unwrap().now[REP];
        let (big, small, c) = (r"c:\s\run-b.bat", r"c:\s\run-b-512k.bat", r"c:\s\run-c.bat");
        let cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        assert_eq!(shelf_rows(&rows_of(&cfg).1).len(), 2, "another setting still keeps a launcher apart");
        let r = now(&cfg);
        assert_eq!((r.id.as_str(), r.note.as_str(), rep(&r)), (big, "repetition penalty 1.07", Some(1.07)));
        // another value, with Use: kept for the launcher, and nothing more to do then
        let mut want = r.sampling.as_ref().unwrap().now;
        (want[REP], want[0]) = (Some(1.1), Some(0.6));
        let mut set = cfg.clone();
        shelf_write_from(&cfg, "strata", big, None, Some(want), None, &rows_of).expect("a change").0(&mut set);
        let r = now(&set);
        assert!(r.current && r.note == "temperature 0.6 · repetition penalty 1.1", "{r:?}");
        assert!(shelf_write_from(&set, "strata", big, None, Some(want), None, &rows_of).is_none());
        // a context picked later leaves the values, and the file's own values are no choice any more
        shelf_write_from(&set, "strata", big, Some(Some(65_536)), None, None, &rows_of).unwrap().0(&mut set);
        assert_eq!((now(&set).ctx_now, rep(&now(&set))), (Some(65_536), Some(1.1)));
        let file = now(&set).sampling.unwrap().file;
        shelf_write_from(&set, "strata", big, Some(Some(1_048_576)), Some(file), None, &rows_of).unwrap().0(&mut set);
        assert!(set.get("strata_tuning").is_none() && rep(&now(&set)) == Some(1.07));
        // the launcher without a penalty in use: the row says so, another model and back leaves it without one
        let mut old = cfg.clone();
        let only = |c: &PyValue| ("t".to_string(), launchers_of(c, &list[..1]));
        shelf_write_from(&cfg, "strata", small, None, None, None, &only).unwrap().0(&mut old);
        assert!(now(&old).current && now(&old).note.is_empty() && rep(&now(&old)).is_none());
        shelf_write_from(&old, "strata", c, None, None, None, &rows_of).expect("another model").0(&mut old);
        shelf_write_from(&old, "strata", big, None, None, None, &rows_of).expect("and back").0(&mut old);
        let r = now(&old);
        assert_eq!((r.id.as_str(), r.current, r.ctx_now, rep(&r)), (big, true, Some(524_288), None));
        // another port is another program
        let mut other = found_info(r"C:\S", "run-b.bat");
        other.port += 1;
        let a = found_info(r"C:\S", "run-a.bat");
        assert!(!same_program(&a, &other, &str::to_string));
        // the same program but for the folder its python.exe is in
        let mut other = found_info(r"C:\S", "run-b.bat");
        assert!(same_program(&a, &other, &str::to_string));
        other.argv[0] = r"C:\Other\python.exe".into();
        assert!(!same_program(&a, &other, &str::to_string));
    }

    fn strata_picker(vet: Result<(), String>) -> PickerCtl {
        let cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let mut p = PickerCtl::from_cfg(cfg, &|_| ("x".into(), Vec::new()));
        p.strata_search_fn = Some(Arc::new(|_: &Arc<AtomicBool>| vec![found_info(r"D:\Strata", "run-qwen.bat")]));
        p.vet_fn = Arc::new(move |path: &str| match &vet {
            Ok(()) => Ok(found_info(r"D:\Strata", &ntpath::basename(path))),
            Err(e) => Err(e.clone()),
        });
        p
    }

    fn wait_strata(p: &mut PickerCtl) {
        for _ in 0..400 {
            p.poll();
            if p.strata_job.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no answer");
    }

    fn wait_vet(p: &mut PickerCtl) {
        for _ in 0..400 {
            p.poll();
            if p.vet_job.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no answer");
    }

    #[test]
    fn strata_search_offers_found_launchers_that_are_vetted_again_before_use() {
        let mut p = strata_picker(Ok(()));
        assert!(p.view().can_search, "Strata has a search");
        p.start_search();
        assert!(p.view().searching);
        wait_strata(&mut p);
        let v = p.view();
        assert_eq!(v.rows.len(), 1);
        assert!(v.rows[0].0.contains("found in Strata"), "{:?}", v.rows);
        assert_eq!(v.chosen, -1, "never chosen for the user");
        assert!(!v.can_apply);
        p.choose(0);
        let v = p.view();
        assert!(v.message.contains(r"Use this model starts D:\Strata\.venv\Scripts\python.exe"), "{}", v.message);
        assert!(p.needs_vet());
        p.start_vet(false);
        assert!(p.vet_job.is_none() && p.view().message.contains("Turn Strata off first"), "only while off");
        p.start_vet(true);
        assert!(!p.view().can_apply, "no second click while it is checked");
        wait_vet(&mut p);
        assert!(p.take_ready_apply() && !p.take_ready_apply(), "applied once");
        let (write, name) = p.write().expect("a launcher to set up");
        assert_eq!(name, "Qwen3");
        let mut c = loads(r#"{"backend": "strata"}"#).unwrap();
        write(&mut c);
        assert_eq!(c.get("launcher_bat"), Some(&PyValue::Str(r"D:\Strata\run-qwen.bat".into())));
    }

    #[test]
    fn a_found_launcher_that_fails_the_check_again_is_not_used() {
        let mut p = strata_picker(Err("run-qwen.bat is not used automatically: owned by another account".into()));
        p.start_search();
        wait_strata(&mut p);
        p.choose(0);
        p.start_vet(true);
        wait_vet(&mut p);
        assert!(!p.take_ready_apply(), "refused: nothing to apply");
        let m = p.view().message;
        assert!(m.contains("owned by another account") && m.contains("not set up"), "{m}");
        // a launcher from the install in use (picked by the user before) needs no second check
        let mut mine = strata_picker(Err("never asked".into()));
        mine.rows.push(Row { label: "mine".into(), current: true, pick: Pick::Strata {
            info: Box::new(found_info(r"C:\S", "run-a.bat")), file: None, controls: None, found: false,
            twins: Twins::default(), sampling: None } });
        mine.choose(0);
        assert!(!mine.needs_vet());
    }

    #[test]
    fn nothing_found_for_strata_says_so() {
        let cfg = loads(r#"{"backend": "strata"}"#).unwrap();
        let mut p = PickerCtl::from_cfg(cfg, &|_| ("x".into(), Vec::new()));
        p.strata_search_fn = Some(Arc::new(|_: &Arc<AtomicBool>| Vec::new()));
        p.start_search();
        wait_strata(&mut p);
        assert!(p.view().message.starts_with("No Strata install was found"));
        assert!(p.view().rows.is_empty() && !p.view().can_apply);
    }

    #[test]
    fn nothing_found_explains_itself() {
        let p = PickerCtl::from_cfg(llama_cfg(), &|_| ("x".into(), Vec::new()));
        let v = p.view();
        assert!(!v.can_apply);
        assert!(v.message.contains("No .gguf"));
    }
}
