//! One shape for every engine's "Check fit" answer, and its words on the Models page. Pure. The engines' own rules
//! fill it in (basalt_plan, basalt_log, strata_est, fit_badge); this module only says it the same way for each, and
//! always says where the answer comes from. An estimate says "about"; what is not known is said to be not known.
//!
//! Sizes are GiB, shown as "GB" like everywhere else in the app.

pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// everything on the card
    Vram,
    /// it loads, with part of the model in RAM, and the RAM free now is enough
    Ram,
    /// this many GiB of RAM are missing for a full load
    Short(f64),
    /// it starts, and reads part of the model from the SSD
    Ssd,
    /// the engine would refuse to start
    No,
    Unknown,
}

impl Verdict {
    pub fn label(&self) -> String {
        match self {
            Verdict::Vram => "Fits in VRAM".into(),
            Verdict::Ram => "Needs system RAM".into(),
            Verdict::Short(gib) => format!("~{} GB short", up(*gib)),
            Verdict::Ssd => "Reads from SSD".into(),
            Verdict::No => "Does not fit".into(),
            Verdict::Unknown => "Can't tell".into(),
        }
    }

    /// 0 plain, 1 warn, 2 error.
    pub fn tone(&self) -> i32 {
        match self {
            Verdict::Vram | Verdict::Ram | Verdict::Unknown => 0,
            Verdict::Short(_) | Verdict::Ssd => 1,
            Verdict::No => 2,
        }
    }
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
        let when = |runs: &usize, on: &Option<Day>| {
            let day = on.map(|d| format!(", {}", d.text())).unwrap_or_default();
            format!("{day} · {runs} run{}", if *runs == 1 { "" } else { "s" })
        };
        match self {
            Source::Measured { runs, on } => format!("Measured on this PC{}", when(runs, on)),
            Source::Adjusted { runs, on } => format!("Adjusted from this PC's runs{}", when(runs, on)),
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

/// What the row draws. Empty text: the line is left out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Shown {
    pub verdict: String,
    pub tone: i32,
    pub vram: String,
    pub ram: String,
    pub largest: String,
    pub source: String,
    pub note: String,
}

fn up(gib: f64) -> String {
    format!("{:.1}", (gib.max(0.05) * 10.0 - 1e-6).ceil() / 10.0)
}

fn amount(a: &Amount) -> String {
    let free = a.free.map(|f| format!("{:.1} GB free", f.max(0.0)));
    let need = match a.need {
        Some(n) => format!("{}{n:.1} GB needed", if a.about { "about " } else { "" }),
        None => "not known".into(),
    };
    [Some(need), free].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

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
        // an answer without a single figure is only its reason
        let figures = self.vram.need.is_some() || self.ram.need.is_some();
        let line = |a: &Amount| if figures { amount(a) } else { String::new() };
        let on_card = if matches!(self.source, Source::LlamaTool | Source::File) { " fit in VRAM" } else { "" };
        let largest = |n| format!("up to {} tokens{on_card}", crate::text_util::thousands(n));
        Shown {
            verdict: self.verdict.label(),
            tone: self.verdict.tone(),
            vram: line(&self.vram),
            ram: line(&self.ram),
            largest: self.largest.filter(|n| *n > 0).map(largest).unwrap_or_default(),
            source: self.source.text(),
            note: self.notes.join("\n"),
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

    #[test]
    fn every_verdict_has_its_words() {
        let v = [Verdict::Vram, Verdict::Ram, Verdict::Short(4.0), Verdict::Ssd, Verdict::No, Verdict::Unknown];
        let words: Vec<String> = v.iter().map(Verdict::label).collect();
        assert_eq!(words, ["Fits in VRAM", "Needs system RAM", "~4.0 GB short", "Reads from SSD", "Does not fit",
                           "Can't tell"]);
        assert_eq!(Verdict::Short(3.94).label(), "~4.0 GB short", "never less than what is missing");
        assert_eq!(v.map(|v| v.tone()), [0, 0, 1, 1, 2, 0]);
    }

    #[test]
    fn the_lines_say_what_is_known_and_where_from() {
        let day = Day { year: 2026, month: 12, day: 20 };
        let a = Answer {
            verdict: Verdict::Ssd,
            vram: Amount::default(),
            ram: Amount { need: Some(55.8), free: Some(47.5), about: true },
            largest: Some(977_920),
            source: Source::Measured { runs: 3, on: Some(day) },
            notes: vec![],
        };
        let s = a.shown();
        assert_eq!(s.vram, "not known");
        assert_eq!(s.ram, "about 55.8 GB needed · 47.5 GB free");
        assert_eq!(s.largest, "up to 977,920 tokens");
        let llama = Answer { largest: Some(7936), source: Source::LlamaTool, ..a.clone() };
        assert_eq!(llama.shown().largest, "up to 7,936 tokens fit in VRAM", "a larger one starts too, partly in RAM");
        assert_eq!(s.source, "Measured on this PC, 20 Dec · 3 runs");
        assert_eq!(Source::Measured { runs: 1, on: None }.text(), "Measured on this PC · 1 run");
        assert_eq!(Source::Strata { older: true }.text(), "Estimated from an older Strata's rules");
        let u = Answer::unknown("Basalt gives no plan").shown();
        assert_eq!((u.verdict.as_str(), u.vram.as_str(), u.note.as_str()), ("Can't tell", "", "Basalt gives no plan"));
    }

    #[test]
    fn one_odd_run_does_not_decide() {
        assert_eq!(middle(vec![55.8, 12.0, 55.7]), Some(55.7));
        assert_eq!(middle(vec![55.0, 56.0]), Some(56.0), "of two, the careful one");
        assert_eq!(middle(vec![f64::NAN]), None);
        assert_eq!(middle(vec![]), None);
    }
}
