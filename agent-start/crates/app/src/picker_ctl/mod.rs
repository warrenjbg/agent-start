//! The model picker: which engine, and which model / launcher it starts, with the context and vision choice for
//! that model. The Python app's model menu (app_workers._launcher_list, main.switch_model) and Settings' engine row
//! in one small window. Everything is decided here; the window only draws the view and forwards clicks. The result
//! is a [`ConfigWrite`] that engine_ctl applies to config.json (the Python app's format) and then reloads.

mod search;
mod shelf;
#[cfg(test)]
mod strata_tests;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use agent_start_core::basalt_launch as bl;
use agent_start_core::config_store;
use agent_start_core::engine_profiles;
use agent_start_core::engines::backend_of;
use agent_start_core::engines::llama_fit::{self, Largest};
use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::llama_finder;
use agent_start_core::llama_models::{self, LlamaLaunch};
use agent_start_core::model_menu::{self, Controls};
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_defaults::Card;
use agent_start_core::strata_sampling::Values;
use agent_start_core::strata_tuning::{self, Tuning};
use agent_start_system::launchers;
use agent_start_system::llama_finder::{Found, Search};

use crate::engine_ctl::ConfigWrite;

#[cfg(test)]
pub(crate) use shelf::test_basalt;
pub use shelf::{ShelfRow, SizeOf, cfg_for, leaving, shelf, shelf_write, tray_list, tray_write};

/// (id, name) of the engines the Rust app runs (engines.choices()).
pub const ENGINES: [(&str, &str); 3] = [("strata", "Strata"), ("llama_cpp", "llama.cpp"), ("basalt", "Basalt")];


/// The entry that lets Basalt decide its own context: spelled exactly as core's basalt_launch::context_choices
/// builds it for args that name no size, and prepended by [`PickerCtl::choose`] once a size is stored. A test
/// pins the two together so a rename in either place cannot split the menu apart.
const DEFAULT_CTX_LABEL: &str = "Basalt's default";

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
        let mut me = Self::from_cfg(cfg, &|c| shelf::list_rows(c));
        me.fit_reason_of = Arc::new(agent_start_system::fit_run::largest_reason);
        me.fit_run = Arc::new(agent_start_system::fit_run::largest);
        me.search_fn = Some(Arc::new(|folder: String, stop: &Arc<AtomicBool>| {
            agent_start_system::llama_finder::find_all(&Search::whole_pc(vec![folder]), stop)
        }));
        me.strata_search_fn = Some(Arc::new(search::strata_search));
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

    pub fn view(&self) -> PickerView {
        let engine_index = ENGINES.iter().position(|(id, _)| *id == self.engine_id).unwrap_or(0) as i32;
        let empty = self.rows.is_empty();
        PickerView {
            engine_index,
            source: self.source.clone(),
            rows: self.rows.iter().map(|r| (r.label.clone(), r.current)).collect(),
            hints: shelf::row_hints(&self.rows),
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
            Pick::Strata { controls: Some(c), file, .. } => {
                self.ctx = c.context_choices.iter().map(|(l, n)| (l.clone(), Some(*n))).collect();
                // "As in the launcher" stays pickable while the run config itself names no context: picking it
                // clears any stored choice back to what Strata decides (the write path searches this None entry).
                // With a context in the file that entry could never be in place again, so it is not offered.
                if !file.is_some_and(|f| f.context.is_some()) {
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
                let (mut ctx, mut ctx_index) = bl::context_choices(args);
                // Basalt's default stays in the list once a size is stored: picking it clears --max-context on
                // apply. Prepending shifts everything after it by one, the current entry included.
                if !ctx.iter().any(|(_, n)| n.is_none()) {
                    ctx.insert(0, (DEFAULT_CTX_LABEL.to_string(), None));
                    ctx_index += 1;
                }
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
                let (projector, possible, on) = shelf::llama_vision(&launch.args);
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
