//! Deleting the model of a Strata launcher (docs/strata_delete_rules.md), decided here without any I/O of its own.
//!
//! A launcher's model is several .gguf files, and launchers share them. [`plan`] works out which files would go and
//! refuses, with nothing touched, unless every rule holds; the question shows that very [`Plan`]; [`run`] makes the
//! plan again from fresh facts, goes on only when it is the same, and hands the files one by one to
//! [`model_files::delete`], the one call that removes a file. The pack folder and the helper files are never
//! touched; nor are the run config and the launcher while the model is there.
//!
//! A launcher whose model files are all gone can start nothing: then the launcher itself goes, with its run config
//! when that one is named after it, lies beside it and is no other launcher's ([`Plan::own`]). The same rules hold.
//!
//! Refused when: a Strata runs (its command line names a run config, not the files) or may run; a launcher or run
//! config of the Strata folders cannot be read (it might use the files too); a file belongs to what Strata, or
//! another engine, is set to start, in use or parked; a file lies in llama.cpp's models folder (its own tab deletes
//! it); or `model_files` refuses one of the files (a link, read-only, changed, in use by llama.cpp).
//!
//! The facts ([`Facts`]) are read by `agent_start_system::strata_delete`; files are looked at through [`ModelFs`].

use std::collections::BTreeSet;

use crate::folder_flow::fmt_size;
use crate::engines::strata as engine;
use crate::model_files::{self, ModelFile, ModelFs, ServerProc, StatError};
use crate::ntpath;
use crate::pyjson::PyValue;
use crate::strata_tuning;

/// One launcher of the Strata folders, as its run config says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launcher {
    /// the run-*.bat, absolute
    pub path: String,
    /// the run config it names, there or not
    pub config: String,
    /// the .gguf files its arguments name, every part of a split one: what a delete is about
    pub files: Vec<String>,
    /// every .gguf file its run config names anywhere
    pub uses: Vec<String>,
}

/// What the PC says right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub launchers: Vec<Launcher>,
    /// what could not be read among the launchers and run configs (one sentence without its full stop)
    pub unreadable: Option<String>,
    /// the same for what Strata is set to start alone
    pub selected_unread: Option<String>,
    /// a Strata runs, or a process that may be one cannot be read: which (one sentence without its full stop)
    pub running: Option<String>,
    /// every .gguf file an engine is set to start with, in use or parked
    pub selected: Vec<String>,
    /// every launcher and run config an engine is set to start, in use or parked
    pub selected_launch: Vec<String>,
    /// llama.cpp's models folder
    pub llama_folder: String,
    /// model_files::serving_paths
    pub serving: BTreeSet<String>,
}

/// What the question shows, and all that may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// the launcher, normcased (the row's id)
    pub id: String,
    pub launcher: String,
    pub files: Vec<ModelFile>,
    /// the launcher and its run config, when there are no model files left (`files` is empty then)
    pub own: Vec<ModelFile>,
    /// for each file: its data has another name on disk too (a hard link), so removing this one frees nothing
    pub linked: Vec<bool>,
    /// the other launchers that use one of the files (their names)
    pub also: Vec<String>,
}

impl Plan {
    /// Everything that goes: the model files, or the launcher's own.
    pub fn all(&self) -> &[ModelFile] {
        if self.own.is_empty() { &self.files } else { &self.own }
    }
}

/// What a delete did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// the files that are gone, and the bytes that freed
    pub gone: Vec<String>,
    pub freed: u64,
    /// why it stopped (a sentence); the files still there are in `stayed`
    pub stopped: Option<String>,
    pub stayed: Vec<String>,
}

fn ends_gguf(s: &str) -> bool {
    s.to_lowercase().ends_with(".gguf")
}

fn strings<'a>(v: &'a PyValue, out: &mut Vec<&'a str>) {
    match v {
        PyValue::Str(s) => out.push(s),
        PyValue::List(l) => l.iter().for_each(|v| strings(v, out)),
        PyValue::Dict(d) => d.iter().for_each(|(_, v)| strings(v, out)),
        _ => {}
    }
}

/// The .gguf files a run config names: (those of its arguments, every one it names anywhere). Err: why they cannot
/// be told (part of a sentence).
pub fn files_of(run_cfg: &PyValue) -> Result<(Vec<String>, Vec<String>), &'static str> {
    let Some(PyValue::List(args)) = run_cfg.get("args") else { return Err("does not say which files it uses") };
    let value = |s: &str| {
        let v = if s.starts_with('-') { s.split_once('=').map_or("", |(_, v)| v) } else { s };
        v.trim().trim_matches('"').to_string()
    };
    for a in args {
        if let PyValue::Str(a) = a
            && ends_gguf(&value(a))
            && !ntpath::isabs(&value(a))
        {
            return Err("names a model file without its full path");
        }
    }
    let files: Vec<String> = strata_tuning::model_parts(run_cfg).1.iter().map(|f| ntpath::normpath(f)).collect();
    let mut uses = files.clone();
    let mut all = Vec::new();
    strings(run_cfg, &mut all);
    for s in all {
        for v in value(s).split(';').map(|v| v.trim().trim_matches('"')) {
            if ends_gguf(v) && ntpath::isabs(v) {
                for part in strata_tuning::split_parts(&ntpath::normpath(v)) {
                    if !uses.contains(&part) {
                        uses.push(part);
                    }
                }
            }
        }
    }
    Ok((files, uses))
}

/// Is this process a Strata server? None: that cannot be told (a python whose command line is unreadable, or that
/// runs some server.py named without its folder). The engine's own strata*.exe is looked for beside this.
pub fn is_strata(p: &ServerProc) -> Option<bool> {
    if !engine::is_python_exe(&p.name) {
        return Some(false);
    }
    let cmd = p.cmdline.as_ref()?;
    if engine::is_strata_cmd(Some(&p.name), Some(cmd)) {
        return Some(true);
    }
    let bare = engine::run_script_index(cmd).is_some_and(|i| {
        let script = cmd[i].trim_matches('"');
        ntpath::basename(script).eq_ignore_ascii_case("server.py") && !ntpath::isabs(script)
    });
    if bare { None } else { Some(false) }
}

/// Is `path` really not there? Only when the nearest folder above it that exists is a plain folder, or a junction or
/// mounted folder whose target answers: one that does not (and a missing drive) gives "not found" too.
pub fn surely_gone(path: &str, fs: &dyn ModelFs) -> bool {
    if fs.lstat(path) != Err(StatError::NotFound) {
        return false;
    }
    let mut p = path.to_string();
    loop {
        let up = ntpath::dirname(&p);
        if up == p || up.is_empty() {
            return false;
        }
        match fs.lstat(&up) {
            Ok(st) => {
                let link = st.is_symlink || st.attributes & model_files::FILE_ATTRIBUTE_REPARSE_POINT != 0;
                return if link { fs.file_id(&up).is_some() } else { st.is_dir };
            }
            Err(StatError::NotFound) => p = up,
            Err(StatError::Other(_)) => return false,
        }
    }
}

/// Do two paths lead to one file or folder (another spelling, a link on the way, another name of the drive)? A hard
/// link is not that: its data stays under the other name when this one is deleted. One file seen on two drives or
/// shares is one file whatever its links (a hard link never leaves its drive).
fn same(a: &str, b: &str, fs: &dyn ModelFs) -> bool {
    let real = |p: &str| ntpath::normcase(&fs.realpath(p).unwrap_or_else(|| ntpath::normpath(p)));
    ntpath::normcase(a) == ntpath::normcase(b)
        || real(a) == real(b)
        || fs.file_id(a).is_some_and(|x| fs.file_id(b) == Some(x))
            && (fs.lstat(a).is_ok_and(|s| s.nlink <= 1)
                || ntpath::splitroot(&real(a)).0 != ntpath::splitroot(&real(b)).0)
}

fn any_same(path: &str, among: &[String], fs: &dyn ModelFs) -> bool {
    among.iter().any(|p| same(path, p, fs))
}

/// The rules that hold for the PC as a whole.
fn may_delete_now(facts: &Facts) -> Result<(), String> {
    if let Some(who) = &facts.running {
        return Err(format!("{who}, so Strata's model files stay. Turn it off first."));
    }
    match &facts.unreadable {
        Some(what) => Err(format!("{what}. It might use these files too, so nothing was deleted.")),
        None => Ok(()),
    }
}

/// The rules for one file, model_files' own checks last.
fn check_file(file: &ModelFile, facts: &Facts, fs: &dyn ModelFs) -> Result<(), String> {
    let name = model_files::label(file);
    if any_same(&file.path, &facts.selected, fs) {
        return Err(format!("{name} belongs to the model an engine is set to start; choose another one first."));
    }
    let folder = ntpath::dirname(&file.path);
    if !facts.llama_folder.is_empty() && same(&folder, &facts.llama_folder, fs) {
        return Err(format!("{name} is in llama.cpp's models folder; delete it on the llama.cpp tab."));
    }
    model_files::check(file, &folder, &facts.serving, fs).map_err(|e| e.message)
}

/// The rules for a launcher or run config that is to go, model_files' own checks last.
fn check_own(file: &ModelFile, id: &str, facts: &Facts, fs: &dyn ModelFs) -> Result<(), String> {
    let name = model_files::label(file);
    if any_same(&file.path, &facts.selected_launch, fs) {
        return Err(format!("{name} is what Strata is set to start; choose another model first."));
    }
    if facts.launchers.iter().any(|l| ntpath::normcase(&l.path) != id && same(&file.path, &l.config, fs)) {
        return Err(format!("{name} is used by another launcher, so it was not deleted."));
    }
    model_files::check_launcher(file, &ntpath::dirname(&file.path), fs).map_err(|e| e.message)
}

/// The files of launcher `l` itself, whose model is gone: the launcher, then its run config if that is its alone.
fn own_files(l: &Launcher, facts: &Facts, fs: &dyn ModelFs) -> Result<Vec<ModelFile>, String> {
    let stem = |p: &str| model_files::launcher_stem(&ntpath::basename(p));
    let id = ntpath::normcase(&l.path);
    let shared = facts.launchers.iter().any(|o| ntpath::normcase(&o.path) != id && same(&l.config, &o.config, fs));
    let its = !same(&l.config, &l.path, fs)
        && stem(&l.config).is_some()
        && stem(&l.config) == stem(&l.path)
        && !shared
        && ntpath::normcase(&ntpath::dirname(&l.config)) == ntpath::normcase(&ntpath::dirname(&l.path));
    // a launcher set to start by its run config alone stays as well
    if any_same(&l.path, &facts.selected_launch, fs) || any_same(&l.config, &facts.selected_launch, fs) {
        let name = ntpath::basename(&l.path);
        return Err(format!("{name} is what Strata is set to start; choose another model first."));
    }
    let mut out = Vec::new();
    for p in [Some(&l.path), its.then_some(&l.config)].into_iter().flatten() {
        let name = ntpath::basename(p);
        match fs.lstat(p) {
            Ok(st) => out.push(ModelFile { path: p.clone(), name, size: st.size, mtime_ns: st.mtime_ns }),
            Err(StatError::NotFound) if *p == l.config && surely_gone(p, fs) => {}
            Err(_) => return Err(format!("{name} could not be read, so nothing was deleted.")),
        }
    }
    Ok(out)
}

/// llama.cpp's tab, about a file of its folder: why Strata still needs it (None: it does not). A file Strata is set
/// to start stays, and while Strata runs so does every file a launcher uses.
pub fn strata_needs(path: &str, name: &str, facts: &Facts, fs: &dyn ModelFs) -> Option<String> {
    if any_same(path, &facts.selected, fs) {
        return Some(format!("{name} belongs to the model an engine is set to start; choose another model first, then \
                             delete it."));
    }
    if let Some(what) = &facts.selected_unread {
        return Some(format!("{what}. It might use {name}, so nothing was deleted."));
    }
    let who = facts.running.as_ref()?;
    let used = facts.unreadable.is_some() || facts.launchers.iter().any(|l| any_same(path, &l.uses, fs));
    used.then(|| format!("{who} and may use {name}, so it was not deleted. Turn it off first."))
}

/// What deleting the model of launcher `id` (its normcased path) would remove. Err: why not, for the user.
pub fn plan(facts: &Facts, id: &str, fs: &dyn ModelFs) -> Result<Plan, String> {
    may_delete_now(facts)?;
    let Some(l) = facts.launchers.iter().find(|l| ntpath::normcase(&l.path) == id) else {
        return Err("This launcher is no longer there.".into());
    };
    let mut files: Vec<ModelFile> = Vec::new();
    let mut linked = Vec::new();
    for p in &l.files {
        if files.iter().any(|f| same(&f.path, p, fs)) {
            continue;
        }
        let name = ntpath::basename(p);
        match fs.lstat(p) {
            Ok(st) => {
                files.push(ModelFile { path: p.clone(), name, size: st.size, mtime_ns: st.mtime_ns });
                linked.push(st.nlink > 1);
            }
            // gone already (an earlier delete that stopped half way): the rest may still go
            Err(StatError::NotFound) if surely_gone(p, fs) => {}
            Err(_) => return Err(format!("{name} could not be read, so nothing was deleted.")),
        }
    }
    let launcher = ntpath::basename(&l.path);
    if files.is_empty() {
        // no file named, by a run config that is there: it may start something this app does not know
        if l.files.is_empty() && !surely_gone(&l.config, fs) {
            return Err(format!("{launcher} does not say which model files it uses, so nothing was deleted."));
        }
        // a model it names in another way (a draft model, say) that is there, or only out of reach: not empty
        if let Some(p) = l.uses.iter().find(|p| !surely_gone(p, fs)) {
            let name = ntpath::basename(p);
            return Err(format!("{launcher} also names {name}, which may still be there, so nothing was deleted."));
        }
        let own = own_files(l, facts, fs)?;
        for f in &own {
            check_own(f, id, facts, fs)?;
        }
        return Ok(Plan { id: id.to_string(), launcher, files, own, linked, also: Vec::new() });
    }
    for f in &files {
        check_file(f, facts, fs)?;
    }
    let also = facts
        .launchers
        .iter()
        .filter(|o| ntpath::normcase(&o.path) != id && files.iter().any(|f| any_same(&f.path, &o.uses, fs)))
        .map(|o| ntpath::basename(&o.path))
        .collect();
    Ok(Plan { id: id.to_string(), launcher, files, own: Vec::new(), linked, also })
}

/// The question: every file with its size and folder, the total, and what stops working. A launcher without model
/// files: the names of its own files, a line each (the app words the rest).
pub fn question(p: &Plan) -> String {
    if !p.own.is_empty() {
        return p.own.iter().map(model_files::label).collect::<Vec<_>>().join("\n");
    }
    let frees: u64 = p.files.iter().zip(&p.linked).filter(|(_, l)| !**l).map(|(f, _)| f.size).sum();
    let frees = if frees > 0 { format!("This frees {} and", fmt_size(frees)) } else { "This".into() };
    let n = p.files.len();
    let (count, them) = if n == 1 { ("1 file".to_string(), "it") } else { (format!("{n} files"), "them") };
    let mut out = format!("Delete {count} for good? {frees} cannot be undone.");
    let mut folders: Vec<String> = Vec::new();
    for f in &p.files {
        let d = ntpath::dirname(&f.path);
        if !folders.contains(&d) {
            folders.push(d);
        }
    }
    for d in &folders {
        out += &format!("\n\nIn {d}:");
        for (f, linked) in p.files.iter().zip(&p.linked).filter(|(f, _)| ntpath::dirname(&f.path) == *d) {
            let kept = if *linked { ", also kept under another name: frees nothing" } else { "" };
            out += &format!("\n• {} ({}{kept})", model_files::label(f), fmt_size(f.size));
        }
    }
    out += &format!("\n\n{} stays, but cannot start without {them}.", p.launcher);
    if !p.also.is_empty() {
        out += &format!("\nAlso used by {}, which will stop working.", p.also.join(" and "));
    }
    out + "\nLaunchers outside your Strata folders are not checked."
}

/// Delete what the question showed. `facts` reads the PC again: before the first file everything is planned anew and
/// must come out the same, and every later file is checked again right before its own removal. The first refusal
/// stops it.
pub fn run(asked: &Plan, facts: &dyn Fn() -> Result<Facts, String>, fs: &dyn ModelFs) -> Outcome {
    let names = |f: &[ModelFile]| f.iter().map(model_files::label).collect::<Vec<_>>();
    let mut out = Outcome::default();
    let again = facts().and_then(|now| plan(&now, &asked.id, fs).map(|p| (now, p)));
    let mut now = match again {
        Ok((now, p)) if p == *asked => now,
        other => {
            out.stopped = Some(match other {
                Ok(_) => "The files or launchers changed since the question was shown, so nothing was deleted.".into(),
                Err(e) => e,
            });
            out.stayed = names(asked.all());
            return out;
        }
    };
    let own = !asked.own.is_empty();
    for (i, f) in asked.all().iter().enumerate() {
        let mut one = || -> Result<u64, String> {
            if i > 0 {
                now = facts()?;
            }
            may_delete_now(&now)?;
            if own {
                check_own(f, &asked.id, &now, fs)?;
                // a few KB: not worth a word about what was freed
                return model_files::delete_launcher(f, &ntpath::dirname(&f.path), fs).map(|_| 0).map_err(|e| e.message);
            }
            check_file(f, &now, fs)?;
            model_files::delete(f, &ntpath::dirname(&f.path), &now.serving, fs).map_err(|e| e.message)
        };
        match one() {
            Ok(n) => {
                out.freed += n;
                out.gone.push(model_files::label(f));
            }
            Err(e) => {
                out.stopped = Some(e);
                out.stayed = names(&asked.all()[i..]);
                return out;
            }
        }
    }
    out
}

/// What happened, for the user.
pub fn outcome_line(o: &Outcome) -> String {
    let freed = if o.freed > 0 { format!(" {} freed.", fmt_size(o.freed)) } else { String::new() };
    match &o.stopped {
        None => format!("Deleted {}.{freed}", o.gone.join(" and ")),
        Some(why) if o.gone.is_empty() => why.clone(),
        Some(why) => format!("Deleted {}.{freed} Still there: {}. {why}", o.gone.join(" and "), o.stayed.join(" and ")),
    }
}

#[cfg(test)]
mod tests;
