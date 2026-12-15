//! An exe's ProductName and FileDescription from its version resource, for the close-apps list's names
//! (core::app_names decides which to show). Reads the file's resource only: nothing is run or loaded as code. The
//! text is display text, never part of a command.

/// Reads (product name, file description) for an exe path; a fake in tests.
pub trait VersionNames {
    fn names(&self, exe: &str) -> (Option<String>, Option<String>);
}

/// The real PC.
pub struct WinVersionNames;

impl VersionNames for WinVersionNames {
    fn names(&self, exe: &str) -> (Option<String>, Option<String>) {
        if exe.trim().is_empty() {
            return (None, None);
        }
        #[cfg(windows)]
        {
            win::names(exe)
        }
        #[cfg(not(windows))]
        {
            (None, None)
        }
    }
}

/// The largest version resource read (real ones are a few KB).
const MAX_BLOCK: u32 = 1 << 20;

#[cfg(windows)]
mod win {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows::core::HSTRING;

    /// The resource's first language / code page, then its two strings in it.
    pub fn names(exe: &str) -> (Option<String>, Option<String>) {
        let path = HSTRING::from(exe);
        // SAFETY: path is a valid NUL-terminated wide string for the call; the handle out-parameter is optional.
        let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
        if size == 0 || size > super::MAX_BLOCK {
            return (None, None);
        }
        let mut block = vec![0u8; size as usize];
        // SAFETY: block holds `size` bytes, as the call is told.
        if unsafe { GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()) }.is_err() {
            return (None, None);
        }
        let Some(trans) = query(&block, "\\VarFileInfo\\Translation") else { return (None, None) };
        if trans.len() < 4 {
            return (None, None);
        }
        let lang = u16::from_le_bytes([trans[0], trans[1]]);
        let cp = u16::from_le_bytes([trans[2], trans[3]]);
        let text = |key: &str| {
            let raw = query(&block, &format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}"))?;
            let wide: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
            let s = String::from_utf16_lossy(&wide[..end]).trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        (text("ProductName"), text("FileDescription"))
    }

    /// One value of the block, as bytes copied out of it (None: absent, or not inside the block).
    fn query(block: &[u8], key: &str) -> Option<Vec<u8>> {
        let sub = HSTRING::from(key);
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: block is the buffer GetFileVersionInfoW filled; ptr / len receive a pointer into it and a length.
        let ok = unsafe { VerQueryValueW(block.as_ptr().cast(), &sub, &mut ptr, &mut len) }.as_bool();
        if !ok || ptr.is_null() || len == 0 {
            return None;
        }
        // strings report their length in characters, the translation table in bytes: copy at most to the block's end
        let start = (ptr as usize).checked_sub(block.as_ptr() as usize)?;
        if start >= block.len() {
            return None;
        }
        let want = if key.starts_with("\\StringFileInfo") { len as usize * 2 } else { len as usize };
        let end = (start + want).min(block.len());
        Some(block[start..end].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_windows_exe_and_survives_junk() {
        // notepad.exe ships with Windows and carries a version resource; only its file is read
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let (product, desc) = WinVersionNames.names(&format!("{windir}\\System32\\notepad.exe"));
        assert!(product.is_some() || desc.is_some(), "notepad.exe has version strings");
        assert_eq!(WinVersionNames.names(""), (None, None));
        assert_eq!(WinVersionNames.names("C:\\no\\such\\file.exe"), (None, None));
        // a file without a version resource
        let dir = std::env::temp_dir().join(format!("as-vn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("plain.exe");
        std::fs::write(&f, b"MZ not really").unwrap();
        assert_eq!(WinVersionNames.names(f.to_str().unwrap()), (None, None));
        std::fs::remove_dir_all(&dir).ok();
    }
}
