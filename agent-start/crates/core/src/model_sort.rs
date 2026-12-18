//! The order of the Models page's list: by name, size, speed, precision or drive, favourites first whatever the order.
//! What each is read from: the size on disk, the usage history's speed, the precision a model's name ends with, and
//! the drive its files are on. A model without the value goes last, never with a guess.

use std::cmp::Ordering;

use crate::ntpath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    /// the largest first
    Size,
    /// the fastest first
    Speed,
    /// the most bits first
    Quant,
    /// by letter, then the largest first
    Drive,
}

impl SortBy {
    pub const ALL: [SortBy; 5] = [SortBy::Name, SortBy::Size, SortBy::Speed, SortBy::Quant, SortBy::Drive];

    pub fn label(self) -> &'static str {
        match self {
            SortBy::Name => "Name",
            SortBy::Size => "Size",
            SortBy::Speed => "Speed",
            SortBy::Quant => "Quant",
            SortBy::Drive => "Drive",
        }
    }

    /// What the order is, for the menu.
    pub fn note(self) -> &'static str {
        match self {
            SortBy::Name => "A to Z",
            SortBy::Size => "Largest first",
            SortBy::Speed => "Fastest first",
            SortBy::Quant => "Most bits first",
            SortBy::Drive => "By drive letter",
        }
    }

    /// The word kept in state.json; an unknown one is the name order.
    pub fn key(self) -> String {
        self.label().to_lowercase()
    }

    pub fn from_key(key: &str) -> SortBy {
        SortBy::ALL.into_iter().find(|s| s.key() == key).unwrap_or_default()
    }
}

/// What a model is sorted by.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub name: String,
    pub fav: bool,
    pub size: Option<u64>,
    /// tokens per second
    pub speed: Option<f64>,
    pub bits: Option<u32>,
    /// "E:" ("": unknown)
    pub drive: String,
}

/// Two models' order. Equal ones go by name.
pub fn compare(by: SortBy, a: &Facts, b: &Facts) -> Ordering {
    /// the larger first, a missing one last
    fn down<T: PartialOrd>(a: &Option<T>, b: &Option<T>) -> Ordering {
        b.partial_cmp(a).unwrap_or(Ordering::Equal) // None is less than any value
    }
    let first = match by {
        SortBy::Name => Ordering::Equal,
        SortBy::Size => down(&a.size, &b.size),
        SortBy::Speed => down(&a.speed, &b.speed),
        SortBy::Quant => down(&a.bits, &b.bits),
        SortBy::Drive => (a.drive.is_empty(), &a.drive).cmp(&(b.drive.is_empty(), &b.drive))
            .then(down(&a.size, &b.size)),
    };
    b.fav.cmp(&a.fav).then(first).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

/// The heading a model is listed under: one run of the order has one heading ("": the name order has none).
pub fn group(by: SortBy, f: &Facts) -> String {
    /// "60 GB and more", "30 to 60 GB", …, "Under 10 GB" (`steps`: the largest first)
    fn band(v: f64, steps: [u32; 3], unit: &str) -> String {
        let [a, b, c] = steps;
        match v {
            v if v >= f64::from(a) => format!("{a} {unit} and more"),
            v if v >= f64::from(b) => format!("{b} to {a} {unit}"),
            v if v >= f64::from(c) => format!("{c} to {b} {unit}"),
            _ => format!("Under {c} {unit}"),
        }
    }
    // as the row writes it ("30.0 GB", "100 tok/s"), so a row never contradicts its heading
    fn shown(v: f64, parts: f64) -> f64 {
        (v * parts).round() / parts
    }
    if by == SortBy::Name {
        return String::new();
    }
    if f.fav {
        return "Favourites".into();
    }
    match by {
        SortBy::Name => String::new(),
        SortBy::Size => {
            f.size.map_or("Size unknown".into(), |n| band(shown(n as f64 / f64::from(1 << 30), 10.0), [60, 30, 10], "GB"))
        }
        SortBy::Speed => f.speed.map_or("No speed yet".into(), |v| band(shown(v, 1.0), [100, 50, 20], "tok/s")),
        SortBy::Quant => f.bits.map_or("Quant unknown".into(), |b| format!("{b}-bit")),
        SortBy::Drive if f.drive.is_empty() => "Drive unknown".into(),
        SortBy::Drive => format!("{} drive", f.drive),
    }
}

/// The precision a model's name says: (4, "Q4_K_M"), (3, "IQ3_S"), (16, "BF16"), (4, "MXFP4"). The last such word
/// counts; None: it names none.
pub fn quant(name: &str) -> Option<(u32, String)> {
    let up = name.to_ascii_uppercase();
    let stem = [".GGUF", ".BASALT", ".BAT"].iter().find_map(|e| up.strip_suffix(e)).unwrap_or(&up);
    stem.split(['-', '.']).rev().find_map(|word| {
        let digits = match word {
            "F32" => "32",
            "F16" | "BF16" => "16",
            w if w.starts_with("IQ") || w.starts_with('Q') => {
                let d = w.trim_start_matches('I').trim_start_matches('Q');
                // one digit, alone or before "_K_M": "Qwen3" and "Q35" are no precisions
                if !(d.len() == 1 || d.get(1..).is_some_and(|r| r.starts_with('_'))) {
                    return None;
                }
                d.get(..1)?
            }
            w => ["MXFP", "NVFP", "FP", "INT"].iter().find_map(|p| w.strip_prefix(p))
                .filter(|d| ["4", "6", "8", "16", "32"].contains(d))?,
        };
        Some((digits.parse().ok()?, word.to_string()))
    })
}

/// The drive a path is on: "E:", or a share's "\\server\share" ("": none).
pub fn drive(path: &str) -> String {
    ntpath::splitroot(path).0.to_uppercase()
}

/// A listed model's speed from the usage history ((the name the engine gave, tokens per second)). `names`: the list.
/// The engine's name is the model's own; Basalt gives the first part of its pack's ("Nano-95B" for
/// "Nano-95B-MXFP4"), which counts only when one listed model alone can be meant.
pub fn speed_of(name: &str, names: &[String], history: &[(String, f64)]) -> Option<f64> {
    let plain = |n: &str| {
        let n = n.to_lowercase();
        [".gguf", ".basalt"].iter().find_map(|e| n.strip_suffix(e)).unwrap_or(&n).to_string()
    };
    let me = plain(name);
    if let Some((_, v)) = history.iter().find(|(n, _)| plain(n) == me) {
        return Some(*v);
    }
    let starts = |full: &str, part: &str| full.strip_prefix(part).is_some_and(|r| r.starts_with('-'));
    history
        .iter()
        .map(|(n, v)| (plain(n), *v))
        .filter(|(n, _)| !n.is_empty() && starts(&me, n))
        .filter(|(n, _)| names.iter().map(|x| plain(x)).filter(|x| x == n || starts(x, n)).count() == 1)
        .max_by_key(|(n, _)| n.len())
        .map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, size: u64, speed: f64, bits: u32, drive: &str) -> Facts {
        Facts { name: name.into(), fav: false, size: Some(size), speed: Some(speed), bits: Some(bits),
                drive: drive.into() }
    }

    fn order(by: SortBy, list: &[Facts]) -> String {
        let mut l = list.to_vec();
        l.sort_by(|a, b| compare(by, a, b));
        l.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn every_order_and_what_is_unknown_goes_last() {
        let mut list = vec![m("b", 10, 50.0, 8, "E:"), m("A", 30, 90.0, 4, "E:"), m("c", 20, 70.0, 6, "C:"),
                            Facts { name: "0".into(), ..Facts::default() }];
        assert_eq!(order(SortBy::Name, &list), "0Abc", "the case does not matter");
        assert_eq!(order(SortBy::Size, &list), "Acb0");
        assert_eq!(order(SortBy::Speed, &list), "Acb0");
        assert_eq!(order(SortBy::Quant, &list), "bcA0");
        assert_eq!(order(SortBy::Drive, &list), "cAb0", "on one drive the largest first");
        list[0].fav = true;
        assert!(SortBy::ALL.iter().all(|s| order(*s, &list).starts_with('b')), "a favourite stays on top");
    }

    #[test]
    fn each_heading_comes_once() {
        let gib = 1u64 << 30;
        let mut list = vec![Facts { name: "x".into(), ..Facts::default() }];
        for (i, (size, speed, bits, drive)) in
            [(80, 179.0, 4, "E:"), (60, 100.0, 8, "C:"), (59, 99.0, 4, "E:"), (12, 30.0, 3, "C:"), (9, 5.0, 8, "E:")]
                .into_iter().enumerate()
        {
            list.push(m(&format!("m{i}"), size * gib, speed, bits, drive));
        }
        let heads = |by, list: &[Facts]| {
            let mut l = list.to_vec();
            l.sort_by(|a, b| compare(by, a, b));
            let mut out: Vec<String> = l.iter().map(|f| group(by, f)).collect();
            out.dedup();
            out
        };
        assert_eq!(heads(SortBy::Name, &list), [""]);
        assert_eq!(heads(SortBy::Size, &list), ["60 GB and more", "30 to 60 GB", "10 to 30 GB", "Under 10 GB",
                                                 "Size unknown"]);
        assert_eq!(heads(SortBy::Speed, &list), ["100 tok/s and more", "50 to 100 tok/s", "20 to 50 tok/s",
                                                  "Under 20 tok/s", "No speed yet"]);
        assert_eq!(heads(SortBy::Quant, &list), ["8-bit", "4-bit", "3-bit", "Quant unknown"]);
        assert_eq!(heads(SortBy::Drive, &list), ["C: drive", "E: drive", "Drive unknown"]);
        let near = Facts { size: Some(30 * gib - gib / 50), speed: Some(99.6), ..Facts::default() };
        assert_eq!(group(SortBy::Size, &near), "30 to 60 GB", "the row says 30.0 GB");
        assert_eq!(group(SortBy::Speed, &near), "100 tok/s and more", "the row says 100 tok/s");
        list[4].fav = true;
        assert_eq!(heads(SortBy::Drive, &list), ["Favourites", "C: drive", "E: drive", "Drive unknown"]);
    }

    #[test]
    fn the_precision_in_a_name() {
        let q = |n: &str| quant(n).map(|(b, w)| format!("{b} {w}")).unwrap_or_default();
        assert_eq!(q("Qwen3.8-27B-UD-IQ4_XS.gguf"), "4 IQ4_XS");
        assert_eq!(q("qwen4-35b-a3b-ud-q6_k_xl"), "6 Q6_K_XL");
        assert_eq!(q("run-swift-iq3_xxs.bat"), "3 IQ3_XXS");
        assert_eq!(q("Qwen3.5-0.8B-BF16.gguf"), "16 BF16");
        assert_eq!(q("NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2"), "4 MXFP4");
        assert_eq!(q("Ling-3.0-tiny-Q8_0.gguf"), "8 Q8_0");
        assert_eq!((q("Qwen3-8B.gguf"), q("Basalt-Small-30B"), q("")), Default::default());
    }

    #[test]
    fn a_speed_is_only_taken_when_the_name_is_sure() {
        let h = [("qwen4-35b-a3b".to_string(), 161.0), ("qwen4-35b-a3b-ud-q6_k_xl".into(), 114.0),
                 ("Nano-95B".into(), 30.0)];
        let names = ["qwen4-35b-a3b-ud-q6_k_xl", "qwen4-35b-a3b-ud-q8_k_xl", "Nano-95B-MXFP4"].map(String::from);
        let s = |n: &str| speed_of(n, &names, &h);
        assert_eq!(s("Qwen4-35B-A3B-UD-Q6_K_XL.gguf"), Some(114.0));
        assert_eq!(s("qwen4-35b-a3b-ud-q8_k_xl"), None, "the short name may mean either");
        assert_eq!(s("Nano-95B-MXFP4"), Some(30.0));
        assert_eq!(s("Nano-95Bx-MXFP4"), None);
    }

    #[test]
    fn drives_and_the_kept_choice() {
        assert_eq!((drive(r"e:\Models\a.gguf"), drive("a.gguf")), ("E:".into(), String::new()));
        assert!(SortBy::ALL.iter().all(|s| SortBy::from_key(&s.key()) == *s));
        assert_eq!(SortBy::from_key("colour"), SortBy::Name);
    }
}
