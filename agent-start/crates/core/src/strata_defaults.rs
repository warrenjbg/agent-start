//! What a Strata model uses for a sampling value nobody set: the table in Strata's own server code
//! (serve/server_parts/http_api.py, MODEL_CARD_SAMPLING), read as text and never run. The file is program code and may
//! change with any version, so only the few shapes it has today are read; anything else in the table gives no defaults
//! at all ("Default" is shown then) rather than some that may be wrong.

use crate::pyjson::PyValue;
use crate::strata_sampling::{self, KEYS, Values};

const TABLE: &str = "MODEL_CARD_SAMPLING";
const GREEDY: &str = "GREEDY_FOR_DRAFTS";
/// The values a request or config can name (http_api.SAMPLING_PARAM_KEYS): all of KEYS before the penalty window.
const NAMED: std::ops::Range<usize> = 0..7;
/// The penalties (http_api.CARD_PENALTIES) in KEYS.
const PENALTIES: std::ops::Range<usize> = 4..7;
/// What a family's entry leaves out because it is the engine's "off", and the window its penalties look back over.
const OFF: [(usize, f64); 5] = [(3, 0.0), (4, 1.0), (5, 0.0), (6, 0.0), (7, 64.0)];

#[derive(Debug, Clone, PartialEq)]
struct Family {
    arch: String,
    thinking: Values,
    instruct: Values,
}

/// The defaults of every family one Strata version knows.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    families: Vec<Family>,
    /// families that may run greedy instead while no value is named (their drafts need it)
    greedy: Vec<String>,
}

/// One model's defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    values: Values,
    may_be_greedy: bool,
}

impl Card {
    /// The default of each value with `set` in place (None: not known).
    pub fn shown(&self, set: &Values) -> Values {
        if self.may_be_greedy && NAMED.clone().all(|i| set[i].is_none()) {
            return Values::default(); // the table, or greedy: it depends on the drafter the engine loads
        }
        let mut v = self.values;
        if set[0] == Some(0.0) {
            // greedy was asked for: Strata leaves the table's penalties out
            for (i, off) in OFF.into_iter().filter(|(i, _)| PENALTIES.contains(i)) {
                v[i] = Some(off);
            }
        }
        v
    }
}

impl Table {
    /// The defaults for a run config's model; None for a family the table does not have.
    pub fn card(&self, run: &PyValue) -> Option<Card> {
        let word = |key: &str| match run.get(key) {
            Some(PyValue::Str(s)) => s.trim().to_lowercase(),
            Some(PyValue::Bool(b)) => if *b { "on" } else { "off" }.to_string(),
            _ => String::new(),
        };
        let arch = match run.get("arch") {
            Some(PyValue::Str(a)) if !a.is_empty() => a.as_str(),
            _ => "qwen4exp", // server.py: cfg.get("arch") or "qwen4exp"
        };
        let f = self.families.iter().find(|f| f.arch == arch)?;
        let off = ["thinking", "effort"].iter().any(|k| matches!(word(k).as_str(), "off" | "none" | "false" | "no" | "0"));
        Some(Card {
            values: if off { f.instruct } else { f.thinking },
            may_be_greedy: self.greedy.iter().any(|g| g == arch),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Name(String),
    Str(String),
    Num(f64),
    Op(char),
}

struct Tok {
    kind: Kind,
    /// the first thing on an unindented line, outside every bracket
    start: bool,
}

/// Python source as tokens, without its comments. None: a string that does not end, or brackets that do not match.
fn tokens(text: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i, mut depth) = (Vec::new(), 0, 0usize);
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    while i < c.len() {
        let start = depth == 0 && (i == 0 || c[i - 1] == '\n');
        let ch = c[i];
        let from = i;
        if ch.is_whitespace() || ch == '\u{feff}' {
            i += 1;
            continue;
        }
        if ch == '#' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let mut prefixed = false;
        if ch.is_alphabetic() || ch == '_' {
            while at(i).is_alphanumeric() || at(i) == '_' {
                i += 1;
            }
            let name: String = c[from..i].iter().collect();
            prefixed = matches!(at(i), '"' | '\'') && name.len() <= 2 && name.to_lowercase().chars().all(|x| "rbfu".contains(x));
            if !prefixed {
                out.push(Tok { kind: Kind::Name(name), start });
                continue;
            }
        }
        if matches!(at(i), '"' | '\'') {
            let q = at(i);
            let triple = at(i + 1) == q && at(i + 2) == q;
            i += if triple { 3 } else { 1 };
            let (body, mut escaped) = (i, false);
            loop {
                let x = *c.get(i)?;
                if x == '\\' {
                    (escaped, i) = (true, i + 2);
                } else if x == '\n' && !triple {
                    return None;
                } else if x == q && (!triple || (at(i + 1) == q && at(i + 2) == q)) {
                    break;
                } else {
                    i += 1;
                }
            }
            let s: String = c[body..i].iter().collect();
            i += if triple { 3 } else { 1 };
            // an f-string or an escape is not the plain name the table is made of
            out.push(Tok { kind: if prefixed || escaped { Kind::Op('?') } else { Kind::Str(s) }, start });
            continue;
        }
        if ch.is_ascii_digit() {
            while at(i).is_alphanumeric() || matches!(at(i), '.' | '_') {
                i += 1;
            }
            let n: String = c[from..i].iter().collect();
            out.push(Tok { kind: n.parse().map_or(Kind::Op('?'), Kind::Num), start });
            continue;
        }
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        out.push(Tok { kind: Kind::Op(ch), start });
        i += 1;
    }
    (depth == 0).then_some(out)
}

/// Reads along the tokens; every step is None when something else is there.
struct Reader<'a> {
    toks: &'a [Tok],
    i: usize,
}

impl Reader<'_> {
    fn op(&mut self, c: char) -> Option<()> {
        let ok = self.is(c);
        self.i += usize::from(ok);
        ok.then_some(())
    }

    fn is(&self, c: char) -> bool {
        self.toks.get(self.i).is_some_and(|t| t.kind == Kind::Op(c))
    }

    fn name(&mut self, want: &str) -> Option<()> {
        let ok = matches!(&self.toks.get(self.i)?.kind, Kind::Name(n) if n == want);
        self.i += usize::from(ok);
        ok.then_some(())
    }

    fn string(&mut self) -> Option<String> {
        let Kind::Str(s) = &self.toks.get(self.i)?.kind else { return None };
        self.i += 1;
        Some(s.clone())
    }

    /// `item, item, …` up to `close`, which is read too.
    fn list<T>(&mut self, close: char, item: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let mut out = Vec::new();
        while !self.is(close) {
            out.push(item(self)?);
            if !self.is(close) {
                self.op(',')?;
            }
        }
        self.op(close)?;
        Some(out)
    }

    /// {"temperature": 1.0, "top_p": 0.95}
    fn values(&mut self) -> Option<Values> {
        self.op('{')?;
        let items = self.list('}', |r| {
            let key = r.string()?;
            r.op(':')?;
            let Kind::Num(n) = r.toks.get(r.i)?.kind else { return None };
            r.i += 1;
            Some((key, n))
        })?;
        let mut v = Values::default();
        for (i, off) in OFF {
            v[i] = Some(off);
        }
        for (key, n) in items {
            if let Some(i) = KEYS.iter().position(|k| k.id == key) {
                v[i] = Some(n).filter(|n| strata_sampling::valid(&KEYS[i], *n));
            }
        }
        Some(v)
    }

    /// {"thinking": {…}, "instruct": {…}}
    fn states(&mut self) -> Option<(Values, Values)> {
        self.op('{')?;
        let items = self.list('}', |r| {
            let key = r.string()?;
            r.op(':')?;
            Some((key, r.values()?))
        })?;
        let one = |want: &str| items.iter().rev().find(|(k, _)| k == want).map(|(_, v)| *v);
        Some((one("thinking")?, one("instruct")?))
    }

    /// The inside of {"arch": {…}, …}, or of {name: {…} for name in ("arch", …)}, with the closing brace.
    fn families(&mut self) -> Option<Vec<Family>> {
        let family = |arch: String, (thinking, instruct): (Values, Values)| Family { arch, thinking, instruct };
        if let Kind::Name(var) = &self.toks.get(self.i)?.kind {
            let var = var.clone();
            self.i += 1;
            self.op(':')?;
            let states = self.states()?;
            self.name("for")?;
            self.name(&var)?;
            self.name("in")?;
            self.op('(')?;
            let archs = self.list(')', |r| r.string())?;
            self.op('}')?;
            return Some(archs.into_iter().map(|a| family(a, states)).collect());
        }
        self.list('}', |r| {
            let arch = r.string()?;
            r.op(':')?;
            Some(family(arch, r.states()?))
        })
    }

    /// Nothing more belongs to this statement.
    fn done(&self) -> Option<()> {
        self.toks.get(self.i).is_none_or(|t| t.start).then_some(())
    }
}

/// The table in http_api.py's text. None: it is not there, or not written in a way that is known here.
pub fn parse(text: &str) -> Option<Table> {
    let toks = tokens(text)?;
    let (mut table, mut greedy): (Option<Vec<Family>>, Vec<String>) = (None, Vec::new());
    for (i, t) in toks.iter().enumerate() {
        let Kind::Name(name) = &t.kind else { continue };
        let mut r = Reader { toks: &toks, i: i + 1 };
        if name == GREEDY && t.start {
            r.op('=')?;
            r.name("frozenset")?;
            r.op('(')?;
            r.op('{')?;
            greedy = r.list('}', |r| r.string())?;
            r.op(')')?;
            r.done()?;
        }
        if name != TABLE {
            continue;
        }
        if !t.start {
            // inside a function it is only looked up
            r.op('.')?;
            r.name("get")?;
            continue;
        }
        let new = if r.op('=').is_some() {
            table = Some(Vec::new());
            r.op('{')?;
            r.families()?
        } else if r.op('[').is_some() {
            let arch = r.string()?;
            r.op(']')?;
            r.op('=')?;
            let (thinking, instruct) = r.states()?;
            vec![Family { arch, thinking, instruct }]
        } else {
            r.op('.')?;
            r.name("update")?;
            r.op('(')?;
            r.op('{')?;
            let new = r.families()?;
            r.op(')')?;
            new
        };
        r.done()?;
        let all = table.as_mut()?;
        for f in new {
            all.retain(|o| o.arch != f.arch);
            all.push(f);
        }
    }
    table.filter(|t| !t.is_empty()).map(|families| Table { families, greedy })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson::loads;

    /// The table's lines of Strata 0.1.83's http_api.py.
    const REAL: &str = include_str!("../../../../tests/fixtures/strata_defaults/http_api_0.1.83.txt");

    fn shown(text: &str, run: &str, set: &[(usize, f64)]) -> Option<Vec<String>> {
        let card = parse(text)?.card(&loads(run).unwrap())?;
        let mut v = Values::default();
        for (i, n) in set {
            v[*i] = Some(*n);
        }
        Some(card.shown(&v).into_iter().map(strata_sampling::text).collect())
    }

    #[test]
    fn the_keys_are_where_the_ranges_here_say() {
        let ids: Vec<&str> = KEYS.iter().map(|k| k.id).collect();
        assert_eq!(ids[PENALTIES], ["repetition_penalty", "presence_penalty", "frequency_penalty"]);
        assert_eq!((ids[0], ids[3], ids[7], ids[8]), ("temperature", "min_p", "penalty_last_n", "seed"));
    }

    #[test]
    fn the_real_table_gives_each_family_its_defaults() {
        let at = |run: &str| shown(REAL, run, &[]).unwrap();
        let think = ["1", "0.95", "20", "0", "1", "0", "0", "64", ""];
        assert_eq!(at(r#"{"arch": "qwen4exp_q4_lite", "thinking": "on", "effort": "high"}"#), think);
        assert_eq!(at("{}"), think, "no arch: Flash-Next, as the server takes it");
        let plain = ["0.7", "0.8", "20", "0", "1", "1.5", "0", "64", ""];
        assert_eq!(at(r#"{"arch": "qwen4exp_q4_lite", "thinking": "off"}"#), plain);
        assert_eq!(at(r#"{"arch": "qwen4exp_q4_lite", "effort": "none"}"#), plain);
        assert_eq!(at(r#"{"arch": "ling32"}"#)[..3], ["0.6", "0.95", "20"]);
        // set by the loop over names; what its entry leaves out and is no "off" is not known
        assert_eq!(at(r#"{"arch": "inkling2"}"#)[..3], ["1", "", ""]);
        assert_eq!(shown(REAL, r#"{"arch": "brand-new"}"#, &[]), None);
    }

    #[test]
    fn a_family_that_may_run_greedy_says_so_only_once_a_value_is_named() {
        let run = r#"{"arch": "qwen35moe"}"#;
        assert!(shown(REAL, run, &[]).unwrap().iter().all(String::is_empty), "greedy or the table: not known");
        assert!(shown(REAL, run, &[(8, 7.0)]).unwrap().iter().all(String::is_empty), "a seed names no sampling");
        assert_eq!(shown(REAL, run, &[(2, 30.0)]).unwrap()[..6], ["1", "0.95", "20", "0", "1", "1.5"]);
        // temperature 0 asks for greedy: the table's penalties are left out
        assert_eq!(shown(REAL, run, &[(0, 0.0)]).unwrap()[5], "0");
    }

    #[test]
    fn a_table_written_another_way_gives_no_defaults() {
        let real = REAL.replace("\r\n", "\n"); // as git may have checked it out
        assert!(parse(&real).is_some() && parse(&real.replace('\n', "\r\n")).is_some());
        let first = "MODEL_CARD_SAMPLING = {";
        for (a, b) in [
            (first, "CARD_SAMPLING = {"),                                     // renamed
            (first, "MODEL_CARD_SAMPLING: dict = {"),
            (first, "MODEL_CARD_SAMPLING = OTHER | {"),
            (r#""qwen4exp": {"thinking": {"temperature": 1.0"#, r#""qwen4exp": {"thinking": {"temperature": WARM"#),
            (r#""qwen4exp": {"thinking": {"temperature": 1.0"#, r#""qwen4exp": {"thinking": {"temperature": -1.0"#),
            (r#""qwen4exp": {"thinking""#, r#""qwen4exp": {"think""#),
            (r#""qwen4exp": {"thinking""#, r#""qwen4exp: {"thinking""#),      // a string that does not end
            ("MODEL_CARD_SAMPLING.update(", "MODEL_CARD_SAMPLING.merge("),
            ("for arch in (", "for arch in sorted("),
            ("MODEL_CARD_SAMPLING.get(arch)", "MODEL_CARD_SAMPLING.pop(arch)"),
            ("frozenset({", "families({"),
            ("}\n# Qwen4-35B-A3B", "} | OTHER\n# Qwen4-35B-A3B"),                    // more after the table
        ] {
            assert!(real.contains(a), "{a}");
            assert_eq!(parse(&real.replacen(a, b, 1)), None, "{b}");
        }
        assert_eq!(parse(&real[..real.len() / 3]), None, "cut off");
        assert_eq!(parse(&format!("{real}\nMODEL_CARD_SAMPLING[\"ling32\"][\"thinking\"] = X\n")), None);
        assert_eq!(parse(""), None);
        // a value Strata itself would refuse is not shown; a name in a comment or a string is nothing
        let odd = real.replacen(r#""top_k": 20}"#, r#""top_k": 900}"#, 1);
        assert_eq!(shown(&odd, "{}", &[]).unwrap()[..3], ["1", "0.95", ""]);
        assert!(parse(&format!("{real}\n# MODEL_CARD_SAMPLING = 1\nX = \"MODEL_CARD_SAMPLING = 1\"\n")).is_some());
    }
}
