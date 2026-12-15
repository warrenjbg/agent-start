//! "Reply finished" (beyond Python): a reply that ran longer than [`LONG_REPLY_S`] tells the user it is done when
//! they are looking elsewhere. This half only times the replies from the polls the app already makes (the busy
//! state of 7b8f09e's busy-engine detection) and words the toast; whether the window is in front, and showing
//! the toast, belong to the app.

/// A reply shorter than this needs no toast.
pub const LONG_REPLY_S: f64 = 20.0;

/// One reply's timing, from its first busy poll to the poll that saw it end.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ReplyWatch {
    since: Option<f64>,
    generated: Option<f64>,
}

/// A long reply that just finished: its tokens (when the engine said) and seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub tokens: Option<i64>,
    pub secs: f64,
}

impl ReplyWatch {
    /// A poll while the model is busy: the reply's start (first busy poll) and the tokens generated so far.
    pub fn busy(&mut self, now: f64, generated: Option<f64>) {
        self.since.get_or_insert(now);
        if let Some(g) = generated.filter(|g| g.is_finite() && *g >= 0.0) {
            self.generated = Some(self.generated.map_or(g, |o| o.max(g)));
        }
    }

    /// The reply ended at `now` (`tokens`: the finished request's generated tokens, when the poll has it;
    /// `continues`: the agent runs a tool and sends the next request, so the reply is not finished). Some only for
    /// a long reply that really finished; the watch starts over either way.
    pub fn ended(&mut self, now: f64, tokens: Option<i64>, continues: bool) -> Option<Finished> {
        let since = self.since.take()?;
        let generated = self.generated.take();
        if continues {
            self.since = Some(since); // one agent turn: the timing goes on until it is done
            return None;
        }
        let secs = now - since;
        (secs >= LONG_REPLY_S).then(|| Finished { tokens: tokens.or(generated.map(|g| g.round() as i64)), secs })
    }

    /// Not serving any more: no reply is running.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// "Reply finished · 1,234 tokens in 42 s" (tokens unknown: "Reply finished · 42 s"; past a minute: "2 min 5 s").
pub fn text(f: &Finished) -> String {
    let s = f.secs.round().max(0.0) as i64;
    let time = if s >= 60 { format!("{} min {} s", s / 60, s % 60) } else { format!("{s} s") };
    match f.tokens.filter(|t| *t > 0) {
        Some(t) => format!("Reply finished · {} tokens in {time}", crate::text_util::thousands(t)),
        None => format!("Reply finished · {time}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_long_reply_is_told() {
        let mut w = ReplyWatch::default();
        assert_eq!(w.ended(5.0, Some(10), false), None, "nothing ran");
        w.busy(0.0, Some(3.0));
        w.busy(10.0, Some(400.0));
        assert_eq!(w.ended(12.0, Some(420), false), None, "12 s is short");
        w.busy(100.0, None);
        w.busy(130.0, Some(1200.0));
        let f = w.ended(142.4, None, false).unwrap();
        assert_eq!(f, Finished { tokens: Some(1200), secs: 42.400000000000006 });
        assert_eq!(text(&f), "Reply finished · 1,200 tokens in 42 s");
        assert_eq!(w.ended(200.0, None, false), None, "told once");
    }

    #[test]
    fn an_agent_turn_is_one_reply() {
        let mut w = ReplyWatch::default();
        w.busy(0.0, Some(50.0));
        assert_eq!(w.ended(15.0, Some(50), true), None, "a tool call: the agent comes back");
        w.busy(18.0, Some(300.0));
        let f = w.ended(25.0, Some(300), false).unwrap();
        assert_eq!((f.tokens, f.secs), (Some(300), 25.0));
        assert_eq!(text(&Finished { tokens: None, secs: 125.0 }), "Reply finished · 2 min 5 s");
        w.busy(30.0, None);
        w.reset();
        assert_eq!(w.ended(90.0, None, false), None, "the run ended: nothing to tell");
    }
}
