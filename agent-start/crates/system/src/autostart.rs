//! 'Start with Windows' (port of autostart.py): a per-user HKCU Run value that starts the app hidden in the tray
//! (`"<exe>" --tray`, always quoted). Respects Task Manager's Startup toggle, a 12-byte REG_BINARY of the same name
//! under Explorer\StartupApproved\Run: first byte even = enabled, odd = disabled; no value = enabled. Re-enabling
//! writes what Task Manager writes (0x02 + eleven zero bytes).
//!
//! Every function takes the key paths and value name ([`Keys`]), so tests point them at a throwaway HKCU key. The
//! changers return [`AutostartError`]; the readers never fail (an unreadable entry reads as "off" / None).

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
    REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
pub const VALUE: &str = "Agent Start";
pub const TRAY_ARG: &str = "--tray";
pub const APPROVED_ENABLED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[derive(Debug, Clone, PartialEq)]
pub struct AutostartError(pub String);

/// Which values to use: the real ones, or a throwaway key's in tests.
#[derive(Debug, Clone)]
pub struct Keys {
    pub value: String,
    pub run_key: String,
    pub approved_key: String,
}

impl Default for Keys {
    fn default() -> Self {
        Self { value: VALUE.into(), run_key: RUN_KEY.into(), approved_key: APPROVED_KEY.into() }
    }
}

enum Data {
    Text(String),
    Binary(Vec<u8>),
    Other,
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key this module opened, closed once
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn check_key(path: &str) -> Result<(), AutostartError> {
    // an empty sub key would open HKCU itself and write the value there
    if path.trim_matches(['\\', ' ']).is_empty() {
        return Err(AutostartError(format!("invalid registry key path: {path:?}")));
    }
    Ok(())
}

fn open(path: &str, access: REG_SAM_FLAGS) -> Result<Option<Key>, WIN32_ERROR> {
    let mut k = HKEY::default();
    // SAFETY: valid NUL-terminated path, out pointer to a local
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, access, &mut k) };
    match rc {
        e if e == ERROR_FILE_NOT_FOUND => Ok(None),
        e if e.is_ok() => Ok(Some(Key(k))),
        e => Err(e),
    }
}

fn create(path: &str) -> Result<Key, WIN32_ERROR> {
    let mut k = HKEY::default();
    // SAFETY: valid path, out pointer to a local; no security attributes
    let rc = unsafe {
        RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE,
                        KEY_SET_VALUE, None, &mut k, None)
    };
    if rc.is_ok() { Ok(Key(k)) } else { Err(rc) }
}

/// The value's data, None when the key or the value does not exist.
fn read(path: &str, value: &str) -> Result<Option<Data>, WIN32_ERROR> {
    let Some(k) = open(path, KEY_QUERY_VALUE)? else { return Ok(None) };
    let name = HSTRING::from(value);
    let mut kind = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    // SAFETY: size query (no buffer)
    let rc = unsafe { RegQueryValueExW(k.0, &name, None, Some(&mut kind), None, Some(&mut size)) };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if rc.is_err() {
        return Err(rc);
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: the buffer holds `size` bytes, as the API was told
    let rc = unsafe { RegQueryValueExW(k.0, &name, None, Some(&mut kind), Some(buf.as_mut_ptr()), Some(&mut size)) };
    if rc.is_err() {
        return Err(rc);
    }
    buf.truncate(size as usize);
    Ok(Some(if kind == REG_SZ || kind == REG_EXPAND_SZ {
        let wide: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        Data::Text(String::from_utf16_lossy(&wide[..end]))
    } else if kind == REG_BINARY {
        Data::Binary(buf)
    } else {
        Data::Other
    }))
}

fn set(path: &str, value: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> Result<(), WIN32_ERROR> {
    let k = create(path)?;
    // SAFETY: bytes is a valid slice for the call
    let rc = unsafe { RegSetValueExW(k.0, &HSTRING::from(value), None, kind, Some(bytes)) };
    if rc.is_ok() { Ok(()) } else { Err(rc) }
}

fn set_sz(path: &str, value: &str, text: &str) -> Result<(), WIN32_ERROR> {
    let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    set(path, value, REG_SZ, &bytes)
}

/// Delete one value; true if it existed. A missing key or value is fine.
fn delete(path: &str, value: &str) -> Result<bool, WIN32_ERROR> {
    let Some(k) = open(path, KEY_SET_VALUE)? else { return Ok(false) };
    // SAFETY: an open key and a valid name
    let rc = unsafe { RegDeleteValueW(k.0, &HSTRING::from(value)) };
    match rc {
        e if e == ERROR_FILE_NOT_FOUND => Ok(false),
        e if e.is_ok() => Ok(true),
        e => Err(e),
    }
}

fn clean_exe(exe: &str) -> Result<String, AutostartError> {
    let s = exe.trim().trim_matches('"').trim();
    if s.is_empty() {
        return Err(AutostartError("empty executable path".into()));
    }
    Ok(s.to_string())
}

/// Split a Run command into (exe, args), quoted or not.
fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        return match rest.find('"') {
            None => (rest.to_string(), String::new()),
            Some(end) => (rest[..end].to_string(), rest[end + 1..].trim().to_string()),
        };
    }
    if let Some(i) = cmd.to_ascii_lowercase().find(".exe") {
        return (cmd[..i + 4].to_string(), cmd[i + 4..].trim().to_string());
    }
    match cmd.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (cmd.to_string(), String::new()),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    use agent_start_core::ntpath::{normcase, normpath};
    normcase(&normpath(a)) == normcase(&normpath(b))
}

/// The exe to register: this program.
pub fn own_exe() -> Option<String> {
    std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned())
}

/// `"<exe>" --tray`: always quoted, so a path with spaces works.
pub fn command_for(exe: &str) -> Result<String, AutostartError> {
    Ok(format!("\"{}\" {TRAY_ARG}", clean_exe(exe)?))
}

/// The command stored in the Run value, or None (none, or unreadable).
pub fn current_command(k: &Keys) -> Option<String> {
    check_key(&k.run_key).ok()?;
    match read(&k.run_key, &k.value) {
        Ok(Some(Data::Text(t))) => Some(t),
        Ok(_) => None,
        Err(e) => {
            eprintln!("autostart: cannot read Run value {:?}: {e:?}", k.value);
            None
        }
    }
}

/// True only if the Run value exists AND Task Manager's Startup toggle has not switched it off.
pub fn is_enabled(k: &Keys) -> bool {
    if current_command(k).is_none() {
        return false;
    }
    if check_key(&k.approved_key).is_err() {
        return true;
    }
    match read(&k.approved_key, &k.value) {
        Ok(Some(Data::Binary(b))) => b.first().is_none_or(|first| first & 1 == 0),
        _ => true, // missing, another type, or unreadable: like a missing record (enabled)
    }
}

/// Write the Run value and, if Task Manager had switched it off, switch it back on the way Task Manager does.
pub fn enable(exe: &str, k: &Keys) -> Result<(), AutostartError> {
    let cmd = command_for(exe)?;
    check_key(&k.run_key)?;
    check_key(&k.approved_key)?;
    let err = |e: WIN32_ERROR| AutostartError(format!("could not enable Start with Windows: {e:?}"));
    set_sz(&k.run_key, &k.value, &cmd).map_err(err)?;
    if let Some(Data::Binary(b)) = read(&k.approved_key, &k.value).map_err(err)?
        && b.first().is_some_and(|first| first & 1 == 1) {
            set(&k.approved_key, &k.value, REG_BINARY, &APPROVED_ENABLED).map_err(err)?;
        }
    Ok(())
}

/// Remove the Run value and our StartupApproved record. Already absent is fine.
pub fn disable(k: &Keys) -> Result<(), AutostartError> {
    check_key(&k.run_key)?;
    check_key(&k.approved_key)?;
    let err = |e: WIN32_ERROR| AutostartError(format!("could not disable Start with Windows: {e:?}"));
    delete(&k.run_key, &k.value).map_err(err)?;
    delete(&k.approved_key, &k.value).map_err(err)?;
    Ok(())
}

/// If Start with Windows is on but the stored command is not command_for(exe), rewrite it; true if changed. A
/// Task-Manager-disabled entry is not touched, so refresh never silently turns autostart back on.
pub fn refresh(exe: &str, k: &Keys) -> Result<bool, AutostartError> {
    let want = command_for(exe)?;
    if !is_enabled(k) {
        return Ok(false);
    }
    let Some(cur) = current_command(k) else { return Ok(false) };
    if cur == want {
        return Ok(false);
    }
    let (cur_exe, cur_args) = split_command(&cur);
    if cur.trim_start().starts_with('"') && same_path(&cur_exe, &clean_exe(exe)?) && cur_args == TRAY_ARG {
        return Ok(false); // same file, quoted, only differs in case / separators
    }
    check_key(&k.run_key)?;
    set_sz(&k.run_key, &k.value, &want)
        .map_err(|e| AutostartError(format!("could not update the Start with Windows command: {e:?}")))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    //! tests/test_autostart.py against a throwaway HKCU key (removed afterwards); the real Run key is never touched.
    use super::*;
    use windows::Win32::System::Registry::RegDeleteTreeW;

    struct Throwaway(String);
    impl Drop for Throwaway {
        fn drop(&mut self) {
            // SAFETY: deletes only this test's own key under HKCU\Software
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.0.as_str()));
            }
        }
    }

    fn bin(path: &str, value: &str) -> Option<Vec<u8>> {
        match read(path, value).unwrap() {
            Some(Data::Binary(b)) => Some(b),
            _ => None,
        }
    }

    #[test]
    fn round_trips_on_a_throwaway_key() {
        let base = format!(r"Software\AgentStartRustTest-{}", std::process::id());
        let _guard = Throwaway(base.clone());
        let k = Keys {
            value: "Agent Start Test".into(),
            run_key: format!(r"{base}\Run"),
            approved_key: format!(r"{base}\Appr"),
        };
        let (run, appr, val) = (k.run_key.clone(), k.approved_key.clone(), k.value.clone());
        let exe1 = r"C:\Users\Some User\AppData\Local\Programs\Agent Start\AgentStart.exe";
        let exe2 = r"D:\Other Place\Agent Start\AgentStart.exe";

        assert_eq!(command_for(exe1).unwrap(), format!("\"{exe1}\" --tray"));
        assert_eq!(command_for(&format!("\"{exe1}\"")).unwrap(), format!("\"{exe1}\" --tray"), "no double quotes");
        assert!(command_for("").is_err() && command_for(" \"\" ").is_err());

        assert!(!is_enabled(&k) && current_command(&k).is_none(), "absent");
        disable(&k).unwrap();
        assert!(!refresh(exe1, &k).unwrap() && current_command(&k).is_none(), "refresh when absent writes nothing");

        enable(exe1, &k).unwrap();
        assert_eq!(current_command(&k).unwrap(), format!("\"{exe1}\" --tray"));
        assert!(is_enabled(&k) && bin(&appr, &val).is_none(), "no StartupApproved value written");
        disable(&k).unwrap();
        assert!(current_command(&k).is_none() && !is_enabled(&k));
        disable(&k).unwrap();

        enable(exe1, &k).unwrap();
        let ft = [0x86, 0x5A, 0xB3, 0x73, 0xEC, 0xB2, 0xDC, 0x01];
        for (first, want) in [(2u8, true), (3, false), (6, true), (7, false)] {
            let mut d = vec![first, 0, 0, 0];
            d.extend(if first & 1 == 1 { ft } else { [0; 8] });
            set(&appr, &val, REG_BINARY, &d).unwrap();
            assert_eq!(is_enabled(&k), want, "first byte {first:#x}");
        }
        set(&appr, &val, REG_BINARY, &[]).unwrap();
        assert!(is_enabled(&k), "empty record = enabled");
        set_sz(&appr, &val, "junk").unwrap();
        assert!(is_enabled(&k), "non-binary record = enabled");

        let mut off = vec![3u8, 0, 0, 0];
        off.extend(ft);
        set(&appr, &val, REG_BINARY, &off).unwrap();
        assert!(!is_enabled(&k) && current_command(&k).is_some(), "Task Manager off keeps the Run value");
        enable(exe1, &k).unwrap();
        assert_eq!(bin(&appr, &val).unwrap(), APPROVED_ENABLED.to_vec(), "re-enabled the Task Manager way");
        let six = [6u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        set(&appr, &val, REG_BINARY, &six).unwrap();
        enable(exe1, &k).unwrap();
        assert_eq!(bin(&appr, &val).unwrap(), six.to_vec(), "an enabled record is left as it is");
        set(&appr, &val, REG_BINARY, &off).unwrap();
        disable(&k).unwrap();
        assert!(current_command(&k).is_none() && bin(&appr, &val).is_none(), "disable removes both");

        enable(exe1, &k).unwrap();
        assert!(!refresh(exe1, &k).unwrap() && !refresh(&exe1.to_uppercase(), &k).unwrap(), "case-only: no-op");
        assert!(refresh(exe2, &k).unwrap() && current_command(&k).unwrap() == format!("\"{exe2}\" --tray"));
        assert!(!refresh(exe2, &k).unwrap());
        set_sz(&run, &val, &format!("\"{exe2}\"")).unwrap();
        assert!(refresh(exe2, &k).unwrap(), "missing --tray is fixed");
        set_sz(&run, &val, &format!("{exe2} --tray")).unwrap();
        assert!(refresh(exe2, &k).unwrap() && current_command(&k).unwrap() == format!("\"{exe2}\" --tray"), "requoted");
        set_sz(&run, &val, &format!("\"{exe1}\" --tray")).unwrap();
        set(&appr, &val, REG_BINARY, &off).unwrap();
        assert!(!refresh(exe2, &k).unwrap() && !is_enabled(&k), "a Task-Manager-disabled entry is left off");
        disable(&k).unwrap();

        let bad_run = Keys { run_key: String::new(), ..k.clone() };
        assert!(enable(exe1, &bad_run).is_err() && disable(&bad_run).is_err(), "never writes into the HKCU root");
        assert!(read("", &val).unwrap().is_none(), "nothing written into the HKCU root");
        let too_long = Keys { run_key: format!(r"{base}\{}", "x".repeat(300)), ..k.clone() };
        assert!(enable(exe1, &too_long).is_err() && !is_enabled(&too_long));
        assert!(refresh("", &k).is_err());
    }
}
