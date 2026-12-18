//! Shows one file in its folder in File Explorer, selected. The file itself is never opened or run: the Shell is only
//! handed its place (SHOpenFolderAndSelectItems), so a path from a launcher or a run config can start nothing.

use std::path::Path;

/// A full path to something that is there.
fn showable(file: &Path) -> bool {
    file.is_absolute() && file.exists()
}

/// Opens the folder `file` is in, with the file selected; false when it is not there or Windows refused. Reads the
/// disk and may wait for Explorer: call it on a worker thread.
#[cfg(windows)]
pub fn show(file: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows::core::PCWSTR;
    if !showable(file) {
        return false;
    }
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: COM is set up on this thread and left again only when that worked; `wide` is NUL-terminated and lives
    // for the call; the item list is checked, used by the one call (no items: it selects the list's own file) and
    // freed once
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return false;
        }
        let item = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
        let shown = !item.is_null() && SHOpenFolderAndSelectItems(item, None, 0).is_ok();
        if !item.is_null() {
            ILFree(Some(item));
        }
        CoUninitialize();
        shown
    }
}

#[cfg(not(windows))]
pub fn show(_file: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_path_that_is_there() {
        // nothing is opened by the test: a refused path returns before the Shell is asked
        let tmp = std::env::temp_dir();
        assert!(showable(&tmp));
        assert!(!showable(&tmp.join("agent-start-no-such-file.gguf")) && !showable(Path::new("Cargo.toml")));
        assert!(!show(&tmp.join("agent-start-no-such-file.gguf")));
    }
}
