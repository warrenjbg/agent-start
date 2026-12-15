//! The model picker: which engine, and which model / launcher it starts, with the context and vision choice for
//! that model. The Python app's model menu (app_workers._launcher_list, main.switch_model) and Settings' engine row
//! in one small window. Everything is decided here; the window only draws the view and forwards clicks. The result
//! is a [`ConfigWrite`] that engine_ctl applies to config.json (the Python app's format) and then reloads.

use std::sync::Arc;

use agent_start_core::config_store;
use agent_start_core::engine_profiles;
use agent_start_core::engines::backend_of;
use agent_start_core::launcher_bat::{self, LauncherInfo};
use agent_start_core::llama_models::{self, LlamaLaunch};
use agent_start_core::model_menu::{self, Controls};
use agent_start_core::ntpath;
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_tuning::{self, Tuning};
use agent_start_system::launchers;

use crate::engine_ctl::ConfigWrite;

/// (id, name) of the engines the Rust app runs (engines.choices()).
pub const ENGINES: [(&str, &str); 2] = [("strata", "Strata"), ("llama_cpp", "llama.cpp")];

enum Pick {
    Strata { info: Box<LauncherInfo>, file: Option<Tuning>, controls: Option<Controls> },
    Llama { launch: LlamaLaunch },
}

struct Row {
    label: String,
    current: bool,
    pick: Pick,
}

/// What the window shows.
pub struct PickerView {
    pub engine_index: i32,
    pub source: String,
    pub rows: Vec<(String, bool)>,
    pub chosen: i32,
    pub ctx_labels: Vec<String>,
    pub ctx_index: i32,
    pub vision_possible: bool,
    pub vision_on: bool,
    pub vision_label: String,
    pub message: String,
    pub can_apply: bool,
}

pub struct PickerCtl {
    cfg: PyValue,
    engine_id: String,
    source: String,
    rows: Vec<Row>,
    chosen: Option<usize>,
    ctx: Vec<(String, Option<i64>)>,
    ctx_index: usize,
    vision_possible: bool,
    vision_on: bool,
    vision_label: String,
    projector: Option<String>,
    pub message: String,
}

fn is_dir(p: &str) -> bool {
    std::path::Path::new(p).is_dir()
}

fn exists(p: &str) -> bool {
    std::path::Path::new(p).is_file()
}

/// "131,072 tokens (custom)"
fn custom_label(tokens: i64) -> String {
    let s = tokens.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{out} tokens (custom)")
}

impl PickerCtl {
    /// Read config.json and list what the engine in it can start (launcher files are parsed, never run).
    pub fn load(cfg_path: &std::path::Path) -> Self {
        let cfg = config_store::load_config(cfg_path).unwrap_or_else(|_| config_store::defaults());
        Self::from_cfg(cfg, &|c| list_rows(c))
    }

    fn from_cfg(cfg: PyValue, rows_of: &dyn Fn(&PyValue) -> (String, Vec<Row>)) -> Self {
        let engine_id = backend_of(&cfg.to_serde());
        let (source, rows) = rows_of(&cfg);
        let mut me = Self {
            cfg,
            engine_id,
            source,
            rows,
            chosen: None,
            ctx: Vec::new(),
            ctx_index: 0,
            vision_possible: false,
            vision_on: false,
            vision_label: String::new(),
            projector: None,
            message: String::new(),
        };
        let cur = me.rows.iter().position(|r| r.current).unwrap_or(0);
        if !me.rows.is_empty() {
            me.choose(cur);
        }
        me
    }

    pub fn view(&self) -> PickerView {
        let engine_index = ENGINES.iter().position(|(id, _)| *id == self.engine_id).unwrap_or(0) as i32;
        let empty = self.rows.is_empty();
        PickerView {
            engine_index,
            source: self.source.clone(),
            rows: self.rows.iter().map(|r| (r.label.clone(), r.current)).collect(),
            chosen: self.chosen.map_or(-1, |c| c as i32),
            ctx_labels: self.ctx.iter().map(|(l, _)| l.clone()).collect(),
            ctx_index: self.ctx_index as i32,
            vision_possible: self.vision_possible,
            vision_on: self.vision_on,
            vision_label: self.vision_label.clone(),
            message: if empty && self.message.is_empty() { self.empty_text() } else { self.message.clone() },
            can_apply: self.write().is_some(),
        }
    }

    fn empty_text(&self) -> String {
        match self.engine_id.as_str() {
            "llama_cpp" => "No .gguf model in this folder · download one in Models…, or set llama.cpp up in the \
                            Python app first"
                .into(),
            _ => "No run-*.bat launcher found · set Strata up in the Python app first".into(),
        }
    }

    /// One row chosen: its context / vision controls.
    pub fn choose(&mut self, i: usize) {
        if i >= self.rows.len() {
            return;
        }
        self.chosen = Some(i);
        self.message.clear();
        self.ctx.clear();
        self.ctx_index = 0;
        self.vision_possible = false;
        self.vision_on = false;
        self.vision_label.clear();
        self.projector = None;
        match &self.rows[i].pick {
            Pick::Strata { controls: Some(c), .. } => {
                self.ctx = c.context_choices.iter().map(|(l, n)| (l.clone(), Some(*n))).collect();
                self.ctx_index = self.ctx.iter().position(|(_, n)| *n == c.context).unwrap_or(0);
                self.vision_possible = c.vision_possible;
                self.vision_on = c.vision;
                self.vision_label = "Pictures (vision)".into();
            }
            Pick::Strata { controls: None, .. } => {}
            Pick::Llama { launch } => {
                self.ctx = llama_models::CONTEXT_CHOICES.iter().map(|(l, n)| (l.to_string(), *n)).collect();
                let cur = llama_models::context_of(&launch.args);
                if let Some(n) = cur.filter(|n| !self.ctx.iter().any(|(_, c)| *c == Some(*n))) {
                    self.ctx.push((custom_label(n), Some(n)));
                }
                self.ctx_index = self.ctx.iter().position(|(_, n)| *n == cur).unwrap_or(0);
                let model = llama_models::last_model(&launch.args).unwrap_or_default();
                let named = llama_models::vision_of(&launch.args);
                let files = launchers::vision_files(model.trim_matches('"'));
                self.projector = named.clone().or_else(|| files.first().map(|(_, p)| p.clone()));
                self.vision_possible = self.projector.is_some();
                self.vision_on = named.is_some();
                self.vision_label = match &self.projector {
                    Some(p) => format!("Pictures · {}", ntpath::splitext(&ntpath::basename(p)).0),
                    None => String::new(),
                };
            }
        }
    }

    pub fn set_context(&mut self, i: usize) {
        if i < self.ctx.len() {
            self.ctx_index = i;
            self.message.clear();
        }
    }

    pub fn set_vision(&mut self, on: bool) {
        self.vision_on = on && self.vision_possible;
        self.message.clear();
    }

    /// The change for config.json and the model's name, or None when the config already starts exactly that.
    pub fn write(&self) -> Option<(ConfigWrite, String)> {
        let row = &self.rows[self.chosen?];
        let ctx = self.ctx.get(self.ctx_index).and_then(|(_, n)| *n);
        let (write, same): (ConfigWrite, bool) = match &row.pick {
            Pick::Strata { info: base, file, controls } => {
                let (info, file, tuned) = (base.clone(), *file, controls.is_some());
                let vis = self.vision_on;
                let write: ConfigWrite = Arc::new(move |c: &mut PyValue| {
                    model_menu::apply_strata(c, &info, tuned.then_some((file.as_ref(), ctx, Some(vis))))
                });
                // StrataEngine.same_launch: the same launcher, and the same stored context / vision choice
                let mut trial = self.cfg.clone();
                write(&mut trial);
                let (now, after) = (self.cfg.to_serde(), trial.to_serde());
                let path = base.config_path.as_deref();
                let same = now.as_object().is_some_and(|m| launcher_bat::same_launch(m, base))
                    && strata_tuning::stored(&now, path) == strata_tuning::stored(&after, path);
                (write, same)
            }
            Pick::Llama { launch } => {
                let mut args = llama_models::with_context(&launch.args, ctx);
                if self.vision_possible {
                    let named = llama_models::vision_of(&args);
                    if !self.vision_on {
                        args = llama_models::with_vision(&args, None);
                    } else if named.is_none() {
                        args = llama_models::with_vision(&args, self.projector.as_deref());
                    }
                }
                let info = LlamaLaunch { program: launch.program.clone(), args, models: launch.models.clone() };
                let same = llama_models::same_launch(&self.cfg, &info);
                (Arc::new(move |c: &mut PyValue| llama_models::apply_launch(c, &info)), same)
            }
        };
        if same {
            return None;
        }
        let name = match &row.pick {
            Pick::Strata { info, .. } => info.model_name.clone(),
            Pick::Llama { launch } => launch.model_name(),
        };
        Some((write, name))
    }

    /// The engine switch (engine_profiles.switch): this engine's launch settings are parked, the other's come back.
    pub fn engine_write(&self, new_id: &str) -> Option<ConfigWrite> {
        if new_id == self.engine_id || !ENGINES.iter().any(|(id, _)| *id == new_id) {
            return None;
        }
        let (old, new) = (self.engine_id.clone(), new_id.to_string());
        Some(Arc::new(move |c: &mut PyValue| {
            *c = engine_profiles::switch(c, &old, &new, Some(&config_store::defaults()));
        }))
    }
}

/// llama.cpp: one row per model. A program set without a model yet (Settings) gets each model's first set-up
/// (`-m <model> --port 9931 --alias <name>`), as Python's not-configured branch does.
fn llama_rows(cfg: &PyValue, models: &[llama_models::Model]) -> Vec<Row> {
    let cmd = llama_models::launch_cmd(cfg);
    let unset = llama_models::configured_program(cfg).is_some() && llama_models::last_model(&cmd[1..]).is_none();
    if unset {
        let base = ntpath::dirname(&cmd[0]);
        return llama_models::unique_labels(models)
            .into_iter()
            .zip(models)
            .map(|(label, m)| {
                let (args, snap) = llama_models::first_setup(cfg, &m.path, llama_models::DEFAULT_PORT, &base);
                let launch = LlamaLaunch { program: cmd[0].clone(), args, models: snap };
                Row { label, current: false, pick: Pick::Llama { launch } }
            })
            .collect();
    }
    llama_models::switch_choices(cfg, models, &is_dir, &exists)
        .into_iter()
        .map(|(label, launch, current)| Row { label, current, pick: Pick::Llama { launch } })
        .collect()
}

/// The rows for the engine in `cfg`, and where they come from.
fn list_rows(cfg: &PyValue) -> (String, Vec<Row>) {
    let json = cfg.to_serde();
    if backend_of(&json) == "llama_cpp" {
        let folder = crate::settings_ctl::models_folder(&json);
        let models = launchers::list_models(&folder);
        return (format!("Models in {folder}"), llama_rows(cfg, &models));
    }
    let paths = launchers::list_launchers(cfg);
    let mut read: Vec<(String, Option<(String, String)>)> = Vec::new();
    let mut infos: Vec<(String, LauncherInfo)> = Vec::new();
    for p in &paths {
        match launchers::read_launcher(p) {
            Ok(info) => {
                read.push((p.clone(), Some((info.model_name.clone(), info.file_name()))));
                infos.push((p.clone(), info));
            }
            Err(_) => read.push((p.clone(), None)), // not a usable launcher: not offered (as in Python)
        }
    }
    let cur_map = match &json {
        serde_json::Value::Object(m) => launcher_bat::configured_bat(m),
        _ => None,
    };
    let rows = model_menu::launcher_labels(&read, cur_map.as_deref())
        .into_iter()
        .filter_map(|(label, path)| {
            let info = infos.iter().find(|(p, _)| *p == path)?.1.clone();
            let file = info.config_path.as_deref().and_then(launchers::run_config_tuning);
            let controls = model_menu::strata_controls(&json, info.config_path.as_deref(), file.as_ref());
            let current = label.ends_with('✓');
            Some(Row { label, current, pick: Pick::Strata { info: Box::new(info), file, controls } })
        })
        .collect();
    let folders = model_menu::strata_folders(cfg).join(" · ");
    (if folders.is_empty() { String::new() } else { format!("Launchers in {folders}") }, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::loads;

    fn llama_cfg() -> PyValue {
        loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe", "-m", "C:\\M\\a.gguf",
                  "--port", "9931", "-c", "8192"], "port": 9931, "endpoint_url": "http://127.0.0.1:9931/v1"}"#)
            .unwrap()
    }

    fn fake_rows(cfg: &PyValue) -> (String, Vec<Row>) {
        let models = ["a", "b"]
            .map(|n| llama_models::Model {
                path: format!(r"C:\M\{n}.gguf"),
                name: n.into(),
                size_bytes: 4 << 30,
                folder: r"C:\M".into(),
            })
            .to_vec();
        let rows = llama_models::switch_choices(cfg, &models, &|_| false, &|_| false)
            .into_iter()
            .map(|(label, launch, current)| Row { label, current, pick: Pick::Llama { launch } })
            .collect();
        ("test".into(), rows)
    }

    #[test]
    fn current_model_is_chosen_and_unchanged_means_nothing_to_write() {
        let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let v = p.view();
        assert_eq!(v.rows.len(), 2);
        assert_eq!(v.chosen, 0);
        assert!(v.rows[0].1);
        assert_eq!(v.ctx_labels[v.ctx_index as usize], "8K tokens");
        assert!(p.write().is_none(), "the model in use, unchanged: nothing to save");
    }

    #[test]
    fn another_model_writes_its_launch_and_remembers_the_old() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        p.choose(1);
        // a never-configured model starts without the old model's context
        assert_eq!(p.view().ctx_index, 0);
        let (write, name) = p.write().expect("a change");
        assert_eq!(name, "b");
        let mut c = llama_cfg();
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(&cmd[1..3], ["-m", r"C:\M\b.gguf"]);
        assert!(cmd.contains(&"--alias".to_string()));
        let table = llama_models::table_of(&c);
        assert!(table.iter().any(|(k, e)| k == r"c:\m\a.gguf" && e.args == ["-c", "8192"]));
    }

    #[test]
    fn context_choice_is_written() {
        let mut p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        let i = p.ctx.iter().position(|(_, n)| *n == Some(32768)).unwrap();
        p.set_context(i);
        let (write, _) = p.write().unwrap();
        let mut c = llama_cfg();
        write(&mut c);
        assert_eq!(llama_models::context_of(&llama_models::launch_cmd(&c)[1..]), Some(32768));
    }

    #[test]
    fn engine_switch_parks_the_settings() {
        let p = PickerCtl::from_cfg(llama_cfg(), &fake_rows);
        assert!(p.engine_write("llama_cpp").is_none());
        assert!(p.engine_write("other").is_none());
        let w = p.engine_write("strata").unwrap();
        let mut c = llama_cfg();
        w(&mut c);
        assert_eq!(backend_of(&c.to_serde()), "strata");
        assert!(engine_profiles::has_profile(&c, "llama_cpp"));
        assert_eq!(c.get("launch_cmd"), Some(&PyValue::List(Vec::new())));
    }

    #[test]
    fn a_program_without_a_model_gets_the_first_setup() {
        let cfg = loads(r#"{"backend": "llama_cpp", "launch_cmd": ["C:\\L\\llama-server.exe"]}"#).unwrap();
        let models = [llama_models::Model {
            path: r"C:\M\a.gguf".into(),
            name: "a".into(),
            size_bytes: 1 << 30,
            folder: r"C:\M".into(),
        }];
        let p = PickerCtl::from_cfg(cfg.clone(), &|c| ("x".into(), llama_rows(c, &models)));
        let (write, _) = p.write().unwrap();
        let mut c = cfg;
        write(&mut c);
        let cmd = llama_models::launch_cmd(&c);
        assert_eq!(cmd[1..], ["-m", r"C:\M\a.gguf", "--port", "9931", "--alias", "a"]);
        assert_eq!(c.get("port"), Some(&PyValue::Int("9931".into())));
    }

    #[test]
    fn nothing_found_explains_itself() {
        let p = PickerCtl::from_cfg(llama_cfg(), &|_| ("x".into(), Vec::new()));
        let v = p.view();
        assert!(!v.can_apply);
        assert!(v.message.contains("No .gguf"));
    }
}
