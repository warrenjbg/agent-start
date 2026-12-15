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

/// state.json key of Settings > Theme ("system", "light" or "dark"; missing or anything else is "system").
pub const THEME_KEY: &str = "theme";
const THEMES: [&str; 3] = ["system", "light", "dark"];

/// The saved theme as Theme.set-mode takes it: 0 System (follow Windows), 1 Light, 2 Dark.
pub fn theme_of(state: &PyValue) -> usize {
    match state.get(THEME_KEY) {
        Some(PyValue::Str(s)) => THEMES.iter().position(|t| *t == s.as_str()).unwrap_or(0),
        _ => 0,
    }
}

/// The value saved for Theme choice `i` (None for an index no choice has).
pub fn theme_value(i: usize) -> Option<&'static str> {
    THEMES.get(i).copied()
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
    /// Theme (theme_of): 0 System, 1 Light, 2 Dark
    pub theme: usize,
    pub message: String,
    pub error: bool,
    /// "Add a running app": None while the list is closed, Some(names) once the scan answered (protected ones left
    /// out); `running_job` is the scan under way (read-only, on a worker thread)
    pub running: Option<Vec<String>>,
    pub running_job: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    /// a Browse… dialog that is open: which field it fills, and its answer to come
    pub browse: Option<(Browse, std::sync::mpsc::Receiver<Option<String>>)>,
    /// llama.cpp, Advanced: the arguments box (join_args of the configured arguments) and the Port choices
    /// (engine_profiles.port_choices); `cfg` is the config they were read from
    pub args: String,
    pub ports: Vec<(String, u16)>,
    cfg: PyValue,
}

/// settings_dialog.PORT_OTHER / PORT_UNSET
pub fn port_other(port: u32) -> String {
    format!("Port {port} (in the arguments)")
}
pub const PORT_UNSET: &str = "No port set";

/// Whether a config would launch (the engine's own plan_launch on it; nothing is run): Err is the reason.
pub type LaunchCheck<'a> = &'a dyn Fn(&PyValue) -> Result<(), String>;

/// The field a Browse… dialog fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browse {
    Launcher,
    Program,
    ModelsFolder,
}

impl Browse {
    /// The dialog's title, kind and the folder it opens in (the current value's folder).
    pub fn dialog(self, c: &SettingsCtl) -> (&'static str, agent_start_system::file_dialog::Kind, Option<String>) {
        use agent_start_system::file_dialog::Kind;
        let dir_of = |p: &str| (!p.is_empty()).then(|| ntpath::dirname(p));
        let files = |a: (&str, &str), b: (&str, &str)| {
            Kind::File(vec![(a.0.into(), a.1.into()), (b.0.into(), b.1.into())])
        };
        match self {
            Browse::Launcher => (
                "Choose the Strata launcher (run-*.bat)",
                files(("Strata launcher", "run-*.bat"), ("Batch files", "*.bat")),
                dir_of(&c.launcher),
            ),
            Browse::Program => (
                "Choose llama-server.exe",
                files(("llama-server", "llama-server.exe"), ("Programs", "*.exe")),
                dir_of(&c.program),
            ),
            Browse::ModelsFolder => {
                let start = (!c.models_folder.is_empty()).then(|| c.models_folder.clone());
                ("Choose the models folder", Kind::Folder, start)
            }
        }
    }
}

/// The running apps offered for protection: the detector's candidates (.exe names), each once, without those
/// already protected, sorted (whitelist_modal: the list the user picks from).
pub fn running_candidates(names: &[String], protected: &[String]) -> Vec<String> {
    let have: Vec<String> = protected.iter().map(|p| norm(p.trim())).collect();
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let base = ntpath::basename(n.trim());
        if !base.to_lowercase().ends_with(".exe") || base.chars().count() <= 4 {
            continue;
        }
        let k = norm(&base);
        if !have.contains(&k) && !out.iter().any(|o| norm(o) == k) {
            out.push(base);
        }
    }
    out.sort_by_key(|s| s.to_lowercase());
    out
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
        ("games", "When a game starts", game.clone(), pos(&GAME_ACTIONS, b.game_action)),
        ("memory", "When memory runs low", game, pos(&GAME_ACTIONS, b.memory_action)),
        ("resume", "When that app closes", resume, pos(&RESUME_ACTIONS, b.resume_action)),
        (
            "idle",
            "When idle with no requests",
            idle_watch::labels(),
            idle_watch::CHOICES_MIN.iter().position(|m| *m == b.idle_minutes).unwrap_or(0),
        ),
    ]
}

/// The start page's summary of Turning on: when it asks which apps to close (state.json skip_sweep_when_fits).
pub fn turning_on_summary(skip_when_fits: bool) -> &'static str {
    if skip_when_fits { "Asks which apps to close if it may not fit" } else { "Always asks which apps to close" }
}

/// The Protected apps row's summary.
pub fn protected_summary(n: usize) -> String {
    match n {
        0 => "None yet".to_string(),
        1 => "1 app never closed".to_string(),
        n => format!("{n} apps never closed"),
    }
}

/// The start page's summary of Hermes: what is kept in step or shown (the alias only where the engine has one).
pub fn hermes_summary(default_model: bool, context: bool, alias: Option<bool>) -> String {
    let mut on: Vec<&str> = Vec::new();
    if default_model {
        on.push("default model");
    }
    if context {
        on.push("context breakdown");
    }
    if alias == Some(true) {
        on.push("alias");
    }
    if on.is_empty() {
        return "All off".to_string();
    }
    let text = on.join(" · ");
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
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
            theme: theme_of(state),
            message: String::new(),
            error: false,
            running: None,
            running_job: None,
            browse: None,
            args: llama_models::join_args(&llama_args(cfg)),
            ports: agent_start_core::engine_profiles::port_choices(cfg, "llama_cpp", llama_models::DEFAULT_PORT,
                &[("strata", "Strata", 8080), ("llama_cpp", "llama.cpp", llama_models::DEFAULT_PORT)]),
            cfg: cfg.clone(),
        }
    }

    /// The Port row: its labels and the one showing (a port no choice has, or none: an extra last entry, as
    /// settings_dialog._sync_option_menus shows it).
    pub fn port_view(&self) -> (Vec<String>, usize) {
        let mut labels: Vec<String> = self.ports.iter().map(|(l, _)| l.clone()).collect();
        let cur = llama_models::port_of(&llama_models::split_args(&self.args));
        if let Some(i) = self.ports.iter().position(|(_, p)| cur == Some(u32::from(*p))) {
            return (labels, i);
        }
        labels.push(cur.map_or_else(|| PORT_UNSET.to_string(), port_other));
        let last = labels.len() - 1;
        (labels, last)
    }

    /// Advanced > Arguments saved (settings_dialog._command_changed + save): split as Windows users write them
    /// (a list, never a command line), then the engine's own launch check on the result; only then written.
    pub fn set_args(&mut self, text: &str, check: LaunchCheck) -> Option<ConfigWrite> {
        self.write_args(llama_models::split_args(text), check, "Arguments saved")
    }

    /// The Port row picked (settings_dialog._port_picked): --port in the arguments set to that choice. The extra
    /// "in the arguments" / "No port set" entry changes nothing.
    pub fn pick_port(&mut self, i: usize, check: LaunchCheck) -> Option<ConfigWrite> {
        let port = self.ports.get(i)?.1;
        let args = llama_models::with_port(&llama_models::split_args(&self.args), port);
        self.write_args(args, check, &format!("Port set to {port}"))
    }

    fn write_args(&mut self, args: Vec<String>, check: LaunchCheck, done: &str) -> Option<ConfigWrite> {
        let Some(program) = llama_models::configured_program(&self.cfg) else {
            self.say("Choose the program to start (llama-server.exe) first", true);
            return None;
        };
        let launch = move |c: &mut PyValue, args: &[String]| {
            let models = llama_models::table_of(c);
            let info = llama_models::LlamaLaunch { program: program.clone(), args: args.to_vec(), models };
            llama_models::apply_launch(c, &info);
        };
        let mut trial = self.cfg.clone();
        launch(&mut trial, &args);
        if let Err(e) = check(&trial) {
            self.say(e, true);
            return None;
        }
        self.args = llama_models::join_args(&args);
        self.cfg = trial;
        self.say(done, false);
        Some(Arc::new(move |c: &mut PyValue| launch(c, &args)))
    }

    /// One of the running apps (the list "Add a running app" shows) protected.
    pub fn protect_running(&mut self, i: usize) -> Option<ConfigWrite> {
        let name = self.running.as_ref()?.get(i)?.clone();
        let write = self.add_protected(&name);
        if write.is_some()
            && let Some(list) = self.running.as_mut()
        {
            list.retain(|n| norm(n) != norm(&name));
        }
        write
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
                // a launcher whose server listens beyond this PC says so (main's _exposed_warning)
                let warn = agent_start_core::strata_trust::exposed_warning("Strata", &info);
                let tail = if warn.is_empty() { String::new() } else { format!(" · {warn}") };
                self.say(format!("Launcher set · {}{tail}", info.model_name), false);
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

/// The configured llama-server.exe's arguments (none when no program is set).
fn llama_args(cfg: &PyValue) -> Vec<String> {
    if llama_models::configured_program(cfg).is_some() { llama_models::launch_cmd(cfg)[1..].to_vec() } else { Vec::new() }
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
    fn arguments_are_a_list_checked_before_they_are_saved() {
        let mut c = ctl();
        assert_eq!(c.args, "-m a.gguf --port 9931");
        let ok = |_: &PyValue| Ok(());
        let w = c.set_args(r#"-m "C:\My Models\b.gguf" --port 8080 -c 4096"#, &ok).expect("saved");
        let mut cfg = c.cfg.clone();
        w(&mut cfg);
        let cmd = llama_models::launch_cmd(&cfg);
        assert_eq!(cmd, ["C:\\L\\llama-server.exe", "-m", "C:\\My Models\\b.gguf", "--port", "8080", "-c", "4096"]);
        assert_eq!(cfg.get("port"), Some(&PyValue::Int("8080".into())), "the port follows the arguments");
        assert_eq!(c.args, r#"-m "C:\My Models\b.gguf" --port 8080 -c 4096"#);
        // the engine's check refuses: nothing is written, the reason is shown
        let no = |_: &PyValue| Err("--port must be a number".to_string());
        assert!(c.set_args("--port x", &no).is_none() && c.error && c.message.contains("--port"));
        assert_eq!(c.args, r#"-m "C:\My Models\b.gguf" --port 8080 -c 4096"#, "unchanged");
        // no program yet: nothing to save
        let cfg = loads(r#"{"backend": "llama_cpp"}"#).unwrap();
        let mut bare = SettingsCtl::load(&cfg, &PyValue::Dict(vec![]), r"C:\M".into(), AutostartNow::default());
        assert!(bare.set_args("-m a.gguf", &ok).is_none() && bare.error);
    }

    #[test]
    fn the_port_row_sets_the_port_argument() {
        let mut c = ctl();
        let (labels, at) = c.port_view();
        assert_eq!(labels, ["Same as Strata · 8080", "Own port · 9931"]);
        assert_eq!(at, 1);
        let ok = |_: &PyValue| Ok(());
        c.pick_port(0, &ok).expect("saved");
        assert_eq!(c.args, "-m a.gguf --port 8080");
        assert_eq!(c.port_view().1, 0);
        assert!(c.pick_port(5, &ok).is_none(), "the extra entry changes nothing");
        c.set_args("-m a.gguf --port 7777", &ok).unwrap();
        assert_eq!(c.port_view(), (vec!["Same as Strata · 8080".into(), "Own port · 9931".into(),
                                        "Port 7777 (in the arguments)".into()], 2));
        c.set_args("-m a.gguf", &ok).unwrap();
        assert_eq!(c.port_view().0[2], "No port set");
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
    fn running_apps_offered_for_protection() {
        let names: Vec<String> = ["chrome.exe", "OBS64.EXE", r"C:\x\Discord.exe", "Chrome.exe", "System", ".exe"]
            .map(String::from)
            .to_vec();
        let mut c = ctl();
        c.running = Some(running_candidates(&names, &c.protected));
        assert_eq!(c.running.as_deref(), Some(&["chrome.exe".to_string(), "Discord.exe".to_string()][..]));
        let w = c.protect_running(1).expect("protected");
        let mut cfg = loads(r#"{"user_whitelist": ["obs64.exe"]}"#).unwrap();
        w(&mut cfg);
        assert_eq!(strs(cfg.get("user_whitelist")), vec!["Discord.exe", "obs64.exe"]);
        assert_eq!(c.running.as_deref(), Some(&["chrome.exe".to_string()][..]), "gone from the offer");
        assert!(c.protect_running(5).is_none());
    }

    #[test]
    fn browse_opens_where_the_value_is() {
        let c = ctl();
        let (title, _, start) = Browse::Program.dialog(&c);
        assert_eq!((title, start.as_deref()), ("Choose llama-server.exe", Some(r"C:\L")));
        let (_, kind, start) = Browse::ModelsFolder.dialog(&c);
        assert!(matches!(kind, agent_start_system::file_dialog::Kind::Folder));
        assert_eq!(start.as_deref(), Some(r"C:\M"));
        assert_eq!(Browse::Launcher.dialog(&c).2, None, "no launcher yet: Windows chooses");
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
        let info = |host: Option<&str>| agent_start_core::launcher_bat::LauncherInfo {
            bat_path: r"C:\S\run-a.bat".into(), argv: vec![r"C:\S\py.exe".into()], cwd: r"C:\S".into(),
            strata_dir: r"C:\S".into(), port: 8080, config_path: None, model_name: "Qwen3".into(),
            host: host.map(String::from),
        };
        assert!(c.set_launcher(r"C:\S\run-a.bat", &|_| Ok(info(Some("0.0.0.0")))).is_some());
        assert!(c.message.contains("other devices on the network can reach it"), "{}", c.message);
        assert!(c.set_launcher(r"C:\S\run-a.bat", &|_| Ok(info(Some("127.0.0.1")))).is_some());
        assert_eq!(c.message, "Launcher set · Qwen3");
    }

    #[test]
    fn theme_is_saved_by_name_and_missing_is_system() {
        assert_eq!(theme_of(&PyValue::Dict(vec![])), 0, "missing: System");
        let state = |v: &str| loads(&format!(r#"{{"theme": {v}}}"#)).unwrap();
        assert_eq!(theme_of(&state(r#""light""#)), 1);
        assert_eq!(theme_of(&state(r#""dark""#)), 2);
        assert_eq!(theme_of(&state(r#""system""#)), 0);
        assert_eq!(theme_of(&state(r#""Dark""#)), 0, "only the saved spelling counts");
        assert_eq!(theme_of(&state("true")), 0);
        assert_eq!((theme_value(0), theme_value(1), theme_value(2), theme_value(3)),
            (Some("system"), Some("light"), Some("dark"), None));
        let c = SettingsCtl::load(&PyValue::Dict(vec![]), &state(r#""dark""#), r"C:\M".into(), AutostartNow::default());
        assert_eq!(c.theme, 2);
    }

    #[test]
    fn start_page_summaries() {
        assert_eq!(turning_on_summary(true), "Asks which apps to close if it may not fit");
        assert_eq!(turning_on_summary(false), "Always asks which apps to close");
        assert_eq!(protected_summary(0), "None yet");
        assert_eq!(protected_summary(1), "1 app never closed");
        assert_eq!(protected_summary(3), "3 apps never closed");
        assert_eq!(hermes_summary(true, true, None), "Default model · context breakdown");
        assert_eq!(hermes_summary(false, true, Some(true)), "Context breakdown · alias");
        assert_eq!(hermes_summary(false, false, Some(false)), "All off");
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
            idle_supported: true,
            engine: "llama.cpp".into(),
        };
        let rows = behaviour_rows(&b);
        assert_eq!(rows.iter().map(|r| r.3).collect::<Vec<_>>(), vec![1, 2, 1, 2]);
        let labels: Vec<&str> = rows.iter().map(|r| r.1).collect();
        assert_eq!(labels, ["When a game starts", "When memory runs low", "When that app closes",
            "When idle with no requests"]);
        assert_eq!(choice_value("idle", 2).as_deref(), Some("30"));
        assert_eq!(choice_value("games", 2).as_deref(), Some("none"));
        assert_eq!(choice_value("resume", 9), None);
    }
}
