//! Golden parity with engines/strata.py and engines/llama_cpp.py (xtask/golden_engines.py), and build_apps with the
//! engine's own sweep rule.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::testhost::FakeHost;
use super::*;
use crate::detector::{GraphContext, ProcInfo, TREE_PROTECTED, build_apps, norm};
use crate::golden;

fn strs(v: &Value) -> Option<Vec<String>> {
    v.as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect())
}

fn host(g: &Value) -> FakeHost {
    FakeHost {
        cwd: g["cwd"].as_str().unwrap().into(),
        env: g["env"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().into())).collect(),
        files: strs(&g["files"]).unwrap().into_iter().collect(),
        dirs: strs(&g["dirs"]).unwrap().into_iter().collect(),
        links: Vec::new(),
        ..Default::default()
    }
}

fn opt_u(v: &Value) -> Option<u64> {
    v.as_u64()
}

#[test]
fn golden_engines() {
    let g = golden::load("engines");
    let h = host(&g);
    let (se, le) = (StrataEngine, LlamaCppEngine);
    let cmds: Vec<Option<Vec<String>>> = g["CMDS"].as_array().unwrap().iter().map(strs).collect();
    let exes: Vec<Option<String>> =
        g["EXES"].as_array().unwrap().iter().map(|v| v.as_str().map(String::from)).collect();
    let sdirs: Vec<String> = strs(&g["SDIRS"]).unwrap();
    let mut bad: Vec<String> = Vec::new();
    let mut n = 0usize;
    let mut chk = |ok: bool, what: String| {
        n += 1;
        if !ok && bad.len() < 30 {
            bad.push(what);
        }
    };

    for w in g["wide"].as_array().unwrap() {
        let d = w["d"].as_str().unwrap();
        chk(wide_dir(&h, d) == w["wide"].as_bool().unwrap(), format!("wide_dir {d:?}"));
        chk(dir_prefix(&h, d) == w["prefix"].as_str().unwrap(), format!("dir_prefix {d:?} {}", dir_prefix(&h, d)));
        let ip = strata::identity_prefix(&json!({"strata_dir": d}), &h);
        chk(ip == w["ident"].as_str().unwrap(), format!("identity_prefix {d:?} {ip}"));
    }
    for r in g["cmds"].as_array().unwrap() {
        let cmd = strs(&r["cmd"]);
        let c = cmd.as_deref();
        chk(strata::run_script_index(c.unwrap_or(&[])).map(|i| i as u64) == opt_u(&r["run_i"]), format!("run_i {c:?}"));
        // a number beyond i64 (Python keeps it) is i64::MAX here: present, never a port
        let ep = explicit_port(c.unwrap_or(&[]), "--port");
        let want = &r["explicit"];
        let same = match want.as_i64() {
            Some(v) => ep == Some(v),
            None if want.is_number() => ep == Some(i64::MAX),
            None => ep.is_none(),
        };
        chk(same, format!("explicit {c:?}"));
        let rest = c.unwrap_or(&[]).get(1..).unwrap_or(&[]);
        chk(llama_cpp::effective_port(rest).map(u64::from) == opt_u(&r["eff"]), format!("eff {c:?}"));
        chk(llama_cpp::has_model(rest) == r["has_model"].as_bool().unwrap(), format!("has_model {c:?}"));
        for (name, want) in r["strict"].as_object().unwrap() {
            let nm = (!name.is_empty()).then_some(name.as_str());
            chk(strata::is_strata_cmd(nm, c) == want.as_bool().unwrap(), format!("strict {nm:?} {c:?}"));
            let lw = r["llama"][name].as_bool().unwrap();
            chk(le.is_server_process(nm, c) == lw, format!("llama server {nm:?} {c:?}"));
        }
    }
    for r in g["procs"].as_array().unwrap() {
        let (c, e, s) = (&cmds[r["c"].as_u64().unwrap() as usize], &exes[r["e"].as_u64().unwrap() as usize],
                         &sdirs[r["s"].as_u64().unwrap() as usize]);
        let cfg = json!({"strata_dir": s});
        let got = se.protects_process(c.as_deref(), e.as_deref(), &cfg, &h);
        chk(got == r["protects"].as_bool().unwrap(), format!("strata protects {c:?} {e:?} {s:?} -> {got}"));
        let p =
            ProcFacts { pid: 7, name: Some("x.exe".into()), exe: e.clone(), cmdline: c.clone(), ..Default::default() };
        let got = se.owns_child(&p, &cfg, &h);
        chk(got == r["owns"].as_bool().unwrap(), format!("strata owns {e:?} {s:?} -> {got}"));
    }
    for r in g["claims"].as_array().unwrap() {
        let c = cmds[r["c"].as_u64().unwrap() as usize].clone().unwrap();
        let s = &sdirs[r["s"].as_u64().unwrap() as usize];
        let port = r["port"].as_u64().unwrap() as u16;
        let cfg = json!({"strata_dir": s});
        let want = r["strata"].as_bool().unwrap();
        chk(se.claims_port(&c, port, &cfg, &h) == want, format!("strata claims {c:?} {s:?} {port}"));
        chk(le.claims_port(&c, port, &cfg, &h) == r["llama"].as_bool().unwrap(), format!("llama claims {c:?} {port}"));
    }
    for r in g["verify"].as_array().unwrap() {
        let c = cmds[r["c"].as_u64().unwrap() as usize].clone();
        let s = &sdirs[r["s"].as_u64().unwrap() as usize];
        let p = ProcFacts {
            pid: 1, name: Some("python.exe".into()), exe: Some(strata::SERVER_MARK.into()), cmdline: c.clone(),
            cwd: r["cwd"].as_str().map(String::from), ..Default::default()
        };
        let got = se.verified_by_process(&p, &json!({"strata_dir": s}), &h);
        chk(got == r["v"].as_bool().unwrap(), format!("strata verified {c:?} {s:?} {:?} -> {got}", p.cwd));
    }
    let lcfgs = g["llama_cfgs"].as_array().unwrap();
    for r in g["llama"].as_array().unwrap() {
        let cfg = &lcfgs[r["cfg"].as_u64().unwrap() as usize];
        let (c, e) = (&cmds[r["c"].as_u64().unwrap() as usize], &exes[r["e"].as_u64().unwrap() as usize]);
        let p = ProcFacts {
            pid: 1, name: r["name"].as_str().map(String::from), exe: e.clone(), cmdline: c.clone(), ..Default::default()
        };
        chk(le.protects_process(c.as_deref(), e.as_deref(), cfg, &h) == r["p"].as_bool().unwrap(),
            format!("llama protects {cfg} {c:?} {e:?}"));
        let want = r["v"].as_bool().unwrap();
        chk(le.verified_by_process(&p, cfg, &h) == want, format!("llama verified {cfg} {c:?} {e:?}"));
        chk(le.owns_child(&p, cfg, &h) == r["o"].as_bool().unwrap(), format!("llama owns {cfg} {e:?}"));
    }
    for r in g["launcher"].as_array().unwrap() {
        let par = ProcFacts {
            pid: 50, name: r["pname"].as_str().map(String::from), cmdline: strs(&r["pcmd"]),
            exe: Some(r"C:\Windows\System32\cmd.exe".into()), cwd: r["cwd"].as_str().map(String::from),
            create_time: r["pct"].as_f64(), ..Default::default()
        };
        let root = ProcFacts { pid: 100, ppid: Some(50), create_time: Some(100.0), ..Default::default() };
        let cfg = json!({"strata_dir": r["sdir"], "launcher_bat": r["bat"]});
        let got = se.launcher_process(&root, &par, &cfg, &h);
        chk(got == r["launcher"].as_bool().unwrap(), format!("launcher {:?} {} -> {got}", par.cmdline, cfg));
    }
    for r in g["probe"].as_array().unwrap() {
        let reply = HttpReply {
            code: r["code"].as_u64().map(|c| c as u16),
            json: r["body"].clone(),
            headers: r["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                .collect(),
        };
        let http = |_: &str, _: &str, _: f64| reply.clone();
        for (eng, key) in [(&se as &dyn Engine, "strata"), (&le, "llama")] {
            let s = eng.probe(&http, 1.0);
            let got = json!([s.answered, s.is_engine, s.loaded, s.model]);
            chk(got == r[key], format!("probe {key} {} -> {got}", r["body"]));
        }
    }
    for r in g["plan"].as_array().unwrap() {
        let got = match se.plan_launch(&r["cfg"], &h) {
            Ok(p) => json!({"cmd": p.cmd, "cwd": p.cwd, "env": p.env.into_iter().collect::<HashMap<_, _>>()}),
            Err(LaunchError(e)) => json!({"error": e}),
        };
        chk(got == r["out"], format!("plan {} -> {got} (want {})", r["cfg"], r["out"]));
        chk(se.is_configured(&r["cfg"]) == r["configured"].as_bool().unwrap(), format!("configured {}", r["cfg"]));
    }
    for r in g["llama_plan"].as_array().unwrap() {
        let got = match le.plan_launch(&r["cfg"], &h) {
            Ok(p) => json!({"cmd": p.cmd, "cwd": p.cwd, "env": p.env.into_iter().collect::<HashMap<_, _>>()}),
            Err(LaunchError(e)) => json!({"error": e}),
        };
        chk(got == r["out"], format!("llama plan {} -> {got} (want {})", r["cfg"], r["out"]));
    }
    for r in g["labels"].as_array().unwrap() {
        let got = llama_cpp::model_label(r["id"].as_str().unwrap());
        chk(got == r["label"].as_str().unwrap(), format!("label {}", r["id"]));
    }
    for r in g["headers"].as_array().unwrap() {
        let got: HashMap<String, String> =
            le.request_headers(&lcfgs[r["cfg"].as_u64().unwrap() as usize]).into_iter().collect();
        chk(json!(got) == r["h"], format!("headers {}", r["cfg"]));
    }

    // build_apps with the engine's sweep rule
    for gr in g["graphs"].as_array().unwrap() {
        let c = &gr["ctx"];
        let procs: BTreeMap<u32, ProcInfo> = gr["procs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let pid = p["pid"].as_u64().unwrap() as u32;
                (pid, ProcInfo {
                    pid,
                    name: p["name"].as_str().unwrap().into(),
                    exe: p["exe"].as_str().map(String::from),
                    ppid: p["ppid"].as_u64().map(|x| x as u32),
                    create_time: p["ct"].as_f64(),
                    rss: p["rss"].as_u64().unwrap(),
                    cmdline: strs(&p["cmd"]),
                })
            })
            .collect();
        let foreign: HashSet<u32> =
            c["foreign"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
        let session_ok = move |pid: u32| !foreign.contains(&pid);
        let eng = get_engine(&json!({"backend": gr["engine"]}));
        let rule = sweep_rule(eng.as_ref(), &gr["cfg"], &h);
        let mut tree: HashSet<String> = TREE_PROTECTED.iter().map(|s| s.to_string()).collect();
        tree.extend(strs(&c["whitelist"]).unwrap().iter().map(|n| norm(n)));
        let ctx = GraphContext {
            self_pid: c["self"].as_u64().map(|x| x as u32),
            extra_hard_pids: c["extra"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect(),
            released: c["released"].as_array().unwrap().iter()
                .map(|v| (v[0].as_u64().unwrap() as u32, v[1].as_f64().unwrap())).collect(),
            tree_protected: tree,
            strata_dir: c["strata_dir"].as_str().unwrap().into(),
            system_root: c["system_root"].as_str().unwrap().into(),
            game_dirs: strs(&c["game_dirs"]).unwrap(),
            game_exclude: strs(&c["game_exclude"]).unwrap().iter().map(|n| norm(n)).collect(),
            windows: c["windows"].as_object().unwrap().iter()
                .map(|(k, v)| (k.parse().unwrap(), v.as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect()))
                .collect(),
            vram_mb: c["vram"]
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.parse().unwrap(), v.as_f64().unwrap())).collect()),
            vram_cap_mb: c["cap"].as_f64(),
            session_ok: &session_ok,
            engine_protects: Some(&rule),
            cwd: g["cwd"].as_str().unwrap().into(),
            ..Default::default()
        };
        let got: Vec<Value> = build_apps(&procs, &ctx)
            .iter()
            .map(|a| json!({"pid": a.pid, "member_pids": a.member_pids, "reason": a.reason}))
            .collect();
        chk(json!(got) == gr["apps"], format!("graph {} ({}) apps differ: {}", gr["id"], gr["engine"], json!(got)));
    }
    assert!(bad.is_empty(), "{} of {n} golden checks differ:\n{}", bad.len(), bad.join("\n"));
    assert!(n > 60_000, "{n}");
}
