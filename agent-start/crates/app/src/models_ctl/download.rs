//! Hugging Face repo listing and batch download management, worker-channel polling, and [`View`] snapshots for
//! [`ModelsCtl`].

use std::sync::atomic::Ordering;

use agent_start_core::download_fmt::{DownloadProgress, fmt_free};
use agent_start_core::fit_answer::Shown;
use agent_start_core::folder_flow::fmt_size;
use agent_start_core::hf_download::{HfFile, Kind};
use agent_start_core::ntpath;
use agent_start_system::hf_download::{self as hf, DownloadOpts};
use agent_start_system::usage_file;

use crate::fit_ctl;

use super::{HfMsg, ModelsCtl, View, tone};

impl ModelsCtl {
    pub fn list_files(&mut self, repo: &str, ua: &str) {
        if self.listing_busy || self.downloading {
            return;
        }
        self.listing_busy = true;
        self.listing = None;
        (self.hf_picked, self.part_bytes) = (Vec::new(), 0);
        self.say("Asking Hugging Face…", 0);
        let (tx, hub, repo, ua) = (self.hf_tx.clone(), self.hub.clone(), repo.to_string(), ua.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(HfMsg::Listed(hf::list_files(&hub, &repo, &ua, 15.0)));
        });
        self.dirty.set(true);
    }

    pub fn hf_choose(&mut self, i: usize) {
        if self.downloading {
            return;
        }
        let Some(l) = self.listing.as_ref().filter(|l| l.files.get(i).is_some_and(|f| f.supported)) else { return };
        // several files at once (download_dialog: "Download 3 files"): a click ticks or unticks one
        match self.hf_picked.iter().position(|&k| k == i) {
            Some(at) => {
                self.hf_picked.remove(at);
            }
            None => self.hf_picked.push(i),
        }
        // one ticked file with a partial download this app kept: it can be discarded
        self.part_bytes = match self.hf_picked.as_slice() {
            [one] => hf::pending_part(self.flow.dest_dir(), &l.files[*one], l),
            _ => 0,
        };
        self.dirty.set(true);
    }

    pub fn download(&mut self, ua: &str) {
        if self.downloading || self.hf_picked.is_empty() {
            return;
        }
        let Some(l) = self.listing.as_ref() else { return };
        self.batch = self.hf_picked.iter().filter_map(|&i| l.files.get(i).cloned()).collect();
        self.batch_total = self.batch.len();
        self.ua = ua.to_string();
        self.start_next();
    }

    /// "File 2 of 3: name · " while a batch of several downloads ('' for one file).
    pub(super) fn batch_prefix(&self, name: &str) -> String {
        if self.batch_total > 1 {
            format!("File {} of {}: {name} · ", self.batch_total - self.batch.len(), self.batch_total)
        } else {
            String::new()
        }
    }

    /// The next file of the batch, one at a time (each through hf_download's own checks).
    fn start_next(&mut self) {
        let Some(l) = self.listing.clone() else { return };
        if self.batch.is_empty() {
            return;
        }
        let f: HfFile = self.batch.remove(0);
        let ua = self.ua.clone();
        let dest = self.flow.dest_dir().to_string();
        // the folder is made only where hf_download may write at all (a local fixed drive); it checks again itself
        if !hf::is_local_fixed_path(&dest) {
            self.say("Models can only be saved to a folder on a local drive of this PC.", 2);
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&dest) {
            self.say(&format!("The models folder could not be made ({e})."), 2);
            return;
        }
        self.downloading = true;
        self.stop.store(false, Ordering::SeqCst);
        let kept = hf::pending_part(&dest, &f, &l);
        self.progress = DownloadProgress::start(kept as i64);
        let pre = self.batch_prefix(&f.name);
        self.say(&if kept > 0 { format!("{pre}Resuming {} at {}…", f.name, fmt_size(kept)) } else {
            format!("{pre}Downloading {}…", f.name)
        }, 0);
        let (tx, hub, stop, ua) = (self.hf_tx.clone(), self.hub.clone(), self.stop.clone(), ua.to_string());
        let spawned = std::thread::Builder::new().name("hf-download".into()).spawn(move || {
            let ptx = tx.clone();
            let mut progress = move |d: u64, t: u64| {
                let _ = ptx.send(HfMsg::Progress(d, t));
            };
            let r = hf::download(&hub, &l, &f, &dest, DownloadOpts { progress: Some(&mut progress), stop: Some(&stop),
                timeout_s: 30.0, deadline_s: None, user_agent: &ua });
            let _ = tx.send(HfMsg::Done(r));
        });
        if spawned.is_err() {
            self.downloading = false;
            self.batch.clear();
            self.say("The download could not be started.", 2);
        }
        self.dirty.set(true);
    }

    /// "Discard partial download": the kept part of the one ticked file goes, through hf_download's own discard
    /// (only this app's own .part and its note, proved as hf_download proves them; on a worker).
    pub fn discard_partial(&mut self) {
        let (Some(l), [one]) = (self.listing.clone(), self.hf_picked.as_slice()) else { return };
        if self.downloading || self.part_bytes == 0 {
            return;
        }
        let f = l.files[*one].clone();
        let (tx, dest) = (self.hf_tx.clone(), self.flow.dest_dir().to_string());
        self.part_bytes = 0;
        let _ = std::thread::Builder::new().name("hf-discard".into()).spawn(move || {
            let r = hf::discard_part(&dest, &f, Some(&l)).map(|()| f.name.clone());
            let _ = tx.send(HfMsg::Discarded(r));
        });
        self.dirty.set(true);
    }

    pub fn cancel_download(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.batch.clear(); // the rest of a batch is not started
    }

    fn say(&mut self, text: &str, t: i32) {
        self.dl_status = text.to_string();
        self.dl_tone = t;
        self.dl_frac = -1.0; // a plain line: no bar (the progress sets its own after)
        self.dirty.set(true);
    }

    /// UI thread: apply the workers' results. True when the window should redraw.
    pub fn poll(&mut self) -> bool {
        // Check fit: its answer, and the row's settings now (another one clears it)
        let fit_row = self.fit.shown().map(|(k, _)| k.id.clone());
        let now = fit_row.and_then(|id| self.fit_key(&id));
        if self.fit.poll() | self.fit.follow(now.as_ref()) {
            self.dirty.set(true);
        }
        match self.fit.shown() {
            Some((_, fit_ctl::State::Done(_))) if self.fit_at.is_empty() => {
                self.fit_at = usage_file::clock(usage_file::now_s());
            }
            Some((_, fit_ctl::State::Done(_))) => {}
            _ => self.fit_at.clear(),
        }
        while let Ok(a) = self.answers.try_recv() {
            self.flow.answer(a);
        }
        while let Ok(a) = self.pack_answers.try_recv() {
            self.packs.answer(a);
        }
        let (changed, ended) = self.strata.poll();
        if changed {
            self.dirty.set(true);
        }
        if ended {
            self.unseen = self.closing;
            // what is there, its size and the free space again; the outcome's line stays
            self.refresh();
        }
        while let Ok(m) = self.hf_rx.try_recv() {
            match m {
                HfMsg::Listed(r) => {
                    self.listing_busy = false;
                    match r {
                        Ok(l) => {
                            let n = l.files.iter().filter(|f| f.supported).count();
                            self.say(&format!("{} at {}: {n} file{} to choose from.", l.repo_id, &l.commit[..7],
                                if n == 1 { "" } else { "s" }), 0);
                            self.listing = Some(l);
                        }
                        Err(e) => self.say(&e.message, 2),
                    }
                }
                HfMsg::Progress(d, t) => {
                    self.progress.update(self.t0.elapsed().as_secs_f64(), d as i64, t as i64);
                    // under the bar: the figures without the share (the bar shows it)
                    let text = self.progress.bar_text();
                    if !text.is_empty() {
                        let name = self.batch_total.checked_sub(self.batch.len() + 1)
                            .and_then(|k| self.hf_picked.get(k))
                            .and_then(|&i| self.listing.as_ref().and_then(|l| l.files.get(i)))
                            .map(|f| f.name.clone()).unwrap_or_default();
                        let pre = self.batch_prefix(&name);
                        self.say(&format!("{pre}{text}"), 0);
                        self.dl_frac = self.progress.frac().map_or(-1.0, |f| f as f32);
                    }
                }
                HfMsg::Free(packs, n) => {
                    *(if packs { &mut self.pack_free } else { &mut self.free }) = n;
                    self.dirty.set(true);
                }
                HfMsg::Shelf(engine, rows, ready) => {
                    self.shelf_busy.borrow_mut().remove(engine);
                    self.settle_picks(engine, &rows);
                    let new = (rows, ready);
                    // drawn again only for a change, or to ask for the tab picked meanwhile
                    if self.shelves.get(engine) != Some(&new) || engine != self.engine() {
                        self.dirty.set(true);
                    }
                    self.shelves.insert(engine, new);
                }
                HfMsg::Shown(ok) => {
                    self.note = if ok { String::new() } else { "The model's folder could not be opened.".into() };
                    self.dirty.set(true);
                }
                HfMsg::Sizes(s) => {
                    self.sizes.extend(s);
                    self.dirty.set(true);
                }
                HfMsg::Discarded(r) => {
                    match r {
                        Ok(name) => self.say(&format!("Discarded the partial download of {name}."), 0),
                        Err(e) => self.say(&e.message, 2),
                    }
                    self.flow.refresh();
                }
                HfMsg::Done(r) => {
                    self.downloading = false;
                    let more = r.is_ok() && !self.batch.is_empty();
                    match r {
                        Ok(_) if more => {}
                        Ok(path) if self.batch_total > 1 => {
                            self.say(&format!("Saved {} files (sha256 verified), the last {}.", self.batch_total,
                                              ntpath::basename(&path)), 0);
                        }
                        Ok(path) => self.say(&format!("Saved {} (sha256 verified).", ntpath::basename(&path)), 0),
                        Err(e) if e.kind == Kind::Cancelled => self.say(&e.message, 1),
                        Err(e) => self.say(&e.message, 2),
                    }
                    if more {
                        self.start_next(); // the next file of the batch
                    } else {
                        self.batch.clear();
                        self.part_bytes = 0;
                    }
                    self.flow.refresh();
                    self.read_free(); // a fresh reading of the same folder
                }
            }
        }
        self.dirty.replace(false)
    }

    pub fn view(&self) -> View {
        let f = self.files();
        let (message, t) = f.map_or_else(|| self.strata.message(), |f| (f.message().0, tone(f.message().1)));
        let (message, t) = if self.note.is_empty() { (message, t) } else { (self.note.as_str(), 2) };
        let asked = f.and_then(|f| f.asked().filter(|_| !f.question().is_empty()).map(|a| (a, f.question())));
        let (asking, question) = match (&self.switch_ask, asked) {
            (Some((id, q)), _) => (id.clone(), q.clone()),
            (None, Some((a, q))) => (ntpath::normcase(&a.path), q.to_string()),
            _ => self.strata.question().unwrap_or_default(),
        };
        let hf_rows = self.listing.as_ref().map_or_else(Vec::new, |l| {
            l.files.iter().enumerate().map(|(i, h)| {
                let note = if h.supported { String::new() } else { "· not supported".into() };
                (h.name.clone(), fmt_size(h.size), note, h.supported && !self.downloading, self.hf_picked.contains(&i))
            }).collect()
        });
        View {
            folder: f.unwrap_or(&self.flow).dest_dir().to_string(),
            free: fmt_free(if self.engine() == "basalt" { self.pack_free } else { self.free }.map(|n| n as i64)),
            hint: f.map(|f| f.hint().to_string()).unwrap_or_default(),
            asking,
            question,
            confirm: match &self.switch_ask {
                Some(_) if self.restart_ask => "Restart",
                Some(_) => "Turn off and switch",
                None if self.strata.removes() => "Remove",
                None => "Delete for good",
            },
            deletes: self.switch_ask.is_none(),
            removes: self.switch_ask.is_none() && self.strata.removes(),
            message: message.to_string(),
            tone: t,
            hf_rows,
            can_download: !self.downloading && !self.listing_busy && !self.hf_picked.is_empty(),
            download_label: match self.hf_picked.len() {
                0 | 1 => "Download".into(),
                n => format!("Download {n} files"),
            },
            can_discard: !self.downloading && self.part_bytes > 0,
            downloading: self.downloading,
            dl_status: self.dl_status.clone(),
            dl_tone: self.dl_tone,
            dl_frac: self.dl_frac,
            fit_row: self.fit.shown().map(|(k, _)| k.id.clone()).unwrap_or_default(),
            fit_state: match self.fit.shown().map(|(_, s)| s) {
                None | Some(fit_ctl::State::Idle) => 0,
                Some(fit_ctl::State::Checking) => 1,
                Some(fit_ctl::State::Stopping) => 2,
                Some(fit_ctl::State::Done(_)) => 3,
                Some(fit_ctl::State::Failed(_)) => 4,
            },
            fit_short: match self.fit.shown().map(|(_, s)| s) {
                Some(fit_ctl::State::Done(a)) if self.fit_at.is_empty() => a.verdict.clone(),
                Some(fit_ctl::State::Done(a)) => format!("{}, {}", a.verdict, self.fit_at),
                _ => String::new(),
            },
            fit: match self.fit.shown() {
                Some((k, fit_ctl::State::Done(a))) => self.checked(k, a),
                Some((_, fit_ctl::State::Failed(why))) => {
                    Shown { verdict: "Couldn't check".into(), tone: 1, note: why.clone(), ..Shown::default() }
                }
                _ => Shown::default(),
            },
        }
    }
}
