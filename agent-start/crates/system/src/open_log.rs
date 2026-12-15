//! Opening one of this app's own engine logs in the user's default viewer (main._on_preview_click's os.startfile).
//! Only a .log file that this app made in its data folder's logs folder is opened: the path is checked here, never
//! taken from a file, the network or a window title, and nothing but the "open" verb is used.

use std::path::{Path, PathBuf};

/// The log may be opened: an existing .log file directly in `<data folder>\logs` (compared after resolving links).
pub fn allowed(path: &Path, data_dir: &Path) -> Option<PathBuf> {
    let logs = std::fs::canonicalize(data_dir.join("logs")).ok()?;
    let file = std::fs::canonicalize(path).ok()?;
    let is_log = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("log"));
    (is_log && file.is_file() && file.parent() == Some(logs.as_path())).then_some(file)
}

/// Opens a web page of this app's own GitHub repository in the default browser (update_controller's
/// open_unsigned_page): only an https URL under `prefix` made of plain URL characters (no spaces, quotes or
/// backslashes), else nothing happens.
pub fn open_page(url: &str, prefix: &str) -> bool {
    let plain = url.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~/:?#[]@!$&'()*+,;=%".contains(&b))
        && !url.contains('\'') && !url.contains("..") && !url.to_ascii_lowercase().contains("%2e");
    if !prefix.starts_with("https://") || !url.starts_with(prefix) || !plain {
        return false;
    }
    shell_open(Path::new(url))
}

/// Opens the log (ShellExecuteW "open"); false when it is not one of this app's logs or Windows refused.
pub fn open(path: &Path, data_dir: &Path) -> bool {
    let Some(file) = allowed(path, data_dir) else { return false };
    // the Shell does not take the \\?\ form canonicalize gives: the checked path, written plainly
    let plain = file.to_string_lossy();
    let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain);
    shell_open(Path::new(plain))
}

#[cfg(windows)]
fn shell_open(file: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated and live for the call
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL) };
    r.0 as isize > 32
}

#[cfg(not(windows))]
fn shell_open(_file: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_apps_own_logs() {
        let home = std::env::temp_dir().join(format!("agent-start-openlog-{}", std::process::id()));
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let log = home.join("logs").join("strata-1.log");
        std::fs::write(&log, "x").unwrap();
        std::fs::write(home.join("config.json"), "{}").unwrap();
        std::fs::write(home.join("logs").join("run.bat"), "x").unwrap();
        assert!(allowed(&log, &home).is_some());
        assert!(allowed(&home.join("config.json"), &home).is_none(), "not in logs");
        assert!(allowed(&home.join("logs").join("run.bat"), &home).is_none(), "not a .log");
        assert!(allowed(&home.join("logs").join("..").join("logs").join("strata-1.log"), &home).is_some());
        assert!(allowed(&home.join("logs").join("gone.log"), &home).is_none(), "must exist");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn only_pages_of_the_apps_repository() {
        let p = "https://github.com/warrenjbg/agent-start/";
        // nothing is opened by the test: every refused URL returns before ShellExecute
        assert!(!open_page("https://github.com/someone/else/releases/tag/v1", p));
        assert!(!open_page("https://github.com/warrenjbg/agent-start/../x", p));
        assert!(!open_page("https://github.com/warrenjbg/agent-start/a b", p));
        assert!(!open_page("https://github.com/warrenjbg/agent-start/\"&calc", p));
        assert!(!open_page("file:///C:/x", "file:///"), "https only");
        assert!(!open_page("https://github.com/warrenjbg/agent-start/%2e%2e/%2E%2E/x", p), "no encoded dots");
    }
}
