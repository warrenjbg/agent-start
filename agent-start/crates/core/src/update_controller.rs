//! The update check's schedule and what the window shows about it (port of the scheduling half of
//! `update_controller.py`; the confirm / download / install half stays in Python for now). No clock, no thread, no
//! network: the app passes the times in and starts the check itself when [`Schedule::maybe_check`] or
//! [`Schedule::check_now`] says so, then hands the result to [`Schedule::on_checked`].
//!
//! Daily check (unchanged): at most once per CHECK_INTERVAL_S (24 h), an hour (RETRY_AFTER_ERROR_S) after a failed
//! check, never while the "Check for updates daily" switch is off, never from source. Silent on "up to date" and on
//! errors; a NEW version gets one toast and the offer; a newer release whose signature does not verify ("unsigned")
//! counts as a finished check (24 h), is never offered, and is told once per version.

use crate::updater::{self, Status, UpdateInfo, CHECK_INTERVAL_S, RETRY_AFTER_ERROR_S};

pub const APP_TITLE: &str = "Agent Start";
/// Not due yet: look again in 10 min (cheap: no disk, no network).
pub const NOT_DUE_RECHECK_S: f64 = 600.0;

/// `check_now()`'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckNow {
    /// a request goes out: start the check
    Started,
    /// one is already running; its result answers this request too
    Joined,
    /// an update is being downloaded / installed: no check
    Busy,
    /// running from source: no check
    Unavailable,
}

/// What the app does after a result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// remember this check time (state.json "update_checked_at")
    pub save_checked_at: Option<f64>,
    /// (title, message) for a Windows toast
    pub toast: Option<(String, String)>,
    /// for a manual check: the status and version to show where the user clicked
    pub manual_result: Option<(Status, Option<String>)>,
    /// the window's update line changed
    pub redraw: bool,
}

#[derive(Debug, Clone)]
pub struct Schedule {
    /// this app's version
    pub version: String,
    /// installed build: the updater may run
    pub available: bool,
    /// the "Check for updates daily" switch
    pub daily: bool,
    /// epoch seconds of the last finished check (None: never)
    pub checked_at: Option<f64>,
    /// monotonic seconds: no daily check before this
    pub next_at: f64,
    /// a check runs (daily or manual)
    pub checking: bool,
    /// the user confirmed an update: downloading / about to start the installer
    pub updating: bool,
    /// the installer runs; the app is exiting
    pub installing: bool,
    /// a newer release that may be installed
    pub offer: Option<UpdateInfo>,
    /// a newer release that was refused (no valid signature)
    pub unsigned: Option<UpdateInfo>,
    unsigned_told: Option<String>,
    manual: bool,
}

impl Schedule {
    /// `checked_at`: state.json's "update_checked_at" as loaded (anything that is not a finite number is never).
    pub fn new(version: &str, available: bool, daily: bool, checked_at: Option<f64>) -> Schedule {
        Schedule {
            version: version.into(),
            available,
            daily,
            checked_at: checked_at.filter(|x| x.is_finite()),
            next_at: 0.0,
            checking: false,
            updating: false,
            installing: false,
            offer: None,
            unsigned: None,
            unsigned_told: None,
            manual: false,
        }
    }

    /// No daily check: from source, or the switch is off.
    pub fn no_check(&self) -> bool {
        !self.available || !self.daily
    }

    /// The offered version, None while none (or one is installing).
    pub fn offer_version(&self) -> Option<&str> {
        if self.updating { None } else { self.offer.as_ref().map(|o| o.version.as_str()) }
    }

    /// The window's update line: the offer, or the refused release, or nothing.
    pub fn note(&self) -> Option<String> {
        if let Some(v) = self.offer_version() {
            return Some(format!("Update available · v{v}"));
        }
        if self.updating || self.installing {
            return None;
        }
        self.unsigned.as_ref().map(|u| format!("v{} is not signed · not installed", u.version))
    }

    /// The periodic tick: true when a daily check should start now (the caller starts it). `now_mono`: monotonic
    /// seconds; `now_epoch`: wall-clock seconds.
    pub fn maybe_check(&mut self, now_mono: f64, now_epoch: f64) -> bool {
        if self.no_check() || self.updating || self.checking || now_mono < self.next_at {
            return false;
        }
        if !updater::due(self.checked_at, now_epoch, CHECK_INTERVAL_S) {
            self.next_at = now_mono + NOT_DUE_RECHECK_S;
            return false;
        }
        self.checking = true;
        self.next_at = now_mono + RETRY_AFTER_ERROR_S; // until the result says otherwise
        true
    }

    /// Settings > Check for updates: whatever the interval, the back-off or the daily switch say.
    pub fn check_now(&mut self) -> CheckNow {
        if !self.available {
            return CheckNow::Unavailable;
        }
        if self.updating || self.installing {
            return CheckNow::Busy;
        }
        self.manual = true;
        if self.checking {
            return CheckNow::Joined;
        }
        self.checking = true;
        CheckNow::Started
    }

    /// The check's result. `shown`: the manual result was shown to the user where they clicked (then no toast).
    pub fn on_checked(
        &mut self,
        status: Status,
        info: Option<UpdateInfo>,
        now_mono: f64,
        now_epoch: f64,
        shown: bool,
    ) -> Outcome {
        self.checking = false;
        let manual = std::mem::take(&mut self.manual);
        let mut out = Outcome::default();
        if self.no_check() && !manual {
            return out; // switched off while the daily check ran
        }
        if status == Status::Error {
            // offline / rate limited / a signature that did not arrive: keep what we knew, try again in an hour
            if manual {
                self.next_at = self.next_at.max(now_mono + RETRY_AFTER_ERROR_S);
                out.manual_result = Some((Status::Error, None));
            }
            return out;
        }
        self.checked_at = Some(now_epoch);
        self.next_at = now_mono + CHECK_INTERVAL_S;
        out.save_checked_at = Some(now_epoch);
        out.redraw = true;
        if status == Status::Unsigned {
            self.offer = None;
            let ver = info.as_ref().map(|i| i.version.clone());
            self.unsigned = info;
            if manual {
                out.manual_result = Some((Status::Unsigned, ver.clone()));
            }
            if let Some(v) = ver
                && self.unsigned_told.as_deref() != Some(v.as_str())
            {
                self.unsigned_told = Some(v.clone());
                if !(manual && shown) {
                    out.toast = Some((APP_TITLE.into(), format!(
                        "Version {v} is on GitHub, but its signature could not be verified, so it is not installed \
                         from here. See Settings > About."
                    )));
                }
            }
            return out;
        }
        self.unsigned = None;
        let known = self.offer.as_ref().map(|o| o.version.clone());
        let new = if status == Status::Newer { info } else { None };
        let new_ver = new.as_ref().map(|i| i.version.clone());
        self.offer = new;
        if manual {
            out.manual_result = Some(match &new_ver {
                Some(v) => (Status::Newer, Some(v.clone())),
                None => (Status::Current, Some(self.version.clone())),
            });
        }
        if let Some(v) = new_ver
            && Some(&v) != known.as_ref()
            && !(manual && shown)
        {
            out.toast = Some((APP_TITLE.into(), format!(
                "Version {v} is available. Install it from Settings, or click the update line while the engine is off."
            )));
        }
        out
    }

    /// The "Check for updates daily" switch. Off withdraws the offer; on looks again at once (returns true when a
    /// check should start now).
    pub fn set_daily(&mut self, on: bool, now_mono: f64, now_epoch: f64) -> bool {
        self.daily = on;
        if !on {
            self.offer = None;
            return false;
        }
        self.next_at = 0.0;
        self.maybe_check(now_mono, now_epoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUR: &str = "1.6.0";

    fn info(v: &str) -> UpdateInfo {
        UpdateInfo { version: v.into(), page_url: format!("https://github.com/{}/releases/tag/v{v}", updater::REPO),
                     ..Default::default() }
    }

    fn make(available: bool, daily: bool, checked_at: Option<f64>) -> Schedule {
        Schedule::new(CUR, available, daily, checked_at)
    }

    const T: f64 = 1_000_000.0; // monotonic
    const E: f64 = 1_700_000_000.0; // epoch

    #[test]
    fn daily() {
        let mut c = make(true, true, None);
        assert!(c.maybe_check(T, E), "due (never checked) -> one request");
        assert!(c.checking && !c.maybe_check(T, E), "no second request while one runs");
        let o = c.on_checked(Status::Current, None, T, E, false);
        assert_eq!(o.save_checked_at, Some(E), "check time recorded");
        assert_eq!(c.next_at, T + CHECK_INTERVAL_S, "next check in 24 h");
        assert!(o.toast.is_none() && c.offer.is_none(), "silent");
        assert!(!c.maybe_check(T + CHECK_INTERVAL_S, E + 10.0) && c.next_at == T + CHECK_INTERVAL_S + NOT_DUE_RECHECK_S,
                "not due -> no request, look again in 10 min");

        let mut c = make(true, true, None);
        assert!(c.maybe_check(T, E));
        let o = c.on_checked(Status::Error, None, T, E, false);
        assert!(c.checked_at.is_none() && o.save_checked_at.is_none(), "error: not recorded as checked");
        assert_eq!(c.next_at, T + RETRY_AFTER_ERROR_S, "error: 1 h back-off");
        assert!(o.toast.is_none() && !o.redraw, "error: silent");
        assert!(!c.maybe_check(T + 1800.0, E + 1800.0), "no retry during the back-off");
        assert!(c.maybe_check(T + RETRY_AFTER_ERROR_S, E + RETRY_AFTER_ERROR_S), "retried after an hour");

        assert!(!make(true, false, None).maybe_check(T, E), "switch off: no daily request");
        assert!(!make(false, true, None).maybe_check(T, E), "from source: no daily request");
        assert!(!make(true, true, Some(E - 3600.0)).maybe_check(T, E), "checked an hour ago: not due");
        assert!(make(true, true, Some(E + 3600.0)).maybe_check(T, E), "clock went backwards: due");
        assert!(make(true, true, Some(f64::NAN)).maybe_check(T, E), "damaged time: due");

        let mut c = make(true, true, None);
        c.maybe_check(T, E);
        let o = c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, false);
        assert_eq!(c.offer_version(), Some("9.9.0"));
        assert!(o.redraw && o.toast.as_ref().unwrap().1.starts_with("Version 9.9.0 is available."));
        assert_eq!(c.note().as_deref(), Some("Update available · v9.9.0"));
        c.next_at = 0.0;
        c.checked_at = None;
        c.maybe_check(T, E);
        assert!(c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, false).toast.is_none(),
                "same version again: no second toast");

        let mut c = make(true, true, None);
        c.maybe_check(T, E);
        c.daily = false;
        let o = c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, false);
        assert!(c.offer.is_none() && c.checked_at.is_none() && o == Outcome::default(),
                "switched off while the check ran: result dropped");
    }

    #[test]
    fn manual() {
        let mut c = make(true, true, Some(E));
        assert_eq!(c.check_now(), CheckNow::Started);
        let o = c.on_checked(Status::Current, None, T, E, true);
        assert_eq!(o.manual_result, Some((Status::Current, Some(CUR.into()))));
        assert_eq!((c.checked_at, c.next_at), (Some(E), T + CHECK_INTERVAL_S), "recorded + next daily in 24 h");

        assert_eq!(c.check_now(), CheckNow::Started);
        let o = c.on_checked(Status::Newer, Some(info("9.9.1")), T, E, true);
        assert_eq!(o.manual_result, Some((Status::Newer, Some("9.9.1".into()))));
        assert!(o.toast.is_none(), "shown where the user clicked: no toast");
        assert_eq!(c.offer_version(), Some("9.9.1"));

        let mut c = make(true, true, Some(E - 100.0));
        let later = T + 5000.0;
        c.next_at = later;
        c.check_now();
        let o = c.on_checked(Status::Error, None, T, E, true);
        assert_eq!(o.manual_result, Some((Status::Error, None)));
        assert_eq!(c.checked_at, Some(E - 100.0), "error: check time not recorded");
        assert_eq!(c.next_at, later, "a later daily schedule is not moved");
        let mut c = make(true, true, None);
        c.check_now();
        c.on_checked(Status::Error, None, T, E, true);
        assert_eq!(c.next_at, T + RETRY_AFTER_ERROR_S, "a due-soon daily check waits the 1 h back-off");

        assert_eq!(make(false, true, None).check_now(), CheckNow::Unavailable);
        let mut c = make(true, true, None);
        c.updating = true;
        assert_eq!(c.check_now(), CheckNow::Busy);
        let mut c = make(true, false, None);
        assert_eq!(c.check_now(), CheckNow::Started, "switch off: a manual check still runs");
        c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, true);
        assert_eq!(c.offer_version(), Some("9.9.0"), "... and offers");
        assert!(c.no_check(), "... the daily check stays off");
    }

    #[test]
    fn one_request() {
        let mut c = make(true, true, None);
        assert_eq!((c.check_now(), c.check_now()), (CheckNow::Started, CheckNow::Joined), "double click");
        let mut c = make(true, true, None);
        assert!(c.maybe_check(T, E));
        assert_eq!(c.check_now(), CheckNow::Joined, "manual during the daily check");
        let o = c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, true);
        assert!(o.manual_result.is_some() && o.toast.is_none());
        let mut c = make(true, true, None);
        c.check_now();
        assert!(!c.maybe_check(T, E), "daily tick during a manual check: no second request");
        let o = c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, false);
        assert!(o.toast.is_some(), "a result nobody saw gets the daily toast");
    }

    #[test]
    fn unsigned() {
        let mut c = make(true, true, None);
        c.check_now();
        let o = c.on_checked(Status::Unsigned, Some(info("9.9.1")), T, E, true);
        assert_eq!(o.manual_result, Some((Status::Unsigned, Some("9.9.1".into()))));
        assert!(c.offer.is_none() && o.toast.is_none(), "nothing offered; shown in the dialog: no toast");
        assert_eq!((c.checked_at, c.next_at), (Some(E), T + CHECK_INTERVAL_S), "counts as a finished check: 24 h");
        assert_eq!(c.note().as_deref(), Some("v9.9.1 is not signed · not installed"));

        let mut c = make(true, true, None);
        c.maybe_check(T, E);
        let o = c.on_checked(Status::Unsigned, Some(info("9.9.1")), T, E, false);
        assert!(o.toast.as_ref().unwrap().1.contains("signature could not be verified"), "told once");
        c.checking = false;
        assert!(c.on_checked(Status::Unsigned, Some(info("9.9.1")), T, E, false).toast.is_none(), "not twice");
        assert!(c.on_checked(Status::Unsigned, Some(info("9.9.2")), T, E, false).toast.unwrap().1.contains("9.9.2"),
                "another unsigned release: told once more");
        c.on_checked(Status::Newer, Some(info("9.9.3")), T, E, false);
        assert!(c.offer_version() == Some("9.9.3") && c.unsigned.is_none(), "a signed one: offered, refused forgotten");
        c.on_checked(Status::Unsigned, Some(info("9.9.4")), T, E, false);
        assert!(c.offer.is_none(), "then an unsigned latest withdraws the offer");

        let mut c = make(true, true, None);
        c.maybe_check(T, E);
        c.on_checked(Status::Unsigned, Some(info("9.9.1")), T, E, false);
        c.next_at = 0.0;
        c.checked_at = None;
        c.maybe_check(T, E);
        let o = c.on_checked(Status::Error, None, T, E, false);
        assert!(o.toast.is_none() && c.checked_at.is_none() && c.next_at == T + RETRY_AFTER_ERROR_S,
                "signature not fetched ('error'): 1 h back-off, no warning");
        assert!(c.unsigned.is_some(), "the refused release is kept");
    }

    #[test]
    fn switch() {
        let mut c = make(true, true, None);
        c.check_now();
        c.on_checked(Status::Newer, Some(info("9.9.0")), T, E, true);
        assert!(!c.set_daily(false, T, E) && c.offer.is_none(), "off withdraws the offer");
        assert!(!c.set_daily(true, T, E), "on after a check today: not due, no request");
        let mut c = make(true, false, None);
        assert!(c.set_daily(true, T, E), "on, never checked: a request");
        let mut c = make(true, true, None);
        c.offer = Some(info("9.9.0"));
        c.updating = true;
        assert_eq!((c.offer_version(), c.note()), (None, None), "updating: offer hidden");
    }
}
