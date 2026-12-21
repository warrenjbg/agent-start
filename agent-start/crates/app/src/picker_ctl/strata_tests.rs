//! Unit tests for Strata launcher folding, sampling defaults, twin launchers, whole-PC search, and vetting in
//! [`PickerCtl`].

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_core::pyjson::{PyValue, loads};
use agent_start_core::strata_defaults::Card;
use agent_start_core::strata_sampling::Values;
use agent_start_core::strata_tuning::{self, Tuning};

use super::shelf::{leaving_from, same_program, shelf_rows, shelf_write_from, strata_rows};
use super::{Pick, PickerCtl, Row, ShelfRow, Twins};

fn no_card(_: &LauncherInfo, _: &PyValue) -> Option<Card> {
    None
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

/// Each row's defaults come from its own launcher's Strata, for its own run config.
#[test]
fn a_row_has_its_own_stratas_defaults() {
    let text = include_str!("../../../../fixtures/strata_defaults/http_api_0.1.83.txt");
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

#[test]
fn an_auto_pick_clears_the_stored_choice_and_leaves_the_run_config() {
    let mut info = found_info(r"C:\S", "run-v.bat");
    info.config_path = Some(r"C:\S\v.json".into());
    // the run config names no context of its own: Agent Start's config is the only place one can be stored
    let rows_of = |c: &PyValue| {
        let run = loads(r#"{"args": ["--vision"], "vision": {"a": 1}}"#).ok();
        ("t".to_string(), strata_rows(&c.to_serde(), vec![("run-v.bat".into(), info.clone(), run)],
                                      &str::to_string, &no_card))
    };
    let mut cfg = loads(r#"{"backend": "strata"}"#).unwrap();
    let id = shelf_rows(&rows_of(&cfg).1)[0].id.clone();
    // a context stored through Use: the row offers it, and "As in the launcher" beside it
    let (write, _) = shelf_write_from(&cfg, "strata", &id, Some(Some(262_144)), None, None, &rows_of)
        .expect("a context");
    write(&mut cfg);
    assert_eq!(strata_tuning::stored(&cfg.to_serde(), info.config_path.as_deref()).context, Some(262_144));
    let s = shelf_rows(&rows_of(&cfg).1);
    assert_eq!(s[0].ctx_now, Some(262_144));
    assert!(s[0].ctx.contains(&None), "\"As in the launcher\" stays offered over a stored choice");
    // picking it clears what was stored; the run config itself is left as it is
    let (write, _) = shelf_write_from(&cfg, "strata", &id, Some(None), None, None, &rows_of)
        .expect("the stored choice goes");
    write(&mut cfg);
    assert_eq!(strata_tuning::stored(&cfg.to_serde(), info.config_path.as_deref()).context, None);
    let s = shelf_rows(&rows_of(&cfg).1);
    assert_eq!(s[0].ctx_now, None, "back to what the launcher says");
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
