//! The pure gate of `fit_check.py`: may an engine's GPU-fit pre-check program run, and with what argv, folder and
//! time limit? Plus the tool's environment filter and how its stdout is read.
//!
//! Running the program stays out of this crate. `abspath` and `realpath` touch the file system on Windows, so the
//! caller passes them in (`Paths`); everything else is the Python rule set, in the same order, with the same
//! refusal reasons. The Python checks on argument *types* (non-text args, a bool time limit) are enforced by Rust's
//! types instead.

use crate::ntpath::{basename, dirname, isabs, normcase};
use crate::pyutil::py_repr;

pub const MAX_TIMEOUT_S: f64 = 60.0;
pub const MAX_STDOUT_BYTES: usize = 4096;
pub const ALLOWED_TOOLS: [&str; 1] = ["llama-fit-params.exe"];
const ENV_BLOCK: [&str; 7] = ["HF_", "_URL", "RPC", "LOG", "DOCKER", "API_KEY", "TOKEN"];

/// The OS half of the rules: Python's `os.path.abspath` and `os.path.realpath`, the existence check, and the
/// app's environment (`os.environ`), which the gate filters into the tool's.
pub trait Paths {
    fn abspath(&self, p: &str) -> String;
    fn realpath(&self, p: &str) -> String;
    fn exists(&self, p: &str) -> bool;
    fn env_vars(&self) -> Vec<(String, String)>;
}

/// What the caller runs when the gate says yes: list argv (program first), working folder, time limit and the
/// environment (already filtered by [`tool_env`]).
///
/// The runner's own duties, as fit_check.py does them: no shell (argv as a list); stdin closed (DEVNULL); stdout
/// read, at most MAX_STDOUT_BYTES kept ([`read_output`]); stderr discarded; CREATE_NO_WINDOW; `cwd` as the working
/// folder; `env` as the whole environment; and when `timeout_s` runs out, the child it started is killed and the
/// result is None (subprocess.run does this). Any failure to start is None too; it never raises.
#[derive(Debug, Clone, PartialEq)]
pub struct RunPlan {
    pub argv: Vec<String>,
    pub cwd: String,
    pub timeout_s: f64,
    pub env: Vec<(String, String)>,
}

/// The engine's pre-check, as `engines.base.FitCheck`.
#[derive(Debug, Clone, PartialEq)]
pub struct FitCheck {
    pub program: String,
    pub args: Vec<String>,
    pub timeout_s: f64,
}

/// Ok(plan) to run it, or Err(reason) - the reason text is the one Python logs.
pub fn gate(check: &FitCheck, engine_program: Option<&str>, fs: &dyn Paths) -> Result<RunPlan, String> {
    let canon = |p: &str| normcase(&fs.realpath(&fs.abspath(p)));
    let plain = |p: &str| normcase(&fs.abspath(p));
    let program = check.program.as_str();
    if program.is_empty() || program.contains('\0') {
        return Err("no program".into());
    }
    if !isabs(program) {
        return Err("not an absolute path".into());
    }
    // Python uses casefold(); to_lowercase is stricter: e.g. 'ſ' (long s) casefolds to 's' but stays 'ſ' here, so
    // "llama-fit-paramſ.exe" is refused here and was let through to the existence check in Python
    if !program.to_lowercase().ends_with(".exe") {
        return Err("not an .exe".into());
    }
    if !ALLOWED_TOOLS.contains(&basename(&plain(program)).to_lowercase().as_str()) {
        return Err("not a known fit tool".into());
    }
    let engine = match engine_program {
        Some(e) if !e.is_empty() && !e.contains('\0') && isabs(e) => e,
        _ => return Err("no absolute engine program to compare with".into()),
    };
    let folder = dirname(&plain(program));
    if plain(&dirname(program)) != plain(&dirname(engine))
        || dirname(&canon(program)) != dirname(&canon(engine))
        || canon(&dirname(program)) != canon(&dirname(engine))
    {
        return Err("not in the engine program's folder".into());
    }
    if canon(program) == canon(engine) || plain(program) == plain(engine) {
        return Err("it is the engine program itself".into());
    }
    if check.args.iter().any(|a| a.contains('\0')) {
        return Err("arguments must all be text".into());
    }
    let t = check.timeout_s;
    if !t.is_finite() || t <= 0.0 {
        return Err(format!("bad time limit {}", py_repr(t)));
    }
    if !fs.exists(program) {
        return Err("no such file".into());
    }
    let mut argv = vec![program.to_string()];
    argv.extend(check.args.iter().cloned());
    let vars = fs.env_vars();
    let env = tool_env(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    Ok(RunPlan { argv, cwd: folder, timeout_s: t.min(MAX_TIMEOUT_S), env })
}

/// The tool's environment: the app's own minus llama.cpp settings that would download, contact another machine or
/// write a file, and minus keys / tokens.
pub fn tool_env<'a>(vars: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(k, _)| {
            let up = k.to_uppercase();
            !(up == "HF_TOKEN" || (up.starts_with("LLAMA_") && ENV_BLOCK.iter().any(|b| up.contains(b))))
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// What the run returns: the first 4 KB of stdout as UTF-8 (bad bytes replaced) after exit code 0, else None.
pub fn read_output(exit_code: Option<i64>, stdout: Option<&[u8]>) -> Option<String> {
    if exit_code != Some(0) {
        return None;
    }
    let out = stdout?;
    Some(String::from_utf8_lossy(&out[..out.len().min(MAX_STDOUT_BYTES)]).into_owned())
}

#[cfg(test)]
pub(crate) mod testfs {
    use super::Paths;
    use crate::ntpath::normpath;

    /// abspath = normpath (the test paths are absolute); realpath maps link prefixes like junctions do.
    pub struct FakeFs {
        pub links: Vec<(String, String)>,
        pub exists: bool,
        pub env: Vec<(String, String)>,
    }

    impl Paths for FakeFs {
        fn abspath(&self, p: &str) -> String {
            normpath(p)
        }
        fn realpath(&self, p: &str) -> String {
            let n = normpath(p);
            for (from, to) in &self.links {
                if n.to_lowercase() == from.to_lowercase() {
                    return to.clone();
                }
                let pre = format!("{}\\", from.to_lowercase());
                if n.to_lowercase().starts_with(&pre) {
                    return format!("{to}\\{}", &n[pre.len()..]);
                }
            }
            n
        }
        fn env_vars(&self) -> Vec<(String, String)> {
            self.env.clone()
        }
        fn exists(&self, _p: &str) -> bool {
            self.exists
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testfs::FakeFs;
    use super::*;

    const ENG_DIR: &str = r"C:\AI\llama b1";

    fn engine() -> String {
        format!(r"{ENG_DIR}\llama-server.exe")
    }

    fn tool() -> String {
        format!(r"{ENG_DIR}\llama-fit-params.exe")
    }

    fn fc(p: &str, args: &[&str], t: f64) -> FitCheck {
        FitCheck { program: p.into(), args: args.iter().map(|s| s.to_string()).collect(), timeout_s: t }
    }

    fn fs() -> FakeFs {
        FakeFs { links: vec![], exists: true, env: vec![] }
    }

    #[test]
    fn call_shape() {
        let args = ["-m", r"C:\m.gguf", "-c", "8192", "-np", "1"];
        let plan = gate(&fc(&tool(), &args, 20.0), Some(&engine()), &fs()).unwrap();
        let mut want = vec![tool()];
        want.extend(args.iter().map(|s| s.to_string()));
        assert_eq!(plan.argv, want);
        assert_eq!(plan.cwd.to_lowercase(), ENG_DIR.to_lowercase());
        assert_eq!(plan.timeout_s, 20.0);
        assert_eq!(gate(&fc(&tool(), &[], 600.0), Some(&engine()), &fs()).unwrap().timeout_s, 60.0);
        assert_eq!(gate(&fc(&tool(), &[], 0.5), Some(&engine()), &fs()).unwrap().timeout_s, 0.5);
        let env = vec![("PATH".to_string(), "x".to_string()), ("HF_TOKEN".into(), "secret".into()),
                       ("LLAMA_ARG_MODEL_URL".into(), "u".into()), ("LLAMA_ARG_CTX_SIZE".into(), "8192".into())];
        let with_env = FakeFs { links: vec![], exists: true, env };
        let plan = gate(&fc(&tool(), &[], 20.0), Some(&engine()), &with_env).unwrap();
        assert_eq!(plan.env, [("PATH".to_string(), "x".to_string()), ("LLAMA_ARG_CTX_SIZE".into(), "8192".into())]);
        // casefold vs lower case: the long s is refused here (stricter than Python)
        let long_s = format!(r"{ENG_DIR}\llama-fit-param{}.exe", '\u{17f}');
        assert_eq!(gate(&fc(&long_s, &[], 20.0), Some(&engine()), &fs()), Err("not a known fit tool".into()));
    }

    #[test]
    fn refusals() {
        let e = engine();
        let cases: Vec<(FitCheck, Option<&str>)> = vec![
            (fc("llama-fit-params.exe", &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\evil.exe"), &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\llama-cli.exe"), &[], 20.0), Some(&e)),
            (fc(r"llama b1\llama-fit-params.exe", &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\fit.bat"), &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\fit.exe "), &[], 20.0), Some(&e)),
            (fc(r"C:\AI\llama-fit-params.exe", &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\sub\llama-fit-params.exe"), &[], 20.0), Some(&e)),
            (fc(r"C:\AI\llama b2\llama-fit-params.exe", &[], 20.0), Some(&e)),
            (fc(r"D:\AI\llama b1\llama-fit-params.exe", &[], 20.0), Some(&e)),
            (fc(&format!(r"{ENG_DIR}\..\llama b1x\llama-fit-params.exe"), &[], 20.0), Some(&e)),
            (fc(&e, &["-m", "x"], 20.0), Some(&e)),
            (fc(&tool(), &[], 20.0), Some("llama-server.exe")),
            (fc(&tool(), &[], 20.0), Some("")),
            (fc(&tool(), &[], 20.0), None),
            (fc(&tool(), &["-m", "a\0b"], 20.0), Some(&e)),
            (fc(&tool(), &[], 0.0), Some(&e)),
            (fc(&tool(), &[], -5.0), Some(&e)),
            (fc(&tool(), &[], f64::NAN), Some(&e)),
            (fc(&tool(), &[], f64::INFINITY), Some(&e)),
            (fc(&format!("{}\0.exe", tool()), &[], 20.0), Some(&e)),
        ];
        for (c, eng) in cases {
            assert!(gate(&c, eng, &fs()).is_err(), "{c:?} {eng:?}");
        }
        let no_file = FakeFs { links: vec![], exists: false, env: vec![] };
        assert_eq!(gate(&fc(&tool(), &[], 20.0), Some(&e), &no_file), Err("no such file".into()));
        for prog in [
            format!(r"{}\Llama-Fit-Params.EXE", ENG_DIR.to_uppercase()),
            format!(r"{ENG_DIR}\.\llama-fit-params.exe"),
            "C:/AI/llama b1/llama-fit-params.exe".to_string(),
            format!(r"{ENG_DIR}\sub\..\llama-fit-params.exe"),
        ] {
            assert!(gate(&fc(&prog, &[], 20.0), Some(&e), &fs()).is_ok(), "{prog}");
        }
    }

    #[test]
    fn junctions() {
        let link = FakeFs { links: vec![(r"C:\J".into(), ENG_DIR.into())], exists: true, env: vec![] };
        assert!(gate(&fc(r"C:\J\llama-fit-params.exe", &[], 20.0), Some(&engine()), &link).is_err());
        assert!(gate(&fc(r"C:\J\llama-fit-params.exe", &[], 20.0), Some(r"C:\J\llama-server.exe"), &link).is_ok());
        let same = FakeFs { links: vec![(tool(), engine())], exists: true, env: vec![] };
        assert!(gate(&fc(&tool(), &[], 20.0), Some(&engine()), &same).is_err());
    }

    #[test]
    fn env_and_output() {
        let env = tool_env([("PATH", "x"), ("LLAMA_ARG_HF_REPO", "r"), ("llama_log_file", "f"), ("HF_TOKEN", "t"),
                            ("LLAMA_ARG_CTX_SIZE", "8192")]);
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["PATH", "LLAMA_ARG_CTX_SIZE"]);
        assert_eq!(read_output(Some(0), Some(&[b'x'; 5000])).unwrap().len(), 4096);
        assert_eq!(read_output(Some(0), Some(b"\xff\xfe-ngl -1")).unwrap(), "\u{fffd}\u{fffd}-ngl -1");
        assert_eq!(read_output(Some(0), Some(b"")).unwrap(), "");
        assert_eq!(read_output(Some(0), None), None);
        assert_eq!(read_output(Some(1), Some(b"x")), None);
    }
}

#[cfg(test)]
mod golden {
    use super::testfs::FakeFs;
    use super::*;
    use crate::golden::load;
    use crate::ntpath::{normpath, split, splitroot};
    use serde_json::{Value, json};

    fn f(v: &Value) -> f64 {
        match v.as_str() {
            Some("nan") => f64::NAN,
            Some("inf") => f64::INFINITY,
            Some("-inf") => f64::NEG_INFINITY,
            _ => v.as_f64().unwrap(),
        }
    }

    #[test]
    fn parity_with_python() {
        let g = load("fit_check");
        for c in g["gate"].as_array().unwrap() {
            let links = c["links"].as_array().unwrap().iter()
                .map(|l| (l[0].as_str().unwrap().to_string(), l[1].as_str().unwrap().to_string())).collect();
            let fs = FakeFs { links, exists: c["exists"].as_bool().unwrap(), env: vec![] };
            let check = FitCheck {
                program: c["program"].as_str().unwrap().into(),
                args: c["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect(),
                timeout_s: f(&c["timeout"]),
            };
            let got = match gate(&check, c["engine"].as_str(), &fs) {
                Ok(p) => json!({"argv": p.argv, "cwd": p.cwd, "timeout": p.timeout_s}),
                Err(why) => json!({"refused": why}),
            };
            assert_eq!(got, c["out"], "gate {c}");
        }
        for c in g["ntpath"].as_array().unwrap() {
            let p = c["path"].as_str().unwrap();
            let (d, r, rest) = splitroot(p);
            let (h, t) = split(p);
            let got = json!([[d, r, rest], isabs(p), normpath(p), [h, t], normcase(p)]);
            assert_eq!(got, c["out"], "ntpath {p:?}");
        }
        for c in g["tool_env"].as_array().unwrap() {
            let vars: Vec<(String, String)> = c["env"].as_array().unwrap().iter()
                .map(|kv| (kv[0].as_str().unwrap().to_string(), kv[1].as_str().unwrap().to_string())).collect();
            let got = tool_env(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            assert_eq!(json!(got), c["out"]);
        }
    }
}
