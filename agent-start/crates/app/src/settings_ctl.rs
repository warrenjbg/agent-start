//! The Settings window's logic (settings_dialog.py, the parts the Rust app acts on): the Behaviour choices' labels,
//! the Protected apps and "Not a game" lists, the engine's files (Strata launcher, llama-server.exe, models folder)
//! and Start with Windows. Lists and files become a [`ConfigWrite`] for config.json (the Python app's format); the
//! Behaviour choices go through engine_ctl, which applies them at once and saves them to state.json. Nothing here
//! writes a file, the registry or touches a process: main.rs carries the results out ([`models_folder`] only reads
//! state.json).

use std::sync::Arc;

use agent_start_core::game_watch;
use agent_start_core::idle_watch;
use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::llama_models;
use agent_start_core::model_menu;
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::watch_controller::{GAME_ACTIONS, RESUME_ACTIONS, action_label, resume_label};

use crate::engine_ctl::{Behaviour, ConfigWrite};

/// state.json key of the models folder chosen in Settings (the Rust app's own key; the Python app keeps unknown
/// keys when it saves state.json, and has no such setting: it uses the folder of the model in use).
pub const MODELS_FOLDER_KEY: &str = "models_folder";

/// The folder the model picker and the Models window list: the one chosen in Settings while it exists, else the
/// folder of the model in use, else Downloads\llama-models (models_ctl::download_dir).
pub fn models_folder(cfg: &serde_json::Value) -> String {
    let state = agent_start_core::config_store::load_state(
        &agent_start_system::engine_sys::data_dir().join("state.json"),
    );
    match state.get(MODELS_FOLDER_KEY) {
        Some(PyValue::Str(s)) if !s.is_empty() && std::path::Path::new(s).is_dir() => s.clone(),
        _ => crate::models_ctl::download_dir(cfg),
    }
}

/// What Start with Windows says now: on at all, and whether the entry starts THIS program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutostartNow {
    pub on: bool,
    pub here: bool,
}

pub struct SettingsCtl {
    pub engine_id: String,
    pub protected: Vec<String>,
    pub not_game: Vec<String>,
    pub launcher: String,
    pub program: String,
    pub models_folder: String,
    pub autostart: AutostartNow,
    pub message: String,
    pub error: bool,
}

fn strs(v: Option<&PyValue>) -> Vec<String> {
    match v {
        Some(PyValue::List(a)) => a
            .iter()
            .filter_map(|x| match x {
                PyValue::Str(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// whitelist_modal.norm: casefold, without ".exe".
fn norm(name: &str) -> String {
    let n = name.to_lowercase();
    n.strip_suffix(".exe").map(str::to_string).unwrap_or(n)
}

/// detector.update_whitelist's cleaning: .exe names only, each once, sorted case-insensitively.
pub fn clean_whitelist(names: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for a in names {
        let s = a.trim();
        if s.is_empty() || !s.to_lowercase().ends_with(".exe") || s.chars().count() <= 4 {
            continue;
        }
        let k = norm(s);
        if !seen.contains(&k) {
            seen.push(k);
            out.push(s.to_string());
        }
    }
    out.sort_by_key(|s| s.to_lowercase());
    out
}

fn set_list(c: &mut PyValue, key: &str, list: Vec<String>) {
    c.set(key, PyValue::List(list.into_iter().map(PyValue::Str).collect()));
}

/// Protected apps: add or remove one name in the list ON DISK (inside the locked write), so a change made
/// elsewhere meanwhile is kept.
fn protected_write(name: String, add: bool) -> ConfigWrite {
    Arc::new(move |c: &mut PyValue| {
        let mut cur = strs(c.get("user_whitelist"));
        if add {
            cur.push(name.clone());
        } else {
            cur.retain(|n| norm(n.trim()) != norm(name.trim()));
        }
        set_list(c, "user_whitelist", clean_whitelist(&cur));
    })
}

/// Not a game: game_watch.exclude_add / exclude_remove on the list on disk.
pub(crate) fn not_game_write(name: String, add: bool) -> ConfigWrite {
    Arc::new(move |c: &mut PyValue| {
        let cur = serde_json::json!({ "game_exclude": strs(c.get("game_exclude")) });
        let next = if add { game_watch::exclude_add(&cur, &name) } else { game_watch::exclude_remove(&cur, &name) };
        set_list(c, "game_exclude", serde_json::from_value(next["game_exclude"].clone()).unwrap_or_default());
    })
}

/// The Behaviour rows: (key, label, choices, chosen index). Choices as the Python Settings shows them.
pub fn behaviour_rows(b: &Behaviour) -> Vec<(&'static str, &'static str, Vec<String>, usize)> {
    let game: Vec<String> = GAME_ACTIONS.iter().map(|a| action_label(a, &b.engine)).collect();
    let resume: Vec<String> = RESUME_ACTIONS.iter().map(|a| resume_label(a, &b.engine)).collect();
    let pos = |list: &[&str], a: &str| list.iter().position(|x| *x == a).unwrap_or(0);
    vec![
        ("games", "A game starts", game.clone(), pos(&GAME_ACTIONS, b.game_action)),
        ("memory", "Memory runs low", game, pos(&GAME_ACTIONS, b.memory_action)),
        ("resume", "That app closes", resume, pos(&RESUME_ACTIONS, b.resume_action)),
        (
            "idle",
            "Idle with no requests",
            idle_watch::labels(),
            idle_watch::CHOICES_MIN.iter().position(|m| *m == b.idle_minutes).unwrap_or(0),
        ),
    ]
}

/// The value engine_ctl.set_choice takes for row `key`'s entry `i`.
pub fn choice_value(key: &str, i: usize) -> Option<String> {
    match key {
        "games" | "memory" => GAME_ACTIONS.get(i).map(|a| a.to_string()),
        "resume" => RESUME_ACTIONS.get(i).map(|a| a.to_string()),
        "idle" => idle_watch::CHOICES_MIN.get(i).map(|m| m.to_string()),
        _ => None,
    }
}

impl SettingsCtl {
    pub fn load(cfg: &PyValue, state: &PyValue, models_folder: String, autostart: AutostartNow) -> Self {
        let json = cfg.to_serde();
        let engine_id = agent_start_core::engines::backend_of(&json);
        let launcher = match &json {
            serde_json::Value::Object(m) => launcher_bat::configured_bat(m).unwrap_or_default(),
            _ => String::new(),
        };
        let program = llama_models::configured_program(cfg).unwrap_or_default();
        let folder = match state.get(MODELS_FOLDER_KEY) {
            Some(PyValue::Str(s)) if !s.is_empty() => s.clone(),
            _ => models_folder,
        };
        Self {
            engine_id,
            protected: strs(cfg.get("user_whitelist")),
            not_game: strs(cfg.get("game_exclude")),
            launcher,
            program,
            models_folder: folder,
            autostart,
            message: String::new(),
            error: false,
        }
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.message = text.into();
        self.error = error;
    }

    /// Protected apps (the sweep never closes them): add one .exe name.
    pub fn add_protected(&mut self, name: &str) -> Option<ConfigWrite> {
        let name = ntpath::basename(name.trim().trim_matches('"').replace('/', "\\").as_str()).trim().to_string();
        if !name.to_lowercase().ends_with(".exe") || name.chars().count() <= 4 {
            self.say("Type the program's file name, for example obs64.exe", true);
            return None;
        }
        let mut next = self.protected.clone();
        next.push(name.clone());
        let next = clean_whitelist(&next);
        if next.len() == clean_whitelist(&self.protected).len() {
            self.say(format!("{name} is already protected"), false);
            return None;
        }
        self.protected = next;
        self.say(format!("{name} is protected: it is never closed for the engine"), false);
        Some(protected_write(name, true))
    }

    pub fn remove_protected(&mut self, i: usize) -> Option<ConfigWrite> {
        if i >= self.protected.len() {
            return None;
        }
        let gone = self.protected.remove(i);
        self.protected = clean_whitelist(&self.protected);
        self.say(format!("{gone} is no longer protected"), false);
        Some(protected_write(gone, false))
    }

    /// "Not a game": programs that never count as a game, even in a game folder (game_watch.exclude_add).
    pub fn add_not_game(&mut self, name: &str) -> Option<ConfigWrite> {
        let cur = serde_json::json!({ "game_exclude": self.not_game });
        let next: Vec<String> =
            serde_json::from_value(game_watch::exclude_add(&cur, name)["game_exclude"].clone()).unwrap_or_default();
        if next.len() == self.not_game.len() {
            self.say("Type a program's file name that is not on the list yet", true);
            return None;
        }
        self.say(format!("{} never counts as a game", next.last().cloned().unwrap_or_default()), false);
        self.not_game = next;
        Some(not_game_write(name.to_string(), true))
    }

    pub fn remove_not_game(&mut self, i: usize) -> Option<ConfigWrite> {
        let name = self.not_game.get(i)?.clone();
        let cur = serde_json::json!({ "game_exclude": self.not_game });
        let next: Vec<String> =
            serde_json::from_value(game_watch::exclude_remove(&cur, &name)["game_exclude"].clone()).unwrap_or_default();
        self.not_game = next;
        self.say(format!("{name} can count as a game again"), false);
        Some(not_game_write(name, false))
    }

    /// Strata: the launcher file (parsed by `read`, never run). Its keys are written as the model menu writes them;
    /// a context / vision choice stored for its run config is kept.
    pub fn set_launcher(&mut self, path: &str, read: &dyn Fn(&str) -> Result<LauncherInfo, String>)
        -> Option<ConfigWrite> {
        let path = path.trim().trim_matches('"').to_string();
        if !ntpath::isabs(&path) {
            self.say("Give the launcher's full path, for example C:\\Strata\\run-model.bat", true);
            return None;
        }
        match read(&path) {
            Ok(info) => {
                self.launcher = info.bat_path.clone();
                self.say(format!("Launcher set · {}", info.model_name), false);
                Some(Arc::new(move |c: &mut PyValue| model_menu::apply_strata(c, &info, None)))
            }
            Err(e) => {
                self.say(e, true);
                None
            }
        }
    }

    /// llama.cpp: the llama-server.exe to start. Its arguments stay (a Strata command is not llama.cpp's: none).
    pub fn set_program(&mut self, path: &str, is_file: &dyn Fn(&str) -> bool) -> Option<ConfigWrite> {
        let prog = path.trim().trim_matches('"').to_string();
        let base = ntpath::basename(&prog).to_lowercase();
        if !ntpath::isabs(&prog) || base != llama_models::SERVER_EXE {
            self.say("Give the full path of llama-server.exe", true);
            return None;
        }
        if !is_file(&prog) {
            self.say(format!("Not found: {prog}"), true);
            return None;
        }
        self.program = prog.clone();
        self.say("llama-server.exe set · pick the model in Model…", false);
        Some(Arc::new(move |c: &mut PyValue| {
            let args: Vec<String> = if llama_models::configured_program(c).is_some() {
                llama_models::launch_cmd(c)[1..].to_vec()
            } else {
                Vec::new()
            };
            let mut cmd = vec![PyValue::Str(prog.clone())];
            cmd.extend(args.into_iter().map(PyValue::Str));
            c.set("launch_cmd", PyValue::List(cmd));
            c.set("launch_cwd", PyValue::Str(ntpath::dirname(&prog)));
        }))
    }

    /// llama.cpp: the folder Model… and Models… list (saved to state.json).
    pub fn set_models_folder(&mut self, path: &str, is_dir: &dyn Fn(&str) -> bool) -> Option<PyValue> {
        let folder = ntpath::normpath(path.trim().trim_matches('"'));
        if !ntpath::isabs(&folder) || !is_dir(&folder) {
            self.say("Give an existing folder's full path", true);
            return None;
        }
        self.models_folder = folder.clone();
        self.say("Models folder set", false);
        Some(PyValue::Str(folder))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;

    fn ctl() -> SettingsCtl {
        let cfg = loads(r#"{"backend": "llama_cpp", "user_whitelist": ["obs64.exe"], "game_exclude": ["x.exe"],
                          "launch_cmd": ["C:\\L\\llama-server.exe", "-m", "a.gguf", "--port", "9931"]}"#)
            .unwrap();
        SettingsCtl::load(&cfg, &PyValue::Dict(vec![]), r"C:\M".into(), AutostartNow::default())
    }

    #[test]
    fn protected_apps_are_cleaned_like_python() {
        let names: Vec<String> = ["b.exe", "A.EXE", "a.exe", " ", ".exe", "notes.txt", "c.exe "]
            .map(String::from)
            .to_vec();
        assert_eq!(clean_whitelist(&names), vec!["A.EXE", "b.exe", "c.exe"]);
        let mut c = ctl();
        assert!(c.add_protected("OBS64.exe").is_none(), "the same app in another spelling");
        assert!(c.add_protected("notepad").is_none() && c.error);
        let w = c.add_protected(r"C:\Tools\Discord.exe").unwrap();
        // the list on disk, where another app added one meanwhile: kept
        let mut cfg = loads(r#"{"user_whitelist": ["obs64.exe", "Steam.exe"]}"#).unwrap();
        w(&mut cfg);
        assert_eq!(strs(cfg.get("user_whitelist")), vec!["Discord.exe", "obs64.exe", "Steam.exe"]);
        assert_eq!(c.protected, vec!["Discord.exe", "obs64.exe"]);
        let w = c.remove_protected(0).unwrap();
        w(&mut cfg);
        assert_eq!(strs(cfg.get("user_whitelist")), vec!["obs64.exe", "Steam.exe"]);
    }

    #[test]
    fn not_a_game_list() {
        let mut c = ctl();
        assert!(c.add_not_game("X.EXE").is_none());
        let w = c.add_not_game(r"D:\Mods\Vortex.exe").unwrap();
        let mut cfg = loads(r#"{"game_exclude": ["x.exe"]}"#).unwrap();
        w(&mut cfg);
        assert_eq!(strs(cfg.get("game_exclude")), vec!["x.exe", "Vortex.exe"]);
        c.remove_not_game(0).unwrap()(&mut cfg);
        assert_eq!(strs(cfg.get("game_exclude")), vec!["Vortex.exe"]);
    }

    #[test]
    fn program_keeps_the_arguments_and_is_checked() {
        let mut c = ctl();
        assert!(c.set_program(r"C:\L\python.exe", &|_| true).is_none());
        assert!(c.set_program("llama-server.exe", &|_| true).is_none());
        assert!(c.set_program(r"C:\New\llama-server.exe", &|_| false).is_none());
        let w = c.set_program(r"C:\New\llama-server.exe", &|_| true).unwrap();
        let mut cfg = loads(r#"{"launch_cmd": ["C:\\L\\llama-server.exe", "-m", "a.gguf"]}"#).unwrap();
        w(&mut cfg);
        assert_eq!(llama_models::launch_cmd(&cfg), vec![r"C:\New\llama-server.exe", "-m", "a.gguf"]);
        assert_eq!(cfg.get("launch_cwd"), Some(&PyValue::Str(r"C:\New".into())));
        let mut strata = loads(r#"{"launch_cmd": ["C:\\S\\python.exe", "server.py"]}"#).unwrap();
        w(&mut strata);
        assert_eq!(llama_models::launch_cmd(&strata), vec![r"C:\New\llama-server.exe"]);
    }

    #[test]
    fn launcher_is_read_never_trusted_blindly() {
        let mut c = ctl();
        assert!(c.set_launcher("run-a.bat", &|_| panic!("a relative path is refused before any read")).is_none());
        assert!(c.set_launcher(r"C:\S\run-a.bat", &|_| Err("Python not found: x".into())).is_none());
        assert_eq!(c.message, "Python not found: x");
    }

    #[test]
    fn behaviour_rows_and_values() {
        let b = Behaviour {
            game_action: "ask",
            memory_action: "none",
            resume_action: "on",
            idle_minutes: 30,
            reopen_after: true,
            alias: false,
            alias_supported: true,
            engine: "llama.cpp".into(),
        };
        let rows = behaviour_rows(&b);
        assert_eq!(rows.iter().map(|r| r.3).collect::<Vec<_>>(), vec![1, 2, 1, 2]);
        assert_eq!(choice_value("idle", 2).as_deref(), Some("30"));
        assert_eq!(choice_value("games", 2).as_deref(), Some("none"));
        assert_eq!(choice_value("resume", 9), None);
    }
}
