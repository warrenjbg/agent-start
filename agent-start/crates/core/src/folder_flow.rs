//! FolderFlow: the "In this folder" view of the download window, without a window (folder_flow.py).
//!
//! The view lists the .gguf files of the models folder with their sizes and deletes, for good, the one file the user
//! chose and confirmed. Every file operation is model_files': this module calls `list_folder`, `serving_paths`,
//! `is_served` and `delete` through [`FolderFiles`] (the app passes the real model_files on the real disk; the tests a
//! fake) and nothing else. It never removes, renames or writes a file itself.
//!
//! Rules:
//!   * One action at a time: reading the folder (`Reading`), the question (`Asking`), a delete (`Deleting`).
//!   * Every FolderFiles call runs in a [`Job`] the app runs on a worker; its [`Answer`] comes back to the UI thread
//!     through [`FolderFlow::answer`]; the view redraws from the public state on `on_change`. The answer of an older
//!     request (another read, the window closed) is dropped: a sequence number for the reads, `closed` for all.
//!   * A file a running llama-server was started with is listed greyed with a note, and cannot be chosen.
//!   * The question names the file and its size. Delete for good passes `delete` the very file the question named,
//!     the folder it was listed from, and the serving set read on the worker after the button was pressed. There is
//!     never a second attempt and never another file. Afterwards the folder is read again.
//!   * Rows are told apart by an id given at listing time (Python compares the objects themselves), so a row of an
//!     older listing, or an equal copy of a file, is never "the chosen row".
//!   * The state is private (read through the getters): no view code can change the folder, the rows or the choice
//!     between the question and Delete for good.
//!   * A panic in a FolderFiles call or a callback is not caught (the release build aborts on panic): the real
//!     model_files calls never panic, they return nothing or a refusal (Python logs an exception here instead).

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::model_files::{Kind, ModelFile, ModelFileError};
use crate::ntpath;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;
pub const IN_USE_NOTE: &str = "· in use by llama.cpp";
pub const UNEXPECTED: &str = "Deleting failed unexpectedly; see the log.";
pub const READ_FAILED: &str = "Reading the folder failed unexpectedly; see the log.";
pub const HINT_EMPTY: &str = "No .gguf files in this folder.";
pub const HINT_READING: &str = "Reading the folder…";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Reading,
    Asking,
    Deleting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warn,
    Error,
    Ok,
}

/// '12.2 GB' (GB = 1024^3 bytes, as Explorer and the model list show it); '922 MB' below 1 GB (at least 1 MB).
pub fn fmt_size(n: u64) -> String {
    if n >= GIB {
        return format!("{:.1} GB", n as f64 / GIB as f64);
    }
    // Python's round(): half to even
    let mb = (n as f64 / MIB as f64).round_ties_even() as u64;
    format!("{} MB", mb.max(1))
}

/// The confirmation sentence for file: its name and its size. name_limit shortens a very long name (the window's
/// room); the flow's own `question` always carries the full name.
pub fn question_for(file: &ModelFile, name_limit: Option<usize>) -> String {
    let mut name = file.name.clone();
    let n = name.chars().count();
    if let Some(limit) = name_limit
        && 1 < limit
        && limit < n
    {
        name = name.chars().take(limit - 1).collect::<String>() + "…";
    }
    format!("Delete {name} ({}) for good? This cannot be undone.", fmt_size(file.size))
}

/// One .gguf file of the folder, as shown.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderRow {
    /// unique per listing row (never reused)
    pub id: u64,
    pub file: ModelFile,
    pub name: String,
    /// '' or '· in use by llama.cpp'
    pub note: String,
    pub size_text: String,
    /// false for a file a running llama-server serves
    pub selectable: bool,
}

/// model_files as the flow uses it. Called on a worker only.
pub trait FolderFiles: Send + Sync {
    fn list_folder(&self, dest: &str) -> Vec<ModelFile>;
    fn serving_paths(&self) -> BTreeSet<String>;
    /// the note on a file in use, and the line for an empty folder (llama.cpp's unless said otherwise)
    fn in_use_note(&self) -> &'static str {
        IN_USE_NOTE
    }
    fn hint_empty(&self) -> &'static str {
        HINT_EMPTY
    }
    /// model_files.is_served on this file system
    fn is_served(&self, path: &str, keys: &BTreeSet<String>) -> bool;
    /// model_files.delete on this file system: the only delete the flow ever asks for
    fn delete(&self, file: &ModelFile, folder: &str, serving: &BTreeSet<String>) -> Result<u64, ModelFileError>;
}

/// (files, paths of those in use)
pub type Listing = (Vec<ModelFile>, BTreeSet<String>);

/// What a worker hands back to the UI thread.
#[derive(Debug, Clone)]
pub enum Answer {
    Read { seq: u64, dest: String, listed: Listing },
    Delete {
        seq: u64,
        dest: String,
        file: ModelFile,
        /// the bytes freed, or the refusal
        result: Result<u64, ModelFileError>,
        listed: Listing,
    },
}

/// Work for a worker thread. Its answer goes to [`FolderFlow::answer`] on the UI thread.
pub type Job = Box<dyn FnOnce() -> Answer + Send>;

/// The worker side of one read (Python `_read`): the folder's files, and the paths of those a running
/// llama-server serves.
fn read(files: &dyn FolderFiles, dest: &str) -> Listing {
    let listed = files.list_folder(dest);
    let keys: BTreeSet<String> = files.serving_paths().iter().map(|s| ntpath::normcase(s)).collect();
    let in_use = listed.iter().filter(|f| files.is_served(&f.path, &keys)).map(|f| f.path.clone()).collect();
    (listed, in_use)
}

/// Called with the deleted file's path.
type OnDeleted = Box<dyn FnMut(&str)>;

/// The folder view's behaviour. Every method and every on_change / on_deleted call runs on the UI thread.
pub struct FolderFlow {
    files: Arc<dyn FolderFiles>,
    spawn: Box<dyn FnMut(Job) -> bool>,
    on_change: Option<Box<dyn FnMut()>>,
    on_deleted: Option<OnDeleted>,

    dest_dir: String,
    phase: Phase,
    rows: Vec<FolderRow>,
    /// the chosen row's id
    chosen: Option<u64>,
    question: String,
    message: String,
    message_kind: Tone,
    /// the folder was read (an empty list then means: no .gguf files)
    read_once: bool,
    /// close() was asked while a delete ran: the window closes after it
    closing: bool,
    closed: bool,

    seq: u64,
    next_id: u64,
    asked: Option<ModelFile>,
    /// the row the running delete is about
    deleting_row: Option<u64>,
}

impl FolderFlow {
    /// `spawn(job)` runs the job on a worker and hands its answer to [`FolderFlow::answer`] on the UI thread; false
    /// when no worker could be started.
    pub fn new(dest_dir: &str, files: Arc<dyn FolderFiles>, spawn: Box<dyn FnMut(Job) -> bool>) -> Self {
        FolderFlow {
            files,
            spawn,
            on_change: None,
            on_deleted: None,
            dest_dir: dest_dir.to_string(),
            phase: Phase::Idle,
            rows: Vec::new(),
            chosen: None,
            question: String::new(),
            message: String::new(),
            message_kind: Tone::Info,
            read_once: false,
            closing: false,
            closed: false,
            seq: 0,
            next_id: 0,
            asked: None,
            deleting_row: None,
        }
    }

    pub fn on_change(mut self, f: Box<dyn FnMut()>) -> Self {
        self.on_change = Some(f);
        self
    }

    pub fn on_deleted(mut self, f: Box<dyn FnMut(&str)>) -> Self {
        self.on_deleted = Some(f);
        self
    }

    // ------------------------------------------------------------------ state (read only)
    pub fn dest_dir(&self) -> &str {
        &self.dest_dir
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn rows(&self) -> &[FolderRow] {
        &self.rows
    }
    /// the chosen row's id
    pub fn chosen(&self) -> Option<u64> {
        self.chosen
    }
    pub fn question(&self) -> &str {
        &self.question
    }
    pub fn message(&self) -> (&str, Tone) {
        (&self.message, self.message_kind)
    }
    pub fn read_once(&self) -> bool {
        self.read_once
    }
    /// close() was asked while a delete ran: the window closes after it
    pub fn closing(&self) -> bool {
        self.closing
    }
    pub fn closed(&self) -> bool {
        self.closed
    }

    // ------------------------------------------------------------------ derived state
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Reading | Phase::Deleting)
    }

    pub fn can_choose(&self) -> bool {
        !self.closed && self.phase == Phase::Idle
    }

    /// Delete… may be pressed: a choosable row is chosen and nothing else is going on.
    pub fn can_delete(&self) -> bool {
        self.can_choose() && self.chosen_row().is_some()
    }

    pub fn can_change_dest(&self) -> bool {
        !self.closed && matches!(self.phase, Phase::Idle | Phase::Reading)
    }

    /// close() would return true now.
    pub fn can_close(&self) -> bool {
        self.closed || self.phase != Phase::Deleting
    }

    /// The file the question is about while it is up (or being answered).
    pub fn asked(&self) -> Option<&ModelFile> {
        if matches!(self.phase, Phase::Asking | Phase::Deleting) { self.asked.as_ref() } else { None }
    }

    /// The line for the empty list ('' when there are rows).
    pub fn hint(&self) -> &'static str {
        if !self.rows.is_empty() {
            ""
        } else if self.read_once {
            self.files.hint_empty()
        } else {
            HINT_READING
        }
    }

    pub fn chosen_row(&self) -> Option<&FolderRow> {
        let c = self.chosen?;
        self.rows.iter().find(|r| r.id == c && r.selectable)
    }

    // ------------------------------------------------------------------ plumbing
    fn changed(&mut self) {
        if let Some(f) = self.on_change.as_mut() {
            f();
        }
    }

    fn say(&mut self, text: &str, kind: Tone) {
        self.message = text.to_string();
        self.message_kind = kind;
    }

    fn current(&self, seq: u64) -> bool {
        !self.closed && seq == self.seq
    }

    fn apply_listing(&mut self, listed: Listing, keep_choice: bool) {
        let (files, in_use) = listed;
        let note = self.files.in_use_note();
        let old_path = self.chosen_row().map(|r| ntpath::normcase(&r.file.path));
        self.rows = files
            .into_iter()
            .map(|f| {
                self.next_id += 1;
                let busy = in_use.contains(&f.path);
                FolderRow {
                    id: self.next_id,
                    name: f.name.clone(),
                    note: if busy { note.into() } else { String::new() },
                    size_text: fmt_size(f.size),
                    selectable: !busy,
                    file: f,
                }
            })
            .collect();
        self.chosen = None;
        if keep_choice && let Some(key) = old_path {
            let row = self.rows.iter().find(|r| r.selectable && ntpath::normcase(&r.file.path) == key);
            self.chosen = row.map(|r| r.id);
        }
        self.read_once = true;
    }

    // ------------------------------------------------------------------ reading
    /// Read the folder again (on a worker). Not while the question is up or a delete runs; a read already under way
    /// is replaced (its answer is dropped). The rows stay until it answers.
    pub fn refresh(&mut self) -> bool {
        if self.closed || matches!(self.phase, Phase::Asking | Phase::Deleting) {
            return false;
        }
        self.seq += 1;
        let (seq, dest, files) = (self.seq, self.dest_dir.clone(), self.files.clone());
        self.phase = Phase::Reading;
        let job: Job = Box::new(move || {
            let listed = read(files.as_ref(), &dest);
            Answer::Read { seq, dest, listed }
        });
        if !(self.spawn)(job) {
            self.phase = Phase::Idle;
            self.say(READ_FAILED, Tone::Error);
        }
        self.changed();
        true
    }

    /// A worker's answer, on the UI thread.
    pub fn answer(&mut self, a: Answer) {
        match a {
            Answer::Read { seq, dest, listed } => self.read_answer(seq, &dest, listed),
            Answer::Delete { seq, dest, file, result, listed } => self.delete_answer(seq, &dest, &file, result, listed),
        }
    }

    fn read_answer(&mut self, seq: u64, dest: &str, listed: Listing) {
        if !self.current(seq) || dest != self.dest_dir {
            return; // a late folder reading
        }
        self.phase = Phase::Idle;
        self.apply_listing(listed, true);
        self.changed();
    }

    // ------------------------------------------------------------------ choosing and the question
    /// A click on a row: choose it (one at a time). A row in use by llama.cpp cannot be chosen. None clears the
    /// choice. Only while nothing else is going on.
    pub fn choose(&mut self, row_id: Option<u64>) -> bool {
        if !self.can_choose() {
            return false;
        }
        let Some(id) = row_id else {
            self.chosen = None;
            self.changed();
            return true;
        };
        match self.rows.iter().find(|r| r.id == id) {
            Some(r) if r.selectable => {}
            _ => return false,
        }
        if self.chosen != Some(id) {
            self.chosen = Some(id);
            self.say("", Tone::Info);
        }
        self.changed();
        true
    }

    /// Delete…: put up the question for the chosen file (its name and size).
    pub fn ask(&mut self) -> bool {
        if !self.can_choose() {
            return false;
        }
        let Some(file) = self.chosen_row().map(|r| r.file.clone()) else { return false };
        self.question = question_for(&file, None);
        self.asked = Some(file);
        self.phase = Phase::Asking;
        self.say("", Tone::Info);
        self.changed();
        true
    }

    /// Keep: the question goes, nothing is deleted, the same row stays chosen.
    pub fn keep(&mut self) -> bool {
        if self.closed || self.phase != Phase::Asking {
            return false;
        }
        self.phase = Phase::Idle;
        self.question.clear();
        self.asked = None;
        self.changed();
        true
    }

    /// Delete for good: on a worker, the serving set is read again and model_files.delete gets the very file the
    /// question named, with the folder. Then the folder is read again.
    pub fn confirm(&mut self) -> bool {
        if self.closed || self.phase != Phase::Asking {
            return false;
        }
        let Some(file) = self.asked.clone() else { return false };
        self.deleting_row = self.chosen;
        let (dest, files) = (self.dest_dir.clone(), self.files.clone());
        self.seq += 1;
        let seq = self.seq;
        self.phase = Phase::Deleting;
        self.say(&format!("Deleting {}…", file.name), Tone::Info);
        let job_file = file.clone();
        let job: Job = Box::new(move || {
            // the serving set read now, after the button was pressed; the very file the question named
            let serving = files.serving_paths();
            let result = files.delete(&job_file, &dest, &serving);
            let listed = read(files.as_ref(), &dest);
            Answer::Delete { seq, dest, file: job_file, result, listed }
        });
        if !(self.spawn)(job) {
            self.phase = Phase::Idle;
            self.question.clear();
            self.asked = None;
            self.deleting_row = None;
            self.say(UNEXPECTED, Tone::Error);
        }
        self.changed();
        true
    }

    fn delete_answer(&mut self, seq: u64, dest: &str, file: &ModelFile, result: Result<u64, ModelFileError>,
                     listed: Listing) {
        if !self.current(seq) {
            return; // a late delete answer
        }
        self.phase = Phase::Idle;
        self.question.clear();
        self.asked = None;
        let ok = result.is_ok();
        let row = self.deleting_row.take();
        if dest == self.dest_dir {
            self.apply_listing(listed, !ok);
        } else if ok {
            // not reached today (the folder cannot change while a delete runs); kept as Python has it
            self.rows.retain(|r| Some(r.id) != row);
            self.chosen = None;
        }
        match result {
            Ok(0) if file.size > 0 => self.say(
                &format!("Deleted {}; other hard links keep its data, so no space was freed.", file.name),
                Tone::Info,
            ),
            Ok(_) => self.say(&format!("Deleted {} ({}).", file.name, fmt_size(file.size)), Tone::Info),
            Err(e) => {
                let tone = if matches!(e.kind, Kind::Serving | Kind::InUse) { Tone::Warn } else { Tone::Error };
                self.say(&e.message, tone);
            }
        }
        self.changed();
        if ok && let Some(f) = self.on_deleted.as_mut() {
            f(&file.path);
        }
    }

    // ------------------------------------------------------------------ folder
    /// Another models folder: the rows and the choice go, the message is cleared; with read, the new folder is read.
    /// Not while the question is up or a delete runs.
    pub fn set_dest_dir(&mut self, path: &str, read: bool) -> bool {
        if !self.can_change_dest() || path.trim().is_empty() {
            return false;
        }
        self.dest_dir = path.to_string();
        self.seq += 1; // a read of the old folder is answered into the void
        self.phase = Phase::Idle;
        self.rows.clear();
        self.chosen = None;
        self.read_once = false;
        self.say("", Tone::Info);
        if read {
            self.refresh();
        } else {
            self.changed();
        }
        true
    }

    // ------------------------------------------------------------------ closing
    /// The window wants to close. true: it may (every later answer is ignored from now on). While a delete runs it
    /// returns false and the window waits for its answer (on_change fires, then close() returns true).
    pub fn close(&mut self) -> bool {
        if self.closed {
            return true;
        }
        if self.phase == Phase::Deleting {
            self.closing = true;
            return false;
        }
        self.closed = true;
        self.phase = Phase::Idle;
        self.question.clear();
        self.asked = None;
        true
    }

    /// The window is going away now: every later answer is ignored (a delete under way still finishes on its
    /// worker; only its answer is dropped).
    pub fn abandon(&mut self) {
        self.closed = true;
    }
}

#[cfg(test)]
mod tests;
