//! The fit rules on a fake PC (no file is opened, nothing is run): the cases of tests/test_llama_cpp.py's
//! t_fit_check / t_fit_largest.

use std::io::Cursor;

use super::*;
use crate::pyjson::loads;

const DIR: &str = r"C:\llama";
const MODEL: &str = r"C:\m\model.gguf";

/// The model has 64 blocks; the tool is there unless `no_tool`.
struct Fake {
    no_tool: bool,
}

impl FitFs for Fake {
    fn isfile(&self, p: &str) -> bool {
        p == MODEL || (p == r"C:\llama\llama-fit-params.exe" && !self.no_tool)
    }
    fn isdir(&self, p: &str) -> bool {
        p == DIR
    }
    fn block_count(&self, p: &str) -> Option<i64> {
        (p == MODEL).then_some(64)
    }
}

const FS: Fake = Fake { no_tool: false };

fn c(extra: &[&str]) -> PyValue {
    let mut cmd = vec![r"C:\llama\llama-server.exe", "-m", MODEL, "--port", "9931"];
    cmd.extend(extra);
    let list: Vec<String> = cmd.iter().map(|s| format!("{:?}", s)).collect();
    loads(&format!(r#"{{"backend": "llama_cpp", "launch_cmd": [{}], "port": 9931}}"#, list.join(", "))).unwrap()
}

fn a(extra: &[&str]) -> Option<Vec<String>> {
    fit_check(&c(extra), &FS).map(|f| f.args[2..].to_vec())
}

fn v(s: &[&str]) -> Option<Vec<String>> {
    Some(s.iter().map(|x| x.to_string()).collect())
}

#[test]
fn what_is_passed_on() {
    let chk = fit_check(&c(&[]), &FS).unwrap();
    assert_eq!(chk.program, r"C:\llama\llama-fit-params.exe");
    assert_eq!(chk.args, ["-m", MODEL]);
    assert_eq!(chk.timeout_s, FIT_TIMEOUT_S);
    assert_eq!(a(&["-c", "8192", "-fa", "on", "--host", "0.0.0.0", "--jinja", "-ctk", "q8_0"]),
               v(&["-c", "8192", "-fa", "on", "-ctk", "q8_0"]));
    assert_eq!(a(&["--ctx_size", "4096", "--no-kv-offload"]), v(&["--ctx-size", "4096", "--no-kv-offload"]));
    // an API key is never passed on, not even hidden in an allowed option
    assert_eq!(a(&["--api-key", "-secret-"]), v(&[]));
    assert_eq!(a(&["--api-key", "s3cr3t", "--override-kv", "x=s3cr3t"]), None);
    assert!(fit_check(&c(&["-c"]), &FS).is_none(), "an allowed option without its value");
    assert!(fit_check(&c(&[]), &Fake { no_tool: true }).is_none(), "no tool beside the server");
    for extra in [&["-ngl", "40"][..], &["--fit", "off"], &["-hf", "o/r"], &["--rpc", "h:1"], &["-ot", "x=CPU"],
                  &["-md", "d.gguf"], &["--spec-type", "mtp"], &["-dev", "none"], &["-sm", "row"], &["-np", "0"]] {
        assert!(fit_check(&c(extra), &FS).is_none(), "{extra:?}: no check");
    }
    for extra in [&["-ngl", "auto"][..], &["-ngl", "-1"], &["-fit", "on"], &["-sm", "none"], &["-dev", "CUDA0,CUDA1"]] {
        assert!(fit_check(&c(extra), &FS).is_some(), "{extra:?}: still checked");
    }
}

#[test]
fn slots() {
    assert_eq!(a(&[]), v(&[]));
    assert_eq!(a(&["-np", "4"]), v(&["-np", "4"]));
    assert_eq!(a(&["-np", "4", "-kvu"]), v(&[]));
    assert_eq!(a(&["-kvu", "-np", "4", "-no-kvu"]), v(&["-np", "4"]));
    assert_eq!(a(&["-np", "-1"]), v(&[]));
    assert_eq!(a(&["--kv-unified-per-slot", "8192"]), v(&["-c", "32768"]));
    assert_eq!(a(&["--kv-unified-per-slot", "8192", "-np", "2"]), v(&["-np", "2", "-c", "16384"]));
    assert_eq!(a(&["--kv-unified-per-slot", "8192", "-c", "4096"]), v(&["-c", "4096"]));
}

/// A GGUF header: (key, type, value) with types 4 (u32), 10 (u64), 8 (string), 9 (array of u32 / strings).
fn gguf(kvs: &[(&str, u32, &str)], version: u32) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(version.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend((kvs.len() as u64).to_le_bytes());
    let s = |b: &mut Vec<u8>, t: &str| {
        b.extend((t.len() as u64).to_le_bytes());
        b.extend(t.as_bytes());
    };
    for (k, t, val) in kvs {
        s(&mut b, k);
        b.extend(t.to_le_bytes());
        match t {
            4 => b.extend(val.parse::<u32>().unwrap().to_le_bytes()),
            10 => b.extend(val.parse::<u64>().unwrap().to_le_bytes()),
            8 => s(&mut b, val),
            9 => {
                // a string array of `val` words, then a float array of 3
                let words: Vec<&str> = val.split(' ').collect();
                b.extend(8u32.to_le_bytes());
                b.extend((words.len() as u64).to_le_bytes());
                for w in words {
                    s(&mut b, w);
                }
            }
            _ => unreachable!(),
        }
    }
    b
}

#[test]
fn gguf_header() {
    let qwen = gguf(&[("general.architecture", 8, "qwen3"), ("tokenizer.tokens", 9, "a b c"),
                      ("qwen3.block_count", 4, "64")], 3);
    assert_eq!(gguf_block_count(Cursor::new(qwen.clone())), Some(64));
    let early = gguf(&[("llama.block_count", 10, "40"), ("general.architecture", 8, "llama")], 2);
    assert_eq!(gguf_block_count(Cursor::new(early)), Some(40));
    let other = gguf(&[("general.architecture", 8, "qwen3"), ("clip.block_count", 4, "27")], 3);
    assert_eq!(gguf_block_count(Cursor::new(other)), None);
    assert_eq!(gguf_block_count(Cursor::new(gguf(&[("qwen3.block_count", 4, "64")], 1))), None, "v1");
    let zero = gguf(&[("general.architecture", 8, "qwen3"), ("qwen3.block_count", 4, "0")], 3);
    assert_eq!(gguf_block_count(Cursor::new(zero)), None);
    let mut cut = qwen.clone();
    cut.truncate(qwen.len() - 3);
    assert_eq!(gguf_block_count(Cursor::new(cut)), None);
    let mut bad_magic = qwen;
    bad_magic[..4].copy_from_slice(b"GGML");
    assert_eq!(gguf_block_count(Cursor::new(bad_magic)), None);
    assert_eq!(gguf_block_count(Cursor::new(Vec::new())), None);
    let mut huge = b"GGUF".to_vec();
    huge.extend(3u32.to_le_bytes());
    huge.extend(0u64.to_le_bytes());
    huge.extend(1u64.to_le_bytes());
    huge.extend((1u64 << 62).to_le_bytes());
    assert_eq!(gguf_block_count(Cursor::new(huge)), None, "a key longer than the limit");
}

#[test]
fn gguf_kv_shape_for_the_fit_badge() {
    let qwen = gguf(&[("general.architecture", 8, "qwen3"), ("tokenizer.tokens", 9, "a b c"),
                      ("qwen3.block_count", 4, "48"), ("qwen3.attention.head_count", 4, "32"),
                      ("qwen3.attention.head_count_kv", 4, "4"), ("qwen3.attention.key_length", 4, "128"),
                      ("qwen3.attention.value_length", 4, "128"), ("qwen3.context_length", 4, "262144")], 3);
    let k = gguf_kv_shape(Cursor::new(qwen)).unwrap();
    assert_eq!((k.layers, k.kv_heads, k.key_len, k.value_len, k.train_ctx), (48, 4, 128, 128, Some(262144)));
    // no key_length: embedding / heads; no head_count_kv: every head has its own
    let old = gguf(&[("general.architecture", 8, "llama"), ("llama.block_count", 10, "32"),
                     ("llama.embedding_length", 4, "4096"), ("llama.attention.head_count", 4, "32")], 2);
    let k = gguf_kv_shape(Cursor::new(old)).unwrap();
    assert_eq!((k.layers, k.kv_heads, k.key_len, k.value_len, k.train_ctx), (32, 32, 128, 128, None));
    let other = gguf(&[("general.architecture", 8, "qwen3"), ("clip.block_count", 4, "27")], 3);
    assert_eq!(gguf_kv_shape(Cursor::new(other)), None);
    assert_eq!(gguf_kv_shape(Cursor::new(Vec::new())), None);
}

#[test]
fn the_tools_answer() {
    let cfg = c(&[]);
    for (out, fits, frag) in [
        ("-c 8192 -ngl -1\n", Some(true), "fits on the GPU at -c 8192"),
        ("-c 8192 -ngl -1\r\n", Some(true), "fits"),
        ("-c 65536 -ngl 54", Some(false), "54 of 65 layers on the GPU at -c 65536, 11 on the CPU"),
        ("-c 32768 -ngl 63", Some(false), "63 of 65 layers"),
        ("-c 16384 -ngl 63", Some(false), "2 on the CPU"),
        ("-c 8192 -ngl 65", None, "all 65 layers on the GPU"),
        ("-c 8192 -ngl 70", None, "not judged"),
        ("-c 8192 -ngl 0", Some(false), "0 of 65"),
        ("--ctx-size 8192 --gpu-layers -1", Some(true), "fits"),
        ("--ctx-size 8192 --n-gpu-layers -1", Some(true), "fits"),
        ("-ngl auto", Some(true), "fits on the GPU"),
        ("-c 8192 -ngl 40 -ts 20,20", Some(false), "40 of 65"),
    ] {
        let r = parse_fit(out, &cfg, &FS);
        assert!(r.fits == fits && r.detail.contains(frag), "{out:?} -> {r:?}");
    }
    let r = parse_fit("-c 8192 -ngl 65", &c(&[]), &Fake { no_tool: false }.unknown());
    assert!(r.fits == Some(false) && r.detail.contains("unknown"), "{r:?}");
    let long = format!("-c {} -ngl -1", "9".repeat(2000));
    for out in ["", "   \r\n", "hello", "-c 8192", "-c 8192 -ngl", "-ngl -1 -ngl 5", "-c 8192 -ngl -1\n-c 4096 -ngl 3",
                "error: invalid argument: --port", "-ngl 1e3", "-ngl -5", "-ngl all", "-ngl 12abc",
                "-c 8192 -ngl -1 x", "-ngl\0 -1", &long, "load_backend: loaded CUDA backend\n-c 8192 -ngl -1",
                "ngl -1", "-c 8192 -ngl -1 -ot", "-c -ngl -1 5", "-ngl 9999999", "\u{202e}-ngl -1"] {
        let r = parse_fit(out, &cfg, &FS);
        assert!(r.fits.is_none() && !r.detail.is_empty(), "junk {out:?} -> {r:?}");
    }
    assert!(judge_fit("-c 8192 -ngl 10", Some(9)).fits.is_none());
    assert!(judge_fit("-c 8192 -ngl 9", Some(9)).fits.is_none());
    assert_eq!(judge_fit("-c 8192 -ngl 8", Some(9)).fits, Some(false));
}

impl Fake {
    /// The same PC with a model whose header cannot be read.
    fn unknown(self) -> Unknown {
        Unknown
    }
}

struct Unknown;
impl FitFs for Unknown {
    fn isfile(&self, p: &str) -> bool {
        FS.isfile(p)
    }
    fn isdir(&self, p: &str) -> bool {
        FS.isdir(p)
    }
    fn block_count(&self, _: &str) -> Option<i64> {
        None
    }
}

#[test]
fn when_the_largest_is_offered() {
    let base = |extra: &[&str]| {
        let mut e = vec!["-c", "8192"];
        e.extend(extra);
        fit_largest_reason(&c(&e), true, &FS)
    };
    assert_eq!(fit_largest_reason(&c(&["-c", "65536"]), true, &Fake { no_tool: true }).as_deref(),
               Some("no llama-fit-params.exe"));
    assert_eq!(base(&[]), None);
    assert_eq!(fit_largest_reason(&c(&[]), false, &FS).as_deref(), Some("no NVIDIA card"));
    for (extra, want) in [
        (&["-ngl", "40"][..], Some("not with -ngl 40")),
        (&["--gpu-layers", "0"], Some("not with -ngl 0")),
        (&["--fit", "off"], Some("not with --fit off")),
        (&["-ot", "blk=CPU"], Some("not with weights placed by hand (-ot / -ts)")),
        (&["-ts", "1,1"], Some("not with weights placed by hand (-ot / -ts)")),
        (&["-md", MODEL], Some("not with a draft model")),
        (&["--spec-type", "mtp"], Some("not with a draft model")),
        (&["--device", "none"], Some("not with --device none")),
        (&["--split-mode", "row"], Some("not with --split-mode row")),
        (&["--kv-unified-per-slot", "4096"], Some("not with --kv-unified-per-slot")),
        (&["-hf", "org/repo"], Some("the model comes from the network")),
        (&["-ngl", "auto", "-np", "2", "--jinja"], None),
    ] {
        assert_eq!(base(extra).as_deref(), want, "{extra:?}");
    }
    let missing = loads(r#"{"launch_cmd": ["C:\\llama\\llama-server.exe", "--port", "9931", "-m", "C:\\m\\x.gguf"]}"#)
        .unwrap();
    assert_eq!(fit_largest_reason(&missing, true, &FS).as_deref(), Some("no model file"));
    assert_eq!(fit_largest_reason(&loads("{}").unwrap(), true, &FS).as_deref(), Some("choose a build first"));
    assert_eq!(fit_block_reason(&c(&["-c"]), &FS).as_deref(), Some("not with these arguments"));
}

#[test]
fn the_largest_context() {
    let cfg = c(&["-c", "65536", "-np", "1"]);
    let run_with = |answers: Vec<Option<&str>>| {
        let mut it = answers.into_iter();
        let mut calls: Vec<FitCheck> = Vec::new();
        let got = largest_context(&cfg, true, &FS, &mut |chk| {
            calls.push(chk.clone());
            it.next().flatten().map(str::to_string)
        });
        (got, calls)
    };
    let (got, calls) = run_with(vec![Some("-c 26112 -ngl -1\n"), Some("-c 26112 -ngl -1\n")]);
    assert_eq!(got, Largest::Ok(26112));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].args, ["-m", MODEL, "-np", "1"], "the first run has NO context option");
    assert_eq!(calls[1].args, ["-m", MODEL, "-c", "26112", "-np", "1"]);
    for (answers, want, runs) in [
        (vec![Some("-c 26112 -ngl -1"), Some("-c 26112 -ngl 60")], Largest::Unconfirmed, 2),
        (vec![Some("-c 26112 -ngl -1"), None], Largest::Unconfirmed, 2),
        (vec![Some("-c 4096 -ngl 50")], Largest::NoFit, 1),
        (vec![Some("-c 0 -ngl -1")], Largest::Full, 1),
        (vec![None], Largest::Failed, 1),
        (vec![Some("junk")], Largest::Failed, 1),
        (vec![Some("-ngl -1")], Largest::Failed, 1),
    ] {
        let (got, calls) = run_with(answers.clone());
        assert_eq!((got, calls.len()), (want, runs), "{answers:?}");
    }
    let mut ran = 0;
    let greyed = largest_context(&c(&["-ngl", "40"]), true, &FS, &mut |_| {
        ran += 1;
        Some("-c 1 -ngl -1".into())
    });
    assert_eq!((greyed, ran), (Largest::Failed, 0), "a greyed-out launch runs nothing");
    let none = largest_context(&cfg, false, &FS, &mut |_| {
        ran += 1;
        None
    });
    assert_eq!((none, ran), (Largest::Failed, 0), "no NVIDIA card: nothing runs");
    assert_eq!(largest_text(Largest::Ok(26112)), "Fits the GPU at 26,112 tokens");
}
