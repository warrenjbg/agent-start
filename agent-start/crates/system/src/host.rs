//! The real [`Host`] for the engines' path rules: this process's working folder and environment, links resolved
//! like os.path.realpath, and whether a file or folder exists. Read-only.

use agent_start_core::engines::Host;

pub struct WinHost;

impl Host for WinHost {
    fn cwd(&self) -> String {
        std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    /// GetFullPathNameW, as os.path.abspath uses it (trailing dots and spaces trimmed the Windows way).
    fn full_path(&self, joined: &str) -> String {
        use windows::Win32::Storage::FileSystem::GetFullPathNameW;
        let wide = windows::core::HSTRING::from(joined);
        let mut buf = vec![0u16; 1024];
        for _ in 0..2 {
            // SAFETY: buf is a valid, writable buffer of the length passed
            let n = unsafe { GetFullPathNameW(&wide, Some(&mut buf), None) } as usize;
            if n == 0 {
                break;
            }
            if n < buf.len() {
                return String::from_utf16_lossy(&buf[..n]);
            }
            buf = vec![0u16; n + 1];
        }
        agent_start_core::ntpath::normpath(joined)
    }

    /// os.path.realpath: the final path when the file exists (links and junctions followed), else the path as
    /// given (Python resolves the part that exists; for a missing file only the existing head can be a link, and
    /// the callers compare both forms, so the plain one still decides).
    fn realpath(&self, abs: &str) -> String {
        match std::fs::canonicalize(abs) {
            Ok(p) => {
                let s = p.to_string_lossy().into_owned();
                if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                    format!(r"\\{rest}")
                } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                    rest.to_string()
                } else {
                    s
                }
            }
            Err(_) => abs.to_string(),
        }
    }

    fn data_dir(&self) -> Option<String> {
        Some(crate::engine_sys::data_dir().to_string_lossy().into_owned())
    }

    fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    /// Only a `*.agentstart.json` directly inside `dir`, and `dir` only inside the data folder: the one kind of file
    /// this is for (the tuned Strata config). Written to a temp file first, then renamed over the old copy.
    fn write_replace(&self, dir: &str, target: &str, text: &str) -> Result<(), String> {
        use std::io::Write;
        use std::path::Path;
        let data = self.data_dir().ok_or("no data folder")?;
        let (d, t) = (Path::new(dir), Path::new(target));
        let name = t.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let ours = name.ends_with(agent_start_core::strata_tuning::COPY_SUFFIX);
        let dotdot = |p: &Path| p.components().any(|c| matches!(c, std::path::Component::ParentDir));
        if t.parent() != Some(d) || !ours || !d.starts_with(&data) || dotdot(d) || dotdot(t) {
            return Err(format!("refused to write {target}: not the app's own copy in its data folder"));
        }
        std::fs::create_dir_all(d).map_err(|e| format!("{dir}: {e}"))?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |x| x.as_nanos());
        let tmp = d.join(format!(".tuning-{}-{stamp}.tmp", std::process::id()));
        let res = (|| {
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, t)
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{target}: {e}"));
        }
        Ok(())
    }

    fn is_file(&self, path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }

    fn is_dir(&self, path: &str) -> bool {
        std::path::Path::new(path).is_dir()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuned_copy_only_in_the_data_folder() {
        // AGENTS.md rule 3: a temporary data folder, never the real one
        let home = std::env::temp_dir().join(format!("agentstart-host-{}", std::process::id()));
        // SAFETY: set before any other use of the variable in this test binary's tests that read it
        unsafe { std::env::set_var("AGENT_START_HOME", &home) };
        let h = WinHost;
        let dir = home.join("strata");
        let (d, t) = (dir.to_string_lossy().into_owned(), dir.join("strata-a.agentstart.json"));
        let t = t.to_string_lossy().into_owned();
        h.write_replace(&d, &t, "one").unwrap();
        h.write_replace(&d, &t, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&t).unwrap(), "two", "a later start replaces the copy");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "no temp file left behind: {names:?}");
        let other = std::env::temp_dir().join("x.agentstart.json").to_string_lossy().into_owned();
        let tmpdir = std::env::temp_dir().to_string_lossy().into_owned();
        assert!(h.write_replace(&tmpdir, &other, "x").is_err(), "outside the data folder: refused");
        let up = home.join("strata").join("..").join("..").join("evil");
        let up_t = up.join("x.agentstart.json").to_string_lossy().into_owned();
        assert!(h.write_replace(&up.to_string_lossy(), &up_t, "x").is_err(), "no way out through ..");
        let user = dir.join("strata-a.json").to_string_lossy().into_owned();
        assert!(h.write_replace(&d, &user, "x").is_err() && !std::path::Path::new(&user).exists(), "not our name");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn real_host_reads_this_pc() {
        let h = WinHost;
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert!(h.is_file(&exe) && !h.is_dir(&exe));
        let win = h.env("SystemRoot").expect("SystemRoot");
        assert!(h.is_dir(&win));
        // canonicalize's \\?\ prefix is removed, so the result compares with plain paths
        assert!(!h.realpath(&win).starts_with(r"\\?\"), "{}", h.realpath(&win));
        assert_eq!(h.realpath(r"C:\no\such\file.exe"), r"C:\no\such\file.exe");
        assert_eq!(h.full_path(r"C:\AI\Strata. . "), r"C:\AI\Strata", "GetFullPathNameW trims like abspath");
        assert_eq!(h.full_path(r"C:\a\x\..\b"), r"C:\a\b");
    }
}
