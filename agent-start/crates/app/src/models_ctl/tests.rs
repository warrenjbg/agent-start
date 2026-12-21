//! Unit tests for [`ModelsCtl`]: disk delete guards, sorting, folder display, context/vision/sampling picks,
//! Check fit, Strata deletes, and Hugging Face batch downloads.

use super::*;
use crate::fit_ctl;
use crate::picker_ctl::Sampling;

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
    let write = test_basalt::write_context(&cfg, &id, Some(131072)).expect("context write");
    let mut written = cfg.clone();
    write(&mut written);
    let args = agent_start_core::basalt_launch::configured_args(&written);
    assert_eq!(agent_start_core::basalt_launch::context_of(&args), Some(131072));
    m.settle_picks("basalt", &test_basalt::shelf(&written));
    assert!(m.ctx_picks().is_empty(), "the list says the pick is in place");
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn an_auto_pick_clears_a_stored_basalt_context() {
    use crate::picker_ctl::test_basalt;
    let (tmp, _, _) = pack_home("auto");
    // the pack in use starts with its own context: what "Default" has to clear
    let path = tmp.join("config.json");
    let mut j: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let cmd = j["engine_profiles"]["basalt"]["launch_cmd"].as_array_mut().expect("the pack in use has a launch");
    cmd.push(serde_json::json!("--max-context"));
    cmd.push(serde_json::json!("262144"));
    std::fs::write(&path, j.to_string()).unwrap();
    let cfg = config_store::load_config(&path).unwrap();
    let shelf = test_basalt::shelf(&cfg);
    let row = shelf.iter().find(|r| r.current).unwrap();
    let id = row.id.clone();
    assert!(row.ctx.contains(&None), "\"Default\" is offered over a stored size");
    let mut m = ModelsCtl::new("", "", &tmp);
    m.set_tab(2);
    m.shelves.insert("basalt", (shelf, true));
    m.open_context(&id);
    let choices = m.context_menu().0;
    let i = choices.iter().position(|n| n.is_none()).expect("\"Default\" is in the menu");
    m.pick_context(i);
    assert_eq!(m.ctx_picks().get(&id), Some(&None), "picking \"Default\" is a pending pick, not no pick");
    let write = test_basalt::write_context(&cfg, &id, None).expect("the stored size goes");
    let mut written = cfg.clone();
    write(&mut written);
    let args = agent_start_core::basalt_launch::configured_args(&written);
    assert_eq!(agent_start_core::basalt_launch::context_of(&args), None, "the pick takes the flag out");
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
    let text = include_str!("../../../../fixtures/strata_defaults/http_api_0.1.83.txt");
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
