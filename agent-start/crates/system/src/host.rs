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
    fn real_host_reads_this_pc() {
        let h = WinHost;
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert!(h.is_file(&exe) && !h.is_dir(&exe));
        let win = h.env("SystemRoot").expect("SystemRoot");
        assert!(h.is_dir(&win));
        // canonicalize's \\?\ prefix is removed, so the result compares with plain paths
        assert!(!h.realpath(&win).starts_with(r"\\?\"), "{}", h.realpath(&win));
        assert_eq!(h.realpath(r"C:\no\such\file.exe"), r"C:\no\such\file.exe");
    }
}
