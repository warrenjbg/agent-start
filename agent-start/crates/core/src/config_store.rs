//! Port of `config_store.py`'s config file format: read (`load_config`: the file merged over DEFAULTS), write
//! (`save_config`: atomic temp file + rename) and `update` (one locked read-modify-write), byte-compatible with the
//! files the Python app writes: `json.dump(indent=2, ensure_ascii=False)` + "\n", written in text mode on Windows,
//! so every line ends in CRLF. Reading accepts a UTF-8 BOM (Notepad's "UTF-8 with BOM").
//!
//! This is the one module of the crate that touches files (std::fs only, no Windows calls): the brief for the port
//! keeps read/write/update together so their bytes are checked as one. The data folder (AGENT_START_HOME,
//! %APPDATA%) is the caller's business: every function takes the path.

use crate::pyjson::{JsonError, PyValue, dumps_indent2, loads};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// DEFAULTS of config_store.py, in its key order.
pub fn defaults() -> PyValue {
    let s = |x: &str| PyValue::Str(x.into());
    let i = |n: i64| PyValue::Int(n.to_string());
    let list = |xs: &[&str]| PyValue::List(xs.iter().map(|x| PyValue::Str((*x).into())).collect());
    PyValue::Dict(vec![
        ("target_os".into(), s("windows")),
        ("backend".into(), s("strata")),
        ("model_name".into(), s("swift-1.5-iq3_s")),
        ("strata_dir".into(), s("")),
        ("launcher_bat".into(), s("")),
        ("launch_cmd".into(), list(&[])),
        ("launch_cwd".into(), s("")),
        ("endpoint_url".into(), s("http://127.0.0.1:8080/v1")),
        ("port".into(), i(8080)),
        ("ready_timeout_s".into(), i(180)),
        ("stop_timeout_s".into(), i(20)),
        ("min_ram_mb".into(), i(250)),
        ("min_vram_mb".into(), i(200)),
        ("min_game_ram_mb".into(), i(50)),
        ("game_exclude".into(), list(&["wallpaper32.exe", "wallpaper64.exe"])),
        ("game_dirs".into(), list(&["steamapps", "Epic Games", "Riot Games", "XboxGames", "GOG Galaxy", "Battle.net"])),
        ("user_whitelist".into(), list(&[])),
    ])
}

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    /// Not UTF-8 (Python raises UnicodeDecodeError).
    Encoding,
    Json(JsonError),
    /// Valid JSON, but not an object.
    NotAnObject,
}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        ConfigError::Io(e)
    }
}

/// The text of a config file as `open(encoding="utf-8-sig")` reads it (text mode: CRLF / CR become LF, which JSON
/// treats as whitespace anyway; inside strings they are escaped, so nothing else changes).
pub fn decode(bytes: &[u8]) -> Result<String, ConfigError> {
    let b = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(b).map_err(|_| ConfigError::Encoding)?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `load_config` on the file's bytes: the object merged over DEFAULTS (`cfg.update(data)`).
pub fn parse_config(bytes: &[u8]) -> Result<PyValue, ConfigError> {
    let data = loads(&decode(bytes)?).map_err(ConfigError::Json)?;
    let PyValue::Dict(items) = data else { return Err(ConfigError::NotAnObject) };
    let mut cfg = defaults();
    for (k, v) in items {
        cfg.set(&k, v);
    }
    Ok(cfg)
}

/// The bytes `save_config` writes for `cfg`.
pub fn serialize_config(cfg: &PyValue) -> Vec<u8> {
    (dumps_indent2(cfg) + "\n").replace('\n', "\r\n").into_bytes()
}

static LOCK: Mutex<()> = Mutex::new(());

fn locked<T>(f: impl FnOnce() -> T) -> T {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    f()
}

fn load_unlocked(path: &Path) -> Result<PyValue, ConfigError> {
    match fs::read(path) {
        Ok(b) => parse_config(&b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(defaults()),
        Err(e) => Err(e.into()),
    }
}

/// config.json merged over DEFAULTS; a missing file gives DEFAULTS. Other errors are returned (Python raises).
pub fn load_config(path: &Path) -> Result<PyValue, ConfigError> {
    locked(|| load_unlocked(path))
}

/// A temp name like `tempfile.mkstemp(prefix=".config-", suffix=".json")`: 8 chars of [a-z0-9_].
fn temp_name(seed: u64) -> String {
    const ABC: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    let mut x = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut name = String::from(".config-");
    for _ in 0..8 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        name.push(ABC[(x % ABC.len() as u64) as usize] as char);
    }
    name + ".json"
}

/// `CONFIG_TEMP_RE.fullmatch(name)`: a temp file name save_config makes.
pub fn is_config_temp_name(name: &str) -> bool {
    name.strip_prefix(".config-")
        .and_then(|r| r.strip_suffix(".json"))
        .is_some_and(|mid| mid.len() == 8 && mid.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

fn replace_with_retries(src: &Path, dst: &Path) -> io::Result<()> {
    for attempt in 0..5u64 {
        match fs::rename(src, dst) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && attempt < 4 => {
                std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
            }
            other => return other,
        }
    }
    unreachable!("the last attempt returns")
}

fn save_unlocked(cfg: &PyValue, path: &Path) -> io::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let (mut tmp, mut file) = (PathBuf::new(), None);
    for k in 0..100u64 {
        tmp = dir.join(temp_name(nanos ^ (u64::from(std::process::id()) << 32) ^ k.wrapping_mul(0x5851_f42d)));
        match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => {
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let mut f = file.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "no free temp name"))?;
    let result = f
        .write_all(&serialize_config(cfg))
        .and_then(|_| f.sync_all())
        .and_then(|_| {
            drop(f);
            replace_with_retries(&tmp, path)
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Atomically write cfg to `path` (temp file in the same folder + rename).
pub fn save_config(cfg: &PyValue, path: &Path) -> io::Result<()> {
    locked(|| save_unlocked(cfg, path))
}

/// One locked read-modify-write: load (merged over DEFAULTS), let `f` change it, save, return what was saved. An
/// error from loading or from `f` writes nothing.
pub fn update<E: From<ConfigError>>(path: &Path, f: impl FnOnce(&mut PyValue) -> Result<(), E>) -> Result<PyValue, E> {
    locked(|| {
        let mut cfg = load_unlocked(path)?;
        f(&mut cfg)?;
        save_unlocked(&cfg, path).map_err(ConfigError::Io)?;
        Ok(cfg)
    })
}

/// state.json as Python's load_state reads it: the object, or an empty one when missing, unreadable or not an object.
pub fn load_state(path: &Path) -> PyValue {
    fs::read(path)
        .ok()
        .and_then(|b| decode(&b).ok())
        .and_then(|t| loads(&t).ok())
        .filter(|v| matches!(v, PyValue::Dict(_)))
        .unwrap_or(PyValue::Dict(Vec::new()))
}

/// save_state: merge `update` into state.json (one locked read-modify-write, same writer as config.json). Errors
/// are returned; the Python app ignores them, and so may the caller.
pub fn save_state(path: &Path, update: &[(&str, PyValue)]) -> io::Result<()> {
    locked(|| {
        let mut state = load_state(path);
        for (k, v) in update {
            state.set(k, v.clone());
        }
        save_unlocked(&state, path)
    })
}

/// 'http://127.0.0.1:8080/v1' -> 'http://127.0.0.1:8080'.
pub fn server_root(endpoint_url: &str) -> &str {
    let url = endpoint_url.trim_end_matches('/');
    url.strip_suffix("/v1").unwrap_or(url)
}

#[cfg(test)]
pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("agentstart-core-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_merges_and_keeps_unknown_keys() {
        let p = temp_dir("state").join("state.json");
        assert_eq!(load_state(&p), PyValue::Dict(vec![]));
        fs::write(&p, "\u{feff}{\"geometry\": \"1x1\", \"idle_off_min\": 15}").unwrap();
        save_state(&p, &[("idle_off_min", PyValue::Int("30".into())), ("reopen_after", PyValue::Bool(false))])
            .unwrap();
        let text = fs::read_to_string(&p).unwrap();
        let want = "{\r\n  \"geometry\": \"1x1\",\r\n  \"idle_off_min\": 30,\r\n  \"reopen_after\": false\r\n}\r\n";
        assert_eq!(text, want);
        fs::write(&p, "[1]").unwrap();
        assert_eq!(load_state(&p), PyValue::Dict(vec![]));
    }

    #[test]
    fn defaults_and_merge() {
        let d = load_config(&temp_dir("missing").join("config.json")).unwrap();
        assert_eq!(d.get("strata_dir"), Some(&PyValue::Str(String::new())));
        assert_eq!(d.get("launch_cmd"), Some(&PyValue::List(vec![])));
        assert_eq!(d.get("endpoint_url"), Some(&PyValue::Str("http://127.0.0.1:8080/v1".into())));
        let cfg = parse_config(b"\xef\xbb\xbf{\"port\": 9931, \"zz\": 1}").unwrap();
        let PyValue::Dict(items) = &cfg else { panic!() };
        assert_eq!(items[8], ("port".into(), PyValue::Int("9931".into())));
        assert_eq!(items.last().unwrap().0, "zz");
        assert!(matches!(parse_config(b"[1]"), Err(ConfigError::NotAnObject)));
        assert!(matches!(parse_config(b"{\"a\": \xff}"), Err(ConfigError::Encoding)));
        assert!(matches!(parse_config(b"{nope"), Err(ConfigError::Json(_))));
    }

    #[test]
    fn save_update_and_temps() {
        let dir = temp_dir("save");
        let p = dir.join("config.json");
        let out = update::<ConfigError>(&p, |c| {
            c.set("x", PyValue::Int("1".into()));
            Ok(())
        })
        .unwrap();
        let disk = parse_config(&fs::read(&p).unwrap()).unwrap();
        assert_eq!(out, disk);
        assert!(fs::read(&p).unwrap().ends_with(b"\r\n}\r\n"));
        // an error from the change writes nothing
        let r = update::<ConfigError>(&p, |c| {
            c.set("x", PyValue::Int("2".into()));
            Err(ConfigError::NotAnObject)
        });
        assert!(r.is_err());
        assert_eq!(parse_config(&fs::read(&p).unwrap()).unwrap().get("x"), Some(&PyValue::Int("1".into())));
        // two threads changing different keys keep both changes
        let p2 = p.clone();
        let t = std::thread::spawn(move || {
            for n in 0..25 {
                update::<ConfigError>(&p2, |c| {
                    let _: () = c.set("a", PyValue::Int((n + 1).to_string()));
                    Ok(())
                }).unwrap();
            }
        });
        for n in 0..25 {
            update::<ConfigError>(&p, |c| {
                let _: () = c.set("b", PyValue::Int((n + 1).to_string()));
                Ok(())
            }).unwrap();
        }
        t.join().unwrap();
        let disk = load_config(&p).unwrap();
        assert_eq!((disk.get("a"), disk.get("b")), (Some(&PyValue::Int("25".into())), Some(&PyValue::Int("25".into()))));
        let left: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".config-")).collect();
        assert!(left.is_empty(), "no temp file left behind");
        assert!(is_config_temp_name(&temp_name(42)) && !is_config_temp_name(".config-ABCDEFGH.json"));
        assert!(!is_config_temp_name(".config-dir1234.json") && is_config_temp_name(".config-dir12345.json"));
        assert_eq!(server_root("http://127.0.0.1:8080/v1/"), "http://127.0.0.1:8080");
        assert_eq!(server_root("http://h:1"), "http://h:1");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    use crate::golden::load;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// The scripted change the generator's update() applies (same on both sides).
    fn change(c: &mut PyValue) {
        c.set("port", PyValue::Int("9931".into()));
        c.remove("user_whitelist");
        c.set("new_key", PyValue::List(vec![PyValue::Str("é\u{1}\"".into()), PyValue::Float(0.1), PyValue::Null]));
    }

    #[test]
    fn parity_with_python() {
        let g = load("config_store");
        let dir = temp_dir("golden");
        for (n, c) in g["files"].as_array().unwrap().iter().enumerate() {
            let input = unhex(c["in"].as_str().unwrap());
            let p = dir.join(format!("c{n}.json"));
            fs::write(&p, &input).unwrap();
            let got = load_config(&p).map(|cfg| {
                let q = dir.join(format!("s{n}.json"));
                save_config(&cfg, &q).unwrap();
                fs::read(&q).unwrap()
            });
            match c["saved"].as_str() {
                Some(h) => assert_eq!(got.as_ref().ok(), Some(&unhex(h)), "file {n}: {:?}", String::from_utf8_lossy(&input)),
                None => assert!(got.is_err(), "file {n} must fail: {:?}", String::from_utf8_lossy(&input)),
            }
            let upd = update::<ConfigError>(&p, |cfg| {
                change(cfg);
                Ok(())
            });
            match c["updated"].as_str() {
                Some(h) => {
                    assert!(upd.is_ok());
                    assert_eq!(fs::read(&p).unwrap(), unhex(h), "update {n}");
                }
                None => assert!(upd.is_err() && fs::read(&p).unwrap() == input, "update {n} must fail, file kept"),
            }
        }
        for c in g["server_root"].as_array().unwrap() {
            assert_eq!(server_root(c[0].as_str().unwrap()), c[1].as_str().unwrap());
        }
        for c in g["temp_names"].as_array().unwrap() {
            assert_eq!(is_config_temp_name(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "{}", c[0]);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
