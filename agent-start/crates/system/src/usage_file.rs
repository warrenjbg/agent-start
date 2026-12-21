//! usage.json on disk (usage_history.UsageHistory's file half): read it at start (a file that is not a valid
//! history is moved aside as usage.json.<YYYYMMDD-HHMMSS>.bad, the newest KEEP_BAD such copies kept; one that cannot
//! be read now is retried before the first save and never overwritten blindly), and save it atomically (a temp file
//! of its own in the same folder, then a rename). Only files of this module's own naming are ever removed.

use std::io::Write;
use std::path::{Path, PathBuf};

use agent_start_core::config_store;
use agent_start_core::pyjson::loads;
use agent_start_core::usage_history::{self, History, KEEP_BAD};

/// The local calendar date and time of Unix seconds `t` (Python's time.localtime), or None.
#[cfg(windows)]
fn local(t: f64) -> Option<(u16, u16, u16, u16, u16, u16)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if !t.is_finite() || !(0.0..4e11).contains(&t) {
        return None;
    }
    let ticks = (t * 1e7) as u64 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: plain in/out structs; None = the current time zone (its daylight rules for that date).
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).ok()?;
    }
    Some((loc.wYear, loc.wMonth, loc.wDay, loc.wHour, loc.wMinute, loc.wSecond))
}

#[cfg(not(windows))]
fn local(_t: f64) -> Option<(u16, u16, u16, u16, u16, u16)> {
    None
}

/// 'YYYY-MM-DD' of the local calendar day of Unix seconds `t` (UTC when it cannot be converted).
pub fn day_of(t: f64) -> String {
    match local(t) {
        Some((y, m, d, ..)) => format!("{y:04}-{m:02}-{d:02}"),
        None => usage_history::day_string((t / 86400.0).floor() as i64),
    }
}

/// "14:32": the local time of Unix seconds `t` ("" when it cannot be converted).
pub fn clock(t: f64) -> String {
    local(t).map_or_else(String::new, |(.., h, m, _)| format!("{h:02}:{m:02}"))
}

pub fn now_s() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub fn today() -> String {
    day_of(now_s())
}

enum Read {
    Missing,
    Bad(String),
    Unreadable,
    Good(usage_history::Days, Vec<usage_history::Ident>),
}

fn read(path: &Path) -> Read {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(_) => return Read::Unreadable,
    };
    let Ok(text) = config_store::decode(&raw) else { return Read::Bad("not UTF-8".into()) };
    let Ok(doc) = loads(&text) else { return Read::Bad("not valid JSON".into()) };
    match usage_history::parse_doc(&doc) {
        Ok((d, r)) => Read::Good(d, r),
        Err(why) => Read::Bad(why),
    }
}

/// The history and its file.
pub struct UsageFile {
    pub path: PathBuf,
    pub hist: History,
    unread: bool,
    pub write_failing: bool,
}

impl UsageFile {
    /// <data folder>\usage.json, read now.
    pub fn open(path: PathBuf) -> Self {
        let mut me = Self { path, hist: History::default(), unread: false, write_failing: false };
        match read(&me.path) {
            Read::Missing => {}
            Read::Good(d, r) => me.hist.load(d, r, &today()),
            Read::Bad(why) => me.set_aside(&why),
            Read::Unreadable => me.unread = true,
        }
        me
    }

    fn set_aside(&self, why: &str) {
        let stamp = match local(now_s()) {
            Some((y, mo, d, h, mi, s)) => format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}"),
            None => "00000000-000000".into(),
        };
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let base = format!("{name}.{stamp}");
        let mut bad = self.path.with_file_name(format!("{base}.bad"));
        let mut n = 1;
        while bad.symlink_metadata().is_ok() && n < 1000 {
            bad = self.path.with_file_name(format!("{base}-{n}.bad"));
            n += 1;
        }
        if bad.symlink_metadata().is_ok() || std::fs::rename(&self.path, &bad).is_err() {
            eprintln!("usage history: {} is unusable ({why}) and could not be moved aside", self.path.display());
            return;
        }
        eprintln!("usage history: {} is unusable ({why}); moved aside, starting empty", self.path.display());
        self.prune_bad(&name);
    }

    /// Remove the oldest set-aside copies beyond KEEP_BAD: regular files of this module's naming only.
    fn prune_bad(&self, name: &str) {
        let Some(dir) = self.path.parent() else { return };
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut copies: Vec<((String, u32), PathBuf)> = Vec::new();
        for e in rd.flatten() {
            let nm = e.file_name().to_string_lossy().into_owned();
            if nm == format!("{name}.bad") {
                copies.push(((String::new(), 0), e.path()));
                continue;
            }
            let Some(rest) = nm.strip_prefix(&format!("{name}.")).and_then(|r| r.strip_suffix(".bad")) else {
                continue;
            };
            // <YYYYMMDD-HHMMSS>[-n]
            if rest.len() < 15 || !rest.is_char_boundary(15) {
                continue;
            }
            let (stamp, tail) = rest.split_at(15);
            let b = stamp.as_bytes();
            let stamp_ok = b[8] == b'-' && b.iter().enumerate().all(|(i, c)| i == 8 || c.is_ascii_digit());
            let num = tail.strip_prefix('-').unwrap_or(tail);
            let num_ok = (tail.is_empty() || tail.starts_with('-'))
                && (tail.is_empty() || (!num.is_empty() && num.len() <= 3 && num.bytes().all(|c| c.is_ascii_digit())));
            let stamp = stamp.to_string();
            if stamp_ok && num_ok {
                copies.push(((stamp, num.parse().unwrap_or(0)), e.path()));
            }
        }
        copies.sort();
        let extra = copies.len().saturating_sub(KEEP_BAD);
        for (_, p) in copies.into_iter().take(extra) {
            let Ok(m) = p.symlink_metadata() else { continue };
            #[cfg(windows)]
            let reparse = std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0;
            #[cfg(not(windows))]
            let reparse = false;
            if m.is_file() && !reparse {
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    /// Write the file if anything changed. True if it wrote. A failed write is retried at the next flush.
    pub fn flush(&mut self) -> bool {
        if !self.hist.dirty {
            return false;
        }
        if self.unread {
            match read(&self.path) {
                Read::Unreadable => return false, // still locked: not saving over it yet
                Read::Bad(why) => self.set_aside(&why),
                Read::Good(d, r) => self.hist.merge_loaded(d, r),
                Read::Missing => {}
            }
            self.unread = false;
        }
        let text = self.hist.take_text(&today()) + "\r\n";
        match write_atomic(&self.path, text.as_bytes()) {
            Ok(()) => {
                self.write_failing = false;
                true
            }
            Err(e) => {
                if !self.write_failing {
                    eprintln!("usage history: could not save {} ({e}); will retry", self.path.display());
                }
                self.write_failing = true;
                self.hist.dirty = true;
                false
            }
        }
    }
}

/// A temp file of our own (created new, never an existing one) in the same folder, then a rename over the target.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
        as u64
        ^ u64::from(std::process::id());
    let mut tmp = None;
    for _ in 0..20 {
        const ABC: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
        let mut name = String::from(".usage-");
        for _ in 0..8 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            name.push(ABC[(seed % ABC.len() as u64) as usize] as char);
        }
        let p = dir.join(format!("{name}.tmp"));
        if let Ok(f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            tmp = Some((p, f));
            break;
        }
    }
    let (tmp, mut f) = tmp.ok_or_else(|| std::io::Error::other("no temp file name was free"))?;
    let res = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        let mut last = None;
        for attempt in 0..5u64 {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    last = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(50 * (attempt + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp); // our own temp file only
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::metrics_store::{MetricsSample, RequestSample};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("as-usage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn saves_reads_back_and_sets_a_bad_file_aside() {
        let d = tmp("file");
        let p = d.join("usage.json");
        let mut u = UsageFile::open(p.clone());
        let now = now_s();
        let req = RequestSample {
            key: "a".into(),
            time: Some(now),
            decode_tps: Some(50.0),
            prompt_tps: None,
            prompt_tokens: Some(10),
            generated_tokens: Some(100),
            first_token_s: None,
        };
        let s = MetricsSample { model: Some("m".into()), requests: vec![req], ..Default::default() };
        assert_eq!(u.hist.record(Some(&s), now, false, &today(), &day_of), 1);
        assert!(u.flush());
        assert!(!u.flush(), "nothing changed");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("{\"version\":1,\"days\":{\"") && text.ends_with("\r\n"), "{text}");
        let again = UsageFile::open(p.clone());
        assert_eq!(again.hist.totals(None, &today()).total.requests, 1.0);
        // the same request is not counted again after a restart
        let mut again = again;
        assert_eq!(again.hist.record(Some(&s), now, false, &today(), &day_of), 0);
        // junk: moved aside, never deleted; at most KEEP_BAD copies (ours) remain
        for i in 0..5 {
            std::fs::write(&p, "{junk").unwrap();
            let u = UsageFile::open(p.clone());
            assert!(u.hist.days.is_empty());
            assert!(!p.exists(), "moved aside ({i})");
        }
        std::fs::write(d.join("usage.json.keep-me.bad"), "x").unwrap();
        std::fs::write(&p, "[]").unwrap();
        let _ = UsageFile::open(p.clone());
        let names: Vec<String> =
            std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        let bad = names.iter().filter(|n| n.ends_with(".bad") && *n != "usage.json.keep-me.bad").count();
        assert_eq!(bad, KEEP_BAD, "{names:?}");
        assert!(names.iter().any(|n| n == "usage.json.keep-me.bad"), "a file not of our naming is left alone");
        assert!(!names.iter().any(|n| n.ends_with(".tmp")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn local_day_is_a_real_date() {
        let t = day_of(now_s());
        assert!(usage_history::parse_day(&t).is_some(), "{t}");
    }
}
