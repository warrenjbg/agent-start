//! The Models page's side of the app: the real [`FolderFiles`] (model_files on this PC's disk) for llama.cpp's files
//! and for Basalt's packs, a folder flow (core::folder_flow) for each, the favourites and sizes, and one
//! Hugging Face download at a time (system::hf_download) on a worker thread.
//!
//! Every file operation goes through model_files (list, serving scan, the one delete) or hf_download (its own
//! proven parts only). Workers send their results back over a channel; the window's timer calls [`ModelsCtl::poll`]
//! on the UI thread, which applies them and redraws.

mod download;
#[cfg(test)]
mod tests;
mod tuning;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use agent_start_core::config_store;
use agent_start_core::download_fmt::DownloadProgress;
use agent_start_core::fit_answer::Shown;
use agent_start_core::folder_flow::{Answer, FolderFiles, FolderFlow, Job, Tone};
use agent_start_core::hf_download::{HfError, HfFile, Hub, RepoListing};
use agent_start_core::model_files::{self, Family, Kind as FileKind, ModelFile, ModelFileError};
use agent_start_core::model_sort::SortBy;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_sampling::Values;
use agent_start_system::hf_download as hf;
use agent_start_system::model_files::{WinModelFs, basalt_servers, llama_servers};

use crate::fit_ctl::FitCtl;
use crate::models_page;
use crate::picker_ctl::{ENGINES, ShelfRow, SizeOf};
use crate::strata_delete::{DiskStrata, StrataDelete};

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

    /// The window closes: a running delete keeps the window (false); a download keeps running to its end.
    pub fn close(&mut self) -> bool {
        self.switch_ask = None;
        self.strata.keep();
        self.closing = self.strata.deleting();
        let (a, b) = (self.flow.close(), self.packs.close());
        a && b && !self.closing
    }
}
