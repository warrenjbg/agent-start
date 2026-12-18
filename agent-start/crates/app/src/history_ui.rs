//! The History view: the usage history (read from memory) for one range and one model or all of them, put into the
//! window's HistoryData. The figures are core::history_view's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_start_core::history_view::{self as hv, More};
use agent_start_core::ui_text;
use agent_start_core::usage_history::History;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::engine_ctl::EngineCtl;
use crate::{AppWindow, HistDay, HistFact, HistModel, HistoryData, strings};

/// The models the menu offers, the most used first. It has to fit the window; a model after these is reached from a
/// day's page.
const MENU_MODELS: usize = 12;
/// A model's name in the menu and on its button, beside its tokens.
const NAME_CHARS: usize = 26;

/// What the view shows: the range (0 7 days, 1 30 days, 2 all) and the model (None: all of them).
pub struct Pick {
    range: Cell<usize>,
    model: RefCell<Option<String>>,
}

impl Default for Pick {
    fn default() -> Self {
        Self { range: Cell::new(1), model: RefCell::new(None) } // 30 days, as Python opens it
    }
}

/// A long name with its middle left out: its end often is what tells two models apart.
fn mid(name: &str, max: usize) -> String {
    let c: Vec<char> = name.chars().collect();
    if c.len() <= max {
        return name.to_string();
    }
    let end = (max - 1) / 2;
    let part = |c: &[char]| c.iter().collect::<String>();
    format!("{}…{}", part(&c[..max - 1 - end]), part(&c[c.len() - end..]))
}

/// The menu's models with their tokens out, most requests first; the one shown is always among them.
fn offered(hist: &History, today: &str, shown: Option<&str>) -> Vec<(String, f64)> {
    let mut all: Vec<(String, f64)> =
        hist.totals(None, today).models.into_iter().map(|(m, r)| (m, r.generated_tokens)).collect();
    if let Some(i) = all.iter().position(|m| Some(m.0.as_str()) == shown).filter(|i| *i >= MENU_MODELS) {
        all.swap(i, MENU_MODELS - 1);
    }
    all.truncate(MENU_MODELS);
    all
}

fn energy(wh: &str, more: &More) -> String {
    match (wh == hv::DASH, more.energy_time == hv::DASH) {
        (true, _) => hv::DASH.into(),
        (_, true) => format!("{wh} Wh"),
        _ => format!("{wh} Wh over {}", more.energy_time),
    }
}

/// A day page's note under its energy figures. `time`: how long they were measured over.
pub(crate) fn energy_note(time: &str) -> String {
    let over =
        if time == hv::DASH { "while the engine served".into() } else { format!("over the {time} the engine served") };
    format!("GPU energy is what the whole graphics card used {over} that day, not over 24 hours. Tokens per Wh counts \
             the energy used while a reply ran.")
}

/// The totals, the speeds, the chart, and one row per day with its models and figures for its own page.
pub fn draw(ui: &AppWindow, pick: &Pick, ctl: &EngineCtl) {
    let w = ui.global::<HistoryData>();
    let today = agent_start_system::usage_file::today();
    let empty = History::default();
    let all = ctl.usage.as_ref().map_or(&empty, |u| &u.hist);
    let mut model = pick.model.borrow_mut();
    if model.as_ref().is_some_and(|m| !all.days.values().any(|d| d.contains_key(m))) {
        *model = None; // its last day left the history
    }
    let menu = offered(all, &today, model.as_deref());
    let at = model.as_ref().and_then(|m| menu.iter().position(|x| x.0 == *m)).map_or(0, |i| i + 1);
    let names = std::iter::once("All models".to_string()).chain(menu.iter().map(|m| mid(&m.0, NAME_CHARS)));
    let notes = std::iter::once(String::new()).chain(menu.iter().map(|m| format!("{} out", ui_text::count(m.1))));
    w.set_model_notes(strings(notes.collect()));
    w.set_model_names(strings(names.collect()));
    w.set_model_at(at as i32);
    w.set_model(model.clone().unwrap_or_default().into());
    let one = model.as_ref().map(|m| all.only(m));
    let hist = one.as_ref().unwrap_or(all);

    let range = pick.range.get().min(2);
    let v = hv::window_view(hist, hv::RANGES[range], &today);
    let top = v.bars.iter().map(|b| b.1).fold(0.0f64, f64::max);
    let bars: Vec<f32> = v.bars.iter().map(|b| if top > 0.0 { (b.1 / top) as f32 } else { 0.0 }).collect();
    w.set_range_index(range as i32);
    w.set_bars(ModelRc::new(VecModel::from(bars)));
    w.set_axis(strings(v.axis.to_vec()));
    w.set_captions(strings(hv::window_captions(&v, &today)));
    // cells: Requests, Tokens in, Tokens out, Tok/s, Served, GPU Wh, Tok/Wh (history_view::COLUMNS after "Day")
    let tps = |c: &str| if c == hv::DASH { c.to_string() } else { format!("{c} tok/s") };
    w.set_total_out(v.total[2].clone().into());
    w.set_total_requests(v.total[0].clone().into());
    w.set_total_served(v.total[4].clone().into());
    w.set_total_speed(tps(&v.total[3]).into());
    w.set_total_read(v.total_more.read.clone().into());
    w.set_total_first(v.total_more.first.clone().into());
    w.set_total_energy(energy(&v.total[5], &v.total_more).into());
    let mut days: Vec<HistDay> = Vec::new();
    let mut models: Vec<HistModel> = Vec::new();
    let mut day_out = 0.0f64;
    let flush = |days: &mut Vec<HistDay>, models: &mut Vec<HistModel>| {
        if let Some(d) = days.last_mut() {
            d.models = ModelRc::new(VecModel::from(std::mem::take(models)));
        }
    };
    for r in v.rows {
        let c = &r.cells;
        if r.is_day {
            flush(&mut days, &mut models);
            day_out = r.out_tokens;
            let fact = |label: &str, value: String| HistFact { label: label.into(), value: value.into() };
            let has_energy = c[5] != hv::DASH;
            // the Details fold: what the totals do not already say
            let facts = vec![
                fact("Tokens in", c[1].clone()),
                fact("GPU energy", energy(&c[5], &r.more)),
                fact("Tokens per Wh", c[6].clone()),
            ];
            let speed = if c[3] == hv::DASH { String::new() } else { format!(" · {}", tps(&c[3])) };
            // the note only where the day has energy figures for it to explain
            let note = if has_energy { energy_note(&r.more.energy_time).into() } else { SharedString::new() };
            days.push(HistDay {
                label: r.label.into(),
                line: format!("{} requests{speed}", c[0]).into(),
                out: c[2].clone().into(),
                requests: c[0].clone().into(),
                served: c[4].clone().into(),
                speed: tps(&c[3]).into(),
                read: r.more.read.into(),
                first: r.more.first.into(),
                facts: ModelRc::new(VecModel::from(facts)),
                note,
                models: ModelRc::default(),
            });
        } else {
            let share = if day_out > 0.0 { (r.out_tokens / day_out).clamp(0.0, 1.0) as f32 } else { 0.0 };
            let speed = if c[3] == hv::DASH { String::new() } else { tps(&c[3]) };
            models.push(HistModel { label: r.label.into(), out: c[2].clone().into(), speed: speed.into(), share });
        }
    }
    flush(&mut days, &mut models);
    if w.get_open_day() >= days.len() as i32 {
        w.set_open_day(-1);
    }
    w.set_days(ModelRc::new(VecModel::from(days)));
    w.set_table_note(v.table_note.into());
}

pub fn setup(ui: &AppWindow, pick: &Rc<Pick>, ctl: &Rc<RefCell<EngineCtl>>) {
    let w = ui.global::<HistoryData>();
    let (ww, p, c) = (ui.as_weak(), pick.clone(), ctl.clone());
    w.on_pick_range(move |i| {
        p.range.set(i.clamp(0, 2) as usize);
        if let Some(ui) = ww.upgrade() {
            draw(&ui, &p, &c.borrow());
        }
    });
    // from the menu, as it was drawn: 0 is "All models"
    let (ww, p, c) = (ui.as_weak(), pick.clone(), ctl.clone());
    w.on_pick_model(move |i| {
        let Some(ui) = ww.upgrade() else { return };
        let ctl = c.borrow();
        let today = agent_start_system::usage_file::today();
        let menu = ctl.usage.as_ref().map(|u| offered(&u.hist, &today, p.model.borrow().as_deref()));
        let picked = usize::try_from(i - 1).ok().and_then(|i| Some(menu?.get(i)?.0.clone()));
        *p.model.borrow_mut() = picked;
        draw(&ui, &p, &ctl);
    });
    // from a day's page: that model's own history, as the list
    let (ww, p, c) = (ui.as_weak(), pick.clone(), ctl.clone());
    w.on_open_model(move |name| {
        let Some(ui) = ww.upgrade() else { return };
        *p.model.borrow_mut() = Some(name.to_string());
        ui.global::<HistoryData>().set_open_day(-1);
        draw(&ui, &p, &c.borrow());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::usage_history::Row;

    #[test]
    fn the_menu_has_the_most_used_models_and_always_the_one_shown() {
        let today = "2026-12-19";
        let mut h = History::default();
        for i in 0..20 {
            let r = Row { requests: f64::from(100 - i), generated_tokens: 5.0, ..Row::default() };
            h.days.entry(today.into()).or_default().insert(format!("m{i:02}"), r);
        }
        let names = |shown| offered(&h, today, shown).into_iter().map(|m| m.0).collect::<Vec<_>>();
        assert_eq!((names(None).len(), names(None)[0].as_str()), (MENU_MODELS, "m00"));
        assert_eq!(names(Some("m03")), names(None));
        let n = names(Some("m17"));
        assert!(n.len() == MENU_MODELS && n.last().unwrap() == "m17", "{n:?}");
    }

    #[test]
    fn a_long_name_keeps_both_ends() {
        assert_eq!(mid("gemma-3-12b-it", NAME_CHARS), "gemma-3-12b-it");
        let m = mid("Qwen3.8-Flash-Next-UD-IQ3_XXS-special", NAME_CHARS);
        assert!(m.chars().count() == NAME_CHARS && m.starts_with("Qwen3.8") && m.ends_with("-special"), "{m}");
    }

    #[test]
    fn energy_says_what_time_it_is_for() {
        let m = |t: &str| More { read: String::new(), first: String::new(), energy_time: t.into() };
        assert_eq!(energy("31.2", &m("2h 10m")), "31.2 Wh over 2h 10m");
        assert_eq!((energy("31.2", &m(hv::DASH)), energy(hv::DASH, &m("2h"))), ("31.2 Wh".into(), hv::DASH.into()));
        assert!(energy_note("2h 10m").contains("over the 2h 10m the engine served that day, not over 24 hours"));
    }
}
