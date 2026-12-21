//! Basalt's own memory planner: the arguments of `basalt.exe --model <pack> --serve <flags> --gpu-plan`, and the
//! one line of JSON it answers with (docs/configuration/gpus.md, "What fits", of Basalt 0.10.0, c75d63a71). Pure:
//! `fit_check::gate_basalt` decides whether it may run, the system crate's fit_run runs it.
//!
//! The direct form is used, not `basalt serve … --gpu-plan`: the server's plan only runs this same command
//! (serve/engine/vision.py, `model_plan`), behind a Python process of its own that would have to be ended too.
//!
//! The flags come from the row's own launch arguments through an ALLOW-list: those that change the memory are passed
//! on, those known not to are dropped (an API key among them), and any other one means no answer, with its name: a
//! plan that leaves out a flag nobody here knows could be wrong.

use serde_json::Value;

use crate::basalt_launch::{self as bl, flag_name};
use crate::fit_answer::{Amount, Answer, GIB, Source, Verdict};

pub const PLAN_FLAG: &str = "--gpu-plan";
/// The Basalt the flags and the answer were last compared with.
pub const CHECKED_VERSION: &str = "0.10.0 (c75d63a71)";
/// `--ram-reserve-mib` when it is not given (docs/configuration/index.md).
pub const DEFAULT_RAM_RESERVE_MIB: f64 = 2048.0;

/// Flags with a value that change what the start takes.
pub const PASS_VALUE: [&str; 18] = [
    "--max-context", "--kv", "--kv-resident", "--kv-pool", "--gpu", "--gpu-mode", "--gpu-share",
    "--vram-reserve-mib", "--ram-reserve-mib", "--peer-reserve-mib", "--expert-cache", "--ple-io", "--spec",
    "--drafter", "--max-running", "--conversation-cache-mib", "--checkpoint-pool-mib", "--resident-budget-gib",
];
/// The same, without a value. (`--vision` is the launcher's `--vision dynamic`.)
pub const PASS_SWITCH: [&str; 5] =
    ["--vision", "--mmap-experts", "--resident-experts", "--resident-cpu-experts", "--vram-elastic"];
/// Flags with a value that do not change it: where the server listens, how words are picked, its keys and files.
const DROP_VALUE: [&str; 27] = [
    "--host", "--port", "--api-key", "--alias", "--cors-origin", "--pool-workers", "--pool-affinity",
    "--temperature", "--top-p", "--top-k", "--min-p", "--seed", "--repetition-penalty", "--presence-penalty",
    "--frequency-penalty", "--cost-in", "--cost-out", "--cost-cache-write", "--cost-cache-hit", "--grammar",
    "--more-samplers", "--script-filter", "--stall-seconds", "--conversation-cache-dir",
    "--conversation-cache-disk-mib", "--conversation-idle-seconds", "--expert-profile",
];

/// A flag's value as Basalt writes them: a word, a number or a list of them. Never a path, a quote or a space.
pub fn plain_value(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && !v.starts_with('-')
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b',' | b':' | b'_' | b'-'))
}

/// What the plan is asked, and what it will leave out.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanCall {
    pub args: Vec<String>,
    pub notes: Vec<String>,
    /// the RAM the start leaves free
    pub reserve_gib: f64,
}

/// `--ram-reserve-mib` of a launch, in GiB. None: a value that is no number.
pub fn ram_reserve_gib(launch: &[String]) -> Option<f64> {
    let mib = match bl::values(launch, bl::RAM_RESERVE_FLAG).pop() {
        None => DEFAULT_RAM_RESERVE_MIB,
        Some(v) => v?.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)?,
    };
    Some(mib / 1024.0)
}

/// The planner's arguments for a launch (`serve <pack> …`, the arguments after basalt.exe). Err: why it cannot be
/// asked, in words for the row; no value is ever repeated there (it could be a key).
pub fn plan_call(launch: &[String]) -> Result<PlanCall, String> {
    let pack = bl::pack_of(launch).ok_or("No Basalt model file is set")?;
    let mut args = vec!["--model".to_string(), pack, "--serve".to_string()];
    let mut notes = Vec::new();
    let mut vision = None;
    // after `serve`, and the pack when it is the first word
    let mut i = if launch.get(1).is_some_and(|a| !a.starts_with('-')) { 2 } else { 1 };
    while i < launch.len() {
        let tok = launch[i].as_str();
        let name = flag_name(tok);
        let inline = tok.strip_prefix(name).and_then(|r| r.strip_prefix('=')).map(str::to_string);
        let own = usize::from(inline.is_none()); // the value is the next argument
        let odd = || format!("{name} has a value that is not known here");
        let value = || inline.clone().or_else(|| launch.get(i + 1).cloned());
        if name == bl::MODEL_FLAG || DROP_VALUE.contains(&name) {
            i += 1 + own;
        } else if name == bl::VISION_FLAG {
            // alone (nothing or another flag after it): on, with Basalt's own choice, as `bl::vision_of` reads it
            let mode = value().filter(|v| inline.is_some() || !v.starts_with("--"));
            i += 1 + if mode.is_some() { own } else { 0 };
            vision = Some(mode.unwrap_or_default().trim().to_ascii_lowercase());
        } else if PASS_VALUE.contains(&name) {
            let v = value().filter(|v| plain_value(v)).ok_or_else(odd)?;
            args.extend([name.to_string(), v]);
            i += 1 + own;
        } else if PASS_SWITCH.contains(&name) && inline.is_none() {
            args.push(name.to_string());
            i += 1;
        } else if name.strip_prefix("--").is_some_and(|n| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return Err(format!("{name} is not known here, so a plan could be wrong"));
        } else {
            return Err("The launch has an argument that is not known here".into());
        }
    }
    let reserve_gib =
        ram_reserve_gib(launch).ok_or_else(|| format!("{} has a value that is not known here", bl::RAM_RESERVE_FLAG))?;
    match vision.as_deref() {
        None | Some("off") => {}
        Some("" | "dynamic") => args.push(bl::VISION_FLAG.into()),
        Some(_) => notes.push("The picture reader's own memory is not counted".into()),
    }
    args.push(PLAN_FLAG.into());
    Ok(PlanCall { args, notes, reserve_gib })
}

/// More bytes than any PC has: not a figure of a plan.
const MAX_BYTES: f64 = 1e15;

/// A byte count of the plan, in GiB.
fn bytes(v: &Value, key: &str) -> Option<f64> {
    v.get(key)?.as_f64().filter(|n| (0.0..=MAX_BYTES).contains(n)).map(|n| n / GIB)
}

/// A sentence of Basalt's, on one line and not too long.
fn said(v: Option<&Value>) -> Option<String> {
    let s: String = v?.as_str()?.chars().map(|c| if c.is_control() { ' ' } else { c }).take(240).collect();
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The one JSON object in the planner's stdout.
fn one_json(stdout: &str) -> Option<Value> {
    let mut lines = stdout.lines().map(str::trim).filter(|l| l.starts_with('{'));
    let (Some(line), None) = (lines.next(), lines.next()) else { return None };
    serde_json::from_str(line).ok()
}

fn odd() -> Answer {
    Answer::unknown("Basalt's answer could not be read")
}

/// What a run that failed (exit code 2) says: its `error` and nothing else, whatever figures stand beside it.
pub fn read_refusal(stdout: &str) -> Answer {
    one_json(stdout).and_then(|p| said(p.get("error"))).map_or_else(odd, |e| Answer::unknown(format!("Basalt: {e}")))
}

/// The planner's answer (its stdout after a run that ended with 0) to `call`. Anything that does not read exactly
/// as documented is "Can't tell".
pub fn read_plan(stdout: &str, call: &PlanCall) -> Answer {
    let Some(plan) = one_json(stdout) else { return odd() };
    if let Some(e) = said(plan.get("error")) {
        return Answer::unknown(format!("Basalt: {e}"));
    }
    match plan.get("memory") {
        Some(Value::Null) => Answer::unknown(match said(plan.get("memory_reason")) {
            Some(why) => format!("Basalt has no plan for this model: {why}"),
            None => "Basalt has no plan for this model".into(),
        }),
        Some(m @ Value::Object(_)) => read_memory(m, call).unwrap_or_else(odd),
        _ => odd(),
    }
}

fn read_memory(mem: &Value, call: &PlanCall) -> Option<Answer> {
    let cards = mem.get("cards")?.as_array()?;
    let sum = |key: &str| cards.iter().map(|c| bytes(c, key)).sum::<Option<f64>>();
    let mut notes = call.notes.clone();
    let largest = mem.get("kv").and_then(Value::as_str)
        .and_then(|kv| mem.get("largest_context")?.get(kv)?.get("starts")?.as_i64());
    let amount = |need, free| Amount { need, free, about: true };
    let host = |key: &str| mem.get("host").and_then(|h| bytes(h, key));
    let fine = match mem.get("verdict")?.as_str()? {
        "fits" => Verdict::Vram,
        "ram" => Verdict::Ram,
        "no" => {
            // a refused start may leave its figures out: what is there is shown
            notes.extend(said(mem.get("why")));
            let vram = if cards.is_empty() { Amount::default() } else { amount(sum("used"), sum("free")) };
            let ram = amount(host("total"), host("available"));
            return Some(Answer { verdict: Verdict::No, vram, ram, largest, source: Source::Basalt, notes });
        }
        _ => return None,
    };
    if cards.is_empty() {
        return None;
    }
    let vram = amount(Some(sum("used")?), Some(sum("free")?));
    let (total, available) = (host("total")?, host("available")?);
    // the plan's verdict does not say that the RAM is enough: what the start holds and what it must leave free is
    // compared with what is free now
    let need = total + call.reserve_gib;
    let short = need - available;
    if call.reserve_gib > 0.0 {
        notes.push(format!("RAM includes the {:.1} GB Basalt leaves free", call.reserve_gib));
    }
    Some(Answer {
        verdict: if short > 0.0 { Verdict::Short(short) } else { fine },
        vram,
        ram: amount(Some(need), Some(available)),
        largest,
        source: Source::Basalt,
        notes,
    })
}

#[cfg(test)]
mod tests;
