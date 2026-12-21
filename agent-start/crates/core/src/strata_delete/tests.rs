use std::cell::Cell;

use super::*;
use crate::model_files::tests::FakeFs;
use crate::model_files::{FILE_ATTRIBUTE_READONLY, RemoveError};
use crate::pyjson::from_serde;

const BAT: &str = r"D:\Strata\run-a.bat";
const TRUNK: &str = r"D:\M\q4\trunk.gguf";
const PART2: &str = r"D:\M\q4\Q-00002-of-00002.gguf";

fn id(p: &str) -> String {
    ntpath::normcase(p)
}

fn launcher(path: &str, files: &[&str]) -> Launcher {
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let config = path.replace("run-", "strata-").replace(".bat", ".json");
    Launcher { path: path.into(), config, uses: files.clone(), files }
}

/// Launcher a's two files, one other launcher with a model of its own; nothing runs, nothing is selected.
fn pc() -> (FakeFs, Facts) {
    let fs = FakeFs::new();
    for d in [r"D:\M", r"D:\M\q4", r"D:\M\other", r"D:\Strata"] {
        fs.dir(d);
    }
    fs.file(TRUNK, 3 << 30);
    fs.file(PART2, 1 << 30);
    fs.file(r"D:\M\q4\Q-00001-of-00002.gguf", 5); // beside them, named by nobody
    fs.file(r"D:\M\other\o.gguf", 7);
    let facts = Facts {
        launchers: vec![launcher(BAT, &[TRUNK, PART2]), launcher(r"D:\Strata\run-o.bat", &[r"D:\M\other\o.gguf"])],
        llama_folder: r"C:\Models".into(),
        ..Facts::default()
    };
    (fs, facts)
}

/// The plan is refused with `why` in the sentence, and a delete already confirmed is refused too: nothing goes.
fn refused(fs: &FakeFs, facts: &Facts, why: &str) {
    let e = plan(facts, &id(BAT), fs).unwrap_err();
    assert!(e.contains(why), "{e}");
    let (fs0, facts0) = pc();
    let asked = plan(&facts0, &id(BAT), &fs0).unwrap();
    let o = run(&asked, &|| Ok(facts.clone()), fs);
    assert!(o.gone.is_empty() && o.stopped.is_some() && o.stayed.len() == 2, "{o:?}");
    assert!(fs.removed.borrow().is_empty(), "nothing was deleted");
}

#[test]
fn exactly_the_files_the_launcher_names_go() {
    let (fs, facts) = pc();
    let p = plan(&facts, &id(BAT), &fs).unwrap();
    assert_eq!(p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), [TRUNK, PART2]);
    assert!(p.also.is_empty());
    assert!(fs.removed.borrow().is_empty(), "asking deletes nothing");
    let q = question(&p);
    for part in ["Delete 2 files for good? This frees 4.0 GB and cannot be undone.", r"In D:\M\q4:",
                 "• trunk.gguf (3.0 GB)",
                 "• Q-00002-of-00002.gguf (1.0 GB)", "run-a.bat stays", "are not checked"] {
        assert!(q.contains(part), "{part}: {q}");
    }
    assert!(!q.contains("Also used"));
    let o = run(&p, &|| Ok(facts.clone()), &fs);
    assert_eq!(*fs.removed.borrow(), [TRUNK, PART2]);
    assert_eq!(outcome_line(&o), "Deleted trunk.gguf and Q-00002-of-00002.gguf. 4.0 GB freed.");
    assert!(fs.exists(r"D:\M\q4\Q-00001-of-00002.gguf") && fs.exists(r"D:\M\other\o.gguf"));
    // the launcher itself is what is left of it now (and is not there in this fake)
    assert!(plan(&facts, &id(BAT), &fs).unwrap_err().contains("run-a.bat could not be read"));
}

const CONFIG: &str = r"D:\Strata\strata-a.json";

/// Launcher a as [`pc`] has it, its model files gone and its own two files there.
fn emptied() -> (FakeFs, Facts) {
    let fs = FakeFs::new();
    for d in [r"D:\M", r"D:\Strata"] {
        fs.dir(d);
    }
    for f in [BAT, CONFIG, r"D:\Strata\run-o.bat", r"D:\Strata\strata-o.json", r"D:\Strata\notes.json"] {
        fs.file(f, 400);
    }
    (fs, pc().1)
}

fn own(facts: &Facts, fs: &FakeFs) -> Vec<String> {
    plan(facts, &id(BAT), fs).unwrap().own.into_iter().map(|f| f.path).collect()
}

/// Neither the question nor a delete confirmed before lets the launcher go.
fn stays(fs: &FakeFs, facts: &Facts, why: &str) {
    let e = plan(facts, &id(BAT), fs).unwrap_err();
    assert!(e.contains(why), "{e}");
    let (fs0, facts0) = emptied();
    let asked = plan(&facts0, &id(BAT), &fs0).unwrap();
    let o = run(&asked, &|| Ok(facts.clone()), fs);
    assert!(o.gone.is_empty() && o.stopped.is_some() && o.stayed.len() == 2, "{o:?}");
    assert!(fs.removed.borrow().is_empty(), "nothing was deleted");
}

#[test]
fn a_launcher_without_its_model_goes_with_its_run_config() {
    let (fs, facts) = emptied();
    let p = plan(&facts, &id(BAT), &fs).unwrap();
    assert!(p.files.is_empty() && fs.removed.borrow().is_empty());
    assert_eq!(question(&p), "run-a.bat\nstrata-a.json");
    let o = run(&p, &|| Ok(facts.clone()), &fs);
    assert_eq!(*fs.removed.borrow(), [BAT, CONFIG]);
    assert_eq!(outcome_line(&o), "Deleted run-a.bat and strata-a.json.");
    // the run config was gone already: the launcher alone
    let (fs, mut facts) = emptied();
    facts.launchers[0].config = r"D:\Strata\strata-A2.json".into();
    facts.launchers[0].files.clear();
    assert_eq!(own(&facts, &fs), [BAT]);
    // a run config pointing to the launcher itself is never listed twice
    let (fs, mut facts) = emptied();
    facts.launchers[0].config = r"d:\strata\RUN-A.BAT".into();
    assert_eq!(own(&facts, &fs), [BAT]);
    // a case-variant entry for the same launcher is not treated as another launcher sharing the config
    let (fs, mut facts) = emptied();
    facts.launchers.push(Launcher { path: r"d:\strata\RUN-A.BAT".into(), ..facts.launchers[0].clone() });
    assert_eq!(own(&facts, &fs), [BAT, CONFIG]);
}

#[test]
fn a_launcher_that_names_another_model_is_not_empty() {
    // named in a way the row does not count (-md=…): there, or on a drive that is not
    for (draft, there) in [(r"D:\M\draft.gguf", true), (r"X:\M\draft.gguf", false)] {
        let (fs, mut facts) = emptied();
        facts.launchers[0].uses.push(draft.into());
        if there {
            fs.file(draft, 5);
        }
        stays(&fs, &facts, "also names draft.gguf");
    }
    // gone as well: it is empty
    let (fs, mut facts) = emptied();
    facts.launchers[0].uses.push(r"D:\M\draft.gguf".into());
    assert_eq!(own(&facts, &fs), [BAT, CONFIG]);
    // parsed end-to-end from a run config whose second model is written as -md=...
    let (files, uses) = files_of(&from_serde(&serde_json::json!({
        "args": ["--native", TRUNK, r"-md=D:\M\draft.gguf"]
    })))
    .unwrap();
    assert_eq!(files, [TRUNK]);
    assert!(uses.contains(&r"D:\M\draft.gguf".to_string()));
    let (fs, mut facts) = emptied();
    facts.launchers[0].files = files;
    facts.launchers[0].uses = uses;
    fs.file(r"D:\M\draft.gguf", 5);
    stays(&fs, &facts, "also names draft.gguf");
}

#[test]
fn a_run_config_that_may_be_anothers_stays() {
    // another launcher starts it too
    let (fs, mut facts) = emptied();
    facts.launchers[1].config = r"d:\strata\STRATA-a.json".into();
    assert_eq!(own(&facts, &fs), [BAT]);
    // not named after the launcher, or not beside it
    let (fs, mut facts) = emptied();
    for other in [r"D:\Strata\notes.json", r"D:\Strata\strata-o.json", r"D:\M\strata-a.json"] {
        facts.launchers[0].config = other.into();
        facts.launchers[1].config = r"D:\Strata\x.json".into();
        fs.file(other, 1);
        assert_eq!(own(&facts, &fs), [BAT], "{other}");
    }
    // it became another launcher's after the first file went
    let (fs, facts) = emptied();
    let asked = plan(&facts, &id(BAT), &fs).unwrap();
    let reads = Cell::new(0);
    let o = run(&asked, &|| {
        reads.set(reads.get() + 1);
        let mut f = facts.clone();
        if reads.get() > 1 {
            f.launchers[1].config = CONFIG.into();
        }
        Ok(f)
    }, &fs);
    assert_eq!(*fs.removed.borrow(), [BAT]);
    assert!(o.stopped.unwrap().contains("used by another launcher") && o.stayed == ["strata-a.json"]);
}

#[test]
fn a_launcher_stays_while_anything_speaks_for_it() {
    let (fs, mut facts) = emptied();
    facts.running = Some("Strata is running".into());
    stays(&fs, &facts, "Strata is running");
    let (fs, mut facts) = emptied();
    facts.unreadable = Some("run-x.bat could not be read".into());
    stays(&fs, &facts, "run-x.bat could not be read");
    // set to start, by the launcher or by its run config alone
    for set in [r"d:\STRATA\run-a.bat", r"d:\STRATA\strata-a.json"] {
        let (fs, mut facts) = emptied();
        facts.selected_launch = vec![set.into()];
        stays(&fs, &facts, "set to start");
    }
    // a model file is there after all, or only cannot be reached
    let (fs, facts) = emptied();
    fs.dir(r"D:\M\q4");
    fs.file(PART2, 1);
    assert!(plan(&facts, &id(BAT), &fs).unwrap().own.is_empty());
    let (fs, facts) = emptied();
    *fs.stat_err.borrow_mut() = Some((TRUNK.into(), StatError::Other("no drive".into())));
    stays(&fs, &facts, "trunk.gguf could not be read");
    // a run config that names no model file may start something else
    let (fs, mut facts) = emptied();
    facts.launchers[0].files.clear();
    stays(&fs, &facts, "does not say which model files");
    // a link, read-only, or no longer what the question showed
    let (fs, facts) = emptied();
    fs.link(BAT, r"D:\Strata\run-o.bat", false);
    stays(&fs, &facts, "run-a.bat");
    let (fs, facts) = emptied();
    fs.read_only(CONFIG);
    stays(&fs, &facts, "read-only");
    let (fs, facts) = emptied();
    let asked = plan(&facts, &id(BAT), &fs).unwrap();
    fs.file(CONFIG, 401);
    let o = run(&asked, &|| Ok(facts.clone()), &fs);
    assert!(o.stopped.unwrap().contains("changed since") && fs.removed.borrow().is_empty());
}

#[test]
fn other_launchers_of_the_files_are_named() {
    let (fs, mut facts) = pc();
    facts.launchers.push(launcher(r"D:\Strata\run-a-512k.bat", &[r"d:\m\Q4\TRUNK.gguf"])); // another spelling
    // named only outside its arguments
    let mut env = launcher(r"D:\Strata\run-env.bat", &[]);
    env.uses = vec![PART2.into()];
    facts.launchers.push(env);
    fs.link(r"D:\L", r"D:\M", true);
    facts.launchers.push(launcher(r"D:\Strata\run-link.bat", &[r"D:\L\q4\trunk.gguf"])); // through a junction
    let p = plan(&facts, &id(BAT), &fs).unwrap();
    assert_eq!(p.also, ["run-a-512k.bat", "run-env.bat", "run-link.bat"]);
    assert!(question(&p).contains("Also used by run-a-512k.bat and run-env.bat and run-link.bat, which will stop"));
}

#[test]
fn nothing_goes_while_strata_runs_or_something_is_unreadable() {
    let (fs, mut facts) = pc();
    facts.running = Some("Strata is running".into());
    refused(&fs, &facts, "Strata is running");
    let (fs, mut facts) = pc();
    facts.unreadable = Some("run-x.bat could not be read".into());
    refused(&fs, &facts, "run-x.bat could not be read. It might use");
}

#[test]
fn a_file_an_engine_is_set_to_start_stays() {
    let (fs, mut facts) = pc();
    facts.selected = vec![r"d:\M\q4\q-00002-OF-00002.gguf".into()]; // the second file, another spelling
    refused(&fs, &facts, "set to start");
}

#[test]
fn a_file_of_the_llama_folder_a_link_or_one_in_use_stays() {
    let (fs, mut facts) = pc();
    facts.llama_folder = r"D:\m\q4\".into();
    refused(&fs, &facts, "llama.cpp tab");
    let (fs, mut facts) = pc();
    facts.serving.insert(id(PART2));
    refused(&fs, &facts, "Q-00002-of-00002.gguf");
    let (fs, facts) = pc();
    fs.link(PART2, r"D:\M\other\o.gguf", false);
    refused(&fs, &facts, "Q-00002-of-00002.gguf");
    let (fs, facts) = pc();
    fs.read_only(PART2);
    refused(&fs, &facts, "read-only");
    assert_eq!(FILE_ATTRIBUTE_READONLY, 1);
    let (fs, facts) = pc();
    *fs.stat_err.borrow_mut() = Some((PART2.into(), StatError::Other("x".into())));
    refused(&fs, &facts, "could not be read");
}

#[test]
fn what_changed_after_the_question_is_not_deleted() {
    let (fs, facts) = pc();
    let asked = plan(&facts, &id(BAT), &fs).unwrap();
    fs.file(PART2, 2 << 30); // another file there now
    let o = run(&asked, &|| Ok(facts.clone()), &fs);
    assert!(o.stopped.unwrap().contains("changed since") && fs.removed.borrow().is_empty());
    // another launcher uses them now: the question did not say so
    let (fs, facts) = pc();
    let asked = plan(&facts, &id(BAT), &fs).unwrap();
    let mut more = facts.clone();
    more.launchers.push(launcher(r"D:\Strata\run-new.bat", &[TRUNK]));
    let o = run(&asked, &|| Ok(more.clone()), &fs);
    assert!(o.stopped.unwrap().contains("changed since") && fs.removed.borrow().is_empty());
    // the settings cannot be read
    let o = run(&asked, &|| Err("no settings".into()), &fs);
    assert!(o.stopped.as_deref() == Some("no settings") && fs.removed.borrow().is_empty());
}

#[test]
fn it_stops_at_the_first_file_that_may_not_go() {
    // Strata starts after the first file went
    let (fs, facts) = pc();
    let asked = plan(&facts, &id(BAT), &fs).unwrap();
    let reads = Cell::new(0);
    let o = run(&asked, &|| {
        reads.set(reads.get() + 1);
        Ok(Facts { running: (reads.get() > 1).then(|| "Strata is running".into()), ..facts.clone() })
    }, &fs);
    assert_eq!(*fs.removed.borrow(), [TRUNK]);
    assert_eq!((o.gone.as_slice(), o.stayed.as_slice()),
               (&["trunk.gguf".to_string()][..], &["Q-00002-of-00002.gguf".to_string()][..]));
    let line = outcome_line(&o);
    assert!(line.starts_with("Deleted trunk.gguf. 3.0 GB freed. Still there: Q-00002-of-00002.gguf. Strata"), "{line}");
    // the rest may go later
    let rest = plan(&facts, &id(BAT), &fs).unwrap();
    assert_eq!(rest.files.len(), 1);
    assert!(question(&rest).contains("Delete 1 file for good? This frees 1.0 GB"));
    // Windows refuses: both stay, and the second is not tried
    let (fs, facts) = pc();
    *fs.remove_err.borrow_mut() = Some(RemoveError::InUse);
    let o = run(&asked, &|| Ok(facts.clone()), &fs);
    assert!(o.gone.is_empty() && o.stayed.len() == 2 && fs.exists(TRUNK) && fs.exists(PART2));
}

#[test]
fn files_of_a_run_config() {
    let of = |v: serde_json::Value| files_of(&from_serde(&v));
    let (files, uses) = of(serde_json::json!({
        "args": ["--pack", r"D:\p", "--native", r"D:\m\S-00001-of-00002.gguf",
                 "--ple-gguf", r"D:/m/S-00001-of-00002.gguf"],
        "env": {"X": r"D:\m\draft.gguf;D:\m\b.gguf"}, "model_name": "just-a-name.gguf"}))
    .unwrap();
    assert_eq!(files[0], r"D:\m\S-00001-of-00002.gguf");
    assert_eq!(files[1], r"D:\m\S-00002-of-00002.gguf");
    assert!(uses.contains(&r"D:\m\draft.gguf".to_string()) && uses.contains(&r"D:\m\b.gguf".to_string()));
    assert!(!files.iter().any(|f| f.contains("draft")), "only its arguments' files are its to delete");
    assert!(of(serde_json::json!({"args": ["--native", "m.gguf"]})).is_err(), "a relative name");
    assert!(of(serde_json::json!({"args": ["--native=m.gguf"]})).is_err());
    assert!(of(serde_json::json!({"model": "x"})).is_err(), "no arguments to read");
    assert_eq!(of(serde_json::json!({"args": ["--pack", r"D:\p"]})), Ok((vec![], vec![])));
}

#[test]
fn a_strata_server_is_seen_and_a_basalt_one_is_not_taken_for_it() {
    let py = |cmd: &[&str]| ServerProc {
        name: "python.exe".into(),
        cmdline: Some(cmd.iter().map(|s| s.to_string()).collect()),
        ..ServerProc::default()
    };
    assert_eq!(is_strata(&py(&["python.exe", r"C:\S\serve\server.py", "--engine", "strata"])), Some(true));
    assert_eq!(is_strata(&py(&["python.exe", "-u", "server.py"])), None);
    assert_eq!(is_strata(&ServerProc { name: "pythonw.exe".into(), ..ServerProc::default() }), None, "unreadable");
    assert_eq!(is_strata(&py(&["python.exe", "-m", "serve.server", "--model", "x.basalt"])), Some(false), "Basalt's");
    assert_eq!(is_strata(&py(&["python.exe", r"C:\tools\other.py"])), Some(false));
    assert_eq!(is_strata(&ServerProc { name: "notepad.exe".into(), ..ServerProc::default() }), Some(false));
}

/// Two models that keep one file under two names (a hard link): deleting one name takes nothing from the other.
#[test]
fn a_hard_link_is_neither_shared_nor_freed() {
    let (fs, mut facts) = pc();
    let twin = r"D:\M\other\twin.gguf";
    fs.hard_link(twin, PART2);
    assert_eq!(fs.file_id(twin), fs.file_id(PART2));
    facts.launchers.push(launcher(r"D:\Strata\run-twin.bat", &[twin]));
    facts.selected = vec![twin.into()]; // even the one set to start keeps working
    let p = plan(&facts, &id(BAT), &fs).unwrap();
    assert!(p.also.is_empty(), "{:?}", p.also);
    let q = question(&p);
    assert!(q.contains("This frees 3.0 GB and") && q.contains("(1.0 GB, also kept under another name: frees"), "{q}");
    let o = run(&p, &|| Ok(facts.clone()), &fs);
    assert_eq!((o.gone.len(), o.freed), (2, 3 << 30));
    assert!(fs.exists(twin));
    // the same file under another name of its drive is one file
    let (fs, mut facts) = pc();
    fs.file(r"C:\Other\x.gguf", 1);
    let same_file = fs.file_id(PART2).unwrap();
    fs.id_override.borrow_mut().insert(r"C:\Other\x.gguf".into(), same_file);
    facts.selected = vec![r"C:\Other\x.gguf".into()];
    refused(&fs, &facts, "set to start");
}

#[test]
fn a_file_that_only_cannot_be_reached_is_not_gone() {
    // its drive is not there: the question would have left it out
    let (fs, mut facts) = pc();
    facts.launchers[0].files.push(r"X:\M\p.gguf".into());
    assert!(plan(&facts, &id(BAT), &fs).unwrap_err().contains("p.gguf could not be read"));
    // behind a junction whose target does not answer
    let (fs, mut facts) = pc();
    fs.link(r"D:\J", r"D:\offline", true);
    facts.launchers[0].files.push(r"D:\J\p.gguf".into());
    assert!(!surely_gone(r"D:\J\p.gguf", &fs));
    fs.link(r"D:\K", r"D:\M", true); // one that does answer
    assert!(surely_gone(r"D:\K\p.gguf", &fs) && !surely_gone(r"D:\K\q4\trunk.gguf", &fs));
    assert!(plan(&facts, &id(BAT), &fs).is_err());
    // really deleted, its folder too
    facts.launchers[0].files[2] = r"D:\M\old\p.gguf".into();
    assert_eq!(plan(&facts, &id(BAT), &fs).unwrap().files.len(), 2);
}

#[test]
fn the_llama_tab_keeps_what_strata_needs() {
    let (fs, mut facts) = pc();
    let needs = |facts: &Facts, p: &str| strata_needs(p, "f.gguf", facts, &fs);
    assert_eq!(needs(&facts, TRUNK), None, "only a launcher names it");
    facts.running = Some("Strata is running".into());
    assert!(needs(&facts, TRUNK).unwrap().contains("Strata is running"));
    assert_eq!(needs(&facts, r"D:\M\q4\Q-00001-of-00002.gguf"), None, "no launcher uses it");
    facts.unreadable = Some("run-x.bat could not be read".into());
    assert!(needs(&facts, r"D:\M\q4\Q-00001-of-00002.gguf").is_some(), "it may use any file");
    facts.running = None;
    assert_eq!(needs(&facts, TRUNK), None);
    facts.selected_unread = Some("x could not be read".into());
    assert!(needs(&facts, TRUNK).unwrap().contains("x could not be read"));
    facts.selected = vec![r"d:\m\q4\TRUNK.gguf".into()];
    assert!(needs(&facts, TRUNK).unwrap().contains("set to start"));
}

#[test]
fn a_hard_linked_file_seen_through_another_drive_is_the_same_file() {
    let (fs, mut facts) = pc();
    fs.hard_link(r"D:\M\other\twin.gguf", PART2);
    fs.file(r"C:\Other\x.gguf", 1);
    let id_of = fs.file_id(PART2).unwrap();
    fs.id_override.borrow_mut().insert(r"C:\Other\x.gguf".into(), id_of);
    facts.selected = vec![r"C:\Other\x.gguf".into()];
    assert!(plan(&facts, &id(BAT), &fs).unwrap_err().contains("set to start"));
}
