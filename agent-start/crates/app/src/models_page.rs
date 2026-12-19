//! The Models page's rows, decided here without a window: one engine's models (the tab), each with its state, size
//! and what it can do. The models come from the picker's own list (picker_ctl::shelf) and, for llama.cpp and Basalt,
//! from the folder view (core::folder_flow), which alone decides what may be deleted. Favourites are kept in
//! state.json ([`FAVOURITES_KEY`]) by engine and file, and are listed first; the rest is in the order picked
//! ([`SORT_KEY`], core::model_sort), under its headings.

use std::collections::HashMap;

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
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageRow {
    /// the model's normcased path (a launcher's, for Strata)
    pub id: String,
    pub name: String,
    /// "In use · 17.3 GB · 4-bit (Q4_K_M)"
    pub second: String,
    pub hint: String,
    pub current: bool,
    pub usable: bool,
    pub deletable: bool,
    /// why it has no delete, when that is not plain to see ("": nothing to say)
    pub kept: String,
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

/// A delete question (core's) under its title "Are you sure you want to delete …?": without asking a second time.
pub fn delete_body(question: &str) -> String {
    match question.strip_prefix("Delete ").and_then(|q| q.split_once(" for good? ")) {
        Some((what, rest)) => format!("{what}. {rest}"),
        None => question.to_string(),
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
        let fact = match p.sort {
            SortBy::Name | SortBy::Size => fact.to_string(),
            SortBy::Quant | SortBy::Drive if !facts.fav => fact.to_string(),
            SortBy::Speed if facts.speed.is_none() && !facts.fav => fact.to_string(),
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
        let kept = if state == "In use" {
            "In use now, so it can't be deleted.".to_string()
        } else if chosen && shelf.is_some_and(|s| s.left) {
            format!("{engine} starts this one next, so it can't be deleted. Use another {engine} model first.")
        } else {
            String::new()
        };
        let missing = if shelf.is_some_and(|s| s.missing) { "Model files missing" } else { "" };
        // the sampling values it starts with say more than its file name
        // (with those set in the list and not used yet: what Use starts)
        let note = match p.word_picks.get(&id) {
            Some(w) => strata_sampling::summary(w),
            None => shelf.map(|s| s.note.clone()).unwrap_or_default(),
        };
        let fact = if !note.is_empty() && shelf.is_some_and(|s| s.detail == fact) { String::new() } else { fact };
        // pictures picked and not used yet: said here, since the switch is folded away with the strip
        let vision_now = shelf.and_then(|s| s.vision_possible.then_some(s.vision_on));
        let vision_on = vision_now.map(|now| p.vision_picks.get(&id).copied().unwrap_or(now));
        let pictures = match vision_now.zip(vision_on) {
            Some((false, true)) => "Pictures off → on",
            Some((true, false)) => "Pictures on → off",
            _ => "",
        };
        let parts = [state, missing, pictures, &size, &fact, &note];
        let second = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let now = shelf.filter(|s| !s.ctx.is_empty()).map(|s| s.ctx_now);
        let picked = now.map(|n| p.ctx_picks.get(&id).copied().unwrap_or(n));
        let there = !shelf.is_some_and(|s| s.missing);
        let set = shelf.and_then(|s| s.sampling.as_ref());
        let words = set.zip(p.word_picks.get(&id)).is_some_and(|(s, w)| s.now != *w);
        let changed = now != picked || words || !pictures.is_empty();
        let apply = match (chosen && p.active && p.enabled && there && changed, p.serving) {
            (false, _) => "",
            (true, true) => "Restart",
            (true, false) => "Save",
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
            // a context picked and not used yet: from what to what
            hint: match now.zip(picked).filter(|(n, to)| n != to) {
                Some((n, to)) => format!("{} → {} context", ctx_word(p.engine, n), ctx_word(p.engine, to)),
                None => shelf.map(|s| s.hint.clone()).unwrap_or_default(),
            },
            current: chosen && p.active,
            usable: p.enabled && shelf.is_some_and(|s| !s.missing) && !(chosen && p.active),
            // the model an engine is set to start stays, parked or not (for a pack delete_pack refuses it too)
            // a Strata launcher with model files: core::strata_delete decides when it is asked
            deletable: p.can_delete && !chosen && match file {
                Some(f) => f.selectable,
                None => p.engine == "strata" && shelf.is_some_and(|s| s.left),
            },
            kept,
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
                   "b.gguf (900 MB). This cannot be undone.");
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
        assert_eq!((r[0].second.as_str(), r[1].second.as_str()), ("In use · run-a.bat", "repetition penalty 1.07"));
        assert_eq!((r[0].ctx.as_str(), r[0].apply.as_str(), r[0].hint.as_str()), ("1M", "", "1M context"));
        // another context picked: the model in use is started again with it, any other one just uses it
        let picks: HashMap<_, _> = sh.iter().map(|s| (s.id.clone(), Some(512 * K))).collect();
        let p = PageIn { ctx_picks: &picks, ..page("strata", true, &sh, &[], &sizes, &[]) };
        let r = rows(&p);
        assert_eq!((r[0].ctx.as_str(), r[0].apply.as_str()), ("512K", "Restart"));
        assert_eq!((r[0].hint.as_str(), r[1].hint.as_str()), ("1M → 512K context", "1M → 512K context"));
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
            let said = v.map_or("In use · run-a.bat".into(), |v| format!("In use · repetition penalty {v}"));
            assert_eq!(r[0].second, said, "what starts next");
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
                 word_picks: none_set() }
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
        assert_eq!(seen(SortBy::Name), ["a 40.0 GB · run-a-q4_k_m.bat", "b 20.0 GB · run-b-q8_0.bat"]);
        assert_eq!(seen(SortBy::Size), ["[30 to 60 GB, 1 model] a 40.0 GB · run-a-q4_k_m.bat",
                                        "[10 to 30 GB, 1 model] b 20.0 GB · run-b-q8_0.bat"]);
        assert_eq!(seen(SortBy::Speed), ["[50 to 100 tok/s, 1 model] b 20.0 GB · 92 tok/s",
                                         "[No speed yet, 1 model] a 40.0 GB · run-a-q4_k_m.bat"]);
        assert_eq!(seen(SortBy::Quant), ["[8-bit, 1 model] b 20.0 GB · run-b-q8_0.bat",
                                         "[4-bit, 1 model] a 40.0 GB · run-a-q4_k_m.bat"]);
        let drives = |favs: &[String], sh: &[ShelfRow]| -> Vec<String> {
            let p = PageIn { sort: SortBy::Drive, ..page("strata", true, sh, &[], &sizes, favs) };
            rows(&p).into_iter().map(|r| format!("{} {} {}", r.group, r.group_note, r.second)).collect()
        };
        let mut same = sh.clone();
        same[1].drive = "E:".into();
        assert_eq!(drives(&[], &same), ["E: drive 2 models 40.0 GB · run-a-q4_k_m.bat", "  20.0 GB · run-b-q8_0.bat"]);
        assert_eq!(drives(&[fav_key("strata", &same[1].id)], &same),
                   ["Favourites 1 model 20.0 GB · E: drive", "E: drive 1 model 40.0 GB · run-a-q4_k_m.bat"]);
    }

    #[test]
    fn strata_launchers_show_their_size_and_the_selected_one_is_never_deletable() {
        let mut sh = [shelf(r"C:\L\run-a.bat", "Qwen", true), shelf(r"C:\L\run-b.bat", "Swift", false)];
        sh[0].detail = "run-a.bat".into();
        let sizes = HashMap::from([(sh[0].id.clone(), Some(34 * GIB)), (sh[1].id.clone(), None)]);
        let r = rows(&page("strata", true, &sh, &[], &sizes, &[]));
        assert_eq!(r[0].second, "In use · 34.0 GB · run-a.bat");
        assert_eq!(r[1].second, "", "a size that cannot be read is not guessed");
        assert!(!r[0].deletable && r[1].deletable);
        // parked behind another engine it stays just the same
        assert!(!rows(&page("strata", false, &sh, &[], &sizes, &[]))[0].deletable);
        // one file gone: cannot be used, the rest may still go; all gone: nothing left to delete
        sh[1].missing = true;
        let r = rows(&page("strata", true, &sh, &[], &sizes, &[]));
        assert_eq!(r[1].second, "Model files missing");
        assert!(!r[1].usable && r[1].deletable);
        sh[1].left = false;
        assert!(!rows(&page("strata", true, &sh, &[], &sizes, &[]))[1].deletable);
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
        assert_eq!(r[1].second, "5.0 GB · 4-bit (Q4_K_M)");
        assert!(!r[3].usable && r[3].deletable, "a vision add-on is not started by itself");
        // the .gguf llama.cpp is set to start, with another engine in use
        let sh = [shelf(a, "a", true)];
        let r = rows(&page("llama_cpp", false, &sh, &fs[..2], &sizes, &[]));
        assert!(!r[0].deletable && r[1].deletable);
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
