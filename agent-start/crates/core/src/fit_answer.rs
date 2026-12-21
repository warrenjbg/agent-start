//! One shape for every engine's "Check fit" answer, and its words on the Models page. Pure. The engines' own rules
//! fill it in (basalt_plan, basalt_log, strata_est, fit_badge); this module only says it the same way for each, and
//! always says where the answer comes from. What is not known is left out or said to be not known, never guessed.
//!
//! The row shows a headline that says where the model goes, a figure on each side of it and a bar; the reason (if
//! there is one) opens under it, and everything else is in Details.
//!
//! Sizes are GiB, shown as "GB" like everywhere else in the app.

pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// How fast a past start replied that had about as much of the model on the SSD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Speed {
    pub tps: f64,
    /// GiB that start was short of RAM
    pub missing: f64,
    pub on: Option<Day>,
}

/// A past start says how fast this one will be only when it missed as much RAM, give or take this many GiB.
pub const SPEED_WITHIN_GIB: f64 = 1.0;
/// Shorter replies say little about the speed.
pub const SPEED_TOKENS: u64 = 100;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// everything on the card
    Vram,
    /// it loads, with part of the model in RAM, and the RAM free now is enough
    Ram,
    /// as Ram, but by a thin margin, or what a start takes beside the model was never measured
    Maybe,
    /// this many GiB of RAM are missing for a full load; how the engine makes do is its own affair
    Short(f64),
    /// as Short, and a past start with about as much missing had this speed
    ShortAt(f64, Speed),
    /// it starts, and leaves on the SSD exactly what the RAM has no room for
    Ssd,
    /// as Ssd, and a past start with about as much there had this speed
    SsdAt(Speed),
    /// it reads from the SSD because its launcher says so
    SsdSet,
    /// the engine would refuse to start
    No,
    Unknown,
}

/// The tone of a headline that knows nothing.
pub const QUIET: i32 = 3;

impl Verdict {
    /// The headline: where the model goes. `basalt`: Basalt's planner says how much RAM is missing, not what Basalt
    /// does about it.
    pub fn label(&self, basalt: bool) -> &'static str {
        match self {
            Verdict::Vram => "Fits in VRAM",
            Verdict::Ram => "Fits in memory",
            Verdict::Maybe => "Might not all fit",
            Verdict::Short(_) | Verdict::ShortAt(..) if basalt => "Short of RAM",
            Verdict::Short(_) | Verdict::ShortAt(..) | Verdict::Ssd | Verdict::SsdAt(_) | Verdict::SsdSet => {
                "Part on the SSD"
            }
            Verdict::No => "Won't start",
            Verdict::Unknown => "Can't tell",
        }
    }

    /// 0 plain, 1 warn, 2 error, 3 quiet.
    pub fn tone(&self) -> i32 {
        match self {
            Verdict::Vram | Verdict::Ram => 0,
            Verdict::No => 2,
            Verdict::Unknown => QUIET,
            _ => 1,
        }
    }

    /// The same verdict with the speed of a past start.
    pub fn at(self, speed: Option<Speed>) -> Self {
        match (self, speed) {
            (Verdict::Short(gib), Some(s)) => Verdict::ShortAt(gib, s),
            (Verdict::Ssd, Some(s)) => Verdict::SsdAt(s),
            (v, _) => v,
        }
    }

    fn speed(&self) -> Option<Speed> {
        match self {
            Verdict::ShortAt(_, s) | Verdict::SsdAt(s) => Some(*s),
            _ => None,
        }
    }
}

/// The usual speed of one start's replies: (tokens written, tokens per second) of each.
pub fn usual_speed(replies: &[(u64, f64)]) -> Option<f64> {
    middle(replies.iter().filter(|(n, _)| *n >= SPEED_TOKENS).map(|(_, t)| *t).collect())
}

/// The first of `past` (the latest first) that missed about `missing` GiB too.
pub fn speed_like(past: &[Speed], missing: f64) -> Option<Speed> {
    past.iter().find(|s| (s.missing - missing).abs() <= SPEED_WITHIN_GIB).copied()
}

/// Memory of one kind: what the start takes, and what was free when it was checked. None: not known.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Amount {
    pub need: Option<f64>,
    pub free: Option<f64>,
    /// the need is worked out, not read: "about"
    pub about: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    /// "21 Dec"
    fn text(&self) -> String {
        const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let m = M.get((self.month as usize).wrapping_sub(1)).copied().unwrap_or("?");
        format!("{} {m}", self.day)
    }
}

/// Where an answer comes from, the best first.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// past runs with these settings
    Measured { runs: usize, on: Option<Day> },
    /// past runs with other settings, only the parts changed that the rules can work out
    Adjusted { runs: usize, on: Option<Day> },
    /// Basalt's own planner
    Basalt,
    /// Strata's planning rules; `older`: the installed Strata is newer than the rules here
    Strata { older: bool },
    /// the model file's size and header
    File,
    /// llama.cpp's own fit tool
    LlamaTool,
    None,
}

impl Source {
    pub fn text(&self) -> String {
        let runs = |runs: &usize, more: &str, on: &Option<Day>| {
            let day = on.map(|d| format!(", {}", d.text())).unwrap_or_default();
            format!("{runs} run{} here{more}{day}", if *runs == 1 { "" } else { "s" })
        };
        match self {
            Source::Measured { runs: n, on } => runs(n, "", on),
            Source::Adjusted { runs: n, on } => runs(n, " with other settings", on),
            Source::Basalt => "Estimated by Basalt".into(),
            Source::Strata { older: false } => "Estimated from Strata's rules".into(),
            Source::Strata { older: true } => "Estimated from an older Strata's rules".into(),
            Source::File => "Estimated from the model file".into(),
            Source::LlamaTool => "Estimated by llama.cpp".into(),
            Source::None => String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub verdict: Verdict,
    pub vram: Amount,
    pub ram: Amount,
    /// the largest context that starts with these settings, when the engine says it (llama.cpp: the largest with
    /// every layer on the card; a larger one still starts, with some in RAM)
    pub largest: Option<i64>,
    pub source: Source,
    /// a reason or a caveat, one line each
    pub notes: Vec<String>,
}

/// The bar's parts, as shares of its length (all 0: no bar): on the card or simply needed, in RAM beside the card,
/// on the SSD or missing, missing so that it cannot start, and what stays free.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bar {
    pub main: f64,
    pub second: f64,
    pub warn: f64,
    pub danger: f64,
    pub spare: f64,
}

impl Bar {
    fn shares(self) -> Self {
        let part = |x: f64| if x.is_finite() { x.max(0.0) } else { 0.0 };
        let (m, s, w) = (part(self.main), part(self.second), part(self.warn));
        let (d, f) = (part(self.danger), part(self.spare));
        let all = m + s + w + d + f;
        if all <= 0.0 {
            return Self::default();
        }
        Self { main: m / all, second: s / all, warn: w / all, danger: d / all, spare: f / all }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What the row draws. Empty text: it is left out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Shown {
    /// the headline and its tone ([`Verdict::tone`])
    pub verdict: String,
    pub tone: i32,
    /// the figures left and right of it
    pub left: String,
    pub right: String,
    pub bar: Bar,
    /// the reason, opened from the headline; one line each
    pub note: String,
    /// Details: what each line is about, and what it says
    pub details: Vec<(String, String)>,
    /// GiB on the SSD, where that is known exactly (the closed row of the model in use says it)
    pub on_ssd: Option<f64>,
}

/// Never less than what is missing.
fn up(gib: f64) -> String {
    format!("{:.1}", (gib.max(0.05) * 10.0 - 1e-6).ceil() / 10.0)
}

/// Never more than what is spare.
fn down(gib: f64) -> String {
    format!("{:.1}", (gib.max(0.0) * 10.0 + 1e-6).floor() / 10.0)
}

fn tps(v: f64) -> String {
    format!("{v:.0} tok/s")
}

/// Details' line about one kind of memory: "~46.4 of 48.3 GB free".
fn amount(a: &Amount) -> String {
    let about = if a.about { "~" } else { "" };
    match (a.need, a.free.map(|f| f.max(0.0))) {
        (Some(n), Some(f)) => format!("{about}{n:.1} of {f:.1} GB free"),
        (Some(n), None) => format!("{about}{n:.1} GB, free not known"),
        (None, Some(f)) => format!("need not known, {f:.1} GB free"),
        (None, None) => String::new(),
    }
}

impl Amount {
    /// (what is needed, what is free), both known
    fn both(&self) -> Option<(f64, f64)> {
        Some((self.need?, self.free?.max(0.0)))
    }

    fn missing(&self) -> Option<f64> {
        self.both().map(|(n, f)| n - f).filter(|m| *m > 0.0)
    }
}

fn more_ram(gib: f64) -> String {
    format!("{} GB more RAM is needed to fit it all.", up(gib))
}

const SET_TO_SSD: &str = "Its launcher is set to read from the SSD.";

impl Answer {
    /// No answer, and why.
    pub fn unknown(why: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Unknown,
            vram: Amount::default(),
            ram: Amount::default(),
            largest: None,
            source: Source::None,
            notes: vec![why.into()],
        }
    }

    pub fn shown(&self) -> Shown {
        let mut s = Shown {
            verdict: self.verdict.label(self.source == Source::Basalt).into(),
            tone: self.verdict.tone(),
            ..Shown::default()
        };
        let mut reason = Vec::new();
        match self.verdict {
            Verdict::Vram | Verdict::Ram | Verdict::Maybe => self.fits(&mut s, &mut reason),
            Verdict::Short(gib) | Verdict::ShortAt(gib, _) => {
                if self.source == Source::Basalt {
                    s.left = self.ram.need.map(needs).unwrap_or_default();
                    s.right = self.ram.free.map(free).unwrap_or_default();
                } else {
                    s.left = format!("{} GB short", up(gib));
                }
                s.bar = Bar { main: self.ram.free.unwrap_or(0.0), warn: gib, ..Bar::default() };
                reason.push(more_ram(gib));
            }
            Verdict::Ssd | Verdict::SsdAt(_) => {
                if let Some(gib) = self.ram.missing() {
                    s.left = format!("{} GB", up(gib));
                    s.bar = Bar { main: self.ram.free.unwrap_or(0.0), warn: gib, ..Bar::default() };
                    reason.push(more_ram(gib));
                }
            }
            Verdict::SsdSet => reason.push(SET_TO_SSD.into()),
            Verdict::No => self.refused(&mut s, &mut reason),
            Verdict::Unknown => {}
        }
        // no figure says why: the engine's own words
        let noted = reason.is_empty() && matches!(self.verdict, Verdict::No | Verdict::Unknown);
        if noted {
            reason.extend(self.notes.iter().cloned());
        }
        if let Some(v) = self.verdict.speed() {
            s.right = tps(v.tps);
            reason.push(format!("{} was measured last time.", tps(v.tps)));
        }
        s.bar = s.bar.shares();
        s.note = reason.join("\n");
        s.details = self.details();
        if !noted {
            s.details.extend(self.notes.iter().map(|n| ("Note".to_string(), n.clone())));
        }
        s
    }

    fn fits(&self, s: &mut Shown, reason: &mut Vec<String>) {
        let of = if self.verdict == Verdict::Vram { &self.vram } else { &self.ram };
        s.left = of.need.map(needs).unwrap_or_default();
        let Some((need, free)) = of.both() else { return };
        s.right = format!("{} GB spare", down(free - need));
        s.bar = Bar { main: need, spare: free - need, ..Bar::default() };
        // llama.cpp fills the card first: both parts are known
        let split = self.verdict == Verdict::Ram && matches!(self.source, Source::File | Source::LlamaTool);
        if let Some(card) = self.vram.need.filter(|_| split && self.vram.free.is_some()) {
            s.left = format!("{need:.1} GB in RAM");
            s.bar = Bar { main: card, second: need, ..s.bar };
        }
        if self.verdict == Verdict::Maybe {
            let more = crate::fit_badge::SURE_MARGIN_GIB - (free - need);
            reason.push(if more > 0.0 {
                format!("{} GB more RAM to be sure.", up(more))
            } else {
                "What a start takes was not measured here yet.".into()
            });
        }
    }

    fn refused(&self, s: &mut Shown, reason: &mut Vec<String>) {
        let kinds = [(&self.vram, "VRAM", "Close apps that use the graphics card."),
                     (&self.ram, "RAM", "Close other apps to free it.")];
        for (a, what, how) in kinds {
            if let (Some((need, there)), Some(gib)) = (a.both(), a.missing()) {
                (s.left, s.right) = (needs(need), free(there));
                s.bar = Bar { main: there, danger: gib, ..Bar::default() };
                reason.push(format!("{} GB of {what} is missing.", up(gib)));
                reason.push(how.into());
                return;
            }
        }
    }

    fn details(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut line = |what: &str, text: String| {
            if !text.is_empty() {
                out.push((what.to_string(), text));
            }
        };
        // an answer without a single figure is only its reason
        if self.vram.need.is_some() || self.ram.need.is_some() {
            line("RAM", amount(&self.ram));
            line("VRAM", amount(&self.vram));
        }
        let on_card = if matches!(self.source, Source::LlamaTool | Source::File) { " in VRAM" } else { "" };
        if let Some(n) = self.largest.filter(|n| *n > 0) {
            line("Context", format!("up to {} tokens{on_card}", crate::text_util::thousands(n)));
        }
        if let Some(v) = self.verdict.speed() {
            let day = v.on.map(|d| format!(", {}", d.text())).unwrap_or_default();
            let at = if matches!(self.verdict, Verdict::SsdAt(_)) { "on the SSD" } else { "short" };
            line("Speed", format!("{} with {:.1} GB {at}{day}", tps(v.tps), v.missing));
        }
        line("Source", self.source.text());
        out
    }
}

fn needs(gib: f64) -> String {
    format!("Needs {gib:.1} GB")
}

fn free(gib: f64) -> String {
    format!("{:.1} GB free", gib.max(0.0))
}

/// What the start of the model in use says about where it went. None of an amount: the log does not say.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Loaded {
    pub vram: Option<f64>,
    pub ram: Option<f64>,
    /// GiB read from the SSD, known exactly (0: none of it)
    pub ssd: Option<f64>,
    /// it reads from the SSD because this many GiB of RAM were missing (the amount read there is not known)
    pub short: Option<f64>,
    /// ... or because its launcher says so
    pub set: bool,
    /// the usual speed of its replies so far
    pub tps: Option<f64>,
}

impl Loaded {
    /// The model in use: where it is now, from its own start log.
    pub fn shown(&self) -> Shown {
        let gb = |what: &str, v: Option<f64>| v.map(|v| format!("{what} {v:.1} GB")).unwrap_or_default();
        let ssd = self.ssd.filter(|s| *s > 0.0);
        let mut details: Vec<(String, String)> = [("RAM", self.ram), ("VRAM", self.vram), ("SSD", ssd)]
            .into_iter()
            .filter_map(|(what, v)| Some((what.to_string(), format!("{:.1} GB", v?))))
            .collect();
        if let Some(t) = self.tps {
            details.push(("Speed".into(), format!("{}, the middle of its replies", tps(t))));
        }
        details.push(("Source".into(), "The log of this start".into()));
        let bar = |warn: f64| match (self.vram, self.ram) {
            (Some(v), Some(r)) => Bar { main: v, second: r, warn, ..Bar::default() }.shares(),
            _ => Bar::default(),
        };
        if ssd.is_none() && self.short.is_none() && !self.set {
            let verdict = if self.ram == Some(0.0) { Verdict::Vram } else { Verdict::Ram };
            return Shown {
                verdict: verdict.label(false).into(),
                left: gb("VRAM", self.vram),
                right: gb("RAM", self.ram.filter(|r| *r > 0.0)),
                bar: bar(0.0),
                details,
                on_ssd: self.ssd,
                ..Shown::default()
            };
        }
        Shown {
            verdict: Verdict::Ssd.label(false).into(),
            tone: Verdict::Ssd.tone(),
            left: match (ssd, self.short) {
                (Some(s), _) => format!("{s:.1} GB"),
                (None, Some(s)) => format!("{} GB short", up(s)),
                _ => String::new(),
            },
            right: self.tps.map(tps).unwrap_or_default(),
            bar: ssd.map(bar).unwrap_or_default(),
            note: ssd.or(self.short).map_or_else(|| SET_TO_SSD.to_string(), more_ram),
            details,
            on_ssd: ssd,
        }
    }
}

/// The middle of several runs' figures, so one odd run does not decide; of two, the larger one.
pub fn middle(mut v: Vec<f64>) -> Option<f64> {
    v.retain(|x| x.is_finite());
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Day = Day { year: 2026, month: 12, day: 16 };

    fn gib(need: f64, free: f64) -> Amount {
        Amount { need: Some(need), free: Some(free), about: true }
    }

    fn answer(verdict: Verdict, vram: Amount, ram: Amount, source: Source) -> Answer {
        Answer { verdict, vram, ram, largest: None, source, notes: vec![] }
    }

    fn sides(s: &Shown) -> [&str; 4] {
        [&s.verdict, &s.left, &s.right, &s.note]
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn every_verdict_has_its_words() {
        let at = Speed { tps: 58.0, missing: 9.9, on: None };
        let v = [Verdict::Vram, Verdict::Ram, Verdict::Maybe, Verdict::Short(4.0), Verdict::ShortAt(4.0, at),
                 Verdict::Ssd, Verdict::SsdAt(at), Verdict::SsdSet, Verdict::No, Verdict::Unknown];
        let ssd = "Part on the SSD";
        assert_eq!(v.map(|v| v.label(false)), ["Fits in VRAM", "Fits in memory", "Might not all fit", ssd, ssd, ssd,
                                               ssd, ssd, "Won't start", "Can't tell"]);
        assert_eq!(Verdict::Short(4.0).label(true), "Short of RAM", "Basalt's planner does not say what happens then");
        assert_eq!(v.map(|v| v.tone()), [0, 0, 1, 1, 1, 1, 1, 1, 2, QUIET]);
    }

    #[test]
    fn what_fits_says_its_need_and_what_stays_free() {
        let a = answer(Verdict::Vram, gib(6.1, 14.0), gib(0.0, 40.0), Source::LlamaTool).shown();
        assert_eq!(sides(&a), ["Fits in VRAM", "Needs 6.1 GB", "7.9 GB spare", ""]);
        assert!(close(a.bar.main, 6.1 / 14.0) && close(a.bar.spare, 7.9 / 14.0), "{:?}", a.bar);
        let some = Source::Measured { runs: 11, on: Some(DAY) };
        let card = Amount { need: None, free: Some(14.0), about: true };
        let a = answer(Verdict::Ram, card, gib(46.4, 48.3), some.clone()).shown();
        assert_eq!(sides(&a), ["Fits in memory", "Needs 46.4 GB", "1.9 GB spare", ""]);
        let line = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(a.details, [line("RAM", "~46.4 of 48.3 GB free"), line("VRAM", "need not known, 14.0 GB free"),
                               line("Source", "11 runs here, 16 Dec")]);
        // llama.cpp fills the card first
        let a = answer(Verdict::Ram, gib(14.0, 14.0), gib(6.0, 40.0), Source::File).shown();
        assert_eq!(sides(&a), ["Fits in memory", "6.0 GB in RAM", "34.0 GB spare", ""]);
        assert!(close(a.bar.main, 14.0 / 54.0) && close(a.bar.second, 6.0 / 54.0), "{:?}", a.bar);
        // a thin margin, and one that nobody measured
        let a = answer(Verdict::Maybe, card, gib(46.4, 46.8), some.clone()).shown();
        assert_eq!(sides(&a), ["Might not all fit", "Needs 46.4 GB", "0.4 GB spare", "0.6 GB more RAM to be sure."]);
        let a = answer(Verdict::Maybe, card, gib(40.0, 46.8), some).shown();
        assert_eq!(a.note, "What a start takes was not measured here yet.");
    }

    #[test]
    fn what_is_missing_is_never_said_to_be_less() {
        let speed = Speed { tps: 57.9, missing: 9.9, on: Some(DAY) };
        let runs = Source::Measured { runs: 3, on: Some(DAY) };
        let a = answer(Verdict::Ssd, Amount::default(), gib(55.7, 45.8), runs.clone());
        let s = a.shown();
        assert_eq!(sides(&s), ["Part on the SSD", "9.9 GB", "", "9.9 GB more RAM is needed to fit it all."]);
        assert!(close(s.bar.warn, 9.9 / 55.7), "{:?}", s.bar);
        let s = Answer { verdict: a.verdict.at(Some(speed)), ..a }.shown();
        assert_eq!(sides(&s), ["Part on the SSD", "9.9 GB", "58 tok/s",
                               "9.9 GB more RAM is needed to fit it all.\n58 tok/s was measured last time."]);
        assert!(s.details.contains(&("Speed".into(), "58 tok/s with 9.9 GB on the SSD, 16 Dec".into())), "{s:?}");
        // the engine makes do in a way of its own: what is missing, not "on the SSD"
        let s = answer(Verdict::Short(3.94), Amount::default(), gib(43.74, 39.8), runs).shown();
        assert_eq!(sides(&s)[..3], ["Part on the SSD", "4.0 GB short", ""]);
        let s = answer(Verdict::Short(3.2), gib(14.0, 14.0), gib(50.7, 47.5), Source::Basalt).shown();
        assert_eq!(sides(&s), ["Short of RAM", "Needs 50.7 GB", "47.5 GB free",
                               "3.2 GB more RAM is needed to fit it all."]);
        let s = answer(Verdict::SsdSet, Amount::default(), gib(40.0, 47.5), Source::None).shown();
        assert_eq!(sides(&s), ["Part on the SSD", "", "", "Its launcher is set to read from the SSD."]);
        assert!(s.bar.is_empty());
    }

    #[test]
    fn what_cannot_start_says_what_is_missing() {
        let mut a = answer(Verdict::No, gib(5.4, 4.0), Amount::default(), Source::Strata { older: false });
        a.notes = vec!["The card needs 1.4 GB more free to start".into()];
        let s = a.shown();
        assert_eq!(sides(&s), ["Won't start", "Needs 5.4 GB", "4.0 GB free",
                               "1.4 GB of VRAM is missing.\nClose apps that use the graphics card."]);
        assert!(close(s.bar.danger, 1.4 / 5.4) && s.bar.warn == 0.0, "{:?}", s.bar);
        // no figures: the engine's own words
        let s = Answer { vram: Amount::default(), ..a }.shown();
        assert_eq!(sides(&s), ["Won't start", "", "", "The card needs 1.4 GB more free to start"]);
        assert!(s.details.iter().all(|(w, _)| w != "Note"), "said once: {s:?}");
        let s = Answer::unknown("Not known until the first start").shown();
        assert_eq!((sides(&s), s.tone), (["Can't tell", "", "", "Not known until the first start"], QUIET));
        assert!(s.bar.is_empty() && s.details.is_empty());
    }

    #[test]
    fn details_say_where_it_is_from() {
        let a = answer(Verdict::Vram, gib(6.1, 14.0), gib(0.0, 40.0), Source::LlamaTool);
        let context = |a: &Answer| a.shown().details.into_iter().find(|(w, _)| w == "Context").map(|(_, t)| t);
        assert_eq!(context(&Answer { largest: Some(7936), ..a.clone() }).unwrap(), "up to 7,936 tokens in VRAM",
                   "a larger one starts too, partly in RAM");
        assert_eq!(context(&Answer { largest: Some(977_920), source: Source::Basalt, ..a }).unwrap(),
                   "up to 977,920 tokens");
        assert_eq!(Source::Measured { runs: 1, on: None }.text(), "1 run here");
        assert_eq!(Source::Adjusted { runs: 2, on: Some(DAY) }.text(), "2 runs here with other settings, 16 Dec");
        assert_eq!(Source::Strata { older: true }.text(), "Estimated from an older Strata's rules");
    }

    #[test]
    fn the_model_in_use_says_where_it_is() {
        let all = Loaded { vram: Some(4.2), ram: Some(36.2), ssd: Some(9.9), tps: Some(57.9), ..Loaded::default() };
        let s = all.shown();
        assert_eq!(sides(&s), ["Part on the SSD", "9.9 GB", "58 tok/s", "9.9 GB more RAM is needed to fit it all."]);
        assert!(close(s.bar.main + s.bar.second + s.bar.warn, 1.0) && s.on_ssd == Some(9.9));
        let s = Loaded { ssd: Some(0.0), ram: Some(46.1), ..all }.shown();
        assert_eq!(sides(&s), ["Fits in memory", "VRAM 4.2 GB", "RAM 46.1 GB", ""]);
        let s = Loaded { short: Some(7.53), ..Loaded::default() }.shown();
        assert_eq!((sides(&s)[..3].to_vec(), s.on_ssd), (vec!["Part on the SSD", "7.6 GB short", ""], None));
        let s = Loaded { set: true, ..Loaded::default() }.shown();
        assert_eq!((s.verdict.as_str(), s.note.as_str()), ("Part on the SSD", SET_TO_SSD));
    }

    #[test]
    fn a_speed_counts_only_for_about_the_same_start() {
        assert_eq!(usual_speed(&[(661, 58.8), (310, 60.0), (12, 9.0), (635, 61.1)]), Some(60.0));
        assert_eq!(usual_speed(&[(12, 9.0)]), None, "too short to say");
        let past = [9.9, 8.3, 3.5].map(|missing| Speed { tps: missing * 2.0, missing, on: None });
        assert_eq!(speed_like(&past, 9.0).map(|s| s.missing), Some(9.9), "the latest of those near it");
        assert_eq!(speed_like(&past, 11.0), None);
        assert_eq!(speed_like(&past, 0.0), None);
    }

    #[test]
    fn one_odd_run_does_not_decide() {
        assert_eq!(middle(vec![55.8, 12.0, 55.7]), Some(55.7));
        assert_eq!(middle(vec![55.0, 56.0]), Some(56.0), "of two, the careful one");
        assert_eq!(middle(vec![f64::NAN]), None);
        assert_eq!(middle(vec![]), None);
    }
}
