use super::*;
use crate::pyjson::loads;

const PACK: &str = r"D:\basalt-nano\models\nano\NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2.basalt";
const EXE: &str = r"D:\basalt-nano\basalt-nemochonk-nano\bin\basalt.exe";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn first_setup_is_the_recommended_command() {
    let args = first_setup(PACK, 8090);
    assert_eq!(args, s(&["serve", PACK, "--host", "127.0.0.1", "--port", "8090", "--max-context", "32768",
                         "--conversation-cache-mib", "768"]));
    assert_eq!(pack_of(&args).as_deref(), Some(PACK));
    assert_eq!(port_of(&args), Some(8090));
    assert_eq!(context_of(&args), Some(32768));
    assert_eq!(vision_of(&args), None);
    assert_eq!(spec_of(&args), None);
    assert_eq!(memory_setup_of(&args), Some(0), "Basalt's defaults until the user picks a setup");
    assert_eq!(extra_of(&args), s(&["--conversation-cache-mib", "768"]));
}

#[test]
fn the_pack_is_the_first_bare_word_or_model() {
    assert_eq!(pack_of(&s(&["serve", "a.basalt", "--port", "1"])).as_deref(), Some("a.basalt"));
    assert_eq!(pack_of(&s(&["serve", "--model", "b.basalt"])).as_deref(), Some("b.basalt"));
    assert_eq!(pack_of(&s(&["serve", "--model=c.basalt"])).as_deref(), Some("c.basalt"));
    assert_eq!(pack_of(&s(&["serve", "--port", "1"])), None, "a flag's value is not the pack");
    assert_eq!(pack_of(&s(&["doctor", "a.basalt"])), None, "not serve: no pack");
    assert_eq!(pack_of(&[]), None);
    let moved = with_pack(&s(&["serve", "--model", "old.basalt", "--port", "8090"]), "new.basalt");
    assert_eq!(moved, s(&["serve", "new.basalt", "--port", "8090"]));
    let moved = with_pack(&first_setup("old.basalt", 8090), "new.basalt");
    assert_eq!(moved[..2], s(&["serve", "new.basalt"]));
    assert_eq!(context_of(&moved), Some(32768), "the flags stay with another pack");
}

#[test]
fn controls_change_only_their_flag() {
    let args = first_setup(PACK, 8090);
    let a = with_context(&args, Some(65536));
    assert_eq!(context_of(&a), Some(65536));
    assert_eq!(a.len(), args.len());
    let a = with_vision(&a, true);
    assert_eq!(vision_of(&a).as_deref(), Some("dynamic"));
    let a = with_spec(&a, Some(0));
    assert_eq!(spec_of(&a), Some(0));
    let a = with_port(&a, 8080);
    assert_eq!(port_of(&a), Some(8080));
    assert_eq!(extra_of(&a), s(&["--conversation-cache-mib", "768"]), "the extra part is untouched");
    let off = with_spec(&with_vision(&a, false), None);
    assert_eq!((vision_of(&off), spec_of(&off)), (None, None));
    // a mode the user set (cpu, a GPU number) stays when vision stays on
    let cpu = s(&["serve", PACK, "--vision", "cpu", "--port", "8090"]);
    assert_eq!(vision_of(&with_vision(&cpu, true)).as_deref(), Some("cpu"));
    assert_eq!(vision_of(&s(&["serve", PACK, "--vision=off"])), None);
    assert_eq!(vision_of(&s(&["serve", PACK, "--vision", "--port", "1"])).as_deref(), Some(""), "bare --vision is on");
    assert_eq!(with_vision(&s(&["serve", PACK, "--vision", "--port", "1"]), false), s(&["serve", PACK, "--port", "1"]));
}

#[test]
fn extra_arguments_replace_only_the_extra_part() {
    let args = with_vision(&first_setup(PACK, 8090), true);
    let out = with_extra(&args, &s(&["--api-key-file", "k.txt"]));
    assert_eq!(out, s(&["serve", PACK, "--host", "127.0.0.1", "--port", "8090", "--max-context", "32768",
                        "--vision", "dynamic", "--api-key-file", "k.txt"]));
    assert_eq!(extra_of(&out), s(&["--api-key-file", "k.txt"]));
    assert_eq!(extra_of(&with_extra(&out, &[])), Vec::<String>::new());
}

#[test]
fn extra_arguments_may_not_hold_managed_or_refused_flags() {
    assert!(extra_problem(&s(&["--conversation-cache-mib", "512"])).is_none());
    let managed = ["--port", "--port=1", "--host", "--max-context", "--vision", "--spec", "--model", "--vram-reserve-mib"];
    for bad in managed {
        let why = extra_problem(&s(&[bad, "1"])).unwrap_or_default();
        assert!(why.starts_with("Use "), "{bad}: {why}");
    }
    for bad in ["--lazy", "--web-port", "--config", "--health-loading"] {
        assert!(extra_problem(&s(&[bad])).is_some(), "{bad}");
    }
    assert!(extra_problem(&s(&["serve"])).is_some());
    assert!(extra_problem(&s(&["other.basalt"])).is_some());
}

#[test]
fn a_memory_setup_sets_its_three_flags_and_nothing_else() {
    // the tuned command of 2026-12-20, as it is saved on the PC it was measured on
    let tuned = s(&["serve", PACK, "--host", "127.0.0.1", "--port", "8090", "--max-context", "262144",
                    "--conversation-cache-mib", "768", "--spec", "0", "--ram-reserve-mib", "6144", "--kv", "int8",
                    "--vram-reserve-mib", "256", "--pool-workers", "8", "--vision", "dynamic"]);
    assert_eq!(memory_setup_of(&tuned), Some(1), "Full speed");
    let room = with_memory_setup(&tuned, &MEMORY_SETUPS[2]);
    assert_eq!(memory_setup_of(&room), Some(2));
    let value = |a: &[String], f: &str| option_value(a, &[f]);
    assert_eq!((spec_of(&room), value(&room, RESERVE_FLAG).as_deref(), value(&room, RAM_RESERVE_FLAG).as_deref()),
               (Some(0), Some("3000"), Some("10240")));
    for (flag, v) in [("--kv", "int8"), ("--pool-workers", "8"), ("--conversation-cache-mib", "768")] {
        assert_eq!(value(&room, flag).as_deref(), Some(v), "{flag} stays");
    }
    assert_eq!((context_of(&room), port_of(&room)), (Some(262144), Some(8090)));
    assert_eq!(vision_of(&room).as_deref(), Some("dynamic"));
    assert_eq!(pack_of(&room).as_deref(), Some(PACK));
    let sorted = |a: &[String]| {
        let mut a = a.to_vec();
        a.sort();
        a
    };
    assert_eq!(sorted(&with_memory_setup(&room, &MEMORY_SETUPS[1])), sorted(&tuned), "and back: the same arguments");
    // the defaults remove the three flags: a first set-up is as it was
    let first = first_setup(PACK, 8090);
    for m in &MEMORY_SETUPS[1..] {
        assert_eq!(with_memory_setup(&with_memory_setup(&first, m), &MEMORY_SETUPS[0]), first, "{}", m.label);
    }
}

#[test]
fn any_other_mix_is_a_custom_memory_setup() {
    let full = with_memory_setup(&first_setup(PACK, 8090), &MEMORY_SETUPS[1]);
    assert_eq!(memory_setup_of(&with_spec(&full, None)), None, "drafts on again");
    assert_eq!(memory_setup_of(&with_option(&full, &[RAM_RESERVE_FLAG], Some("4096"))), None);
    assert_eq!(memory_setup_of(&with_option(&full, &[RESERVE_FLAG], Some("512"))), None);
    assert_eq!(memory_setup_of(&s(&["serve", PACK, "--spec", "0", "--vram-reserve-mib", "512"])), None);
    assert_eq!(memory_setup_of(&s(&["serve", PACK, "--ram-reserve-mib", "lots"])), None, "not a number");
    assert_eq!(memory_setup_of(&s(&["serve", PACK, "--ram-reserve-mib"])), None, "no value");
    // a context or picture change keeps the setup
    assert_eq!(memory_setup_of(&with_vision(&with_context(&full, Some(65536)), true)), Some(1));
}

#[test]
fn labels_and_root() {
    assert_eq!(pack_label(PACK), "NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2");
    assert_eq!(pack_label(r"C:\x\.basalt"), ".basalt");
    assert_eq!(install_root(EXE), r"D:\basalt-nano\basalt-nemochonk-nano");
    assert_eq!(install_root(r"C:\Basalt\basalt.exe"), r"C:\Basalt", "not in bin: its own folder");
}

#[test]
fn apply_writes_the_launch_keys_and_keeps_the_rest() {
    let mut cfg = loads(r#"{"backend": "basalt", "unknown_key": [1, 2], "ready_timeout_s": 180, "port": 8080}"#)
        .unwrap();
    let args = first_setup(PACK, 8090);
    assert!(!same_launch(&cfg, EXE, &args));
    apply_launch(&mut cfg, EXE, &args);
    assert_eq!(configured_program(&cfg).as_deref(), Some(EXE));
    assert_eq!(configured_args(&cfg), args);
    assert_eq!(cfg.get("port"), Some(&PyValue::Int("8090".into())));
    assert_eq!(cfg.get("endpoint_url"), Some(&PyValue::Str("http://127.0.0.1:8090/v1".into())));
    assert_eq!(cfg.get("launch_cwd"), Some(&PyValue::Str(r"D:\basalt-nano\basalt-nemochonk-nano".into())));
    assert_eq!(cfg.get("model_name"), Some(&PyValue::Str("NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2".into())));
    assert_eq!(cfg.get("ready_timeout_s"), Some(&PyValue::Int("1200".into())), "raised for a multi-minute load");
    assert!(cfg.get("unknown_key").is_some(), "unknown keys are kept");
    assert!(same_launch(&cfg, EXE, &args));
    // a longer wait the user set stays
    cfg.set("ready_timeout_s", PyValue::Int("3000".into()));
    apply_launch(&mut cfg, EXE, &args);
    assert_eq!(cfg.get("ready_timeout_s"), Some(&PyValue::Int("3000".into())));
}

#[test]
fn configured_program_needs_a_full_basalt_path() {
    let c = |cmd: &str| loads(&format!(r#"{{"launch_cmd": {cmd}}}"#)).unwrap();
    assert!(configured_program(&c(r#"["D:\\b\\bin\\basalt.exe", "serve"]"#)).is_some());
    assert!(configured_program(&c(r#"["D:\\b\\bin\\BASALT.EXE"]"#)).is_some());
    assert!(configured_program(&c(r#"["basalt.exe"]"#)).is_none(), "relative");
    assert!(configured_program(&c(r#"["C:\\py\\python.exe", "x"]"#)).is_none(), "another engine's command");
    assert!(configured_args(&c(r#"["C:\\py\\python.exe", "x"]"#)).is_empty());
}

#[test]
fn packs_in_settings_are_the_one_in_use_and_every_parked_one() {
    let cfg = loads(r#"{"backend": "strata", "launch_cmd": ["C:\\py.exe", "server.py"], "engine_profiles": {
        "basalt": {"launch_cmd": ["D:\\b\\basalt.exe", "serve", "D:\\m\\A.basalt", "--port", "8090"]},
        "other": {"launch_cmd": ["x.exe", "--model=D:\\m\\B.BASALT"]}, "llama_cpp": {"launch_cmd": ["l.exe", "-m", "c.gguf"]}}}"#)
        .unwrap();
    assert_eq!(packs_in_settings(&cfg), [r"D:\m\A.basalt", r"D:\m\B.BASALT"]);
    let cfg = loads(r#"{"launch_cmd": ["D:\\b\\basalt.exe", "serve", "\"D:\\m\\A.basalt\""]}"#).unwrap();
    assert_eq!(packs_in_settings(&cfg), [r"D:\m\A.basalt"]);
    assert!(packs_in_settings(&loads("{}").unwrap()).is_empty());
}

#[test]
fn a_packs_section_table_says_whether_it_has_vision() {
    let head = |version: u32, sections: &[(&str, u64)]| {
        let mut h = b"BASALTMF".to_vec();
        h.extend(version.to_le_bytes());
        h.extend((sections.len() as u32).to_le_bytes());
        h.resize(64, 0);
        for (name, bytes) in sections {
            let mut s = name.as_bytes().to_vec();
            s.resize(72, 0);
            s.extend(bytes.to_le_bytes());
            s.resize(128, 0);
            h.extend(s);
        }
        h
    };
    let with = [("meta", 9), ("vision/mmproj", 5), ("experts", 7)];
    assert_eq!(pack_has_vision(&head(3, &with)), Some(true));
    assert_eq!(pack_has_vision(&head(2, &with)), Some(true));
    assert_eq!(pack_has_vision(&head(3, &[("meta", 9), ("vision/mmproj.old", 5)])), Some(false), "the whole name");
    assert_eq!(pack_has_vision(&head(3, &[("vision/mmproj", 0)])), Some(false), "empty is absent");
    // anything else is unknown, never "no"
    assert_eq!(pack_has_vision(&head(4, &with)), None, "a newer format");
    assert_eq!(pack_has_vision(&head(3, &with)[..200]), None, "cut short");
    assert_eq!(pack_has_vision(b""), None);
    assert_eq!(pack_has_vision(&[b'x'; 4096]), None);
    let mut wild = head(3, &with);
    wild[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(pack_has_vision(&wild), None, "a count past the table");
}
