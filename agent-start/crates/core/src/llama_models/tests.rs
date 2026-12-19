//! llama_models against the golden data of xtask/golden_model_menu.py (the Python modules' own answers).

use super::*;
use crate::golden;
use crate::pyjson::{dumps_indent2, loads};
use serde_json::Value;

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

fn opt_strs(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn table(v: &Value) -> Table {
    v.as_array()
        .unwrap()
        .iter()
        .map(|kv| {
            let e = &kv[1];
            (kv[0].as_str().unwrap().to_string(), Entry {
                args: strs(&e["args"]),
                alias: e.get("alias") == Some(&Value::Bool(true)),
                fit_context: e.get("fit_context").and_then(Value::as_i64),
            })
        })
        .collect()
}

#[test]
fn golden_argument_helpers() {
    let g = golden::load("model_menu");
    let flag_sets: [&[&str]; 4] = [&["-c", "--ctx-size"], &["--alias", "-a"], &["--port"], &["--mmproj", "-mm"]];
    let cases = g["args"].as_array().unwrap();
    assert!(cases.len() > 300);
    for c in cases {
        let a = strs(&c["args"]);
        let sp = split(&a);
        assert_eq!(sp.model, opt_strs(&c["split"][0]), "split {a:?}");
        assert_eq!(sp.shared, strs(&c["split"][1]), "split {a:?}");
        assert_eq!(sp.own, strs(&c["split"][2]), "split {a:?}");
        assert_eq!(with_model(&a, r"C:\N\n.gguf"), strs(&c["with_model"]), "{a:?}");
        let mut k = 0;
        for (i, f) in flag_sets.iter().enumerate() {
            assert_eq!(option_value(&a, f), opt_strs(&c["option_value"][i]), "{a:?} {f:?}");
            for v in [None, Some("V")] {
                assert_eq!(with_option(&a, f, v), strs(&c["with_option"][k]), "{a:?} {f:?} {v:?}");
                k += 1;
            }
        }
        assert_eq!(context_of(&a), c["context_of"].as_i64(), "{a:?}");
        for (i, t) in [None, Some(0), Some(65536)].into_iter().enumerate() {
            assert_eq!(with_context(&a, t), strs(&c["with_context"][i]), "{a:?}");
        }
        assert_eq!(vision_of(&a), opt_strs(&c["vision_of"]), "{a:?}");
        assert_eq!(with_vision(&a, None), strs(&c["with_vision"][0]));
        assert_eq!(with_vision(&a, Some(r"C:\M\mm.gguf")), strs(&c["with_vision"][1]));
        assert_eq!(first_visit(&a), strs(&c["first_visit"]), "{a:?}");
        assert_eq!(with_short_name(&a, r"C:\M\Short-00002-of-00002.gguf"), strs(&c["with_short_name"]));
    }
    for c in g["names"].as_array().unwrap() {
        let m = c["m"].as_str().unwrap();
        assert_eq!(model_key(m, r"C:\L"), c["key"].as_str().unwrap(), "{m}");
        assert_eq!(model_key(m, ""), c["key0"].as_str().unwrap(), "{m}");
        assert_eq!(short_name(m), c["short"].as_str().unwrap(), "{m}");
        let (n, part) = model_name(m.rsplit('\\').next().unwrap());
        assert_eq!(n, c["model_name"][0].as_str().unwrap());
        assert_eq!(part.map(i64::from), c["model_name"][1].as_i64());
    }
    for c in g["label_of"].as_array().unwrap() {
        assert_eq!(label_of(c[0].as_str().unwrap()), c[1].as_str().unwrap());
    }
    for c in g["vision_files"].as_array().unwrap() {
        let names: Vec<String> = ["mmproj-z.gguf", "a.gguf", "MMPROJ-A.GGUF", "x"].map(String::from).to_vec();
        let got = vision_files(c[0].as_str().unwrap(), &names);
        let want: Vec<(String, String)> = serde_json::from_value(c[1].clone()).unwrap();
        assert_eq!(got, want);
    }
}

#[test]
fn golden_switch_and_apply() {
    let g = golden::load("model_menu");
    let cases = g["switch"].as_array().unwrap();
    assert!(cases.len() > 500);
    for c in cases {
        let cfg = loads(c[0].as_str().unwrap()).unwrap();
        let a = strs(&c[1]);
        let m = c[2].as_str().unwrap();
        let (args, snap) = switch_args(&cfg, &a, m, r"C:\L", &|_| false);
        assert_eq!(args, strs(&c[3]), "{c}");
        assert_eq!(snap, table(&c[4]), "{c}");
        let mut new = cfg.clone();
        apply(&mut new, Some(&a), &args, &snap, r"C:\L");
        assert_eq!(dumps_indent2(&new), c[5].as_str().unwrap(), "{c}");
    }
    for c in g["first_setup"].as_array().unwrap() {
        let cfg = loads(c[0].as_str().unwrap()).unwrap();
        let (args, snap) = first_setup(&cfg, c[1].as_str().unwrap(), 9931, r"C:\L");
        assert_eq!(args, strs(&c[2]), "{c}");
        assert_eq!(snap, table(&c[3]), "{c}");
    }
}

fn models(v: &Value) -> Vec<Model> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|m| Model {
            path: m["path"].as_str().unwrap().into(),
            name: m["name"].as_str().unwrap().into(),
            size_bytes: m["size_bytes"].as_u64().unwrap(),
            folder: m["folder"].as_str().unwrap().into(),
        })
        .collect()
}

#[test]
fn golden_labels_and_choices() {
    let g = golden::load("model_menu");
    for c in g["labels"].as_array().unwrap() {
        assert_eq!(unique_labels(&models(&c[0])), strs(&c[1]), "{c}");
    }
    let mut n = 0;
    for c in g["choices"].as_array().unwrap() {
        let cfg = loads(c[0].as_str().unwrap()).unwrap();
        let got = switch_choices(&cfg, &models(&c[1]), &|_| false, &|_| false);
        let want = c[2].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "{c}");
        for ((label, info, same_now), w) in got.iter().zip(want) {
            n += 1;
            assert_eq!(label, w[0].as_str().unwrap());
            assert_eq!(info.program, w[1].as_str().unwrap());
            assert_eq!(info.args, strs(&w[2]), "{w}");
            assert_eq!(info.models, table(&w[3]), "{w}");
            assert_eq!(*same_now, w[4].as_bool().unwrap(), "{w}");
            assert_eq!(info.model_name(), w[5].as_str().unwrap());
            let mut c2 = cfg.clone();
            apply_launch(&mut c2, info);
            assert_eq!(dumps_indent2(&c2), w[6].as_str().unwrap(), "{w}");
            assert_eq!(same_launch(&c2, info), w[7].as_bool().unwrap(), "{w}");
            assert_eq!(same_launch(&cfg, info), w[8].as_bool().unwrap(), "{w}");
        }
    }
    assert!(n > 20);
}

#[test]
fn ggufs_in_settings_are_every_file_a_launch_names() {
    let cfg = crate::pyjson::from_serde(&serde_json::json!({"backend": "basalt",
        "launch_cmd": [r"D:\b\basalt.exe", "serve", r"D:\m\A.basalt"],
        "engine_profiles": {"llama_cpp": {"launch_cwd": r"D:\w", "launch_cmd": [r"C:\l\llama-server.exe",
            "-m", r"D:\m\S-00001-of-00002.gguf", r"--mmproj=D:\m\v.GGUF", "-md", "draft.gguf", "--port", "1"]}}}));
    assert_eq!(ggufs_in_settings(&cfg), [r"D:\m\S-00001-of-00002.gguf", r"D:\m\S-00002-of-00002.gguf", r"D:\m\v.GGUF",
                                         r"D:\w\draft.gguf", r"C:\l\draft.gguf"]);
    let cfg = crate::pyjson::from_serde(&serde_json::json!({"launch_cmd": ["l.exe", "-m", "\"D:\\m\\a.gguf\""]}));
    assert_eq!(ggufs_in_settings(&cfg), [r"D:\m\a.gguf"]);
    assert!(ggufs_in_settings(&crate::pyjson::from_serde(&serde_json::json!({}))).is_empty());
}

#[test]
fn the_projector_offered_is_the_one_named_after_the_model() {
    let pick = |model: &str, names: &[&str]| {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let model = format!(r"C:\M\{model}");
        projector_for(&model, &vision_files(&model, &names)).map(|p| ntpath::basename(&p))
    };
    let both = ["mmproj-gemma-3-12b-f16.gguf", "mmproj-Qwen2.5-VL-7B-Instruct-f16.gguf"];
    assert_eq!(pick("Qwen2.5-VL-7B-Instruct-Q4_K_M.gguf", &both).as_deref(), Some(both[1]), "not the first by name");
    assert_eq!(pick("gemma-3-12b-it-Q4_K_M.gguf", &both).as_deref(), Some(both[0]));
    let sizes = ["mmproj-gemma-3-4b-f16.gguf", "mmproj-gemma-3-12b-f16.gguf"];
    assert_eq!(pick("gemma-3-4b-it-Q4_K_M.gguf", &sizes).as_deref(), Some(sizes[0]), "another size is another model");
    assert_eq!(pick("gemma-3-12b-it-Q4_K_M.gguf", &["mmproj-F16.gguf", sizes[1]]).as_deref(), Some(sizes[1]));
    assert_eq!(pick("Llama-4-Q4_K_M.gguf", &["mmproj-F16.gguf"]).as_deref(), Some("mmproj-F16.gguf"), "the only one");
    assert_eq!(pick("a.gguf", &["b.gguf"]), None);
}
