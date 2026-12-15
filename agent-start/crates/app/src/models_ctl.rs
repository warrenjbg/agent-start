//! The models window's side of the app: the real [`FolderFiles`] (model_files on this PC's disk), the folder view's
//! flow (core::folder_flow), and one Hugging Face download at a time (system::hf_download) on a worker thread.
//!
//! Every file operation goes through model_files (list, serving scan, the one delete) or hf_download (its own
//! proven parts only). Workers send their results back over a channel; the window's timer calls [`ModelsCtl::poll`]
//! on the UI thread, which applies them and redraws.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use agent_start_core::download_fmt::{DownloadProgress, fmt_free};
use agent_start_core::folder_flow::{Answer, FolderFiles, FolderFlow, Job, Tone, fmt_size};
use agent_start_core::hf_download::{HfError, HfFile, Hub, Kind, RepoListing};
use agent_start_core::model_files::{self, ModelFile, ModelFileError};
use agent_start_core::ntpath;
use agent_start_system::hf_download::{self as hf, DownloadOpts};
use agent_start_system::model_files::{WinModelFs, llama_servers};

/// model_files on the real disk. delete is model_files::delete and nothing else.
pub struct DiskFiles;

impl FolderFiles for DiskFiles {
    fn list_folder(&self, dest: &str) -> Vec<ModelFile> {
        model_files::list_folder(dest, &WinModelFs)
    }
    fn serving_paths(&self) -> BTreeSet<String> {
        model_files::serving_paths(&llama_servers(), &WinModelFs)
    }
    fn is_served(&self, path: &str, keys: &BTreeSet<String>) -> bool {
        model_files::is_served(path, keys, &WinModelFs)
    }
    fn delete(&self, file: &ModelFile, folder: &str, serving: &BTreeSet<String>) -> Result<u64, ModelFileError> {
        model_files::delete(file, folder, serving, &WinModelFs)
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

enum HfMsg {
    Listed(Result<RepoListing, HfError>),
    Progress(u64, u64),
    Done(Result<String, HfError>),
    /// the models folder's free space (read on a worker; None: unknown)
    Free(Option<u64>),
}

/// What the window shows (a snapshot taken after each change).
pub struct View {
    pub folder: String,
    /// "212 GB free" beside the folder ('' when unknown)
    pub free: String,
    pub rows: Vec<(String, String, String, bool, bool)>,
    pub hint: String,
    pub can_delete: bool,
    pub question: String,
    pub message: String,
    pub tone: i32,
    pub hf_rows: Vec<(String, String, String, bool, bool)>,
    pub can_download: bool,
    pub downloading: bool,
    pub dl_status: String,
    pub dl_tone: i32,
}

pub struct ModelsCtl {
    flow: FolderFlow,
    answers: Receiver<Answer>,
    dirty: Rc<Cell<bool>>,
    hub: Hub,
    hf_tx: Sender<HfMsg>,
    hf_rx: Receiver<HfMsg>,
    listing: Option<RepoListing>,
    hf_chosen: Option<usize>,
    listing_busy: bool,
    downloading: bool,
    stop: Arc<AtomicBool>,
    dl_status: String,
    dl_tone: i32,
    /// the running download's progress (rate and time left) and the clock it is measured on
    progress: DownloadProgress,
    t0: Instant,
    free: Option<u64>,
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
    fn make_flow(dest: &str, dirty: &Rc<Cell<bool>>) -> (FolderFlow, Receiver<Answer>) {
        let (tx, answers) = channel::<Answer>();
        let spawn = move |job: Job| {
            let tx = tx.clone();
            std::thread::Builder::new().name("models-folder".into()).spawn(move || {
                let _ = tx.send(job());
            }).is_ok()
        };
        let d = dirty.clone();
        let flow = FolderFlow::new(dest, Arc::new(DiskFiles), Box::new(spawn)).on_change(Box::new(move || d.set(true)));
        (flow, answers)
    }

    /// The window opens again after a close: a fresh folder view (the closed one ignores every later answer); the
    /// download state (a download still running, its Cancel, its result) is kept.
    pub fn reopen(&mut self) {
        let dest = self.flow.dest_dir().to_string();
        (self.flow, self.answers) = Self::make_flow(&dest, &self.dirty);
        self.flow.refresh();
        self.read_free();
    }

    /// The folder's free space, read on a worker (a slow drive never holds the window); poll() takes it.
    fn read_free(&self) {
        let (tx, dest) = (self.hf_tx.clone(), self.flow.dest_dir().to_string());
        let _ = std::thread::Builder::new().name("models-free".into()).spawn(move || {
            let _ = tx.send(HfMsg::Free(hf::free_space(&dest)));
        });
    }

    /// Something here would be cut short by the app exiting for an update: a download, a delete, or the delete
    /// question waiting for an answer.
    pub fn holds_exit(&self) -> bool {
        self.downloading || self.flow.busy() || self.flow.asked().is_some()
    }

    /// A close that waited for a delete may go ahead now.
    pub fn close_pending_done(&mut self) -> bool {
        self.flow.closing() && !self.flow.closed() && self.flow.can_close() && self.flow.close()
    }

    pub fn new(dest: &str) -> Self {
        let dirty = Rc::new(Cell::new(true));
        let (flow, answers) = Self::make_flow(dest, &dirty);
        let (hf_tx, hf_rx) = channel();
        let mut me = ModelsCtl {
            flow, answers, dirty, hub: Hub::default(), hf_tx, hf_rx, listing: None, hf_chosen: None,
            listing_busy: false, downloading: false, stop: Arc::new(AtomicBool::new(false)), dl_status: String::new(),
            dl_tone: 0, progress: DownloadProgress::default(), t0: Instant::now(), free: None,
        };
        me.flow.refresh();
        me.read_free();
        me
    }

    pub fn flow(&mut self) -> &mut FolderFlow {
        &mut self.flow
    }

    /// The window's row index -> the flow's row id.
    pub fn choose(&mut self, i: usize) {
        let id = self.flow.rows().get(i).map(|r| r.id);
        if id.is_some() {
            self.flow.choose(id);
        }
    }

    pub fn list_files(&mut self, repo: &str, ua: &str) {
        if self.listing_busy || self.downloading {
            return;
        }
        self.listing_busy = true;
        self.listing = None;
        self.hf_chosen = None;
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
        if self.listing.as_ref().is_some_and(|l| l.files.get(i).is_some_and(|f| f.supported)) {
            self.hf_chosen = Some(i);
            self.dirty.set(true);
        }
    }

    pub fn download(&mut self, ua: &str) {
        if self.downloading {
            return;
        }
        let (Some(l), Some(i)) = (self.listing.clone(), self.hf_chosen) else { return };
        let f: HfFile = l.files[i].clone();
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
        self.say(&if kept > 0 { format!("Resuming {} at {}…", f.name, fmt_size(kept)) } else {
            format!("Downloading {}…", f.name)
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
            self.say("The download could not be started.", 2);
        }
        self.dirty.set(true);
    }

    pub fn cancel_download(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn say(&mut self, text: &str, t: i32) {
        self.dl_status = text.to_string();
        self.dl_tone = t;
        self.dirty.set(true);
    }

    /// UI thread: apply the workers' results. True when the window should redraw.
    pub fn poll(&mut self) -> bool {
        while let Ok(a) = self.answers.try_recv() {
            self.flow.answer(a);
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
                    let text = self.progress.text();
                    if !text.is_empty() {
                        self.say(&text, 0);
                    }
                }
                HfMsg::Free(n) => {
                    self.free = n;
                    self.dirty.set(true);
                }
                HfMsg::Done(r) => {
                    self.downloading = false;
                    match r {
                        Ok(path) => self.say(&format!("Saved {} (sha256 verified).", ntpath::basename(&path)), 0),
                        Err(e) if e.kind == Kind::Cancelled => self.say(&e.message, 1),
                        Err(e) => self.say(&e.message, 2),
                    }
                    self.flow.refresh();
                    self.read_free(); // a fresh reading of the same folder
                }
            }
        }
        self.dirty.replace(false)
    }

    pub fn view(&self) -> View {
        let f = &self.flow;
        let chosen = f.chosen();
        let rows = f.rows().iter()
            .map(|r| (r.name.clone(), r.size_text.clone(), r.note.clone(), r.selectable, Some(r.id) == chosen))
            .collect();
        let (message, t) = f.message();
        let hf_rows = self.listing.as_ref().map_or_else(Vec::new, |l| {
            l.files.iter().enumerate().map(|(i, h)| {
                let note = if h.supported { String::new() } else { "· not supported".into() };
                (h.name.clone(), fmt_size(h.size), note, h.supported && !self.downloading, Some(i) == self.hf_chosen)
            }).collect()
        });
        View {
            folder: f.dest_dir().to_string(),
            free: fmt_free(self.free.map(|n| n as i64)),
            rows,
            hint: f.hint().to_string(),
            can_delete: f.can_delete(),
            question: f.question().to_string(),
            message: message.to_string(),
            tone: tone(t),
            hf_rows,
            can_download: !self.downloading && !self.listing_busy && self.hf_chosen.is_some(),
            downloading: self.downloading,
            dl_status: self.dl_status.clone(),
            dl_tone: self.dl_tone,
        }
    }

    /// The window closes: a running delete keeps the window (false); a download keeps running to its end.
    pub fn close(&mut self) -> bool {
        self.flow.close()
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
}

/// Draws the models window offscreen (Slint's software renderer, no window, no process) into a BMP for review.
/// Run on demand: `cargo test -p agent-start models_window_picture -- --ignored`; the picture goes to
/// AGENT_START_SHOT (a .bmp path).
#[cfg(test)]
mod picture {
    use crate::{FileRow, ModelsWindow};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
    use slint::platform::{Platform, WindowAdapter};
    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::rc::Rc;

    struct Offscreen(Rc<MinimalSoftwareWindow>);

    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn row(name: &str, size: &str, note: &str, selectable: bool, chosen: bool) -> FileRow {
        FileRow { name: name.into(), size: size.into(), note: note.into(), selectable, chosen }
    }

    #[test]
    #[ignore]
    fn models_window_picture() {
        let Ok(out) = std::env::var("AGENT_START_SHOT") else { return };
        let (w, h) = (520u32, 640u32);
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(win.clone()))).unwrap();
        let ui = ModelsWindow::new().unwrap();
        ui.set_folder(r"C:\Users\me\Downloads\llama-models".into());
        ui.set_rows(ModelRc::new(VecModel::from(vec![
            row("Qwen3-30B-A3B-Q4_K_M.gguf", "17.3 GB", "", true, true),
            row("gemma-3-12b-it-Q4_K_M.gguf", "6.8 GB", "· in use by llama.cpp", false, false),
            row("mmproj-gemma-3-12b-f16.gguf", "815 MB", "", true, false),
        ])));
        ui.set_question("Delete Qwen3-30B-A3B-Q4_K_M.gguf (17.3 GB) for good? This cannot be undone.".into());
        ui.set_message("".into());
        ui.set_repo("unsloth/Qwen3-30B-A3B-GGUF".into());
        ui.set_hf_rows(ModelRc::new(VecModel::from(vec![
            row("Qwen3-30B-A3B-Q4_K_M.gguf", "17.3 GB", "", true, true),
            row("Qwen3-30B-A3B-Q8_0.gguf", "30.3 GB", "", true, false),
            row("Qwen3-30B-A3B-BF16-00001-of-00002.gguf", "57.0 GB", "· not supported", false, false),
        ])));
        ui.set_can_download(false);
        ui.set_downloading(true);
        ui.set_free("212 GB free".into());
        ui.set_dl_status("4.1 of 17.3 GB · 23% · 41 MB/s · about 5 min left".into());
        win.set_size(slint::PhysicalSize::new(w, h));
        ui.show().unwrap();
        let mut buf = vec![Rgb565Pixel(0); (w * h) as usize];
        win.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        // 24-bit BMP, bottom-up
        let row_bytes = (w * 3).div_ceil(4) * 4;
        let mut bmp = Vec::new();
        let size = 54 + row_bytes * h;
        bmp.extend(b"BM");
        bmp.extend(size.to_le_bytes());
        bmp.extend(0u32.to_le_bytes());
        bmp.extend(54u32.to_le_bytes());
        bmp.extend(40u32.to_le_bytes());
        bmp.extend((w as i32).to_le_bytes());
        bmp.extend((h as i32).to_le_bytes());
        bmp.extend(1u16.to_le_bytes());
        bmp.extend(24u16.to_le_bytes());
        bmp.extend([0u8; 24]);
        for y in (0..h).rev() {
            let mut line = Vec::new();
            for x in 0..w {
                let p = buf[(y * w + x) as usize].0;
                let (r, g, b) = (((p >> 11) & 31) << 3, ((p >> 5) & 63) << 2, (p & 31) << 3);
                line.extend([b as u8, g as u8, r as u8]);
            }
            line.resize(row_bytes as usize, 0);
            bmp.extend(line);
        }
        std::fs::write(out, bmp).unwrap();
    }
}
