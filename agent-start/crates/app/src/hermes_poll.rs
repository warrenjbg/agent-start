//! Hermes' context breakdown for the Context section: one worker thread owns the link to Hermes' gateway
//! (system::hermes_link), reads when the window asks (core::hermes_ctx::due, on the data tick) and keeps the
//! connection alive between reads. The window reads the last answer from `Shared`; it never waits on Hermes.
//!
//! The thread starts at the first ask (never while the switch is off) and wakes every KEEPALIVE_S while connected
//! to answer Hermes' pings. Nobody asking for IDLE_DROP_S (the window hidden): the connection is closed.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::breakdowns::{self, HermesContext};
use agent_start_core::hermes_ctx::{self, Backoff, Read, Why};
use agent_start_system::hermes_link::HermesLink;

/// What the window shows: the last breakdown read (with when, and of which session) or why there is none.
#[derive(Debug, Clone)]
pub struct Shared {
    pub view: Option<(HermesContext, Instant, String)>,
    pub why: Why,
    /// the session is mid-turn: the split shown is from before this reply
    pub replying: bool,
}

impl Default for Shared {
    fn default() -> Self {
        Shared { view: None, why: Why::Connecting, replying: false }
    }
}

impl Shared {
    /// The breakdown to draw, while it is fresh (STALE_S).
    pub fn fresh(&self, now: Instant) -> Option<&HermesContext> {
        self.view
            .as_ref()
            .filter(|(_, at, _)| now.saturating_duration_since(*at).as_secs_f64() < hermes_ctx::STALE_S)
            .map(|(h, _, _)| h)
    }
}

enum Cmd {
    Poll,
    Off,
}

/// The worker's decisions, apart from its thread so the tests drive them with a fake link and their own clock.
pub struct Worker<L: HermesLink> {
    link: L,
    shared: Arc<Mutex<Shared>>,
    backoff: Backoff,
    retry_at: Option<Instant>,
    last_ask: Option<Instant>,
}

impl<L: HermesLink> Worker<L> {
    pub fn new(link: L, shared: Arc<Mutex<Shared>>) -> Self {
        Worker { link, shared, backoff: Backoff::default(), retry_at: None, last_ask: None }
    }

    fn set(&self, f: impl FnOnce(&mut Shared)) {
        f(&mut self.shared.lock().unwrap());
    }

    /// The window asks for a read.
    pub fn poll(&mut self, now: Instant) {
        self.last_ask = Some(now);
        if self.retry_at.is_some_and(|t| now < t) {
            return; // waiting after a failed connect (the reason shown stays the failure's)
        }
        self.poll_reads(now);
        // the wait ends only after a whole poll on a connection that stayed open
        if self.link.connected() {
            self.backoff.reset();
            self.retry_at = None;
        }
    }

    fn poll_reads(&mut self, now: Instant) {
        let pick = self.link.read(&Read::ActiveList).and_then(|t| hermes_ctx::pick_session(&t));
        let pick = match self.settle(pick, now) {
            Ok(Some(p)) => p,
            Ok(None) => return self.set(|s| (s.view, s.why, s.replying) = (None, Why::NoSession, false)),
            Err(why) => return self.set(|s| (s.view, s.why, s.replying) = (None, why, false)),
        };
        if pick.busy {
            // mid-turn: no read (the transcript moves; each read would rebuild Hermes' prompt). The split from
            // before the reply stays shown, kept fresh, for the same session only.
            return self.set(|s| match s.view.as_mut() {
                Some((_, at, sid)) if *sid == pick.session_id => {
                    *at = now;
                    s.replying = true;
                }
                _ => (s.view, s.why, s.replying) = (None, Why::Connecting, true),
            });
        }
        let got = self.link.read(&Read::Breakdown(pick.session_id.clone()));
        match self.settle(got, now).map(|t| breakdowns::parse_hermes(&t)) {
            Ok(Some(h)) => self.set(|s| (s.view, s.replying) = (Some((h, now, pick.session_id)), false)),
            Ok(None) => self.set(|s| (s.view, s.why, s.replying) = (None, Why::Refused, false)),
            Err(why) => self.set(|s| (s.view, s.why, s.replying) = (None, why, false)),
        }
    }

    /// After each read: the wait before the next connect grows while the link keeps dropping (a failed connect, or
    /// a connection lost mid-poll, which would otherwise mint a new ticket every POLL_S).
    fn settle<T>(&mut self, r: Result<T, Why>, now: Instant) -> Result<T, Why> {
        if !self.link.connected() {
            self.retry_at = Some(now + Duration::from_secs_f64(self.backoff.fail()));
        }
        r
    }

    /// Nobody asked for KEEPALIVE_S: answer Hermes' pings, or close after IDLE_DROP_S without an ask.
    pub fn idle(&mut self, now: Instant) {
        if !self.link.connected() {
            return;
        }
        let quiet =
            self.last_ask.is_none_or(|t| now.saturating_duration_since(t).as_secs_f64() >= hermes_ctx::IDLE_DROP_S);
        if quiet {
            self.link.close();
        } else {
            self.link.keepalive();
        }
    }

    /// Switched off: close, forget.
    pub fn off(&mut self) {
        self.link.close();
        self.backoff.reset();
        self.retry_at = None;
        self.set(|s| *s = Shared::default());
    }
}

/// The window's handle: the switch, the last answer, and the worker (started at the first ask).
pub struct HermesCtx {
    pub on: bool,
    pub shared: Arc<Mutex<Shared>>,
    tx: Option<Sender<Cmd>>,
    last_ask: Option<Instant>,
    make: Box<dyn Fn() -> Box<dyn HermesLink>>,
}

impl HermesCtx {
    pub fn new(on: bool, make: Box<dyn Fn() -> Box<dyn HermesLink>>) -> Self {
        HermesCtx { on, shared: Arc::default(), tx: None, last_ask: None, make }
    }

    /// The data tick: ask for a read when due (core::hermes_ctx::due).
    pub fn tick(&mut self, now: Instant, visible: bool, serving: bool, generating: bool) {
        let since = self.last_ask.map(|t| now.saturating_duration_since(t).as_secs_f64());
        if !hermes_ctx::due(self.on, visible, serving, generating, since) {
            return;
        }
        self.last_ask = Some(now);
        if self.tx.is_none() {
            self.tx = Some(spawn((self.make)(), self.shared.clone()));
        }
        if let Some(tx) = &self.tx
            && tx.send(Cmd::Poll).is_err()
        {
            self.tx = None; // the worker is gone: the next ask starts another
        }
    }

    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            if let Some(tx) = &self.tx {
                let _ = tx.send(Cmd::Off);
            }
            self.last_ask = None;
            *self.shared.lock().unwrap() = Shared::default();
        }
    }
}

impl Drop for HermesCtx {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Off); // the worker closes the connection, then ends with the channel
        }
    }
}

/// Take every command queued behind a Poll (several asks: one read answers them); true when an Off was among
/// them, which then wins (a switch-off is never lost behind an ask).
fn off_queued(rx: &mpsc::Receiver<Cmd>) -> bool {
    let mut off = false;
    while let Ok(c) = rx.try_recv() {
        off |= matches!(c, Cmd::Off);
    }
    off
}

fn spawn(link: Box<dyn HermesLink>, shared: Arc<Mutex<Shared>>) -> Sender<Cmd> {
    let (tx, rx) = mpsc::channel::<Cmd>();
    let _ = std::thread::Builder::new().name("hermes-ctx".into()).spawn(move || {
        let mut w = Worker::new(link, shared);
        loop {
            match rx.recv_timeout(Duration::from_secs_f64(hermes_ctx::KEEPALIVE_S)) {
                Ok(Cmd::Poll) => {
                    if off_queued(&rx) { w.off() } else { w.poll(Instant::now()) }
                }
                Ok(Cmd::Off) => w.off(),
                Err(RecvTimeoutError::Timeout) => w.idle(Instant::now()),
                Err(RecvTimeoutError::Disconnected) => {
                    w.off();
                    break;
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A fake gateway: answers from a script, records every read; "connects" on the first read that succeeds.
    #[derive(Default, Clone)]
    struct Fake {
        log: Arc<Mutex<Vec<String>>>,
        answers: Arc<Mutex<VecDeque<Result<String, Why>>>>,
        up: Arc<Mutex<bool>>,
    }

    impl HermesLink for Fake {
        fn read(&mut self, r: &Read) -> Result<String, Why> {
            let connects = !*self.up.lock().unwrap();
            self.log.lock().unwrap().push(match r {
                Read::ActiveList => format!("{}list", if connects { "connect+" } else { "" }),
                Read::Breakdown(s) => format!("breakdown {s}"),
            });
            let a = self.answers.lock().unwrap().pop_front().unwrap_or(Err(Why::NotRunning));
            *self.up.lock().unwrap() = a.is_ok();
            a
        }
        fn keepalive(&mut self) {
            self.log.lock().unwrap().push("keepalive".into());
        }
        fn close(&mut self) {
            if std::mem::take(&mut *self.up.lock().unwrap()) {
                self.log.lock().unwrap().push("close".into());
            }
        }
        fn connected(&self) -> bool {
            *self.up.lock().unwrap()
        }
    }

    fn list(rows: &str) -> Result<String, Why> {
        Ok(format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"sessions\":[{rows}]}}}}"))
    }

    fn row(id: &str, status: &str) -> String {
        format!("{{\"id\":\"{id}\",\"status\":\"{status}\",\"last_active\":1}}")
    }

    fn breakdown() -> Result<String, Why> {
        Ok(include_str!("../../core/tests/hermes/live.json").to_string())
    }

    fn worker(answers: Vec<Result<String, Why>>) -> (Worker<Fake>, Fake, Arc<Mutex<Shared>>) {
        let fake = Fake::default();
        *fake.answers.lock().unwrap() = answers.into();
        let shared = Arc::new(Mutex::new(Shared::default()));
        (Worker::new(fake.clone(), shared.clone()), fake, shared)
    }

    fn log(f: &Fake) -> Vec<String> {
        std::mem::take(&mut *f.log.lock().unwrap())
    }

    #[test]
    fn one_connection_serves_every_read() {
        let (mut w, f, shared) =
            worker(vec![list(&row("s1", "idle")), breakdown(), list(&row("s1", "idle")), breakdown()]);
        let t0 = Instant::now();
        w.poll(t0);
        w.poll(t0 + Duration::from_secs(5));
        assert_eq!(log(&f), ["connect+list", "breakdown s1", "list", "breakdown s1"], "one connect, then reads only");
        let s = shared.lock().unwrap();
        assert_eq!(s.fresh(t0 + Duration::from_secs(5)).unwrap().context_max, 1_048_576.0);
        assert!(s.fresh(t0 + Duration::from_secs(30)).is_none(), "a stale split is not shown");
    }

    #[test]
    fn mid_turn_the_split_is_not_read_and_the_last_one_stays() {
        let (mut w, f, shared) = worker(vec![list(&row("s1", "idle")), breakdown(), list(&row("s1", "working"))]);
        let t0 = Instant::now();
        w.poll(t0);
        w.poll(t0 + Duration::from_secs(25));
        assert_eq!(log(&f), ["connect+list", "breakdown s1", "list"], "no breakdown while the session works");
        let s = shared.lock().unwrap();
        assert!(s.replying);
        assert!(s.fresh(t0 + Duration::from_secs(26)).is_some(), "kept fresh for the same session");
    }

    #[test]
    fn no_session_and_refusals_fall_back_with_a_reason() {
        let (mut w, _f, shared) = worker(vec![list(""), list(&row("s1", "idle")), Ok("{\"error\":{}}".into())]);
        let t0 = Instant::now();
        w.poll(t0);
        assert_eq!(shared.lock().unwrap().why, Why::NoSession);
        w.poll(t0 + Duration::from_secs(5));
        let s = shared.lock().unwrap();
        assert_eq!(s.why, Why::Refused);
        assert!(s.view.is_none());
    }

    #[test]
    fn failed_connects_back_off_from_5_to_60_s() {
        let (mut w, f, shared) = worker(vec![]); // every read fails: Hermes not running
        let t0 = Instant::now();
        let mut at = t0;
        let mut tries = Vec::new();
        for s in 0..400 {
            at = t0 + Duration::from_secs(s);
            w.poll(at);
            if !log(&f).is_empty() {
                tries.push(s);
            }
        }
        assert_eq!(tries[..7], [0, 5, 15, 35, 75, 135, 195], "5, 10, 20, 40, then every 60 s");
        assert_eq!(shared.lock().unwrap().why, Why::NotRunning);
        // a success resets the wait
        *f.answers.lock().unwrap() = vec![list(""), Err(Why::NotRunning), Err(Why::NotRunning)].into();
        let next = tries.last().unwrap() + 60;
        w.poll(t0 + Duration::from_secs(next));
        assert!(w.link.connected());
        w.link.close();
        w.poll(t0 + Duration::from_secs(next + 1)); // fails: wait 5 s
        w.poll(t0 + Duration::from_secs(next + 5)); // too soon
        w.poll(t0 + Duration::from_secs(next + 6));
        assert_eq!(log(&f), ["connect+list", "close", "connect+list", "connect+list"],
                   "after a success the wait starts at 5 s again");
        let _ = at;
    }

    #[test]
    fn an_off_queued_behind_asks_is_not_lost() {
        let (tx, rx) = mpsc::channel();
        for c in [Cmd::Poll, Cmd::Off, Cmd::Poll] {
            tx.send(c).unwrap();
        }
        assert!(off_queued(&rx));
        assert!(rx.try_recv().is_err(), "all taken");
        tx.send(Cmd::Poll).unwrap();
        assert!(!off_queued(&rx));
    }

    #[test]
    fn a_connection_that_keeps_dropping_backs_off_too() {
        // the list answers, then the breakdown read loses the connection: each poll would mint a new ticket
        let mut answers = Vec::new();
        for _ in 0..10 {
            answers.push(list(&row("s1", "idle")));
            answers.push(Err(Why::Refused));
        }
        let (mut w, f, _) = worker(answers);
        let t0 = Instant::now();
        let mut connects = Vec::new();
        for s in 0..60 {
            w.poll(t0 + Duration::from_secs(s));
            if log(&f).iter().any(|l| l.starts_with("connect")) {
                connects.push(s);
            }
        }
        assert_eq!(connects, [0, 5, 15, 35], "5, 10, 20 s apart, not every 5 s");
    }

    #[test]
    fn idle_keeps_the_connection_alive_then_drops_it_when_nobody_looks() {
        let (mut w, f, _) = worker(vec![list(""), list("")]);
        let t0 = Instant::now();
        w.idle(t0);
        assert!(log(&f).is_empty(), "not connected: idle does nothing");
        w.poll(t0);
        w.idle(t0 + Duration::from_secs(10));
        w.idle(t0 + Duration::from_secs(599));
        w.idle(t0 + Duration::from_secs(600));
        w.idle(t0 + Duration::from_secs(610));
        assert_eq!(log(&f), ["connect+list", "keepalive", "keepalive", "close"]);
        w.poll(t0 + Duration::from_secs(700));
        assert_eq!(log(&f), ["connect+list"], "the next ask connects again (a new ticket)");
    }

    #[test]
    fn off_closes_and_forgets() {
        let (mut w, f, shared) = worker(vec![list(&row("s1", "idle")), breakdown()]);
        w.poll(Instant::now());
        w.off();
        assert_eq!(log(&f).last().map(String::as_str), Some("close"));
        assert!(shared.lock().unwrap().view.is_none());
    }

    #[test]
    fn the_window_asks_at_most_every_5_s_and_never_when_off() {
        let made = Arc::new(Mutex::new(0));
        let m = made.clone();
        let mut h = HermesCtx::new(false, Box::new(move || {
            *m.lock().unwrap() += 1;
            Box::new(Fake::default()) as Box<dyn HermesLink>
        }));
        let t0 = Instant::now();
        h.tick(t0, true, true, false);
        assert_eq!(*made.lock().unwrap(), 0, "switched off: no worker, no link");
        h.set_on(true);
        h.tick(t0, false, true, false);
        assert_eq!(*made.lock().unwrap(), 0, "hidden: nothing");
        h.tick(t0, true, true, false);
        h.tick(t0 + Duration::from_secs(1), true, true, false);
        assert_eq!(*made.lock().unwrap(), 1, "one worker");
        assert_eq!(h.last_ask, Some(t0), "the second tick was too soon");
        h.tick(t0 + Duration::from_secs(5), true, true, true);
        assert_eq!(h.last_ask, Some(t0), "not while a reply is generated");
        h.tick(t0 + Duration::from_secs(5), true, true, false);
        assert_eq!(h.last_ask, Some(t0 + Duration::from_secs(5)));
    }
}
