//! The pure parts of Python's `ntpath` (Windows path text rules), as Python 3.14 has them: splitroot, isabs,
//! normpath, split/dirname/basename, normcase. No file system access; `abspath`/`realpath` live in the system crate.

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// (drive, root, rest): "C:\\x" -> ("C:", "\\", "x"); "\\\\srv\\share\\x" -> ("\\\\srv\\share", "\\", "x").
pub fn splitroot(p: &str) -> (&str, &str, &str) {
    let norm: String = p.replace('/', "\\");
    let n: Vec<char> = norm.chars().collect();
    // byte offset in `p` of char index i (both strings have the same char layout)
    let at = |i: usize| p.char_indices().nth(i).map_or(p.len(), |(b, _)| b);
    if n.first() == Some(&'\\') {
        if n.get(1) == Some(&'\\') {
            let head: String = n.iter().take(8).collect::<String>().to_uppercase();
            let start = if head == "\\\\?\\UNC\\" { 8 } else { 2 };
            let Some(i1) = (start..n.len()).find(|&i| n[i] == '\\') else { return (p, "", "") };
            let Some(i2) = (i1 + 1..n.len()).find(|&i| n[i] == '\\') else { return (p, "", "") };
            return (&p[..at(i2)], &p[at(i2)..at(i2 + 1)], &p[at(i2 + 1)..]);
        }
        return ("", &p[..at(1)], &p[at(1)..]);
    }
    if n.get(1) == Some(&':') {
        if n.get(2) == Some(&'\\') {
            return (&p[..at(2)], &p[at(2)..at(3)], &p[at(3)..]);
        }
        return (&p[..at(2)], "", &p[at(2)..]);
    }
    ("", "", p)
}

/// Python 3.13+: a drive with a root ("X:\\") or a UNC/device path ("\\\\...").
pub fn isabs(s: &str) -> bool {
    let h: Vec<char> = s.chars().take(3).map(|c| if c == '/' { '\\' } else { c }).collect();
    (h.len() >= 3 && h[1] == ':' && h[2] == '\\') || (h.len() >= 2 && h[0] == '\\' && h[1] == '\\')
}

pub fn normpath(path: &str) -> String {
    let path = path.replace('/', "\\");
    let (drive, root, rest) = splitroot(&path);
    let prefix = format!("{drive}{root}");
    let mut comps: Vec<&str> = rest.split('\\').collect();
    let mut i = 0;
    while i < comps.len() {
        if comps[i].is_empty() || comps[i] == "." {
            comps.remove(i);
        } else if comps[i] == ".." {
            if i > 0 && comps[i - 1] != ".." {
                comps.drain(i - 1..=i);
                i -= 1;
            } else if i == 0 && !root.is_empty() {
                comps.remove(i);
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    if prefix.is_empty() && comps.is_empty() {
        comps.push(".");
    }
    prefix + &comps.join("\\")
}

/// (head, tail) like `ntpath.split`.
pub fn split(p: &str) -> (String, String) {
    let (d, r, rest) = splitroot(p);
    let cut = rest.char_indices().rev().find(|&(_, c)| is_sep(c)).map_or(0, |(b, c)| b + c.len_utf8());
    let (head, tail) = rest.split_at(cut);
    (format!("{d}{r}{}", head.trim_end_matches(is_sep)), tail.to_string())
}

pub fn dirname(p: &str) -> String {
    split(p).0
}

pub fn basename(p: &str) -> String {
    split(p).1
}

/// (drive, root + rest) like `ntpath.splitdrive`.
pub fn splitdrive(p: &str) -> (&str, &str) {
    let (d, _, _) = splitroot(p);
    (d, &p[d.len()..])
}

/// (root, ext) like `ntpath.splitext`: the last dot after the last separator, unless the name is only dots
/// before it (".bashrc" has no extension).
pub fn splitext(p: &str) -> (&str, &str) {
    let sep = p.rfind(is_sep);
    if let Some(dot) = p.rfind('.')
        && sep.is_none_or(|s| dot > s)
    {
        let start = sep.map_or(0, |s| s + 1);
        if p[start..dot].chars().any(|c| c != '.') {
            return (&p[..dot], &p[dot..]);
        }
    }
    (p, "")
}

/// `ntpath.join(a, b)` (Python 3.13+).
pub fn join(a: &str, b: &str) -> String {
    let (mut rd, mut rr, rp) = splitroot(a);
    let mut rp = rp.to_string();
    let (pd, pr, pp) = splitroot(b);
    if !pr.is_empty() {
        if !pd.is_empty() || rd.is_empty() {
            rd = pd;
        }
        rr = pr;
        rp = pp.to_string();
    } else {
        let mut relative = true;
        if !pd.is_empty() && pd != rd {
            if pd.to_lowercase() != rd.to_lowercase() {
                rd = pd;
                rr = pr;
                rp = pp.to_string();
                relative = false;
            } else {
                rd = pd;
            }
        }
        if relative {
            if rp.chars().next_back().is_some_and(|c| !is_sep(c)) {
                rp.push('\\');
            }
            rp.push_str(pp);
        }
    }
    if !rp.is_empty() && rr.is_empty() && rd.chars().next_back().is_some_and(|c| !matches!(c, ':' | '\\' | '/')) {
        return format!("{rd}\\{rp}");
    }
    format!("{rd}{rr}{rp}")
}

/// Lower case, '/' as '\\'. Python asks the OS (LCMapStringEx), which maps one char to one char: a char whose
/// Unicode lower case is longer (e.g. 'İ') stays as it is.
pub fn normcase(p: &str) -> String {
    p.chars()
        .map(|c| {
            if c == '/' {
                return '\\';
            }
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_like_ntpath() {
        assert_eq!(splitroot(r"C:\AI\x"), ("C:", "\\", r"AI\x"));
        assert_eq!(splitroot(r"\\srv\share\x"), (r"\\srv\share", "\\", "x"));
        assert_eq!(splitroot(r"\\?\UNC\srv\share\x"), (r"\\?\UNC\srv\share", "\\", "x"));
        assert!(isabs(r"C:\x") && isabs("C:/x") && isabs(r"\\srv\s") && !isabs(r"\x") && !isabs("C:x"));
        assert_eq!(normpath(r"C:\AI\llama b1\sub\..\.\x.exe"), r"C:\AI\llama b1\x.exe");
        assert_eq!(normpath(r"C:\..\x"), r"C:\x");
        assert_eq!(normpath(r"..\..\x"), r"..\..\x");
        assert_eq!(normpath(""), ".");
        assert_eq!(split(r"C:\AI\x.exe"), (r"C:\AI".into(), "x.exe".into()));
        assert_eq!(split(r"C:\x.exe"), (r"C:\".into(), "x.exe".into()));
        assert_eq!(dirname(r"C:\AI\\\x"), r"C:\AI");
        assert_eq!(normcase("C:/ÄI/İx"), "c:\\äi\\İx");
    }
}
