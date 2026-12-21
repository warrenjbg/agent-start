//! Unit tests for Basalt, llama.cpp, tray switching, engine switching, and GPU-fit context measurement in
//! [`PickerCtl`].

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

use agent_start_core::basalt_launch as bl;
use agent_start_core::engine_profiles;
use agent_start_core::engines::backend_of;
use agent_start_core::engines::llama_fit::Largest;
use agent_start_core::llama_finder::{self, Build};
use agent_start_core::llama_models;
use agent_start_core::ntpath;
use agent_start_core::pyjson::{PyValue, loads};
use agent_start_system::llama_finder::Found;

use super::shelf::{basalt_rows, llama_rows, shelf_rows, shelf_write_from, tray_items, tray_write_from};
use super::{DEFAULT_CTX_LABEL, ENGINES, Pick, PickerCtl, Row, cfg_for};

pub(super) fn llama_cfg() -> PyValue {
    loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe", "-m", "C:\\M\\a.gguf",
              "--port", "9931", "-c", "8192"], "port": 9931, "endpoint_url": "http://127.0.0.1:9931/v1"}"#)
        .unwrap()
}

fn fake_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let models = ["a", "b"]
        .map(|n| llama_models::Model {
            path: format!(r"C:\M\{n}.gguf"),
            name: n.into(),
            size_bytes: 4 << 30,
            folder: r"C:\M".into(),
        })
        .to_vec();
    let rows = llama_models::switch_choices(cfg, &models, &|_| false, &|_| false)
        .into_iter()
        .map(|(label, launch, current)| Row { label, current, pick: Pick::Llama { launch } })
        .collect();
    ("test".into(), rows)
}

const BEXE: &str = r"D:\B\bin\basalt.exe";

fn basalt_cfg(args: &[String]) -> PyValue {
    let mut cmd = vec![BEXE.to_string()];
    cmd.extend(args.iter().cloned());
    loads(&format!(r#"{{"backend": "basalt", "launch_cmd": {}, "port": 8090, "ready_timeout_s": 180}}"#,
                   serde_json::to_string(&cmd).unwrap())).unwrap()
}

fn basalt_packs(cfg: &PyValue) -> (String, Vec<Row>) {
    ("test".into(), basalt_rows(cfg, &[r"D:\M\a.basalt".into(), r"D:\M\b.basalt".into()]))
}

#[test]
fn basalt_lists_packs_and_keeps_the_flags_on_a_switch() {
    assert!(ENGINES.contains(&("basalt", "Basalt")));
    let tuned = bl::with_vision(&bl::with_context(&bl::first_setup(r"D:\M\a.basalt", 8090), Some(65536)), true);
    let cfg = basalt_cfg(&tuned);
    let mut p = PickerCtl::from_cfg(cfg.clone(), &basalt_packs);
    let v = p.view();
    assert_eq!(v.rows, [("a  ✓".to_string(), true), ("b".to_string(), false)]);
    assert_eq!(v.chosen, 0);
    assert!(v.current_same && !v.can_apply, "the pack in use, unchanged: nothing to write");
    assert!(!v.ctx_labels.is_empty() && v.vision_possible, "Basalt's controls are in the switcher");
    p.choose(1);
    let (write, name) = p.write().expect("another pack");
    assert_eq!(name, "b");
    let mut out = cfg.clone();
    write(&mut out);
    let args = bl::configured_args(&out);
    assert_eq!(bl::pack_of(&args).as_deref(), Some(r"D:\M\b.basalt"));
    assert_eq!(bl::context_of(&args), Some(65536), "Settings' flags go with the pack");
    assert_eq!(bl::vision_of(&args).as_deref(), Some("dynamic"));
    assert_eq!(out.get("model_name"), Some(&PyValue::Str("b".into())));
    assert_eq!(out.get("ready_timeout_s"), Some(&PyValue::Int("1200".into())));
}

#[test]
fn basalt_shelf_rows_expose_picture_state() {
    let pack = r"D:\M\a.basalt";
    let off = basalt_cfg(&bl::first_setup(pack, 8090));
    let rows = shelf_rows(&basalt_packs(&off).1);
    assert!(rows[0].vision_possible);
    assert!(!rows[0].vision_on);
    let on = basalt_cfg(&bl::with_vision(&bl::first_setup(pack, 8090), true));
    let rows = shelf_rows(&basalt_packs(&on).1);
    assert!(rows[0].vision_possible);
    assert!(rows[0].vision_on);
}

#[test]
fn a_basalt_pack_without_vision_never_starts_with_pictures() {
    let tmp = std::env::temp_dir().join(format!("agentstart-pack-vision-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let pack = |name: &str, section: &str| {
        let mut h = b"BASALTMF".to_vec();
        h.extend([3u8, 0, 0, 0, 1, 0, 0, 0]);
        h.resize(64, 0);
        h.extend(section.as_bytes());
        h.resize(64 + 72, 0);
        h.push(1);
        h.resize(64 + 128, 0);
        std::fs::write(tmp.join(name), h).unwrap();
        tmp.join(name).to_string_lossy().into_owned()
    };
    let (eyes, blind) = (pack("eyes.basalt", "vision/mmproj"), pack("blind.basalt", "meta"));
    let rows_of = |c: &PyValue| ("test".into(), basalt_rows(c, &[eyes.clone(), blind.clone()]));
    let on = bl::with_vision(&bl::first_setup(&eyes, 8090), true);
    let cfg = basalt_cfg(&on);
    let s = shelf_rows(&rows_of(&cfg).1);
    assert!(s[0].vision_possible && s[0].vision_on && !s[1].vision_possible && !s[1].vision_on, "{s:?}");
    // the switch from one to the other takes --vision out, and nothing else
    let (write, _) = shelf_write_from(&cfg, "basalt", &s[1].id, None, None, None, &rows_of).unwrap();
    let mut out = cfg.clone();
    write(&mut out);
    assert_eq!(bl::configured_args(&out), bl::with_pack(&bl::with_vision(&on, false), &blind));
    let s = shelf_rows(&rows_of(&out).1);
    assert!(s[1].current && !s[1].vision_possible, "{s:?}");
    assert!(shelf_write_from(&out, "basalt", &s[1].id, None, None, Some(true), &rows_of).is_none());
    // on for the pack in use all the same: what is set is shown, and can be turned off
    let cfg = basalt_cfg(&bl::with_vision(&bl::first_setup(&blind, 8090), true));
    let s = shelf_rows(&rows_of(&cfg).1);
    assert!(s[1].current && s[1].vision_possible && s[1].vision_on, "{s:?}");
    let (write, _) = shelf_write_from(&cfg, "basalt", &s[1].id, None, None, Some(false), &rows_of).unwrap();
    let mut out = cfg.clone();
    write(&mut out);
    assert!(!shelf_rows(&rows_of(&out).1)[1].vision_possible, "then there is nothing left to set");
    // Settings' switch says why instead
    let mut c = crate::settings_ctl::SettingsCtl::load(&out, &PyValue::Dict(vec![]), String::new(),
                                                       Default::default());
    assert!(c.set_vision(true, &|_| Ok(())).is_none(), "nothing is written");
    assert!(c.message.contains("cannot read pictures"), "{}", c.message);
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn basalt_shelf_write_applies_context_and_picture_picks() {
    let pack = r"D:\M\a.basalt";
    let base = bl::with_context(&bl::first_setup(pack, 8090), Some(65536));
    let cfg = basalt_cfg(&base);
    let packs = basalt_packs;
    let id = ntpath::normcase(pack);
    let (write, _) = shelf_write_from(&cfg, "basalt", &id, Some(Some(262144)), None, Some(true), &packs)
        .expect("context and pictures changed");
    let mut out = cfg.clone();
    write(&mut out);
    let written = bl::configured_args(&out);
    assert_eq!(bl::context_of(&written), Some(262144));
    assert_eq!(bl::vision_of(&written).as_deref(), Some("dynamic"));
    assert!(shelf_write_from(&out, "basalt", &id, Some(Some(262144)), None, Some(true), &packs).is_none(),
            "both picks are in place");

    let on = basalt_cfg(&written);
    let (write, _) = shelf_write_from(&on, "basalt", &id, None, None, Some(false), &packs)
        .expect("pictures turned off");
    let mut off = on.clone();
    write(&mut off);
    assert_eq!(bl::vision_of(&bl::configured_args(&off)), None);
}

#[test]
fn basalt_context_is_shown_and_writes_only_the_picked_size() {
    let pack = r"D:\M\a.basalt";
    let args = bl::with_context(&bl::first_setup(pack, 8090), Some(262144));
    let cfg = basalt_cfg(&args);
    let mut p = PickerCtl::from_cfg(cfg.clone(), &basalt_packs);
    let v = p.view();
    assert_eq!(v.ctx_labels.get(v.ctx_index as usize).map(String::as_str), Some("256K tokens"));
    let i = p.ctx.iter().position(|(_, n)| *n == Some(131072)).unwrap();
    p.set_context(i, false);
    let (write, _) = p.write().expect("context changed");
    let mut out = cfg.clone();
    write(&mut out);
    let written = bl::configured_args(&out);
    assert_eq!(bl::context_of(&written), Some(131072));
    assert_eq!(written, bl::with_context(&args, Some(131072)), "other arguments kept");

    let custom = bl::with_context(&bl::first_setup(pack, 8090), Some(100000));
    let p = PickerCtl::from_cfg(basalt_cfg(&custom), &basalt_packs);
    assert_eq!(p.ctx.get(p.ctx_index).map(|(_, n)| *n), Some(Some(100000)));
    assert!(p.view().ctx_labels[p.ctx_index as usize].ends_with("tokens (custom)"));
    assert!(p.write().is_none(), "a custom size already in place writes nothing");

    let missing = bl::with_context(&bl::first_setup(pack, 8090), None);
    let p = PickerCtl::from_cfg(basalt_cfg(&missing), &basalt_packs);
    assert_eq!(p.ctx.first().map(|(_, n)| *n), Some(None));
    assert_eq!(p.view().ctx_labels.first().map(String::as_str), Some("Basalt's default"));
    assert!(p.write().is_none(), "a missing size already in place writes nothing");
}

#[test]
fn basalt_default_label_is_pinned_to_the_one_core_builds() {
    // choose() prepends this label once a size is stored; core builds it for args that name none. If either
    // spelling drifts, the menu shows different words depending on whether a context was already set.
    let missing = bl::with_context(&bl::first_setup("D:/M/a.basalt", 8090), None);
    assert_eq!(bl::context_choices(&missing).0.first().map(|(l, _)| l.as_str()), Some(DEFAULT_CTX_LABEL));
}

#[test]
fn basalt_pictures_toggle_writes_only_when_vision_changes() {
    let pack = r"D:\M\a.basalt";
    let base = bl::first_setup(pack, 8090);
    let mut p = PickerCtl::from_cfg(basalt_cfg(&base), &basalt_packs);
    assert!(p.view().vision_possible);
    assert!(!p.view().vision_on);
    p.set_vision(true);
    let (write, _) = p.write().expect("vision turned on");
    let mut out = basalt_cfg(&base);
    write(&mut out);
    let written = bl::configured_args(&out);
    assert_eq!(bl::vision_of(&written).as_deref(), Some("dynamic"));
    assert_eq!(written, bl::with_vision(&base, true), "other arguments kept");

    let dynamic = bl::with_vision(&base, true);
    let mut p = PickerCtl::from_cfg(basalt_cfg(&dynamic), &basalt_packs);
    assert!(p.view().vision_on);
    p.set_vision(false);
    let (write, _) = p.write().expect("vision turned off");
    let mut out = basalt_cfg(&dynamic);
    write(&mut out);
    let written = bl::configured_args(&out);
    assert_eq!(bl::vision_of(&written), None);
    assert_eq!(written, bl::with_vision(&dynamic, false), "other arguments kept");

    let mut cpu = base.clone();
    cpu.extend([bl::VISION_FLAG.to_string(), "cpu".to_string()]);
    let mut p = PickerCtl::from_cfg(basalt_cfg(&cpu), &basalt_packs);
    assert!(p.view().vision_on);
    assert!(p.write().is_none(), "an untouched custom mode writes nothing");
    p.choose(1);
    let (write, _) = p.write().expect("another pack");
    let mut out = basalt_cfg(&cpu);
    write(&mut out);
    let written = bl::configured_args(&out);
    assert_eq!(bl::vision_of(&written).as_deref(), Some("cpu"));
    assert_eq!(written, bl::with_pack(&cpu, r"D:\M\b.basalt"), "the custom mode and other arguments kept");
}

#[test]
fn basalt_first_pack_and_a_pack_outside_the_folder() {
    // basalt.exe set, no pack yet: each pack gets the first set-up on 8090
    let p = PickerCtl::from_cfg(basalt_cfg(&[]), &basalt_packs);
    assert_eq!(p.view().rows.len(), 2);
    let mut out = basalt_cfg(&[]);
    p.write().expect("first set-up").0(&mut out);
    assert_eq!(bl::configured_args(&out), bl::first_setup(r"D:\M\a.basalt", 8090));
    // the pack in use lives elsewhere: still listed (first), marked
    let p = PickerCtl::from_cfg(basalt_cfg(&bl::first_setup(r"E:\X\nano.basalt", 8090)), &basalt_packs);
    assert_eq!(p.view().rows[0], ("nano  ✓".to_string(), true));
    assert_eq!(p.view().rows.len(), 3);
    // no basalt.exe: no rows, Settings first
    let none = loads(r#"{"backend": "basalt", "launch_cmd": []}"#).unwrap();
    let p = PickerCtl::from_cfg(none, &basalt_packs);
    assert!(p.view().rows.is_empty());
    assert!(p.view().message.contains("basalt.exe"));
}

#[test]
fn switching_to_basalt_parks_strata_with_its_wait() {
    let strata = loads(r#"{"backend": "strata", "launch_cmd": ["C:\\py\\python.exe", "serve\\server.py"],
                          "port": 8080, "ready_timeout_s": 180}"#).unwrap();
    let p = PickerCtl::from_cfg(strata.clone(), &|_| (String::new(), Vec::new()));
    let mut out = strata.clone();
    p.engine_write("basalt").expect("a switch")(&mut out);
    assert_eq!(out.get("backend"), Some(&PyValue::Str("basalt".into())));
    let parked = out.get("engine_profiles").and_then(|t| t.get("strata")).unwrap();
    assert_eq!(parked.get("launch_cmd"), strata.get("launch_cmd"));
    assert_eq!(parked.get("ready_timeout_s"), Some(&PyValue::Int("180".into())));
}

/// Use on another engine's tab: the engine comes back from where it was parked and starts the model picked; the
/// engine that was in use is parked whole.
#[test]
fn a_model_of_another_engine_is_written_with_its_engine() {
    let basalt = bl::first_setup(r"D:\m\A.basalt", bl::DEFAULT_PORT);
    let start = basalt_cfg(&basalt);
    let llama = cfg_for(&start, "llama_cpp");
    assert_eq!(backend_of(&llama.to_serde()), "llama_cpp");
    assert_eq!(cfg_for(&llama, "llama_cpp"), llama, "the engine in use: unchanged");
    let packs = |c: &PyValue| {
        (String::new(), basalt_rows(c, &[r"D:\m\A.basalt".to_string(), r"D:\m\B.basalt".to_string()]))
    };
    let (a, b) = (r"d:\m\a.basalt", r"d:\m\b.basalt");
    // another pack
    let (write, name) = shelf_write_from(&llama, "basalt", b, None, None, None, &packs).expect("a change");
    assert_eq!(name, "B");
    let mut c = llama.clone();
    write(&mut c);
    assert_eq!(backend_of(&c.to_serde()), "basalt");
    assert_eq!(bl::pack_of(&bl::configured_args(&c)).as_deref(), Some(r"D:\m\B.basalt"));
    assert_eq!(bl::configured_args(&c)[2..], basalt[2..], "the flags Settings set are kept");
    // the pack it was parked with: the engine switch alone
    let (write, _) = shelf_write_from(&llama, "basalt", a, None, None, None, &packs).expect("the engine changes");
    let mut c = llama.clone();
    write(&mut c);
    assert_eq!(bl::configured_args(&c), basalt);
    assert!(shelf_write_from(&llama, "basalt", "gone", None, None, None, &packs).is_none());
    // in use already: nothing to write; another pack of the same engine is the picker's own write
    assert!(shelf_write_from(&start, "basalt", a, None, None, None, &packs).is_none());
    assert!(shelf_write_from(&start, "basalt", b, None, None, None, &packs).is_some());
    // two packs of one name, the one in use listed first: the one clicked is the one written
    let twins = |c: &PyValue| (String::new(), basalt_rows(c, &[r"E:\new\A.basalt".to_string()]));
    for cfg in [&start, &llama] {
        let (write, _) = shelf_write_from(cfg, "basalt", r"e:\new\a.basalt", None, None, None, &twins)
            .expect("the other A");
        let mut c = cfg.clone();
        write(&mut c);
        assert_eq!(bl::pack_of(&bl::configured_args(&c)).as_deref(), Some(r"E:\new\A.basalt"));
    }
    let rows = shelf_rows(&packs(&start).1);
    assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.current)).collect::<Vec<_>>(), [("A", true), ("B", false)]);
}

#[test]
fn current_model_is_chosen_and_unchanged_means_nothing_to_write() {
    let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    let v = p.view();
    assert_eq!(v.rows.len(), 2);
    assert_eq!(v.chosen, 0);
    assert!(v.rows[0].1);
    assert_eq!(v.ctx_labels[v.ctx_index as usize], "8K tokens");
    assert!(p.write().is_none(), "the model in use, unchanged: nothing to save");
    assert!(v.current_same && !v.current_changed, "the button is a status: Current model · in use");
}

#[test]
fn the_model_in_use_with_other_settings_can_restart_and_another_model_is_neither() {
    let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    let i = p.ctx.iter().position(|(_, n)| *n == Some(32768)).unwrap();
    p.set_context(i, true);
    let v = p.view();
    assert!(!v.current_same && v.current_changed && v.can_apply, "Restart with these settings");
    p.choose(1);
    let v = p.view();
    assert!(!v.current_same && !v.current_changed && v.can_apply);
}

#[test]
fn another_model_writes_its_launch_and_remembers_the_old() {
    let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    p.choose(1);
    // a never-configured model starts without the old model's context
    assert_eq!(p.view().ctx_index, 0);
    let (write, name) = p.write().expect("a change");
    assert_eq!(name, "b");
    let mut c = llama_cfg();
    write(&mut c);
    let cmd = llama_models::launch_cmd(&c);
    assert_eq!(&cmd[1..3], ["-m", r"C:\M\b.gguf"]);
    assert!(cmd.contains(&"--alias".to_string()));
    let table = llama_models::table_of(&c);
    assert!(table.iter().any(|(k, e)| k == r"c:\m\a.gguf" && e.args == ["-c", "8192"]));
}

#[test]
fn tray_list_and_pick_go_through_the_picker() {
    let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    let (items, cur) = tray_items(&p.rows);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|(l, k)| !l.contains('✓') && l == k));
    assert_eq!(cur.as_deref(), Some(items[0].1.as_str()), "the model in use is current");
    let key = items[1].1.clone();
    let (write, name) = tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), &key).expect("a change");
    assert_eq!(name, "b");
    let mut c = llama_cfg();
    write(&mut c);
    assert_eq!(&llama_models::launch_cmd(&c)[1..3], ["-m", r"C:\M\b.gguf"]);
    let same = tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), &items[0].1);
    assert!(same.is_none(), "the model in use: nothing to write");
    assert!(tray_write_from(PickerCtl::from_cfg(llama_cfg(), &fake_rows), "gone").is_none());
}

#[test]
fn context_choice_is_written() {
    let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    let i = p.ctx.iter().position(|(_, n)| *n == Some(32768)).unwrap();
    p.set_context(i, false);
    let (write, _) = p.write().unwrap();
    let mut c = llama_cfg();
    write(&mut c);
    assert_eq!(llama_models::context_of(&llama_models::launch_cmd(&c)[1..]), Some(32768));
}

#[test]
fn llama_shelf_picture_pick_uses_the_projector_beside_the_model() {
    let tmp = std::env::temp_dir().join(format!("agentstart-vision-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let model_path = tmp.join("a.gguf");
    let projector = tmp.join("mmproj-a.gguf");
    std::fs::write(&model_path, b"x").unwrap();
    std::fs::write(&projector, b"x").unwrap();
    let model = model(model_path.to_string_lossy().as_ref());
    let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, std::slice::from_ref(&model), None));
    let cfg = loads(&serde_json::json!({
        "backend": "llama_cpp",
        "launch_cmd": [r"C:\L\llama-server.exe", "-m", model_path.to_string_lossy(), "--no-mmproj"]
    }).to_string()).unwrap();
    let rows = shelf_rows(&rows_of(&cfg).1);
    assert!(rows[0].vision_possible && !rows[0].vision_on, "{rows:?}");
    assert_eq!(rows[0].projector, "mmproj-a.gguf", "the row can say which file it is");
    let id = rows[0].id.clone();
    assert!(PickerCtl::from_cfg(cfg.clone(), &rows_of).write().is_none(),
            "an already-off launch is unchanged, including --no-mmproj");
    let (write, _) = shelf_write_from(&cfg, "llama_cpp", &id, None, None, Some(true), &rows_of)
        .expect("pictures turned on");
    let mut on = cfg.clone();
    write(&mut on);
    assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&on)[1..]),
               Some(projector.to_string_lossy().into_owned()));
    assert!(shelf_write_from(&on, "llama_cpp", &id, None, None, Some(true), &rows_of).is_none());

    let (write, _) = shelf_write_from(&on, "llama_cpp", &id, None, None, Some(false), &rows_of)
        .expect("pictures turned off");
    let mut off = on.clone();
    write(&mut off);
    assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&off)[1..]), None);
    assert!(shelf_write_from(&off, "llama_cpp", &id, None, None, Some(false), &rows_of).is_none());
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn llama_pictures_take_the_models_own_projector_in_a_shared_folder() {
    let tmp = std::env::temp_dir().join(format!("agentstart-vision-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    for n in ["gemma-3-Q4.gguf", "qwen-vl-Q4.gguf", "mmproj-gemma-3-f16.gguf", "mmproj-qwen-vl-f16.gguf"] {
        std::fs::write(tmp.join(n), b"x").unwrap();
    }
    let path = |n: &str| tmp.join(n).to_string_lossy().into_owned();
    let models = [model(&path("gemma-3-Q4.gguf")), model(&path("qwen-vl-Q4.gguf"))];
    let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, &models, None));
    let cfg = loads(&serde_json::json!({
        "backend": "llama_cpp", "launch_cmd": [r"C:\L\llama-server.exe", "-m", path("gemma-3-Q4.gguf")]
    }).to_string()).unwrap();
    let rows = shelf_rows(&rows_of(&cfg).1);
    let qwen = rows.iter().find(|r| !r.current).unwrap();
    assert_eq!(qwen.projector, "mmproj-qwen-vl-f16.gguf", "{rows:?}");
    let (write, _) = shelf_write_from(&cfg, "llama_cpp", &qwen.id, None, None, Some(true), &rows_of).unwrap();
    let mut on = cfg.clone();
    write(&mut on);
    assert_eq!(llama_models::vision_of(&llama_models::launch_cmd(&on)[1..]), Some(path("mmproj-qwen-vl-f16.gguf")),
               "what is written is what the row named");
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn llama_shelf_write_applies_context_and_picture_picks_together() {
    let tmp = std::env::temp_dir().join(format!("agentstart-vision-combined-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let model_path = tmp.join("a.gguf");
    let projector = tmp.join("mmproj-a.gguf");
    std::fs::write(&model_path, b"x").unwrap();
    std::fs::write(&projector, b"x").unwrap();
    let model = model(model_path.to_string_lossy().as_ref());
    let rows_of = |c: &PyValue| ("test".into(), llama_rows(c, std::slice::from_ref(&model), None));
    let cfg = loads(&serde_json::json!({
        "backend": "llama_cpp",
        "launch_cmd": [r"C:\L\llama-server.exe", "-m", model_path.to_string_lossy(), "--ctx-size", "8192", "--no-mmproj"]
    }).to_string()).unwrap();
    let id = shelf_rows(&rows_of(&cfg).1)[0].id.clone();
    let (write, _) = shelf_write_from(&cfg, "llama_cpp", &id, Some(Some(16384)), None, Some(true), &rows_of)
        .expect("context and pictures changed");
    let mut out = cfg.clone();
    write(&mut out);
    let args = llama_models::launch_cmd(&out);
    assert_eq!(llama_models::context_of(&args[1..]), Some(16384));
    assert_eq!(llama_models::vision_of(&args[1..]), Some(projector.to_string_lossy().into_owned()));
    assert!(shelf_write_from(&out, "llama_cpp", &id, Some(Some(16384)), None, Some(true), &rows_of).is_none(),
            "both picks are in place");
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn engine_switch_parks_the_settings() {
    let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    assert!(p.engine_write("llama_cpp").is_none());
    assert!(p.engine_write("other").is_none());
    let w = p.engine_write("strata").unwrap();
    let mut c = llama_cfg();
    w(&mut c);
    assert_eq!(backend_of(&c.to_serde()), "strata");
    assert!(engine_profiles::has_profile(&c, "llama_cpp"));
    assert_eq!(c.get("launch_cmd"), Some(&PyValue::List(Vec::new())));
}

#[test]
fn a_program_without_a_model_gets_the_first_setup() {
    let cfg = loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe"]}"#).unwrap();
    let models = [llama_models::Model {
        path: r"C:\M\a.gguf".into(),
        name: "a".into(),
        size_bytes: 1 << 30,
        folder: r"C:\M".into(),
    }];
    let p = PickerCtl::from_cfg(cfg.clone(), &|c| ("x".into(), llama_rows(c, &models, None)));
    let (write, _) = p.write().unwrap();
    let mut c = cfg;
    write(&mut c);
    let cmd = llama_models::launch_cmd(&c);
    assert_eq!(cmd[1..], ["-m", r"C:\M\a.gguf", "--port", "9931", "--alias", "a"]);
    assert_eq!(c.get("port"), Some(&PyValue::Int("9931".into())));
}

fn found_build(dir: &str, backend: &'static str) -> Build {
    Build {
        program: format!(r"{dir}\llama-server.exe"),
        folder: dir.into(),
        backends: vec![backend],
        build: None,
        source: llama_finder::Source::Folder,
    }
}

fn model(path: &str) -> llama_models::Model {
    let name = ntpath::splitext(&ntpath::basename(path)).0.to_string();
    llama_models::Model { path: path.into(), name, size_bytes: 2 << 30, folder: ntpath::dirname(path) }
}

/// The search's answer handed in as poll() would take it (the walk itself is tested in system::llama_finder).
fn give(p: &mut PickerCtl, found: Found) {
    let (tx, rx) = mpsc::channel();
    tx.send(found).unwrap();
    p.search = Some((rx, Arc::new(AtomicBool::new(false))));
    assert!(p.poll());
    assert!(p.search.is_none());
}

#[test]
fn a_search_sets_llama_cpp_up_from_nothing() {
    let cfg = loads(r#"{"backend": "llama_cpp", "launch_cmd": []}"#).unwrap();
    let mut p = PickerCtl::from_cfg(cfg.clone(), &|c| ("x".into(), llama_rows(c, &[], None)));
    assert!(p.view().rows.is_empty());
    assert!(p.view().can_search);
    give(&mut p, Found {
        builds: vec![found_build(r"C:\best", "cuda"), found_build(r"C:\other", "cpu")],
        models: vec![model(r"D:\m\one.gguf")],
    });
    let v = p.view();
    assert_eq!(v.builds.len(), 2);
    assert_eq!(v.build_index, 0);
    assert_eq!(v.rows.len(), 1);
    assert!(v.message.contains("Found 1 model"), "{}", v.message);
    let (write, _) = p.write().expect("a first set-up");
    let mut c = cfg.clone();
    write(&mut c);
    let cmd = llama_models::launch_cmd(&c);
    assert_eq!(cmd[0], r"C:\best\llama-server.exe");
    assert_eq!(cmd[1..3], ["-m", r"D:\m\one.gguf"]);
    // another build: the same model with that program
    p.choose_build(1);
    let (write, _) = p.write().unwrap();
    let mut c = cfg;
    write(&mut c);
    assert_eq!(llama_models::launch_cmd(&c)[0], r"C:\other\llama-server.exe");
}

#[test]
fn a_search_keeps_the_build_in_use_and_adds_its_models() {
    let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    p.folder_models = vec![model(r"C:\M\a.gguf"), model(r"C:\M\b.gguf")];
    give(&mut p, Found {
        builds: vec![found_build(r"C:\new", "cuda"), found_build(r"C:\L", "cpu")],
        models: vec![model(r"C:\M\a.gguf"), model(r"E:\hf\c.gguf")],
    });
    let v = p.view();
    assert_eq!(v.build_index, 1, "the configured program stays chosen");
    assert_eq!(v.rows.len(), 3, "a.gguf once: {:?}", v.rows);
    assert!(v.rows[0].1, "the model in use stays marked and chosen");
    assert!(p.write().is_none(), "nothing changed yet");
    p.choose_build(0);
    let (write, _) = p.write().expect("a build change is a change");
    let mut c = llama_cfg();
    write(&mut c);
    let cmd = llama_models::launch_cmd(&c);
    assert_eq!(cmd[0], r"C:\new\llama-server.exe");
    assert!(cmd.contains(&"8192".to_string()), "the model keeps its own arguments: {cmd:?}");
}

/// A picker whose fit check answers `ans` (a recorder: nothing is run).
fn fit_picker(ans: Largest, reason: Option<&'static str>) -> PickerCtl {
    let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
    p.fit_reason_of = Arc::new(move |_| reason.map(str::to_string));
    p.fit_run = Arc::new(move |_| ans);
    p.choose(0);
    p
}

fn wait_fit(p: &mut PickerCtl) {
    for _ in 0..200 {
        if p.fit_job.is_none() {
            return;
        }
        p.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("no answer");
}

#[test]
fn largest_that_fits_writes_and_remembers_the_size() {
    let mut p = fit_picker(Largest::Ok(26112), None);
    let v = p.view();
    assert_eq!(v.ctx_labels[1], "Largest that fits the GPU");
    p.set_context(1, false);
    assert!(p.fit_job.is_some() && !p.view().can_apply, "no saving while it measures");
    wait_fit(&mut p);
    let v = p.view();
    assert_eq!(v.ctx_labels[v.ctx_index as usize], "26,112 tokens (fits the GPU)");
    assert_eq!(v.message, "Fits the GPU at 26,112 tokens");
    let (write, _) = p.write().unwrap();
    let mut c = llama_cfg();
    write(&mut c);
    assert_eq!(llama_models::context_of(&llama_models::launch_cmd(&c)[1..]), Some(26112));
    let t = llama_models::table_of(&c);
    let e = t.iter().find(|(k, _)| k == r"c:\m\a.gguf").map(|(_, e)| e).unwrap();
    assert_eq!(e.fit_context, Some(26112), "the size is remembered for the model");
    // opened again: the stored size is shown as the one that fits
    let mut again = PickerCtl::from_cfg(c, &fake_rows);
    again.choose(0);
    let v = again.view();
    assert_eq!(v.ctx_labels[v.ctx_index as usize], "26,112 tokens (fits the GPU)");
}

#[test]
fn largest_that_fits_when_it_cannot_or_does_not() {
    let mut p = fit_picker(Largest::Ok(1), Some("no NVIDIA card"));
    assert_eq!(p.view().ctx_labels[1], "Largest that fits the GPU · no NVIDIA card");
    let before = p.view().ctx_index;
    p.set_context(1, false);
    assert!(p.fit_job.is_none(), "nothing is run");
    assert_eq!(p.view().ctx_index, before);
    assert!(p.view().message.ends_with("no NVIDIA card"));
    let mut on = fit_picker(Largest::Ok(1), None);
    on.set_context(1, true);
    assert!(on.fit_job.is_none() && on.view().message.ends_with("turn llama.cpp off first"));
    let mut nofit = fit_picker(Largest::NoFit, None);
    nofit.set_context(1, false);
    wait_fit(&mut nofit);
    assert_eq!(nofit.view().ctx_index, before, "the entry before comes back");
    assert!(nofit.view().message.starts_with("Does not fit"));
    let mut full = fit_picker(Largest::Full, None);
    full.set_context(1, false);
    wait_fit(&mut full);
    assert_eq!(full.view().ctx_index, 0, "the whole context fits: Auto");
}

#[test]
fn largest_that_fits_never_runs_beside_an_unsaved_build() {
    let mut p = fit_picker(Largest::Ok(1), None);
    give(&mut p, Found { builds: vec![found_build(r"C:\found", "cuda")], models: Vec::new() });
    p.set_context(1, false);
    assert!(p.fit_job.is_none(), "nothing is run");
    assert!(p.view().message.contains("use this build first"), "{}", p.view().message);
}

#[test]
fn nothing_found_explains_itself() {
    let p = PickerCtl::from_cfg(llama_cfg(), &|_| ("x".into(), Vec::new()));
    let v = p.view();
    assert!(!v.can_apply);
    assert!(v.message.contains("No .gguf"));
}
