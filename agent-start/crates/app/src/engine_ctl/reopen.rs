//! Close-apps sweep selection, off-state preview formatting, and reopening closed apps after Turn off for
//! [`EngineCtl`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_start_core::detector::App;
use agent_start_core::ram_plan::{self, RamPlan};
use agent_start_core::sweep::{LaunchRecord, Seen, classify, launch_plan, select};
use agent_start_system::sweep::CloseResult;

use super::{EngineCtl, Ev, Ui};

/// The list the user ticks before a start ("Free up RAM first?").
pub struct SweepChoice {
    pub seen: Seen,
    /// (pid, create time, name, RAM MB, ticked), biggest first
    pub rows: Vec<(u32, f64, String, f64, bool)>,
    /// each row's VRAM and whether it has windows (closing it may lose unsaved work)
    pub extras: Vec<SweepExtra>,
    /// the RAM plan the ticks were made from (the verdict line re-checks it as the user ticks), and whether the
    /// model's needs were measured (else no full-RAM promise: "May need SSD mode")
    pub plan: Option<RamPlan>,
    pub sure: bool,
}

/// What a row shows besides its name and RAM.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepExtra {
    pub vram_mb: Option<f64>,
    pub unsaved: bool,
    /// the exe's path, for the list's display name only (read from its version info; never matched or run)
    pub exe: String,
}

impl SweepExtra {
    pub fn of(a: &App) -> Self {
        Self { vram_mb: a.vram_mb, unsaved: !a.hwnds.is_empty() || a.category == "window", exe: a.exe.clone() }
    }
}

impl SweepChoice {
    /// The close button states its cost ("Close 3 & start · 5.2 GB"; none ticked: off), and the one verdict line
    /// under the heading, from the corrected prediction as the user ticks: (text, warn).
    pub fn live(&self) -> (String, bool, Option<(String, bool)>) {
        let picked: Vec<_> = self.rows.iter().filter(|r| r.4).collect();
        let freed: f64 = picked.iter().map(|r| r.3).sum();
        let gb = |mb: f64| ram_plan::format_gb(Some(mb));
        let button = if picked.is_empty() {
            "Close & start".to_string()
        } else {
            format!("Close {} & start · {}", picked.len(), gb(freed))
        };
        let line = self.plan.as_ref().map(|r| {
            let short = r.need_mb - r.available_mb - freed;
            if short > 0.0 {
                (format!("~{} short: will read from SSD", gb(short)), true)
            } else if !self.sure {
                ("May need SSD mode".to_string(), true)
            } else if r.enough_now {
                ("Enough RAM for full speed".to_string(), false)
            } else {
                ("Enough RAM for full speed once these close".to_string(), false)
            }
        });
        (button, !picked.is_empty(), line)
    }
}

/// A preview scan while off runs at most this often (the window on screen only).
const PREVIEW_S: f64 = 30.0;

/// The Off block's "Closes … first" line: the apps Turn on would close (the RAM plan's ticks, else all that could
/// close) as (process name, exe path), their RAM in MB, and whether the scan's RAM plan found enough RAM free now
/// (None: no plan), which the start flow's own rule (EngineCtl::sweep_skipped) reads to tell whether Turn on closes
/// anything at all. Display only: never a close target (a close always works from the start's own fresh scan).
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewApps {
    pub apps: Vec<(String, String)>,
    pub mb: f64,
    pub enough_now: Option<bool>,
}

/// The preview's apps (see PreviewApps). None: nothing could close.
pub fn preview_row(apps: &[App], plan: Option<&RamPlan>) -> Option<PreviewApps> {
    let ticked: Vec<&App> = match plan {
        Some(p) => apps.iter().filter(|a| p.preticked_pids.contains(&i64::from(a.pid))).collect(),
        None => apps.iter().filter(|a| a.preselect).collect(),
    };
    let pool: Vec<&App> = if ticked.is_empty() { apps.iter().collect() } else { ticked };
    if pool.is_empty() {
        return None;
    }
    Some(PreviewApps {
        apps: pool.iter().map(|a| (a.name.clone(), a.exe.clone())).collect(),
        mb: pool.iter().map(|a| a.ram_mb).sum(),
        enough_now: plan.map(|p| p.enough_now),
    })
}

/// An app's name as the window says it: "Brave" for brave.exe (display text only, core::app_names).
pub(super) fn shown_name(process: &str) -> String {
    agent_start_core::app_names::display_name(process, None, None)
}

/// "Brave" / "Brave, Discord" / "Brave, Discord +3 more": two names at most, each short, case kept.
pub fn names_row<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let all: Vec<&str> = names.collect();
    let shown: Vec<String> = all.iter().take(2).map(|n| agent_start_core::text_util::short(n, 20)).collect();
    let more = if all.len() > 2 { format!(" +{} more", all.len() - 2) } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

/// app_workers.format_preview: "2 apps to close · 4.1 GB · Chrome, Discord" (the apps the RAM plan would tick, else
/// all that could close), the names cut to one line with "+2 more".
pub fn format_preview(apps: &[App], plan: Option<&RamPlan>) -> String {
    if apps.is_empty() {
        return "Nothing to close".into();
    }
    let ticked: Vec<&App> = match plan {
        Some(p) => apps.iter().filter(|a| p.preticked_pids.contains(&i64::from(a.pid))).collect(),
        None => apps.iter().filter(|a| a.preselect).collect(),
    };
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let gb = |v: &[&App]| ram_plan::format_gb(Some(v.iter().map(|a| a.ram_mb).sum()));
    let all: Vec<&App> = apps.iter().collect();
    let (head, pool) = if ticked.is_empty() {
        (format!("{} app{} could close · {}", all.len(), s(all.len()), gb(&all)), all)
    } else {
        (format!("{} app{} to close · {}", ticked.len(), s(ticked.len()), gb(&ticked)), ticked)
    };
    let mut shown: Vec<String> = Vec::new();
    for a in &pool {
        let n = agent_start_core::text_util::short(&a.name, 20);
        if !shown.is_empty() && shown.join(", ").len() + n.len() + 10 > 46 {
            break;
        }
        shown.push(n);
    }
    let more = if pool.len() > shown.len() { format!(" +{} more", pool.len() - shown.len()) } else { String::new() };
    format!("{head} · {}{more}", shown.join(", "))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

impl EngineCtl {
    pub fn sweep_toggle(&mut self, i: usize) {
        if let Some(row) = self.sweep.as_mut().and_then(|s| s.rows.get_mut(i)) {
            row.4 = !row.4;
        }
    }

    /// The list's ×. Without a list it was answered already (the window drops it a moment later): nothing to cancel.
    pub fn sweep_cancel(&mut self) {
        if self.sweep.is_none() {
            return;
        }
        self.abandon_queued_switch(); // the start it waited for will not happen
        self.sweep = None;
        self.ui = Ui::Idle;
        if std::mem::take(&mut self.keep_records) {
            self.reopen(); // the start after a model switch was cancelled: the old model's closed apps come back
        }
    }

    /// Start without closing anything (a second answer does nothing, as above).
    pub fn sweep_skip(&mut self) {
        if self.sweep.take().is_none() {
            return;
        }
        self.keep_records = false; // nothing closed now: the kept records stay as they are
        self.start_engine();
    }

    /// Close the ticked apps (only what the shown list had), then start.
    pub fn sweep_go(&mut self) {
        let Some(choice) = self.sweep.take() else { return };
        let ticked: Vec<(u32, f64)> = choice.rows.iter().filter(|r| r.4).map(|r| (r.0, r.1)).collect();
        if ticked.is_empty() {
            self.start_engine();
            return;
        }
        let me = self.worker_view();
        std::thread::spawn(move || {
            let res = match me.scan() {
                Some((fresh, procs)) => {
                    let (targets, refused) = select(&fresh, &procs, &ticked, &choice.seen);
                    let mut r = me.pc.close(&targets);
                    r.failed.extend(refused.into_iter().map(|(n, why)| (n, 0, why)));
                    r
                }
                None => CloseResult {
                    failed: vec![("*".into(), 0, "the process list could not be read; nothing closed".into())],
                    ..Default::default()
                },
            };
            let _ = me.tx.send(Ev::Swept(res));
        });
    }

    /// After Turn off: start again what the last sweep closed (not games; never twice), one per second. The worker
    /// always reports back when it is done (an exit waits for it). With "Reopen closed apps" off, nothing starts by
    /// itself: the apps stay as the one-click Reopen offer, as do the games the worker leaves.
    pub(super) fn reopen(&mut self) {
        if std::mem::take(&mut self.skip_reopen_once) || self.records.is_empty() || !self.reopen_after {
            return; // kept for the offer (a game / idle stop, or reopening is off)
        }
        let records = std::mem::take(&mut self.records);
        self.spawn_reopen(records, false);
    }

    /// main._request_preview: while off (and the window is on screen), at most every PREVIEW_S, a read-only scan
    /// on a worker says what Turn on would offer to close and what the engine needs. Nothing is closed or started.
    pub fn request_preview(&mut self) {
        if self.ui != Ui::Idle || self.preview_busy || self.mgr.is_none() || self.setup_action().is_some()
            || self.failed.is_some()
            || self.crashed.is_some()
            || self.preview_at.is_some_and(|t| t.elapsed().as_secs_f64() < PREVIEW_S)
        {
            return;
        }
        self.preview_at = Some(Instant::now());
        self.preview_busy = true;
        // the fit badge's figures for the configured model (read again only when its files changed)
        if let Some(src) = crate::fit_read::source_of(&self.cfg) {
            self.fits.refresh(vec![src], || {});
        }
        let me = self.worker_view();
        let spawned = std::thread::Builder::new().name("preview".into()).spawn(move || {
            let apps = me.scan().map(|(apps, _)| apps);
            let plan = apps.as_deref().and_then(|a| me.ram_plan(a));
            let need = me.pc.avail_mb().and_then(|a| crate::fit_read::strata_need_now(&me.cfg, a)).map(|n| n.0 * 1024.0);
            let closable = apps.as_ref().map(|a| a.iter().map(|a| a.ram_mb).sum::<f64>());
            let row = apps.as_deref().and_then(|a| preview_row(a, plan.as_ref()));
            let _ = me.tx.send(Ev::Preview(apps.map(|a| format_preview(&a, plan.as_ref())), need, closable, row));
        });
        if spawned.is_err() {
            self.preview_busy = false;
        }
    }

    /// The one-click Reopen offer (main._offer_text): "Reopen Discord" / "Reopen 3 closed apps", while off.
    pub fn reopen_offer(&self) -> Option<String> {
        if self.ui != Ui::Idle || self.reopening > 0 || self.records.is_empty() || self.exit_pending {
            return None;
        }
        // the apps a reopen would skip (elevated, system, gone) are not offered (Python leaves them out too)
        let host = self.pc.host();
        let (auto, manual, _) = classify(&self.records, host.as_ref());
        let first = auto.first().or(manual.first())?;
        Some(match auto.len() + manual.len() {
            1 => {
                let name = shown_name(&first.name);
                format!("Reopen {}", agent_start_core::text_util::short(&name, 26))
            }
            n => format!("Reopen {n} closed apps"),
        })
    }

    /// The "closed last time" card while off: (text, Reopen button shown). The apps the Reopen offer would start
    /// ("Brave was closed last time"), or the reopen's progress while it runs; None: nothing to say. No size: what
    /// the turn-off freed is the engine's memory, not these apps'.
    pub fn closed_row(&self) -> Option<(String, bool)> {
        if self.ui != Ui::Idle || self.exit_pending {
            return None;
        }
        if self.reopening > 0 {
            return self.reopen_progress.clone().map(|p| (p, false));
        }
        self.reopen_offer()?;
        let host = self.pc.host();
        let (auto, manual, _) = classify(&self.records, host.as_ref());
        let shown: Vec<String> = auto.iter().chain(manual.iter()).map(|r| shown_name(&r.name)).collect();
        let names = names_row(shown.iter().map(String::as_str));
        let verb = if auto.len() + manual.len() == 1 { "was" } else { "were" };
        Some((format!("{names} {verb} closed last time"), true))
    }

    /// The offer was clicked: exactly these apps start again, games included (the user asked), one per second.
    pub fn reopen_now(&mut self) {
        if self.reopen_offer().is_none() {
            return;
        }
        let records = std::mem::take(&mut self.records);
        let n = records.len();
        self.note = Some(format!("Reopening {n} app{}…", plural(n)));
        self.spawn_reopen(records, true);
    }

    /// The reopen worker: `all` starts every record (the click), else only the ones that are not games (those come
    /// back as the offer). "Reopening apps 2/3" as it goes; an app the user opened again already is skipped.
    fn spawn_reopen(&mut self, records: Vec<LaunchRecord>, all: bool) {
        self.reopening += 1;
        self.reopen_stop = Arc::new(AtomicBool::new(false)); // this worker's own stop
        let (me, stop, token) = (self.worker_view(), self.reopen_stop.clone(), self.start_token);
        std::thread::spawn(move || {
            let host = me.pc.host();
            let (auto, manual, skipped) = classify(&records, host.as_ref());
            let mut go: Vec<LaunchRecord> = auto.iter().map(|r| (*r).clone()).collect();
            let mut left: Vec<LaunchRecord> = manual.iter().map(|r| (*r).clone()).collect();
            if all {
                go.append(&mut left);
            }
            let running = me.pc.running_exes();
            let mut started = Vec::new();
            let mut lines = Vec::new();
            let total = go.len();
            for (k, r) in go.iter().enumerate() {
                if !r.exe.is_empty() && running.contains(&r.exe.to_lowercase()) {
                    continue; // the user opened it again already
                }
                if k > 0 {
                    std::thread::sleep(Duration::from_secs(1));
                }
                if stop.load(Ordering::SeqCst) {
                    break; // a new start: the rest are not started over the engine
                }
                match launch_plan(r, host.as_ref()).and_then(|p| me.pc.launch(&p)) {
                    Ok(id) => {
                        me.relaunched.lock().unwrap().push((id.pid, id.create_time));
                        started.push(r.name.clone());
                        if k + 1 < total {
                            let _ = me.tx.send(Ev::ReopenProgress(format!("Reopening apps {}/{total} · {} started",
                                                                          k + 1, r.name)));
                        }
                    }
                    Err(e) => lines.push(format!("{}: {e}", r.name)),
                }
            }
            if !started.is_empty() {
                lines.insert(0, format!("Reopened {}", started.join(", ")));
            }
            if !left.is_empty() {
                let names: Vec<&str> = left.iter().map(|r| r.name.as_str()).collect();
                lines.push(format!("Not reopened (games): {}", names.join(", ")));
            }
            for (r, why) in skipped {
                lines.push(format!("{}: {why}", r.name));
            }
            let _ = me.tx.send(Ev::Reopened(lines.join(" · "), left, token));
        });
    }
}
