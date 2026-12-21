//! The Models page's rows, decided here without a window: one engine's models (the tab), each with its state, size
//! and what it can do. The models come from the picker's own list (picker_ctl::shelf) and, for llama.cpp and Basalt,
//! from the folder view (core::folder_flow), which alone decides what may be deleted. Favourites are kept in
//! state.json ([`FAVOURITES_KEY`]) by engine and file, and are listed first; the rest is in the order picked
//! ([`SORT_KEY`], core::model_sort), under its headings.

use std::collections::HashMap;

use agent_start_core::fit_answer::Shown;
use agent_start_core::folder_flow::{FolderRow, fmt_size};
use agent_start_core::model_sort::{self, SortBy};
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_core::strata_sampling::{self, Values};
use agent_start_core::pyjson::PyValue;

use crate::picker_ctl::ShelfRow;

/// state.json: the favourite models, as "<engine>|<normcased path>" (the Rust app's own key).
pub const FAVOURITES_KEY: &str = "favourite_models";

/// state.json: the order of the list (the Rust app's own key).
pub const SORT_KEY: &str = "models_sort";

pub fn sort_of(state: &PyValue) -> SortBy {
    match state.get(SORT_KEY) {
        Some(PyValue::Str(s)) => SortBy::from_key(s),
        _ => SortBy::default(),
    }
}

pub fn fav_key(engine: &str, path: &str) -> String {
    format!("{engine}|{}", ntpath::normcase(path))
}

pub fn favourites_of(state: &PyValue) -> Vec<String> {
    match state.get(FAVOURITES_KEY) {
        Some(PyValue::List(l)) => {
            l.iter().filter_map(|v| if let PyValue::Str(s) = v { Some(s.clone()) } else { None }).collect()
        }
        _ => Vec::new(),
    }
}

pub fn to_state(favs: &[String]) -> PyValue {
    PyValue::List(favs.iter().cloned().map(PyValue::Str).collect())
}

/// The star clicked: the model becomes a favourite, or stops being one (under each of its names, [`fav_keys`]).
pub fn toggle(favs: &mut Vec<String>, keys: &[String]) {
    if favs.iter().any(|f| keys.contains(f)) {
        favs.retain(|f| !keys.contains(f));
    } else {
        favs.extend(keys.first().cloned());
    }
}

/// What the rows are made from.
pub struct PageIn<'a> {
    pub engine: &'a str,
    /// the settings start this engine now (else it is parked: its model is only the one it last used)
    pub active: bool,
    pub serving: bool,
    /// a model may be switched to now (not while the engine starts or stops)
    pub enabled: bool,
    pub shelf: &'a [ShelfRow],
    pub files: &'a [FolderRow],
    /// the folder view takes a delete question now, and no switch is on its way
    pub can_delete: bool,
    /// sizes read on a worker, by row id (None: could not be read)
    pub sizes: &'a HashMap<String, Option<u64>>,
    pub favs: &'a [String],
    pub sort: SortBy,
    /// the contexts picked in the open rows and not used yet, by row id
    pub ctx_picks: &'a HashMap<String, Option<i64>>,
    /// the picture states picked in the open rows and not used yet, by row id
    pub vision_picks: &'a HashMap<String, bool>,
    /// the sampling values set in the open rows and not used yet, by row id
    pub word_picks: &'a HashMap<String, Values>,
    /// the usage history's speeds: (the name the engine gave its model, tokens per second)
    pub speeds: &'a [(String, f64)],
    /// the latest Check fit answer: its row's id, and "Fits in memory, 14:32"
    pub fit: Option<(&'a str, String)>,
    /// how much of the model in use is on the SSD, as its start log says ("9.9 GB on the SSD"; "": none, or unknown)
    pub on_ssd: &'a str,
    /// the model in use is being restarted
    pub restarting: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageRow {
    /// the model's normcased path (a launcher's, for Strata)
    pub id: String,
    pub name: String,
    /// the closed row's second line: "In use · 17.3 GB", "59.8 GB · 1M context", and its last part in the warning
    /// colour ("9.9 GB on the SSD"; "": none)
    pub second: String,
    pub warn: String,
    /// the open row's: without what its controls and its result show
    pub second_open: String,
    /// what the row does not show: the launcher's file, the precision, the sampling values (a screen reader says it)
    pub about: String,
    pub current: bool,
    /// the engine serves it: the green dot
    pub in_use: bool,
    /// its model files are gone
    pub missing: bool,
    pub usable: bool,
    /// it has a Use button at all: a model of the engine that is not the one set, with its files there
    pub startable: bool,
    pub deletable: bool,
    /// a Strata launcher with no model file left: the delete is of the launcher itself
    pub removes: bool,
    /// why it has no delete, when that is not plain to see ("": nothing to say)
    pub kept: String,
    /// ... in two words, beside the greyed Delete
    pub kept_short: String,
    pub fav: bool,
    /// the first row under a heading: the heading, and how many models are under it ("": none above this row)
    pub group: String,
    pub group_note: String,
    /// the context it starts with ("512K"; "": not chosen here)
    pub ctx: String,
    /// whether pictures can be set for this row, and the state the toggle shows
    pub vision: bool,
    pub vision_on: bool,
    /// llama.cpp: the projector file pictures use, said under the switch ("": nothing to say)
    pub projector: String,
    /// its sampling values can be set ("Tuning")
    pub tunable: bool,
    /// the model in use with another context or sampling value picked: the button that puts it in place ("": nothing
    /// to change)
    pub apply: String,
}

/// A context size for its button and menu: "512K", "1M"; None: the engine decides ("Auto"), but Basalt measures
/// nothing: it takes a fixed size of its own, which depends on the model ("Default").
pub fn ctx_word(engine: &str, tokens: Option<i64>) -> String {
    match tokens {
        Some(n) => model_menu::context_short(n).trim_end_matches(" context").to_string(),
        None if engine == "basalt" => "Default".into(),
        None => "Auto".into(),
    }
}

/// A delete question (core's) under its title "Delete …?": without asking a second time, and the size after a comma
/// ("Qwen3-8B-Q4_K_M.gguf, 4.7 GB.").
pub fn delete_body(question: &str) -> String {
    let Some((what, rest)) = question.strip_prefix("Delete ").and_then(|q| q.split_once(" for good? ")) else {
        return question.to_string();
    };
    match what.strip_suffix(')').and_then(|w| w.rsplit_once(" (")) {
        Some((name, size)) => format!("{name}, {size}.\n{rest}"),
        None => format!("{what}. {rest}"),
    }
}

/// The one line of the question about a launcher whose model files are gone; its `files`, a line each, drop down.
pub fn remove_line(files: &str) -> String {
    match files.lines().count() {
        1 => "Deletes its launcher file for good".into(),
        n => format!("Deletes its {n} launcher files for good"),
    }
}

/// The parts that say something, " · " between them.
fn joined(parts: &[&str]) -> String {
    parts.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

/// A result in one breath, for a screen reader: which model, the headline, its figures, the reason, Details.
pub fn said(s: &Shown, name: &str) -> String {
    if s.verdict.is_empty() {
        return if s.note.is_empty() { String::new() } else { format!("{name}: {}", s.note) };
    }
    let mut out = vec![format!("{name}: {}", s.verdict)];
    out.extend([&s.left, &s.right].into_iter().filter(|t| !t.is_empty()).cloned());
    out.extend(s.note.lines().map(|l| l.trim_end_matches('.').to_string()));
    out.extend(s.details.iter().map(|(l, v)| format!("{l} {v}")));
    out.join(". ")
}

/// The closed row's words for what its start log says ("": all in memory, or not known).
pub fn on_ssd(s: Option<&Shown>) -> String {
    match s.map(|s| (s.tone, s.on_ssd)) {
        Some((1, Some(gib))) if gib > 0.0 => format!("{gib:.1} GB on the SSD"),
        Some((1, _)) => "Part on the SSD".into(),
        _ => String::new(),
    }
}

/// Every name a row's star may be kept under: its own file, then the launchers folded into it.
pub fn fav_keys(engine: &str, id: &str, shelf: Option<&ShelfRow>) -> Vec<String> {
    let folded = shelf.map_or(&[][..], |s| s.folded.as_slice());
    std::iter::once(id).chain(folded.iter().map(String::as_str)).map(|i| fav_key(engine, i)).collect()
}

pub fn rows(p: &PageIn) -> Vec<PageRow> {
    let shelf_of = |id: &str| p.shelf.iter().find(|s| s.id == id);
    let names: Vec<String> = match p.engine {
        "strata" => p.shelf.iter().map(|s| s.name.clone()).collect(),
        _ => p.files.iter().map(|f| f.name.clone()).collect(),
    };
    let make = |id: String, name: String, size: Option<u64>, fact: &str, shelf: Option<&ShelfRow>,
                file: Option<&FolderRow>| {
        // a launcher's model may be named without its precision: its file says it
        let quant = model_sort::quant(&name).or_else(|| shelf.and_then(|s| model_sort::quant(&s.detail)));
        let own = file.map_or(name.as_str(), |f| f.name.as_str());
        let facts = model_sort::Facts {
            name: name.clone(),
            fav: fav_keys(p.engine, &id, shelf).iter().any(|k| p.favs.contains(k)),
            size,
            speed: model_sort::speed_of(own, &names, p.speeds),
            bits: quant.as_ref().map(|q| q.0),
            drive: file.map_or_else(|| shelf.map(|s| s.drive.clone()).unwrap_or_default(),
                                    |f| model_sort::drive(&f.file.path)),
        };
        // a speed is said on the row; a drive or precision by the heading, so only a favourite's row says it
        let sorted_by = match p.sort {
            SortBy::Name | SortBy::Size => String::new(),
            SortBy::Quant | SortBy::Drive if !facts.fav => String::new(),
            SortBy::Speed if facts.speed.is_none() && !facts.fav => String::new(),
            SortBy::Speed => facts.speed.map_or("no speed yet".into(), |v| format!("{v:.0} tok/s")),
            SortBy::Quant => quant.map_or("precision unknown".into(), |(bits, word)| format!("{bits}-bit ({word})")),
            SortBy::Drive if facts.drive.is_empty() => "drive unknown".into(),
            SortBy::Drive => format!("{} drive", facts.drive),
        };
        let chosen = shelf.is_some_and(|s| s.current);
        let busy = file.is_some_and(|f| !f.selectable);
        let state = match (chosen, p.active) {
            (true, true) if p.serving => "In use",
            (true, true) => "Selected",
            _ if busy => "In use",
            (true, false) => "Last used",
            _ => "",
        };
        let size = size.map(fmt_size).unwrap_or_default();
        let engine = crate::picker_ctl::ENGINES.iter().find(|(e, _)| *e == p.engine).map_or("", |(_, n)| *n);
        let removes = p.engine == "strata" && shelf.is_some_and(|s| s.missing && !s.left);
        let (kept, kept_short) = if state == "In use" {
            ("In use now, so it can't be deleted.".to_string(), "In use now")
        } else if chosen && (removes || shelf.is_some_and(|s| s.left)) {
            (format!("{engine} starts this one next, so it can't be deleted. Use another {engine} model first."),
             "Starts next")
        } else {
            (String::new(), "")
        };
        let missing = shelf.is_some_and(|s| s.missing);
        // the sampling values it starts with (with those set in the list and not used yet: what Use starts)
        let set = shelf.and_then(|s| s.sampling.as_ref());
        let word_pick = p.word_picks.get(&id);
        let note = match word_pick {
            Some(w) => strata_sampling::summary(w),
            None => shelf.map(|s| s.note.clone()).unwrap_or_default(),
        };
        let values = match word_pick.or(set.map(|s| &s.now)).map_or(0, |v| v.iter().flatten().count()) {
            0 => String::new(),
            1 => "1 value set".to_string(),
            n => format!("{n} values set"),
        };
        // pictures picked and not used yet: said here, since the switch is folded away with the row
        let vision_now = shelf.and_then(|s| s.vision_possible.then_some(s.vision_on));
        let vision_on = vision_now.map(|now| p.vision_picks.get(&id).copied().unwrap_or(now));
        let pictures = match vision_now.zip(vision_on) {
            Some((false, true)) => "Pictures off → on",
            Some((true, false)) => "Pictures on → off",
            _ => "",
        };
        let now = shelf.filter(|s| !s.ctx.is_empty()).map(|s| s.ctx_now);
        let picked = now.map(|n| p.ctx_picks.get(&id).copied().unwrap_or(n));
        let words = set.zip(word_pick).is_some_and(|(s, w)| s.now != *w);
        let current = chosen && p.active;
        // a context picked and not used yet: from what to what
        let (context, new_context) = match now.zip(picked) {
            Some((n, to)) if n != to => {
                (String::new(), format!("{} → {} context", ctx_word(p.engine, n), ctx_word(p.engine, to)))
            }
            Some((n, _)) => (format!("{} context", ctx_word(p.engine, n)), String::new()),
            None => (String::new(), String::new()),
        };
        // two launchers of one model with the same context: only their file names tell them apart
        let twin = shelf.map(|s| s.hint.as_str()).filter(|h| !h.ends_with(" context")).unwrap_or_default();
        let retuned = if words && current { "Tuning changed" } else { "" };
        let changes = [new_context.as_str(), pictures, retuned];
        let changed = changes.iter().any(|c| !c.is_empty());
        let apply = match (current && p.enabled && !missing && changed, p.serving) {
            (false, _) => "",
            (true, true) => "Restart",
            (true, false) => "Save",
        };
        let fit = p.fit.as_ref().filter(|(of, _)| *of == id && !(current && p.serving)).map_or("", |(_, t)| t);
        let in_use = state == "In use";
        let restarting = current && p.restarting;
        let warn = if restarting {
            "Restarting"
        } else if missing {
            "Model files missing"
        } else if current && in_use && !changed {
            p.on_ssd
        } else {
            ""
        };
        // a change that waits is all the model in use says; its size gives way to what is on the SSD
        let (second, second_open) = if restarting {
            (String::new(), String::new())
        } else if missing {
            (joined(&[state, twin]), joined(&[state, &context, twin]))
        } else if current && changed {
            let all = [state, changes[0], changes[1], changes[2]];
            (joined(&all), joined(&all))
        } else if in_use {
            let size = if warn.is_empty() { size.as_str() } else { "" };
            (joined(&[state, size, twin, &sorted_by]), joined(&[state, twin, &values]))
        } else {
            let context = if fit.is_empty() { context.as_str() } else { "" };
            (joined(&[state, &size, context, changes[0], pictures, twin, fit, &sorted_by, &values]),
             joined(&[state, &size, twin, &values]))
        };
        let row = PageRow {
            ctx: picked.map(|n| ctx_word(p.engine, n)).unwrap_or_default(),
            vision: vision_now.is_some(),
            vision_on: vision_on.unwrap_or(false),
            projector: shelf.map(|s| s.projector.clone()).unwrap_or_default(),
            apply: apply.into(),
            tunable: set.is_some(),
            name,
            second,
            second_open,
            warn: warn.into(),
            about: joined(&[fact, &note]),
            current,
            in_use: in_use && !restarting,
            missing,
            usable: p.enabled && shelf.is_some_and(|s| !s.missing) && !current,
            startable: shelf.is_some_and(|s| !s.missing) && !current,
            // the model an engine is set to start stays, parked or not (for a pack delete_pack refuses it too)
            // a Strata launcher, its model files or itself: core::strata_delete decides when it is asked
            deletable: p.can_delete && !chosen && match file {
                Some(f) => f.selectable,
                None => p.engine == "strata" && shelf.is_some_and(|s| s.left || removes),
            },
            removes,
            kept,
            kept_short: kept_short.into(),
            fav: facts.fav,
            id,
            group: String::new(),
            group_note: String::new(),
        };
        (facts, row)
    };
    let mut out: Vec<(model_sort::Facts, PageRow)> = Vec::new();
    let ids: Vec<String> = p.files.iter().map(|f| ntpath::normcase(&f.file.path)).collect();
    // what the folder does not hold: every Strata launcher; the model in use when it lives elsewhere
    for s in p.shelf.iter().filter(|s| !ids.contains(&s.id) && (p.engine == "strata" || s.current)) {
        out.push(make(s.id.clone(), s.name.clone(), p.sizes.get(&s.id).copied().flatten(), &s.detail, Some(s), None));
    }
    for (f, id) in p.files.iter().zip(ids) {
        let shelf = shelf_of(&id);
        let (name, fact) = if p.engine == "basalt" {
            (agent_start_core::basalt_launch::pack_label(&f.name), String::new())
        } else {
            (f.name.clone(), crate::gguf_fact(&f.name).unwrap_or_default())
        };
        out.push(make(id, name, Some(f.file.size), &fact, shelf, Some(f)));
    }
    out.sort_by(|a, b| model_sort::compare(p.sort, &a.0, &b.0));
    let heads: Vec<String> = out.iter().map(|(f, _)| model_sort::group(p.sort, f)).collect();
    for (i, (_, row)) in out.iter_mut().enumerate() {
        if !heads[i].is_empty() && (i == 0 || heads[i - 1] != heads[i]) {
            let n = heads.iter().filter(|h| **h == heads[i]).count();
            row.group = heads[i].clone();
            row.group_note = format!("{n} model{}", if n == 1 { "" } else { "s" });
        }
    }
    out.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::model_files::ModelFile;
    use agent_start_core::pyjson::loads;

    const GIB: u64 = 1 << 30;

    fn file(id: u64, path: &str, gib: u64, selectable: bool) -> FolderRow {
        let name = ntpath::basename(path);
        FolderRow {
            id,
            file: ModelFile { path: path.into(), name: name.clone(), size: gib * GIB, mtime_ns: 1 },
            name,
            note: String::new(),
            size_text: String::new(),
            selectable,
        }
    }

    fn shelf(path: &str, name: &str, current: bool) -> ShelfRow {
        ShelfRow { id: ntpath::normcase(path), name: name.into(), detail: String::new(),
                   hint: String::new(), current, size_of: None, missing: false, left: true, drive: "E:".into(),
                   folded: Vec::new(), note: String::new(), ctx: Vec::new(), ctx_now: None,
                   vision_possible: false, vision_on: false, projector: String::new(),
                   sampling: None }
    }

    fn none_picked() -> &'static HashMap<String, Option<i64>> {
        static NONE: std::sync::OnceLock<HashMap<String, Option<i64>>> = std::sync::OnceLock::new();
        NONE.get_or_init(HashMap::new)
    }

    fn none_vision() -> &'static HashMap<String, bool> {
        static NONE: std::sync::OnceLock<HashMap<String, bool>> = std::sync::OnceLock::new();
        NONE.get_or_init(HashMap::new)
    }

    fn none_set() -> &'static HashMap<String, Values> {
        static NONE: std::sync::OnceLock<HashMap<String, Values>> = std::sync::OnceLock::new();
        NONE.get_or_init(HashMap::new)
    }

    #[test]
    fn a_delete_question_under_its_title() {
        assert_eq!(delete_body("Delete b.gguf (900 MB) for good? This cannot be undone."),
                   "b.gguf, 900 MB.\nThis cannot be undone.");
        let strata = "Delete 2 files for good? This frees 4.0 GB and cannot be undone.\n\nIn D:\\M:\n• a (4.0 GB)";
        assert_eq!(delete_body(strata),
                   "2 files. This frees 4.0 GB and cannot be undone.\n\nIn D:\\M:\n• a (4.0 GB)");
        assert_eq!(delete_body("Anything else?"), "Anything else?");
    }

    #[test]
    fn a_row_with_folded_launchers_and_its_context() {
        const K: i64 = 1024;
        let mut sh = [shelf(r"C:\L\run-a.bat", "a", true), shelf(r"C:\L\run-b.bat", "b", false)];
        for s in &mut sh {
            s.detail = ntpath::basename(&s.id);
            (s.ctx, s.ctx_now) = (vec![Some(512 * K), Some(1024 * K)], Some(1024 * K));
            s.hint = "1M context".into();
        }
        sh[0].folded = vec![r"c:\l\run-a-512k.bat".into()];
        sh[1].note = "repetition penalty 1.07".into();
        let sizes = HashMap::new();
        // a star given to a launcher that is folded now still counts, and one click takes it off
        let mut favs = vec![fav_key("strata", r"C:\L\run-a-512k.bat")];
        let r = rows(&page("strata", true, &sh, &[], &sizes, &favs));
        assert!(r[0].fav && !r[1].fav);
        toggle(&mut favs, &fav_keys("strata", &sh[0].id, Some(&sh[0])));
        assert!(favs.is_empty());
        assert_eq!((r[0].second.as_str(), r[1].second.as_str()), ("In use", "1M context"));
        assert_eq!((r[0].about.as_str(), r[1].about.as_str()), ("run-a.bat", "run-b.bat · repetition penalty 1.07"));
        assert_eq!((r[0].ctx.as_str(), r[0].apply.as_str()), ("1M", ""));
        // another context picked: the model in use is started again with it, any other one just uses it
        let picks: HashMap<_, _> = sh.iter().map(|s| (s.id.clone(), Some(512 * K))).collect();
        let p = PageIn { ctx_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) };
        let r = rows(&p);
        assert_eq!((r[0].ctx.as_str(), r[0].apply.as_str()), ("512K", "Restart"));
        assert_eq!((r[0].second.as_str(), r[1].second.as_str()), ("In use · 1M → 512K context", "1M → 512K context"));
        assert_eq!((r[0].second_open.as_str(), r[1].second_open.as_str()), ("In use · 1M → 512K context", ""));
        assert_eq!((r[1].ctx.as_str(), r[1].apply.as_str(), r[1].usable), ("512K", "", true));
        assert_eq!(rows(&PageIn { serving: false, ..p })[0].apply, "Save");
        assert_eq!((ctx_word("llama_cpp", None), ctx_word("basalt", None)), ("Auto".into(), "Default".into()));
        // a sampling value alone asks for the same button, until it is the one in place
        let mut set = Values::default();
        set[4] = Some(1.07);
        sh[0].sampling = Some(crate::picker_ctl::Sampling { file: set, now: set, keys: vec![4], card: None });
        let word = |v: Option<f64>| {
            let mut w = Values::default();
            w[4] = v;
            HashMap::from([(sh[0].id.clone(), w)])
        };
        for (v, want) in [(Some(1.1), "Restart"), (None, "Restart"), (Some(1.07), "")] {
            let picks = word(v);
            let r = rows(&PageIn { word_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) });
            assert_eq!((r[0].apply.as_str(), r[0].tunable, r[1].tunable), (want, true, false), "{v:?}");
            let said = if want.is_empty() { "In use" } else { "In use · Tuning changed" };
            assert_eq!(r[0].second, said, "what starts next");
            let said = v.map_or("run-a.bat".into(), |v| format!("run-a.bat · repetition penalty {v}"));
            assert_eq!(r[0].about, said);
        }
        sh[0].missing = true;
        assert_eq!(rows(&PageIn { ctx_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) })[0].apply, "");
    }

    #[test]
    fn basalt_context_pick_offers_restart_or_save() {
        let cfg = loads(r#"{"backend":"basalt","launch_cmd":["D:\\b\\bin\\basalt.exe","serve","D:\\M\\a.basalt","--max-context","262144"]}"#)
            .unwrap();
        let shelf = crate::picker_ctl::test_basalt::shelf(&cfg);
        let id = shelf.iter().find(|r| r.current).unwrap().id.clone();
        let picks = HashMap::from([(id, Some(131072))]);
        let sizes = HashMap::new();
        let p = PageIn { ..page("basalt", true, &shelf, &[], &sizes, &[]) };
        assert_eq!(rows(&p)[0].ctx, "256K");
        let p = PageIn { ctx_picks: &picks, ..page("basalt", true, &shelf, &[], &sizes, &[]) };
        assert_eq!(rows(&p)[0].apply, "Restart");
        let p = PageIn { serving: false, ctx_picks: &picks, ..page("basalt", true, &shelf, &[], &sizes, &[]) };
        assert_eq!(rows(&p)[0].apply, "Save");
    }

    #[test]
    fn pictures_pick_offers_restart_or_save_and_unsupported_rows_have_no_toggle() {
        let mut sh = [shelf(r"C:\\L\\run-a.bat", "a", true), shelf(r"C:\\L\\run-b.bat", "b", false)];
        sh[0].vision_possible = true;
        sh[0].vision_on = false;
        sh[0].projector = "mmproj-a.gguf".into();
        let picks: HashMap<String, bool> = HashMap::from([(sh[0].id.clone(), true)]);
        let sizes = HashMap::new();
        let p = PageIn { vision_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) };
        let r = rows(&p);
        assert!(r[0].vision && r[0].vision_on, "the picked state is shown");
        assert_eq!(r[0].apply, "Restart");
        assert!(r[0].second.starts_with("In use · Pictures off → on") && !r[1].second.contains("Pictures"),
                "said with the strip folded too: {}", r[0].second);
        assert_eq!((r[0].projector.as_str(), r[1].projector.as_str()), ("mmproj-a.gguf", ""), "the file is named");
        assert!(!r[1].vision, "no projector, no pictures control");
        let p = PageIn { serving: false, vision_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) };
        assert_eq!(rows(&p)[0].apply, "Save");
        sh[0].vision_on = true;
        let p = PageIn { vision_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) };
        assert_eq!(rows(&p)[0].apply, "", "the picked state is in place");
        assert!(!rows(&p)[0].second.contains("Pictures"));
    }

    fn page<'a>(engine: &'a str, active: bool, shelf: &'a [ShelfRow], files: &'a [FolderRow],
                sizes: &'a HashMap<String, Option<u64>>, favs: &'a [String]) -> PageIn<'a> {
        PageIn { engine, active, serving: true, enabled: true, shelf, files, can_delete: true, sizes, favs,
                 sort: SortBy::Name, speeds: &[], ctx_picks: none_picked(), vision_picks: none_vision(),
                 word_picks: none_set(), fit: None, on_ssd: "", restarting: false }
    }

    #[test]
    fn basalt_packs_have_sizes_and_the_selected_one_is_never_deletable() {
        let (a, b) = (r"D:\m\A.basalt", r"D:\m\B.basalt");
        let sh = [shelf(a, "A", true), shelf(b, "B", false)];
        let fs = [file(1, a, 58, true), file(2, b, 40, true)];
        let none = HashMap::new();
        let r = rows(&page("basalt", true, &sh, &fs, &none, &[]));
        assert_eq!((r[0].name.as_str(), r[0].second.as_str()), ("A", "In use · 58.0 GB"));
        assert!(r[0].current && !r[0].usable && !r[0].deletable);
        assert!(!r[1].current && r[1].usable && r[1].deletable && r[1].second == "40.0 GB");
        // parked behind another engine: last used, can be switched to, still not deletable
        let r = rows(&page("basalt", false, &sh, &fs, &none, &[]));
        assert_eq!(r[0].second, "Last used · 58.0 GB");
        assert!(!r[0].current && r[0].usable && !r[0].deletable);
        assert_eq!(r[0].kept, "Basalt starts this one next, so it can't be deleted. Use another Basalt model first.");
        assert!(r[1].deletable && r[1].kept.is_empty(), "nothing to explain");
        // a pack some running Basalt has open
        let fs = [file(1, a, 58, true), file(2, b, 40, false)];
        let r = rows(&page("basalt", true, &sh, &fs, &none, &[]));
        assert!(!r[1].deletable && r[1].second.starts_with("In use"));
        assert_eq!(r[1].kept, "In use now, so it can't be deleted.");
        // nothing while a question or a delete is open, or the engine starts
        let mut p = page("basalt", true, &sh, &fs, &none, &[]);
        (p.can_delete, p.enabled) = (false, false);
        assert!(rows(&p).iter().all(|r| !r.deletable && !r.usable));
    }

    #[test]
    fn the_list_under_its_headings() {
        let mut sh = [shelf(r"c:\l\run-a-q4_k_m.bat", "a", false), shelf(r"c:\l\run-b-q8_0.bat", "b", false)];
        for s in &mut sh {
            s.detail = ntpath::basename(&s.id);
        }
        sh[1].drive = "C:".into();
        let sizes = HashMap::from([(sh[0].id.clone(), Some(40 * GIB)), (sh[1].id.clone(), Some(20 * GIB))]);
        let speeds = [("B".to_string(), 91.6)];
        let seen = |sort| -> Vec<String> {
            let p = PageIn { sort, speeds: &speeds, ..page("strata", true, &sh, &[], &sizes, &[]) };
            let head = |r: &PageRow| {
                if r.group.is_empty() { String::new() } else { format!("[{}, {}] ", r.group, r.group_note) }
            };
            rows(&p).into_iter().map(|r| format!("{}{} {}", head(&r), r.name, r.second)).collect()
        };
        assert_eq!(seen(SortBy::Name), ["a 40.0 GB", "b 20.0 GB"]);
        assert_eq!(seen(SortBy::Size), ["[30 to 60 GB, 1 model] a 40.0 GB", "[10 to 30 GB, 1 model] b 20.0 GB"]);
        assert_eq!(seen(SortBy::Speed), ["[50 to 100 tok/s, 1 model] b 20.0 GB · 92 tok/s",
                                         "[No speed yet, 1 model] a 40.0 GB"]);
        assert_eq!(seen(SortBy::Quant), ["[8-bit, 1 model] b 20.0 GB", "[4-bit, 1 model] a 40.0 GB"]);
        let drives = |favs: &[String], sh: &[ShelfRow]| -> Vec<String> {
            let p = PageIn { sort: SortBy::Drive, ..page("strata", true, sh, &[], &sizes, favs) };
            rows(&p).into_iter().map(|r| format!("{} {} {}", r.group, r.group_note, r.second)).collect()
        };
        let mut same = sh.clone();
        same[1].drive = "E:".into();
        assert_eq!(drives(&[], &same), ["E: drive 2 models 40.0 GB", "  20.0 GB"]);
        assert_eq!(drives(&[fav_key("strata", &same[1].id)], &same),
                   ["Favourites 1 model 20.0 GB · E: drive", "E: drive 1 model 40.0 GB"]);
    }

    #[test]
    fn strata_launchers_show_their_size_and_the_selected_one_is_never_deletable() {
        let mut sh = [shelf(r"C:\L\run-a.bat", "Qwen", true), shelf(r"C:\L\run-b.bat", "Swift", false)];
        sh[0].detail = "run-a.bat".into();
        let sizes = HashMap::from([(sh[0].id.clone(), Some(34 * GIB)), (sh[1].id.clone(), None)]);
        let r = rows(&page("strata", true, &sh, &[], &sizes, &[]));
        assert_eq!((r[0].second.as_str(), r[0].second_open.as_str()), ("In use · 34.0 GB", "In use"));
        assert_eq!(r[1].second, "", "a size that cannot be read is not guessed");
        assert!(!r[0].deletable && r[1].deletable);
        // parked behind another engine it stays just the same
        assert!(!rows(&page("strata", false, &sh, &[], &sizes, &[]))[0].deletable);
        // one file gone: cannot be used, the rest may still go; all gone: the launcher itself may
        sh[1].missing = true;
        let r = rows(&page("strata", true, &sh, &[], &sizes, &[]));
        assert_eq!((r[1].second.as_str(), r[1].warn.as_str(), r[1].missing), ("", "Model files missing", true));
        assert!(!r[1].usable && r[1].deletable && !r[1].removes);
        sh[1].left = false;
        let r = rows(&page("strata", true, &sh, &[], &sizes, &[]));
        assert!(r[1].deletable && r[1].removes && !r[0].removes);
        // not the one Strata starts next
        (sh[0].current, sh[1].current) = (false, true);
        let r = rows(&page("strata", false, &sh, &[], &sizes, &[]));
        assert!(!r[1].deletable && r[1].removes && r[1].kept_short == "Starts next", "{:?}", r[1]);
        (sh[0].current, sh[1].current) = (true, false);
        // a question is up already, or a switch is on its way
        sh[1].left = true;
        assert!(!rows(&PageIn { can_delete: false, ..page("strata", true, &sh, &[], &sizes, &[]) })[1].deletable);
    }

    #[test]
    fn llama_files_favourites_first_and_a_model_kept_elsewhere() {
        let (a, b, v) = (r"C:\m\a-Q4_K_M.gguf", r"C:\m\b.gguf", r"C:\m\mmproj-a.gguf");
        let sh = [shelf(r"D:\else\c.gguf", "c", true), shelf(a, "a", false), shelf(b, "b", false)];
        let fs = [file(1, a, 5, true), file(2, b, 6, true), file(3, v, 1, true)];
        let sizes = HashMap::new();
        let favs = [fav_key("llama_cpp", r"C:\M\B.gguf"), fav_key("basalt", a)];
        let r = rows(&page("llama_cpp", true, &sh, &fs, &sizes, &favs));
        let names: Vec<&str> = r.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["b.gguf", "a-Q4_K_M.gguf", "c", "mmproj-a.gguf"], "the other engine's star does not count");
        assert!(r[0].fav && r[2].current && !r[2].deletable, "a file outside the folder is never deletable");
        assert_eq!((r[1].second.as_str(), r[1].about.as_str()), ("5.0 GB", "4-bit (Q4_K_M)"));
        assert!(!r[3].usable && r[3].deletable, "a vision add-on is not started by itself");
        // the .gguf llama.cpp is set to start, with another engine in use
        let sh = [shelf(a, "a", true)];
        let r = rows(&page("llama_cpp", false, &sh, &fs[..2], &sizes, &[]));
        assert!(!r[0].deletable && r[1].deletable);
    }

    #[test]
    fn the_model_in_use_says_what_is_on_the_ssd_and_a_checked_row_its_answer() {
        let mut sh = [shelf(r"C:\L\run-a.bat", "a", true), shelf(r"C:\L\run-b.bat", "b", false)];
        for s in &mut sh {
            (s.ctx, s.ctx_now) = (vec![Some(262144)], Some(262144));
        }
        let sizes: HashMap<_, _> = sh.iter().map(|s| (s.id.clone(), Some(40 * GIB))).collect();
        let base = || page("strata", true, &sh, &[], &sizes, &[]);
        let fit = Some((sh[1].id.as_str(), "Fits in memory, 14:32".to_string()));
        let r = rows(&PageIn { on_ssd: "9.9 GB on the SSD", fit: fit.clone(), ..base() });
        assert_eq!((r[0].second.as_str(), r[0].warn.as_str(), r[0].in_use), ("In use", "9.9 GB on the SSD", true));
        assert_eq!((r[1].second.as_str(), r[1].warn.as_str()), ("40.0 GB · Fits in memory, 14:32", ""));
        assert_eq!(r[1].second_open, "40.0 GB");
        // a change that waits comes before what the run has now, and a restart before both
        let picks = HashMap::from([(sh[0].id.clone(), Some(131072))]);
        let p = PageIn { on_ssd: "9.9 GB on the SSD", ctx_picks: &picks, ..base() };
        assert_eq!((rows(&p)[0].second.as_str(), rows(&p)[0].warn.as_str()), ("In use · 256K → 128K context", ""));
        let r = rows(&PageIn { restarting: true, ..p });
        assert_eq!((r[0].second.as_str(), r[0].warn.as_str(), r[0].in_use), ("", "Restarting", false));
        // off: an answer about it shows on its row too
        let own = Some((sh[0].id.as_str(), "Won't start, 14:32".to_string()));
        assert_eq!(rows(&PageIn { fit: own.clone(), ..base() })[0].second, "In use · 40.0 GB");
        assert_eq!(rows(&PageIn { fit: own, serving: false, ..base() })[0].second,
                   "Selected · 40.0 GB · Won't start, 14:32");
        // launchers only their file names tell apart keep them on the row
        let mut twins = sh.clone();
        twins[1].hint = "run-b.bat".into();
        assert_eq!(rows(&page("strata", true, &twins, &[], &sizes, &[]))[1].second, "40.0 GB · 256K context · run-b.bat");
        let s = Shown { verdict: "Won't start".into(), left: "Needs 5.4 GB".into(), right: "4.0 GB free".into(),
                        note: "1.4 GB of VRAM is missing.\nClose apps.".into(),
                        details: vec![("Source".into(), "2 runs here".into())], ..Shown::default() };
        assert_eq!(said(&s, "a"), "a: Won't start. Needs 5.4 GB. 4.0 GB free. 1.4 GB of VRAM is missing. Close apps. \
                                   Source 2 runs here");
        let shown = |tone, on_ssd| Shown { tone, on_ssd, ..Shown::default() };
        assert_eq!(on_ssd(Some(&shown(1, Some(9.88)))), "9.9 GB on the SSD");
        assert_eq!(on_ssd(Some(&shown(1, None))), "Part on the SSD");
        assert_eq!((on_ssd(Some(&shown(0, Some(0.0)))), on_ssd(Some(&shown(3, None))), on_ssd(None)),
                   (String::new(), String::new(), String::new()), "not known: no claim");
    }

    #[test]
    fn favourites_are_kept_in_state() {
        let mut f = favourites_of(&loads(r#"{"favourite_models": ["basalt|d:\\m\\a.basalt", 3]}"#).unwrap());
        assert_eq!(f, [r"basalt|d:\m\a.basalt"]);
        toggle(&mut f, &["strata|x".into()]);
        toggle(&mut f, &[r"basalt|d:\m\a.basalt".into()]);
        assert_eq!(f, ["strata|x"]);
        assert_eq!(to_state(&f), PyValue::List(vec![PyValue::Str("strata|x".into())]));
        assert!(favourites_of(&loads(r#"{"favourite_models": "x"}"#).unwrap()).is_empty());
    }
}
