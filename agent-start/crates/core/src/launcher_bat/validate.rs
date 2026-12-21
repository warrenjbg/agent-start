//! Safe-mode path validation, [`LauncherInfo`] and loopback host checks, pre-read / missing-file checks, model-name
//! extraction, and config.json glue for [`super`].

use serde_json::{Map, Value};

use crate::ntpath::{basename, isabs, join, normcase, normpath, splitext};
use crate::pyutil::{py_repr, py_strip};

use super::lex::{ci_full, ci_prefix, decode_bat_bytes};
use super::{BatFs, CLOUD_ATTRS, MAX_BAT_BYTES, MAX_CONFIG_BYTES, Res, ends_with_ci, fail, is_server_script};

// ------------------------------------------------------------------------------------------- safe-mode paths
/// `_RESERVED_RE.fullmatch` (IGNORECASE): con|prn|aux|nul|clock$|conin$|conout$|com[0-9¹²³]|lpt[0-9¹²³]
fn reserved_name(part: &str) -> bool {
    if ["con", "prn", "aux", "nul", "clock$", "conin$", "conout$"].iter().any(|w| ci_full(part, w)) {
        return true;
    }
    ["com", "lpt"].iter().any(|w| {
        ci_prefix(part, w).is_some_and(|i| {
            let mut r = part[i..].chars();
            r.next().is_some_and(|c| c.is_ascii_digit() || matches!(c, '\u{b9}' | '\u{b2}' | '\u{b3}'))
                && r.next().is_none()
        })
    })
}

/// Why `path` must not be touched by an automatic scan, or None when it is an absolute path on a local fixed
/// drive. String checks + the drive type only: never touches the path itself.
pub fn unsafe_path_reason(path: &str, fs: &dyn BatFs) -> Option<&'static str> {
    if path.is_empty() {
        return Some("empty path");
    }
    let s = path.replace('/', "\\");
    if s.contains('\0') {
        return Some("invalid path");
    }
    if s.starts_with("\\\\") || s.starts_with("\\??\\") {
        return Some("network (UNC) or device path");
    }
    let c: Vec<char> = s.chars().take(3).collect();
    if !(c.len() == 3 && c[0].is_ascii_alphabetic() && c[1] == ':' && c[2] == '\\') {
        return Some("not an absolute path on a local drive");
    }
    let tail = &s[3..];
    if tail.chars().any(|c| ":?*\"<>|".contains(c)) {
        return Some("device, stream or wildcard path");
    }
    for part in tail.split('\\') {
        if reserved_name(part.split('.').next().unwrap_or("").trim_end_matches(' ')) {
            return Some("reserved device name");
        }
    }
    if !fs.drive_is_fixed(c[0]) {
        return Some("not on a local fixed drive");
    }
    None
}

pub fn is_local_fixed_path(path: &str, fs: &dyn BatFs) -> bool {
    unsafe_path_reason(path, fs).is_none()
}

pub(super) fn require_safe(path: &str, what: &str, fs: &dyn BatFs) -> Res<()> {
    match unsafe_path_reason(path, fs) {
        Some(reason) => fail(format!("{what} rejected ({reason}): {path}")),
        None => Ok(()),
    }
}

/// A free argv element: refuse UNC / device paths and drive paths that are not on a local fixed drive.
pub(super) fn require_safe_token(tok: &str, bat_name: &str, fs: &dyn BatFs) -> Res<()> {
    let second = tok.split_once('=').map(|(_, v)| v);
    for cand in [Some(tok), second].into_iter().flatten() {
        if cand.is_empty() {
            continue;
        }
        let c = cand.trim_matches('"').replace('/', "\\");
        if c.starts_with("\\\\") || c.starts_with("\\??\\") {
            return fail(format!("{bat_name}: argument rejected (network (UNC) or device path): {tok}"));
        }
        let mut cs = c.chars();
        let letter = cs.next();
        if let Some(l) = letter
            && l.is_ascii_alphabetic()
            && cs.next() == Some(':')
            && cs.next() != Some(':')
            && !fs.drive_is_fixed(l)
        {
            return fail(format!("{bat_name}: argument rejected (not on a local fixed drive): {tok}"));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------- LauncherInfo
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInfo {
    /// absolute path of the .bat
    pub bat_path: String,
    /// python, serve\server.py, args... (absolute paths, no --open)
    pub argv: Vec<String>,
    /// directory the .bat runs the server from
    pub cwd: String,
    /// Strata install root (parent of serve\)
    pub strata_dir: String,
    pub port: u16,
    /// --config file, absolute
    pub config_path: Option<String>,
    pub model_name: String,
    /// the --host given after serve\server.py (last one wins)
    pub host: Option<String>,
}

impl LauncherInfo {
    /// True when --host is not a loopback address: other devices on the network can reach the server.
    pub fn exposed(&self) -> bool {
        self.host.as_deref().is_some_and(|h| !is_loopback_host(h))
    }

    pub fn endpoint_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    pub fn bat_name(&self) -> String {
        basename(&self.bat_path)
    }

    /// engine-neutral name (engines/base.py)
    pub fn path(&self) -> &str {
        &self.bat_path
    }

    pub fn file_name(&self) -> String {
        self.bat_name()
    }

    /// One read-only line for the Settings dialog: model · config file · port.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.model_name.clone()];
        if let Some(c) = self.config_path.as_deref().filter(|c| !c.is_empty()) {
            parts.push(basename(c));
        }
        parts.push(format!("port {}", self.port));
        if self.exposed() {
            parts.push(format!("listens on {} (reachable from other devices)", self.host.as_deref().unwrap_or("")));
        }
        parts.join(" · ")
    }
}

fn ipv4(s: &str) -> Option<u32> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut ip = 0u32;
    for p in parts {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 3 || (p != "0" && p.starts_with('0')) {
            return None;
        }
        let v: u32 = p.parse().ok()?;
        if v > 255 {
            return None;
        }
        ip = ip << 8 | v;
    }
    Some(ip)
}

fn ipv6(s: &str) -> Option<u128> {
    let addr = match s.split_once('%') {
        Some((a, scope)) if !scope.is_empty() && !scope.contains('%') => a,
        Some(_) => return None,
        None => s,
    };
    if addr.is_empty() || addr.chars().count() > 45 {
        return None;
    }
    let mut parts: Vec<String> = addr.split(':').map(str::to_string).collect();
    if parts.len() < 3 {
        return None;
    }
    if parts.last().is_some_and(|p| p.contains('.')) {
        let v4 = ipv4(&parts.pop()?)?;
        parts.push(format!("{:x}", v4 >> 16));
        parts.push(format!("{:x}", v4 & 0xFFFF));
    }
    if parts.len() > 9 {
        return None;
    }
    let n = parts.len();
    let mut skip = None;
    for (i, p) in parts.iter().enumerate().take(n - 1).skip(1) {
        if p.is_empty() {
            if skip.is_some() {
                return None;
            }
            skip = Some(i);
        }
    }
    let (hi, lo, skipped) = match skip {
        Some(k) => {
            let (mut hi, mut lo) = (k, n - k - 1);
            if parts[0].is_empty() {
                hi -= 1;
                if hi > 0 {
                    return None;
                }
            }
            if parts[n - 1].is_empty() {
                lo -= 1;
                if lo > 0 {
                    return None;
                }
            }
            if hi + lo >= 8 {
                return None;
            }
            (hi, lo, 8 - (hi + lo))
        }
        None => {
            if n != 8 || parts[0].is_empty() || parts[n - 1].is_empty() {
                return None;
            }
            (n, 0, 0)
        }
    };
    let hextet = |h: &str| -> Option<u128> {
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit()) || h.len() > 4 {
            return None;
        }
        u128::from_str_radix(h, 16).ok()
    };
    let mut ip: u128 = 0;
    for p in &parts[..hi] {
        ip = ip << 16 | hextet(p)?;
    }
    ip = ip.checked_shl(16 * skipped as u32).unwrap_or(0); // "::" alone skips all 128 bits
    for p in &parts[n - lo..] {
        ip = ip << 16 | hextet(p)?;
    }
    Some(ip)
}

/// localhost / 127.x.x.x / ::1 (brackets allowed). '' , 0.0.0.0, :: , a LAN address or any other name: false.
pub fn is_loopback_host(host: &str) -> bool {
    let h = py_strip(host).trim_matches(['[', ']']).trim_end_matches('.').to_lowercase();
    if h == "localhost" {
        return true;
    }
    if h.contains('/') {
        return false;
    }
    if let Some(v4) = ipv4(&h) {
        return v4 >> 24 == 127;
    }
    match ipv6(&h) {
        Some(ip) if ip >> 32 == 0xFFFF => (ip as u32) >> 24 == 127,
        Some(ip) => ip == 1,
        None => false,
    }
}

// ------------------------------------------------------------------------------------------- file & model checks
/// safe mode: may the config be opened? (local .json, regular file, <= 1 MB, not a cloud-only placeholder)
fn config_stat_ok(config_path: &str, fs: &dyn BatFs) -> bool {
    if unsafe_path_reason(config_path, fs).is_some() || !ends_with_ci(config_path, ".json") {
        return false;
    }
    fs.stat(config_path)
        .is_some_and(|st| st.regular && st.size <= MAX_CONFIG_BYTES && st.attributes & CLOUD_ATTRS == 0)
}

/// The "model" / "model_name" of a config file's bytes (utf-8-sig JSON object), if it has one.
fn config_model(raw: &[u8]) -> Option<String> {
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let data: Value = serde_json::from_str(std::str::from_utf8(body).ok()?).ok()?;
    let obj = data.as_object()?;
    ["model", "model_name"].iter().find_map(|k| match obj.get(*k) {
        Some(Value::String(s)) if !py_strip(s).is_empty() => Some(py_strip(s).to_string()),
        _ => None,
    })
}

fn chars_after(s: &str, n: usize) -> String {
    s.chars().skip(n).collect()
}

/// The config json's model name if it has one, else the config / .bat file name.
///
/// safe: the config is only opened when config_stat_ok() (checked with a stat first); at most 1 MB is read.
pub fn model_name_for(config_path: Option<&str>, bat_path: &str, safe: bool, fs: &dyn BatFs) -> String {
    if let Some(cp) = config_path.filter(|c| !c.is_empty()) {
        let raw = if safe {
            if config_stat_ok(cp, fs) {
                fs.read_file(cp, MAX_CONFIG_BYTES as usize + 1).filter(|r| r.len() as u64 <= MAX_CONFIG_BYTES)
            } else {
                None
            }
        } else {
            fs.read_file(cp, usize::MAX)
        };
        if let Some(name) = raw.as_deref().and_then(config_model) {
            return name;
        }
        let base = basename(cp);
        let stem = splitext(&base).0;
        return if stem.to_lowercase().starts_with("strata-") && stem.chars().count() > 7 {
            chars_after(stem, 7)
        } else {
            stem.to_string()
        };
    }
    let base = basename(bat_path);
    let stem = splitext(&base).0;
    if stem.to_lowercase().starts_with("run-") && stem.chars().count() > 4 { chars_after(stem, 4) } else { stem.into() }
}

/// What `parse_bat` checks before it reads the file: a .bat / .cmd name, in safe mode a vetted path (UNC, device
/// paths, reserved names, non-fixed drives are refused before anything is read), and the 256 KB size limit (by
/// `stat`; a file that cannot be stat'ed is left to the read, which fails). Call it before reading the file.
pub fn check_bat_path(path: &str, safe: bool, fs: &dyn BatFs) -> Res<()> {
    let lower = path.to_lowercase();
    if !(lower.ends_with(".bat") || lower.ends_with(".cmd")) {
        return fail("Choose a .bat file".into());
    }
    if safe {
        require_safe(&fs.abspath(path), "Launcher", fs)?;
    }
    if fs.stat(path).is_some_and(|st| st.size > MAX_BAT_BYTES as u64) {
        return fail(format!("{} is too large to be a launcher", basename(path)));
    }
    Ok(())
}

/// `read_bat_text` after the read: `raw` is the first MAX_BAT_BYTES + 1 bytes of the file; refuses a larger file,
/// then decodes (see [`decode_bat_bytes`]).
pub fn bat_text_from_bytes(raw: &[u8], path: &str, ansi: impl Fn(&[u8]) -> Option<String>) -> Res<String> {
    if raw.len() > MAX_BAT_BYTES {
        return fail(format!("{} is too large to be a launcher", basename(path)));
    }
    Ok(decode_bat_bytes(raw, ansi))
}

/// A short message when something the launcher needs is not on disk, else None.
///
/// safe: a path that is not a local fixed-drive path is reported (never touched); --config must be a .json.
pub fn missing_files(info: &LauncherInfo, safe: bool, fs: &dyn BatFs) -> Option<String> {
    let server = info.argv.iter().skip(1).find(|t| is_server_script(t)).map(String::as_str);
    let python = info.argv.first().map(String::as_str);
    for (label, p) in [("Python", python), ("server.py", server), ("Config", info.config_path.as_deref())] {
        let Some(p) = p.filter(|p| !p.is_empty()) else { continue };
        if safe {
            if let Some(reason) = unsafe_path_reason(p, fs) {
                return Some(format!("{label} path not allowed ({reason}): {p}"));
            }
            if label == "Config" && !ends_with_ci(p, ".json") {
                return Some(format!("Config is not a .json file: {p}"));
            }
        }
        if !fs.isfile(p) {
            return Some(format!("{label} not found: {p}"));
        }
    }
    None
}

// ------------------------------------------------------------------------------------------- config glue
/// Python truthiness of a config value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(v)` of a scalar config value (None for a list / object, see the module docs).
fn py_str(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some("None".into()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => n.as_f64().map(py_repr),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `str(cfg.get(a) or cfg.get(b) or "")`
fn str_or(cfg: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter().map(|k| cfg.get(*k)).find(|v| truthy(*v)).flatten().and_then(py_str).unwrap_or_default()
}

/// Absolute path of config['launcher_bat']; a v1.0 relative name resolves against strata_dir.
pub fn configured_bat(cfg: &Map<String, Value>) -> Option<String> {
    let bat = str_or(cfg, &["launcher_bat"]);
    let mut bat = py_strip(&bat).to_string();
    if bat.is_empty() {
        return None;
    }
    if !isabs(&bat) {
        let sdir = str_or(cfg, &["strata_dir"]);
        let sdir = py_strip(&sdir);
        if sdir.is_empty() {
            return None;
        }
        bat = join(sdir, &bat);
    }
    Some(normpath(&bat))
}

pub fn config_values(info: &LauncherInfo) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("launcher_bat".into(), info.bat_path.clone().into());
    m.insert("launch_cmd".into(), info.argv.clone().into());
    m.insert("launch_cwd".into(), info.cwd.clone().into());
    m.insert("strata_dir".into(), info.strata_dir.clone().into());
    m.insert("port".into(), info.port.into());
    m.insert("endpoint_url".into(), info.endpoint_url().into());
    m.insert("model_name".into(), info.model_name.clone().into());
    m
}

/// Write the launcher-derived keys into cfg.
pub fn apply_to_config(cfg: &mut Map<String, Value>, info: &LauncherInfo) {
    cfg.extend(config_values(info));
}

enum Num {
    Int(i128),
    Float(f64),
}

fn num_of(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => n
            .as_i64()
            .map(|i| Num::Int(i.into()))
            .or_else(|| n.as_u64().map(|u| Num::Int(u.into())))
            .or_else(|| n.as_f64().map(Num::Float)),
        _ => None,
    }
}

/// Python's `==` between two JSON-loaded values (True == 1 == 1.0, containers element by element).
fn py_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (num_of(a), num_of(b)) {
        return match (x, y) {
            (Num::Int(i), Num::Int(j)) => i == j,
            (Num::Float(f), Num::Float(g)) => f == g,
            (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => {
                f.is_finite() && f.fract() == 0.0 && f.abs() < 1e38 && f as i128 == i
            }
        };
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => false,
    }
}

/// True when cfg already launches exactly what `info` describes (nothing to apply).
pub fn same_launch(cfg: &Map<String, Value>, info: &LauncherInfo) -> bool {
    let vals = config_values(info);
    match configured_bat(cfg) {
        Some(cur) if normcase(&cur) == normcase(&info.bat_path) => {}
        _ => return false,
    }
    ["launch_cmd", "strata_dir", "port", "endpoint_url", "model_name"]
        .iter()
        .all(|k| cfg.get(*k).is_some_and(|v| py_eq(v, &vals[*k])))
        && str_or(cfg, &["launch_cwd", "strata_dir"]) == info.cwd
}
