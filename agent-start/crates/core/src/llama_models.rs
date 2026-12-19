//! Port of llama_models.py (per-model settings for llama.cpp: each model file remembers its own arguments in
//! config.json's `llama_models`) with the argument helpers of llama_finder.py it needs, and the llama.cpp half of
//! the model menu: `LlamaCppEngine.switch_choices` over a list of model files, and `apply_launcher` /
//! `same_launch` for the launch it builds.
//!
//! Shared options (`--port`, `--host`, the key options) stay when the model changes; the model's own arguments
//! (context, vision file, sampling ...) are remembered per model. A model picked for the first time gets a copy of
//! the current own arguments WITHOUT context, vision and --alias, plus `--alias <file name>` once.
//!
//! Differences from Python, on purpose: a number is read with ASCII digits only (Python's `str.isdigit` also takes
//! other Unicode digits) and one that does not fit an i64 counts as no number.

use crate::ntpath;
use crate::pyjson::PyValue;
use crate::pyutil::py_strip;

pub const KEY: &str = "llama_models";
pub const MAX_MODELS: usize = 200;
pub const MAX_ARGS: usize = 400;
pub const SHARED_FLAGS: [&str; 6] =
    ["--port", "--host", "--api-key", "--api-key-file", "--ssl-key-file", "--ssl-cert-file"];
pub const ALIAS_FLAGS: [&str; 2] = ["--alias", "-a"];
const MODEL_VALUE_FLAGS: [&str; 2] = ["-m", "--model"];
const MODEL_SOURCE_FLAGS: [&str; 9] =
    ["-hf", "-hfr", "--hf-repo", "-hff", "--hf-file", "-mu", "--model-url", "-dr", "--docker-repo"];
const CTX_FLAGS: [&str; 2] = ["-c", "--ctx-size"];
const VISION_FLAGS: [&str; 2] = ["--mmproj", "-mm"];
const VISION_OFF_FLAGS: [&str; 1] = ["--no-mmproj"];
const VISION_URL_FLAGS: [&str; 2] = ["--mmproj-url", "-mmu"];
pub const SERVER_EXE: &str = "llama-server.exe";
pub const DEFAULT_PORT: u16 = 9931;
/// llama_finder.CONTEXT_CHOICES
pub const CONTEXT_CHOICES: [(&str, Option<i64>); 6] = [
    ("Auto (llama.cpp decides)", None),
    ("8K tokens", Some(8192)),
    ("16K tokens", Some(16384)),
    ("32K tokens", Some(32768)),
    ("64K tokens", Some(65536)),
    ("128K tokens", Some(131072)),
];

// ------------------------------------------------------------------------------------------- llama_finder helpers
/// An argv token as llama.cpp's parser sees it: in a `--` option, '_' means '-'.
pub fn flag(tok: &str) -> String {
    if tok.starts_with("--") { tok.replace('_', "-") } else { tok.to_string() }
}

/// `str.partition("=")`
fn partition(s: &str) -> (&str, bool, &str) {
    match s.find('=') {
        Some(i) => (&s[..i], true, &s[i + 1..]),
        None => (s, false, ""),
    }
}

fn strip_dq(s: &str) -> &str {
    s.trim_matches('"')
}

/// A positive number written with digits only.
fn digits_int(v: &str) -> Option<i64> {
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse::<i64>().ok()).flatten()
}

pub fn default_args(model_path: &str, port: u16) -> Vec<String> {
    vec!["-m".into(), model_path.into(), "--port".into(), port.to_string()]
}

/// `args` with the model file set to model_path (llama_finder.with_model).
pub fn with_model(args: &[String], model_path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut placed = false;
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        let f = flag(tok);
        let (name, eq, _) = partition(&f);
        if MODEL_VALUE_FLAGS.contains(&name) || MODEL_SOURCE_FLAGS.contains(&name) {
            if MODEL_VALUE_FLAGS.contains(&name) && !placed {
                out.push("-m".to_string());
                out.push(model_path.to_string());
                placed = true;
            }
            i += if eq { 1 } else { 2 };
            continue;
        }
        out.push(tok.clone());
        i += 1;
    }
    if !placed {
        out.splice(0..0, ["-m".to_string(), model_path.to_string()]);
    }
    out
}

/// The value of the LAST `flag value` / `flag=value` among `flags`.
pub fn option_value(args: &[String], flags: &[&str]) -> Option<String> {
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        let t = &args[i];
        if flags.contains(&t.as_str()) && i + 1 < args.len() {
            out = Some(args[i + 1].clone());
            i += 2;
            continue;
        }
        for f in flags {
            if f.starts_with("--") && t.starts_with(&format!("{f}=")) {
                out = Some(t[f.len() + 1..].to_string());
            }
        }
        i += 1;
    }
    out
}

/// The same arguments with that option set to `value` (first occurrence's place, else appended), or removed.
pub fn with_option(args: &[String], flags: &[&str], value: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut placed = false;
    let mut i = 0;
    while i < args.len() {
        let t = &args[i];
        let hit = flags.contains(&t.as_str()) && i + 1 < args.len();
        let eq = flags.iter().any(|f| f.starts_with("--") && t.starts_with(&format!("{f}=")));
        if hit || eq {
            if let (Some(v), false) = (value, placed) {
                out.push(flags[0].to_string());
                out.push(v.to_string());
                placed = true;
            }
            i += if hit { 2 } else { 1 };
            continue;
        }
        out.push(t.clone());
        i += 1;
    }
    if let (Some(v), false) = (value, placed) {
        out.push(flags[0].to_string());
        out.push(v.to_string());
    }
    out
}

/// engines.base.split_args: an arguments box split the way Windows users write it - spaces separate, "double quotes"
/// group ("" is an empty argument).
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut had) = (false, false);
    for ch in text.chars() {
        if ch == '"' {
            quoted = !quoted;
            had = true;
        } else if crate::pyutil::py_isspace(ch) && !quoted {
            if !cur.is_empty() || had {
                out.push(std::mem::take(&mut cur));
            }
            had = false;
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() || had {
        out.push(cur);
    }
    out
}

/// engines.base.join_args: the arguments for the box; one with a space (or empty) gets double quotes.
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| if a.is_empty() || a.chars().any(crate::pyutil::py_isspace) { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

const PORT_FLAGS: &[&str] = &["--port"];

/// llama_finder.port_of: the --port the arguments name (digits only), or None.
pub fn port_of(args: &[String]) -> Option<u32> {
    let v = option_value(args, PORT_FLAGS)?;
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse().ok()).flatten()
}

/// llama_finder.with_port: the arguments with --port set to `port`.
pub fn with_port(args: &[String], port: u16) -> Vec<String> {
    with_option(args, PORT_FLAGS, Some(&port.to_string()))
}

pub fn context_of(args: &[String]) -> Option<i64> {
    option_value(args, &CTX_FLAGS).as_deref().and_then(digits_int).filter(|&n| n > 0)
}

pub fn with_context(args: &[String], tokens: Option<i64>) -> Vec<String> {
    let v = tokens.filter(|&t| t != 0).map(|t| t.to_string());
    with_option(args, &CTX_FLAGS, v.as_deref())
}

/// The vision projector file the arguments name, or None (also None for --no-mmproj / a projector URL).
pub fn vision_of(args: &[String]) -> Option<String> {
    if args.iter().any(|t| VISION_OFF_FLAGS.contains(&t.as_str())) {
        return None;
    }
    option_value(args, &VISION_FLAGS).filter(|v| !v.is_empty()).map(|v| strip_dq(&v).to_string())
}

/// Vision on with that projector file, or off (None): every projector option is removed first.
pub fn with_vision(args: &[String], projector: Option<&str>) -> Vec<String> {
    let toks: Vec<String> = args.iter().filter(|t| !VISION_OFF_FLAGS.contains(&t.as_str())).cloned().collect();
    with_option(&with_option(&toks, &VISION_URL_FLAGS, None), &VISION_FLAGS, projector)
}

/// (label, path) of the mmproj*.gguf files in the model file's folder, from that folder's file names.
pub fn vision_files(model_path: &str, names_in_folder: &[String]) -> Vec<(String, String)> {
    let folder = ntpath::dirname(&ntpath::normpath(model_path));
    let mut names: Vec<&String> = names_in_folder
        .iter()
        .filter(|n| {
            let low = n.to_lowercase();
            low.ends_with(".gguf") && low.contains("mmproj")
        })
        .collect();
    names.sort();
    names.into_iter().map(|n| (ntpath::splitext(n).0.to_string(), ntpath::join(&folder, n))).collect()
}

/// The projector to offer for a model, of the [`vision_files`] beside it: the one whose name fits the model's best
/// (every word of it but "mmproj" and the precision is in the model's name), else the first. A file name proves
/// nothing, so whoever offers it also says which file it is.
pub fn projector_for(model_path: &str, files: &[(String, String)]) -> Option<String> {
    let words = |name: &str| -> Vec<String> {
        name.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
    };
    let model = words(ntpath::splitext(&ntpath::basename(model_path)).0);
    let fit = |label: &str| {
        let own: Vec<String> = words(label)
            .into_iter()
            .filter(|w| !["mmproj", "model", "f16", "bf16", "fp16", "f32", "q8", "0"].contains(&w.as_str()))
            .collect();
        if own.iter().all(|w| model.contains(w)) { own.len() } else { 0 }
    };
    let mut best: Option<(usize, &String)> = None;
    for (label, path) in files {
        let n = fit(label);
        if best.is_none_or(|(b, _)| n > b) {
            best = Some((n, path));
        }
    }
    best.map(|(_, path)| path.clone())
}

/// ('name', split part) for 'name-00001-of-00003.gguf' (llama_finder._model_name).
pub fn model_name(file_name: &str) -> (String, Option<u32>) {
    let n = file_name.len();
    let gguf = n >= 5 && file_name.as_bytes()[n - 5..].eq_ignore_ascii_case(b".gguf");
    let stem = if gguf { &file_name[..n - 5] } else { file_name };
    // -(\d{5})-of-(\d{5})$, case-insensitive
    let b = stem.as_bytes();
    if b.len() >= 15 {
        let t = &b[b.len() - 15..];
        let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
        if t[0] == b'-' && digits(&t[1..6]) && t[6..10].eq_ignore_ascii_case(b"-of-") && digits(&t[10..15]) {
            let part = std::str::from_utf8(&t[1..6]).ok().and_then(|s| s.parse().ok());
            return (stem[..stem.len() - 15].to_string(), part);
        }
    }
    (stem.to_string(), None)
}

/// A model file of the models folder (llama_finder.Model).
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub folder: String,
}

fn size_text(n: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if n as f64 >= GIB {
        return format!("{:.1} GB", n as f64 / GIB);
    }
    format!("{} MB", ((n as f64 / 1024.0 / 1024.0).round_ties_even() as u64).max(1))
}

/// 'Qwen3.8-27B-UD-Q3_K_XL · 12.2 GB'
pub fn model_label(m: &Model) -> String {
    format!("{} · {}", m.name, size_text(m.size_bytes))
}

/// llama_finder.unique_labels for models: equal labels get ' · <folder name>', then the full folder, then (2)...
pub fn unique_labels(items: &[Model]) -> Vec<String> {
    let bases: Vec<String> = items.iter().map(model_label).collect();
    let mut labels = bases.clone();
    let count = |labels: &[String], l: &str| labels.iter().filter(|x| *x == l).count();
    for step in [1, 2] {
        if labels.iter().all(|l| count(&labels, l) == 1) {
            return labels;
        }
        labels = items
            .iter()
            .zip(&bases)
            .zip(&labels)
            .map(|((it, b0), lab)| {
                let f = if it.folder.is_empty() { String::new() } else { ntpath::normpath(&it.folder) };
                if count(&labels, lab) > 1 && !f.is_empty() {
                    let base = ntpath::basename(&f);
                    let extra = if step == 1 { if base.is_empty() { f.clone() } else { base } } else { f.clone() };
                    format!("{b0} · {extra}")
                } else {
                    lab.clone()
                }
            })
            .collect();
    }
    let mut seen: Vec<(String, usize)> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for lab in &labels {
        let n = match seen.iter_mut().find(|(l, _)| l == lab) {
            Some(slot) => {
                slot.1 += 1;
                slot.1
            }
            None => {
                seen.push((lab.clone(), 1));
                1
            }
        };
        out.push(if n == 1 { lab.clone() } else { format!("{lab} ({n})") });
    }
    for _ in 0..out.len() {
        let mut uniq = out.clone();
        uniq.sort();
        uniq.dedup();
        if uniq.len() == out.len() {
            break;
        }
        let mut used: Vec<String> = Vec::new();
        let mut fixed = Vec::new();
        for lab in &out {
            let (mut cand, mut n) = (lab.clone(), 1);
            while used.contains(&cand) {
                n += 1;
                cand = format!("{lab} ({n})");
            }
            used.push(cand.clone());
            fixed.push(cand);
        }
        out = fixed;
    }
    out
}

// ------------------------------------------------------------------------------------------- llama_models
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Parts {
    pub model: Option<String>,
    pub shared: Vec<String>,
    pub own: Vec<String>,
}

/// The arguments as (model, shared, own).
pub fn split(toks: &[String]) -> Parts {
    let mut p = Parts::default();
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < toks.len() {
        let tok = &toks[i];
        let (head, eq, val) = if tok.starts_with("--") { partition(tok) } else { (tok.as_str(), false, "") };
        let name = flag(head);
        let name = name.as_str();
        if MODEL_VALUE_FLAGS.contains(&name) || MODEL_SOURCE_FLAGS.contains(&name) {
            if MODEL_VALUE_FLAGS.contains(&name) {
                if eq {
                    model = Some(val.to_string());
                } else if i + 1 < toks.len() {
                    model = Some(toks[i + 1].clone());
                }
            }
            i += if eq { 1 } else { 2 };
            continue;
        }
        if SHARED_FLAGS.contains(&name) {
            if eq {
                p.shared.push(tok.clone());
                i += 1;
            } else {
                p.shared.extend(toks[i..(i + 2).min(toks.len())].iter().cloned());
                i += 2;
            }
            continue;
        }
        p.own.push(tok.clone());
        i += 1;
    }
    p.model = model.filter(|m| !m.is_empty()).map(|m| strip_dq(&m).to_string());
    p
}

/// The table key for a model file: its absolute path, normalised ('' when there is nothing to key on).
pub fn model_key(model: &str, base_dir: &str) -> String {
    let text = strip_dq(py_strip(model));
    if text.is_empty() {
        return String::new();
    }
    let text = if !ntpath::isabs(text) && !base_dir.is_empty() { ntpath::join(base_dir, text) } else { text.into() };
    ntpath::normcase(&ntpath::normpath(&text))
}

/// The alias offered for a model file: its name without .gguf and split suffix; '' when unusable as one value.
pub fn short_name(model: &str) -> String {
    let p = strip_dq(py_strip(model)).replace('/', "\\");
    let (name, _) = model_name(&ntpath::basename(&p));
    let name = py_strip(&name);
    if name.is_empty() || name.contains(',') || name.starts_with('-') || name.chars().any(|c| (c as u32) < 32) {
        return String::new();
    }
    name.to_string()
}

pub fn first_visit(own: &[String]) -> Vec<String> {
    let out = with_context(own, None);
    let out = with_vision(&out, None);
    with_option(&out, &ALIAS_FLAGS, None)
}

pub fn with_short_name(own: &[String], model: &str) -> Vec<String> {
    let mut own = own.to_vec();
    if option_value(&own, &ALIAS_FLAGS).is_some() {
        return own;
    }
    let name = short_name(model);
    if !name.is_empty() {
        own.push(ALIAS_FLAGS[0].to_string());
        own.push(name);
    }
    own
}

/// One remembered model.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub args: Vec<String>,
    pub alias: bool,
    pub fit_context: Option<i64>,
}

impl Entry {
    fn to_py(&self) -> PyValue {
        let mut d = vec![("args".to_string(), PyValue::List(self.args.iter().cloned().map(PyValue::Str).collect()))];
        if self.alias {
            d.push(("alias".into(), PyValue::Bool(true)));
        }
        if let Some(f) = self.fit_context {
            d.push(("fit_context".into(), PyValue::Int(f.to_string())));
        }
        PyValue::Dict(d)
    }
}

pub type Table = Vec<(String, Entry)>;

fn clean_entry(raw: &PyValue) -> Option<Entry> {
    let PyValue::List(args) = raw.get("args")? else { return None };
    if args.len() > MAX_ARGS {
        return None;
    }
    let args: Vec<String> = args
        .iter()
        .map(|a| match a {
            PyValue::Str(s) if !s.contains('\0') => Some(s.clone()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let alias = raw.get("alias") == Some(&PyValue::Bool(true));
    let fit = match raw.get("fit_context") {
        Some(PyValue::Int(d)) => d.parse::<i64>().ok().filter(|&f| f > 0 && context_of(&args) == Some(f)),
        _ => None,
    };
    Some(Entry { args, alias, fit_context: fit })
}

/// A validated copy of the config's table.
pub fn table_of(cfg: &PyValue) -> Table {
    match cfg.get(KEY) {
        Some(PyValue::Dict(items)) => items
            .iter()
            .filter(|(k, _)| !k.is_empty())
            .filter_map(|(k, v)| clean_entry(v).map(|e| (k.clone(), e)))
            .collect(),
        _ => Vec::new(),
    }
}

fn get<'a>(t: &'a Table, key: &str) -> Option<&'a Entry> {
    t.iter().find(|(k, _)| k == key).map(|(_, e)| e)
}

fn put(table: &mut Table, key: &str, own: &[String], alias: Option<bool>, fit_context: Option<i64>) {
    if key.is_empty() {
        return;
    }
    let old = get(table, key).cloned();
    let args: Vec<String> = own.iter().take(MAX_ARGS).cloned().collect();
    let alias = alias == Some(true) || (alias.is_none() && old.as_ref().is_some_and(|o| o.alias));
    let fit = fit_context.or(old.and_then(|o| o.fit_context)).filter(|&f| f > 0 && context_of(&args) == Some(f));
    table.retain(|(k, _)| k != key);
    table.push((key.to_string(), Entry { args, alias, fit_context: fit }));
    while table.len() > MAX_MODELS {
        table.remove(0);
    }
}

fn usable(own: &[String], exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    match vision_of(own) {
        Some(v) if !v.is_empty() && ntpath::isabs(&v) && !exists(&v) => with_vision(own, None),
        _ => own.to_vec(),
    }
}

/// One switch outside a Settings window (llama_models.switch_args): the arguments for `model`, and the entries
/// to save with them (sorted by key).
pub fn switch_args(cfg: &PyValue, args: &[String], model: &str, base_dir: &str, exists: &dyn Fn(&str) -> bool)
    -> (Vec<String>, Table) {
    let mut table = table_of(cfg);
    let mut touched: Vec<String> = Vec::new();
    let mut set = |table: &mut Table, key: &str, own: &[String], alias: Option<bool>| {
        if key.is_empty() {
            return;
        }
        let before = get(table, key).cloned();
        put(table, key, own, alias, None);
        if get(table, key).cloned() != before && !touched.iter().any(|k| k == key) {
            touched.push(key.to_string());
        }
    };
    let parts = split(args);
    let new_key = model_key(model, base_dir);
    if let Some(m) = &parts.model {
        let old_key = model_key(m, base_dir);
        if old_key == new_key {
            return (with_model(args, model), Vec::new());
        }
        set(&mut table, &old_key, &parts.own, None);
    }
    let ent = get(&table, &new_key).cloned();
    let mut own = match &ent {
        Some(e) => usable(&e.args, exists),
        None => first_visit(&parts.own),
    };
    if !ent.as_ref().is_some_and(|e| e.alias) {
        own = with_short_name(&own, model);
    }
    set(&mut table, &new_key, &own, Some(true));
    let mut out = vec!["-m".to_string(), model.to_string()];
    out.extend(parts.shared);
    out.extend(own);
    touched.sort();
    let snap = touched.iter().filter_map(|k| get(&table, k).map(|e| (k.clone(), e.clone()))).collect();
    (out, snap)
}

/// The arguments for a model when nothing is configured yet (Session.first_setup): model, port, short name.
pub fn first_setup(cfg: &PyValue, model: &str, port: u16, base_dir: &str) -> (Vec<String>, Table) {
    let mut table = table_of(cfg);
    let own = with_short_name(&[], model);
    let key = model_key(model, base_dir);
    let before = get(&table, &key).cloned();
    put(&mut table, &key, &own, Some(true), None);
    let snap = match get(&table, &key) {
        Some(e) if Some(e) != before.as_ref() => vec![(key.clone(), e.clone())],
        _ => Vec::new(),
    };
    let mut out = default_args(model, port);
    out.extend(own);
    (out, snap)
}

fn sorted(t: &Table) -> Vec<(String, Entry)> {
    let mut v = t.clone();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// Bring the config's table up to date for a launch being written (llama_models.apply).
pub fn apply(cfg: &mut PyValue, old_args: Option<&[String]>, new_args: &[String], models: &Table, base_dir: &str) {
    let mut table = table_of(cfg);
    let before = sorted(&table);
    if let Some(old) = old_args {
        let p = split(old);
        if let Some(m) = &p.model {
            put(&mut table, &model_key(m, base_dir), &p.own, None, None);
        }
    }
    for (key, ent) in models {
        put(&mut table, key, &ent.args, ent.alias.then_some(true), ent.fit_context);
    }
    let new = split(new_args);
    if let Some(m) = &new.model {
        put(&mut table, &model_key(m, base_dir), &new.own, None, None);
    }
    if table.is_empty() {
        cfg.remove(KEY);
    } else if sorted(&table) != before || !matches!(cfg.get(KEY), Some(PyValue::Dict(_))) {
        cfg.set(KEY, PyValue::Dict(table.iter().map(|(k, e)| (k.clone(), e.to_py())).collect()));
    }
}

/// Remember that `tokens` is the context the GPU-fit check found for the arguments' model (Session.mark_fit): the
/// entry goes into `models` (the launch's entries to save); the arguments must already carry `-c tokens`, anything
/// else leaves no mark.
pub fn mark_fit(cfg: &PyValue, models: &mut Table, args: &[String], base_dir: &str, tokens: i64) {
    let parts = split(args);
    let Some(m) = &parts.model else { return };
    let key = model_key(m, base_dir);
    if key.is_empty() {
        return;
    }
    if get(models, &key).is_none()
        && let Some(e) = get(&table_of(cfg), &key)
    {
        models.push((key.clone(), e.clone())); // keeps its alias mark
    }
    put(models, &key, &parts.own, None, Some(tokens));
    models.sort_by(|a, b| a.0.cmp(&b.0));
}

/// The context the fit check found for the arguments' model, while the arguments still name it (Session.fit_of):
/// looked up in the launch's entries first, then the config's table.
pub fn fit_of(cfg: &PyValue, models: &Table, args: &[String], base_dir: &str) -> Option<i64> {
    let parts = split(args);
    let key = model_key(parts.model.as_deref()?, base_dir);
    let table = table_of(cfg);
    let fit = get(models, &key).or_else(|| get(&table, &key))?.fit_context?;
    (context_of(&parts.own) == Some(fit)).then_some(fit)
}

/// True when every entry a launch carries is already in the config's table as it is.
pub fn same(cfg: &PyValue, models: &Table) -> bool {
    let table = table_of(cfg);
    models.iter().all(|(k, e)| get(&table, k) == Some(e))
}

// ------------------------------------------------------------------------------------------- the engine's side
/// `str(x)` of one config value.
pub fn py_str(v: &PyValue) -> String {
    match v {
        PyValue::Str(s) => s.clone(),
        PyValue::Int(d) => d.clone(),
        PyValue::Float(f) => crate::pyutil::py_repr(*f),
        PyValue::Bool(b) => if *b { "True" } else { "False" }.into(),
        PyValue::Null => "None".into(),
        other => crate::pyutil::py_repr_value(&other.to_serde()),
    }
}

/// `[str(x) for x in (cfg.get("launch_cmd") or [])]` (a non-list counts as empty).
pub fn launch_cmd(cfg: &PyValue) -> Vec<String> {
    match cfg.get("launch_cmd") {
        Some(PyValue::List(items)) => items.iter().map(py_str).collect(),
        _ => Vec::new(),
    }
}

/// launch_cmd[0] when it is an absolute path to a file named llama-server.exe (engines.llama_cpp).
pub fn configured_program(cfg: &PyValue) -> Option<String> {
    let cmd = launch_cmd(cfg);
    let prog = strip_dq(py_strip(cmd.first()?)).to_string();
    let base = ntpath::basename(strip_dq(py_strip(&prog))).to_lowercase();
    (base == SERVER_EXE && ntpath::isabs(&prog)).then_some(prog)
}

fn values<'a>(args: &'a [String], name: &str) -> Vec<Option<&'a str>> {
    (0..args.len()).filter(|&i| flag(&args[i]) == name).map(|i| args.get(i + 1).map(String::as_str)).collect()
}

/// The LAST `-m` / `--model` value, stripped (engines.llama_cpp._last_value).
pub fn last_model(args: &[String]) -> Option<String> {
    let vals: Vec<&str> = (0..args.len())
        .filter(|&i| MODEL_VALUE_FLAGS.contains(&flag(&args[i]).as_str()))
        .filter_map(|i| args.get(i + 1).map(String::as_str))
        .collect();
    vals.last().map(|v| py_strip(v).to_string())
}

/// Every .gguf file the settings start an engine with (the model, its vision or draft file), absolute: named in
/// launch_cmd, in use or parked in any engine profile. A split file's first part brings all its parts. A relative
/// name counts from launch_cwd and from the program's folder.
pub fn ggufs_in_settings(cfg: &PyValue) -> Vec<String> {
    let mut launches = vec![cfg];
    if let Some(PyValue::Dict(profiles)) = cfg.get(crate::engine_profiles::PROFILES_KEY) {
        launches.extend(profiles.iter().map(|(_, p)| p));
    }
    let mut out = Vec::new();
    for launch in launches {
        let cmd = launch_cmd(launch);
        let cwd = launch.get("launch_cwd").filter(|v| truthy(v)).map(py_str).unwrap_or_default();
        let prog_dir = cmd.first().map(|p| ntpath::dirname(strip_dq(py_strip(p))).to_string()).unwrap_or_default();
        for a in &cmd {
            let v = if a.starts_with('-') { a.split_once('=').map_or("", |(_, v)| v) } else { a.as_str() };
            let v = strip_dq(py_strip(v));
            if !v.to_lowercase().ends_with(".gguf") {
                continue;
            }
            for base in [&cwd, &prog_dir] {
                let p = ntpath::normpath(&ntpath::join(base, v)); // an absolute v stays itself
                for part in crate::strata_tuning::split_parts(&p) {
                    if !out.contains(&part) {
                        out.push(part);
                    }
                }
            }
        }
    }
    out
}

/// The model file the configured launch loads, absolute (fit_model_path; `launch_cwd` is used when it is a
/// folder: `is_dir`).
pub fn current_model_path(cfg: &PyValue, is_dir: &dyn Fn(&str) -> bool) -> Option<String> {
    let prog = configured_program(cfg)?;
    let m = last_model(&launch_cmd(cfg)[1..])?;
    if m.is_empty() {
        return None;
    }
    let path = strip_dq(&m);
    if ntpath::isabs(path) {
        return Some(ntpath::normpath(path));
    }
    let cwd = cfg.get("launch_cwd").filter(|v| truthy(v)).map(py_str).unwrap_or_default();
    let cwd = if !cwd.is_empty() && is_dir(&cwd) { cwd } else { ntpath::dirname(&prog) };
    Some(ntpath::normpath(&ntpath::join(&cwd, path)))
}

/// A llama.cpp launch the model menu offers (engines.llama_cpp.LlamaLaunch).
#[derive(Debug, Clone, PartialEq)]
pub struct LlamaLaunch {
    pub program: String,
    pub args: Vec<String>,
    pub models: Table,
}

impl LlamaLaunch {
    pub fn argv(&self) -> Vec<String> {
        let mut v = vec![self.program.clone()];
        v.extend(self.args.iter().cloned());
        v
    }

    /// What the launch loads, in a few words (the model's file name without .gguf).
    pub fn model_name(&self) -> String {
        match last_model(&self.args) {
            Some(m) if !m.is_empty() => label_of(strip_dq(&m)),
            _ => ntpath::basename(&self.program),
        }
    }
}

/// engines.llama_cpp.model_label: a .gguf path shows as its file name without .gguf.
pub fn label_of(model_id: &str) -> String {
    let text = py_strip(model_id);
    if text.to_lowercase().ends_with(".gguf") {
        let last = text.rsplit(['\\', '/']).next().unwrap_or(text);
        let cut = &last[..last.len() - 5];
        if !cut.is_empty() {
            return cut.to_string();
        }
    }
    if text.is_empty() { model_id.to_string() } else { text.to_string() }
}

/// LlamaCppEngine.switch_choices for a configured program: one entry per model, (label, launch, is current).
/// Not configured yet (no llama-server.exe in launch_cmd): nothing (the Rust app does not search the PC for builds).
pub fn switch_choices(cfg: &PyValue, models: &[Model], is_dir: &dyn Fn(&str) -> bool, exists: &dyn Fn(&str) -> bool)
    -> Vec<(String, LlamaLaunch, bool)> {
    let Some(prog) = configured_program(cfg) else { return Vec::new() };
    let raw = launch_cmd(cfg);
    let cur = current_model_path(cfg, is_dir).map(|c| ntpath::normcase(&ntpath::normpath(&c)));
    let base = ntpath::dirname(&prog);
    unique_labels(models)
        .into_iter()
        .zip(models)
        .map(|(label, m)| {
            let (args, snap) = switch_args(cfg, &raw[1..], &m.path, &base, exists);
            let same = cur.as_deref() == Some(ntpath::normcase(&ntpath::normpath(&m.path)).as_str());
            (label, LlamaLaunch { program: raw[0].clone(), args, models: snap }, same)
        })
        .collect()
}

/// LlamaCppEngine.apply_launcher: launch_cmd / launch_cwd, the per-model memory, then `port` / `endpoint_url` from
/// one plain --port, and `api_key` from --api-key (its first key). Nothing else is touched.
pub fn apply_launch(cfg: &mut PyValue, info: &LlamaLaunch) {
    let old = configured_program(cfg).map(|_| launch_cmd(cfg)[1..].to_vec());
    cfg.set("launch_cmd", PyValue::List(info.argv().into_iter().map(PyValue::Str).collect()));
    cfg.set("launch_cwd", PyValue::Str(ntpath::dirname(&info.program)));
    apply(cfg, old.as_deref(), &info.args, &info.models, &ntpath::dirname(&info.program));
    let ports = values(&info.args, "--port");
    if !info.args.iter().any(|a| flag(a).starts_with("--port=")) && ports.len() == 1
        && let Some(port) = ports[0].and_then(port_value)
    {
        cfg.set("port", PyValue::Int(port.to_string()));
        cfg.set("endpoint_url", PyValue::Str(format!("http://127.0.0.1:{port}/v1")));
    }
    let keys = values(&info.args, "--api-key");
    if let Some(Some(last)) = keys.last().filter(|k| k.is_some_and(|s| !s.is_empty()))
        && let Some(first) = last.split(',').map(py_strip).find(|k| !k.is_empty())
    {
        cfg.set("api_key", PyValue::Str(first.to_string()));
    }
}

/// Python truthiness of a config value.
pub fn truthy(v: &PyValue) -> bool {
    match v {
        PyValue::Null => false,
        PyValue::Bool(b) => *b,
        PyValue::Int(d) => d != "0",
        PyValue::Float(f) => *f != 0.0,
        PyValue::Str(s) => !s.is_empty(),
        PyValue::List(a) => !a.is_empty(),
        PyValue::Dict(d) => !d.is_empty(),
    }
}

/// LlamaCppEngine.same_launch: the config already launches exactly this (command, remembered entries, port).
pub fn same_launch(cfg: &PyValue, info: &LlamaLaunch) -> bool {
    if launch_cmd(cfg) != info.argv() || !same(cfg, &info.models) {
        return false;
    }
    let Some(port) = values(&info.args, "--port").last().copied().flatten().and_then(port_value) else { return true };
    let cfg_port = match cfg.get("port") {
        Some(PyValue::Int(d)) => d.parse::<i64>().ok(),
        Some(PyValue::Bool(b)) => Some(i64::from(*b)),
        Some(PyValue::Float(f)) if f.is_finite() => Some(f.trunc() as i64),
        Some(PyValue::Str(s)) => crate::engines::py_int(s),
        _ => None,
    };
    let url = cfg.get("endpoint_url").filter(|v| truthy(v)).map(py_str).unwrap_or_default();
    cfg_port == Some(i64::from(port)) && url == format!("http://127.0.0.1:{port}/v1")
}

fn port_value(text: &str) -> Option<u16> {
    let t = py_strip(text);
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = t.parse().ok()?;
    (1..=65535).contains(&n).then_some(n as u16)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod settings_args_golden {
    use super::*;
    use crate::golden;

    fn strs(v: &serde_json::Value) -> Vec<String> {
        v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
    }

    /// split_args / join_args / port_of / with_port / port_choices against the Python functions.
    #[test]
    fn golden_settings_args() {
        let g = golden::load("settings_args");
        for c in g["split"].as_array().unwrap() {
            assert_eq!(split_args(c[0].as_str().unwrap()), strs(&c[1]), "split {:?}", c[0]);
        }
        for c in g["join"].as_array().unwrap() {
            assert_eq!(join_args(&strs(&c[0])), c[1].as_str().unwrap(), "join {:?}", c[0]);
        }
        for c in g["port_of"].as_array().unwrap() {
            assert_eq!(port_of(&strs(&c[0])), c[1].as_u64().map(|n| n as u32), "port_of {:?}", c[0]);
        }
        for c in g["with_port"].as_array().unwrap() {
            assert_eq!(with_port(&strs(&c[0]), c[1].as_u64().unwrap() as u16), strs(&c[2]), "with_port {c:?}");
        }
        let installed = [("strata", "Strata", 8080u16), ("llama_cpp", "llama.cpp", 9931)];
        for c in g["port_choices"].as_array().unwrap() {
            let cfg = crate::pyjson::loads(&c[0].to_string()).unwrap();
            let want: Vec<(String, u16)> = c[1]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_str().unwrap().to_string(), p[1].as_u64().unwrap() as u16))
                .collect();
            assert_eq!(crate::engine_profiles::port_choices(&cfg, "llama_cpp", 9931, &installed), want, "{c:?}");
        }
    }
}
