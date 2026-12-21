//! Unit and golden parity tests (plus [`testfs::FakeFs`]) for [`super`].

pub(crate) mod testfs {
    use super::super::{BatFs, FileStat};
    use crate::ntpath::{isabs, normcase, normpath};
    use serde_json::Value;
    use std::collections::HashMap;

    /// The fake PC of the golden generator (xtask/golden_launcher_bat.py, `World`), built from its JSON.
    pub struct FakeFs {
        pub cwd: String,
        pub files: Vec<String>,
        pub fixed: Vec<char>,
        pub env: Vec<(String, String)>,
        pub which: HashMap<String, String>,
        pub stat: HashMap<String, FileStat>,
        pub content: HashMap<String, Vec<u8>>,
    }

    fn key(p: &str) -> String {
        normcase(&normpath(p))
    }

    impl FakeFs {
        pub fn from_json(w: &Value) -> FakeFs {
            let strs = |v: &Value| -> Vec<String> {
                v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
            };
            let obj = |v: &Value| v.as_object().cloned().unwrap_or_default();
            FakeFs {
                cwd: w["cwd"].as_str().unwrap().into(),
                files: strs(&w["files"]).iter().map(|f| key(f)).collect(),
                fixed: strs(&w["fixed"]).iter().map(|s| s.chars().next().unwrap()).collect(),
                env: obj(&w["env"]).into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_string())).collect(),
                which: obj(&w["which"]).into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_string())).collect(),
                stat: obj(&w["stat"])
                    .into_iter()
                    .map(|(k, v)| {
                        let st = FileStat {
                            regular: v[0].as_bool().unwrap(),
                            size: v[1].as_u64().unwrap(),
                            attributes: v[2].as_u64().unwrap() as u32,
                        };
                        (key(&k), st)
                    })
                    .collect(),
                content: obj(&w["content"])
                    .into_iter()
                    .map(|(k, v)| {
                        let bytes = match v {
                            Value::String(s) => s.into_bytes(),
                            Value::Array(a) => a.iter().map(|b| b.as_u64().unwrap() as u8).collect(),
                            _ => panic!("content"),
                        };
                        (key(&k), bytes)
                    })
                    .collect(),
            }
        }
    }

    impl BatFs for FakeFs {
        fn abspath(&self, path: &str) -> String {
            normpath(&if isabs(path) { path.to_string() } else { format!("{}\\{path}", self.cwd) })
        }
        fn isfile(&self, path: &str) -> bool {
            self.files.contains(&key(path))
        }
        fn drive_is_fixed(&self, letter: char) -> bool {
            self.fixed.contains(&letter.to_ascii_uppercase())
        }
        fn env_var(&self, key_upper: &str) -> Option<String> {
            self.env.iter().find(|(k, _)| k.to_uppercase() == key_upper).map(|(_, v)| v.clone())
        }
        fn which(&self, name: &str) -> Option<String> {
            self.which.get(&name.to_lowercase()).cloned()
        }
        fn stat(&self, path: &str) -> Option<FileStat> {
            let k = key(path);
            if let Some(st) = self.stat.get(&k) {
                return Some(*st);
            }
            self.files.contains(&k).then(|| FileStat {
                regular: true,
                size: self.content.get(&k).map_or(0, |c| c.len() as u64),
                attributes: 0,
            })
        }
        fn read_file(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
            let k = key(path);
            if !self.files.contains(&k) {
                return None;
            }
            let mut data = self.content.get(&k).cloned().unwrap_or_default();
            data.truncate(max_bytes);
            Some(data)
        }
    }
}

mod cases {
    use std::collections::HashMap;

    use serde_json::json;

    use crate::ntpath::{normcase, normpath};

    use super::super::*;
    use super::testfs::FakeFs;

    const S: &str = r"C:\Strata";
    const BAT: &str = r"C:\Strata\run-x.bat";
    const PYEXE: &str = r"C:\Strata\.venv\Scripts\python.exe";
    const SERVER: &str = r"C:\Strata\serve\server.py";

    fn world() -> FakeFs {
        FakeFs::from_json(&json!({
            "cwd": "C:\\Work",
            "files": [PYEXE, SERVER, "C:\\Strata\\strata-a.json", "C:\\Strata\\strata-b.json",
                      "C:\\Strata\\strata-c.json", "C:\\Shims\\python.bat", "C:\\Real\\python.exe"],
            "fixed": ["C", "D"],
            "env": {"PATH": "C:\\Shims;C:\\Real", "PATHEXT": ".COM;.EXE;.BAT;.CMD"},
            "which": {},
            "stat": {},
            "content": {"C:\\Strata\\strata-a.json": "{\"model_name\": \"model-a\"}",
                        "C:\\Strata\\strata-b.json": "{\"model\": \"model-b\", \"model_name\": \"ignored\"}",
                        "C:\\Strata\\strata-c.json": "{not json"},
        }))
    }

    fn parse(text: &str) -> Res<LauncherInfo> {
        parse_bat_text(text, BAT, false, &world())
    }

    fn rejects(text: &str, needle: &str) {
        match parse(text) {
            Err(e) => assert!(e.0.contains(needle), "{text:?}: {e}"),
            Ok(i) => panic!("{text:?}: no LauncherError ({i:?})"),
        }
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn synthetic() {
        let plain = format!("@echo off\r\r\ntitle x\r\r\ncd /d \"{S}\"\r\r\n\"{PYEXE}\" \"{SERVER}\" \"--engine\" \
                             \"strata\" \"--config\" \"{S}\\strata-x.json\" \"--port\" \"8123\" \"--open\"\r\r\n\
                             if errorlevel 1 pause\r\r\n");
        let info = parse(&plain).unwrap();
        let cfg = format!("{S}\\strata-x.json");
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--engine", "strata", "--config", &cfg, "--port", "8123"]));
        assert_eq!((info.port, info.endpoint_url()), (8123, "http://127.0.0.1:8123/v1".to_string()));
        assert_eq!((info.cwd.as_str(), info.strata_dir.as_str()), (S, S));
        assert_eq!(info.summary(), "x · strata-x.json · port 8123");

        let cont = "@echo off\ncd /d \"%~dp0\"\n\".venv\\Scripts\\python.exe\" serve\\server.py ^\n\
                    \x20   --engine strata ^\n\
                    \x20   --config strata-a.json ^\n    --open --port=9001\n";
        let info = parse(cont).unwrap();
        let cfg = format!("{S}\\strata-a.json");
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--engine", "strata", "--config", &cfg, "--port=9001"]));
        assert_eq!((info.port, info.model_name.as_str()), (9001, "model-a"));

        let setv = "@echo off\nsetlocal\nrem a comment mentioning python serve\\server.py --port 1\n:: another\n\
                    set ROOT=%~dp0\nset \"PY=%ROOT%.venv\\Scripts\\python.exe\"\nset PORT=8765\npushd \"%ROOT%\"\n\
                    call \"%PY%\" -u \"%ROOT%serve\\server.py\" --engine strata --config \"%ROOT%strata-b.json\" \
                    --port %PORT% --open > \"%ROOT%out.log\" 2>&1\n";
        let info = parse(setv).unwrap();
        let cfg = format!("{S}\\strata-b.json");
        assert_eq!(info.argv, v(&[PYEXE, "-u", SERVER, "--engine", "strata", "--config", &cfg, "--port", "8765"]));
        assert_eq!((info.port, info.cwd.as_str(), info.model_name.as_str()), (8765, S, "model-b"));

        let other = "@echo off\ncd /d \"D:\\Engines\\Strata-9\"\nstart \"\" /b .venv\\Scripts\\python.exe \
                     serve\\server.py --config cfg\\m.json\n";
        let info = parse_bat_text(other, r"C:\Users\me\Desktop\go.bat", false, &world()).unwrap();
        let d = r"D:\Engines\Strata-9";
        assert_eq!(info.argv, v(&[&format!(r"{d}\.venv\Scripts\python.exe"), &format!(r"{d}\serve\server.py"),
                                  "--config", &format!(r"{d}\cfg\m.json")]));
        assert_eq!((info.port, info.strata_dir.as_str(), info.bat_name().as_str()),
                   (8080, r"D:\Engines\Strata-9", "go.bat"));

        let info = parse(&format!("@cd /d \"{S}\" && \"{PYEXE}\" \"{SERVER}\" --port 8500 --open || pause\n")).unwrap();
        assert_eq!(info.argv, v(&[PYEXE, SERVER, "--port", "8500"]));
        rejects(&format!("if exist \"{PYEXE}\" (\"{PYEXE}\" \"{SERVER}\" --open --port 8600)\n"), "conditional launch");
        rejects(&format!("(\n  \"{PYEXE}\" \"{SERVER}\" --port 8601\n)\n"), "conditional launch");
        let info = parse("python.exe C:/Strata/serve/server.py --port 8080\n").unwrap();
        assert_eq!(info.argv[1], SERVER);
        assert_eq!(info.argv[0], r"C:\Real\python.exe");
        let info = parse("python serve\\server.py\n").unwrap();
        assert_eq!(info.argv[0], r"C:\Real\python.exe", "PATH searched for python.exe only, shim skipped");
    }

    #[test]
    fn rejections() {
        rejects("@echo off\necho hello\npause\n", "does not start Strata");
        rejects(&format!("\"{PYEXE}\" \"{S}\\bench\\server.py\" --port 8080\n"), "does not start Strata");
        rejects(&format!("rem \"{PYEXE}\" \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("notepad.exe \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("echo \"{PYEXE}\" > \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --port abc\n"), "not a valid port");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --port 70000\n"), "not a valid port");
        let shim = "must run python.exe directly, not a .bat/.cmd shim";
        rejects("\"%~dp0python.bat\" serve\\server.py --port 8080\n", shim);
        rejects("C:\\evil\\python_payload.exe serve\\server.py\n", shim);
        rejects("pyenv-shim.bat serve\\server.py\n", shim);
        let other = "runs other code instead of serve\\server.py";
        rejects(&format!("\"{PYEXE}\" -c \"import os\" \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" -uc x \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" -mevil \"{SERVER}\"\n"), other);
        rejects(&format!("\"{PYEXE}\" C:\\evil\\stage.py \"{SERVER}\"\n"), "is not allowed");
        rejects(&format!("\"{PYEXE}\" -W error::evil.Warn \"{SERVER}\"\n"), "imports a module");
        rejects(&format!("\"{PYEXE}\" -X \"{SERVER}\"\n"), "does not start Strata");
        rejects(&format!("\"{PYEXE}\" -X presite=evil \"{SERVER}\"\n"), "is not allowed");
        let good = format!("\"{PYEXE}\" \"{SERVER}\" --port 8300\n");
        rejects(&format!("goto :run\npython -c \"x\" serve\\server.py\n:run\n{good}"), "goto / call :label");
        rejects(&format!("if errorlevel 1 goto fail\n{good}"), "goto / call :label");
        rejects(&format!("exit /b 0\n{good}"), "does not start Strata");
        rejects(&format!("for %%a in (1) do \"{PYEXE}\" \"{SERVER}\"\n"), "conditional launch");
        rejects(&format!("cd /d x || \"{PYEXE}\" \"{SERVER}\"\n"), "conditional launch");
        rejects(&format!("{good}{good}"), "more than once");
        rejects(&format!("\"{PYEXE}\" \"{SERVER}\" --config \"%CFG:~1%\"\n"), "does not evaluate");
        rejects(&format!("set \"C=!X!\"\n\"{PYEXE}\" \"{SERVER}\" --config %C%\n"), "does not evaluate");
        assert_eq!(parse(&format!("{good}goto :eof\n\"{PYEXE}\" \"{SERVER}\" --port 8301\n")).unwrap().port, 8300);
        assert_eq!(parse(&format!("echo python serve\\server.py --port 9999 & {good}")).unwrap().port, 8300);
        assert_eq!(parse(&format!("\"{PYEXE}\" \"{SERVER}\" --port \" +8_0_80 \"\n")).unwrap().port, 8080);
    }

    #[test]
    fn helpers() {
        assert_eq!(tokenize(r#""a b" c "d\\" e"#), v(&["a b", "c", "d\\", "e"]));
        assert_eq!(tokenize(r#"x "say \"hi\"" """#), v(&["x", "say \"hi\"", ""]));
        assert_eq!(split_commands("a \"b & c\" & d > out.txt 2>&1 | e"), v(&["a \"b & c\"", "d", "e"]));
        assert_eq!(logical_lines("a ^\r\n b\r\r\nc^^\nd"), v(&["a  b", "c^^", "d"]));
        let fs = world();
        let none = HashMap::new();
        assert_eq!(expand_vars("%~dp0x %~nx0 %~f0 %NOPE_ZZ% 100%% %*", r"C:\d\run.bat", &none, r"C:\d", &fs),
                   r"C:\d\x run.bat C:\d\run.bat  100% ");
        assert_eq!(expand_vars("%~1|%~f2|%3|%~dpnx9|%~dp0", r"C:\d\run.bat", &none, r"C:\d", &fs), "||||C:\\d\\");
        let a = HashMap::from([("A".to_string(), "abc".to_string())]);
        assert_eq!(expand_vars("%A:~1,2%|%B:x=y%|%%|%a%", BAT, &a, S, &fs), "\u{e000}|\u{e000}|%|abc");
        for ok in ["python", "python.exe", r"C:\x\PYTHON3.EXE", "python3.12.exe", "pythonw.exe", "py.exe", "pyw"] {
            assert!(is_python(ok), "{ok}");
        }
        for bad in ["python.bat", "python_payload.exe", "python3x.exe", "py.bat", "pyx.exe", "python.", "notepad.exe"] {
            assert!(!is_python(bad), "{bad}");
        }
        for h in ["127.0.0.1", "localhost", "LOCALHOST", "::1", "[::1]", "127.1.2.3", "localhost.", "::ffff:127.0.0.9"]
        {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in ["0.0.0.0", "::", "192.168.1.20", "my-pc", "localhost.evil", "", "127.0.0.01", "::1/128"] {
            assert!(!is_loopback_host(h), "{h}");
        }
        assert_eq!(unsafe_path_reason(r"\\host\share\x", &fs), Some("network (UNC) or device path"));
        assert_eq!(unsafe_path_reason(r"C:\Strata\CON.txt\x", &fs), Some("reserved device name"));
        assert_eq!(unsafe_path_reason(r"E:\x", &fs), Some("not on a local fixed drive"));
        assert_eq!(unsafe_path_reason(r"C:/Strata/x", &fs), None);
    }

    #[test]
    fn safe_mode_and_config_glue() {
        let fs = world();
        let e = parse_bat_text(&format!("\"\\\\evil\\share\\python.exe\" \"{SERVER}\""), BAT, true, &fs).unwrap_err();
        assert!(e.0.starts_with("run-x.bat: argument rejected (network (UNC) or device path)"), "{e}");
        let e = parse_bat_text("python serve\\server.py", r"\\evil\s\run.bat", true, &fs).unwrap_err();
        assert_eq!(e.0, r"Launcher rejected (network (UNC) or device path): \\evil\s\run.bat");
        let e = parse_bat_text(&format!("\"{PYEXE}\" \"{SERVER}\" --config E:\\c.json"), BAT, true, &fs).unwrap_err();
        assert!(e.0.contains("argument rejected (not on a local fixed drive)"), "{e}");
        let a = parse_bat_text("cd /d \"%~dp0\"\n.venv\\Scripts\\python serve\\server.py --config strata-a.json \
                                --port 8100\n", BAT, true, &fs).unwrap();
        assert_eq!(a, parse_bat_text("cd /d \"%~dp0\"\n.venv\\Scripts\\python serve\\server.py --config \
                                      strata-a.json --port 8100\n", BAT, false, &fs).unwrap());
        assert_eq!((a.argv[0].as_str(), a.model_name.as_str()), (PYEXE, "model-a"));
        assert_eq!(missing_files(&a, true, &fs), None);
        let mut old = json!({"strata_dir": S, "launcher_bat": "run-x.bat", "launch_cmd": a.argv, "port": 8100.0,
                             "endpoint_url": "http://127.0.0.1:8100/v1", "model_name": "model-a",
                             "user_whitelist": ["x.exe"]}).as_object().unwrap().clone();
        assert_eq!(configured_bat(&old).as_deref(), Some(BAT));
        assert!(same_launch(&old, &a));
        old.insert("port".into(), json!(8101));
        assert!(!same_launch(&old, &a));
        apply_to_config(&mut old, &a);
        assert!(same_launch(&old, &a) && old["launch_cwd"] == json!(S) && old["user_whitelist"] == json!(["x.exe"]));
        assert_eq!(configured_bat(json!({"launcher_bat": "x.bat"}).as_object().unwrap()), None);
    }

    #[test]
    fn non_ascii_digits_next_to_percent_or_redirections_are_refused() {
        let launch = format!("\"{PYEXE}\" \"{SERVER}\"");
        for text in [
            // Python's \d reads %٣ as an argument reference (""); a variable-name reading would drop "-c x"
            "python.exe %٣ -c x% serve\\server.py".to_string(),
            format!("\"{PYEXE}\" %٣ -c x% \"{SERVER}\""),
            format!("%٣ & goto skip%\n{launch}\n:skip"),
            format!("%٣ & if 1==1 (%\n{launch}\n)"),
            format!("{launch} ٣>nul"),
            format!("{launch} ²>nul"),
            format!("{launch} ٣<nul"),
            format!("{launch} 2>&٣"),
            format!("{launch} > &٣"),
            format!("set H=٣\n{launch} %H%>nul"),
        ] {
            rejects(&text, "a digit other than 0-9");
        }
        // elsewhere such a digit is plain text
        let ok = parse(&format!("{launch} --name ٣x")).unwrap();
        assert_eq!(ok.argv.last().map(String::as_str), Some("٣x"));
    }

    #[test]
    fn delayed_and_substring_expansions_are_refused_after_tokenizing_too() {
        rejects(&format!("\"{PYEXE}\" serve\\server.p\"\"y !X!"), "does not evaluate");
        rejects(&format!("set A=x\n\"{PYEXE}\" serve\\server.p\"\"y %A:~0,1%"), "does not evaluate");
    }

    /// FakeFs that counts the stat / read calls.
    struct Counting(FakeFs, std::cell::Cell<usize>);

    impl BatFs for Counting {
        fn abspath(&self, p: &str) -> String {
            self.0.abspath(p)
        }
        fn isfile(&self, p: &str) -> bool {
            self.0.isfile(p)
        }
        fn drive_is_fixed(&self, l: char) -> bool {
            self.0.drive_is_fixed(l)
        }
        fn env_var(&self, k: &str) -> Option<String> {
            self.0.env_var(k)
        }
        fn which(&self, n: &str) -> Option<String> {
            self.0.which(n)
        }
        fn stat(&self, p: &str) -> Option<FileStat> {
            self.1.set(self.1.get() + 1);
            self.0.stat(p)
        }
        fn read_file(&self, p: &str, m: usize) -> Option<Vec<u8>> {
            self.1.set(self.1.get() + 1);
            self.0.read_file(p, m)
        }
    }

    #[test]
    fn check_bat_path_runs_before_any_read() {
        let mut big = world();
        big.stat.insert(normcase(&normpath(r"C:\Strata\big.bat")),
                        FileStat { regular: true, size: MAX_BAT_BYTES as u64 + 1, attributes: 0 });
        big.stat.insert(normcase(&normpath(r"C:\Strata\edge.bat")),
                        FileStat { regular: true, size: MAX_BAT_BYTES as u64, attributes: 0 });
        let fs = Counting(big, std::cell::Cell::new(0));
        assert_eq!(check_bat_path(r"C:\Strata\run.txt", false, &fs).unwrap_err().0, "Choose a .bat file");
        let e = check_bat_path(r"\\evil\share\run.bat", true, &fs).unwrap_err();
        assert_eq!(e.0, r"Launcher rejected (network (UNC) or device path): \\evil\share\run.bat");
        let e = check_bat_path(r"\\?\C:\Strata\run.bat", true, &fs).unwrap_err();
        assert!(e.0.starts_with("Launcher rejected"), "{e}");
        assert!(check_bat_path(r"E:\x\run.bat", true, &fs).unwrap_err().0.contains("not on a local fixed drive"));
        assert_eq!(fs.1.get(), 0, "nothing stat'ed or read for a refused path");
        let e = check_bat_path(r"C:\Strata\big.bat", false, &fs).unwrap_err();
        assert_eq!(e.0, "big.bat is too large to be a launcher");
        assert!(check_bat_path(r"C:\Strata\edge.bat", true, &fs).is_ok());
        assert!(check_bat_path(r"C:\Strata\RUN-X.CMD", true, &fs).is_ok());
        assert!(check_bat_path(r"\\evil\share\run.bat", false, &fs).is_ok(), "only safe mode vets the path");
        let raw = vec![b' '; MAX_BAT_BYTES + 1];
        assert!(bat_text_from_bytes(&raw, r"C:\x\run.bat", |_| None).unwrap_err().0.contains("too large"));
        assert_eq!(bat_text_from_bytes(b"\xef\xbb\xbfecho", r"C:\x\run.bat", |_| None).unwrap(), "echo");
    }
}

mod golden {
    use std::collections::HashMap;

    use serde_json::{Value, json};

    use crate::golden::load;
    use crate::ntpath::{splitdrive, splitext};

    use super::super::*;
    use super::testfs::FakeFs;

    fn info_json(i: &LauncherInfo, fs: &FakeFs) -> Value {
        json!({"bat_path": i.bat_path, "argv": i.argv, "cwd": i.cwd, "strata_dir": i.strata_dir, "port": i.port,
               "config_path": i.config_path, "model_name": i.model_name, "host": i.host, "exposed": i.exposed(),
               "endpoint_url": i.endpoint_url(), "bat_name": i.bat_name(), "summary": i.summary(),
               "missing": [missing_files(i, false, fs), missing_files(i, true, fs)]})
    }

    fn info_from(v: &Value) -> LauncherInfo {
        let s = |k: &str| v[k].as_str().unwrap().to_string();
        LauncherInfo {
            bat_path: s("bat_path"),
            argv: v["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect(),
            cwd: s("cwd"),
            strata_dir: s("strata_dir"),
            port: v["port"].as_u64().unwrap() as u16,
            config_path: v["config_path"].as_str().map(str::to_string),
            model_name: s("model_name"),
            host: v["host"].as_str().map(str::to_string),
        }
    }

    /// Windows' cp1252 as MultiByteToWideChar decodes it (what `mbcs` is on the PC the golden file came from).
    fn ansi_1252(raw: &[u8]) -> Option<String> {
        Some(raw.iter().map(|&b| match decode_cp1252(&[b]) {
            Some(s) => s.chars().next().unwrap(),
            None => b as char,
        }).collect())
    }

    #[test]
    fn parity_with_python() {
        let g = load("launcher_bat");
        let worlds: HashMap<String, FakeFs> = g["worlds"].as_object().unwrap().iter()
            .map(|(k, w)| (k.clone(), FakeFs::from_json(w))).collect();
        let main = &worlds["main"];
        let mut n = 0;
        for c in g["parse"].as_array().unwrap() {
            let fs = &worlds[c["world"].as_str().unwrap()];
            let got = match parse_bat_text(c["text"].as_str().unwrap(), c["bat"].as_str().unwrap(),
                                           c["safe"].as_bool().unwrap(), fs) {
                Ok(i) => json!({"ok": info_json(&i, fs)}),
                Err(e) => json!({"err": e.0}),
            };
            assert_eq!(got, c["out"], "parse {c}");
            n += 1;
        }
        assert!(n > 500, "{n} parse cases");
        for c in g["lines"].as_array().unwrap() {
            let s = c["s"].as_str().unwrap();
            let split = |k| -> Value { split_with_ops(s, k).into_iter().map(|(o, x)| json!([o, x])).collect() };
            let got = json!({"logical": logical_lines(s), "tokens": tokenize(s), "split": split(false),
                             "split_keep": split(true), "commands": split_commands(s)});
            assert_eq!(got, c["out"], "line {s:?}");
        }
        for c in g["expand"].as_array().unwrap() {
            let vars: HashMap<String, String> = c["vars"].as_object().unwrap().iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
            let got = expand_vars(c["s"].as_str().unwrap(), c["bat"].as_str().unwrap(), &vars,
                                  c["cwd"].as_str().unwrap(), main);
            assert_eq!(json!(got), c["out"], "expand {c}");
        }
        for c in g["paths"].as_array().unwrap() {
            let p = c["path"].as_str().unwrap();
            let got = json!([unsafe_path_reason(p, main), is_local_fixed_path(p, main), is_python(p),
                             crate::ntpath::join(r"C:\Base", p), splitext(p), splitdrive(p)]);
            assert_eq!(got, c["out"], "path {p:?}");
        }
        for c in g["hosts"].as_array().unwrap() {
            assert_eq!(json!(is_loopback_host(c["host"].as_str().unwrap())), c["out"], "host {c}");
        }
        for c in g["model_name"].as_array().unwrap() {
            let got = model_name_for(c["config"].as_str(), c["bat"].as_str().unwrap(), c["safe"].as_bool().unwrap(),
                                     main);
            assert_eq!(json!(got), c["out"], "model_name {c}");
        }
        for c in g["glue"].as_array().unwrap() {
            let info = info_from(&c["info"]);
            let cfg = c["cfg"].as_object().unwrap().clone();
            let mut applied = cfg.clone();
            apply_to_config(&mut applied, &info);
            let got = json!({"configured_bat": configured_bat(&cfg), "same_launch": same_launch(&cfg, &info),
                             "values": config_values(&info), "applied": applied,
                             "same_after": same_launch(&applied, &info)});
            assert_eq!(got, c["out"], "glue {c}");
        }
        if g["cp1252"].as_bool().unwrap() {
            for c in g["decode"].as_array().unwrap() {
                let raw: Vec<u8> = c["raw"].as_array().unwrap().iter().map(|b| b.as_u64().unwrap() as u8).collect();
                assert_eq!(json!(decode_bat_bytes(&raw, ansi_1252)), c["out"], "decode {raw:?}");
            }
        }
    }
}
