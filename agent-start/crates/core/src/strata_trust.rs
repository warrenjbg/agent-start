//! strata_finder's trust rules, pure (PROTECTED: they decide whether a Strata install the search found by itself,
//! which nobody picked, may be offered at all). A found file or folder is trusted only when it is owned by this
//! user, Administrators, SYSTEM or TrustedInstaller AND nobody else may write, append, delete or re-permission it.
//! The owner and the permission list are read by system::strata_finder; this module only judges them.

pub const SID_SYSTEM: &str = "S-1-5-18";
pub const SID_ADMINS: &str = "S-1-5-32-544";
pub const SID_TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
/// CREATOR OWNER and OWNER RIGHTS stand for the owner, who is checked separately.
pub const SID_CREATOR_OWNER: &str = "S-1-3-0";
pub const SID_OWNER_RIGHTS: &str = "S-1-3-4";
pub const TRUSTED_OWNERS: [&str; 3] = [SID_SYSTEM, SID_ADMINS, SID_TRUSTED_INSTALLER];

/// write data / add file, append data / add subfolder, delete child, DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_ALL,
/// GENERIC_WRITE, MAXIMUM_ALLOWED
pub const WRITE_MASK: u32 =
    0x2 | 0x4 | 0x40 | 0x10000 | 0x40000 | 0x80000 | 0x10000000 | 0x40000000 | 0x02000000;
pub const INHERIT_ONLY_ACE: u8 = 0x8;
/// ACCESS_ALLOWED_ACE, ACCESS_ALLOWED_CALLBACK_ACE
pub const ALLOW_ACE_TYPES: [u8; 2] = [0x0, 0x9];

/// One entry of a permission list: (ace type, ace flags, access mask, SID as text; "?" when it could not be read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ace {
    pub kind: u8,
    pub flags: u8,
    pub mask: u32,
    pub sid: String,
}

impl Ace {
    pub fn new(kind: u8, flags: u8, mask: u32, sid: &str) -> Self {
        Self { kind, flags, mask, sid: sid.to_string() }
    }
}

fn trusted_writer(sid: &str) -> bool {
    TRUSTED_OWNERS.contains(&sid) || sid == SID_CREATOR_OWNER || sid == SID_OWNER_RIGHTS
}

/// strata_finder.trust_problem after the reads: why `path` must not be trusted, or None. `aces` None = a NULL DACL
/// (anyone may do anything). Inherit-only entries do not apply to `path`; a deny entry is not credited (stricter).
/// An entry for a SID no account on this PC has (`account_exists` false) is ignored: nobody can log on with it.
pub fn judge(path: &str, owner: &str, aces: Option<&[Ace]>, me: &str, account_exists: &dyn Fn(&str) -> bool)
    -> Option<String> {
    if owner != me && !TRUSTED_OWNERS.contains(&owner) {
        return Some(format!("owned by another account ({owner}): {path}"));
    }
    let Some(aces) = aces else { return Some(format!("anyone may change it (no permission list): {path}")) };
    for a in aces {
        if !ALLOW_ACE_TYPES.contains(&a.kind) || a.flags & INHERIT_ONLY_ACE != 0 || a.mask & WRITE_MASK == 0 {
            continue;
        }
        if a.sid != me && !trusted_writer(&a.sid) && account_exists(&a.sid) {
            return Some(format!("another account ({}) may change it: {path}", a.sid));
        }
    }
    None
}

/// strata_finder._venv_home on the text of a pyvenv.cfg: the `home = <folder>` value (quotes stripped), when it is
/// an absolute folder that exists (`is_dir`); else None.
pub fn venv_home(text: &str, is_dir: &dyn Fn(&str) -> bool) -> Option<String> {
    for line in text.lines() {
        let Some((key, val)) = line.split_once('=') else { continue };
        if key.trim().to_lowercase() == "home" {
            let home = val.trim().trim_matches('"');
            let ok = !home.is_empty() && crate::ntpath::isabs(home) && is_dir(home);
            return ok.then(|| home.to_string());
        }
    }
    None
}

/// text_util.exposed_warning: the warning for a launcher whose server listens beyond this PC, or "".
pub fn exposed_warning(name: &str, info: &crate::launcher_bat::LauncherInfo) -> String {
    if !info.exposed() {
        return String::new();
    }
    format!("{name} listens on {}, so other devices on the network can reach it.",
            info.host.as_deref().unwrap_or("?"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "S-1-5-21-5-6-7-1001";
    const STRANGER: &str = "S-1-5-21-1-2-3-1002";
    const USERS: &str = "S-1-5-32-545";
    const AUTH: &str = "S-1-5-11";
    const ORPHAN: &str = "S-1-5-21-9-8-7-1000";

    fn sys_full() -> Ace {
        Ace::new(0, 3, 0x1F01FF, SID_SYSTEM)
    }

    fn why(owner: &str, aces: Option<Vec<Ace>>) -> Option<String> {
        judge(r"C:\x", owner, aces.as_deref(), ME, &|sid| sid != ORPHAN) // the stranger is a real account here
    }

    /// The cases of tests/test_strata_finder.py test_trust ("owners and permission lists through the seam").
    #[test]
    fn refused_as_python_refuses() {
        let cases: [(&str, &str, Option<Vec<Ace>>, &str); 8] = [
            ("owned by another user", STRANGER, Some(vec![sys_full()]), "owned by another account"),
            ("no permission list (NULL DACL)", ME, None, "no permission list"),
            ("Authenticated Users may modify", ME, Some(vec![sys_full(), Ace::new(0, 3, 0x1301BF, AUTH)]), AUTH),
            ("Users may append (add a subfolder)", ME, Some(vec![Ace::new(0, 0, 0x4, USERS)]), USERS),
            ("another user may change permissions", ME, Some(vec![Ace::new(0, 0, 0x40000, STRANGER)]), STRANGER),
            ("another user has GENERIC_ALL", ME, Some(vec![Ace::new(0, 0, 0x10000000, STRANGER)]), STRANGER),
            ("another user may delete it", ME, Some(vec![Ace::new(0, 0, 0x10000, STRANGER)]), STRANGER),
            ("a callback allow entry for another user", ME, Some(vec![Ace::new(9, 0, 0x2, STRANGER)]), STRANGER),
        ];
        for (label, owner, aces, needle) in cases {
            let w = why(owner, aces);
            assert!(w.as_deref().is_some_and(|w| w.contains(needle)), "{label}: {w:?}");
        }
    }

    #[test]
    fn trusted_as_python_trusts() {
        let cases: [(&str, &str, Vec<Ace>); 6] = [
            ("owned by this user, SYSTEM / Admins / owner rights full", ME,
             vec![sys_full(), Ace::new(0, 3, 0x1F01FF, SID_ADMINS), Ace::new(0, 3, 0x1F01FF, SID_OWNER_RIGHTS)]),
            ("owned by Administrators", SID_ADMINS, vec![sys_full()]),
            ("owned by TrustedInstaller, Users read + execute", SID_TRUSTED_INSTALLER,
             vec![Ace::new(0, 0, 0x1200A9, USERS)]),
            ("another account's write entry is inherit-only", ME, vec![Ace::new(0, 0x0B, 0x1301BF, AUTH)]),
            ("a deny entry for another account", ME, vec![Ace::new(1, 0, 0x1F01FF, STRANGER)]),
            ("full control for a SID no account on this PC has", ME, vec![sys_full(), Ace::new(0, 0x10, 0x1F01FF,
                                                                                            ORPHAN)]),
        ];
        for (label, owner, aces) in cases {
            assert_eq!(why(owner, Some(aces)), None, "{label}");
        }
    }

    #[test]
    fn every_write_right_counts() {
        for bit in [0x2u32, 0x4, 0x40, 0x10000, 0x40000, 0x80000, 0x10000000, 0x40000000, 0x02000000] {
            assert!(why(ME, Some(vec![Ace::new(0, 0, bit, STRANGER)])).is_some(), "{bit:#x}");
        }
        assert_eq!(why(ME, Some(vec![Ace::new(0, 0, 0x1200A9, STRANGER)])), None, "read + execute only");
        assert!(why(ME, Some(vec![Ace::new(0, 0, 0x2, "?")])).is_some(), "an unreadable SID is a stranger");
    }

    #[test]
    fn venv_home_as_python_reads_it() {
        let dir = |p: &str| p == r"C:\Py314";
        assert_eq!(venv_home("include-system-site-packages = false\nhome = C:\\Py314\n", &dir).as_deref(),
                   Some(r"C:\Py314"));
        assert_eq!(venv_home("HOME = \"C:\\Py314\"", &dir).as_deref(), Some(r"C:\Py314"));
        assert_eq!(venv_home("home = C:\\No\\Such\\Python\n", &dir), None, "a base Python that does not exist");
        assert_eq!(venv_home("home = relative\\py\n", &|_| true), None, "relative");
        assert_eq!(venv_home("version = 3.14\n", &dir), None);
    }
}
