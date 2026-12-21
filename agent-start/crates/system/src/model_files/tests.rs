//! The real-disk checks of tests/test_model_files.py, in a temporary folder made here (never the user's models
//! folder). Links need Developer Mode or admin rights; without them those checks are skipped with a note.

use super::*;
use agent_start_core::model_files::{Kind, ModelFile, delete, list_folder, serving_paths};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("agentstart-mf-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("Models").join("sub")).unwrap();
        Tmp(p)
    }
    fn models(&self) -> String {
        realpath(&self.0.join("Models").to_string_lossy()).unwrap()
    }
    fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.0.join(rel);
        fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        // our own temp tree: clear read-only marks first so it can go
        for e in fs::read_dir(self.0.join("Models")).into_iter().flatten().flatten() {
            if let Ok(m) = e.metadata() {
                let mut p = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = fs::set_permissions(e.path(), p);
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pick(folder: &str, name: &str) -> ModelFile {
    list_folder(folder, &WinModelFs).into_iter().find(|m| m.name == name).unwrap_or_else(|| panic!("{name} listed"))
}

fn none() -> BTreeSet<String> {
    BTreeSet::new()
}

fn kind(r: Result<u64, agent_start_core::model_files::ModelFileError>) -> Option<Kind> {
    r.err().map(|e| e.kind)
}

#[test]
fn lists_and_deletes_on_the_real_disk() {
    let t = Tmp::new("real");
    let m = t.models();
    t.write("Models/b.gguf", &[b'b'; 30]);
    t.write("Models/A.GGUF", &[b'a'; 10]);
    t.write("Models/notes.txt", b"x");
    t.write("Models/sub/deep.gguf", b"x");
    fs::create_dir(t.0.join("Models").join("dir.gguf")).unwrap();
    let got = list_folder(&m, &WinModelFs);
    assert_eq!(got.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["A.GGUF", "b.gguf"]);
    assert_eq!(got.iter().map(|f| f.size).collect::<Vec<_>>(), [10, 30]);
    assert!(got[0].mtime_ns > 1_600_000_000_000_000_000, "mtime in ns since 1970: {}", got[0].mtime_ns);

    let b = pick(&m, "b.gguf");
    assert_eq!(delete(&b, &m.replace('\\', "/").to_uppercase(), &none(), &WinModelFs), Ok(30),
        "the folder spelled in other case with forward slashes still matches");
    assert!(!Path::new(&b.path).exists());
    assert!(t.0.join("Models").join("A.GGUF").exists() && t.0.join("Models").join("notes.txt").exists());
    assert_eq!(kind(delete(&b, &m, &none(), &WinModelFs)), Some(Kind::Missing), "deleted already: missing");
}

#[test]
fn changed_read_only_in_use_and_hard_links() {
    let t = Tmp::new("checks");
    let m = t.models();
    let p = t.write("Models/c.gguf", &[b'c'; 100]);
    let c = pick(&m, "c.gguf");
    fs::write(&p, [b'c'; 101]).unwrap();
    assert_eq!(kind(delete(&c, &m, &none(), &WinModelFs)), Some(Kind::Changed));
    assert!(p.exists());

    let ro = t.write("Models/ro.gguf", &[b'r'; 55]);
    let mut perm = fs::metadata(&ro).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&ro, perm).unwrap();
    assert_eq!(kind(delete(&pick(&m, "ro.gguf"), &m, &none(), &WinModelFs)), Some(Kind::ReadOnly));
    assert_eq!(fs::read(&ro).unwrap(), [b'r'; 55], "the read-only file survived with its bytes");

    let held = t.write("Models/held.gguf", &[b'l'; 333]);
    let hf = pick(&m, "held.gguf");
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _h = fs::OpenOptions::new().read(true).share_mode(0).open(&held).unwrap();
        assert_eq!(kind(delete(&hf, &m, &none(), &WinModelFs)), Some(Kind::InUse), "held by a program: in use");
    }
    assert_eq!(fs::read(&held).unwrap(), [b'l'; 333]);

    let h = t.write("Models/h.gguf", &[b'h'; 64]);
    fs::hard_link(&h, t.0.join("Models").join("twin.gguf")).unwrap();
    assert_eq!(delete(&pick(&m, "h.gguf"), &m, &none(), &WinModelFs), Ok(0), "one name of a hard link: 0 freed");
    assert!(!h.exists() && fs::read(t.0.join("Models").join("twin.gguf")).unwrap() == [b'h'; 64]);
    assert_eq!(delete(&pick(&m, "twin.gguf"), &m, &none(), &WinModelFs), Ok(64), "the last name frees its size");

    let s = t.write("Models/served.gguf", &[b's'; 9]);
    let serving: BTreeSet<String> = [s.to_string_lossy().to_uppercase()].into_iter().collect();
    assert_eq!(kind(delete(&pick(&m, "served.gguf"), &m, &serving, &WinModelFs)), Some(Kind::Serving));
    let deep = ModelFile { path: t.0.join("Models").join("sub").join("x.gguf").to_string_lossy().into(),
        name: "x.gguf".into(), size: 1, mtime_ns: 1 };
    t.write("Models/sub/x.gguf", b"x");
    assert_eq!(kind(delete(&deep, &m, &none(), &WinModelFs)), Some(Kind::Outside));
}

#[test]
fn links_are_not_listed_and_never_deleted() {
    let t = Tmp::new("links");
    let m = t.models();
    let target = t.write("target.gguf", &[b't'; 7]);
    let link = t.0.join("Models").join("sym.gguf");
    if std::os::windows::fs::symlink_file(&target, &link).is_err() {
        eprintln!("skipped: symlinks need Developer Mode or admin rights here");
        return;
    }
    assert!(list_folder(&m, &WinModelFs).is_empty(), "a file symlink is not listed");
    let st = std::fs::metadata(&target).unwrap();
    let f = ModelFile { path: link.to_string_lossy().into(), name: "sym.gguf".into(), size: st.len(),
        mtime_ns: WinModelFs.lstat(&target.to_string_lossy()).unwrap().mtime_ns };
    assert_eq!(kind(delete(&f, &m, &none(), &WinModelFs)), Some(Kind::Link));
    assert!(link.exists() && target.exists());
}

#[test]
fn realpath_keeps_a_missing_tail_and_strips_the_long_prefix() {
    let t = Tmp::new("real2");
    let m = t.models();
    assert!(!m.starts_with(r"\\?\"), "{m}");
    let missing = realpath(&format!(r"{m}\nope\x.gguf")).unwrap();
    assert_eq!(missing, format!(r"{m}\nope\x.gguf"));
    assert_eq!(strip_prefix(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
    assert_eq!(strip_prefix(r"\\?\C:\x"), r"C:\x");
    assert_eq!(strip_prefix(r"\\?\Volume{1}\x"), r"\\?\Volume{1}\x");
}

#[test]
fn the_real_serving_scan_runs() {
    // read-only: the process table and the command lines of llama-server.exe processes (none are started here)
    let procs = llama_servers();
    let _ = serving_paths(&procs, &WinModelFs);
}

/// A junction at `link` (a new folder) pointing to the folder `target`.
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

#[test]
fn real_junctions_are_never_listed_or_deleted() {
    let t = Tmp::new("junc");
    let m = t.models();
    let side = t.0.join("Side");
    fs::create_dir(&side).unwrap();
    t.write("Side/inside.gguf", &[b'i'; 5]);
    t.write("Models/real.gguf", &[b'r'; 11]);
    junction(&t.0.join("Models").join("junc.gguf"), &side);
    let gone = t.0.join("Gone");
    fs::create_dir(&gone).unwrap();
    junction(&t.0.join("Models").join("dangle.gguf"), &gone);
    fs::remove_dir(&gone).unwrap();
    junction(&side.join("toModels"), &t.0.join("Models"));
    let names: Vec<String> = list_folder(&m, &WinModelFs).into_iter().map(|f| f.name).collect();
    assert_eq!(names, ["real.gguf"], "junctions named like models are not listed");
    for n in ["junc.gguf", "dangle.gguf"] {
        let p = t.0.join("Models").join(n);
        let f = ModelFile { path: realpath(&m).unwrap() + "\\" + n, name: n.into(), size: 0,
            mtime_ns: WinModelFs.lstat(&p.to_string_lossy()).unwrap().mtime_ns };
        assert_eq!(kind(delete(&f, &m, &none(), &WinModelFs)), Some(Kind::Link), "{n}");
        assert!(fs::symlink_metadata(&p).is_ok(), "{n} is still there");
    }
    // the models folder's file reached through a junction elsewhere: its parent resolves, its path is not its own
    let real = pick(&m, "real.gguf");
    let via = ModelFile { path: side.join("toModels").join("real.gguf").to_string_lossy().into(), ..real.clone() };
    assert_eq!(kind(delete(&via, &m, &none(), &WinModelFs)), Some(Kind::Link));
    // the models folder reached through a junction: its listed file (under the real folder) is deleted
    let jm = side.join("toModels").to_string_lossy().into_owned();
    let listed = list_folder(&jm, &WinModelFs);
    assert!(listed.len() == 1 && listed[0].path.starts_with(&m), "{listed:?}");
    assert_eq!(delete(&listed[0], &jm, &none(), &WinModelFs), Ok(11));
    assert!(t.0.join("Side").join("inside.gguf").exists(), "the junction's target folder is untouched");
}

#[test]
fn the_delete_handle_checks_again() {
    let t = Tmp::new("handle");
    let p = t.write("Models/h.gguf", &[b'h'; 40]);
    // the resolved path, as the checks before a delete hand it over (the temp folder may be a short name, RUNNER~1)
    let ps = WinModelFs.realpath(&p.to_string_lossy()).unwrap();
    let st = WinModelFs.lstat(&ps).unwrap();
    use agent_start_core::ntpath::normcase;
    let same = |q: &str| normcase(&strip_prefix(q)) == normcase(&ps);
    assert!(win::remove_checked(&ps, 41, st.mtime_ns, same).is_err(), "another size");
    assert!(win::remove_checked(&ps, 40, st.mtime_ns + 1, same).is_err(), "another time");
    assert!(win::remove_checked(&ps, 40, st.mtime_ns, |_| false).is_err(), "another final path");
    let mut perm = fs::metadata(&p).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&p, perm.clone()).unwrap();
    let e = win::remove_checked(&ps, 40, st.mtime_ns, same).unwrap_err();
    assert_eq!(e.to_string(), READ_ONLY_MARK);
    let c = map_remove_error(e);
    assert_eq!(c, RemoveError::ReadOnly, "reported as read-only, not in use");
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&p, perm).unwrap();
    assert_eq!(fs::read(&p).unwrap(), [b'h'; 40], "the file survived every refusal");
    let side = t.0.join("Side");
    fs::create_dir(&side).unwrap();
    let j = t.0.join("Models").join("j.gguf");
    junction(&j, &side);
    let js = j.to_string_lossy().into_owned();
    let jst = WinModelFs.lstat(&js).unwrap();
    assert!(win::remove_checked(&js, jst.size, jst.mtime_ns, |_| true).is_err(), "a junction is never deleted");
    assert!(fs::symlink_metadata(&j).is_ok() && side.exists());
    assert!(win::remove_checked(&ps, 40, st.mtime_ns, same).is_ok() && !p.exists(), "all checks pass: it goes");
}
