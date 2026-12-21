//! Models-page shelf listings, tray model-switch items, and per-engine row builders (Strata, llama.cpp, Basalt),
//! including Strata twin-launcher folding and config-write helpers.

use std::sync::Arc;

use agent_start_core::basalt_launch as bl;
use agent_start_core::config_store;
use agent_start_core::engine_profiles;
use agent_start_core::engines::backend_of;
use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::llama_models::{self, LlamaLaunch};
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_defaults::{Card, Table};
use agent_start_core::strata_sampling::{self, Values};
use agent_start_core::strata_tuning::{self, Tuning};
use agent_start_system::launchers;

use crate::engine_ctl::ConfigWrite;

use super::{Pick, PickerCtl, Row, Sampling, Twins, exists, is_dir};

/// The tray's "Switch model" list: (label, key) per model the picker offers (no search), and the current one's key.
/// The key is the label without its "  ✓" (picker labels are unique within one list).
pub fn tray_list(cfg_path: &std::path::Path) -> (Vec<(String, String)>, Option<String>) {
    let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
    tray_items(&list_rows(&cfg).1)
}

/// Where a row's size comes from when the folder view does not know it (read on a worker).
#[derive(Debug, Clone, PartialEq)]
pub enum SizeOf {
    /// a Strata run config: the pack and .gguf files it names
    RunConfig(String),
    File(String),
}

/// One model an engine can start, for the Models page.
#[derive(Debug, Clone, PartialEq)]
pub struct ShelfRow {
    /// the model file's (Strata: the launcher's) path, normcased: what [`shelf_write`] takes (two packs in different
    /// folders can have one name)
    pub id: String,
    pub name: String,
    /// Strata: the launcher's file name
    pub detail: String,
    pub hint: String,
    /// the model this engine is set to (in use, or parked while another engine is)
    pub current: bool,
    pub size_of: Option<SizeOf>,
    /// Strata: a model file its run config names is not there / at least one is
    pub missing: bool,
    pub left: bool,
    /// the drive its model files are on ("E:"; "": unknown)
    pub drive: String,
    /// Strata: the launchers folded into this row, and the sampling values it starts with, in words
    pub folded: Vec<String>,
    pub note: String,
    /// the contexts to choose from (None: the engine decides; empty: not chosen here), and the one it starts with
    pub ctx: Vec<Option<i64>>,
    pub ctx_now: Option<i64>,
    /// Whether this row's model can read pictures, and whether they are on now.
    pub vision_possible: bool,
    pub vision_on: bool,
    /// llama.cpp: the file name of the projector its pictures use ("": none, or another engine)
    pub projector: String,
    /// Strata: its sampling values (None: not set here)
    pub sampling: Option<Sampling>,
}

/// config.json as it would be with `engine` in use: that engine's parked launch settings come back
/// (engine_profiles::switch_own). Unchanged when it is the one in use.
pub fn cfg_for(cfg: &PyValue, engine: &str) -> PyValue {
    let old = backend_of(&cfg.to_serde());
    if old == engine {
        return cfg.clone();
    }
    engine_profiles::switch_own(cfg, &old, engine, Some(&config_store::defaults()))
}

/// The models `engine` can start, whichever engine is in use, and whether that engine is set up at all.
pub fn shelf(cfg: &PyValue, engine: &str) -> (Vec<ShelfRow>, bool) {
    let there = cfg_for(cfg, engine);
    let ready = match engine {
        "basalt" => bl::configured_program(&there).is_some(),
        "llama_cpp" => llama_models::configured_program(&there).is_some(),
        _ => !model_menu::strata_folders(&there).is_empty(),
    };
    (shelf_rows(&all_rows(&there).1), ready)
}

/// A row's id, its quiet detail, and where its size comes from. None: it names no model file.
fn shelf_id(pick: &Pick) -> Option<(String, String, Option<SizeOf>)> {
    use agent_start_core::ntpath::normcase;
    // as the folder view names its files: every link resolved
    let real = |p: &str| agent_start_system::model_files::realpath(p).unwrap_or_else(|| p.to_string());
    Some(match pick {
        Pick::Strata { info, .. } => {
            (normcase(&info.bat_path), info.bat_name(), info.config_path.clone().map(SizeOf::RunConfig))
        }
        Pick::Llama { launch } => {
            let p = real(&llama_models::last_model(&launch.args)?);
            (normcase(&p), String::new(), Some(SizeOf::File(p)))
        }
        Pick::Basalt { args, .. } => {
            let p = real(&bl::pack_of(args)?);
            (normcase(&p), String::new(), Some(SizeOf::File(p)))
        }
    })
}

/// The projector a llama.cpp launch can use, and the picture state derived from its arguments and model folder.
pub(super) fn llama_vision(args: &[String]) -> (Option<String>, bool, bool) {
    let model = llama_models::last_model(args).unwrap_or_default();
    let named = llama_models::vision_of(args);
    let files = launchers::vision_files(model.trim_matches('"'));
    let projector = named.clone().or_else(|| llama_models::projector_for(model.trim_matches('"'), &files));
    let possible = projector.is_some();
    let on = named.is_some();
    (projector, possible, on)
}

pub(super) fn shelf_rows(rows: &[Row]) -> Vec<ShelfRow> {
    let hints = row_hints(rows);
    rows.iter()
        .zip(hints)
        .filter_map(|(r, hint)| {
            let key = tray_key(&r.label);
            let name = key.split_once(" · ").map_or(key.as_str(), |p| p.0).trim().to_string();
            let (id, detail, size_of) = shelf_id(&r.pick)?;
            let there = match &size_of {
                Some(SizeOf::RunConfig(c)) => launchers::strata_model_there(c),
                _ => None,
            };
            let (missing, left) = there.unwrap_or_default();
            let drive = match &size_of {
                Some(SizeOf::RunConfig(c)) => launchers::strata_model_files(c).and_then(|f| f.into_iter().next()),
                Some(SizeOf::File(p)) => Some(p.clone()),
                None => None,
            };
            let drive = drive.map(|p| agent_start_core::model_sort::drive(&p)).unwrap_or_default();
            let (mut folded, mut note, mut ctx, mut ctx_now) = (Vec::new(), String::new(), Vec::new(), None);
            let (mut vision_possible, mut vision_on, mut projector) = (false, false, String::new());
            let (mut hint, mut words) = (hint, None);
            match &r.pick {
                Pick::Strata { controls, file, twins, sampling, .. } => {
                    folded = twins.folded.clone();
                    note = sampling.as_ref().map(|s| strata_sampling::summary(&s.now)).unwrap_or_default();
                    words = sampling.as_deref().cloned();
                    if let Some(c) = controls {
                        ctx = c.context_choices.iter().map(|(_, n)| Some(*n)).collect();
                        ctx_now = c.context;
                        vision_possible = c.vision_possible;
                        vision_on = c.vision;
                        // "As in the launcher" stays offered while the run config itself names no context:
                        // picking it clears any stored choice back to what Strata decides. With a context in the
                        // file the entry could never be in place again, so it is not offered; the file's own size
                        // in the list does that job.
                        if !file.is_some_and(|f| f.context.is_some()) {
                            ctx.insert(0, None);
                        }
                        hint = c.context.map(model_menu::context_short).unwrap_or(hint);
                    }
                }
                Pick::Llama { launch } => {
                    ctx = llama_models::CONTEXT_CHOICES.iter().map(|(_, n)| *n).collect();
                    ctx_now = llama_models::context_of(&launch.args);
                    let (file, possible, on) = llama_vision(&launch.args);
                    projector = file.map(|p| ntpath::basename(&p)).unwrap_or_default();
                    vision_possible = possible;
                    vision_on = on;
                    if !ctx.contains(&ctx_now) {
                        ctx.push(ctx_now);
                        ctx.sort();
                    }
                }
                Pick::Basalt { args, vision, .. } => {
                    let (choices, index) = bl::context_choices(args);
                    ctx_now = choices[index].1;
                    ctx = choices.into_iter().map(|(_, tokens)| tokens).collect();
                    // Basalt's args are the only layer, so its default stays offered once a size is stored:
                    // picking it clears --max-context on Use (the write path searches this None entry).
                    if !ctx.contains(&None) {
                        ctx.insert(0, None);
                    }
                    vision_possible = *vision;
                    vision_on = bl::vision_of(args).is_some();
                }
            }
            Some(ShelfRow { id, name, detail, hint, current: r.current, size_of, missing, left, drive, folded, note,
                            ctx, ctx_now, vision_possible, vision_on, projector, sampling: words })
        })
        .collect()
}

/// The config change that starts the model `id` of `engine`'s shelf, and its name: the picker's own write, after
/// the engine switch when another engine is in use. `ctx`, `words`, `vision`: the context, sampling values and
/// pictures picked for it (None: as they are set). None when the model is no longer listed, has no such context,
/// cannot take the picked picture setting, or is in use just so.
pub fn shelf_write(cfg: &PyValue, engine: &str, id: &str, ctx: Option<Option<i64>>, words: Option<Values>,
                   vision: Option<bool>) -> Option<(ConfigWrite, String)> {
    shelf_write_from(cfg, engine, id, ctx, words, vision, &|c| list_rows(c))
}

/// Settings names another launcher (`bat`): what the one in use is left with is kept for its row, as a pick in the
/// lists does ([`PickerCtl::left_behind`]). None: nothing to keep, or `bat` is in that same row: the user named that
/// very launcher, so its own values count.
pub fn leaving(cfg: &PyValue, bat: &str) -> Option<ConfigWrite> {
    leaving_from(cfg, bat, &|c| list_rows(c))
}

pub(super) fn leaving_from(cfg: &PyValue, bat: &str, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>))
                           -> Option<ConfigWrite> {
    let p = PickerCtl::from_cfg(cfg.clone(), rows_of);
    let Pick::Strata { info, twins, .. } = &p.rows.iter().find(|r| r.current)?.pick else { return None };
    let bat = ntpath::normcase(bat);
    if ntpath::normcase(&info.bat_path) == bat || twins.folded.contains(&bat) {
        return None;
    }
    p.left_behind()
}

pub(super) fn shelf_write_from(cfg: &PyValue, engine: &str, id: &str, ctx: Option<Option<i64>>, words: Option<Values>,
                               vision: Option<bool>, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>))
                               -> Option<(ConfigWrite, String)> {
    let mut p = PickerCtl::from_cfg(cfg_for(cfg, engine), rows_of);
    let is = |r: &Row| {
        shelf_id(&r.pick).is_some_and(|(x, ..)| x == id)
            || matches!(&r.pick, Pick::Strata { twins, .. } if twins.folded.iter().any(|f| f == id))
    };
    let i = p.rows.iter().position(|r| is(r) && !files_gone(r))?;
    p.choose(i);
    if let Some(on) = vision {
        if !p.vision_possible {
            return None;
        }
        p.vision_on = on;
    }
    if let Some(want) = ctx {
        let fit = p.fit_entry; // an entry without tokens of its own
        p.ctx_index = p.ctx.iter().enumerate().position(|(i, (_, n))| Some(i) != fit && *n == want)?;
    }
    if let Some(words) = words {
        p.sampling = words;
    }
    if backend_of(&cfg.to_serde()) == engine {
        return p.write();
    }
    let key = tray_key(&p.rows[i].label);
    let name = key.split_once(" · ").map_or(key.as_str(), |k| k.0).trim().to_string();
    let model = p.write().map(|(w, _)| w); // None: the model that engine was parked with
    let engine = engine.to_string();
    Some((
        Arc::new(move |c: &mut PyValue| {
            *c = cfg_for(c, &engine);
            if let Some(w) = &model {
                w(c);
            }
        }),
        name,
    ))
}

/// For each row: Strata's twins (one model, two launchers) told apart by their run config's context or file name;
/// llama.cpp's labels are unique already (nothing).
pub(super) fn row_hints(rows: &[Row]) -> Vec<String> {
    let keys: Vec<(String, String, Option<i64>)> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| match &r.pick {
            Pick::Strata { info, file, .. } => {
                (info.model_name.clone(), info.file_name(), file.as_ref().and_then(|t| t.context))
            }
            Pick::Llama { .. } | Pick::Basalt { .. } => (format!("\u{0}{i}"), String::new(), None),
        })
        .collect();
    model_menu::twin_hints(&keys)
}

fn tray_key(label: &str) -> String {
    label.trim_end_matches('✓').trim_end().to_string()
}

pub(super) fn tray_items(rows: &[Row]) -> (Vec<(String, String)>, Option<String>) {
    let items: Vec<(String, String)> = rows.iter().map(|r| (tray_key(&r.label), tray_key(&r.label))).collect();
    let cur = rows.iter().find(|r| r.current).map(|r| tray_key(&r.label));
    (items, cur)
}

/// A tray pick: the config change for the model `key`, chosen as the picker chooses it (its stored context and
/// vision choice kept). None when the model is no longer listed or already the one configured.
pub fn tray_write(cfg_path: &std::path::Path, key: &str) -> Option<(ConfigWrite, String)> {
    let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
    tray_write_from(PickerCtl::from_cfg(cfg, &|c| list_rows(c)), key)
}

pub(super) fn tray_write_from(mut p: PickerCtl, key: &str) -> Option<(ConfigWrite, String)> {
    let i = p.rows.iter().position(|r| tray_key(&r.label) == key)?;
    p.choose(i);
    p.write()
}

/// llama.cpp: one row per model. A program without a model yet (set in Settings, or a build the search found)
/// gets each model's first set-up (`-m <model> --port 9931 --alias <name>`), as Python's not-configured branch
/// does. `build`: the program chosen among the builds found, in place of the configured one; None keeps it.
pub(super) fn llama_rows(cfg: &PyValue, models: &[llama_models::Model], build: Option<&str>) -> Vec<Row> {
    let cmd = llama_models::launch_cmd(cfg);
    let configured = llama_models::configured_program(cfg);
    let Some(program) = build.map(str::to_string).or_else(|| configured.clone()) else { return Vec::new() };
    let unset = configured.is_none() || llama_models::last_model(&cmd[1..]).is_none();
    if unset {
        let base = ntpath::dirname(&program);
        return llama_models::unique_labels(models)
            .into_iter()
            .zip(models)
            .map(|(label, m)| {
                let (args, snap) = llama_models::first_setup(cfg, &m.path, llama_models::DEFAULT_PORT, &base);
                let launch = LlamaLaunch { program: program.clone(), args, models: snap };
                Row { label, current: false, pick: Pick::Llama { launch } }
            })
            .collect();
    }
    llama_models::switch_choices(cfg, models, &is_dir, &exists)
        .into_iter()
        .map(|(label, mut launch, current)| {
            launch.program = program.clone(); // the same arguments with the build chosen
            Row { label, current, pick: Pick::Llama { launch } }
        })
        .collect()
}

/// Basalt: one row per pack in the folder, plus the pack in use when it lives elsewhere. A pack gets the
/// configured arguments with the pack swapped (the flags Settings set stay), or a first set-up when no pack is set
/// yet. No basalt.exe set: no rows (Settings first). Pictures are off for another pack that cannot read them: Basalt
/// would refuse to start.
pub(super) fn basalt_rows(cfg: &PyValue, packs: &[String]) -> Vec<Row> {
    let Some(program) = bl::configured_program(cfg) else { return Vec::new() };
    let args = bl::configured_args(cfg);
    let cur = bl::pack_of(&args).map(|p| ntpath::normcase(&p));
    let mut list: Vec<String> = packs.to_vec();
    if let Some(p) = bl::pack_of(&args).filter(|p| !list.iter().any(|l| ntpath::normcase(l) == ntpath::normcase(p))) {
        list.insert(0, p);
    }
    list.into_iter()
        .map(|pack| {
            let current = cur.as_deref() == Some(ntpath::normcase(&pack).as_str());
            let no_vision = launchers::basalt_has_vision(&pack) == Some(false);
            let args = match (&cur, current) {
                (_, true) => args.clone(),
                (Some(_), false) if no_vision => bl::with_vision(&bl::with_pack(&args, &pack), false),
                (Some(_), false) => bl::with_pack(&args, &pack),
                (None, _) => bl::first_setup(&pack, bl::DEFAULT_PORT),
            };
            let label = format!("{}{}", bl::pack_label(&pack), if current { "  ✓" } else { "" });
            // on for a pack that cannot (set elsewhere): the switch stays, to turn them off
            let vision = !no_vision || bl::vision_of(&args).is_some();
            Row { label, current, pick: Pick::Basalt { program: program.clone(), args, vision } }
        })
        .collect()
}

/// The models to choose from: a Strata launcher whose model files are gone is left out (the Models page still shows
/// it), unless it is the one in use.
pub(super) fn list_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let (source, mut rows) = all_rows(cfg);
    rows.retain(|r| r.current || !files_gone(r));
    (source, rows)
}

/// A Strata launcher whose run config names a model file that is not there: it cannot start.
fn files_gone(r: &Row) -> bool {
    match &r.pick {
        Pick::Strata { info, .. } => {
            info.config_path.as_deref().and_then(launchers::strata_model_there).is_some_and(|(missing, _)| missing)
        }
        _ => false,
    }
}

/// The rows for the engine in `cfg`, and where they come from.
fn all_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let json = cfg.to_serde();
    if backend_of(&json) == "basalt" {
        let folder = crate::settings_ctl::basalt_folder(&json);
        let packs = if folder.is_empty() { Vec::new() } else { launchers::list_basalt_packs(&folder) };
        let shown = agent_start_core::ui_text::mid_path(&folder, 22);
        let source = if folder.is_empty() { String::new() } else { format!("Packs in {shown}") };
        return (source, basalt_rows(cfg, &packs));
    }
    if backend_of(&json) == "llama_cpp" {
        let folder = crate::settings_ctl::models_folder(&json);
        let models = launchers::list_models(&folder);
        // the path cut in the middle: its last folder is the part that tells folders apart
        let shown = agent_start_core::ui_text::mid_path(&folder, 22);
        return (format!("Models in {shown}"), llama_rows(cfg, &models, None));
    }
    let paths = launchers::list_launchers(cfg);
    let mut read: Vec<(String, Option<(String, String)>)> = Vec::new();
    let mut infos: Vec<(String, LauncherInfo)> = Vec::new();
    for p in &paths {
        match launchers::read_launcher(p) {
            Ok(info) => {
                read.push((p.clone(), Some((info.model_name.clone(), info.file_name()))));
                infos.push((p.clone(), info));
            }
            Err(_) => read.push((p.clone(), None)), // not a usable launcher: not offered (as in Python)
        }
    }
    let cur_map = match &json {
        serde_json::Value::Object(m) => launcher_bat::configured_bat(m),
        _ => None,
    };
    let rows = model_menu::launcher_labels(&read, cur_map.as_deref())
        .into_iter()
        .filter_map(|(label, path)| {
            let info = infos.iter().find(|(p, _)| *p == path)?.1.clone();
            let run = info.config_path.as_deref().and_then(launchers::run_config);
            Some((label, info, run))
        })
        .collect();
    // each install's table once: most launchers share one
    let tables = std::cell::RefCell::new(std::collections::HashMap::<String, Option<Table>>::new());
    let card = |info: &LauncherInfo, run: &PyValue| {
        let mut tables = tables.borrow_mut();
        let table = tables
            .entry(ntpath::normcase(&info.strata_dir))
            .or_insert_with(|| launchers::strata_defaults(&info.strata_dir));
        table.as_ref()?.card(run)
    };
    let rows = strata_rows(&json, rows, &launchers::real_folder, &card);
    let folders = model_menu::strata_folders(cfg);
    let each = if folders.len() > 1 { 16 } else { 22 };
    let folders = folders.iter().map(|f| agent_start_core::ui_text::mid_path(f, each)).collect::<Vec<_>>().join(" · ");
    (if folders.is_empty() { String::new() } else { format!("Launchers in {folders}") }, rows)
}

/// Two launchers that run the same program the same way, but for the run config they name. `real`: where a folder
/// really is, so one that goes through a link (terminal\current) is the same as one that names the folder itself.
pub(super) fn same_program(a: &LauncherInfo, b: &LauncherInfo, real: &dyn Fn(&str) -> String) -> bool {
    if (&a.model_name, a.port, &a.host) != (&b.model_name, b.port, &b.host) || a.argv.len() != b.argv.len() {
        return false;
    }
    let same = |a: &str, b: &str| a == b || ntpath::normcase(&real(a)) == ntpath::normcase(&real(b));
    let is_cfg = |i: &LauncherInfo, arg: &str| {
        i.config_path.as_deref().is_some_and(|c| ntpath::normcase(c) == ntpath::normcase(arg))
    };
    // of a file only its folder is followed: a python.exe that is a link itself belongs to its own venv
    let same_arg = |x: &str, y: &str| {
        x == y
            || (is_cfg(a, x) && is_cfg(b, y))
            || (ntpath::isabs(x) && ntpath::isabs(y)
                && ntpath::normcase(&ntpath::basename(x)) == ntpath::normcase(&ntpath::basename(y))
                && same(&ntpath::dirname(x), &ntpath::dirname(y)))
    };
    same(&a.cwd, &b.cwd) && same(&a.strata_dir, &b.strata_dir)
        && a.argv.iter().zip(&b.argv).all(|(x, y)| same_arg(x, y))
}

/// Strata's rows from its launchers (label, launcher, run config). Launchers that differ only in their context are
/// one row: the one in use, else the one with the largest context; its context choices include every one of theirs.
/// `card`: the sampling defaults a launcher's Strata has for its run config.
pub(super) fn strata_rows(json: &serde_json::Value, read: Vec<(String, LauncherInfo, Option<PyValue>)>,
                          real: &dyn Fn(&str) -> String,
                          card: &dyn Fn(&LauncherInfo, &PyValue) -> Option<Card>) -> Vec<Row> {
    let twin = |i: usize, j: usize| {
        let (a, b) = (&read[i], &read[j]);
        same_program(&a.1, &b.1, real)
            && a.2.as_ref().zip(b.2.as_ref()).is_some_and(|(x, y)| strata_tuning::same_but_tuning(x, y))
    };
    let tuning: Vec<Option<Tuning>> = read.iter().map(|r| strata_tuning::tuning_of(r.2.as_ref())).collect();
    let context = |i: usize| tuning[i].and_then(|t| t.context);
    let sampling = |i: usize| {
        tuning[i]?;
        let run = read[i].2.as_ref()?;
        let file = strata_sampling::of_file(run);
        let choice = strata_tuning::stored(json, read[i].1.config_path.as_deref()).sampling;
        let arch = match run.get("arch") {
            Some(PyValue::Str(a)) => a.as_str(),
            _ => "",
        };
        Some(Sampling { file, now: strata_sampling::effective(&file, &choice), keys: strata_sampling::keys_for(arch),
                        card: card(&read[i].1, run) })
    };
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..read.len() {
        match groups.iter_mut().find(|g| twin(g[0], i)) {
            Some(g) => g.push(i),
            None => groups.push(vec![i]),
        }
    }
    groups
        .iter()
        .map(|g| {
            let main = g.iter().copied().reduce(|a, b| if context(b) > context(a) { b } else { a }).unwrap_or(g[0]);
            let row = g.iter().copied().find(|i| read[*i].0.ends_with('✓')).unwrap_or(main);
            // choices are kept by run config: one that shares it needs no other launcher to keep them for
            let config = |i: usize| read[i].1.config_path.as_deref().map(ntpath::normcase);
            let main = if config(row) == config(main) { row } else { main };
            let (label, info, _) = &read[row];
            let file = tuning[row];
            let mut controls = model_menu::strata_controls(json, info.config_path.as_deref(), file.as_ref());
            if let Some(c) = &mut controls {
                for n in g.iter().filter_map(|i| context(*i)) {
                    if !c.context_choices.iter().any(|(_, x)| *x == n) {
                        c.context_choices.push((strata_tuning::context_label(Some(n)), n));
                    }
                }
                c.context_choices.sort_by_key(|c| c.1);
            }
            let twins = Twins {
                folded: g.iter().filter(|i| **i != row).map(|i| ntpath::normcase(&read[*i].1.bat_path)).collect(),
                main: (main != row)
                    .then(|| Box::new((read[main].1.clone(), tuning[main], sampling(main).map(|s| s.file)
                        .unwrap_or_default()))),
            };
            Row { label: label.clone(), current: label.ends_with('✓'),
                  pick: Pick::Strata { info: Box::new(info.clone()), file, controls, found: false, twins,
                                      sampling: sampling(row).map(Box::new) } }
        })
        .collect()
}

/// [`shelf`] and [`shelf_write`] for Basalt with the pack in use alone, for the other modules' tests: no folder is
/// looked up, so the real data folder is never asked for.
#[cfg(test)]
pub(crate) mod test_basalt {
    use super::*;

    pub(crate) fn shelf(cfg: &PyValue) -> Vec<ShelfRow> {
        shelf_rows(&basalt_rows(&cfg_for(cfg, "basalt"), &[]))
    }

    pub(crate) fn write_context(cfg: &PyValue, id: &str, ctx: Option<i64>) -> Option<ConfigWrite> {
        let rows_of = |c: &PyValue| (String::new(), basalt_rows(c, &[]));
        shelf_write_from(cfg, "basalt", id, Some(ctx), None, None, &rows_of).map(|(write, _)| write)
    }
}
