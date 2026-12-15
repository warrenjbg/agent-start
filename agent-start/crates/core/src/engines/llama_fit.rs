//! llama.cpp's GPU-fit check (port of the fit half of `engines/llama_cpp.py`): which arguments
//! llama-fit-params.exe is given, when a check would be meaningless and why, the model's layer count from its GGUF
//! header, the tool's one-line answer, and "the largest context that fits the GPU" (two runs of the tool).
//!
//! Running the tool stays out of this crate: `fit_check::gate` decides whether it may run and the system crate's
//! runner runs it. The arguments passed on are an ALLOW-list of the options that change the fit's answer (model,
//! context, batch, KV cache, flash attention, devices, the fit's own knobs); everything else is dropped, so an API
//! key, --log-file or a server-only option never reaches the tool. File-system facts come from a [`FitFs`].

use std::io::{Read, Seek, SeekFrom};

use crate::fit_check::FitCheck;
use crate::llama_models::{self, flag};
use crate::ntpath;
use crate::pyjson::PyValue;

pub const FIT_EXE: &str = "llama-fit-params.exe";
/// measured < 2 s for a 27B model; the runner caps any value at 60 s
pub const FIT_TIMEOUT_S: f64 = 20.0;
pub const FIT_LARGEST_LABEL: &str = "Largest that fits the GPU";

/// options passed on with their value (common/arg.cpp, all registered for every example)
const PASS_VALUE: [&str; 21] = [
    "-c", "--ctx-size", "-b", "--batch-size", "-ub", "--ubatch-size", "-fa", "--flash-attn", "-ctk",
    "--cache-type-k", "-ctv", "--cache-type-v", "-dev", "--device", "-mg", "--main-gpu", "-sm", "--split-mode",
    "-fit", "--fit", "--override-kv",
];
const PASS_VALUE_FIT: [&str; 4] = ["-fitt", "--fit-target", "-fitc", "--fit-ctx"];
/// options without a value
const PASS_FLAG: [&str; 7] =
    ["--swa-full", "-kvo", "--kv-offload", "-nkvo", "--no-kv-offload", "--op-offload", "--no-op-offload"];
const PARALLEL: [&str; 2] = ["-np", "--parallel"];
const KV_UNIFIED_ON: [&str; 2] = ["-kvu", "--kv-unified"];
const KV_UNIFIED_OFF: [&str; 2] = ["-no-kvu", "--no-kv-unified"];
const KV_PER_SLOT: &str = "--kv-unified-per-slot";
const MODEL_PATH: [&str; 2] = ["-m", "--model"];
const GPU_LAYERS: [&str; 3] = ["-ngl", "--gpu-layers", "--n-gpu-layers"];
/// the model (or a part) comes from the network, or remote devices: the tool would download or contact others
const REMOTE: [&str; 22] = [
    "-hf", "-hfr", "--hf-repo", "-hff", "--hf-file", "-mu", "--model-url", "-dr", "--docker-repo", "--rpc",
    "--embd-gemma-default", "--fim-qwen-1.5b-default", "--fim-qwen-3b-default", "--fim-qwen-7b-default",
    "--fim-qwen-7b-spec", "--fim-qwen-14b-spec", "--fim-qwen-30b-default", "--gpt-oss-20b-default",
    "--gpt-oss-120b-default", "--vision-gemma-4b-default", "--vision-gemma-12b-default", "--spec-default",
];
/// the user placed weights by hand: common/fit.cpp aborts the fit
const PLACED_BY_USER: [&str; 8] =
    ["-ot", "--override-tensor", "-cmoe", "--cpu-moe", "-ncmoe", "--n-cpu-moe", "-ts", "--tensor-split"];
/// a draft model is fitted together with the main one; for the tool these are server-only
const DRAFT: [&str; 7] =
    ["-md", "--model-draft", "--spec-draft-model", "-hfd", "-hfrd", "--hf-repo-draft", "--spec-draft-hf"];
/// values always consumed with their option, even when they look like an option (secrets first)
const ALWAYS_VALUE: [&str; 7] =
    ["--api-key", "--api-key-file", "-hft", "--hf-token", "--ssl-key-file", "--ssl-cert-file", "--connect-code"];

/// What the fit rules need from the PC.
pub trait FitFs {
    fn isfile(&self, path: &str) -> bool;
    fn isdir(&self, path: &str) -> bool;
    /// gguf_block_count of that file (the caller opens it; [`gguf_block_count`] reads it)
    fn block_count(&self, path: &str) -> Option<i64>;
}

/// What a check found: fits true = everything on the GPU, false = part of the model runs on the CPU, None = cannot
/// tell. `detail` is for the log.
#[derive(Debug, Clone, PartialEq)]
pub struct FitReport {
    pub fits: Option<bool>,
    pub detail: String,
}

fn values<'a>(args: &'a [String], names: &[&str]) -> Vec<Option<&'a str>> {
    (0..args.len())
        .filter(|&i| names.contains(&flag(&args[i]).as_str()))
        .map(|i| args.get(i + 1).map(String::as_str))
        .collect()
}

fn last_value(args: &[String], names: &[&str]) -> Option<String> {
    values(args, names).into_iter().flatten().last().map(|v| v.trim().to_string())
}

/// `[-+]?(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?` matched against the whole text
fn is_number(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let int = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    i += int;
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += frac;
    }
    if int == 0 && frac == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let e = b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
        if e == 0 {
            return false;
        }
        i = j + e;
    }
    i == b.len()
}

fn looks_like_option(t: &str) -> bool {
    t.starts_with('-') && t.chars().count() > 1 && !is_number(t)
}

/// The last -kvu / -no-kvu wins. None = not given.
fn kv_unified(args: &[String]) -> Option<bool> {
    let mut state = None;
    for t in args {
        let f = flag(t);
        if KV_UNIFIED_ON.contains(&f.as_str()) {
            state = Some(true);
        } else if KV_UNIFIED_OFF.contains(&f.as_str()) {
            state = Some(false);
        }
    }
    state
}

fn api_keys(cfg: &PyValue, args: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(PyValue::Str(k)) = cfg.get("api_key")
        && !k.trim().is_empty()
    {
        keys.push(k.trim().to_string());
    }
    for v in values(args, &["--api-key"]) {
        keys.extend(v.unwrap_or("").split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string));
    }
    keys
}

fn contains_secret(args: &[String], keys: &[String]) -> bool {
    args.iter().any(|a| keys.iter().any(|k| a == k || (k.chars().count() >= 4 && a.contains(k.as_str()))))
}

fn launch_args(cfg: &PyValue) -> Option<Vec<String>> {
    llama_models::configured_program(cfg)?;
    Some(llama_models::launch_cmd(cfg)[1..].to_vec())
}

fn fit_off(v: &str) -> bool {
    matches!(v.to_lowercase().as_str(), "off" | "0" | "false" | "disabled")
}

fn ngl_auto(v: Option<&str>) -> bool {
    matches!(v.unwrap_or("").trim().to_lowercase().as_str(), "auto" | "-1")
}

/// The model file the launch loads (the LAST -m), absolute.
pub fn fit_model_path(cfg: &PyValue, fs: &dyn FitFs) -> Option<String> {
    llama_models::current_model_path(cfg, &|p| fs.isdir(p))
}

/// The llama-fit-params arguments for this config, or None when a check would be meaningless.
pub fn fit_args(cfg: &PyValue, fs: &dyn FitFs) -> Option<Vec<String>> {
    let args = launch_args(cfg)?;
    let flags: Vec<String> = args.iter().map(|a| flag(a)).collect();
    let has = |set: &[&str]| flags.iter().any(|f| set.contains(&f.as_str()));
    if has(&REMOTE) || has(&PLACED_BY_USER) || has(&DRAFT) {
        return None;
    }
    if last_value(&args, &["--spec-type"]).is_some_and(|s| s.to_lowercase().contains("mtp")) {
        return None;
    }
    if values(&args, &GPU_LAYERS).into_iter().any(|v| !ngl_auto(v)) {
        return None;
    }
    if last_value(&args, &["-fit", "--fit"]).is_some_and(|v| fit_off(&v)) {
        return None;
    }
    if last_value(&args, &["-dev", "--device"]).is_some_and(|v| v.to_lowercase() == "none") {
        return None;
    }
    let split_off = |v: String| matches!(v.to_lowercase().as_str(), "row" | "tensor");
    if last_value(&args, &["-sm", "--split-mode"]).is_some_and(split_off) {
        return None;
    }
    let model = fit_model_path(cfg, fs).filter(|m| fs.isfile(m))?;
    let unified = kv_unified(&args);
    let mut out: Vec<String> = vec!["-m".into(), model];
    let (mut per_slot, mut np_val): (Option<String>, Option<String>) = (None, None);
    let mut i = 0;
    while i < args.len() {
        let f = flag(&args[i]);
        let nxt = args.get(i + 1);
        let fs_ = f.as_str();
        if MODEL_PATH.contains(&fs_) {
            i += 2; // the model is passed once, absolute, above
        } else if PASS_VALUE.contains(&fs_) || PASS_VALUE_FIT.contains(&fs_) {
            let v = nxt?; // the server would refuse this command line
            out.push(f.clone());
            out.push(v.clone());
            i += 2;
        } else if PASS_FLAG.contains(&fs_) {
            out.push(f.clone());
            i += 1;
        } else if PARALLEL.contains(&fs_) {
            np_val = nxt.cloned();
            i += 2;
        } else if fs_ == KV_PER_SLOT {
            per_slot = nxt.cloned();
            i += 2;
        } else if GPU_LAYERS.contains(&fs_) || ALWAYS_VALUE.contains(&fs_) {
            i += 2;
        } else if nxt.is_some_and(|n| looks_like_option(&f) && !looks_like_option(n)) {
            i += 2; // an option that is not passed on, with its value
        } else {
            i += 1;
        }
    }
    let mut n_par: Option<i64> = None;
    if let Some(v) = np_val {
        let n: i64 = v.trim().parse().ok()?;
        if n == 0 {
            return None; // the server refuses -np 0
        }
        n_par = Some(n);
    }
    let auto_np = n_par.is_none_or(|n| n < 0);
    if !auto_np && unified != Some(true) {
        out.push("-np".into());
        out.push(n_par.unwrap_or(1).to_string());
    }
    if let Some(ps) = per_slot
        && values(&args, &["-c", "--ctx-size"]).is_empty()
    {
        let n: i64 = ps.trim().parse().ok()?;
        if n > 0 {
            let slots = if auto_np { 4 } else { n_par.unwrap_or(1) };
            out.push("-c".into());
            out.push((slots * n).to_string());
        }
    }
    if contains_secret(&out, &api_keys(cfg, &args)) {
        return None; // never hand an API key to another program
    }
    Some(out)
}

/// Why fit_args gives no arguments, in a few words; None when it does. Same refusals, same order.
pub fn fit_block_reason(cfg: &PyValue, fs: &dyn FitFs) -> Option<String> {
    let Some(args) = launch_args(cfg) else { return Some("choose a build first".into()) };
    let flags: Vec<String> = args.iter().map(|a| flag(a)).collect();
    let has = |set: &[&str]| flags.iter().any(|f| set.contains(&f.as_str()));
    if has(&REMOTE) {
        return Some("the model comes from the network".into());
    }
    if has(&PLACED_BY_USER) {
        return Some("not with weights placed by hand (-ot / -ts)".into());
    }
    let spec = last_value(&args, &["--spec-type"]);
    if has(&DRAFT) || spec.is_some_and(|s| s.to_lowercase().contains("mtp")) {
        return Some("not with a draft model".into());
    }
    for v in values(&args, &GPU_LAYERS) {
        if !ngl_auto(v) {
            let short: String = v.unwrap_or("").trim().chars().take(8).collect();
            return Some(format!("not with -ngl {short}").trim_end().to_string());
        }
    }
    if last_value(&args, &["-fit", "--fit"]).is_some_and(|v| fit_off(&v)) {
        return Some("not with --fit off".into());
    }
    if last_value(&args, &["-dev", "--device"]).is_some_and(|v| v.to_lowercase() == "none") {
        return Some("not with --device none".into());
    }
    if let Some(sm) = last_value(&args, &["-sm", "--split-mode"]).map(|v| v.to_lowercase())
        && (sm == "row" || sm == "tensor")
    {
        return Some(format!("not with --split-mode {sm}"));
    }
    if fit_model_path(cfg, fs).is_none_or(|m| !fs.isfile(&m)) {
        return Some("no model file".into());
    }
    if fit_args(cfg, fs).is_none() {
        return Some("not with these arguments".into());
    }
    None
}

/// The check for this config: llama-fit-params.exe from the configured llama-server.exe's own folder with
/// fit_args. None when nothing is configured, the tool is not there, or the check would be meaningless.
pub fn fit_check(cfg: &PyValue, fs: &dyn FitFs) -> Option<FitCheck> {
    let prog = llama_models::configured_program(cfg)?;
    let tool = ntpath::join(&ntpath::dirname(&prog), FIT_EXE);
    if !fs.isfile(&tool) {
        return None;
    }
    Some(FitCheck { program: tool, args: fit_args(cfg, fs)?, timeout_s: FIT_TIMEOUT_S })
}

// ------------------------------------------------------------------------------------------- GGUF header
const GGUF_MAX_KV: u64 = 100_000;
const GGUF_MAX_ELEMS: u64 = 4_000_000;
const GGUF_MAX_STR: u64 = 1 << 20;
const GGUF_STRING: u32 = 8;
const GGUF_ARRAY: u32 = 9;

fn scalar_size(t: u32) -> Option<u64> {
    match t {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

struct Gguf<R> {
    r: R,
    elems: u64,
}

impl<R: Read + Seek> Gguf<R> {
    fn bytes(&mut self, n: usize) -> Option<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.r.read_exact(&mut b).ok()?;
        Some(b)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
    fn skip(&mut self, n: u64) -> Option<()> {
        self.r.seek(SeekFrom::Current(i64::try_from(n).ok()?)).ok().map(|_| ())
    }
    fn string(&mut self, keep: bool) -> Option<Option<Vec<u8>>> {
        let n = self.u64()?;
        if n > GGUF_MAX_STR {
            return None;
        }
        if keep {
            return Some(Some(self.bytes(n as usize)?));
        }
        self.skip(n)?;
        Some(None)
    }
    /// a signed or unsigned integer of type t, as i64
    fn int(&mut self, t: u32) -> Option<i64> {
        let b = self.bytes(scalar_size(t)? as usize)?;
        Some(match t {
            0 => i64::from(b[0]),
            1 => i64::from(b[0] as i8),
            2 => i64::from(u16::from_le_bytes([b[0], b[1]])),
            3 => i64::from(i16::from_le_bytes([b[0], b[1]])),
            4 => i64::from(u32::from_le_bytes(b[..4].try_into().ok()?)),
            5 => i64::from(i32::from_le_bytes(b[..4].try_into().ok()?)),
            10 => i64::try_from(u64::from_le_bytes(b[..8].try_into().ok()?)).ok()?,
            11 => i64::from_le_bytes(b[..8].try_into().ok()?),
            _ => return None,
        })
    }
}

fn is_int_type(t: u32) -> bool {
    matches!(t, 0..=5 | 10 | 11)
}

/// `<general.architecture>.block_count` from a GGUF header (v2/v3), or None. Reads only the metadata; bounded.
pub fn gguf_block_count<R: Read + Seek>(r: R) -> Option<i64> {
    let mut g = Gguf { r, elems: 0 };
    if g.bytes(4)? != b"GGUF" || !matches!(g.u32()?, 2 | 3) {
        return None;
    }
    g.u64()?; // tensor count
    let n_kv = g.u64()?;
    if n_kv > GGUF_MAX_KV {
        return None;
    }
    let mut arch: Option<String> = None;
    let mut counts: Vec<(String, i64)> = Vec::new();
    for _ in 0..n_kv {
        let key = String::from_utf8_lossy(&g.string(true)?.unwrap_or_default()).into_owned();
        let vt = g.u32()?;
        if vt == GGUF_STRING {
            if let Some(v) = g.string(key == "general.architecture")? {
                arch = Some(String::from_utf8_lossy(&v).into_owned());
            }
        } else if is_int_type(vt) && key.ends_with(".block_count") {
            let v = g.int(vt)?;
            counts.push((key[..key.len() - ".block_count".len()].to_string(), v));
        } else if let Some(n) = scalar_size(vt) {
            g.skip(n)?;
        } else if vt == GGUF_ARRAY {
            let (et, n) = (g.u32()?, g.u64()?);
            if let Some(sz) = scalar_size(et) {
                g.skip(sz.checked_mul(n)?)?;
            } else if et == GGUF_STRING {
                g.elems = g.elems.saturating_add(n);
                if g.elems > GGUF_MAX_ELEMS {
                    return None;
                }
                for _ in 0..n {
                    g.string(false)?;
                }
            } else {
                return None; // nested arrays: not in llama.cpp's metadata
            }
        } else {
            return None;
        }
        if let Some(a) = &arch
            && let Some((_, c)) = counts.iter().find(|(k, _)| k == a)
        {
            return (0 < *c && *c < 100_000).then_some(*c);
        }
    }
    None
}

/// The KV-cache shape from a GGUF header (v2/v3) for the fit badge: `<arch>.block_count`,
/// `.attention.head_count_kv` (a per-layer array: its largest), `.attention.key_length` / `.value_length` (else
/// embedding_length / head_count) and `.context_length`. Reads only the metadata; bounded like
/// [`gguf_block_count`]. None when the shape is incomplete.
pub fn gguf_kv_shape<R: Read + Seek>(r: R) -> Option<crate::fit_badge::KvShape> {
    const WANT: [&str; 7] = [
        ".block_count", ".attention.head_count_kv", ".attention.head_count", ".attention.key_length",
        ".attention.value_length", ".embedding_length", ".context_length",
    ];
    let mut g = Gguf { r, elems: 0 };
    if g.bytes(4)? != b"GGUF" || !matches!(g.u32()?, 2 | 3) {
        return None;
    }
    g.u64()?; // tensor count
    let n_kv = g.u64()?;
    if n_kv > GGUF_MAX_KV {
        return None;
    }
    let mut arch: Option<String> = None;
    let mut ints: Vec<(String, i64)> = Vec::new();
    let wanted = |k: &str| WANT.iter().any(|w| k.ends_with(w));
    for _ in 0..n_kv {
        let key = String::from_utf8_lossy(&g.string(true)?.unwrap_or_default()).into_owned();
        let vt = g.u32()?;
        if vt == GGUF_STRING {
            if let Some(v) = g.string(key == "general.architecture")? {
                arch = Some(String::from_utf8_lossy(&v).into_owned());
            }
        } else if is_int_type(vt) && wanted(&key) {
            ints.push((key, g.int(vt)?));
        } else if let Some(n) = scalar_size(vt) {
            g.skip(n)?;
        } else if vt == GGUF_ARRAY {
            let (et, n) = (g.u32()?, g.u64()?);
            if is_int_type(et) && wanted(&key) && n <= 4096 {
                let mut most = None;
                for _ in 0..n {
                    let v = g.int(et)?;
                    most = Some(most.map_or(v, |m: i64| m.max(v)));
                }
                ints.extend(most.map(|m| (key, m)));
            } else if let Some(sz) = scalar_size(et) {
                g.skip(sz.checked_mul(n)?)?;
            } else if et == GGUF_STRING {
                g.elems = g.elems.saturating_add(n);
                if g.elems > GGUF_MAX_ELEMS {
                    return None;
                }
                for _ in 0..n {
                    g.string(false)?;
                }
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    let arch = arch?;
    let get = |suffix: &str| {
        let k = format!("{arch}{suffix}");
        ints.iter().find(|(key, _)| *key == k).map(|(_, v)| *v).filter(|v| *v > 0 && *v < 10_000_000)
    };
    let layers = get(".block_count")?;
    let heads = get(".attention.head_count");
    let kv_heads = get(".attention.head_count_kv").or(heads)?;
    let per_head = get(".embedding_length").zip(heads).map(|(e, h)| e / h);
    let key_len = get(".attention.key_length").or(per_head)?;
    let value_len = get(".attention.value_length").unwrap_or(key_len);
    Some(crate::fit_badge::KvShape { layers, kv_heads, key_len, value_len, train_ctx: get(".context_length") })
}

// ------------------------------------------------------------------------------------------- the tool's answer
/// The tool's one stdout line as (option, value) pairs (long spellings folded to short ones), or None for anything
/// that is not exactly one line of `-option value` pairs with exactly one layer count.
pub fn parse_fit_line(stdout: &str) -> Option<Vec<(String, String)>> {
    let text = stdout.trim();
    if text.is_empty() || text.chars().count() > 1024 || text.contains(['\n', '\r', '\0']) {
        return None;
    }
    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() % 2 == 1 {
        return None;
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut n_layers = 0;
    for pair in toks.chunks(2) {
        let (opt, val) = (flag(pair[0]), pair[1]);
        // --?[A-Za-z][A-Za-z0-9-]*
        let body = opt.strip_prefix("--").or_else(|| opt.strip_prefix('-')).unwrap_or("");
        let ok = body.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !ok || looks_like_option(val) {
            return None;
        }
        let opt = match opt.as_str() {
            "--ctx-size" => "-c",
            "--gpu-layers" | "--n-gpu-layers" => "-ngl",
            "--tensor-split" => "-ts",
            "--override-tensor" => "-ot",
            o => o,
        }
        .to_string();
        if opt == "-ngl" {
            n_layers += 1;
        }
        out.retain(|(k, _)| *k != opt);
        out.push((opt, val.to_string()));
    }
    (n_layers == 1).then_some(out)
}

fn get<'a>(line: &'a [(String, String)], k: &str) -> Option<&'a str> {
    line.iter().find(|(o, _)| o == k).map(|(_, v)| v.as_str())
}

fn all_digits(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit())
}

/// The verdict on the tool's answer (judge_fit): -ngl -1 / auto fits; N whole layers short of block_count + 1
/// means part of the model runs on the CPU; one layer short or all layers but part of one is not judged.
pub fn judge_fit(stdout: &str, block_count: Option<i64>) -> FitReport {
    let r = |fits, detail: String| FitReport { fits, detail };
    let Some(line) = parse_fit_line(stdout) else {
        return r(None, format!("llama-fit-params: unreadable answer ({} line(s))", stdout.lines().count()));
    };
    let ctx = get(&line, "-c").filter(|c| all_digits(c, usize::MAX));
    let at = ctx.map(|c| format!(" at -c {c}")).unwrap_or_default();
    let ngl_raw = get(&line, "-ngl").unwrap_or("");
    let ngl = ngl_raw.to_lowercase();
    if ngl == "-1" || ngl == "auto" {
        return r(Some(true), format!("llama-fit-params: fits on the GPU{at}"));
    }
    if !all_digits(&ngl, 6) {
        let short: String = ngl_raw.chars().take(20).collect();
        return r(None, format!("llama-fit-params: unexpected layer count '{short}'"));
    }
    let n: i64 = ngl.parse().unwrap_or(0);
    let Some(blocks) = block_count else {
        let detail = format!("llama-fit-params: only {n} layers fit on the GPU{at} (model's layer count unknown)");
        return r(Some(false), detail);
    };
    let total = blocks + 1;
    if n == total - 1 {
        return r(None, format!("llama-fit-params: {n} of {total} layers on the GPU{at}, 1 on the CPU; not judged"));
    }
    if n < total {
        let detail = format!("llama-fit-params: {n} of {total} layers on the GPU{at}, {} on the CPU", total - n);
        return r(Some(false), detail);
    }
    r(None, format!("llama-fit-params: all {total} layers on the GPU{at} but not all of one layer; not judged"))
}

/// judge_fit with the model's layer count read from the configured model's GGUF header when it is needed.
pub fn parse_fit(stdout: &str, cfg: &PyValue, fs: &dyn FitFs) -> FitReport {
    let needs_blocks =
        parse_fit_line(stdout).is_some_and(|l| get(&l, "-ngl").is_some_and(|v| all_digits(v, usize::MAX)));
    let blocks = if needs_blocks { fit_model_path(cfg, fs).and_then(|m| fs.block_count(&m)) } else { None };
    judge_fit(stdout, blocks)
}

// ------------------------------------------------------------------------------------------- largest context
fn with_launch_context(cfg: &PyValue, tokens: Option<i64>) -> PyValue {
    let cmd = llama_models::launch_cmd(cfg);
    let mut out = cmd[..cmd.len().min(1)].to_vec();
    out.extend(llama_models::with_context(cmd.get(1..).unwrap_or(&[]), tokens));
    let mut c = cfg.clone();
    c.set("launch_cmd", PyValue::List(out.into_iter().map(PyValue::Str).collect()));
    c
}

/// None when llama-fit-params can work out the largest context for this launch; else why not, in a few words.
/// `nvidia`: an NVIDIA driver is installed (llama_finder::has_nvidia).
pub fn fit_largest_reason(cfg: &PyValue, nvidia: bool, fs: &dyn FitFs) -> Option<String> {
    let Some(prog) = llama_models::configured_program(cfg) else { return Some("choose a build first".into()) };
    if !fs.isfile(&ntpath::join(&ntpath::dirname(&prog), FIT_EXE)) {
        return Some("no llama-fit-params.exe".into());
    }
    if !nvidia {
        return Some("no NVIDIA card".into());
    }
    if !values(&llama_models::launch_cmd(cfg)[1..], &[KV_PER_SLOT]).is_empty() {
        return Some("not with --kv-unified-per-slot".into()); // that option IS a context size
    }
    fit_block_reason(&with_launch_context(cfg, None), fs)
}

/// The answer of [`largest_context`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Largest {
    /// `-c N` starts fully on the GPU (confirmed by a second run)
    Ok(i64),
    /// the model's own context fits: nothing to write
    Full,
    /// not even the smallest context the fit tries fits
    NoFit,
    /// the second run disagreed (video memory in use changed?)
    Unconfirmed,
    Failed,
}

/// One run of llama-fit-params WITHOUT a context option (the fit then lowers the context until every layer fits
/// and prints `-c N -ngl -1`), then a second run WITH -c N that must agree. `run` executes a check (through
/// fit_check::gate) and returns its stdout.
pub fn largest_context(
    cfg: &PyValue,
    nvidia: bool,
    fs: &dyn FitFs,
    run: &mut dyn FnMut(&FitCheck) -> Option<String>,
) -> Largest {
    if fit_largest_reason(cfg, nvidia, fs).is_some() {
        return Largest::Failed;
    }
    let Some(chk) = fit_check(&with_launch_context(cfg, None), fs) else { return Largest::Failed };
    let Some(line) = run(&chk).as_deref().and_then(parse_fit_line) else { return Largest::Failed };
    let ngl = get(&line, "-ngl").unwrap_or("").to_lowercase();
    if ngl != "-1" && ngl != "auto" {
        return Largest::NoFit;
    }
    let ctx = get(&line, "-c").unwrap_or("");
    if !all_digits(ctx, 9) {
        return Largest::Failed;
    }
    let tokens: i64 = ctx.parse().unwrap_or(0);
    if tokens == 0 {
        return Largest::Full;
    }
    let cfg2 = with_launch_context(cfg, Some(tokens));
    let Some(chk2) = fit_check(&cfg2, fs) else { return Largest::Unconfirmed };
    match run(&chk2) {
        Some(out) if parse_fit(&out, &cfg2, fs).fits == Some(true) => Largest::Ok(tokens),
        _ => Largest::Unconfirmed,
    }
}

/// The line shown after the check (app_workers.fit_largest_text, without the video memory note).
pub fn largest_text(ans: Largest) -> String {
    match ans {
        Largest::Ok(n) => format!("Fits the GPU at {} tokens", crate::text_util::thousands(n)),
        Largest::Full => "The model's whole context fits the GPU · left on Auto".into(),
        Largest::NoFit => "Does not fit the GPU even at the smallest context llama.cpp tries".into(),
        Largest::Unconfirmed => "Two checks disagreed (video memory in use changed?) · try again".into(),
        Largest::Failed => "The check gave no answer".into(),
    }
}

#[cfg(test)]
mod tests;
