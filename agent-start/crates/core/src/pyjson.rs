//! Python's `json` module, as far as config files need it: `json.loads` and `json.dumps(indent=2,
//! ensure_ascii=False)` with the document's key order kept, ints kept exact (as their digits), floats written with
//! Python's repr, NaN / Infinity accepted and written like Python does. serde_json cannot keep key order without an
//! extra crate, so the config files use this instead.

use crate::pyutil::py_repr;

#[derive(Debug, Clone, PartialEq)]
pub enum PyValue {
    Null,
    Bool(bool),
    /// An int as its normalized decimal digits ("-0" becomes "0"): Python ints have no size limit.
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<PyValue>),
    /// Key order as in the document; a repeated key keeps its first place and its last value (like a dict).
    Dict(Vec<(String, PyValue)>),
}

impl PyValue {
    pub fn get(&self, key: &str) -> Option<&PyValue> {
        match self {
            PyValue::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `d[key] = value` on a Dict: replaces in place, or appends a new key at the end.
    pub fn set(&mut self, key: &str, value: PyValue) {
        if let PyValue::Dict(items) = self {
            match items.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => items.push((key.to_string(), value)),
            }
        }
    }

    /// `d.pop(key, None)` on a Dict.
    pub fn remove(&mut self, key: &str) -> Option<PyValue> {
        if let PyValue::Dict(items) = self {
            let i = items.iter().position(|(k, _)| k == key)?;
            return Some(items.remove(i).1);
        }
        None
    }

    /// The same value as serde_json sees it (for the typed readers). NaN/inf have no serde_json form: Null.
    pub fn to_serde(&self) -> serde_json::Value {
        use serde_json::Value;
        match self {
            PyValue::Null => Value::Null,
            PyValue::Bool(b) => Value::Bool(*b),
            PyValue::Int(s) => s.parse::<i64>().map(Value::from).or_else(|_| s.parse::<u64>().map(Value::from))
                .unwrap_or_else(|_| s.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or(Value::Null, Value::Number)),
            PyValue::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
            PyValue::Str(s) => Value::String(s.clone()),
            PyValue::List(a) => Value::Array(a.iter().map(PyValue::to_serde).collect()),
            PyValue::Dict(items) => Value::Object(items.iter().map(|(k, v)| (k.clone(), v.to_serde())).collect()),
        }
    }
}

/// A serde_json value as a PyValue (objects in serde_json's key order).
pub fn from_serde(v: &serde_json::Value) -> PyValue {
    use serde_json::Value;
    match v {
        Value::Null => PyValue::Null,
        Value::Bool(b) => PyValue::Bool(*b),
        Value::Number(n) if n.is_f64() => PyValue::Float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => PyValue::Int(n.to_string()),
        Value::String(s) => PyValue::Str(s.clone()),
        Value::Array(a) => PyValue::List(a.iter().map(from_serde).collect()),
        Value::Object(o) => PyValue::Dict(o.iter().map(|(k, v)| (k.clone(), from_serde(v))).collect()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonError {
    pub msg: &'static str,
    pub pos: usize,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err<T>(&self, msg: &'static str) -> Result<T, JsonError> {
        Err(JsonError { msg, pos: self.i })
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn lit(&mut self, word: &str) -> bool {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            return true;
        }
        false
    }

    fn value(&mut self) -> Result<PyValue, JsonError> {
        let Some(&c) = self.s.get(self.i) else { return self.err("Expecting value") };
        match c {
            b'"' => Ok(PyValue::Str(self.string()?)),
            b'{' => self.object(),
            b'[' => self.array(),
            b'n' if self.lit("null") => Ok(PyValue::Null),
            b't' if self.lit("true") => Ok(PyValue::Bool(true)),
            b'f' if self.lit("false") => Ok(PyValue::Bool(false)),
            b'N' if self.lit("NaN") => Ok(PyValue::Float(f64::NAN)),
            b'I' if self.lit("Infinity") => Ok(PyValue::Float(f64::INFINITY)),
            b'-' if self.lit("-Infinity") => Ok(PyValue::Float(f64::NEG_INFINITY)),
            b'-' | b'0'..=b'9' => self.number(),
            _ => self.err("Expecting value"),
        }
    }

    /// `(-?(?:0|[1-9]\d*))(\.\d+)?([eE][-+]?\d+)?`, ASCII digits like Python's scanner.
    fn number(&mut self) -> Result<PyValue, JsonError> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let b = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - b
        };
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => {
                self.i = start;
                return self.err("Expecting value");
            }
        }
        let int_end = self.i;
        let mut is_float = false;
        if self.s.get(self.i) == Some(&b'.') && self.s.get(self.i + 1).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
            digits(self);
            is_float = true;
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                self.i = save;
            } else {
                is_float = true;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).expect("ascii");
        if is_float {
            return Ok(PyValue::Float(text.parse().unwrap_or(f64::NAN)));
        }
        let t = &self.s[start..int_end];
        let s = std::str::from_utf8(t).expect("ascii");
        Ok(PyValue::Int(if s == "-0" { "0".into() } else { s.into() }))
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let h = self.s.get(self.i..self.i + 4).and_then(|h| std::str::from_utf8(h).ok());
        match h.filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| u32::from_str_radix(h, 16).ok()) {
            Some(v) => {
                self.i += 4;
                Ok(v)
            }
            None => self.err("Invalid \\uXXXX escape"),
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.i += 1; // the opening quote
        let mut out = String::new();
        loop {
            let run = self.i;
            while self.i < self.s.len() && !matches!(self.s[self.i], b'"' | b'\\') && self.s[self.i] >= 0x20 {
                self.i += 1;
            }
            out.push_str(std::str::from_utf8(&self.s[run..self.i]).expect("checked utf-8"));
            match self.s.get(self.i) {
                None => return self.err("Unterminated string starting at"),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else { return self.err("Unterminated string starting at") };
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut u = self.hex4()?;
                            if (0xd800..0xdc00).contains(&u) && self.s[self.i..].starts_with(b"\\u") {
                                let save = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xdc00..0xe000).contains(&lo) {
                                    u = 0x10000 + ((u - 0xd800) << 10) + (lo - 0xdc00);
                                } else {
                                    self.i = save;
                                }
                            }
                            // a lone surrogate cannot live in a Rust string (Python keeps it, then fails to save)
                            match char::from_u32(u) {
                                Some(c) => out.push(c),
                                None => return self.err("Lone surrogate (Python reads it but cannot write it)"),
                            }
                        }
                        _ => {
                            self.i -= 2;
                            return self.err("Invalid \\escape");
                        }
                    }
                }
                Some(_) => return self.err("Invalid control character at"),
            }
        }
    }

    fn array(&mut self) -> Result<PyValue, JsonError> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(PyValue::List(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(PyValue::List(items));
                }
                _ => return self.err("Expecting ',' delimiter"),
            }
        }
    }

    fn object(&mut self) -> Result<PyValue, JsonError> {
        self.i += 1;
        let mut d = PyValue::Dict(Vec::new());
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(d);
        }
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'"') {
                return self.err("Expecting property name enclosed in double quotes");
            }
            let k = self.string()?;
            self.ws();
            if self.s.get(self.i) != Some(&b':') {
                return self.err("Expecting ':' delimiter");
            }
            self.i += 1;
            self.ws();
            let v = self.value()?;
            d.set(&k, v);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(d);
                }
                _ => return self.err("Expecting ',' delimiter"),
            }
        }
    }
}

/// `json.loads(text)`.
pub fn loads(text: &str) -> Result<PyValue, JsonError> {
    let mut p = Parser { s: text.as_bytes(), i: 0 };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return p.err("Extra data");
    }
    Ok(v)
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn dump_float(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else {
        py_repr(f)
    }
}

fn dump_into(v: &PyValue, level: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match v {
        PyValue::Null => out.push_str("null"),
        PyValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyValue::Int(s) => out.push_str(s),
        PyValue::Float(f) => out.push_str(&dump_float(*f)),
        PyValue::Str(s) => dump_str(s, out),
        PyValue::List(a) if a.is_empty() => out.push_str("[]"),
        PyValue::Dict(d) if d.is_empty() => out.push_str("{}"),
        PyValue::List(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&pad(level + 1));
                dump_into(x, level + 1, out);
            }
            out.push('\n');
            out.push_str(&pad(level));
            out.push(']');
        }
        PyValue::Dict(d) => {
            out.push('{');
            for (i, (k, x)) in d.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&pad(level + 1));
                dump_str(k, out);
                out.push_str(": ");
                dump_into(x, level + 1, out);
            }
            out.push('\n');
            out.push_str(&pad(level));
            out.push('}');
        }
    }
}

/// `json.dumps(v, ensure_ascii=False, separators=(",", ":"))`.
pub fn dumps_compact(v: &PyValue) -> String {
    fn go(v: &PyValue, out: &mut String) {
        match v {
            PyValue::List(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    go(x, out);
                }
                out.push(']');
            }
            PyValue::Dict(d) => {
                out.push('{');
                for (i, (k, x)) in d.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    dump_str(k, out);
                    out.push(':');
                    go(x, out);
                }
                out.push('}');
            }
            other => dump_into(other, 0, out),
        }
    }
    let mut out = String::new();
    go(v, &mut out);
    out
}

/// `json.dumps(v, indent=2, ensure_ascii=False)`.
pub fn dumps_indent2(v: &PyValue) -> String {
    let mut out = String::new();
    dump_into(v, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_like_python() {
        let v = loads(r#" {"b": [1, 2.50, -0, 1E2, {}], "a": "é\n\"", "b": true, "n": NaN, "x": [] } "#).unwrap();
        assert_eq!(
            dumps_indent2(&v),
            "{\n  \"b\": true,\n  \"a\": \"é\\n\\\"\",\n  \"n\": NaN,\n  \"x\": []\n}"
        );
        let v = loads("[1, 2.5, -0, 1E2, -0.0, 12345678901234567890123]").unwrap();
        assert_eq!(dumps_indent2(&v), "[\n  1,\n  2.5,\n  0,\n  100.0,\n  -0.0,\n  12345678901234567890123\n]");
        assert_eq!(loads(r#""\ud83d\ude00\u00e9""#).unwrap(), PyValue::Str("😀é".into()));
        for bad in ["", "[1,]", "{\"a\" 1}", "01", "[1] x", "\"a\tb\"", "{'a': 1}", "\"\\ud800\""] {
            assert!(loads(bad).is_err(), "{bad:?}");
        }
    }
}
