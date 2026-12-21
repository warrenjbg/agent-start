//! What Basalt's past starts on this PC say about the RAM a model needs: the lines `basalt serve` prints at each
//! start, read from Agent Start's own start logs (Basalt 0.10.0, c75d63a71). For the models Basalt's planner has no
//! plan for (Mistral 5 Nano). Pure: the app crate hands in the logs' text.
//!
//! A start that ran short of RAM says how much of the model it left on the SSD, so the RAM for a full load is what
//! was free plus that. Basalt keeps less for itself when more is free (its floor was 8.0 GiB with 42.8 GiB free and
//! 5.9 with 47.2), so the start that had about as much free as now answers. Only a finished load of the same model
//! with the same memory settings counts; the RAM reserve is the one setting that can be adjusted for (it is added as
//! it is). A line that is not recognised is no answer.

use std::collections::BTreeMap;

use crate::basalt_launch::{self as bl, flag_name};
use crate::basalt_plan::{PASS_SWITCH, PASS_VALUE, ram_reserve_gib};
use crate::fit_answer::{
    Amount, Answer, Day, Loaded, Source, Speed, Verdict, speed_like, usual_speed,
};

/// This many of the latest usable starts are looked at: older ones may be of another Basalt.
pub const LATEST: usize = 10;

/// One finished load.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// "Mistral-5-Nano-Preview MXFP4"
    pub model: String,
    /// its start line's settings: name -> value ("" for a switch)
    pub items: BTreeMap<String, String>,
    /// GiB of RAM free at the start, kept free by it, left on the SSD, and held
    pub free: f64,
    pub floor: f64,
    pub ssd: f64,
    pub ram: f64,
    /// GiB on the cards (None: the line does not say)
    pub vram: Option<f64>,
    /// the usual speed of the replies since (None: none long enough yet)
    pub tps: Option<f64>,
}

const TAG: &str = "[server] ";

/// The number before `unit` at the start of `s`, in GiB.
fn size(s: &str) -> Option<f64> {
    let s = s.trim_start();
    let n = crate::pyutil::digits_dots(s.as_bytes());
    let v: f64 = s[..n].parse().ok()?;
    let rest = s[n..].trim_start();
    if rest.starts_with("GiB") {
        Some(v)
    } else if rest.starts_with("MiB") {
        Some(v / 1024.0)
    } else {
        None
    }
}

/// The cards' share of the "loaded" line: "cuda0=4.2GiB cuda1=..." added up.
fn on_cards(line: &str) -> Option<f64> {
    let parts = line.split_whitespace().filter(|w| w.starts_with("cuda"));
    let sizes: Option<Vec<f64>> = parts.map(|w| w.split_once('=').and_then(|(_, v)| size(v))).collect();
    sizes.filter(|v| !v.is_empty()).map(|v| v.iter().sum())
}

/// "s1 done  pp=15918/0c 11.4s 1396t/s  tg=661 58.8t/s  ...": (661, 58.8).
fn reply(line: &str) -> Option<(u64, f64)> {
    let (slot, rest) = line.split_once(" done ")?;
    let n = slot.strip_prefix('s')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut words = rest.split_whitespace().skip_while(|w| !w.starts_with("tg="));
    let tokens = words.next()?.strip_prefix("tg=")?.parse().ok()?;
    let tps = words.next()?.strip_suffix("t/s")?.parse::<f64>().ok()?;
    (tps.is_finite() && tps > 0.0).then_some((tokens, tps))
}

/// The latest finished load in one start log. None: none finished, or a line reads differently than expected.
pub fn read_run(text: &str) -> Option<Run> {
    let lines: Vec<&str> = text.lines().filter_map(|l| l.trim_end().strip_prefix(TAG)).collect();
    // "loaded   42.1GiB 10.7s  cuda0=4.2GiB ram=37.9GiB": the load is over; a later, unfinished one does not count
    let done = lines.iter().rposition(|l| l.strip_prefix("loaded ").is_some_and(|r| size(r).is_some()))?;
    let ram = lines[done].split_whitespace().find_map(|w| w.strip_prefix("ram=")).and_then(size)?;
    let first = lines[..done].iter().rposition(|l| l.starts_with("ram ") && l.contains(" floor "))?;
    // "ram      floor 11.0 GiB of 47.5 GiB free"
    let (floor, free) = lines[first].split_once(" floor ")?.1.split_once(" of ")?;
    if !free.trim_end().ends_with("free") {
        return None;
    }
    // "warning: 2660 experts on SSD (8.3 GiB) · free 8.3 GiB RAM, or ..."
    let ssd = match lines[first..done].iter().find(|l| l.contains(" on SSD")) {
        Some(l) => size(l.split_once(" on SSD (")?.1)?,
        None => 0.0,
    };
    let (model, rest) = lines[..first].iter().rev().find_map(|l| l.split_once("  ctx="))?;
    let items = format!("ctx={rest}")
        .split_whitespace()
        .map(|w| w.split_once('=').unwrap_or((w, "")))
        .map(|(k, v)| (k.to_string(), v.trim_end_matches("MiB").trim_end_matches("GiB").to_string()))
        .collect();
    let replies: Vec<(u64, f64)> = lines[done..].iter().filter_map(|l| reply(l)).collect();
    Some(Run {
        model: model.trim().to_string(),
        items,
        free: size(free)?,
        floor: size(floor)?,
        ssd,
        ram,
        vram: on_cards(lines[done]),
        tps: usual_speed(&replies),
    })
}

/// Where the model of the start this log is of went. None: the load has not finished, its lines read differently, or
/// it is another model's; nor once Basalt unloaded it (after a while without requests).
pub fn loaded(text: &str, pack: &str) -> Option<Loaded> {
    let r = read_run(text)?;
    let last = text.lines().rev().find(|l| l.contains("[server] loaded ") || l.contains("[server] model unloaded"))?;
    if last.contains("unloaded") {
        return None;
    }
    let name = bare(crate::ntpath::basename(pack).rsplit_once('.')?.0);
    (bare(&r.model) == name).then_some(Loaded {
        vram: r.vram,
        ram: Some(r.ram),
        ssd: Some(r.ssd),
        tps: r.tps,
        ..Loaded::default()
    })
}

/// The name the start line shows a flag under (`label` in Basalt's data/flags.toml, else the flag without its unit).
fn shown_as(flag: &str) -> &str {
    match flag {
        bl::CTX_FLAG => "ctx",
        "--conversation-cache-mib" => "ram-cache",
        bl::RESERVE_FLAG => "reserve",
        f => f.trim_start_matches("--").trim_end_matches("-mib").trim_end_matches("-gib"),
    }
}

/// Whether a run started with the memory settings of `launch`; the RAM reserve is left out (it is adjusted for).
fn same_settings(run: &Run, launch: &[String]) -> bool {
    let value = |f: &str| bl::values(launch, f).pop().map(|v| v.unwrap_or_default().trim().to_string());
    let plain = PASS_VALUE.iter().all(|f| match *f {
        bl::RAM_RESERVE_FLAG => true,
        // the start line shows the window the engine runs, not the flag
        bl::SPEC_FLAG => value(f).is_none_or(|v| {
            run.items.get("requested-spec").or(run.items.get("verify-window")).is_some_and(|w| *w == v)
        }),
        f => run.items.get(shown_as(f)) == value(f).as_ref(),
    });
    let switches = PASS_SWITCH.iter().filter(|f| **f != bl::VISION_FLAG)
        .all(|f| run.items.contains_key(shown_as(f)) == launch.iter().any(|a| flag_name(a) == *f));
    let vision = match (run.items.get("vision").map(String::as_str), bl::vision_of(launch).as_deref()) {
        (None, None) => true,
        (Some("cpu"), Some("cpu")) => true,
        (Some(g), Some("dynamic")) => g.starts_with("gpu"),
        (Some(g), Some(n)) => g.strip_prefix("gpu") == Some(n),
        _ => false,
    };
    plain && switches && vision
}

/// Letters and digits only: a pack's file name and the name in the start line differ in their separators.
fn bare(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The RAM answer for `launch` from the start logs (`logs`: the day and text of each, the latest first) with
/// `avail_gib` free. None: no start of this model with these settings.
pub fn measured(logs: &[(Day, String)], launch: &[String], avail_gib: f64, vram_free_gib: Option<f64>)
    -> Option<Answer> {
    let pack = bl::pack_of(launch)?;
    let name = bare(crate::ntpath::basename(&pack).rsplit_once('.')?.0);
    let reserve = ram_reserve_gib(launch)?;
    let mut speeds = Vec::new();
    // the start with the free RAM nearest to now's: (how far off, its free, its need, its day, reserve differed)
    let mut nearest: Option<(f64, f64, f64, Day, bool)> = None;
    let mut runs = 0;
    for (day, text) in logs {
        let Some(run) = read_run(text).filter(|r| bare(&r.model) == name && same_settings(r, launch)) else { continue };
        let then = match run.items.get("ram-reserve") {
            None => crate::basalt_plan::DEFAULT_RAM_RESERVE_MIB,
            Some(v) => match v.parse::<f64>() {
                Ok(v) => v,
                Err(_) => continue,
            },
        } / 1024.0;
        // a start that left nothing on the SSD needed no more than was free, nor than it held and kept free
        let need = if run.ssd > 0.0 { run.free + run.ssd } else { run.free.min(run.ram + run.floor) };
        speeds.extend(run.tps.filter(|_| run.ssd > 0.0).map(|tps| Speed { tps, missing: run.ssd, on: Some(*day) }));
        let off = (run.free - avail_gib).abs();
        // as near as another one (within float rounding): the later start stays
        if nearest.is_none_or(|(o, ..)| off + 1e-9 < o) {
            nearest = Some((off, run.free, (need + reserve - then).max(0.0), *day, (reserve - then).abs() > 1e-9));
        }
        runs += 1;
        if runs == LATEST {
            break;
        }
    }
    let (off, from, need, day, shifted) = nearest?;
    let on = Some(day);
    let notes = if off > 5.0 { vec![format!("Based on a start with {from:.1} GB free")] } else { Vec::new() };
    Some(Answer {
        verdict: if need <= avail_gib {
            Verdict::Ram
        } else {
            Verdict::Ssd.at(speed_like(&speeds, need - avail_gib))
        },
        vram: Amount { need: None, free: vram_free_gib, about: true },
        ram: Amount { need: Some(need), free: Some(avail_gib), about: true },
        largest: None,
        source: if shifted { Source::Adjusted { runs: 1, on } } else { Source::Measured { runs: 1, on } },
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from the owner's start logs (2026-12-20; paths and the request lines left out).
    const LOG: &str = include_str!("../../../../tests/fixtures/fit/basalt_start_nano.log");

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    const LAUNCH: &str = r"serve D:\m\Mistral-5-Nano-Preview-MXFP4.basalt --host 127.0.0.1 --port 8090
        --max-context 262144 --conversation-cache-mib 768 --spec 0 --ram-reserve-mib 6144 --kv int8
        --vram-reserve-mib 256 --pool-workers 8 --vision dynamic";

    fn day(d: u32) -> Day {
        Day { year: 2026, month: 12, day: d }
    }

    /// The fixture as if `free` GiB had been free and `ssd` GiB left on the SSD.
    fn log(free: &str, ssd: &str) -> String {
        LOG.replace("47.5 GiB free", &format!("{free} GiB free")).replace("SSD (8.3 GiB)", &format!("SSD ({ssd} GiB)"))
    }

    fn need(logs: &[(Day, String)], launch: &str) -> Option<f64> {
        measured(logs, &v(launch), 47.5, None)?.ram.need
    }

    #[test]
    fn a_real_start_is_read() {
        let r = read_run(LOG).unwrap();
        assert_eq!((r.free, r.floor, r.ssd, r.ram), (47.5, 11.0, 8.3, 37.9));
        assert_eq!(r.model, "Mistral-5-Nano-Preview MXFP4");
        assert_eq!((r.items["ctx"].as_str(), r.items["ram-cache"].as_str()), ("262144", "768"));
    }

    #[test]
    fn the_need_is_what_was_free_and_what_went_to_the_ssd() {
        let logs = [(day(20), log("44.5", "11.2")), (day(19), LOG.to_string()), (day(18), log("46.5", "9.2"))];
        let a = measured(&logs, &v(LAUNCH), 47.5, Some(15.0)).unwrap();
        assert_eq!(a.verdict, Verdict::Ssd);
        assert!((a.ram.need.unwrap() - 55.8).abs() < 0.01, "{a:?}");
        assert_eq!(a.source, Source::Measured { runs: 1, on: Some(day(19)) }, "the start it is from");
        assert_eq!((a.vram.need, a.vram.free), (None, Some(15.0)), "the VRAM is not in the log: not reported");
        assert_eq!(measured(&logs, &v(LAUNCH), 56.0, None).unwrap().verdict, Verdict::Ram);
        // a start with far less free says nothing about now
        let odd = [(day(20), log("12.0", "1.0")), (day(19), LOG.to_string()), (day(18), LOG.to_string())];
        assert!((need(&odd, LAUNCH).unwrap() - 55.8).abs() < 0.01);
    }

    /// The owner's starts of 2026-12-21, the latest first: (free, left on the SSD).
    const STARTS: [(f64, f64); 4] = [(44.6, 8.2), (47.2, 3.5), (45.3, 7.1), (42.8, 9.9)];

    #[test]
    fn the_start_with_about_as_much_free_answers() {
        let logs = STARTS.map(|(free, ssd)| (day(21), log(&free.to_string(), &ssd.to_string())));
        let short = |gib: f64| measured(&logs, &v(LAUNCH), gib, None).unwrap().ram.need.unwrap() - gib;
        for (free, ssd) in STARTS {
            assert!((short(free) - ssd).abs() < 0.01, "{free} GiB free: {}", short(free));
        }
        // the start of 14:18, not among them, left 8.5 GiB there
        assert!((short(44.3) - 8.5).abs() < 0.11, "{}", short(44.3));
        // as near to two: the later one (also when decimal subtraction differs by 1e-15)
        let two = [(day(21), log("46.0", "5.0")), (day(20), log("48.0", "4.0"))];
        assert!((need(&two, LAUNCH).unwrap() - 52.0).abs() < 0.01, "47.5 is nearer to 48.0");
        assert!((measured(&two, &v(LAUNCH), 47.0, None).unwrap().ram.need.unwrap() - 51.0).abs() < 0.01);
        let dec = [(day(21), log("45.2", "7.0")), (day(20), log("44.6", "8.0"))];
        assert!((measured(&dec, &v(LAUNCH), 44.9, None).unwrap().ram.need.unwrap() - 52.2).abs() < 0.01);
        // far from the nearest past start: noted in Details
        let far = measured(&logs, &v(LAUNCH), 60.0, None).unwrap();
        assert_eq!(far.notes, ["Based on a start with 47.2 GB free"]);
        assert!(measured(&logs, &v(LAUNCH), 45.0, None).unwrap().notes.is_empty());
    }

    #[test]
    fn a_start_with_all_of_it_in_ram_needed_no_more_than_was_free() {
        let full: String = LOG.lines().filter(|l| !l.contains("on SSD")).map(|l| format!("{l}\n")).collect();
        assert_eq!(need(&[(day(20), full.clone())], LAUNCH), Some(47.5));
        let roomy = full.replace("47.5 GiB free", "90.0 GiB free");
        assert!((need(&[(day(20), roomy)], LAUNCH).unwrap() - 48.9).abs() < 0.01, "held + kept free");
    }

    /// Trimmed from the owner's start of 2026-12-21 10:45: 9.9 GiB on the SSD, then its first replies.
    const REPLIES: &str = include_str!("../../../../tests/fixtures/fit/basalt_start_nano_replies.log");
    const PACK: &str = r"D:\m\Mistral-5-Nano-Preview-MXFP4.basalt";

    #[test]
    fn the_running_start_says_where_the_model_went() {
        let l = loaded(REPLIES, PACK).unwrap();
        assert_eq!((l.vram, l.ram, l.ssd, l.tps), (Some(4.2), Some(36.2), Some(9.9), Some(60.0)));
        assert_eq!(loaded(REPLIES, r"D:\m\Another.basalt"), None, "another model's log says nothing");
        assert_eq!(loaded(LOG, PACK).unwrap().tps, None, "no reply yet");
        let cut = &REPLIES[..REPLIES.find("[server] loaded ").unwrap()];
        assert_eq!(loaded(cut, PACK), None, "still loading");
        let gone = format!("{REPLIES}[server] model unloaded, the next request loads it\n");
        assert_eq!(loaded(&gone, PACK), None, "unloaded");
        assert!(loaded(&format!("{gone}{REPLIES}"), PACK).is_some(), "and loaded again");
        for bad in ["s1 done  pp=1/0c 1.0s  tg=many 58.8t/s", "s1 done  pp=1/0c", "s1 done  tg=661 fast", "all done "] {
            assert_eq!(reply(bad), None, "{bad}");
        }
        assert_eq!(on_cards("loaded   60.0GiB  cuda0=4.0GiB cuda1=5.5GiB ram=50.5GiB"), Some(9.5));
        assert_eq!(on_cards("loaded   60.0GiB  cuda0=some ram=50.5GiB"), None);
    }

    #[test]
    fn a_past_speed_is_said_for_about_as_much_on_the_ssd() {
        let logs = [(day(21), REPLIES.to_string())];
        let free = |gib: f64| measured(&logs, &v(LAUNCH), gib, None).unwrap().verdict;
        let need = need(&logs, LAUNCH).unwrap();
        let at = Speed { tps: 60.0, missing: 9.9, on: Some(day(21)) };
        assert_eq!(free(need - 9.5), Verdict::SsdAt(at));
        assert_eq!(free(need - 11.5), Verdict::Ssd, "more than 1 GiB off");
        assert_eq!(free(need - 7.0), Verdict::Ssd);
        assert_eq!(free(need + 0.1), Verdict::Ram);
    }

    #[test]
    fn another_reserve_is_adjusted_for() {
        let logs = [(day(20), LOG.to_string())];
        let a = measured(&logs, &v(&LAUNCH.replace("6144", "10240")), 47.5, None).unwrap();
        assert!((a.ram.need.unwrap() - 59.8).abs() < 0.01);
        assert_eq!(a.source, Source::Adjusted { runs: 1, on: Some(day(20)) });
        // no flag: Basalt's own 2 GiB
        let a = need(&logs, &LAUNCH.replace("--ram-reserve-mib 6144", "")).unwrap();
        assert!((a - 51.8).abs() < 0.01, "{a}");
        // a huge past reserve lowered: never negative
        let huge = [(day(20), LOG.replace("ram-reserve=6144MiB", "ram-reserve=65536MiB"))];
        let a = need(&huge, &LAUNCH.replace("--ram-reserve-mib 6144", "")).unwrap();
        assert_eq!(a, 0.0, "{a}");
    }

    #[test]
    fn other_settings_or_another_model_are_no_measurement() {
        let logs = [(day(20), LOG.to_string())];
        assert!(need(&logs, LAUNCH).is_some());
        for (from, to) in [("262144", "131072"), ("int8", "fp16"), ("--vision dynamic", ""), ("dynamic", "cpu"),
                           ("--vram-reserve-mib 256", "--vram-reserve-mib 3000"), ("--kv int8", ""),
                           ("cache-mib 768", "cache-mib 0"), ("--spec 0", "--spec 2"), ("Nano-Preview", "Nano-2"),
                           ("--kv int8", "--kv int8 --mmap-experts"), ("6144", "lots")] {
            let other = LAUNCH.replace(from, to);
            assert_ne!(other, LAUNCH);
            assert_eq!(need(&logs, &other), None, "{from} -> {to}");
        }
    }

    #[test]
    fn a_start_that_did_not_finish_or_reads_differently_is_no_measurement() {
        let cut = |at: &str| LOG[..LOG.find(at).unwrap()].to_string();
        let failed = "error: uv trampoline failed to spawn Python child process\n".to_string();
        for bad in [String::new(), failed, cut("[server] loaded "), cut("[server] placed   ram"),
                    LOG.replace("floor", "level"), LOG.replace("on SSD (8.3 GiB)", "on SSD (some)"),
                    LOG.replace("ram=37.9GiB", ""), LOG.replace("  ctx=", " ctx:")] {
            assert_eq!(read_run(&bad), None, "{bad}");
        }
        // unloaded, then a second load that has not ended: the first one is the measurement
        let again = format!("{LOG}{}", cut("[server] loaded ").replace("47.5", "20.0"));
        assert_eq!(read_run(&again).unwrap().free, 47.5);
    }
}
