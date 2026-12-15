//! The fit badge's file reads (core::fit_badge does the math): a Strata model's past runs in the engine log its
//! run config names, a llama.cpp model's size and GGUF header. Read-only. The reads run on a short-lived worker
//! (at most one at a time, only for files that changed since they were read); the window reads the cache.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use agent_start_core::fit_badge::{self, Fit, StrataNeeds};
use agent_start_core::llama_models;
use agent_start_core::pyjson::PyValue;

/// An engine log is read this far back (Strata's logs grow by ~10 KB a run).
const LOG_TAIL: u64 = 4_000_000;
/// The cache is checked for changed files at most this often.
const REFRESH_S: f64 = 30.0;

/// Where a model's needs come from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// a Strata run config (its "log" names the engine log)
    Strata(String),
    /// a llama.cpp model file and the arguments it starts with
    Llama { model: String, args: Vec<String> },
}

/// What a model needs, as read.
#[derive(Debug, Clone, PartialEq)]
pub enum Need {
    Strata(Option<StrataNeeds>),
    /// GiB llama-server needs (None: unknown)
    Llama(Option<f64>),
}

impl Need {
    /// The badge with `avail_mb` free RAM, `vram_free_mb` free on the card, `closable_mb` more closing apps could free.
    pub fn fit(&self, avail_mb: f64, vram_free_mb: Option<f64>, closable_mb: Option<f64>) -> Fit {
        let gib = |mb: f64| mb / 1024.0;
        match self {
            Need::Strata(n) => fit_badge::strata_fit(n.as_ref(), gib(avail_mb), closable_mb.map(gib)),
            Need::Llama(n) => {
                fit_badge::llama_fit(*n, gib(avail_mb), gib(vram_free_mb.unwrap_or(0.0)), closable_mb.map(gib))
            }
        }
    }
}

/// The configured model's source (config.json).
pub fn source_of(cfg: &serde_json::Value) -> Option<Source> {
    match agent_start_core::engines::backend_of(cfg).as_str() {
        "strata" => agent_start_core::engines::strata::config_path(cfg).map(Source::Strata),
        "llama_cpp" => {
            let py = agent_start_core::pyjson::from_serde(cfg);
            let model = llama_models::current_model_path(&py, &|p| std::path::Path::new(p).is_dir())?;
            let args = llama_models::launch_cmd(&py).into_iter().skip(1).collect();
            Some(Source::Llama { model, args })
        }
        _ => None,
    }
}

/// The engine log a Strata run config names ("log"), if any.
pub fn strata_log(run_config: &str) -> Option<String> {
    let parsed = agent_start_core::strata_tuning::parse_run_config(&std::fs::read(run_config).ok()?)?;
    match parsed.get("log")? {
        PyValue::Str(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// STRATA_RAM_KEEP_GIB as Strata Control reads it (serve/qwen4_kind.py ram_keep_for: `int(float(value))`): the run
/// config's `env` first, then the environment Agent Start hands the engine. None: not set (the log's figure stands).
pub fn strata_keep(run_config: &str) -> Option<f64> {
    let num = |v: &str| v.trim().parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f.trunc().max(0.0));
    let from_cfg = std::fs::read(run_config)
        .ok()
        .and_then(|b| agent_start_core::strata_tuning::parse_run_config(&b))
        .and_then(|c| match c.get("env")?.get("STRATA_RAM_KEEP_GIB")? {
            PyValue::Str(v) => num(v),
            PyValue::Int(i) => num(i),
            PyValue::Float(f) => Some(f.trunc().max(0.0)),
            _ => None,
        });
    from_cfg.or_else(|| std::env::var("STRATA_RAM_KEEP_GIB").ok().and_then(|v| num(&v)))
}

/// What a Strata start needs right now: (GiB available a full load needs, sure). None: unknown.
pub fn strata_need_now(cfg: &serde_json::Value, avail_mb: f64) -> Option<(f64, bool)> {
    let Some(Source::Strata(run)) = source_of(cfg) else { return None };
    let Need::Strata(Some(n)) = read(&Source::Strata(run)) else { return None };
    Some((n.need_gib(n.locks_table(avail_mb / 1024.0)), n.sure))
}

/// The last `LOG_TAIL` bytes of a log, decoded (a cut first line dropped).
pub fn log_tail(path: &str) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(size.saturating_sub(LOG_TAIL))).ok()?;
    let mut raw = Vec::new();
    f.read_to_end(&mut raw).ok()?;
    let cut = raw.len() as u64 == LOG_TAIL && size > LOG_TAIL;
    Some(agent_start_core::engine_log::tail_text(&raw, cut))
}

/// The files a source's answer depends on (their size and change time decide whether it is read again).
fn files_of(src: &Source) -> Vec<String> {
    match src {
        Source::Strata(cfg) => [Some(cfg.clone()), strata_log(cfg)].into_iter().flatten().collect(),
        Source::Llama { model, .. } => shards(model),
    }
}

type Stamp = Vec<Option<(u64, SystemTime)>>;
/// when the cache was last brought up to date, and for which sources
type LastRefresh = Arc<Mutex<Option<(Instant, Vec<Source>)>>>;

fn stamp(files: &[String]) -> Stamp {
    files.iter().map(|f| std::fs::metadata(f).ok().and_then(|m| Some((m.len(), m.modified().ok()?)))).collect()
}

/// A model's parts: "x-00001-of-00003.gguf" and its siblings, else the file itself. Any other name (odd characters
/// included) is one file.
pub fn shards(model: &str) -> Vec<String> {
    let one = || vec![model.to_string()];
    let p = std::path::Path::new(model);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // "<stem>-NNNNN-of-TTTTT.gguf", all ASCII at the end: checked by characters, never by byte offsets alone
    let Some(rest) = name.strip_suffix(".gguf").or_else(|| name.strip_suffix(".GGUF")) else { return one() };
    let Some((head, total)) = rest.rsplit_once("-of-") else { return one() };
    let Some((stem, part)) = head.rsplit_once('-') else { return one() };
    let digits = |t: &str| t.len() == 5 && t.bytes().all(|b| b.is_ascii_digit());
    if !digits(part) || !digits(total) || stem.is_empty() {
        return one();
    }
    let n: u32 = total.parse().unwrap_or(0);
    if !(1..=256).contains(&n) {
        return one();
    }
    let dir = p.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    (1..=n).map(|i| dir.join(format!("{stem}-{i:05}-of-{total}.gguf")).to_string_lossy().into_owned()).collect()
}

/// Read one source's needs (files only; never runs anything).
pub fn read(src: &Source) -> Need {
    match src {
        Source::Strata(cfg) => {
            let keep = strata_keep(cfg);
            Need::Strata(strata_log(cfg).and_then(|l| log_tail(&l)).and_then(|t| fit_badge::learn_strata(&t, keep)))
        }
        Source::Llama { model, args } => {
            let parts = shards(model);
            let sizes: Option<u64> = parts.iter().map(|f| std::fs::metadata(f).ok().map(|m| m.len())).sum();
            let kv = std::fs::File::open(&parts[0])
                .ok()
                .and_then(|f| agent_start_core::engines::llama_fit::gguf_kv_shape(std::io::BufReader::new(f)));
            let ctx = llama_models::context_of(args);
            let ct = llama_models::option_value(args, &["-ctk", "--cache-type-k"]);
            Need::Llama(fit_badge::llama_need_gib(sizes, kv, ctx, fit_badge::kv_elem_bytes(ct.as_deref())))
        }
    }
}

/// The needs read so far, by source; one worker at a time reads what changed.
#[derive(Clone, Default)]
pub struct FitCache {
    map: Arc<Mutex<HashMap<Source, (Stamp, Need)>>>,
    busy: Arc<AtomicBool>,
    last: LastRefresh,
    /// bumped when a read changed something (the picker redraws then)
    generation: Arc<AtomicU64>,
}

impl FitCache {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn get(&self, src: &Source) -> Option<Need> {
        self.map.lock().unwrap().get(src).map(|(_, n)| n.clone())
    }

    /// Bring these sources up to date: at once for a source never read, else at most every REFRESH_S. The reads
    /// run on one short-lived worker; `done` is called there when something changed.
    pub fn refresh(&self, sources: Vec<Source>, done: impl FnOnce() + Send + 'static) {
        let new = {
            let map = self.map.lock().unwrap();
            sources.iter().any(|s| !map.contains_key(s))
        };
        {
            let mut last = self.last.lock().unwrap();
            let due = last.as_ref().is_none_or(|(t, s)| t.elapsed().as_secs_f64() >= REFRESH_S || *s != sources);
            if (!new && !due) || sources.is_empty() || self.busy.swap(true, Ordering::SeqCst) {
                return;
            }
            *last = Some((Instant::now(), sources.clone()));
        }
        let (map, busy, generation) = (self.map.clone(), self.busy.clone(), self.generation.clone());
        let spawned = std::thread::Builder::new().name("fit-read".into()).spawn(move || {
            let mut changed = false;
            for s in sources {
                let st = stamp(&files_of(&s));
                if map.lock().unwrap().get(&s).is_some_and(|(old, _)| *old == st) {
                    continue;
                }
                let need = read(&s);
                map.lock().unwrap().insert(s, (st, need));
                changed = true;
            }
            busy.store(false, Ordering::SeqCst);
            if changed {
                generation.fetch_add(1, Ordering::SeqCst);
                done();
            }
        });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    pub fn put(&self, src: Source, need: Need) {
        self.map.lock().unwrap().insert(src, (Vec::new(), need));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_model_counts_all_its_parts() {
        let parts = shards(r"C:\m\Qwen-Q4_K_M-00001-of-00003.gguf");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2], r"C:\m\Qwen-Q4_K_M-00003-of-00003.gguf");
        assert_eq!(shards(r"C:\m\one.gguf"), vec![r"C:\m\one.gguf".to_string()]);
        assert_eq!(shards(r"C:\m\x-of-y.gguf"), vec![r"C:\m\x-of-y.gguf".to_string()]);
        // a name with wide characters where the offsets would land: one file, never a panic
        assert_eq!(shards("€€x-of-2.gguf"), vec!["€€x-of-2.gguf".to_string()]);
        assert_eq!(shards("€€€-00001-of-00002.gguf").len(), 2);
    }

    #[test]
    fn the_strata_needs_come_from_the_log_its_run_config_names() {
        let dir = std::env::temp_dir().join(format!("agentstart-fitread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("strata.log");
        let fixture = include_str!("../../../../tests/fixtures/engine_logs/ple_q4.log");
        std::fs::write(&log, fixture).unwrap();
        let cfg = dir.join("strata.json");
        let run = serde_json::json!({ "log": log, "env": {"STRATA_RAM_KEEP_GIB": "0"} });
        std::fs::write(&cfg, run.to_string()).unwrap();
        assert_eq!(strata_keep(&cfg.to_string_lossy()), Some(0.0), "the run config's env wins");
        let src = Source::Strata(cfg.to_string_lossy().into_owned());
        let need = read(&src);
        let Need::Strata(Some(n)) = &need else { panic!("{need:?}") };
        assert!((n.table_gib - 10.7).abs() < 0.01);
        assert!((n.floor_gib - 2.5).abs() < 0.01, "keep off: the guard's floor {n:?}");
        // the owner's 39.8 GiB case: table 10.7 + arena 19.9 + floor 2.5 + 4.5 taken before it = 37.6: it fits now
        assert_eq!(need.fit(39.8 * 1024.0, None, None), Fit::Fits);
        assert!(matches!(need.fit(25.0 * 1024.0, None, None), Fit::Short(g) if (g - 1.9).abs() < 0.05));
        // the cache reads it once on its worker
        let cache = FitCache::default();
        let (tx, rx) = std::sync::mpsc::channel();
        cache.refresh(vec![src.clone()], move || tx.send(()).unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(cache.get(&src), Some(need));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
