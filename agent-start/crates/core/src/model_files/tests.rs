//! The checks of tests/test_model_files.py on a fake file system (links, junctions, hard links and held files are
//! made up here; the real Windows side is tested in agent-start-system on a temporary folder).

use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
enum Node {
    File { size: u64, mtime: i128, attrs: u32, nlink: u32 },
    Dir,
    /// a symlink (file or folder) or a junction: realpath goes to the target
    Link { target: String, junction: bool },
}

/// Paths are stored as given (for their case) under normcase keys.
#[derive(Default)]
pub(crate) struct FakeFs {
    nodes: RefCell<BTreeMap<String, (String, Node)>>,
    pub(crate) removed: RefCell<Vec<String>>,
    pub(crate) remove_err: RefCell<Option<RemoveError>>,
    pub(crate) stat_err: RefCell<Option<(String, StatError)>>,
    pub(crate) id_override: RefCell<BTreeMap<String, (u64, u64)>>,
}

fn key(p: &str) -> String {
    ntpath::normcase(&ntpath::normpath(p))
}

impl FakeFs {
    pub(crate) fn new() -> Self {
        let fs = FakeFs::default();
        for d in [r"C:\", r"C:\Models", r"C:\Models\sub", r"C:\Other", r"D:\", r"D:\Models"] {
            fs.dir(d);
        }
        fs
    }
    pub(crate) fn dir(&self, p: &str) {
        self.nodes.borrow_mut().insert(key(p), (p.to_string(), Node::Dir));
    }
    pub(crate) fn file(&self, p: &str, size: u64) -> ModelFile {
        self.put(p, Node::File { size, mtime: 1_700_000_000_000_000_000 + size as i128, attrs: 0, nlink: 1 });
        let mtime_ns = 1_700_000_000_000_000_000 + size as i128;
        ModelFile { path: p.into(), name: ntpath::basename(p), size, mtime_ns }
    }
    fn put(&self, p: &str, n: Node) {
        self.nodes.borrow_mut().insert(key(p), (p.to_string(), n));
    }
    pub(crate) fn link(&self, p: &str, target: &str, junction: bool) {
        self.put(p, Node::Link { target: target.into(), junction });
    }
    /// `p` becomes another name of the file `of` (both with two hard links).
    pub(crate) fn hard_link(&self, p: &str, of: &str) {
        let node = self.nodes.borrow().get(&key(of)).map(|(_, n)| n.clone());
        if let Some(Node::File { size, mtime, attrs, .. }) = node {
            for (i, name) in [of, p].into_iter().enumerate() {
                self.put(name, Node::File { size, mtime, attrs, nlink: 2 });
                let id = self.file_id(of).unwrap_or_default();
                if i == 1 {
                    self.id_override.borrow_mut().insert(name.to_string(), id);
                }
            }
        }
    }
    pub(crate) fn read_only(&self, p: &str) {
        if let Some((_, Node::File { attrs, .. })) = self.nodes.borrow_mut().get_mut(&key(p)) {
            *attrs |= FILE_ATTRIBUTE_READONLY;
        }
    }
    pub(crate) fn exists(&self, p: &str) -> bool {
        self.nodes.borrow().contains_key(&key(p))
    }
    /// One step of realpath: resolve each component, following links (at most 16 deep).
    fn resolve(&self, p: &str, depth: u32) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let n = ntpath::normpath(p);
        let (drive, _root, rest) = ntpath::splitroot(&n);
        let mut cur = format!("{drive}\\");
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        for (i, part) in parts.iter().enumerate() {
            let next = ntpath::join(&cur, part);
            let node = self.nodes.borrow().get(&key(&next)).cloned();
            match node {
                Some((_, Node::Link { target, .. })) => {
                    let t = self.resolve(&target, depth + 1)?;
                    cur = t;
                }
                Some((stored, _)) => cur = stored,
                None => {
                    // a missing tail is kept as it is
                    let tail = parts[i..].join("\\");
                    return Some(ntpath::join(&cur, &tail));
                }
            }
        }
        Some(cur)
    }
}

impl ModelFs for FakeFs {
    fn list_dir(&self, folder: &str) -> Option<Vec<String>> {
        let k = key(folder);
        match self.nodes.borrow().get(&k) {
            Some((_, Node::Dir)) => {}
            _ => return None,
        }
        let prefix = format!("{}\\", k.trim_end_matches('\\'));
        Some(
            self.nodes
                .borrow()
                .iter()
                .filter(|(kk, _)| {
                    kk.starts_with(&prefix) && !kk[prefix.len()..].contains('\\') && kk.len() > prefix.len()
                })
                .map(|(_, (stored, _))| ntpath::basename(stored))
                .collect(),
        )
    }
    fn lstat(&self, path: &str) -> Result<Stat, StatError> {
        if let Some((p, e)) = self.stat_err.borrow().clone()
            && key(&p) == key(path)
        {
            return Err(e);
        }
        // the parent folders are walked (a link on the way is followed, as Windows does)
        let parent = self.resolve(&ntpath::dirname(path), 0).ok_or(StatError::NotFound)?;
        let k = key(&ntpath::join(&parent, &ntpath::basename(path)));
        match self.nodes.borrow().get(&k).map(|(_, n)| n.clone()) {
            None => Err(StatError::NotFound),
            Some(Node::Dir) => Ok(Stat { is_dir: true, nlink: 1, ..Stat::default() }),
            Some(Node::Link { junction, .. }) => Ok(Stat {
                is_symlink: !junction,
                attributes: FILE_ATTRIBUTE_REPARSE_POINT,
                nlink: 1,
                ..Stat::default()
            }),
            Some(Node::File { size, mtime, attrs, nlink }) => {
                Ok(Stat { is_file: true, attributes: attrs, size, mtime_ns: mtime, nlink, ..Stat::default() })
            }
        }
    }
    fn realpath(&self, path: &str) -> Option<String> {
        self.resolve(path, 0)
    }
    fn file_id(&self, path: &str) -> Option<(u64, u64)> {
        let r = self.resolve(path, 0)?;
        if !self.exists(&r) && !r.ends_with('\\') {
            return None;
        }
        if let Some(id) = self.id_override.borrow().get(path) {
            return Some(*id);
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        key(&r).hash(&mut h);
        Some((u64::from(r.as_bytes()[0]), h.finish()))
    }
    fn remove(&self, c: &Checked) -> Result<(), RemoveError> {
        let path = c.path.as_str();
        self.removed.borrow_mut().push(path.to_string());
        if let Some(e) = self.remove_err.borrow().clone() {
            return Err(e);
        }
        self.nodes.borrow_mut().remove(&key(path));
        Ok(())
    }
}

fn none() -> BTreeSet<String> {
    BTreeSet::new()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A refusal of `kind`, with no removal and the file still there.
fn refused(fs: &FakeFs, file: &ModelFile, folder: &str, serving: &BTreeSet<String>, kind: Kind) {
    let before = fs.removed.borrow().len();
    let got = delete(file, folder, serving, fs);
    let err = got.expect_err(&format!("{file:?} must be refused as {kind:?}"));
    assert_eq!(err.kind, kind, "{file:?}: {}", err.message);
    assert_eq!(fs.removed.borrow().len(), before, "{kind:?}: remove was not called");
    assert!(!err.message.contains('\\'), "one plain sentence that names the file, no path: {}", err.message);
    assert!(err.message.contains(&label(file)) || label(file) == "This file", "{}", err.message);
}

#[test]
fn list_folder_lists_only_direct_plain_gguf_files() {
    let fs = FakeFs::new();
    fs.file(r"C:\Models\b.gguf", 30);
    fs.file(r"C:\Models\A.GGUF", 10);
    fs.file(r"C:\Models\c.gguf", 20);
    fs.file(r"C:\Models\notes.txt", 5);
    fs.file(r"C:\Models\x.gguf.part", 5);
    fs.file(r"C:\Models\sub\deep.gguf", 5);
    fs.dir(r"C:\Models\dir.gguf");
    fs.file(r"C:\Other\target.gguf", 7);
    fs.link(r"C:\Models\sym.gguf", r"C:\Other\target.gguf", false);
    fs.link(r"C:\Models\junc.gguf", r"C:\Other", true);
    let got = list_folder(r"C:\Models", &fs);
    let names: Vec<&str> = got.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["A.GGUF", "b.gguf", "c.gguf"], "only the direct regular .gguf files, any case, by name");
    assert_eq!(got.iter().map(|m| m.size).collect::<Vec<_>>(), [10, 30, 20]);
    assert!(got.iter().all(|m| m.path == ntpath::join(r"C:\Models", &m.name)), "paths: the real folder + name");
    assert!(list_folder(r"C:\no-such-folder", &fs).is_empty());
    assert!(list_folder(r"C:\Models\notes.txt", &fs).is_empty(), "a file as the folder");
    assert!(list_folder("", &fs).is_empty() && list_folder(r"Models", &fs).is_empty(), "empty or relative folder");
    assert_eq!(list_folder("c:/MODELS", &fs).len(), 3, "forward slashes and other case list the same files");
    fs.link(r"C:\ModelsJ", r"C:\Models", true);
    let via = list_folder(r"C:\ModelsJ", &fs);
    assert!(via.len() == 3 && via.iter().all(|m| m.path.starts_with(r"C:\Models\")),
        "a folder reached through a junction lists paths under the real folder");
}

#[test]
fn refusals_not_gguf_and_outside() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\model.gguf", 100);
    let txt = fs.file(r"C:\Models\notes.txt", 5);
    refused(&fs, &txt, r"C:\Models", &none(), Kind::NotGguf);
    let renamed = ModelFile { name: "other.gguf".into(), ..m.clone() };
    refused(&fs, &renamed, r"C:\Models", &none(), Kind::NotGguf); // the name shown is not the file that would go
    let stream = ModelFile { name: "model.gguf:x".into(), path: r"C:\Models\model.gguf:x".into(), ..m.clone() };
    refused(&fs, &stream, r"C:\Models", &none(), Kind::NotGguf);

    let deep = fs.file(r"C:\Models\sub\deep.gguf", 5);
    refused(&fs, &deep, r"C:\Models", &none(), Kind::Outside);
    let dotted = ModelFile { path: r"C:\Models\sub\..\model.gguf".into(), ..m.clone() };
    refused(&fs, &dotted, r"C:\Models", &none(), Kind::Outside);
    let device = ModelFile { path: r"\\?\C:\Models\model.gguf".into(), ..m.clone() };
    refused(&fs, &device, r"C:\Models", &none(), Kind::Outside);
    let other = fs.file(r"D:\Models\model.gguf", 100);
    refused(&fs, &other, r"C:\Models", &none(), Kind::Outside);
    refused(&fs, &m, r"Models", &none(), Kind::Outside); // a relative folder
    refused(&fs, &m, "", &none(), Kind::Outside);
    let rel = ModelFile { path: r"model.gguf".into(), ..m.clone() };
    refused(&fs, &rel, r"C:\Models", &none(), Kind::Outside);
    assert!(fs.exists(r"C:\Models\model.gguf"));
}

#[test]
fn refusals_missing_link_changed_read_only() {
    let fs = FakeFs::new();
    let gone = ModelFile { path: r"C:\Models\gone.gguf".into(), name: "gone.gguf".into(), size: 1, mtime_ns: 1 };
    refused(&fs, &gone, r"C:\Models", &none(), Kind::Missing);

    let t = fs.file(r"C:\Other\target.gguf", 7);
    fs.link(r"C:\Models\sym.gguf", r"C:\Other\target.gguf", false);
    fs.link(r"C:\Models\junc.gguf", r"C:\Other", true);
    for n in ["sym.gguf", "junc.gguf"] {
        let f = ModelFile { path: format!(r"C:\Models\{n}"), name: n.into(), ..t.clone() };
        refused(&fs, &f, r"C:\Models", &none(), Kind::Link);
    }
    assert!(fs.exists(r"C:\Other\target.gguf"), "a link's target is never touched");

    let m = fs.file(r"C:\Models\model.gguf", 100);
    fs.put(r"C:\Models\model.gguf", Node::File { size: 101, mtime: m.mtime_ns, attrs: 0, nlink: 1 });
    refused(&fs, &m, r"C:\Models", &none(), Kind::Changed);
    fs.put(r"C:\Models\model.gguf", Node::File { size: 100, mtime: m.mtime_ns + 1, attrs: 0, nlink: 1 });
    refused(&fs, &m, r"C:\Models", &none(), Kind::Changed);

    let ro = fs.file(r"C:\Models\ro.gguf", 55);
    fs.put(r"C:\Models\ro.gguf", Node::File { size: 55, mtime: ro.mtime_ns, attrs: FILE_ATTRIBUTE_READONLY, nlink: 1 });
    refused(&fs, &ro, r"C:\Models", &none(), Kind::ReadOnly);

    let odd = fs.file(r"C:\Models\odd.gguf", 9);
    *fs.stat_err.borrow_mut() = Some((odd.path.clone(), StatError::Other("Access is denied".into())));
    refused(&fs, &odd, r"C:\Models", &none(), Kind::Failed);
}

#[test]
fn refusal_when_the_folder_is_a_link_to_elsewhere_and_the_file_path_goes_through_it() {
    // the file's folder resolves to the models folder through a junction: its realpath is not its own path
    let fs = FakeFs::new();
    fs.link(r"C:\Other\toModels", r"C:\Models", true);
    let m = fs.file(r"C:\Models\model.gguf", 100);
    let via = ModelFile { path: r"C:\Other\toModels\model.gguf".into(), ..m.clone() };
    refused(&fs, &via, r"C:\Models", &none(), Kind::Link);
    // a models folder reached through a junction: its listed file (under the real folder) is deleted
    fs.link(r"C:\ModelsJ", r"C:\Models", true);
    let listed = list_folder(r"C:\ModelsJ", &fs);
    assert_eq!(delete(&listed[0], r"C:\ModelsJ", &none(), &fs), Ok(100));
}

#[test]
fn refusal_serving() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\Busy-Model.gguf", 100);
    let free = fs.file(r"C:\Models\Free-Model.gguf", 10);
    refused(&fs, &m, r"C:\Models", &set(&["c:/models/BUSY-MODEL.gguf"]), Kind::Serving);
    refused(&fs, &m, r"C:\Models", &set(&[ANY_FILE]), Kind::Serving);
    refused(&fs, &m, r"C:\Models", &set(&[r"C:\Models\"]), Kind::Serving);
    let s = set(&[r"C:\Models\Busy-Model.gguf", r"C:\Other\"]);
    assert_eq!(delete(&free, r"C:\Models", &s, &fs), Ok(10), "a --models-dir server on ANOTHER folder does not block");
    assert_eq!(fs.removed.borrow().as_slice(), std::slice::from_ref(&free.path));
    let keys = set(&[r"c:\models\sub\"]);
    assert!(!is_served(r"C:\Models\x.gguf", &keys, &fs) && is_served(r"C:\Models\sub\x.gguf", &keys, &fs),
        "a folder entry covers its own files, not its parent's");
    let keys = set(&[r"c:\models\a\"]);
    assert!(!is_served(r"C:\Models\ab\x.gguf", &keys, &fs), "nor a sibling folder whose name starts the same");
}

#[test]
fn refusals_in_use_and_failed() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\held.gguf", 333);
    *fs.remove_err.borrow_mut() = Some(RemoveError::InUse);
    let e = delete(&m, r"C:\Models", &none(), &fs).unwrap_err();
    assert_eq!(e.kind, Kind::InUse);
    *fs.remove_err.borrow_mut() = Some(RemoveError::Other("The disk is on fire".into()));
    let e = delete(&m, r"C:\Models", &none(), &fs).unwrap_err();
    assert!(e.kind == Kind::Failed && e.message.contains("The disk is on fire"), "{e:?}");
    assert!(fs.exists(&m.path), "the held file survived");
}

#[test]
fn success_removes_exactly_the_file_and_reports_its_size() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\model.gguf", 4096);
    fs.file(r"C:\Models\keep-1.gguf", 1);
    fs.file(r"C:\Models\keep-2.GGUF", 2);
    assert_eq!(delete(&m, r"C:\Models", &none(), &fs), Ok(4096));
    assert_eq!(fs.removed.borrow().as_slice(), std::slice::from_ref(&m.path), "one call, with exactly the file's path");
    assert!(!fs.exists(&m.path));
    let left: Vec<String> = list_folder(r"C:\Models", &fs).into_iter().map(|m| m.name).collect();
    assert_eq!(left, ["keep-1.gguf", "keep-2.GGUF"], "every other file untouched");
    let q = fs.file(r"C:\Models\q.gguf", 10);
    assert_eq!(delete(&q, "c:/MODELS", &none(), &fs), Ok(10), "the folder in other case with forward slashes");
    let t = fs.file(r"C:\Models\T.gguf", 12);
    let lower = ModelFile { path: t.path.to_lowercase(), name: "t.gguf".into(), ..t.clone() };
    assert_eq!(delete(&lower, r"C:\Models", &none(), &fs), Ok(12), "a path in other letter case is the same file");
    assert_eq!(fs.removed.borrow().last().unwrap(), &t.path.to_lowercase());
}

#[test]
fn hard_link_frees_nothing() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\h.gguf", 64);
    fs.put(r"C:\Models\h.gguf", Node::File { size: 64, mtime: m.mtime_ns, attrs: 0, nlink: 3 });
    assert_eq!(delete(&m, r"C:\Models", &none(), &fs), Ok(0), "deleting one name of a hard link: 0 bytes freed");
    assert!(!fs.exists(&m.path));
}

#[test]
fn every_kind_has_its_sentence() {
    for k in Kind::ALL {
        let m = k.message("x.gguf", "why");
        assert!(m.starts_with("x.gguf ") && m.ends_with('.'), "{k:?}: {m}");
    }
    let name = "a\u{202E}fuggg.exe\n\u{E0041}\u{E000}.gguf".into();
    let bidi = ModelFile { path: r"C:\Models\a.gguf".into(), name, size: 1, mtime_ns: 1 };
    assert_eq!(label(&bidi), "afuggg.exe.gguf", "controls and bidi overrides are not shown");
    let empty = ModelFile { path: String::new(), name: String::new(), size: 0, mtime_ns: 0 };
    assert_eq!(label(&empty), "This file");
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn server(cmd: &[&str], env: Option<&[(&str, &str)]>, cwd: Option<&str>) -> ServerProc {
    ServerProc {
        name: "llama-server.exe".into(),
        cmdline: Some(argv(cmd)),
        env: env.map(|e| e.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
        cwd: cwd.map(str::to_string),
    }
}

#[test]
fn serving_paths_reads_the_command_line_and_environment() {
    let fs = FakeFs::new();
    let procs = vec![
        server(&["llama-server.exe", "-m", r"C:\S\a.gguf", "--mmproj", r#""C:\S\p.gguf""#,
            "--model-draft=C:\\S\\d.gguf",
            "--lora", r"C:\S\l.gguf", "-c", "4096", "rel.gguf"], Some(&[]), Some(r"C:\Work")),
        ServerProc {
            name: "notepad.exe".into(),
            cmdline: Some(argv(&["notepad.exe", r"C:\S\x.gguf"])),
            ..ServerProc::default()
        },
        server(&["llama-server.exe"], Some(&[("llama_arg_model", r"C:\S\env.gguf"), ("LLAMA_ARG_MMPROJ", "e2.gguf"),
            ("LLAMA_ARG_MODELS_DIR", r"C:\Dir"), ("LLAMA_ARG_HF_REPO", "")]), Some(r"C:\Cwd")),
        server(&["llama-server.exe", "--models-dir", r"C:\Dir2", "--models-dir=C:\\Dir3\\"], None, None),
    ];
    let got = serving_paths(&procs, &fs);
    let want = set(&[r"c:\s\a.gguf", r"c:\s\p.gguf", r"c:\s\d.gguf", r"c:\s\l.gguf", r"c:\work\rel.gguf",
        r"c:\s\env.gguf", r"c:\cwd\e2.gguf", r"c:\dir\", r"c:\dir2\", r"c:\dir3\"]);
    assert_eq!(got, want);
    assert!(!got.contains(ANY_FILE), "no '*' without a fetching option (an empty LLAMA_ARG_HF_REPO fetches nothing)");
    for cmd in [vec!["llama-server.exe", "-hf", "org/m"], vec!["llama-server.exe", "-hff", "x.gguf"],
                vec!["llama-server.exe", "--hf-repo=org/m"], vec!["llama-server.exe", "-mu", "https://x/y.gguf"],
                vec!["llama-server.exe", "--docker-repo", "ai/x"]] {
        assert!(serving_paths(&[server(&cmd, None, None)], &fs).contains(ANY_FILE), "{cmd:?}: every file in use");
    }
    for env in [[("LLAMA_ARG_HF_REPO", "org/m")], [("LLAMA_ARG_HFD_REPO", "org/d")], [("LLAMA_ARG_MODEL_URL", "u")]] {
        assert!(serving_paths(&[server(&["llama-server.exe"], Some(&env), None)], &fs).contains(ANY_FILE), "{env:?}");
    }
    assert!(serving_paths(&[], &fs).is_empty());
    // a link in the served path is resolved
    fs.link(r"C:\Lnk", r"C:\Models", true);
    let got = serving_paths(&[server(&["llama-server.exe", "-m", r"C:\Lnk\m.gguf"], None, None)], &fs);
    assert_eq!(got, set(&[r"c:\models\m.gguf"]));
}

#[test]
fn scan_args_rules() {
    let (f, d, x) = scan_args(&argv(&["s", "-m"]));
    assert!(f.is_empty() && d.is_empty() && !x, "a flag without its value");
    let (f, _, _) = scan_args(&argv(&["s", "--port=8080", "--x=a.GGUF", "-z=b.txt", "  c.gguf  "]));
    assert_eq!(f, ["a.GGUF", "c.gguf"]);
    let (_, _, x) = scan_args(&argv(&["s", "-hfX"]));
    assert!(!x, "-hf followed by a capital is not a fetch flag");
}

#[test]
fn refusals_only_one_check_catches() {
    let fs = FakeFs::new();
    // an NTFS stream: "a:b.gguf" would be stream b.gguf of file a - only the colon rule stops it
    let s = fs.file(r"C:\Models\a:b.gguf", 3);
    refused(&fs, &s, r"C:\Models", &none(), Kind::NotGguf);
    // a folder named like a model: its realpath is itself, only the plain-file rule stops it
    fs.dir(r"C:\Models\dir.gguf");
    let d = ModelFile { path: r"C:\Models\dir.gguf".into(), name: "dir.gguf".into(), size: 0, mtime_ns: 0 };
    refused(&fs, &d, r"C:\Models", &none(), Kind::Link);
    // a cloud placeholder (a file with a reparse point that is no link): its realpath is itself too
    let c = fs.file(r"C:\Models\cloud.gguf", 8);
    fs.put(r"C:\Models\cloud.gguf",
        Node::File { size: 8, mtime: c.mtime_ns, attrs: FILE_ATTRIBUTE_REPARSE_POINT, nlink: 1 });
    refused(&fs, &c, r"C:\Models", &none(), Kind::Link);
    assert!(list_folder(r"C:\Models", &fs).is_empty(), "neither is listed");
}

#[test]
fn folder_identity_and_unknown_server_facts() {
    let fs = FakeFs::new();
    let m = fs.file(r"C:\Models\model.gguf", 100);
    // same text after normcase, another folder on disk (as U+212A vs 'k'): refused by the file id
    fs.id_override.borrow_mut().insert(r"C:\MODELS".into(), (1, 1)); // the folder as the user gave it
    refused(&fs, &m, r"C:\MODELS", &none(), Kind::Outside);
    fs.id_override.borrow_mut().clear();
    assert_eq!(delete(&m, r"C:\Models", &none(), &fs), Ok(100));
    // a relative model path without the server's working folder, or no model on the command line with an
    // unreadable environment: every file counts as in use
    for p in [server(&["llama-server.exe", "-m", "nocwd.gguf"], Some(&[]), None),
              server(&["llama-server.exe", "--models-dir", "rel"], Some(&[]), None),
              server(&["llama-server.exe", "--port", "8080"], None, Some(r"C:\W")),
              ServerProc { name: "LLAMA-SERVER.EXE".into(), cmdline: None, env: None, cwd: None }] {
        assert!(serving_paths(std::slice::from_ref(&p), &fs).contains(ANY_FILE), "{p:?}");
    }
    let known = server(&["llama-server.exe", "--port", "8080"], Some(&[]), None);
    assert!(serving_paths(&[known], &fs).is_empty(), "an environment that was read and names nothing: nothing");
}

const PACK: &str = r"D:\Models\Nano.basalt";

fn proc(name: &str, cmd: Option<&[&str]>) -> ServerProc {
    ServerProc { name: name.into(), cmdline: cmd.map(argv), env: None, cwd: None }
}

#[test]
fn pack_listing_and_kinds_stay_apart() {
    let fs = FakeFs::new();
    let pack = fs.file(PACK, 900);
    let gguf = fs.file(r"D:\Models\a.gguf", 10);
    fs.file(r"D:\Models\.basalt", 1);
    fs.file(r"D:\Models\quality.json", 2);
    fs.link(r"D:\Models\link.basalt", r"C:\Other", false);
    assert_eq!(list_family(Family::BasaltPack, r"D:\Models", &fs), vec![pack.clone()]);
    assert_eq!(list_folder(r"D:\Models", &fs), vec![gguf.clone()], "the .gguf list is as before");
    // each delete takes its own kind only
    assert_eq!(delete(&pack, r"D:\Models", &none(), &fs).unwrap_err().kind, Kind::NotGguf);
    assert_eq!(delete_pack(&gguf, r"D:\Models", &none(), &none(), &fs).unwrap_err().kind, Kind::NotPack);
    assert!(fs.removed.borrow().is_empty());
    assert_eq!(delete_pack(&pack, r"D:\Models", &none(), &none(), &fs), Ok(900));
    assert_eq!(*fs.removed.borrow(), vec![PACK.to_string()], "exactly that one file");
}

#[test]
fn a_pack_in_use_selected_or_elsewhere_is_never_deleted() {
    let fs = FakeFs::new();
    let pack = fs.file(PACK, 900);
    let kind = |folder: &str, serving: &BTreeSet<String>, selected: &BTreeSet<String>| {
        delete_pack(&pack, folder, serving, selected, &fs).unwrap_err().kind
    };
    assert_eq!(kind(r"D:\Models", &set(&[PACK]), &none()), Kind::Serving);
    assert_eq!(kind(r"D:\Models", &set(&[ANY_FILE]), &none()), Kind::Serving);
    assert_eq!(kind(r"D:\Models", &none(), &set(&[r"d:/models/NANO.basalt"])), Kind::Selected);
    assert_eq!(kind(r"C:\Models", &none(), &none()), Kind::Outside);
    let changed = ModelFile { size: 901, ..pack.clone() };
    assert_eq!(delete_pack(&changed, r"D:\Models", &none(), &none(), &fs).unwrap_err().kind, Kind::Changed);
    assert!(fs.removed.borrow().is_empty());
}

#[test]
fn pack_serving_reads_every_basalt_and_its_python_server() {
    let fs = FakeFs::new();
    fs.file(PACK, 900);
    let of = |p: ServerProc| pack_serving(&[p], &fs);
    let nano = set(&[&ntpath::normcase(PACK)]);
    let any = set(&[ANY_FILE]);
    assert_eq!(of(proc("basalt.exe", Some(&["basalt.exe", "serve", PACK, "--port", "8090"]))), nano);
    assert_eq!(of(proc("Basalt-cuda.exe", Some(&["x", "--serve", "--model", PACK]))), nano);
    assert_eq!(of(proc("basalt.exe", Some(&["x", &format!("--model={PACK}")]))), nano);
    assert_eq!(of(proc("python.exe", Some(&["python.exe", "-m", "serve.server", "--model", PACK]))), nano);
    // not known which pack: every pack counts as in use
    assert_eq!(of(proc("basalt.exe", None)), any);
    assert_eq!(of(proc("basalt.exe", Some(&["basalt.exe", "serve"]))), any);
    assert_eq!(of(proc("basalt.exe", Some(&["basalt.exe", "serve", r"models\Nano.basalt"]))), any);
    assert_eq!(of(proc("python.exe", Some(&["python.exe", "-m", "serve.server"]))), any);
    // not a Basalt
    assert_eq!(of(proc("python.exe", Some(&["python.exe", "train.py"]))), none());
    assert_eq!(of(proc("python.exe", None)), none());
    assert_eq!(of(proc("llama-server.exe", Some(&["llama-server.exe", "-m", "a.gguf"]))), none());
}
