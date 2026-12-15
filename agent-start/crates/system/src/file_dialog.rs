//! Windows' own Open dialog (IFileOpenDialog) for Settings' Browse… buttons: a file of a given type, or a folder.
//! It runs on a thread of its own (its own COM apartment and message loop), so the window's event loop is never
//! entered from inside one of its callbacks; the window that was in front (the Settings window that was clicked) is
//! the dialog's owner and stays disabled while it is open. Nothing is opened or run: the dialog only returns a path.

use std::sync::mpsc;

/// What to pick.
#[derive(Clone, Debug)]
pub enum Kind {
    /// a file: (filter label, pattern such as "llama-server.exe" or "*.bat")
    File(Vec<(String, String)>),
    Folder,
}

/// Open the dialog on its own thread; the answer (Some(path) or None for cancel / failure) arrives on the returned
/// channel. `start`: the folder it opens in, used only when it and every link on the way stay on a local fixed
/// drive. `owner_title`: the title of this app's window that owns the dialog (only this process's windows count).
pub fn pick(title: &str, kind: Kind, start: Option<String>, owner_title: &str) -> mpsc::Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    let title = title.to_string();
    #[cfg(windows)]
    let owner = crate::singleton::own_window(owner_title).unwrap_or(0);
    #[cfg(not(windows))]
    let _ = owner_title;
    let spawned = std::thread::Builder::new().name("file-dialog".into()).spawn(move || {
        #[cfg(windows)]
        let got = win::show(owner, &title, &kind, start.as_deref());
        #[cfg(not(windows))]
        let got = {
            let _ = (&title, &kind, &start);
            None
        };
        let _ = tx.send(got);
    });
    if spawned.is_err() {
        let (tx2, rx2) = mpsc::channel();
        let _ = tx2.send(None);
        return rx2;
    }
    rx
}

#[cfg(windows)]
mod win {
    use super::Kind;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::{HSTRING, PCWSTR};

    pub fn show(owner: isize, title: &str, kind: &Kind, start: Option<&str>) -> Option<String> {
        // SAFETY: COM is initialised on this thread for the dialog's lifetime and uninitialised after it; every
        // interface is released before CoUninitialize (they go out of scope inside `run`).
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok().ok()?;
            let got = run(owner, title, kind, start);
            CoUninitialize();
            got
        }
    }

    unsafe fn run(owner: isize, title: &str, kind: &Kind, start: Option<&str>) -> Option<String> {
        // SAFETY (the whole body): calls on a dialog object this thread created; the wide strings outlive the calls
        // that read them.
        unsafe {
            let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let mut opts = dlg.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
            opts |= if matches!(kind, Kind::Folder) { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST };
            dlg.SetOptions(opts).ok()?;
            let t = HSTRING::from(title);
            dlg.SetTitle(PCWSTR(t.as_ptr())).ok()?;
            let strings: Vec<(HSTRING, HSTRING)> = match kind {
                Kind::File(f) => {
                    f.iter().map(|(n, p)| (HSTRING::from(n.as_str()), HSTRING::from(p.as_str()))).collect()
                }
                Kind::Folder => Vec::new(),
            };
            if !strings.is_empty() {
                let specs: Vec<COMDLG_FILTERSPEC> = strings
                    .iter()
                    .map(|(n, p)| COMDLG_FILTERSPEC { pszName: PCWSTR(n.as_ptr()), pszSpec: PCWSTR(p.as_ptr()) })
                    .collect();
                dlg.SetFileTypes(&specs).ok()?;
            }
            // the folder it opens in: only a folder on a local fixed drive (a share is never touched for this)
            if let Some(dir) =
                start.filter(|d| crate::hf_download::is_local_fixed_path(d) && crate::hf_download::path_stays_local(d))
                && std::path::Path::new(dir).is_dir()
            {
                let d = HSTRING::from(dir);
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(d.as_ptr()), None) {
                    let _ = dlg.SetFolder(&item);
                }
            }
            let hwnd = HWND(owner as *mut _);
            // an error: cancelled (owner 0: no owner window found, the dialog stands alone)
            dlg.Show(if owner != 0 { Some(hwnd) } else { None }).ok()?;
            let item = dlg.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }
}
