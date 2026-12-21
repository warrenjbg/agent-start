//! The Models page's side of the app: the real [`FolderFiles`] (model_files on this PC's disk) for llama.cpp's files
//! and for Basalt's packs, a folder flow (core::folder_flow) for each, the favourites and sizes, and one
//! Hugging Face download at a time (system::hf_download) on a worker thread.
//!
//! Every file operation goes through model_files (list, serving scan, the one delete) or hf_download (its own
//! proven parts only). Workers send their results back over a channel; the window's timer calls [`ModelsCtl::poll`]
//! on the UI thread, which applies them and redraws.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use agent_start_core::config_store;
use agent_start_core::download_fmt::{DownloadProgress, fmt_free};
use agent_start_core::fit_answer::Shown;
use agent_start_core::folder_flow::{Answer, FolderFiles, FolderFlow, Job, Tone, fmt_size};
use agent_start_core::hf_download::{HfError, HfFile, Hub, Kind, RepoListing};
use agent_start_core::pyjson::PyValue;
use agent_start_core::model_files::{self, Family, Kind as FileKind, ModelFile, ModelFileError};
use agent_start_core::model_sort::SortBy;
use agent_start_core::ntpath;
use agent_start_core::strata_sampling::{self, Values};
use agent_start_system::hf_download::{self as hf, DownloadOpts};
use agent_start_system::model_files::{WinModelFs, basalt_servers, llama_servers};
use agent_start_system::usage_file;

use crate::fit_ctl::{self, FitCtl};
use crate::models_page;
use crate::strata_delete::{DiskStrata, StrataDelete};
use crate::picker_ctl::{ENGINES, Sampling, ShelfRow, SizeOf};

/// config.json as it is now, read right before a delete; unreadable: the delete is refused.
fn settings_now(cfg_path: &std::path::Path, file: &ModelFile) -> Result<PyValue, ModelFileError> {
    config_store::load_config(cfg_path).map_err(|_| ModelFileError {
        kind: FileKind::Failed,
        message: format!("The settings could not be read, so {} was not deleted.", model_files::label(file)),
    })
}

/// model_files on the real disk. delete is model_files::delete and nothing else, after one more refusal: a file an
/// engine is set to start (in use or parked, every part of a split one; Strata's are read from its run config), or
/// one a running Strata may use, as config.json at `cfg_path` and the PC say right before it.
pub struct DiskFiles {
    pub cfg_path: PathBuf,
}

impl FolderFiles for DiskFiles {
    fn list_folder(&self, dest: &str) -> Vec<ModelFile> {
        model_files::list_folder(dest, &WinModelFs)
    }
    fn serving_paths(&self) -> BTreeSet<String> {
        let named = model_files::serving_paths(&llama_servers(), &WinModelFs);
        agent_start_core::strata_tuning::with_split_parts(&named)
    }
    fn is_served(&self, path: &str, keys: &BTreeSet<String>) -> bool {
        model_files::is_served(path, keys, &WinModelFs)
    }
    fn delete(&self, file: &ModelFile, folder: &str, serving: &BTreeSet<String>) -> Result<u64, ModelFileError> {
        let facts = crate::strata_delete::facts_now(&self.cfg_path)
            .map_err(|message| ModelFileError { kind: FileKind::Failed, message })?;
        let needs = agent_start_core::strata_delete::strata_needs;
        if let Some(message) = needs(&file.path, &model_files::label(file), &facts, &WinModelFs) {
            return Err(ModelFileError { kind: FileKind::Selected, message });
        }
        model_files::delete(file, folder, serving, &WinModelFs)
    }
}

/// Basalt's packs on the real disk. delete is model_files::delete_pack and nothing else; the packs the settings
/// start (in use or parked) are read from config.json at `cfg_path` right before it.
pub struct DiskPacks {
    pub cfg_path: PathBuf,
}

impl FolderFiles for DiskPacks {
    fn list_folder(&self, dest: &str) -> Vec<ModelFile> {
        model_files::list_family(Family::BasaltPack, dest, &WinModelFs)
    }
    fn serving_paths(&self) -> BTreeSet<String> {
        model_files::pack_serving(&basalt_servers(), &WinModelFs)
    }
    fn is_served(&self, path: &str, keys: &BTreeSet<String>) -> bool {
        model_files::is_served(path, keys, &WinModelFs)
    }
    fn in_use_note(&self) -> &'static str {
        "· in use by Basalt"
    }
    fn hint_empty(&self) -> &'static str {
        "No .basalt packs in this folder."
    }
    fn delete(&self, file: &ModelFile, folder: &str, serving: &BTreeSet<String>) -> Result<u64, ModelFileError> {
        let cfg = settings_now(&self.cfg_path, file)?;
        let selected = agent_start_core::basalt_launch::packs_in_settings(&cfg).into_iter().collect();
        model_files::delete_pack(file, folder, serving, &selected, &WinModelFs)
    }
}

/// Where a downloaded model goes (main._download_dir): the folder of the model the configured launch loads, else
/// <profile>\Downloads\llama-models.
pub fn download_dir(cfg: &serde_json::Value) -> String {
    let args = cfg.get("launch_cmd").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for a in args.iter().skip(1) {
        let p = a.as_str().map(|s| agent_start_core::pyutil::py_strip(s).trim_matches('"').to_string());
        if let Some(p) = p
            && p.to_lowercase().ends_with(".gguf")
            && ntpath::isabs(&p)
            && std::path::Path::new(&p).is_file()
        {
            return ntpath::dirname(&ntpath::normpath(&p));
        }
    }
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
    ntpath::join(&ntpath::join(&home, "Downloads"), "llama-models")
}

/// A read of the list that has not answered for this long (a dead network folder) no longer holds back the next.
const SHELF_STUCK: std::time::Duration = std::time::Duration::from_secs(60);
/// How often the list of models is read again while the page is shown.
const SHELF_EVERY: std::time::Duration = std::time::Duration::from_secs(3);

enum HfMsg {
    Listed(Result<RepoListing, HfError>),
    Progress(u64, u64),
    Done(Result<String, HfError>),
    /// the partial download of a file was discarded (or why not)
    Discarded(Result<String, HfError>),
    /// a models folder's free space (read on a worker; None: unknown): (Basalt's folder, bytes)
    Free(bool, Option<u64>),
    /// models' sizes by row id
    Sizes(Vec<(String, Option<u64>)>),
    /// an engine's models (picker_ctl::shelf), and whether it is set up
    Shelf(&'static str, Vec<ShelfRow>, bool),
    /// was a model's folder opened?
    Shown(bool),
}

/// The file that shows where the model of a list row is: the first of a Strata run config's model files that is there,
/// else the launcher itself (`id`).
fn place_of(id: &str, of: Option<&SizeOf>) -> PathBuf {
    match of {
        Some(SizeOf::RunConfig(c)) => agent_start_system::launchers::strata_model_files(c)
            .and_then(|files| files.into_iter().map(PathBuf::from).find(|f| f.is_file()))
            .unwrap_or_else(|| id.into()),
        Some(SizeOf::File(p)) => p.into(),
        None => id.into(),
    }
}

/// What the window shows (a snapshot taken after each change).
pub struct View {
    pub folder: String,
    /// "212 GB free" beside the folder ('' when unknown)
    pub free: String,
    pub hint: String,
    /// the row a question is about (its id), the question, and the button that says yes
    pub asking: String,
    pub question: String,
    pub confirm: &'static str,
    /// yes deletes for good (a red button); else it switches engines
    pub deletes: bool,
    /// ... a launcher whose model files are gone; the question is its files' names
    pub removes: bool,
    pub message: String,
    pub tone: i32,
    pub hf_rows: Vec<(String, String, String, bool, bool)>,
    pub can_download: bool,
    pub downloading: bool,
    pub dl_status: String,
    pub dl_tone: i32,
    /// how far the file downloads, for the bar (0..1; -1: no bar)
    pub dl_frac: f32,
    /// "Download" / "Download 3 files"; the selected file has a partial download this app kept (discardable)
    pub download_label: String,
    pub can_discard: bool,
    /// Check fit: the row it is about ("": none), its state (0 idle, 1 checking, 2 stopping, 3 an answer, 4 failed),
    /// and the answer (failed: `note` says why)
    pub fit_row: String,
    pub fit_state: i32,
    pub fit: Shown,
    /// ... in a few words for the closed row ("Fits in memory, 14:32"; "": no answer)
    pub fit_short: String,
}

pub struct ModelsCtl {
    /// the engine whose models are shown (an index into picker_ctl::ENGINES)
    tab: usize,
    /// llama.cpp's models folder, and Basalt's
    flow: FolderFlow,
    answers: Receiver<Answer>,
    packs: FolderFlow,
    pack_answers: Receiver<Answer>,
    /// Delete on the Strata tab
    strata: StrataDelete,
    /// the page was left while a Strata delete ran: it closes after it
    closing: bool,
    /// that delete's outcome has not been shown yet
    unseen: bool,
    cfg_path: PathBuf,
    state_path: PathBuf,
    favs: Vec<String>,
    sort: SortBy,
    /// contexts picked in the list and not used yet, by row id; the row whose context menu was opened last
    ctx_picks: HashMap<String, Option<i64>>,
    /// pictures picked in the list and not used yet, by row id
    vision_picks: HashMap<String, bool>,
    ctx_row: String,
    /// sampling values set in the list and not used yet, by row id; the row whose Tuning is open ("": none), and
    /// the wrong values typed there, by line: the text, and what is wrong with it
    word_picks: HashMap<String, Values>,
    tuning_row: String,
    tuning_wrong: BTreeMap<usize, (String, String)>,
    /// sizes the folder views do not know, by row id, and those asked for already
    sizes: HashMap<String, Option<u64>>,
    sized: RefCell<HashSet<String>>,
    /// each engine's models as last read on a worker; the read under way or last made (its engine, settings, time)
    shelves: HashMap<&'static str, (Vec<ShelfRow>, bool)>,
    shelf_busy: RefCell<HashMap<&'static str, Instant>>,
    shelf_read: RefCell<Option<(&'static str, PyValue, Instant)>>,
    /// a model of another engine picked while this one runs, or a restart of the one in use: (its row id, the
    /// question) waits for an answer, and whether it is a restart
    switch_ask: Option<(String, String)>,
    restart_ask: bool,
    /// why a pick was refused
    note: String,
    /// shows a file in its folder (open_folder::show; a test's recorder)
    show_file: Arc<dyn Fn(&std::path::Path) -> bool + Send + Sync>,
    dirty: Rc<Cell<bool>>,
    hub: Hub,
    hf_tx: Sender<HfMsg>,
    hf_rx: Receiver<HfMsg>,
    listing: Option<RepoListing>,
    /// the files ticked for download, in the order they were ticked; the batch left to download, and its size
    hf_picked: Vec<usize>,
    batch: Vec<HfFile>,
    batch_total: usize,
    /// a kept partial download of the one ticked file (bytes), read when it was ticked
    part_bytes: u64,
    /// the User-Agent the batch downloads with
    ua: String,
    listing_busy: bool,
    downloading: bool,
    stop: Arc<AtomicBool>,
    dl_status: String,
    dl_tone: i32,
    dl_frac: f32,
    /// the running download's progress (rate and time left) and the clock it is measured on
    progress: DownloadProgress,
    t0: Instant,
    free: Option<u64>,
    pack_free: Option<u64>,
    /// Check fit on a row, and when it answered ("14:32"; "": it has not)
    fit: FitCtl,
    fit_at: String,
}

fn tone(t: Tone) -> i32 {
    match t {
        Tone::Warn => 1,
        Tone::Error => 2,
        Tone::Info | Tone::Ok => 0,
    }
}

impl ModelsCtl {
    /// A fresh folder flow for `dest` and the channel its workers answer on.
    fn make_flow(dest: &str, files: Arc<dyn FolderFiles>, dirty: &Rc<Cell<bool>>)
        -> (FolderFlow, Receiver<Answer>) {
        let (tx, answers) = channel::<Answer>();
        let spawn = move |job: Job| {
            let tx = tx.clone();
            std::thread::Builder::new().name("models-folder".into()).spawn(move || {
                let _ = tx.send(job());
            }).is_ok()
        };
        let d = dirty.clone();
        let flow = FolderFlow::new(dest, files, Box::new(spawn)).on_change(Box::new(move || d.set(true)));
        (flow, answers)
    }

    /// The window opens again after a close: fresh folder views (the closed ones ignore every later answer) of the
    /// folders as they are set now; the download state (a download still running, its Cancel, its result) is kept,
    /// and with it the folder it writes to.
    pub fn reopen(&mut self, dest: &str, packs: &str) {
        let dest = if self.downloading { self.flow.dest_dir().to_string() } else { dest.to_string() };
        (self.flow, self.answers) = {
            let files = Arc::new(DiskFiles { cfg_path: self.cfg_path.clone() });
            Self::make_flow(&dest, files, &self.dirty)
        };
        let files = Arc::new(DiskPacks { cfg_path: self.cfg_path.clone() });
        (self.packs, self.pack_answers) = Self::make_flow(packs, files, &self.dirty);
        self.switch_ask = None;
        // contexts, pictures and sampling values picked and not used yet stay until they are in place (settle_picks)
        self.tuning_row.clear();
        self.tuning_wrong.clear();
        self.closing = false;
        if !self.unseen {
            self.strata.clear_message();
        }
        self.refresh();
    }

    /// Both folders read again, and every size and free space with them.
    pub fn refresh(&mut self) {
        self.flow.refresh();
        self.packs.refresh();
        self.sized.borrow_mut().clear();
        *self.shelf_read.borrow_mut() = None;
        self.note.clear();
        self.read_free();
    }

    /// Open the folder a listed model is in, with its file selected (on a worker; the model itself is never opened).
    pub fn open_folder(&mut self, id: &str) {
        self.note.clear();
        let listed = self.shelf().and_then(|(s, _)| s.iter().find(|s| s.id == id));
        let file = self.files().and_then(|f| f.rows().iter().find(|r| ntpath::normcase(&r.file.path) == id));
        let of = match (file, listed) {
            (Some(f), _) => Some(SizeOf::File(f.file.path.clone())),
            (None, Some(s)) => s.size_of.clone(),
            (None, None) => return, // no longer in the list
        };
        let (tx, show, id) = (self.hf_tx.clone(), self.show_file.clone(), id.to_string());
        let _ = std::thread::Builder::new().name("models-show".into()).spawn(move || {
            let _ = tx.send(HfMsg::Shown(show(&place_of(&id, of.as_ref()))));
        });
    }

    /// The folders' free space, read on a worker (a slow drive never holds the window); poll() takes it.
    fn read_free(&self) {
        for (packs, dest) in [(false, self.flow.dest_dir()), (true, self.packs.dest_dir())] {
            if dest.is_empty() {
                continue;
            }
            let (tx, dest) = (self.hf_tx.clone(), dest.to_string());
            let _ = std::thread::Builder::new().name("models-free".into()).spawn(move || {
                let _ = tx.send(HfMsg::Free(packs, hf::free_space(&dest)));
            });
        }
    }

    /// Read the sizes of rows no folder view knows (once each until the next refresh), on a worker.
    pub fn want_sizes(&self, shelf: &[ShelfRow]) {
        let mut sized = self.sized.borrow_mut();
        let want: Vec<(String, SizeOf)> = shelf
            .iter()
            .filter_map(|s| s.size_of.clone().map(|o| (s.id.clone(), o)))
            .filter(|(id, _)| !sized.contains(id))
            .collect();
        if want.is_empty() {
            return;
        }
        sized.extend(want.iter().map(|(id, _)| id.clone()));
        let tx = self.hf_tx.clone();
        let _ = std::thread::Builder::new().name("models-sizes".into()).spawn(move || {
            let read = |o: &SizeOf| match o {
                SizeOf::RunConfig(p) => agent_start_system::launchers::strata_model_size(p),
                SizeOf::File(p) => std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len()),
            };
            let _ = tx.send(HfMsg::Sizes(want.into_iter().map(|(id, o)| { let n = read(&o); (id, n) }).collect()));
        });
    }

    /// Read the tab's models on a worker (folders and launchers may sit on a slow drive): at once for another tab or
    /// changed settings, else again every few seconds. One read at a time for each engine; poll() takes it.
    pub fn want_shelf(&self, cfg: &PyValue) {
        let engine = self.engine();
        let fresh = self.shelf_read.borrow().as_ref().is_some_and(|(e, c, at)| {
            *e == engine && c == cfg && at.elapsed() < SHELF_EVERY
        });
        let busy = self.shelf_busy.borrow().get(engine).is_some_and(|at| at.elapsed() < SHELF_STUCK);
        if fresh || busy {
            return;
        }
        *self.shelf_read.borrow_mut() = Some((engine, cfg.clone(), Instant::now()));
        let (tx, cfg) = (self.hf_tx.clone(), cfg.clone());
        let spawned = std::thread::Builder::new().name("models-list".into()).spawn(move || {
            let (rows, ready) = crate::picker_ctl::shelf(&cfg, engine);
            let _ = tx.send(HfMsg::Shelf(engine, rows, ready));
        });
        if spawned.is_ok() {
            self.shelf_busy.borrow_mut().insert(engine, Instant::now());
        }
    }

    /// The tab's models as last read (None: not read yet), and whether its engine is set up.
    pub fn shelf(&self) -> Option<&(Vec<ShelfRow>, bool)> {
        self.shelves.get(self.engine())
    }

    pub fn sizes(&self) -> &HashMap<String, Option<u64>> {
        &self.sizes
    }

    pub fn favourites(&self) -> &[String] {
        &self.favs
    }

    /// The star of a row of the tab shown: kept in state.json at once.
    pub fn toggle_favourite(&mut self, id: &str) {
        let row = self.shelf().and_then(|(s, _)| s.iter().find(|s| s.id == id));
        let keys = models_page::fav_keys(self.engine(), id, row);
        models_page::toggle(&mut self.favs, &keys);
        let update = [(models_page::FAVOURITES_KEY, models_page::to_state(&self.favs))];
        if let Err(e) = config_store::save_state(&self.state_path, &update) {
            self.note = format!("The favourite could not be saved ({e}).");
        }
        self.dirty.set(true);
    }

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
    fn settle_picks(&mut self, engine: &str, rows: &[ShelfRow]) {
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

    /// The order of the list, for every engine.
    pub fn sort(&self) -> SortBy {
        self.sort
    }

    /// Another order picked: kept in state.json at once.
    pub fn set_sort(&mut self, by: SortBy) {
        if by == self.sort {
            return;
        }
        self.sort = by;
        self.note.clear();
        if let Err(e) = config_store::save_state(&self.state_path, &[(models_page::SORT_KEY, PyValue::Str(by.key()))]) {
            self.note = format!("The order could not be saved ({e}).");
        }
        self.dirty.set(true);
    }

    pub fn tab(&self) -> usize {
        self.tab
    }

    /// The tab's engine id.
    pub fn engine(&self) -> &'static str {
        ENGINES[self.tab].0
    }

    /// The outcome of a delete the page was left in waits to be read: the page opens on its tab, once.
    pub fn take_unseen(&mut self) -> bool {
        std::mem::take(&mut self.unseen)
    }

    /// Another engine's models are shown; a question left open is answered with Keep.
    pub fn set_tab(&mut self, i: usize) {
        if i < ENGINES.len() && i != self.tab {
            self.keep();
            self.tab = i;
            self.note.clear();
            self.dirty.set(true);
        }
    }

    /// The folder view of the tab shown (Strata has launchers, not a folder of files).
    pub fn files(&self) -> Option<&FolderFlow> {
        match self.engine() {
            "llama_cpp" => Some(&self.flow),
            "basalt" => Some(&self.packs),
            _ => None,
        }
    }

    fn files_mut(&mut self) -> Option<&mut FolderFlow> {
        match self.engine() {
            "llama_cpp" => Some(&mut self.flow),
            "basalt" => Some(&mut self.packs),
            _ => None,
        }
    }

    /// Delete on a row: the folder view's question about that very file.
    pub fn ask_delete(&mut self, id: &str) {
        self.note.clear();
        self.switch_ask = None;
        if self.engine() == "strata" {
            self.strata.ask(id);
            self.dirty.set(true);
        }
        let Some(f) = self.files_mut() else { return };
        let row = f.rows().iter().find(|r| ntpath::normcase(&r.file.path) == id).map(|r| r.id);
        if row.is_some() && f.choose(row) {
            f.ask();
        }
    }

    /// Use on a model of another engine while this one runs: asked first.
    pub fn ask_switch(&mut self, id: &str, question: String) {
        self.keep();
        self.note.clear();
        self.switch_ask = Some((id.to_string(), question));
        self.restart_ask = false;
        self.dirty.set(true);
    }

    /// Restart on the model in use: asked first.
    pub fn ask_restart(&mut self, id: &str, question: String) {
        self.ask_switch(id, question);
        self.restart_ask = true;
    }

    /// The question that is up is a restart's.
    pub fn asking_restart(&self) -> bool {
        self.restart_ask && self.switch_ask.is_some()
    }

    /// The row is the model its engine is set to start.
    pub fn is_current(&self, id: &str) -> bool {
        self.shelf().is_some_and(|(rows, _)| rows.iter().any(|r| r.current && r.id == id))
    }

    /// Keep: whatever question is open goes, nothing happens.
    pub fn keep(&mut self) {
        self.switch_ask = None;
        self.strata.keep();
        if let Some(f) = self.files_mut() {
            f.keep();
        }
        self.dirty.set(true);
    }

    /// A question is open (or its delete runs): nothing else is picked until it is answered.
    pub fn asking(&self) -> bool {
        self.switch_ask.is_some() || !self.strata.idle() || self.files().is_some_and(|f| f.asked().is_some())
    }

    /// The tab shown takes a delete question now.
    pub fn can_ask_delete(&self) -> bool {
        self.strata.idle() && self.files().is_none_or(|f| f.can_choose())
    }

    /// Yes: a delete starts here, unless a switch is on its way (`switching`: the file may be the model it goes to); a
    /// switch question hands back the row to switch to.
    pub fn confirm(&mut self, switching: bool) -> Option<String> {
        if let Some((id, _)) = self.switch_ask.take() {
            self.dirty.set(true);
            return Some(id);
        }
        if switching {
            self.keep();
            self.refuse("Not deleted: a switch of models is under way. Try again after it.".into());
            return None;
        }
        if self.engine() == "strata" {
            self.strata.confirm();
            self.dirty.set(true);
        }
        if let Some(f) = self.files_mut() {
            f.confirm();
        }
        None
    }

    pub fn refuse(&mut self, why: String) {
        self.note = why;
        self.dirty.set(true);
    }

    /// Something here would be cut short by the app exiting for an update: a download, a delete, or the delete
    /// question waiting for an answer.
    pub fn holds_exit(&self) -> bool {
        self.downloading
            || !self.strata.idle()
            || [&self.flow, &self.packs].iter().any(|f| f.busy() || f.asked().is_some())
    }

    /// A close that waited for a delete may go ahead now.
    pub fn close_pending_done(&mut self) -> bool {
        let waited = |f: &mut FolderFlow| f.closing() && !f.closed() && f.can_close() && f.close();
        let strata = self.closing && !self.strata.deleting();
        self.closing &= !strata;
        let done = waited(&mut self.flow) | waited(&mut self.packs) | strata;
        done && self.closed()
    }

    /// `dest`: llama.cpp's models folder; `packs`: Basalt's ("" when it has none); `home`: the app's data folder.
    pub fn new(dest: &str, packs: &str, home: &std::path::Path) -> Self {
        let dirty = Rc::new(Cell::new(true));
        let cfg_path = home.join("config.json");
        let (flow, answers) = Self::make_flow(dest, Arc::new(DiskFiles { cfg_path: cfg_path.clone() }), &dirty);
        let state_path = home.join("state.json");
        let (packs, pack_answers) =
            Self::make_flow(packs, Arc::new(DiskPacks { cfg_path: cfg_path.clone() }), &dirty);
        let state = config_store::load_state(&state_path);
        let (favs, sort) = (models_page::favourites_of(&state), models_page::sort_of(&state));
        let (hf_tx, hf_rx) = channel();
        let mut me = ModelsCtl {
            shelves: HashMap::new(), shelf_busy: RefCell::default(), shelf_read: RefCell::default(),
            tab: 0, packs, pack_answers, state_path, favs, sort, sizes: HashMap::new(), sized: RefCell::default(),
            ctx_picks: HashMap::new(), vision_picks: HashMap::new(), ctx_row: String::new(),
            word_picks: HashMap::new(), tuning_row: String::new(), tuning_wrong: BTreeMap::new(),
            strata: StrataDelete::new(Arc::new(DiskStrata { cfg_path: cfg_path.clone() })), closing: false,
            unseen: false,
            switch_ask: None, restart_ask: false, note: String::new(), pack_free: None,
            show_file: Arc::new(agent_start_system::open_folder::show),
            cfg_path, flow, answers, dirty, hub: Hub::default(), hf_tx, hf_rx,
            listing: None, hf_picked: Vec::new(), batch: Vec::new(),
            batch_total: 0, part_bytes: 0, ua: String::new(),
            fit: FitCtl::default(), fit_at: String::new(), listing_busy: false, downloading: false, stop: Arc::new(AtomicBool::new(false)), dl_status: String::new(),
            dl_tone: 0, dl_frac: -1.0, progress: DownloadProgress::default(), t0: Instant::now(), free: None,
        };
        me.refresh();
        me
    }

    /// Both folder views are closed and no Strata delete runs (the page was left).
    pub fn closed(&self) -> bool {
        !self.strata.deleting() && self.flow.closed() && self.packs.closed()
    }

    pub fn list_files(&mut self, repo: &str, ua: &str) {
        if self.listing_busy || self.downloading {
            return;
        }
        self.listing_busy = true;
        self.listing = None;
        (self.hf_picked, self.part_bytes) = (Vec::new(), 0);
        self.say("Asking Hugging Face…", 0);
        let (tx, hub, repo, ua) = (self.hf_tx.clone(), self.hub.clone(), repo.to_string(), ua.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(HfMsg::Listed(hf::list_files(&hub, &repo, &ua, 15.0)));
        });
        self.dirty.set(true);
    }

    pub fn hf_choose(&mut self, i: usize) {
        if self.downloading {
            return;
        }
        let Some(l) = self.listing.as_ref().filter(|l| l.files.get(i).is_some_and(|f| f.supported)) else { return };
        // several files at once (download_dialog: "Download 3 files"): a click ticks or unticks one
        match self.hf_picked.iter().position(|&k| k == i) {
            Some(at) => {
                self.hf_picked.remove(at);
            }
            None => self.hf_picked.push(i),
        }
        // one ticked file with a partial download this app kept: it can be discarded
        self.part_bytes = match self.hf_picked.as_slice() {
            [one] => hf::pending_part(self.flow.dest_dir(), &l.files[*one], l),
            _ => 0,
        };
        self.dirty.set(true);
    }

    pub fn download(&mut self, ua: &str) {
        if self.downloading || self.hf_picked.is_empty() {
            return;
        }
        let Some(l) = self.listing.as_ref() else { return };
        self.batch = self.hf_picked.iter().filter_map(|&i| l.files.get(i).cloned()).collect();
        self.batch_total = self.batch.len();
        self.ua = ua.to_string();
        self.start_next();
    }

    /// "File 2 of 3: name · " while a batch of several downloads ('' for one file).
    fn batch_prefix(&self, name: &str) -> String {
        if self.batch_total > 1 {
            format!("File {} of {}: {name} · ", self.batch_total - self.batch.len(), self.batch_total)
        } else {
            String::new()
        }
    }

    /// The next file of the batch, one at a time (each through hf_download's own checks).
    fn start_next(&mut self) {
        let Some(l) = self.listing.clone() else { return };
        if self.batch.is_empty() {
            return;
        }
        let f: HfFile = self.batch.remove(0);
        let ua = self.ua.clone();
        let dest = self.flow.dest_dir().to_string();
        // the folder is made only where hf_download may write at all (a local fixed drive); it checks again itself
        if !hf::is_local_fixed_path(&dest) {
            self.say("Models can only be saved to a folder on a local drive of this PC.", 2);
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&dest) {
            self.say(&format!("The models folder could not be made ({e})."), 2);
            return;
        }
        self.downloading = true;
        self.stop.store(false, Ordering::SeqCst);
        let kept = hf::pending_part(&dest, &f, &l);
        self.progress = DownloadProgress::start(kept as i64);
        let pre = self.batch_prefix(&f.name);
        self.say(&if kept > 0 { format!("{pre}Resuming {} at {}…", f.name, fmt_size(kept)) } else {
            format!("{pre}Downloading {}…", f.name)
        }, 0);
        let (tx, hub, stop, ua) = (self.hf_tx.clone(), self.hub.clone(), self.stop.clone(), ua.to_string());
        let spawned = std::thread::Builder::new().name("hf-download".into()).spawn(move || {
            let ptx = tx.clone();
            let mut progress = move |d: u64, t: u64| {
                let _ = ptx.send(HfMsg::Progress(d, t));
            };
            let r = hf::download(&hub, &l, &f, &dest, DownloadOpts { progress: Some(&mut progress), stop: Some(&stop),
                timeout_s: 30.0, deadline_s: None, user_agent: &ua });
            let _ = tx.send(HfMsg::Done(r));
        });
        if spawned.is_err() {
            self.downloading = false;
            self.batch.clear();
            self.say("The download could not be started.", 2);
        }
        self.dirty.set(true);
    }

    /// "Discard partial download": the kept part of the one ticked file goes, through hf_download's own discard
    /// (only this app's own .part and its note, proved as hf_download proves them; on a worker).
    pub fn discard_partial(&mut self) {
        let (Some(l), [one]) = (self.listing.clone(), self.hf_picked.as_slice()) else { return };
        if self.downloading || self.part_bytes == 0 {
            return;
        }
        let f = l.files[*one].clone();
        let (tx, dest) = (self.hf_tx.clone(), self.flow.dest_dir().to_string());
        self.part_bytes = 0;
        let _ = std::thread::Builder::new().name("hf-discard".into()).spawn(move || {
            let r = hf::discard_part(&dest, &f, Some(&l)).map(|()| f.name.clone());
            let _ = tx.send(HfMsg::Discarded(r));
        });
        self.dirty.set(true);
    }

    pub fn cancel_download(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.batch.clear(); // the rest of a batch is not started
    }

    fn say(&mut self, text: &str, t: i32) {
        self.dl_status = text.to_string();
        self.dl_tone = t;
        self.dl_frac = -1.0; // a plain line: no bar (the progress sets its own after)
        self.dirty.set(true);
    }

    /// UI thread: apply the workers' results. True when the window should redraw.
    pub fn poll(&mut self) -> bool {
        // Check fit: its answer, and the row's settings now (another one clears it)
        let fit_row = self.fit.shown().map(|(k, _)| k.id.clone());
        let now = fit_row.and_then(|id| self.fit_key(&id));
        if self.fit.poll() | self.fit.follow(now.as_ref()) {
            self.dirty.set(true);
        }
        match self.fit.shown() {
            Some((_, fit_ctl::State::Done(_))) if self.fit_at.is_empty() => {
                self.fit_at = usage_file::clock(usage_file::now_s());
            }
            Some((_, fit_ctl::State::Done(_))) => {}
            _ => self.fit_at.clear(),
        }
        while let Ok(a) = self.answers.try_recv() {
            self.flow.answer(a);
        }
        while let Ok(a) = self.pack_answers.try_recv() {
            self.packs.answer(a);
        }
        let (changed, ended) = self.strata.poll();
        if changed {
            self.dirty.set(true);
        }
        if ended {
            self.unseen = self.closing;
            // what is there, its size and the free space again; the outcome's line stays
            self.refresh();
        }
        while let Ok(m) = self.hf_rx.try_recv() {
            match m {
                HfMsg::Listed(r) => {
                    self.listing_busy = false;
                    match r {
                        Ok(l) => {
                            let n = l.files.iter().filter(|f| f.supported).count();
                            self.say(&format!("{} at {}: {n} file{} to choose from.", l.repo_id, &l.commit[..7],
                                if n == 1 { "" } else { "s" }), 0);
                            self.listing = Some(l);
                        }
                        Err(e) => self.say(&e.message, 2),
                    }
                }
                HfMsg::Progress(d, t) => {
                    self.progress.update(self.t0.elapsed().as_secs_f64(), d as i64, t as i64);
                    // under the bar: the figures without the share (the bar shows it)
                    let text = self.progress.bar_text();
                    if !text.is_empty() {
                        let name = self.batch_total.checked_sub(self.batch.len() + 1)
                            .and_then(|k| self.hf_picked.get(k))
                            .and_then(|&i| self.listing.as_ref().and_then(|l| l.files.get(i)))
                            .map(|f| f.name.clone()).unwrap_or_default();
                        let pre = self.batch_prefix(&name);
                        self.say(&format!("{pre}{text}"), 0);
                        self.dl_frac = self.progress.frac().map_or(-1.0, |f| f as f32);
                    }
                }
                HfMsg::Free(packs, n) => {
                    *(if packs { &mut self.pack_free } else { &mut self.free }) = n;
                    self.dirty.set(true);
                }
                HfMsg::Shelf(engine, rows, ready) => {
                    self.shelf_busy.borrow_mut().remove(engine);
                    self.settle_picks(engine, &rows);
                    let new = (rows, ready);
                    // drawn again only for a change, or to ask for the tab picked meanwhile
                    if self.shelves.get(engine) != Some(&new) || engine != self.engine() {
                        self.dirty.set(true);
                    }
                    self.shelves.insert(engine, new);
                }
                HfMsg::Shown(ok) => {
                    self.note = if ok { String::new() } else { "The model's folder could not be opened.".into() };
                    self.dirty.set(true);
                }
                HfMsg::Sizes(s) => {
                    self.sizes.extend(s);
                    self.dirty.set(true);
                }
                HfMsg::Discarded(r) => {
                    match r {
                        Ok(name) => self.say(&format!("Discarded the partial download of {name}."), 0),
                        Err(e) => self.say(&e.message, 2),
                    }
                    self.flow.refresh();
                }
                HfMsg::Done(r) => {
                    self.downloading = false;
                    let more = r.is_ok() && !self.batch.is_empty();
                    match r {
                        Ok(_) if more => {}
                        Ok(path) if self.batch_total > 1 => {
                            self.say(&format!("Saved {} files (sha256 verified), the last {}.", self.batch_total,
                                              ntpath::basename(&path)), 0);
                        }
                        Ok(path) => self.say(&format!("Saved {} (sha256 verified).", ntpath::basename(&path)), 0),
                        Err(e) if e.kind == Kind::Cancelled => self.say(&e.message, 1),
                        Err(e) => self.say(&e.message, 2),
                    }
                    if more {
                        self.start_next(); // the next file of the batch
                    } else {
                        self.batch.clear();
                        self.part_bytes = 0;
                    }
                    self.flow.refresh();
                    self.read_free(); // a fresh reading of the same folder
                }
            }
        }
        self.dirty.replace(false)
    }

    pub fn view(&self) -> View {
        let f = self.files();
        let (message, t) = f.map_or_else(|| self.strata.message(), |f| (f.message().0, tone(f.message().1)));
        let (message, t) = if self.note.is_empty() { (message, t) } else { (self.note.as_str(), 2) };
        let asked = f.and_then(|f| f.asked().filter(|_| !f.question().is_empty()).map(|a| (a, f.question())));
        let (asking, question) = match (&self.switch_ask, asked) {
            (Some((id, q)), _) => (id.clone(), q.clone()),
            (None, Some((a, q))) => (ntpath::normcase(&a.path), q.to_string()),
            _ => self.strata.question().unwrap_or_default(),
        };
        let hf_rows = self.listing.as_ref().map_or_else(Vec::new, |l| {
            l.files.iter().enumerate().map(|(i, h)| {
                let note = if h.supported { String::new() } else { "· not supported".into() };
                (h.name.clone(), fmt_size(h.size), note, h.supported && !self.downloading, self.hf_picked.contains(&i))
            }).collect()
        });
        View {
            folder: f.unwrap_or(&self.flow).dest_dir().to_string(),
            free: fmt_free(if self.engine() == "basalt" { self.pack_free } else { self.free }.map(|n| n as i64)),
            hint: f.map(|f| f.hint().to_string()).unwrap_or_default(),
            asking,
            question,
            confirm: match &self.switch_ask {
                Some(_) if self.restart_ask => "Restart",
                Some(_) => "Turn off and switch",
                None if self.strata.removes() => "Remove",
                None => "Delete for good",
            },
            deletes: self.switch_ask.is_none(),
            removes: self.switch_ask.is_none() && self.strata.removes(),
            message: message.to_string(),
            tone: t,
            hf_rows,
            can_download: !self.downloading && !self.listing_busy && !self.hf_picked.is_empty(),
            download_label: match self.hf_picked.len() {
                0 | 1 => "Download".into(),
                n => format!("Download {n} files"),
            },
            can_discard: !self.downloading && self.part_bytes > 0,
            downloading: self.downloading,
            dl_status: self.dl_status.clone(),
            dl_tone: self.dl_tone,
            dl_frac: self.dl_frac,
            fit_row: self.fit.shown().map(|(k, _)| k.id.clone()).unwrap_or_default(),
            fit_state: match self.fit.shown().map(|(_, s)| s) {
                None | Some(fit_ctl::State::Idle) => 0,
                Some(fit_ctl::State::Checking) => 1,
                Some(fit_ctl::State::Stopping) => 2,
                Some(fit_ctl::State::Done(_)) => 3,
                Some(fit_ctl::State::Failed(_)) => 4,
            },
            fit_short: match self.fit.shown().map(|(_, s)| s) {
                Some(fit_ctl::State::Done(a)) if self.fit_at.is_empty() => a.verdict.clone(),
                Some(fit_ctl::State::Done(a)) => format!("{}, {}", a.verdict, self.fit_at),
                _ => String::new(),
            },
            fit: match self.fit.shown() {
                Some((k, fit_ctl::State::Done(a))) => self.checked(k, a),
                Some((_, fit_ctl::State::Failed(why))) => {
                    Shown { verdict: "Couldn't check".into(), tone: 1, note: why.clone(), ..Shown::default() }
                }
                _ => Shown::default(),
            },
        }
    }

    /// An answer with what only the page knows in its Details: when it was given, and the pictures' file.
    fn checked(&self, key: &fit_ctl::Key, answer: &Shown) -> Shown {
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
    fn fit_key(&self, id: &str) -> Option<fit_ctl::Key> {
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

    /// The window closes: a running delete keeps the window (false); a download keeps running to its end.
    pub fn close(&mut self) -> bool {
        self.switch_ask = None;
        self.strata.keep();
        self.closing = self.strata.deleting();
        let (a, b) = (self.flow.close(), self.packs.close());
        a && b && !self.closing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_dir_prefers_the_launched_models_folder() {
        let tmp = std::env::temp_dir().join(format!("agentstart-dd-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let m = tmp.join("m.gguf");
        std::fs::write(&m, b"x").unwrap();
        let cfg = serde_json::json!({"launch_cmd": ["llama-server.exe", "-m", m.to_string_lossy()]});
        assert_eq!(download_dir(&cfg), tmp.to_string_lossy());
        let none = serde_json::json!({"launch_cmd": ["llama-server.exe", "-m", "missing.gguf"]});
        assert!(download_dir(&none).ends_with(r"Downloads\llama-models"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// A folder with two packs, and a config.json that starts A (parked behind another engine).
    fn pack_home(tag: &str) -> (PathBuf, String, String) {
        let tmp = std::env::temp_dir().join(format!("agentstart-packs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let real = agent_start_system::model_files::realpath(&tmp.to_string_lossy()).unwrap();
        let (a, b) = (ntpath::join(&real, "A.basalt"), ntpath::join(&real, "B.basalt"));
        std::fs::write(&a, b"aaaa").unwrap();
        std::fs::write(&b, b"bbbbbb").unwrap();
        std::fs::write(tmp.join("notes.txt"), b"x").unwrap();
        let cfg = serde_json::json!({"backend": "llama_cpp", "launch_cmd": [], "engine_profiles": {
            "basalt": {"launch_cmd": [r"D:\b\bin\basalt.exe", "serve", a, "--port", "8090"]}}});
        std::fs::write(tmp.join("config.json"), cfg.to_string()).unwrap();
        (tmp, a, b)
    }

    /// Basalt's delete on a real (temporary) folder: the pack the settings start stays, and so does every pack while
    /// the settings cannot be read; another pack goes, alone.
    #[test]
    fn a_pack_is_deleted_only_when_the_settings_do_not_start_it() {
        let (tmp, a, b) = pack_home("delete");
        let disk = DiskPacks { cfg_path: tmp.join("config.json") };
        let dir = tmp.to_string_lossy().into_owned();
        let files = disk.list_folder(&dir);
        assert_eq!(files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [a.clone(), b.clone()]);
        let none = BTreeSet::new();
        assert_eq!(disk.delete(&files[0], &dir, &none).unwrap_err().kind, FileKind::Selected);
        let bad = DiskPacks { cfg_path: tmp.join("bad.json") };
        std::fs::write(&bad.cfg_path, b"{not json").unwrap();
        assert_eq!(bad.delete(&files[1], &dir, &none).unwrap_err().kind, FileKind::Failed);
        assert!(std::path::Path::new(&a).is_file() && std::path::Path::new(&b).is_file(), "both still there");
        assert_eq!(disk.delete(&files[1], &dir, &none), Ok(6));
        assert!(std::path::Path::new(&a).is_file() && !std::path::Path::new(&b).exists(), "only B went");
        assert!(tmp.join("notes.txt").is_file());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// llama.cpp's delete on a real (temporary) folder, with another engine in use: no part of the model it is set to
    /// start goes, and nothing goes while the settings cannot be read; another file goes, alone.
    #[test]
    fn a_gguf_is_deleted_only_when_the_settings_do_not_start_it() {
        let tmp = std::env::temp_dir().join(format!("agentstart-gguf-sel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = tmp.to_string_lossy().into_owned();
        for n in ["S-00001-of-00002.gguf", "S-00002-of-00002.gguf", "other.gguf"] {
            std::fs::write(tmp.join(n), b"aaaa").unwrap();
        }
        let first = ntpath::join(&dir, "S-00001-of-00002.gguf").to_uppercase(); // spelled another way
        let cfg = serde_json::json!({"backend": "strata", "launch_cmd": [], "engine_profiles": {
            "llama_cpp": {"launch_cmd": [r"D:\l\llama-server.exe", "-m", first]}}});
        std::fs::write(tmp.join("config.json"), cfg.to_string()).unwrap();
        std::fs::write(tmp.join("bad.json"), b"{not json").unwrap();
        let disk = DiskFiles { cfg_path: tmp.join("config.json") };
        let bad = DiskFiles { cfg_path: tmp.join("bad.json") };
        let (files, none) = (disk.list_folder(&dir), BTreeSet::new());
        assert_eq!(files.len(), 3);
        for f in &files {
            assert_eq!(bad.delete(f, &dir, &none).unwrap_err().kind, FileKind::Failed);
            if f.name.starts_with("S-") {
                assert_eq!(disk.delete(f, &dir, &none).unwrap_err().kind, FileKind::Selected, "{}", f.name);
            }
            assert!(std::path::Path::new(&f.path).is_file());
        }
        let other = files.iter().find(|f| f.name == "other.gguf").unwrap();
        assert_eq!(disk.delete(other, &dir, &none), Ok(4));
        assert_eq!(disk.list_folder(&dir).len(), 2, "only that one went");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn the_order_is_kept() {
        let tmp = std::env::temp_dir().join(format!("agentstart-sort-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        assert_eq!(m.sort(), SortBy::Name);
        m.toggle_favourite("a");
        m.set_sort(SortBy::Drive);
        let again = ModelsCtl::new("", "", &tmp);
        assert_eq!((again.sort(), again.favourites().len()), (SortBy::Drive, 1), "beside the favourites");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// Open folder: the model's own file, not the launcher's, and only for a model in the list.
    #[test]
    fn open_folder_shows_the_models_file() {
        let tmp = std::env::temp_dir().join(format!("agentstart-show-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let (gguf, gone) = (tmp.join("b.gguf"), tmp.join("a.gguf"));
        std::fs::write(&gguf, b"x").unwrap();
        let run = tmp.join("run.json");
        std::fs::write(&run, serde_json::json!({"args": ["--native", gone, "--ple-gguf", gguf]}).to_string()).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        let (tx, shown) = channel();
        let tx = std::sync::Mutex::new(tx);
        m.show_file = Arc::new(move |p| { let _ = tx.lock().unwrap().send(p.to_path_buf()); false });
        let of = Some(SizeOf::RunConfig(run.to_string_lossy().into_owned()));
        let row = ShelfRow { id: r"c:\l\run-a.bat".into(), name: "a".into(), detail: String::new(), hint: String::new(),
                             current: false, size_of: of.clone(), missing: true, left: true, drive: String::new(),
                             folded: Vec::new(), note: String::new(), ctx: Vec::new(), ctx_now: None,
                             vision_possible: false, vision_on: false, projector: String::new(),
                             sampling: None };
        m.shelves.insert("strata", (vec![row], true));
        m.open_folder(r"c:\l\run-other.bat");
        m.open_folder(r"c:\l\run-a.bat");
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(shown.recv_timeout(wait).unwrap(), gguf, "the first file that is there; a row not listed: nothing");
        let t0 = Instant::now();
        while m.view().message.is_empty() && t0.elapsed() < wait {
            m.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(m.view().message.contains("could not be opened"));
        std::fs::remove_file(&gguf).unwrap();
        assert_eq!(place_of(r"c:\l\run-a.bat", of.as_ref()), PathBuf::from(r"c:\l\run-a.bat"), "no file left");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_picked_context_stays_until_it_is_in_place() {
        let tmp = std::env::temp_dir().join(format!("agentstart-ctx-picks-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        let row = |id: &str, now: i64| ShelfRow {
            id: id.into(), name: "a".into(), detail: String::new(), hint: String::new(), current: true, size_of: None,
            missing: false, left: true, drive: String::new(), folded: Vec::new(), note: String::new(),
            ctx: vec![Some(1), Some(2)], ctx_now: Some(now),
            vision_possible: false, vision_on: false, projector: String::new(),
            sampling: None };
        m.shelves.insert("strata", (vec![row("a", 1), row("b", 1)], true));
        m.open_context("a");
        assert_eq!(m.context_menu(), (vec![Some(1), Some(2)], 0));
        m.pick_context(1);
        assert_eq!((m.context_menu().1, m.ctx_picks().get("a")), (1, Some(&Some(2))));
        m.settle_picks("strata", &[row("a", 1)]);
        assert_eq!(m.ctx_picks().len(), 1, "read again, not in place yet (a switch asked about and kept off)");
        m.settle_picks("llama_cpp", &[row("x", 1)]);
        assert_eq!(m.ctx_picks().len(), 1, "another engine's list says nothing about it");
        m.settle_picks("strata", &[row("a", 2)]);
        assert!(m.ctx_picks().is_empty(), "in place");
        m.pick_context(1);
        m.settle_picks("strata", &[row("b", 1)]);
        assert!(m.ctx_picks().is_empty(), "its row went");
        m.open_context("b");
        m.pick_context(1);
        m.pick_context(0);
        assert!(m.ctx_picks().is_empty(), "back to what is set");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_picked_picture_stays_until_it_is_in_place() {
        let tmp = std::env::temp_dir().join(format!("agentstart-vision-picks-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        let row = |id: &str, now: bool, possible: bool| ShelfRow {
            id: id.into(), name: id.into(), detail: String::new(), hint: String::new(), current: true, size_of: None,
            missing: false, left: true, drive: String::new(), folded: Vec::new(), note: String::new(),
            ctx: Vec::new(), ctx_now: None, vision_possible: possible, vision_on: now,
            projector: String::new(), sampling: None };
        m.shelves.insert("strata", (vec![row("a", false, true), row("b", false, false)], true));
        m.pick_vision("a", true);
        assert_eq!(m.vision_picks().get("a"), Some(&true));
        m.pick_vision("b", true);
        assert!(!m.vision_picks().contains_key("b"), "a model without a projector cannot take the pick");
        m.pick_vision("a", false);
        assert!(m.vision_picks().is_empty(), "back to what is set");
        m.pick_vision("a", true);
        m.settle_picks("strata", &[row("a", false, true)]);
        assert_eq!(m.vision_picks().len(), 1, "not in place yet");
        m.settle_picks("llama_cpp", &[row("x", false, true)]);
        assert_eq!(m.vision_picks().len(), 1, "another engine's list says nothing about it");
        m.settle_picks("strata", &[row("a", true, true)]);
        assert!(m.vision_picks().is_empty(), "in place");
        m.pick_vision("a", true);
        m.settle_picks("strata", &[row("b", false, false)]);
        assert!(m.vision_picks().is_empty(), "its row went");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn basalt_context_pick_is_written_and_settled() {
        use crate::picker_ctl::test_basalt;
        let (tmp, _, _) = pack_home("ctx");
        let cfg = config_store::load_config(&tmp.join("config.json")).unwrap();
        let shelf = test_basalt::shelf(&cfg);
        let id = shelf.iter().find(|r| r.current).unwrap().id.clone();
        let mut m = ModelsCtl::new("", "", &tmp);
        m.set_tab(2);
        m.shelves.insert("basalt", (shelf, true));
        m.open_context(&id);
        let choices = m.context_menu().0;
        let i = choices.iter().position(|n| *n == Some(131072)).expect("Basalt context choices");
        m.pick_context(i);
        assert_eq!(m.ctx_picks().get(&id), Some(&Some(131072)));
        let write = test_basalt::write_context(&cfg, &id, 131072).expect("context write");
        let mut written = cfg.clone();
        write(&mut written);
        let args = agent_start_core::basalt_launch::configured_args(&written);
        assert_eq!(agent_start_core::basalt_launch::context_of(&args), Some(131072));
        m.settle_picks("basalt", &test_basalt::shelf(&written));
        assert!(m.ctx_picks().is_empty(), "the list says the pick is in place");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn check_fit_on_a_row_without_its_files_says_so() {
        let tmp = std::env::temp_dir().join(format!("agentstart-fit-gone-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        // in use, too: its past runs must not answer for files that are gone
        let row = ShelfRow { id: "a".into(), name: "a".into(), detail: String::new(), hint: String::new(),
                             current: true, size_of: None, missing: true, left: false, drive: String::new(),
                             folded: Vec::new(), note: String::new(), ctx: Vec::new(), ctx_now: None,
                             vision_possible: false, vision_on: false, projector: String::new(), sampling: None };
        m.shelves.insert("strata", (vec![row], true));
        m.check_fit(&PyValue::Dict(vec![]), "a", false, Arc::new(std::sync::Mutex::new(None)));
        let t0 = Instant::now();
        let mut drawn = false;
        while m.fit.busy() && t0.elapsed().as_secs() < 5 {
            m.dirty.set(false); // only what this tick finds
            drawn = m.tick(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let why = fit_ctl::State::Failed("The model's files are missing".into());
        assert_eq!(m.fit.shown().map(|(_, s)| s), Some(&why));
        assert!(drawn, "the tick that takes the answer asks for a redraw");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn picks_are_still_there_when_the_page_is_opened_again() {
        let tmp = std::env::temp_dir().join(format!("agentstart-picks-kept-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        let (mut now, mut want) = (Values::default(), Values::default());
        (now[4], want[4]) = (Some(1.0), Some(1.08));
        let row = |now: Values, ctx: i64| ShelfRow {
            id: "a".into(), name: "a".into(), detail: String::new(), hint: String::new(), current: true, size_of: None,
            missing: false, left: true, drive: String::new(), folded: Vec::new(), note: String::new(),
            ctx: vec![Some(1), Some(2)], ctx_now: Some(ctx),
            vision_possible: false, vision_on: false, projector: String::new(),
            sampling: Some(Sampling { file: Values::default(), now, keys: vec![4], card: None }) };
        m.shelves.insert("strata", (vec![row(now, 1)], true));
        m.open_context("a");
        m.pick_context(1);
        m.toggle_tuning("a");
        m.type_tuning(0, "1.08");
        m.close();
        m.reopen("", "");
        m.toggle_tuning("a");
        assert_eq!(m.tuning_lines()[0].1, "1.08", "not the value it started with");
        assert_eq!(m.ctx_picks().get("a"), Some(&Some(2)));
        m.settle_picks("strata", &[row(want, 2)]);
        assert!(m.word_picks().is_empty() && m.ctx_picks().is_empty(), "in place after the restart");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_restart_is_asked_in_its_own_words() {
        let tmp = std::env::temp_dir().join(format!("agentstart-ask-restart-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        m.ask_restart("a", "Restart?".into());
        assert!(m.asking() && m.asking_restart() && !m.view().deletes);
        assert_eq!(m.view().confirm, "Restart");
        m.keep();
        assert!(!m.asking() && !m.asking_restart());
        m.ask_switch("b", "Switch?".into());
        assert!(!m.asking_restart() && m.view().confirm == "Turn off and switch");
        assert_eq!(m.confirm(false).as_deref(), Some("b"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn sampling_values_are_set_line_by_line_and_wait_for_use() {
        let tmp = std::env::temp_dir().join(format!("agentstart-word-picks-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut m = ModelsCtl::new("", "", &tmp);
        let row = |id: &str, folded: &str, rep: Option<f64>| {
            let mut now = Values::default();
            now[4] = rep;
            let mut file = Values::default();
            file[4] = Some(1.07);
            ShelfRow {
                id: id.into(), name: "a".into(), detail: String::new(), hint: String::new(), current: true,
                size_of: None, missing: false, left: true, drive: String::new(), folded: vec![folded.into()],
                note: String::new(), ctx: Vec::new(), ctx_now: None,
                vision_possible: false, vision_on: false, projector: String::new(),
                sampling: Some(Sampling { file, now, keys: vec![0, 4], card: None }) }
        };
        m.shelves.insert("strata", (vec![row("a", "b", Some(1.07))], true));
        assert!(m.tuning_lines().is_empty() && !m.tuning_changed(), "none open");
        m.type_tuning(1, "1.1");
        assert!(m.word_picks().is_empty(), "nothing open, nothing set");
        m.toggle_tuning("a");
        let line = |m: &ModelsCtl, i: usize| m.tuning_lines().swap_remove(i);
        assert_eq!(m.tuning_lines().len(), 2);
        assert_eq!(line(&m, 0), ("Temperature", String::new(), String::new()));
        assert_eq!(line(&m, 1), ("Repetition penalty", "1.07".into(), String::new()));
        m.type_tuning(1, "1.1");
        m.step_tuning(1, true);
        assert_eq!((m.word_picks()["a"][4], m.tuning_changed()), (Some(1.11), true));
        // a value Strata would not start with: said, and the one before stays
        m.type_tuning(1, "0");
        let said = |m: &ModelsCtl| m.tuning_error("a").is_some() && m.tuning_error("other").is_none();
        assert!(said(&m) && m.word_picks()["a"][4] == Some(1.11));
        // … as it is typed, whatever is done on the other lines: Use waits until it is put right
        m.step_tuning(0, true);
        m.type_tuning(0, "9");
        m.type_tuning(0, "0.5");
        m.set_tab(1);
        m.set_tab(0);
        assert!(said(&m) && line(&m, 1).1 == "0" && !line(&m, 1).2.is_empty() && line(&m, 0).1 == "0.5");
        m.type_tuning(0, "");
        m.step_tuning(1, false);
        assert!(m.tuning_error("a").is_none() && m.word_picks()["a"][4] == Some(1.1));
        m.type_tuning(1, "x");
        m.reset_tuning();
        assert!(m.tuning_error("a").is_none() && m.word_picks().is_empty() && !m.tuning_changed());
        m.type_tuning(1, "1.1");
        m.type_tuning(9, "1");
        // read again: it waits; in place: done with. The row's other launcher stands for it then: still open
        m.settle_picks("strata", &[row("a", "b", Some(1.07))]);
        assert_eq!(m.word_picks().len(), 1);
        let after = vec![row("b", "a", Some(1.1))];
        m.settle_picks("strata", &after);
        assert!(m.word_picks().is_empty() && m.tuning_row() == "b");
        m.shelves.insert("strata", (after, true));
        m.reset_tuning();
        assert_eq!((m.word_picks()["b"][4], m.tuning_changed()), (Some(1.07), false), "back to the file's");
        m.type_tuning(1, "1.1");
        assert!(m.word_picks().is_empty(), "what is set already is no change");
        m.toggle_tuning("b");
        assert!(m.tuning_row().is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn tuning_shows_the_models_defaults_and_goes_back_to_them() {
        let tmp = std::env::temp_dir().join(format!("agentstart-word-defaults-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let text = include_str!("../../../../tests/fixtures/strata_defaults/http_api_0.1.83.txt");
        let run = agent_start_core::pyjson::loads(r#"{"arch": "ling32"}"#).unwrap();
        let card = agent_start_core::strata_defaults::parse(text).unwrap().card(&run);
        assert!(card.is_some());
        let mut file = Values::default();
        file[4] = Some(1.07);
        let row = |id: &str, file: Values, card| ShelfRow {
            id: id.into(), name: "a".into(), detail: String::new(), hint: String::new(), current: true,
            size_of: None, missing: false, left: true, drive: String::new(), folded: Vec::new(),
            note: String::new(), ctx: Vec::new(), ctx_now: None,
            vision_possible: false, vision_on: false, projector: String::new(),
            sampling: Some(Sampling { file, now: file, keys: vec![0, 4, 8], card }) };
        let mut m = ModelsCtl::new("", "", &tmp);
        let rows = vec![row("a", file, card), row("b", Values::default(), None), row("c", Values::default(), card)];
        m.shelves.insert("strata", (rows, true));
        assert!(m.tuning_defaults().is_empty() && !m.tuning_set(), "none open");
        m.toggle_tuning("a");
        assert_eq!(m.tuning_defaults(), ["0.6", "1", ""]);
        assert!(m.tuning_set() && !m.tuning_leaves_file(), "as the file has it");
        // the first step starts from the model's own default, not from the usual one
        m.step_tuning(0, true);
        assert_eq!(m.word_picks()["a"][0], Some(0.7));
        // one line back (its button types nothing), then all: the file's own value goes too
        m.type_tuning(0, "");
        assert!(m.word_picks().is_empty());
        m.type_tuning(0, "x");
        m.default_tuning();
        assert!(m.tuning_error("a").is_none() && m.word_picks()["a"] == Values::default() && !m.tuning_set());
        assert!(m.tuning_leaves_file(), "the launcher's own values are one click away");
        m.reset_tuning();
        assert!(m.word_picks().is_empty() && !m.tuning_leaves_file());
        // defaults that are not known: said by no number, and the first step starts where it did
        m.toggle_tuning("b");
        assert_eq!(m.tuning_defaults(), ["", "", ""]);
        m.step_tuning(0, true);
        assert_eq!(m.word_picks()["b"][0], Some(1.1));
        // a file without values: its values are the defaults, one Reset is enough
        m.toggle_tuning("c");
        m.step_tuning(0, false);
        assert!(m.word_picks()["c"][0] == Some(0.5) && m.tuning_set() && !m.tuning_leaves_file());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// llama.cpp's folder holds the model Strata is parked with: named only in Strata's run config, and still kept.
    #[test]
    fn a_gguf_strata_is_set_to_start_stays_on_the_llama_tab() {
        let tmp = std::env::temp_dir().join(format!("agentstart-gguf-strata-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = agent_start_system::model_files::realpath(&tmp.to_string_lossy()).unwrap();
        for n in ["strata.gguf", "other.gguf"] {
            std::fs::write(tmp.join(n), b"aaaa").unwrap();
        }
        let run = ntpath::join(&dir, "run.json");
        std::fs::write(&run, serde_json::json!({"args": ["--native", ntpath::join(&dir, "strata.gguf")]}).to_string())
            .unwrap();
        let cfg = serde_json::json!({"backend": "llama_cpp", "launch_cmd": [], "engine_profiles": {"strata": {
            "launch_cmd": [r"C:\s\python.exe", r"C:\s\serve\server.py", "--config", run]}}});
        std::fs::write(tmp.join("config.json"), cfg.to_string()).unwrap();
        let disk = DiskFiles { cfg_path: tmp.join("config.json") };
        let files = disk.list_folder(&dir);
        let by = |n: &str| files.iter().find(|f| f.name == n).unwrap();
        assert_eq!(disk.delete(by("strata.gguf"), &dir, &BTreeSet::new()).unwrap_err().kind, FileKind::Selected);
        assert_eq!(disk.delete(by("other.gguf"), &dir, &BTreeSet::new()), Ok(4));
        assert!(tmp.join("strata.gguf").is_file());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// A read of one engine's list that never answers holds back neither another engine's nor, for ever, its own.
    #[test]
    fn a_stuck_list_read_does_not_block_the_others() {
        let (tmp, ..) = pack_home("stuck");
        let m = ModelsCtl::new("", "", &tmp);
        let cfg = agent_start_core::pyjson::from_serde(&serde_json::json!({}));
        let started = |m: &ModelsCtl| m.shelf_read.borrow_mut().take().is_some();
        m.shelf_busy.borrow_mut().insert("llama_cpp", Instant::now());
        m.want_shelf(&cfg); // the first tab: Strata
        assert!(started(&m), "another engine's read does not matter");
        m.shelf_busy.borrow_mut().insert(m.engine(), Instant::now());
        m.want_shelf(&cfg);
        assert!(!started(&m), "its own still runs");
        if let Some(old) = Instant::now().checked_sub(SHELF_STUCK) {
            m.shelf_busy.borrow_mut().insert(m.engine(), old);
            m.want_shelf(&cfg);
            assert!(started(&m), "given up on");
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn tabs_questions_and_favourites() {
        let (tmp, _, b) = pack_home("tabs");
        let dir = tmp.to_string_lossy().into_owned();
        let mut m = ModelsCtl::new(&dir, &dir, &tmp);
        let t0 = Instant::now();
        while m.flow.busy() || m.packs.busy() {
            m.poll();
            assert!(t0.elapsed().as_secs() < 20, "the folders are read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let basalt = ENGINES.iter().position(|(id, _)| *id == "basalt").unwrap();
        m.set_tab(basalt);
        assert_eq!(m.files().unwrap().rows().len(), 2);
        // the question names the row clicked; another tab or Keep answers it with nothing
        let id = ntpath::normcase(&b);
        let busy = m.files().unwrap().rows().iter().any(|r| !r.selectable); // a Basalt of unknown pack runs here
        if !busy {
            m.ask_delete(&id);
            let v = m.view();
            assert!(v.asking == id && v.question.contains("B.basalt") && v.deletes, "{}", v.question);
            assert!(m.holds_exit() && m.asking(), "an update waits for the answer");
            assert_eq!(m.confirm(true), None);
            assert!(!m.asking() && m.view().message.contains("Not deleted"), "a switch is on its way");
            assert!(std::path::Path::new(&b).is_file());
            m.ask_delete(&id);
            assert!(m.asking());
            m.set_tab(0);
            assert!(m.view().question.is_empty() && m.files().is_none(), "Strata has no files to delete");
            m.set_tab(basalt);
            assert!(m.view().question.is_empty());
        }
        m.ask_delete("no such row");
        assert!(m.view().question.is_empty());
        // a switch of engines: yes hands the row back, and starts no delete
        m.ask_switch(&id, "Turn it off?".into());
        assert!(!m.view().deletes && m.view().confirm == "Turn off and switch");
        assert!(m.asking());
        assert_eq!(m.confirm(false), Some(id.clone()));
        assert!(!m.asking());
        assert_eq!(m.confirm(false), None);
        assert!(std::path::Path::new(&b).is_file());
        // favourites are there again after a restart
        m.toggle_favourite(&id);
        let m2 = ModelsCtl::new(&dir, &dir, &tmp);
        assert_eq!(m2.favourites(), [models_page::fav_key("basalt", &b)]);
        assert!(m.close() && m.closed());
        drop(m2);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// Delete on the Strata tab: asked in place, gone with Keep or another tab, and the page waits for a delete.
    #[test]
    fn a_strata_delete_is_asked_first_and_holds_the_page() {
        let (tmp, ..) = pack_home("strata");
        let mut m = ModelsCtl::new("", "", &tmp);
        let fake = Arc::new(crate::strata_delete::tests::FakeStrata::default());
        m.strata = StrataDelete::new(fake.clone());
        let strata = ENGINES.iter().position(|(id, _)| *id == "strata").unwrap();
        m.set_tab(strata);
        let until = |m: &mut ModelsCtl, what: &dyn Fn(&ModelsCtl) -> bool| {
            let t0 = Instant::now();
            while !what(m) {
                m.poll();
                assert!(t0.elapsed().as_secs() < 20);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let asked = |m: &ModelsCtl| !m.view().question.is_empty();
        m.ask_delete("a");
        until(&mut m, &asked);
        assert!(m.view().asking == "a" && m.view().deletes && m.asking() && m.holds_exit() && !m.can_ask_delete());
        m.set_tab((strata + 1) % ENGINES.len());
        assert!(!asked(&m) && !m.asking(), "another tab answers Keep");
        m.set_tab(strata);
        m.ask_delete("a");
        until(&mut m, &asked);
        assert_eq!(m.confirm(true), None);
        assert!(!asked(&m) && m.view().message.contains("Not deleted"), "a switch is on its way");
        assert!(fake.ran.lock().unwrap().is_empty());
        m.ask_delete("a");
        until(&mut m, &asked);
        assert_eq!(m.confirm(false), None);
        assert!(!m.close() && !m.closed() && m.holds_exit(), "the page waits for it");
        let t0 = Instant::now();
        while !m.close_pending_done() {
            m.poll();
            assert!(t0.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(m.closed());
        assert_eq!(*fake.ran.lock().unwrap(), ["a"]);
        m.reopen("", "");
        assert!(m.take_unseen() && !m.take_unseen());
        assert!(m.view().message.contains("Deleted a.gguf"), "still there to read");
        m.close();
        m.reopen("", "");
        assert!(m.view().message.is_empty(), "but only once");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn several_files_are_ticked_and_downloaded_one_after_another() {
        use agent_start_core::hf_download::{FileKind, HfFile, RepoListing};
        let tmp = std::env::temp_dir().join(format!("agentstart-batch-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let file = |n: &str| HfFile { path: n.into(), name: n.into(), size: 10, sha256: "0".repeat(64),
                                      kind: FileKind::Model, supported: true, note: String::new() };
        let mut m = ModelsCtl::new(&tmp.to_string_lossy(), "", &tmp);
        m.listing = Some(RepoListing { repo_id: "u/r".into(), commit: "a".repeat(40),
                                       files: vec![file("a.gguf"), file("b.gguf"), file("c.gguf")] });
        m.hf_choose(0);
        assert_eq!(m.view().download_label, "Download");
        m.hf_choose(2);
        assert_eq!(m.view().download_label, "Download 2 files");
        m.hf_choose(0);
        m.hf_choose(1);
        assert_eq!(m.hf_picked, vec![2, 1], "in the order ticked");
        assert!(!m.view().can_discard, "no partial download kept");
        // the batch's line while file 1 of 2 runs
        m.batch = vec![file("b.gguf")];
        m.batch_total = 2;
        assert_eq!(m.batch_prefix("c.gguf"), "File 1 of 2: c.gguf · ");
        m.cancel_download();
        assert!(m.batch.is_empty(), "Cancel drops the rest of the batch");
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
