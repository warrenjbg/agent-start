//! The checks of tests/test_folder_flow.py: a fake model_files and a job queue in place of the worker thread.

use super::*;
use crate::model_files::Kind;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

const DEST: &str = r"C:\Models";
const OTHER: &str = r"D:\Other";

fn mf(dir: &str, name: &str, size: u64) -> ModelFile {
    ModelFile { path: format!(r"{dir}\{name}"), name: name.into(), size, mtime_ns: 7 }
}

#[derive(Default)]
struct FakeFiles {
    listing: Mutex<Vec<ModelFile>>,
    other_listing: Mutex<Vec<ModelFile>>,
    serving: Mutex<BTreeSet<String>>,
    deletes: Mutex<Vec<(ModelFile, String, BTreeSet<String>)>>,
    refuse: Mutex<Option<ModelFileError>>,
    freed: Mutex<Option<u64>>,
    serving_reads: Mutex<u32>,
}

impl FolderFiles for FakeFiles {
    fn list_folder(&self, dest: &str) -> Vec<ModelFile> {
        if dest == OTHER { self.other_listing.lock().unwrap().clone() } else { self.listing.lock().unwrap().clone() }
    }
    fn serving_paths(&self) -> BTreeSet<String> {
        *self.serving_reads.lock().unwrap() += 1;
        self.serving.lock().unwrap().clone()
    }
    fn is_served(&self, path: &str, keys: &BTreeSet<String>) -> bool {
        keys.contains("*")
            || keys.contains(&ntpath::normcase(path))
            || keys.iter().any(|k| k.ends_with('\\') && ntpath::normcase(path).starts_with(k.as_str()))
    }
    fn delete(&self, file: &ModelFile, folder: &str, serving: &BTreeSet<String>) -> Result<u64, ModelFileError> {
        self.deletes.lock().unwrap().push((file.clone(), folder.into(), serving.clone()));
        if let Some(e) = self.refuse.lock().unwrap().clone() {
            return Err(e);
        }
        let mut l = self.listing.lock().unwrap();
        l.retain(|f| f.path != file.path);
        Ok(self.freed.lock().unwrap().unwrap_or(file.size))
    }
}

struct Env {
    flow: FolderFlow,
    files: Arc<FakeFiles>,
    jobs: Rc<RefCell<Vec<Job>>>,
    changes: Rc<RefCell<u32>>,
    deleted: Rc<RefCell<Vec<String>>>,
    spawn_ok: Rc<RefCell<bool>>,
}

impl Env {
    fn new() -> Env {
        let files = Arc::new(FakeFiles::default());
        *files.listing.lock().unwrap() =
            vec![mf(DEST, "a.gguf", 3 * GIB), mf(DEST, "b.gguf", 900 * MIB), mf(DEST, "q.gguf", 10)];
        *files.serving.lock().unwrap() = [r"C:\MODELS\Q.GGUF".to_string()].into_iter().collect();
        let jobs: Rc<RefCell<Vec<Job>>> = Rc::default();
        let spawn_ok = Rc::new(RefCell::new(true));
        let (j, ok) = (jobs.clone(), spawn_ok.clone());
        let changes = Rc::new(RefCell::new(0));
        let deleted: Rc<RefCell<Vec<String>>> = Rc::default();
        let (c, d) = (changes.clone(), deleted.clone());
        let flow = FolderFlow::new(DEST, files.clone(), Box::new(move |job| {
            if !*ok.borrow() {
                return false;
            }
            j.borrow_mut().push(job);
            true
        }))
        .on_change(Box::new(move || *c.borrow_mut() += 1))
        .on_deleted(Box::new(move |p| d.borrow_mut().push(p.to_string())));
        Env { flow, files, jobs, changes, deleted, spawn_ok }
    }
    /// Run every queued job and hand its answer back (the worker, then the UI thread).
    fn run(&mut self) {
        loop {
            let jobs: Vec<Job> = self.jobs.borrow_mut().drain(..).collect();
            if jobs.is_empty() {
                return;
            }
            for j in jobs {
                let a = j();
                self.flow.answer(a);
            }
        }
    }
    fn read(mut self) -> Env {
        self.flow.refresh();
        self.run();
        self
    }
    fn row(&self, name: &str) -> u64 {
        self.flow.rows.iter().find(|r| r.name == name).unwrap().id
    }
}

#[test]
fn reading() {
    let mut e = Env::new();
    assert_eq!(e.flow.hint(), HINT_READING);
    assert!(e.flow.refresh() && e.flow.phase == Phase::Reading && e.flow.busy());
    assert!(!e.flow.can_choose() && !e.flow.choose(None), "nothing can be chosen while reading");
    e.run();
    assert_eq!(e.flow.phase, Phase::Idle);
    let names: Vec<&str> = e.flow.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["a.gguf", "b.gguf", "q.gguf"]);
    assert_eq!(e.flow.rows[0].size_text, "3.0 GB");
    assert_eq!(e.flow.rows[1].size_text, "900 MB");
    let q = &e.flow.rows[2];
    assert!(!q.selectable && q.note == IN_USE_NOTE, "the served file is greyed with the note");
    assert!(*e.changes.borrow() >= 2, "on_change fired");
    *e.files.listing.lock().unwrap() = vec![];
    e.flow.refresh();
    e.run();
    assert_eq!(e.flow.hint(), HINT_EMPTY);
    *e.spawn_ok.borrow_mut() = false;
    e.flow.refresh();
    assert!(e.flow.phase == Phase::Idle && e.flow.message == READ_FAILED, "no worker: back to idle with a message");
}

#[test]
fn choosing() {
    let mut e = Env::new().read();
    let (a, b, q) = (e.row("a.gguf"), e.row("b.gguf"), e.row("q.gguf"));
    assert!(!e.flow.can_delete(), "Delete… is off with nothing chosen");
    assert!(e.flow.choose(Some(a)) && e.flow.chosen == Some(a) && e.flow.can_delete());
    assert!(e.flow.choose(Some(a)) && e.flow.chosen == Some(a), "a click on the chosen row keeps it chosen");
    assert!(e.flow.choose(Some(b)) && e.flow.chosen == Some(b), "another row replaces it");
    assert!(!e.flow.choose(Some(q)) && e.flow.chosen == Some(b), "the file in use cannot be chosen");
    assert!(!e.flow.choose(Some(9999)) && e.flow.chosen == Some(b), "a row that is not listed cannot be chosen");
    e.flow.refresh();
    e.run();
    let b2 = e.row("b.gguf");
    assert!(b2 != b && e.flow.chosen == Some(b2), "a read keeps the choice on the same file (its new row)");
    assert!(!e.flow.choose(Some(b)), "a row of an older listing is not a row any more");
    assert!(e.flow.choose(None) && e.flow.chosen.is_none() && !e.flow.can_delete());
}

#[test]
fn any_and_folder_entries() {
    for (label, keys) in [("'*'", vec!["*"]), ("folder entry", vec![r"c:\models\"])] {
        let e = Env::new();
        *e.files.serving.lock().unwrap() = keys.iter().map(|s| s.to_string()).collect();
        let e = e.read();
        assert!(e.flow.rows.iter().all(|r| !r.selectable && r.note == IN_USE_NOTE), "{label}: every row greyed");
    }
    let e = Env::new();
    *e.files.serving.lock().unwrap() = [r"c:\elsewhere\".to_string()].into_iter().collect();
    let e = e.read();
    assert!(e.flow.rows.iter().all(|r| r.selectable), "a --models-dir entry for another folder greys nothing here");
}

#[test]
fn question_and_keep() {
    let mut e = Env::new().read();
    assert!(!e.flow.ask() && e.flow.phase == Phase::Idle && e.flow.question.is_empty(), "nothing chosen: no ask");
    let b = e.row("b.gguf");
    e.flow.choose(Some(b));
    assert!(e.flow.ask() && e.flow.phase == Phase::Asking);
    assert_eq!(e.flow.question, "Delete b.gguf (900 MB) for good? This cannot be undone.");
    assert_eq!(e.flow.asked().map(|f| f.name.as_str()), Some("b.gguf"));
    assert!(!e.flow.choose(Some(e.row("a.gguf"))) && !e.flow.ask() && !e.flow.can_delete(), "while it is up");
    assert!(!e.flow.refresh() && !e.flow.set_dest_dir(OTHER, true) && e.jobs.borrow().is_empty());
    assert!(e.flow.keep() && e.flow.phase == Phase::Idle && e.flow.chosen == Some(b) && e.flow.question.is_empty());
    assert!(!e.flow.confirm() && e.jobs.borrow().is_empty(), "confirm after Keep does nothing");
    assert!(!e.flow.keep(), "Keep without a question does nothing");
    let long = mf(DEST, &format!("{}.gguf", "x".repeat(80)), 5 * GIB);
    let short = question_for(&long, Some(20));
    assert!(short.contains("xxxxxxxxxxxxxxxxxxx…") && short.contains("(5.0 GB)") && !short.contains(&long.name));
    assert!(question_for(&long, None).contains(&long.name), "the flow's own question keeps the full name");
}

#[test]
fn confirm_deletes_once() {
    let mut e = Env::new().read();
    let b = e.row("b.gguf");
    e.flow.choose(Some(b));
    e.flow.ask();
    *e.files.serving.lock().unwrap() = [r"c:\models\a.gguf".to_string()].into_iter().collect();
    let reads_before = *e.files.serving_reads.lock().unwrap();
    assert!(e.flow.confirm() && e.jobs.borrow().len() == 1, "one worker");
    assert!(e.flow.busy() && e.flow.phase == Phase::Deleting && e.flow.message == "Deleting b.gguf…");
    assert_eq!(e.flow.asked().map(|f| f.name.as_str()), Some("b.gguf"), "the question still names the file");
    assert!(!e.flow.confirm() && e.jobs.borrow().len() == 1, "a second confirm while deleting is refused");
    assert!(!e.flow.keep() && !e.flow.ask() && !e.flow.choose(None) && !e.flow.refresh()
        && !e.flow.set_dest_dir(OTHER, true) && !e.flow.close() && e.flow.closing);
    e.flow.closing = false;
    e.run();
    let deletes = e.files.deletes.lock().unwrap().clone();
    assert_eq!(deletes.len(), 1, "one delete");
    assert_eq!(deletes[0].0, mf(DEST, "b.gguf", 900 * MIB), "delete got the very file the question named");
    assert_eq!(deletes[0].1, DEST, "with the folder it was listed from");
    assert!(deletes[0].2.contains(r"c:\models\a.gguf") && *e.files.serving_reads.lock().unwrap() > reads_before,
        "and a serving set read after Delete for good was pressed");
    assert_eq!(e.flow.message, "Deleted b.gguf (900 MB).");
    assert_eq!(e.deleted.borrow().as_slice(), [format!(r"{DEST}\b.gguf")], "on_deleted once, with the path");
    assert!(e.flow.chosen.is_none() && !e.flow.rows.iter().any(|r| r.name == "b.gguf"), "list read again");
    assert!(!e.flow.confirm() && e.jobs.borrow().is_empty(), "confirm afterwards does nothing");

    // a hard link: nothing freed
    *e.files.freed.lock().unwrap() = Some(0);
    *e.files.serving.lock().unwrap() = BTreeSet::new();
    e.flow.refresh();
    e.run();
    let a = e.row("a.gguf");
    assert!(e.flow.choose(Some(a)));
    e.flow.ask();
    e.flow.confirm();
    e.run();
    assert_eq!(e.flow.message, "Deleted a.gguf; other hard links keep its data, so no space was freed.");
}

#[test]
fn refusals_keep_the_choice() {
    for (kind, tone) in [(Kind::Serving, Tone::Warn), (Kind::InUse, Tone::Warn), (Kind::Changed, Tone::Error),
                         (Kind::Failed, Tone::Error)] {
        let mut e = Env::new().read();
        let b = e.row("b.gguf");
        e.flow.choose(Some(b));
        e.flow.ask();
        *e.files.refuse.lock().unwrap() = Some(ModelFileError { kind, message: format!("b.gguf {kind:?}.") });
        e.flow.confirm();
        e.run();
        assert_eq!((e.flow.message.clone(), e.flow.message_kind), (format!("b.gguf {kind:?}."), tone));
        assert!(e.deleted.borrow().is_empty() && e.flow.phase == Phase::Idle, "{kind:?}: no on_deleted, idle");
        assert_eq!(e.flow.chosen_row().map(|r| r.name.as_str()), Some("b.gguf"), "{kind:?}: the choice is kept");
        assert!(e.jobs.borrow().is_empty());
    }
    // no worker for the delete
    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    *e.spawn_ok.borrow_mut() = false;
    e.flow.confirm();
    assert!(e.flow.message == UNEXPECTED && e.flow.phase == Phase::Idle && e.files.deletes.lock().unwrap().is_empty());
}

#[test]
fn late_answers_and_closing() {
    let mut e = Env::new();
    e.flow.refresh();
    let first: Vec<Job> = e.jobs.borrow_mut().drain(..).collect();
    e.flow.refresh(); // replaces the first read
    for j in first {
        let a = j();
        e.flow.answer(a);
    }
    assert!(e.flow.rows.is_empty() && e.flow.phase == Phase::Reading, "the older read's answer is dropped");
    e.run();
    assert_eq!(e.flow.rows.len(), 3);

    let mut e = Env::new();
    e.flow.refresh();
    assert!(e.flow.close() && e.flow.closed, "close while reading: allowed");
    e.run();
    assert!(e.flow.rows.is_empty(), "a closed flow takes no answer");
    assert!(!e.flow.refresh() && !e.flow.choose(None) && !e.flow.ask() && !e.flow.confirm());

    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    assert!(e.flow.close() && e.flow.closed && e.flow.question.is_empty(), "close with the question up");
    assert!(!e.flow.confirm() && e.jobs.borrow().is_empty() && e.files.deletes.lock().unwrap().is_empty());

    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    e.flow.confirm();
    assert!(!e.flow.close() && e.flow.closing && !e.flow.can_close(), "close while deleting: refused");
    e.run();
    assert_eq!(e.deleted.borrow().len(), 1, "the delete answers: on_deleted once");
    assert!(e.flow.can_close() && e.flow.close() && e.flow.close(), "then close is allowed (twice is fine)");

    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    e.flow.confirm();
    e.flow.abandon();
    e.run();
    assert!(e.deleted.borrow().is_empty(), "abandoned: the delete finishes on its worker, its answer is dropped");
    assert_eq!(e.files.deletes.lock().unwrap().len(), 1);
}

#[test]
fn folder_change() {
    let mut e = Env::new().read();
    *e.files.other_listing.lock().unwrap() = vec![mf(OTHER, "b.gguf", 1)];
    e.flow.choose(Some(e.row("b.gguf")));
    assert!(e.flow.set_dest_dir(OTHER, true) && e.flow.dest_dir == OTHER);
    assert!(e.flow.rows.is_empty() && e.flow.chosen.is_none() && e.flow.phase == Phase::Reading);
    e.run();
    let b = e.row("b.gguf");
    e.flow.choose(Some(b));
    e.flow.ask();
    e.flow.confirm();
    e.run();
    let d = e.files.deletes.lock().unwrap().clone();
    assert!(d[0].0.path.starts_with(OTHER) && d[0].1 == OTHER, "the new folder's file, with the new folder");
    // a read of the old folder answered after the change is dropped
    let mut e = Env::new();
    e.flow.refresh();
    let old: Vec<Job> = e.jobs.borrow_mut().drain(..).collect();
    e.flow.set_dest_dir(OTHER, false);
    for j in old {
        let a = j();
        e.flow.answer(a);
    }
    assert!(e.flow.rows.is_empty() && !e.flow.read_once && e.flow.phase == Phase::Idle);
    assert!(!e.flow.set_dest_dir("  ", true) && e.flow.dest_dir == OTHER, "an empty path is refused");
}

#[test]
fn sizes() {
    assert_eq!(fmt_size(0), "1 MB");
    assert_eq!(fmt_size(MIB + MIB / 2), "2 MB"); // 1.5 -> 2 (half to even)
    assert_eq!(fmt_size(MIB * 5 / 2), "2 MB"); // 2.5 -> 2
    assert_eq!(fmt_size(GIB), "1.0 GB");
    assert_eq!(fmt_size(13_100_000_000), "12.2 GB");
}

#[test]
fn vanished_and_changed() {
    // vanished: model_files says missing; the list is read again, nothing chosen any more
    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    e.files.listing.lock().unwrap().retain(|f| f.name != "b.gguf");
    *e.files.refuse.lock().unwrap() =
        Some(ModelFileError { kind: Kind::Missing, message: "b.gguf is no longer in the models folder.".into() });
    e.flow.confirm();
    e.run();
    assert_eq!(e.flow.message(), ("b.gguf is no longer in the models folder.", Tone::Error));
    assert!(e.flow.chosen().is_none() && e.deleted.borrow().is_empty() && e.files.deletes.lock().unwrap().len() == 1);
    assert!(!e.flow.rows().iter().any(|r| r.name == "b.gguf"), "the list was read again");

    // changed: delete gets the listed file (old size), refuses; the new listing keeps the name chosen, new size
    let mut e = Env::new().read();
    e.flow.choose(Some(e.row("b.gguf")));
    e.flow.ask();
    {
        let mut l = e.files.listing.lock().unwrap();
        l.iter_mut().find(|f| f.name == "b.gguf").unwrap().size = 2 * GIB;
    }
    *e.files.refuse.lock().unwrap() = Some(ModelFileError { kind: Kind::Changed, message: "b.gguf changed.".into() });
    e.flow.confirm();
    e.run();
    assert_eq!(e.files.deletes.lock().unwrap()[0].0.size, 900 * MIB, "delete got the listed file (its old size)");
    let row = e.flow.chosen_row().expect("the same name stays chosen");
    assert!(row.name == "b.gguf" && row.file.size == 2 * GIB, "...as its new row");
    *e.files.refuse.lock().unwrap() = None;
    assert!(e.flow.ask() && e.flow.question().contains("(2.0 GB)"), "a new question shows the new size");
}

#[test]
fn guards_behind_the_private_state() {
    // a read of another folder: dropped even when its sequence number is current
    let mut e = Env::new();
    e.flow.refresh();
    e.flow.dest_dir = OTHER.into();
    e.run();
    assert!(e.flow.rows().is_empty() && e.flow.phase() == Phase::Reading, "an answer for another folder is dropped");
    // a chosen id of a greyed row is no chosen row
    let mut e = Env::new().read();
    e.flow.chosen = Some(e.row("q.gguf"));
    assert!(!e.flow.can_delete() && !e.flow.ask() && e.jobs.borrow().is_empty());
}

#[test]
fn the_flow_itself_never_touches_a_file() {
    let src = include_str!("../folder_flow.rs");
    let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    for bad in ["std::fs", "fs::", "remove_file", "rename", "File::", "OpenOptions", "Command", "model_files::delete"] {
        assert!(!code.contains(bad), "folder_flow.rs uses {bad}");
    }
    assert_eq!(code.matches("files.delete(").count(), 1, "one delete call, through the FolderFiles seam");
}
