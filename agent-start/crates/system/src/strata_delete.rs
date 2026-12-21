//! What core::strata_delete judges, read from this PC: the launchers of the Strata folders and their run configs, the
//! files the settings start an engine with, and whether a Strata runs (from the process table only). Read only:
//! nothing here writes, starts, ends or deletes anything, and a launcher is parsed, never run.
//!
//! What cannot be read is reported ([`Facts::unreadable`], [`Facts::running`]), never taken as "nothing there". The
//! one exception is a run config or launcher that surely does not exist (core's `surely_gone`): it can start nothing.

use agent_start_core::engine_profiles::PROFILES_KEY;
use agent_start_core::launcher_bat::{self, MAX_CONFIG_BYTES, is_server_script};
use agent_start_core::llama_models::{ggufs_in_settings, launch_cmd, py_str};
use agent_start_core::model_files::{self, ServerProc};
use agent_start_core::pyjson::PyValue;
use agent_start_core::strata_delete::{self, Facts, Launcher, files_of, is_strata};
use agent_start_core::{model_menu, ntpath, strata_tuning};

use crate::launchers::parse_launcher;
use crate::model_files::{WinModelFs, llama_servers};
use crate::proc_table::{ProcessTable, WinProcessTable};

fn surely_gone(path: &str) -> bool {
    strata_delete::surely_gone(path, &WinModelFs)
}

/// (to delete, used anywhere): core::strata_delete::files_of
type Files = (Vec<String>, Vec<String>);

/// The run config's files (to delete, used anywhere); Ok(None): it does not exist. Err: part of a sentence.
fn config_files(path: &str) -> Result<Option<Files>, String> {
    if !ntpath::isabs(path) {
        return Err("is named without its full path".into());
    }
    if surely_gone(path) {
        return Ok(None);
    }
    let small = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_CONFIG_BYTES);
    let bytes = if small { std::fs::read(path).ok() } else { None };
    let run = bytes.as_deref().and_then(strata_tuning::parse_run_config).ok_or("could not be read")?;
    files_of(&run).map(Some).map_err(String::from)
}

/// The run-*.bat paths of one folder; Err when the folder cannot be read in full.
fn bats_of(folder: &str) -> Result<Vec<String>, String> {
    if surely_gone(folder) {
        return Ok(Vec::new());
    }
    let bad = || format!("The Strata folder {folder} could not be read");
    let mut names = Vec::new();
    for e in std::fs::read_dir(folder).map_err(|_| bad())? {
        let e = e.map_err(|_| bad())?;
        // a link to a launcher counts: only a folder is left out
        if !e.file_type().map_err(|_| bad())?.is_dir() {
            names.push(e.file_name().into_string().map_err(|_| bad())?);
        }
    }
    Ok(model_menu::launcher_names(&names).iter().map(|n| ntpath::normpath(&ntpath::join(folder, n))).collect())
}

/// The files the launcher at `path` uses; Ok(None): it does not exist.
fn launcher_of(path: &str) -> Result<Option<Launcher>, String> {
    if surely_gone(path) {
        return Ok(None);
    }
    let name = ntpath::basename(path);
    let info = parse_launcher(path).map_err(|_| format!("{name} could not be read"))?;
    let Some(config) = info.config_path else { return Err(format!("{name} does not name a run config")) };
    let (files, uses) = config_files(&config)
        .map_err(|e| format!("{} of {name} {e}", ntpath::basename(&config)))?
        .unwrap_or_default();
    Ok(Some(Launcher { path: path.to_string(), config: ntpath::normpath(&config), files, uses }))
}

/// The files Strata is set to start with according to one set of launch settings (the active ones, or a parked
/// profile): those of the run config its command names, and of its launcher. That run config, the launcher and the
/// one it names are added to `launch_files`.
fn selected_of(launch: &PyValue, launch_files: &mut Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let cmd = launch_cmd(launch);
    let script = |t: &String| is_server_script(t) || ntpath::basename(t).eq_ignore_ascii_case("server.py");
    if cmd.iter().any(script) {
        let mut configs = Vec::new();
        for (i, a) in cmd.iter().enumerate() {
            if a == "--config" {
                configs.push(cmd.get(i + 1).cloned().unwrap_or_default());
            } else if let Some(v) = a.strip_prefix("--config=") {
                configs.push(v.to_string());
            }
        }
        if configs.is_empty() {
            return Err("Strata's launch settings do not name a run config".into());
        }
        for c in configs {
            let c = c.trim().trim_matches('"');
            launch_files.push(ntpath::normpath(c));
            let found = config_files(c).map_err(|e| format!("The run config Strata is set to start ({c}) {e}"))?;
            out.extend(found.unwrap_or_default().1);
        }
    }
    if let serde_json::Value::Object(m) = launch.to_serde()
        && let Some(bat) = launcher_bat::configured_bat(&m)
    {
        launch_files.push(ntpath::normpath(&bat));
        if let Some(l) = launcher_of(&bat)? {
            launch_files.push(l.config);
            out.extend(l.uses);
        }
    }
    Ok(out)
}

/// Why Strata may be running (None: it is not).
pub(crate) fn running() -> Option<String> {
    let Some(rows) = WinProcessTable.snapshot() else {
        return Some("Strata may be running (the list of programs could not be read)".into());
    };
    if rows.iter().any(|p| is_engine(&p.name)) {
        return Some("Strata is running".into());
    }
    let mut unknown = None;
    for p in rows.into_iter().filter(|p| p.name.to_lowercase().starts_with("py")) {
        let proc = ServerProc { cmdline: crate::scan::exe_and_cmdline(p.pid).1, name: p.name, env: None, cwd: None };
        match is_strata(&proc) {
            Some(true) => return Some("Strata is running".into()),
            Some(false) => {}
            None => unknown = Some(format!("{} (process {}) may be Strata", proc.name, p.pid)),
        }
    }
    unknown
}

fn is_engine(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("strata") && n.ends_with(".exe")
}

/// `cfg`: config.json as it is; `strata`: the same with Strata in use (its parked settings back in place);
/// `llama_folder`: llama.cpp's models folder.
pub fn facts(cfg: &PyValue, strata: &PyValue, llama_folder: &str) -> Facts {
    let mut f = facts_on_disk(cfg, strata, llama_folder);
    f.running = running();
    f.serving = strata_tuning::with_split_parts(&model_files::serving_paths(&llama_servers(), &WinModelFs));
    f
}

/// [`facts`] without the process table.
fn facts_on_disk(cfg: &PyValue, strata: &PyValue, llama_folder: &str) -> Facts {
    let mut f = Facts { selected: ggufs_in_settings(cfg), llama_folder: llama_folder.into(), ..Facts::default() };
    let mut problems: Vec<String> = Vec::new();
    let mut bats = Vec::new();
    for folder in model_menu::strata_folders(strata) {
        match bats_of(&folder) {
            Ok(b) => bats.extend(b),
            Err(e) => problems.push(e),
        }
    }
    for bat in model_menu::dedupe(bats) {
        match launcher_of(&bat) {
            Ok(Some(l)) => f.launchers.push(l),
            Ok(None) => {}
            Err(e) => problems.push(e),
        }
    }
    let mut unread: Vec<String> = Vec::new();
    let mut launches = vec![cfg, strata];
    match cfg.get(PROFILES_KEY) {
        Some(PyValue::Dict(p)) => {
            for (engine, v) in p {
                match v {
                    PyValue::Dict(_) => launches.push(v),
                    PyValue::Null => {}
                    _ => unread.push(format!("The stored settings of {engine} could not be read")),
                }
            }
        }
        None | Some(PyValue::Null) => {}
        Some(other) => unread.push(format!("The engine profiles in the settings could not be read ({})",
                                             py_str(other).chars().take(20).collect::<String>())),
    }
    for launch in launches {
        match selected_of(launch, &mut f.selected_launch) {
            Ok(s) => f.selected.extend(s),
            Err(e) => unread.push(e),
        }
    }
    f.unreadable = problems.iter().chain(&unread).next().cloned();
    f.selected_unread = unread.into_iter().next();
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::pyjson::from_serde;
    use agent_start_core::strata_delete::{outcome_line, plan, run};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    /// A Strata folder with two launchers of one model and one of another, as the real ones are written.
    struct Pc {
        dir: PathBuf,
        root: String,
    }

    impl Pc {
        fn new(tag: &str) -> Pc {
            let dir = std::env::temp_dir().join(format!("agentstart-strata-del-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["bats", "m", "pack", "llama", r"app\serve"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let root = crate::model_files::realpath(&dir.to_string_lossy()).unwrap();
            let pc = Pc { dir, root };
            for (n, size) in [("a-00001-of-00002.gguf", 10), ("a-00002-of-00002.gguf", 20), ("b.gguf", 5)] {
                std::fs::write(pc.dir.join("m").join(n), vec![0u8; size]).unwrap();
            }
            std::fs::write(pc.dir.join("pack").join("p.bin"), b"x").unwrap();
            std::fs::write(pc.dir.join(r"app\serve\server.py"), b"").unwrap();
            std::fs::write(pc.dir.join(r"app\python.exe"), b"").unwrap();
            pc.launcher("a", "a-00001-of-00002.gguf");
            pc.launcher("a-512k", "a-00001-of-00002.gguf");
            pc.launcher("b", "b.gguf");
            pc
        }
        fn p(&self, rel: &str) -> String {
            ntpath::join(&self.root, rel)
        }
        fn config(&self, name: &str) -> String {
            self.p(&format!(r"bats\strata-{name}.json"))
        }
        fn bat(&self, name: &str) -> String {
            self.p(&format!(r"bats\run-{name}.bat"))
        }
        fn cmd(&self, name: &str) -> Vec<String> {
            vec![self.p(r"app\python.exe"), self.p(r"app\serve\server.py"), "--engine".into(), "strata".into(),
                 "--config".into(), self.config(name), "--port".into(), "8080".into()]
        }
        fn launcher(&self, name: &str, gguf: &str) {
            let run = json!({"args": ["--pack", self.p("pack"), "--native", self.p(&format!(r"m\{gguf}"))]});
            std::fs::write(self.config(name), run.to_string()).unwrap();
            let line = self.cmd(name).iter().map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(" ");
            std::fs::write(self.bat(name), format!("@echo off\r\n{line}\r\n")).unwrap();
        }
        /// llama.cpp in use, Strata parked with launcher `name`
        fn settings(&self, name: &str) -> (PyValue, PyValue) {
            let own = json!({"launch_cmd": self.cmd(name), "launcher_bat": self.bat(name),
                             "strata_dir": self.p("bats"), "launch_cwd": self.root});
            let cfg = json!({"backend": "llama_cpp", "launch_cmd": [], "engine_profiles": {"strata": own}});
            (from_serde(&cfg), from_serde(&own))
        }
        fn facts(&self, name: &str) -> Facts {
            let (cfg, strata) = self.settings(name);
            facts_on_disk(&cfg, &strata, &self.p("llama"))
        }
        fn id(&self, name: &str) -> String {
            ntpath::normcase(&self.bat(name))
        }
        fn there(&self, rel: &str) -> bool {
            Path::new(&self.p(rel)).exists()
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn only_the_models_own_files_go_from_a_real_folder() {
        let pc = Pc::new("goes");
        let f = pc.facts("b");
        assert_eq!((f.unreadable.as_deref(), f.launchers.len()), (None, 3), "{f:?}");
        let p = plan(&f, &pc.id("a"), &WinModelFs).unwrap();
        assert_eq!(p.files.iter().map(|f| f.size).collect::<Vec<_>>(), [10, 20], "both parts");
        assert_eq!(p.also, ["run-a-512k.bat"]);
        // the one Strata is parked with stays
        assert!(plan(&f, &pc.id("b"), &WinModelFs).unwrap_err().contains("set to start"));
        let o = run(&p, &|| Ok(pc.facts("b")), &WinModelFs);
        assert_eq!((o.freed, o.stopped.clone()), (30, None), "{}", outcome_line(&o));
        assert!(!pc.there(r"m\a-00001-of-00002.gguf") && !pc.there(r"m\a-00002-of-00002.gguf"));
        for kept in [r"m\b.gguf", r"pack\p.bin", r"bats\run-a.bat", r"bats\strata-a.json", r"bats\run-a-512k.bat"] {
            assert!(pc.there(kept), "{kept}");
        }
    }

    #[test]
    fn a_launcher_whose_model_is_gone_goes_itself() {
        let pc = Pc::new("own");
        for part in [r"m\a-00001-of-00002.gguf", r"m\a-00002-of-00002.gguf"] {
            std::fs::remove_file(pc.p(part)).unwrap();
        }
        // the one Strata is parked with stays, whichever of the two its settings name
        assert!(plan(&pc.facts("a"), &pc.id("a"), &WinModelFs).unwrap_err().contains("set to start"));
        let p = plan(&pc.facts("b"), &pc.id("a"), &WinModelFs).unwrap();
        let o = run(&p, &|| Ok(pc.facts("b")), &WinModelFs);
        assert_eq!(outcome_line(&o), "Deleted run-a.bat and strata-a.json.");
        assert!(!pc.there(r"bats\run-a.bat") && !pc.there(r"bats\strata-a.json"));
        for kept in [r"bats\run-a-512k.bat", r"bats\strata-a-512k.json", r"bats\run-b.bat", r"bats\strata-b.json",
                     r"m\b.gguf", r"pack\p.bin"] {
            assert!(pc.there(kept), "{kept}");
        }
    }

    #[test]
    fn a_launcher_that_shares_the_parked_ones_files_stays_too() {
        let pc = Pc::new("shared");
        let f = pc.facts("a-512k");
        assert!(plan(&f, &pc.id("a"), &WinModelFs).unwrap_err().contains("set to start"));
        assert!(plan(&f, &pc.id("b"), &WinModelFs).is_ok());
    }

    #[test]
    fn whatever_cannot_be_read_stops_every_delete() {
        let pc = Pc::new("unread");
        let stops = |why: &str| {
            let e = plan(&pc.facts("b"), &pc.id("a"), &WinModelFs).unwrap_err();
            assert!(e.contains(why), "{e}");
        };
        std::fs::write(pc.config("a-512k"), b"{broken").unwrap();
        stops("strata-a-512k.json of run-a-512k.bat could not be read");
        std::fs::write(pc.config("a-512k"), json!({"args": ["--native", "m.gguf"]}).to_string()).unwrap();
        stops("without its full path");
        // a run config that is simply gone starts nothing
        std::fs::remove_file(pc.config("a-512k")).unwrap();
        assert!(plan(&pc.facts("b"), &pc.id("a"), &WinModelFs).is_ok());
        // a run-*.bat that is no Strata launcher
        std::fs::write(pc.bat("odd"), "@echo off\r\necho hi\r\n").unwrap();
        stops("run-odd.bat could not be read");
        std::fs::remove_file(pc.bat("odd")).unwrap();
        // the run config the settings name, outside the folder
        let (cfg, strata) = pc.settings("b");
        let mut s = strata.clone();
        let other = pc.p("other.json");
        std::fs::write(&other, b"[]").unwrap();
        let cmd = vec!["python.exe".to_string(), r"C:\x\serve\server.py".into(), format!("--config={other}")];
        s.set("launch_cmd", from_serde(&json!(cmd)));
        let e = plan(&facts_on_disk(&cfg, &s, ""), &pc.id("a"), &WinModelFs).unwrap_err();
        assert!(e.contains("is set to start"), "{e}");
        // which llama.cpp's tab asks about too; a launcher of the folder alone is no matter there
        assert!(facts_on_disk(&cfg, &s, "").selected_unread.is_some());
        std::fs::write(pc.config("a-512k"), b"{broken").unwrap();
        let f = pc.facts("b");
        assert!(f.unreadable.is_some() && f.selected_unread.is_none());
    }

    #[test]
    fn a_missing_drive_is_not_a_missing_file() {
        let free = ('D'..='Z').rev().find(|d| !Path::new(&format!("{d}:\\")).exists());
        if let Some(d) = free {
            assert!(!surely_gone(&format!(r"{d}:\x\strata.json")));
            assert!(config_files(&format!(r"{d}:\x\strata.json")).is_err());
            assert!(bats_of(&format!(r"{d}:\x")).is_err());
        }
        assert!(surely_gone(&std::env::temp_dir().join("agentstart-not-there.json").to_string_lossy()));
    }

    #[test]
    fn the_engine_is_known_by_its_name() {
        assert!(is_engine("strata.exe") && is_engine("Strata-cuda.exe"));
        assert!(!is_engine("basalt.exe") && !is_engine("AgentStart.exe"));
    }
}
