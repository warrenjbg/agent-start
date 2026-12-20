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

/// How much of the Basalt planner's answer is read: its one line is 1 to 3 KB. A longer answer is no answer.
pub const MAX_PLAN_BYTES: usize = 64 * 1024;
/// The Basalt planner's time limit (it opens the card and reads the pack's header; Basalt's own server waits 60 s).
pub const PLAN_TIMEOUT_S: f64 = 60.0;

/// May Basalt's planner run, and how? A rule of its own beside [`gate`], which goes on refusing every engine
/// program: only the configured basalt.exe itself, and only to plan. `args` must be exactly what
/// `basalt_plan::plan_call` builds: `--model <pack> --serve`, flags of its allow-list, and `--gpu-plan` last, which
/// makes Basalt print its plan and exit instead of serving. Everything is checked again here, whoever built it.
pub fn gate_basalt(
    program: &str,
    args: &[String],
    configured: Option<&str>,
    fs: &dyn Paths,
) -> Result<RunPlan, String> {
    use crate::basalt_plan::{PASS_SWITCH, PASS_VALUE, PLAN_FLAG, plain_value};
    let canon = |p: &str| normcase(&fs.realpath(&fs.abspath(p)));
    let plain = |p: &str| normcase(&fs.abspath(p));
    if program.is_empty() || program.contains('\0') || !isabs(program) {
        return Err("not an absolute path".into());
    }
    let engine = match configured {
        Some(e) if !e.is_empty() && !e.contains('\0') && isabs(e) => e,
        _ => return Err("no Basalt is configured".into()),
    };
    if plain(program) != plain(engine) || canon(program) != canon(engine) {
        return Err("not the configured Basalt".into());
    }
    if basename(&plain(program)).to_lowercase() != crate::basalt_launch::SERVER_EXE {
        return Err("not basalt.exe".into());
    }
    if args.iter().any(|a| a.contains('\0')) {
        return Err("arguments must all be text".into());
    }
    let [model, pack, serve, flags @ .., last] = args else { return Err("not a plan".into()) };
    if model != "--model" || serve != "--serve" || last != PLAN_FLAG {
        return Err("not a plan".into());
    }
    if !isabs(pack) || !pack.to_lowercase().ends_with(crate::basalt_launch::PACK_EXT) || !fs.exists(pack) {
        return Err("no such model file".into());
    }
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        let ok = PASS_SWITCH.contains(&f.as_str())
            || (PASS_VALUE.contains(&f.as_str()) && it.next().is_some_and(|v| plain_value(v)));
        if !ok {
            return Err("a flag that is not allowed".into());
        }
    }
    if !fs.exists(program) {
        return Err("no such file".into());
    }
    let mut argv = vec![program.to_string()];
    argv.extend(args.iter().cloned());
    let env = fs.env_vars().into_iter().filter(|(k, _)| plan_var(k)).collect();
    Ok(RunPlan { argv, cwd: dirname(&plain(program)), timeout_s: PLAN_TIMEOUT_S.min(MAX_TIMEOUT_S), env })
}

/// A variable that may hold a key, by its name: the planner needs none.
fn secret_name(k: &str) -> bool {
    let up = k.to_uppercase();
    // "PAT" only as a word of the name (GITHUB_PAT), never inside one (PATH)
    ["TOKEN", "KEY", "SECRET", "PASSWORD", "PASSPHRASE", "PASSWD", "CREDENTIAL", "AUTH", "COOKIE", "SESSION"]
        .iter()
        .any(|b| up.contains(b))
        || up.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "PAT")
}

/// The variables the planner is given: Windows' own, the card's and Basalt's settings, never one that may hold a key
/// and never one that points it at the network (a proxy, a download host).
fn plan_var(k: &str) -> bool {
    const WINDOWS: [&str; 22] = [
        "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "PATH", "PATHEXT", "TEMP", "TMP", "USERPROFILE", "HOMEDRIVE",
        "HOMEPATH", "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432",
        "COMMONPROGRAMFILES", "COMPUTERNAME", "NUMBER_OF_PROCESSORS", "OS", "PROCESSOR_ARCHITECTURE",
        "PROCESSOR_IDENTIFIER",
    ];
    let up = k.to_uppercase();
    let known = WINDOWS.contains(&up.as_str()) || ["CUDA_", "NVIDIA_", "BASALT_"].iter().any(|p| up.starts_with(p));
    known && !secret_name(k) && !up.contains("PROXY") && !up.contains("URL") && !up.contains("ENDPOINT")
}

/// The planner's answer: Basalt ends with 0, or with 2 and an `error` in the same JSON. Longer than
/// [`MAX_PLAN_BYTES`] or not UTF-8: no answer.
pub fn read_plan_output(exit_code: Option<i64>, stdout: &[u8]) -> Option<String> {
    if !matches!(exit_code, Some(0 | 2)) || stdout.len() > MAX_PLAN_BYTES {
        return None;
    }
    String::from_utf8(stdout.to_vec()).ok()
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

#[cfg(test)]
mod basalt_tests {
    use super::testfs::FakeFs;
    use super::*;

    const EXE: &str = r"D:\basalt\bin\basalt.exe";
    const PLAN: &str = r"--model D:\m\a.basalt --serve --max-context 262144 --kv int8 --vision --gpu-plan";

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    fn fs() -> FakeFs {
        FakeFs { links: vec![], exists: true, env: vec![] }
    }

    #[test]
    fn the_configured_basalt_may_plan() {
        let env = ["PATH", "BASALT_X", "HF_TOKEN", "OPENAI_API_KEY", "My_Secret", "OPENAI_KEY", "GITHUB_PAT",
                   "BASALT_AUTH", "HF_ENDPOINT", "HTTPS_PROXY", "BASALT_PROXY", "CUDA_VISIBLE_DEVICES", "SystemRoot"]
            .map(|k| (k.to_string(), "v".into()));
        let f = FakeFs { links: vec![], exists: true, env: env.to_vec() };
        let p = gate_basalt(EXE, &args(PLAN), Some(EXE), &f).unwrap();
        assert_eq!(p.argv[0], EXE);
        assert_eq!(p.argv[1..], args(PLAN));
        assert_eq!((p.cwd.as_str(), p.timeout_s), (r"d:\basalt\bin", 60.0));
        let kept = ["PATH", "BASALT_X", "CUDA_VISIBLE_DEVICES", "SystemRoot"];
        assert_eq!(p.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), kept);
        // what plan_call builds passes, flag for flag
        let call = crate::basalt_plan::plan_call(&args(r"serve D:\m\a.basalt --spec 0 --gpu 0,1 --vision dynamic"));
        assert!(gate_basalt(EXE, &call.unwrap().args, Some(EXE), &f).is_ok());
        // without --gpu-plan last it would be a start, not a plan
        let mut start = args(PLAN);
        start.pop();
        assert_eq!(gate_basalt(EXE, &start, Some(EXE), &f).unwrap_err(), "not a plan");
        start.push("--port".into());
        assert_eq!(gate_basalt(EXE, &start, Some(EXE), &f).unwrap_err(), "not a plan");
    }

    #[test]
    fn only_that_program() {
        for (prog, configured) in [
            ("basalt.exe", Some(EXE)),
            ("", Some(EXE)),
            (r"D:\other\basalt.exe", Some(EXE)),
            (EXE, None),
            (EXE, Some("basalt.exe")),
            (r"D:\basalt\bin\evil.exe", Some(r"D:\basalt\bin\evil.exe")),
            (r"D:\basalt\bin\strata.exe", Some(r"D:\basalt\bin\strata.exe")),
        ] {
            assert!(gate_basalt(prog, &args(PLAN), configured, &fs()).is_err(), "{prog} {configured:?}");
        }
        // the same name that a link leads elsewhere
        let link = FakeFs { links: vec![(r"D:\J".into(), r"D:\basalt".into())], exists: true, env: vec![] };
        assert!(gate_basalt(r"D:\J\bin\basalt.exe", &args(PLAN), Some(EXE), &link).is_err());
        let gone = FakeFs { links: vec![], exists: false, env: vec![] };
        assert!(gate_basalt(EXE, &args(PLAN), Some(EXE), &gone).is_err());
        // the general gate goes on refusing every engine program
        let chk = FitCheck { program: EXE.into(), args: args(PLAN), timeout_s: 5.0 };
        assert!(gate(&chk, Some(EXE), &fs()).is_err());
    }

    #[test]
    fn only_to_plan_and_only_with_known_flags() {
        for bad in [
            "",
            "--gpu-plan",
            r"--model D:\m\a.basalt --serve --kv int8",
            r"--model D:\m\a.basalt --serve --gpu-plan --kv int8",
            r"--model D:\m\a.basalt --kv int8 --gpu-plan",
            r"--model a.basalt --serve --gpu-plan",
            r"--model D:\m\a.gguf --serve --gpu-plan",
            r"--model D:\m\a.basalt --serve --port 8090 --gpu-plan",
            r"--model D:\m\a.basalt --serve --api-key x --gpu-plan",
            r"--model D:\m\a.basalt --serve --kv --gpu-plan",
            r"--model D:\m\a.basalt --serve --kv a/b --gpu-plan",
            r"--model D:\m\a.basalt --serve --trace-dir D:\x --gpu-plan",
            r"serve D:\m\a.basalt --gpu-plan",
        ] {
            assert!(gate_basalt(EXE, &args(bad), Some(EXE), &fs()).is_err(), "{bad}");
        }
        let mut nul = args(PLAN);
        nul[1] = "D:\\m\\a\0.basalt".into();
        assert!(gate_basalt(EXE, &nul, Some(EXE), &fs()).is_err());
    }

    #[test]
    fn the_answer_is_read_whole_or_not_at_all() {
        assert_eq!(read_plan_output(Some(0), b"{}").as_deref(), Some("{}"));
        assert_eq!(read_plan_output(Some(2), b"{}").as_deref(), Some("{}"));
        for code in [None, Some(1), Some(-1)] {
            assert_eq!(read_plan_output(code, b"{}"), None);
        }
        assert!(read_plan_output(Some(0), &vec![b' '; MAX_PLAN_BYTES]).is_some());
        assert_eq!(read_plan_output(Some(0), &vec![b' '; MAX_PLAN_BYTES + 1]), None);
        assert_eq!(read_plan_output(Some(0), b"\xff"), None);
    }
}
