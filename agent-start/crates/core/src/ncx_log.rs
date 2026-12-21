//! What NemoChonk's engine (`ncx`, Strata 0.1.85) writes about its memory at a start. Its lines are not those of
//! Strata's other engines (core::engine_log), so they are read here. Pure.
//!
//! `[ncx] READY:` is the last line of a load: a run without it never finished and is not read. The pinned RAM figure
//! is what that start took of the RAM that was free then, not what the model needs; it is read, never used as a need.

use crate::engine_log::{parse_stamp, runs};
use crate::fit_answer::Day;

/// One finished start.
#[derive(Debug, Clone, PartialEq)]
pub struct NcxRun {
    pub day: Option<Day>,
    /// the model file's name, as in the start line
    pub model: String,
    pub ctx: Option<i64>,
    /// `--vision FILE` / `--dmtp5 FILE` were given, and the mode the pictures are read in ("cpu", "gpu", "")
    pub vision: bool,
    pub vision_mode: String,
    pub dmtp5: bool,
    /// GiB: experts held on the card, RAM pinned, VRAM in use once ready and the card's whole VRAM
    pub experts_vram: f64,
    pub pinned: Option<f64>,
    pub vram_used: f64,
    pub vram_total: f64,
}

/// The number right after `mark`, before ` GiB`.
fn gib_after(s: &str, mark: &str) -> Option<f64> {
    let rest = &s[s.find(mark)? + mark.len()..];
    let n = crate::pyutil::digits_dots(rest.as_bytes());
    rest[n..].starts_with(" GiB").then(|| rest[..n].parse().ok()).flatten()
}

/// The value after a flag in a start line. A path with a space in it ends at the next ` --`.
pub fn flag_value<'a>(line: &'a str, flag: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {flag} "))? + flag.len() + 2;
    let rest = &line[at..];
    Some(rest[..rest.find(" --").unwrap_or(rest.len())].trim())
}

fn read(block: &str) -> Option<NcxRun> {
    let start = block.lines().next()?.trim_end();
    let ready = block.lines().find(|l| l.starts_with("[ncx] READY:"))?;
    let used = ready.split_once("GPU used ")?.1;
    let pool = block.lines().find(|l| l.starts_with("[ncx] experts:"));
    let day = start.strip_prefix("[strata] ").and_then(|s| parse_stamp(s.get(..19)?));
    Some(NcxRun {
        day: day.map(|d| Day { year: d.year, month: d.month, day: d.day }),
        model: crate::ntpath::basename(flag_value(start, "--model")?).to_string(),
        ctx: flag_value(start, "--ctx").and_then(|v| v.parse().ok()),
        vision: flag_value(start, "--vision").is_some(),
        vision_mode: flag_value(start, "--vision-mode").unwrap_or_default().to_string(),
        dmtp5: flag_value(start, "--dmtp5").is_some(),
        experts_vram: gib_after(ready, "+ experts ")?,
        pinned: pool.and_then(|l| gib_after(l, "pinned RAM ")),
        vram_used: gib_after(used, "")?,
        vram_total: gib_after(used, "GiB of ")?,
    })
}

/// The finished starts in an engine log's text, the latest first.
pub fn finished(text: &str) -> Vec<NcxRun> {
    runs(text).into_iter().rev().filter_map(read).collect()
}

#[cfg(test)]
pub(crate) mod fixtures {
    /// The owner's two starts of 2026-12-21 (Strata 0.1.85), paths stripped.
    pub const ULTRA: &str = include_str!("../../../../tests/fixtures/fit/ncx_ultra.log");
    pub const TUNED: &str = include_str!("../../../../tests/fixtures/fit/ncx_ultra_tuned.log");
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn a_real_start_is_read() {
        let r = finished(TUNED);
        assert_eq!(r, [NcxRun {
            day: Some(Day { year: 2026, month: 12, day: 21 }),
            model: "NemoChonk-Nano-95B-A7B-Ultra.strata".into(),
            ctx: Some(262_144),
            vision: false,
            vision_mode: String::new(),
            dmtp5: false,
            experts_vram: 6.11,
            pinned: Some(39.12),
            vram_used: 15.89,
            vram_total: 15.89,
        }]);
        let r = finished(ULTRA);
        assert_eq!((r[0].experts_vram, r[0].pinned), (5.38, Some(42.17)));
    }

    #[test]
    fn the_latest_comes_first_and_an_unfinished_run_is_left_out() {
        let cut = TUNED[..TUNED.find("[ncx] READY").unwrap()].to_string();
        assert_eq!(finished(&cut), []);
        let all = format!("{ULTRA}{TUNED}{cut}");
        assert_eq!(finished(&all).iter().map(|r| r.experts_vram).collect::<Vec<_>>(), [6.11, 5.38]);
    }

    #[test]
    fn a_line_that_reads_differently_is_no_run() {
        for (from, to) in [("GPU used 15.89 GiB", "GPU used much"), ("+ experts 6.11 GiB (pool) +", "+"),
                           ("[ncx] READY", "[ncx] ready"), ("6.11 GiB (pool)", "6258 MiB (pool)"), (" --model ", " -m ")] {
            let t = TUNED.replace(from, to);
            assert_ne!(t, TUNED, "{from}");
            assert_eq!(finished(&t), [], "{from}");
        }
    }

    #[test]
    fn a_path_with_spaces_is_one_value() {
        let l = r"x: strata-nemochonk.exe --serve --model C:\my models\a b.strata --ctx 4096";
        assert_eq!(flag_value(l, "--model"), Some(r"C:\my models\a b.strata"));
        assert_eq!((flag_value(l, "--ctx"), flag_value(l, "--vision")), (Some("4096"), None));
    }
}
