//! strata_finder on temporary folders only (never a real-disk scan): fake Strata installs made here, the real
//! owner / permission check on them (this user made them), and a trust seam for another account's plant.

use super::*;
use std::path::{Path, PathBuf};

struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tmp(tag: &str) -> Tmp {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let p = std::env::temp_dir().join(format!("agentstart-strata-rs-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A base Python (python.exe + Lib) a fake venv's pyvenv.cfg names.
fn base_python(parent: &Path) -> PathBuf {
    let b = parent.join("BasePython");
    fs::create_dir_all(b.join("Lib")).unwrap();
    fs::write(b.join("python.exe"), "").unwrap();
    b
}

fn bat_text(sdir: &Path, n: &str) -> String {
    let d = s(sdir);
    format!("@echo off\r\ntitle Strata {n}\r\ncd /d \"{d}\"\r\n\"{d}\\.venv\\Scripts\\python.exe\" \"{d}\\serve\\server.py\" \
             \"--engine\" \"strata\" \"--config\" \"{d}\\strata-{n}.json\" \"--port\" \"8080\" \"--open\"\r\n\
             if errorlevel 1 pause\r\n")
}

/// The layout of tests/test_strata_finder.py make_strata.
fn make_strata(parent: &Path, name: &str, models: &[&str], home: &Path) -> PathBuf {
    let sdir = parent.join(name);
    fs::create_dir_all(sdir.join("serve")).unwrap();
    fs::create_dir_all(sdir.join(".venv").join("Scripts")).unwrap();
    fs::create_dir_all(sdir.join(".venv").join("Lib").join("site-packages")).unwrap();
    fs::write(sdir.join("serve").join("server.py"), "").unwrap();
    fs::write(sdir.join(".venv").join("Scripts").join("python.exe"), "").unwrap();
    fs::write(sdir.join(".venv").join("pyvenv.cfg"), format!("home = {}\n", s(home))).unwrap();
    for n in models {
        fs::write(sdir.join(format!("strata-{n}.json")), format!("{{\"model_name\": \"model-{n}\"}}")).unwrap();
        fs::write(sdir.join(format!("run-{n}.bat")), bat_text(&sdir, n)).unwrap();
    }
    fs::write(sdir.join("run-broken.bat"), "@echo off\r\necho nothing to see\r\npause\r\n").unwrap();
    fs::write(sdir.join("SETUP.bat"), "@echo off\r\n").unwrap();
    sdir
}

fn search(root: &Path, trust: Arc<TrustFn>) -> Search {
    Search { roots: Some(vec![s(root)]), managed: None, budget: Duration::from_secs(10), max_depth: DEFAULT_MAX_DEPTH,
             trust }
}

fn found_dirs(f: &[Found]) -> Vec<String> {
    f.iter().map(|x| ntpath::normcase(&x.strata_dir)).collect()
}

fn k(p: &Path) -> String {
    ntpath::normcase(&ntpath::normpath(&s(p)))
}

fn trusting() -> Arc<TrustFn> {
    Arc::new(|_: &str| None)
}

#[cfg(windows)]
#[test]
fn an_install_this_user_made_is_trusted_and_found() {
    let t = tmp("good");
    let home = base_python(&t.0);
    let good = make_strata(&t.0, "Good", &["a", "b"], &home);
    // the real owner / permission check: a temp folder made by this user
    assert_eq!(trust_problem(&s(&good)), None);
    assert_eq!(trust_problem(&s(&good.join("run-a.bat"))), None);
    let info = vet_launcher(&s(&good.join("run-a.bat"))).expect("vetted");
    assert_eq!(ntpath::normcase(&info.bat_path), k(&good.join("run-a.bat")));
    let found = find_strata(&Search { trust: Arc::new(trust_problem), ..search(&t.0, trusting()) },
                            &Arc::new(AtomicBool::new(false)));
    assert_eq!(found_dirs(&found), vec![k(&good)]);
    let names: Vec<String> = found[0].launchers.iter().map(|p| ntpath::basename(p)).collect();
    assert_eq!(names, ["run-a.bat", "run-b.bat"], "run-broken.bat and SETUP.bat are not launchers");
}

/// The real reader on a real permission list: C:\ lets signed-in users add folders (Python's docstring: a folder
/// made under a drive root is therefore never adopted). Read only.
#[cfg(windows)]
#[test]
fn a_drive_root_is_writable_by_others_and_refused() {
    let why = trust_problem("C:\\");
    assert!(why.as_deref().is_some_and(|w| w.contains("another account") || w.contains("owned by")), "{why:?}");
}

#[test]
fn decoys_are_not_found() {
    let t = tmp("decoys");
    let home = base_python(&t.0);
    // no serve\server.py
    let a = make_strata(&t.0, "NoServer", &["a"], &home);
    fs::remove_file(a.join("serve").join("server.py")).unwrap();
    // a launcher that starts another folder's server
    let other = make_strata(&t.0, "Real", &["a"], &home);
    let b = make_strata(&t.0, "Borrower", &[], &home);
    fs::write(b.join("run-x.bat"), bat_text(&other, "a")).unwrap();
    // the interpreter does not look like a Python install
    let c = make_strata(&t.0, "BarePython", &["a"], &home);
    fs::remove_file(c.join(".venv").join("pyvenv.cfg")).unwrap();
    // pyvenv.cfg names a base Python that does not exist
    let d = make_strata(&t.0, "NoHome", &["a"], &t.0.join("Nowhere"));
    assert!(vet_launcher_with(&s(&d.join("run-a.bat")), trusting().as_ref()).is_err_and(|e| e.contains("base Python")));
    // the config file is missing
    let e = make_strata(&t.0, "NoConfig", &["a"], &home);
    fs::remove_file(e.join("strata-a.json")).unwrap();
    let found = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(false)));
    assert_eq!(found_dirs(&found), vec![k(&other)], "only the real one");
    let py = s(&c.join(".venv").join("Scripts").join("python.exe"));
    assert!(python_install_problem(&py).is_some_and(|w| w.contains("does not look like a Python install")));
    fs::write(c.join(".venv").join("Scripts").join("python314.dll"), "").unwrap();
    assert_eq!(python_install_problem(&py), None, "python3*.dll beside it: a full install");
}

/// One file or folder another account owns, anywhere in what the launcher runs or reads: the install is not found.
#[test]
fn another_accounts_plant_is_refused() {
    let parts = ["run-a.bat", "", "serve", r"serve\server.py", r".venv\Scripts\python.exe", r".venv\Scripts", ".venv",
                 "strata-a.json", r".venv\pyvenv.cfg", r".venv\Lib\site-packages"];
    for part in parts {
        let t = tmp("plant");
        let home = base_python(&t.0);
        let sdir = make_strata(&t.0, "Part", &["a"], &home);
        let target = k(&if part.is_empty() { sdir.clone() } else { sdir.join(part) });
        let trust: Arc<TrustFn> = Arc::new(move |p: &str| {
            (ntpath::normcase(&ntpath::normpath(p)) == target).then(|| format!("owned by another account: {p}"))
        });
        let found = find_strata(&search(&t.0, trust.clone()), &Arc::new(AtomicBool::new(false)));
        assert!(found.is_empty(), "{part:?} owned by another account: {found:?}");
        let err = vet_launcher_with(&s(&sdir.join("run-a.bat")), trust.as_ref()).unwrap_err();
        assert!(err.contains("is not used automatically"), "{err}");
    }
    // the venv's base Python too (its python.exe and Lib run)
    for part in ["", "python.exe", "Lib"] {
        let t = tmp("plant-home");
        let home = base_python(&t.0);
        let sdir = make_strata(&t.0, "Part", &["a"], &home);
        let target = k(&if part.is_empty() { home.clone() } else { home.join(part) });
        let trust: Arc<TrustFn> =
            Arc::new(move |p: &str| (ntpath::normcase(&ntpath::normpath(p)) == target).then(|| "planted".into()));
        assert!(vet_launcher_with(&s(&sdir.join("run-a.bat")), trust.as_ref()).is_err(), "home {part:?}");
    }
}

#[test]
fn depth_is_bounded_and_a_found_install_is_not_entered() {
    let t = tmp("depth");
    let home = base_python(&t.0);
    let mut deep = t.0.join("d1");
    for i in 2..=5 {
        deep = deep.join(format!("d{i}"));
    }
    fs::create_dir_all(&deep).unwrap();
    let too_deep = make_strata(&deep, "TooDeep", &["a"], &home); // depth 6 below the root
    let shallow = make_strata(&t.0.join("d1").join("d2"), "Shallow", &["a"], &home); // depth 3
    let nested = make_strata(&shallow, "Nested", &["a"], &home);
    let found = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(false)));
    let dirs = found_dirs(&found);
    assert!(dirs.contains(&k(&shallow)), "{dirs:?}");
    assert!(!dirs.contains(&k(&too_deep)), "past max_depth");
    assert!(!dirs.contains(&k(&nested)), "a qualifying folder is not descended into");
}

#[test]
fn skip_names_and_a_stop_are_honoured() {
    let t = tmp("skip");
    let home = base_python(&t.0);
    let skipped = make_strata(&t.0.join("node_modules"), "InNodeModules", &["a"], &home);
    let found = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(false)));
    assert!(!found_dirs(&found).contains(&k(&skipped)));
    make_strata(&t.0, "Visible", &["a"], &home);
    let started = Instant::now();
    let found = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(true)));
    assert!(found.is_empty() && started.elapsed() < Duration::from_secs(2), "stopped: nothing, at once");
    let none = Search { roots: Some(vec![r"\\server\share".into(), String::new()]), ..search(&t.0, trusting()) };
    assert!(find_strata(&none, &Arc::new(AtomicBool::new(false))).is_empty(), "a network root is never walked");
}

#[test]
fn newest_first_and_the_best_launcher() {
    let t = tmp("sort");
    let home = base_python(&t.0);
    let old = make_strata(&t.0, "Old", &["a"], &home);
    std::thread::sleep(Duration::from_millis(50));
    let new = make_strata(&t.0, "New", &["b", "a"], &home);
    let found = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(false)));
    assert_eq!(found_dirs(&found), vec![k(&new), k(&old)]);
    std::thread::sleep(Duration::from_millis(50));
    fs::write(new.join("run-a.bat"), bat_text(&new, "a")).unwrap(); // touched last
    assert_eq!(ntpath::basename(&best_launcher(&found[0])), "run-a.bat");
}

#[cfg(windows)]
/// A junction at `link` (a new folder) pointing to the folder `target` (as model_files' tests make them).
fn junction(link: &Path, target: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    fs::create_dir(link).unwrap();
    let t: Vec<u16> = target.as_os_str().encode_wide().collect();
    let sub: Vec<u16> = r"\??\".encode_utf16().chain(t.iter().copied()).collect();
    let mut path = sub.clone();
    path.push(0);
    path.extend(&t);
    path.push(0);
    let mut buf: Vec<u8> = Vec::new();
    buf.extend(0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
    buf.extend((8 + path.len() as u16 * 2).to_le_bytes());
    buf.extend(0u16.to_le_bytes());
    buf.extend(0u16.to_le_bytes()); // substitute name: offset, length
    buf.extend((sub.len() as u16 * 2).to_le_bytes());
    buf.extend((sub.len() as u16 * 2 + 2).to_le_bytes()); // print name: offset, length
    buf.extend((t.len() as u16 * 2).to_le_bytes());
    for w in path {
        buf.extend(w.to_le_bytes());
    }
    let f = fs::OpenOptions::new().write(true).custom_flags(0x0200_0000 | 0x0020_0000).open(link).unwrap();
    // SAFETY: the handle belongs to `f`; buf is a complete REPARSE_DATA_BUFFER of the given length.
    unsafe {
        DeviceIoControl(HANDLE(f.as_raw_handle()), FSCTL_SET_REPARSE_POINT, Some(buf.as_ptr().cast()),
            buf.len() as u32, None, 0, None, None)
    }
    .unwrap();
}

#[cfg(windows)]
#[test]
fn links_are_never_followed() {
    let t = tmp("junc");
    let home = base_python(&t.0);
    let outside = tmp("junc-outside");
    let elsewhere = make_strata(&outside.0, "Elsewhere", &["a"], &home);
    // a launcher written with relative paths (cd /d "%~dp0"): reached through a link it would name the link's folder
    fs::write(elsewhere.join("run-rel.bat"), "@echo off\r\ncd /d \"%~dp0\"\r\n\".venv\\Scripts\\python.exe\" \
               serve\\server.py --config strata-a.json --port 8080\r\n").unwrap();
    assert!(vet_launcher_with(&s(&elsewhere.join("run-rel.bat")), trusting().as_ref()).is_ok(), "a usable launcher");
    fs::create_dir(t.0.join("Root")).unwrap();
    junction(&t.0.join("Root").join("Link"), &elsewhere);
    junction(&t.0.join("Root").join("LinkUp"), &outside.0);
    // an install whose serve\ is a junction to a real serve folder
    let linked = make_strata(&t.0.join("Root"), "LinkedServe", &["a"], &home);
    fs::remove_dir_all(linked.join("serve")).unwrap();
    junction(&linked.join("serve"), &elsewhere.join("serve"));
    let found = find_strata(&search(&t.0.join("Root"), trusting()), &Arc::new(AtomicBool::new(false)));
    assert!(found.is_empty(), "nothing through a junction: {found:?}");
}

/// A pyvenv.cfg that is a link (here a junction) is a problem, never silently passed over.
#[cfg(windows)]
#[test]
fn a_linked_pyvenv_cfg_is_refused() {
    let t = tmp("cfglink");
    let home = base_python(&t.0);
    let sdir = make_strata(&t.0, "CfgLink", &["a"], &home);
    let cfg = sdir.join(".venv").join("pyvenv.cfg");
    fs::remove_file(&cfg).unwrap();
    junction(&cfg, &home);
    fs::write(sdir.join(".venv").join("Scripts").join("python314.dll"), "").unwrap();
    let py = s(&sdir.join(".venv").join("Scripts").join("python.exe"));
    assert!(python_install_problem(&py).is_some_and(|w| w.contains("is a link")), "{:?}", python_install_problem(&py));
}

// ---------------------------------------------------------------- the layout of Strata's own installer
/// <home>\install\run-*.bat + its config, <home>\terminal\0.1.83\{serve, python} and, as the installer does it,
/// terminal\current: a junction to the version, through which the launcher names python.exe.
#[cfg(windows)]
fn make_managed(parent: &Path) -> PathBuf {
    let home = parent.join("Strata");
    let version = home.join("terminal").join("0.1.83");
    fs::create_dir_all(home.join("install")).unwrap();
    fs::create_dir_all(version.join("serve")).unwrap();
    fs::create_dir_all(version.join("python").join("Lib").join("site-packages")).unwrap();
    fs::create_dir_all(version.join("python").join("DLLs")).unwrap();
    fs::write(version.join("serve").join("server.py"), "").unwrap();
    fs::write(version.join("python").join("python.exe"), "").unwrap();
    fs::write(version.join("python").join("python312.dll"), "").unwrap();
    junction(&home.join("terminal").join("current"), &version);
    fs::write(home.join("install").join("strata-a.json"), "{\"model_name\": \"model-a\"}").unwrap();
    fs::write(home.join("install").join("run-a.bat"), managed_bat(&home, &version)).unwrap();
    home
}

/// The launcher text Strata 0.1.83 writes.
#[cfg(windows)]
fn managed_bat(home: &Path, version: &Path) -> String {
    let (h, v) = (s(home), s(version));
    format!("@echo off\r\ntitle Strata a\r\ncd /d \"{v}\"\r\n\"{h}\\terminal\\current\\python\\python.exe\" \
             \"{v}\\serve\\server.py\" \"--engine\" \"strata\" \"--config\" \"{h}\\install\\strata-a.json\" \"--port\" \
             \"8080\" \"--open\"\r\nif errorlevel 1 pause\r\n")
}

#[cfg(windows)]
fn managed_search(home: &Path, trust: Arc<TrustFn>) -> Vec<Found> {
    let s = Search { roots: Some(Vec::new()), managed: Some(s(home)), ..search(home, trust) };
    find_strata(&s, &Arc::new(AtomicBool::new(false)))
}

/// With the real owner / permission check, as the app runs it.
#[cfg(windows)]
#[test]
fn the_installers_own_layout_is_found() {
    let t = tmp("managed");
    let home = make_managed(&t.0);
    let found = managed_search(&home, Arc::new(trust_problem));
    assert_eq!(found_dirs(&found), vec![k(&home)]);
    assert_eq!(found[0].launchers.iter().map(|p| ntpath::normcase(p)).collect::<Vec<_>>(),
               vec![k(&home.join("install").join("run-a.bat"))]);
    let info = vet_launcher(&best_launcher(&found[0])).expect("vetted again before it is adopted");
    assert_eq!(ntpath::normcase(&info.strata_dir), k(&home.join("terminal").join("0.1.83")));
    // only the folder named is looked at: the walk itself still finds nothing in this layout
    let walked = find_strata(&search(&t.0, trusting()), &Arc::new(AtomicBool::new(false)));
    assert!(walked.is_empty(), "{walked:?}");
    assert!(Search::whole_pc().managed.is_some_and(|m| m.to_lowercase().ends_with(r"\appdata\local\strata")));
}

/// Another account's plant at any point of the layout, each also refused by the check right before adoption.
#[cfg(windows)]
#[test]
fn another_accounts_plant_in_the_installers_layout_is_refused() {
    let parts = ["", "install", r"install\run-a.bat", r"install\strata-a.json", "terminal", r"terminal\current",
                 r"terminal\current\python", r"terminal\current\python\python.exe", r"terminal\current\python\Lib",
                 r"terminal\current\python\Lib\site-packages", r"terminal\current\python\DLLs",
                 r"terminal\current\python\python312.dll",
                 r"terminal\0.1.83", r"terminal\0.1.83\serve", r"terminal\0.1.83\serve\server.py",
                 r"terminal\0.1.83\python", r"terminal\0.1.83\python\python.exe"];
    let t = tmp("managed-plant");
    let home = make_managed(&t.0);
    // the real folders behind the link are named as Windows spells them (a temp folder may have a short 8.3 name)
    let real_home = PathBuf::from(real_path(&s(&home)).unwrap());
    for part in parts {
        let at = |h: &Path| k(&if part.is_empty() { h.to_path_buf() } else { h.join(part) });
        let targets = [at(&home), at(&real_home)];
        let trust: Arc<TrustFn> = Arc::new(move |p: &str| {
            targets.contains(&ntpath::normcase(&ntpath::normpath(p))).then(|| "planted".to_string())
        });
        assert!(managed_search(&home, trust.clone()).is_empty(), "{part:?}");
        let bat = s(&home.join("install").join("run-a.bat"));
        assert!(vet_launcher_with(&bat, trust.as_ref()).is_err_and(|e| e.contains("planted")), "{part:?}");
    }
}

#[cfg(windows)]
#[test]
fn links_and_servers_outside_the_installers_folder_are_refused() {
    let t = tmp("managed-links");
    let outside = make_managed(&t.0.join("outside"));
    let none = |home: &Path, why: &str| {
        let found = managed_search(home, trusting());
        assert!(found.is_empty(), "{why}: {found:?}");
    };
    // terminal\current leads to another folder's Python
    let a = make_managed(&t.0.join("a"));
    fs::remove_dir(a.join("terminal").join("current")).unwrap();
    junction(&a.join("terminal").join("current"), &outside.join("terminal").join("0.1.83"));
    none(&a, "the interpreter behind the link is elsewhere");
    let err = vet_launcher_with(&s(&a.join("install").join("run-a.bat")), trusting().as_ref()).unwrap_err();
    assert!(err.contains("out of this Strata install"), "{err}");
    // the launcher runs another folder's server
    let b = make_managed(&t.0.join("b"));
    fs::write(b.join("install").join("run-a.bat"), managed_bat(&b, &outside.join("terminal").join("0.1.83"))).unwrap();
    none(&b, "another install's server");
    let theirs = managed_bat(&outside, &outside.join("terminal").join("0.1.83"));
    fs::write(b.join("install").join("run-a.bat"), theirs).unwrap();
    none(&b, "another install's server, Python and config");
    // install\, the version or the whole folder is a link, though it leads to the very files that belong there
    let moved_behind_link = |at: PathBuf, to: PathBuf| {
        fs::rename(&at, &to).unwrap();
        junction(&at, &to);
    };
    let c = make_managed(&t.0.join("c"));
    moved_behind_link(c.join("install"), c.join("real-install"));
    none(&c, "install is a link");
    let d = make_managed(&t.0.join("d"));
    moved_behind_link(d.join("terminal").join("0.1.83"), d.join("terminal").join("real"));
    none(&d, "the version is a link");
    let e = make_managed(&t.0.join("e"));
    moved_behind_link(e.clone(), t.0.join("e").join("real"));
    none(&e, "the whole folder is a link");
    none(&t.0.join("nowhere"), "not there");
    // a folder Python loads from, or one on the way to python.exe, is a link
    for (i, part) in ["python", r"python\Lib", r"python\Lib\site-packages", r"python\DLLs"].iter().enumerate() {
        let f = make_managed(&t.0.join(format!("f{i}")));
        moved_behind_link(f.join("terminal").join("0.1.83").join(part), f.join("moved"));
        none(&f, part);
    }
    // the server is in install\ itself, its serve\ a link
    let h = make_managed(&t.0.join("h"));
    junction(&h.join("install").join("serve"), &h.join("terminal").join("0.1.83").join("serve"));
    fs::write(h.join("install").join("run-a.bat"), managed_bat(&h, &h.join("install"))).unwrap();
    none(&h, "a server in install");
    // terminal\current reaches the version through another link
    let g = make_managed(&t.0.join("g"));
    fs::remove_dir(g.join("terminal").join("current")).unwrap();
    junction(&g.join("terminal").join("mid"), &g.join("terminal").join("0.1.83"));
    junction(&g.join("terminal").join("current"), &g.join("terminal").join("mid"));
    none(&g, "a link to a link");
    // ... or through a link above it, which leads to this very terminal\
    let i = make_managed(&t.0.join("i"));
    let (versions, link) = (i.join("terminal"), i.join("terminal").join("current"));
    fs::remove_dir(&link).unwrap();
    junction(&t.0.join("i").join("mid"), &versions);
    junction(&link, &t.0.join("i").join("mid").join("0.1.83"));
    none(&i, "a link above the version");
}

/// The model list tells by this that two launchers start the same Strata.
#[test]
fn a_folder_behind_a_link_is_the_same_place() {
    use crate::launchers::real_folder;
    let t = tmp("real-folder");
    let (version, link) = (t.0.join("0.1.83"), t.0.join("current"));
    fs::create_dir_all(version.join("serve")).unwrap();
    junction(&link, &version);
    let real = |p: &Path| real_folder(&p.to_string_lossy());
    assert_eq!(real(&link), real(&version));
    assert_eq!(real(&link.join("serve")), real(&version.join("serve")));
    assert!(real(&link).ends_with(r"\0.1.83") && !real(&link).starts_with(r"\\"), "{}", real(&link));
    let gone = t.0.join("gone").to_string_lossy().into_owned();
    assert_eq!(real_folder(&gone), gone);
    assert_eq!(real_folder(r"\\server\share\x"), r"\\server\share\x", "a network path is never touched");
}

/// terminal\current may lead to another version than the server's: that version's folders count as well.
#[cfg(windows)]
#[test]
fn the_version_behind_the_link_is_checked_too() {
    let t = tmp("managed-two");
    let home = make_managed(&t.0);
    let (versions, link) = (home.join("terminal"), home.join("terminal").join("current"));
    let newer = versions.join("0.1.84");
    fs::create_dir_all(&newer).unwrap();
    fs::rename(versions.join("0.1.83").join("python"), newer.join("python")).unwrap();
    fs::remove_dir(&link).unwrap();
    junction(&link, &newer);
    assert_eq!(managed_search(&home, trusting()).len(), 1, "found when all is well");
    for part in ["", "python", r"python\python.exe"] {
        let target = k(&if part.is_empty() { newer.clone() } else { newer.join(part) });
        let trust: Arc<TrustFn> =
            Arc::new(move |p: &str| (ntpath::normcase(&ntpath::normpath(p)) == target).then(|| "planted".into()));
        assert!(managed_search(&home, trust).is_empty(), "{part:?}");
    }
}

/// The check right before a launcher is adopted asks for the same shape as the search: here serve\ became a link in
/// between.
#[cfg(windows)]
#[test]
fn the_installers_layout_is_checked_again_before_adoption() {
    let t = tmp("managed-again");
    let home = make_managed(&t.0);
    let found = managed_search(&home, trusting());
    let bat = best_launcher(&found[0]);
    assert!(vet_launcher_with(&bat, trusting().as_ref()).is_ok());
    let serve = home.join("terminal").join("0.1.83").join("serve");
    fs::rename(&serve, t.0.join("elsewhere")).unwrap();
    junction(&serve, &t.0.join("elsewhere"));
    let err = vet_launcher_with(&bat, trusting().as_ref()).unwrap_err();
    assert!(err.contains("not a plain folder"), "{err}");
}

/// The link's own permission list counts, not only that of the folder it leads to.
#[cfg(windows)]
#[test]
fn a_link_others_may_change_is_refused() {
    let t = tmp("managed-acl");
    let home = make_managed(&t.0);
    let link = home.join("terminal").join("current");
    assert_eq!(trust_problem(&s(&link)), None);
    everyone_may_write(&link);
    assert_eq!(trust_problem(&s(&home.join("terminal").join("0.1.83"))), None, "the folder behind it is untouched");
    assert!(trust_problem(&s(&link)).is_some_and(|w| w.contains("another account")), "{:?}", trust_problem(&s(&link)));
    assert!(managed_search(&home, Arc::new(trust_problem)).is_empty());
}

/// Give signed-in users write access to the link itself (a test's own temporary junction), not to its target.
#[cfg(windows)]
fn everyone_may_write(link: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetKernelObjectSecurity};
    use windows::core::PCWSTR;
    let me = sec::current_user_sid().unwrap();
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{me})(A;;0x1301bf;;;AU)").encode_utf16().chain([0]).collect();
    const READ_CONTROL_AND_WRITE_DAC: u32 = 0x2_0000 | 0x4_0000;
    let f = fs::OpenOptions::new().access_mode(READ_CONTROL_AND_WRITE_DAC).custom_flags(0x0200_0000 | 0x0020_0000)
        .open(link).unwrap();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sddl is NUL-terminated; sd is allocated by the first call and freed after the second; `f` owns the handle
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .unwrap();
        let set = SetKernelObjectSecurity(HANDLE(f.as_raw_handle()), DACL_SECURITY_INFORMATION, sd);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        set.unwrap();
    }
}
