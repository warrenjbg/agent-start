//! The Windows side of `agent_start_core::model_files`: the real [`ModelFs`] (lstat, realpath, the one removal) and
//! the read-only scan of running llama-server.exe processes for `serving_paths`.
//!
//! `WinModelFs::remove` takes a `Checked` only `core::model_files::delete` can make, after every check (AGENTS.md
//! rule 5). It opens the file once (DELETE access, a link not followed), checks on that handle that it is still the
//! plain, writable file of the checked size and time at the checked path, and deletes through that same handle.
//!
//! Not read here: a server's environment (LLAMA_ARG_*) and its working folder. core::model_files::serving_paths
//! then counts every file as in use while a server runs whose model is not named on its command line by an absolute
//! path (stricter than Python). A model named in the environment besides one on the command line (an --mmproj in
//! LLAMA_ARG_MMPROJ) is not seen; Windows still refuses to delete a mapped file (error 1224 -> "in use").

use std::fs;
use std::io;

use agent_start_core::model_files::{FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT};

use agent_start_core::model_files::{Checked, ModelFs, RemoveError, ServerProc, Stat, StatError};

use crate::proc_table::{ProcessTable, WinProcessTable};

/// The error text of a file found read-only on the delete handle.
const READ_ONLY_MARK: &str = "the file is marked read-only";

/// The real models folder access. Holds nothing.
pub struct WinModelFs;

/// FILETIME (100 ns since 1601) -> ns since 1970, as Python's st_mtime_ns.
fn filetime_ns(ft: u64) -> i128 {
    (i128::from(ft) - 116_444_736_000_000_000) * 100
}

#[cfg(windows)]
mod win {
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
        GetFileInformationByHandle, GetFinalPathNameByHandleW,
    };

    /// Open for attributes only (no read, write or delete access; every sharing mode), never following a link when
    /// `no_follow`.
    pub fn open_meta(path: &str, no_follow: bool) -> std::io::Result<File> {
        let mut flags = FILE_FLAG_BACKUP_SEMANTICS.0;
        if no_follow {
            flags |= FILE_FLAG_OPEN_REPARSE_POINT.0;
        }
        OpenOptions::new().access_mode(0).share_mode(7).custom_flags(flags).open(path)
    }

    /// Delete exactly the checked file through one handle: opened with DELETE access (a link is not followed;
    /// others may read and write but not delete or rename it meanwhile), then on that handle: no reparse point, not
    /// read-only, the checked size and last-write time, and the final path is the checked path. Only then is the
    /// delete-on-close disposition set on that same handle.
    pub fn remove_checked(path: &str, size: u64, mtime_ns: i128, same_path: impl Fn(&str) -> bool)
        -> std::io::Result<()> {
        use windows::Win32::Storage::FileSystem::{
            FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
        };
        const DELETE: u32 = 0x0001_0000;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let f = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(1 | 2) // read | write: nobody deletes or renames it while it is held
            // backup semantics: a folder or junction opens too, so the attribute check below is what refuses it
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle belongs to `f`, which outlives the call; `info` is a writable struct.
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }?;
        let changed = || std::io::Error::other("it changed since it was checked");
        if info.dwFileAttributes & (super::FILE_ATTRIBUTE_REPARSE_POINT | 0x10) != 0 {
            return Err(changed());
        }
        if info.dwFileAttributes & super::FILE_ATTRIBUTE_READONLY != 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::ReadOnlyFilesystem, super::READ_ONLY_MARK));
        }
        let got_size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        let ft = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32) | u64::from(info.ftLastWriteTime.dwLowDateTime);
        if got_size != size || super::filetime_ns(ft) != mtime_ns || !same_path(&handle_path(&f)?) {
            return Err(changed());
        }
        let disp = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
        // SAFETY: the handle has DELETE access and outlives the call; `disp` is a valid FILE_DISPOSITION_INFO.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(f.as_raw_handle()),
                FileDispositionInfo,
                std::ptr::from_ref(&disp).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }?;
        drop(f); // the file goes when its last handle closes: this one
        Ok(())
    }

    /// The number of hard links of the file itself (a link is not followed). None when it cannot be read.
    pub fn nlink(path: &str) -> Option<u32> {
        let f = open_meta(path, true).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle belongs to `f`, which outlives the call; `info` is a writable struct.
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        Some(info.nNumberOfLinks)
    }

    /// (volume serial, file index) of what the path leads to (every link followed).
    pub fn file_id(path: &str) -> Option<(u64, u64)> {
        let f = open_meta(path, false).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle belongs to `f`, which outlives the call; `info` is a writable struct.
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Some((u64::from(info.dwVolumeSerialNumber), index))
    }

    /// GetFinalPathNameByHandleW of the file the path leads to (every link followed).
    pub fn final_path(path: &str) -> std::io::Result<String> {
        let f = open_meta(path, false)?;
        handle_path(&f)
    }

    pub fn handle_path(f: &File) -> std::io::Result<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: the handle belongs to `f`, which outlives the call; buf is writable for its length.
            let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) }
                as usize;
            if n == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if n < buf.len() {
                return Ok(std::ffi::OsString::from_wide(&buf[..n]).to_string_lossy().into_owned());
            }
            if buf.len() >= 1 << 16 {
                return Err(std::io::Error::other("path too long"));
            }
            buf.resize(n + 1, 0);
        }
    }
}

/// `\\?\C:\x` -> `C:\x`, `\\?\UNC\srv\share` -> `\\srv\share` (as ntpath.realpath does).
fn strip_prefix(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    p.to_string()
}

/// `os.path.realpath`: absolute; the longest leading part that exists is resolved by Windows (every link on the way
/// followed), the missing rest kept as it is.
pub fn realpath(path: &str) -> Option<String> {
    use agent_start_core::ntpath;
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let abs = if ntpath::isabs(path) {
        ntpath::normpath(path)
    } else {
        ntpath::normpath(&std::path::absolute(path).ok()?.to_string_lossy())
    };
    let mut head = abs.clone();
    let mut tail: Vec<String> = Vec::new();
    loop {
        #[cfg(windows)]
        if let Ok(p) = win::final_path(&head) {
            let mut out = strip_prefix(&p);
            for t in tail.iter().rev() {
                out = ntpath::join(&out, t);
            }
            return Some(out);
        }
        let (h, t) = ntpath::split(&head);
        if t.is_empty() || h == head {
            return Some(abs); // nothing of it exists (or no Windows): the absolute path as it is
        }
        tail.push(t);
        head = h;
    }
}

fn stat_error(e: &io::Error) -> StatError {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => StatError::NotFound,
        _ => StatError::Other(e.to_string()),
    }
}

/// The removal's error as model_files sees it.
fn map_remove_error(e: io::Error) -> RemoveError {
    if e.kind() == io::ErrorKind::ReadOnlyFilesystem && e.to_string() == READ_ONLY_MARK {
        return RemoveError::ReadOnly; // marked read-only after the check
    }
    // access denied, sharing violation, lock violation, mapped into a program's memory
    if e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) {
        RemoveError::InUse
    } else {
        RemoveError::Other(e.to_string())
    }
}

impl ModelFs for WinModelFs {
    fn list_dir(&self, folder: &str) -> Option<Vec<String>> {
        let rd = fs::read_dir(folder).ok()?;
        Some(rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
    }

    fn lstat(&self, path: &str) -> Result<Stat, StatError> {
        let m = fs::symlink_metadata(path).map_err(|e| stat_error(&e))?;
        #[cfg(windows)]
        let (attributes, mtime_ns) = {
            use std::os::windows::fs::MetadataExt;
            (m.file_attributes(), filetime_ns(m.last_write_time()))
        };
        #[cfg(not(windows))]
        let (attributes, mtime_ns) = (0u32, filetime_ns(0));
        let ft = m.file_type();
        #[cfg(windows)]
        let nlink = if ft.is_file() { win::nlink(path).unwrap_or(1) } else { 1 };
        #[cfg(not(windows))]
        let nlink = 1;
        Ok(Stat {
            is_file: ft.is_file(),
            is_dir: ft.is_dir(),
            is_symlink: ft.is_symlink(),
            attributes,
            size: m.len(),
            mtime_ns,
            nlink,
        })
    }

    fn realpath(&self, path: &str) -> Option<String> {
        realpath(path)
    }

    fn file_id(&self, path: &str) -> Option<(u64, u64)> {
        #[cfg(windows)]
        return win::file_id(path);
        #[cfg(not(windows))]
        {
            let _ = path;
            None
        }
    }

    fn remove(&self, c: &Checked) -> Result<(), RemoveError> {
        #[cfg(windows)]
        let r = {
            use agent_start_core::ntpath::normcase;
            win::remove_checked(&c.path, c.size, c.mtime_ns, |p| normcase(&strip_prefix(p)) == normcase(&c.path))
        };
        #[cfg(not(windows))]
        let r: io::Result<()> = Err(io::Error::other("not on Windows"));
        r.map_err(map_remove_error)
    }
}

/// Every running llama-server.exe with its command line (read with query rights only; None when unreadable). The
/// environment and the working folder are not read (see the module doc).
pub fn llama_servers() -> Vec<ServerProc> {
    let Some(rows) = WinProcessTable.snapshot() else { return Vec::new() };
    rows.into_iter()
        .filter(|p| p.name.eq_ignore_ascii_case(agent_start_core::model_files::SERVER_EXE))
        .map(|p| ServerProc { name: p.name, cmdline: crate::scan::exe_and_cmdline(p.pid).1, env: None, cwd: None })
        .collect()
}

/// Every running basalt*.exe and python with its command line, for `model_files::pack_serving`. A process table that
/// cannot be read counts as a Basalt whose pack is unknown (nothing may be deleted then).
pub fn basalt_servers() -> Vec<ServerProc> {
    let Some(rows) = WinProcessTable.snapshot() else {
        return vec![ServerProc { name: "basalt.exe".into(), ..ServerProc::default() }];
    };
    rows.into_iter()
        .filter(|p| {
            let n = p.name.to_lowercase();
            n.starts_with("basalt") || n.starts_with("python")
        })
        .map(|p| ServerProc { name: p.name, cmdline: crate::scan::exe_and_cmdline(p.pid).1, env: None, cwd: None })
        .collect()
}

#[cfg(test)]
mod tests;
