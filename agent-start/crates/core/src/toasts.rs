//! The toast XML (port of `toasts.build_xml`). Python handed the XML to a constant PowerShell script through the
//! environment; the Rust app shows it with the native WinRT ToastNotificationManager (system::toasts), so no shell is
//! involved at all. Every user-visible string is XML-escaped, every attribute cleaned and quoted.

pub const MAX_TEXT: usize = 300;
/// A launch / button URL or an icon path longer than this is left out, not cut.
pub const MAX_ATTR: usize = 1024;

/// Python's `str.isprintable()` for one char: not a control, format, separator (other than the space), private-use
/// or non-character code point. Unassigned code points (Python: not printable) are not known here and count as
/// printable; for XML only the control characters matter, and those are exact.
pub fn py_isprintable(c: char) -> bool {
    let u = c as u32;
    if c == ' ' {
        return true;
    }
    if c.is_control() {
        return false;
    }
    let zs = matches!(u, 0xA0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000 | 0x2028 | 0x2029);
    let cf = matches!(
        u,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
            | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
            | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
    );
    let co = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    let nonchar = matches!(u, 0xFDD0..=0xFDEF) || (u & 0xFFFE) == 0xFFFE;
    !(zs || cf || co || nonchar)
}

/// Printable text only (control characters break the XML), bounded length (in chars, like Python).
pub fn clean(s: &str, limit: usize) -> String {
    let t: String = s.chars().map(|c| if py_isprintable(c) { c } else { ' ' }).collect();
    if t.chars().count() <= limit {
        t
    } else {
        let mut out: String = t.chars().take(limit.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// An attribute value (a URL, a file path): non-printable characters removed, NOT shortened - a cut URL or path
/// would point somewhere else, so one longer than MAX_ATTR becomes '' and is left out.
pub fn clean_attr(s: &str) -> String {
    let t: String = s.chars().filter(|&c| py_isprintable(c)).collect();
    let t = crate::pyutil::py_strip(&t);
    if t.chars().count() <= MAX_ATTR { t.to_string() } else { String::new() }
}

/// xml.sax.saxutils.escape
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('>', "&gt;").replace('<', "&lt;")
}

/// xml.sax.saxutils.quoteattr
pub fn quoteattr(s: &str) -> String {
    let mut d = escape(s).replace('\n', "&#10;").replace('\r', "&#13;").replace('\t', "&#9;");
    if d.contains('"') {
        if d.contains('\'') {
            d = format!("\"{}\"", d.replace('"', "&quot;"));
        } else {
            d = format!("'{d}'");
        }
    } else {
        d = format!("\"{d}\"");
    }
    d
}

/// Toast XML. `icon_exists` says whether the (cleaned) icon path is a file; a button, launch or icon left empty by
/// cleaning is left out.
pub fn build_xml(
    title: &str,
    msg: &str,
    icon: &str,
    buttons: &[(&str, &str)],
    launch: &str,
    icon_exists: &dyn Fn(&str) -> bool,
) -> String {
    let launch = clean_attr(launch);
    let icon = clean_attr(icon);
    let mut head = String::from("<toast duration=\"short\"");
    if !launch.is_empty() {
        head.push_str(&format!(" activationType=\"protocol\" launch={}", quoteattr(&launch)));
    }
    head.push('>');
    let img = if !icon.is_empty() && icon_exists(&icon) {
        format!("<image placement=\"appLogoOverride\" src={}/>", quoteattr(&icon))
    } else {
        String::new()
    };
    let acts: String = buttons
        .iter()
        .map(|(label, url)| (label, clean_attr(url)))
        .filter(|(_, url)| !url.is_empty())
        .map(|(label, url)| {
            format!(
                "<action content={} activationType=\"protocol\" arguments={}/>",
                quoteattr(&clean(label, 40)),
                quoteattr(&url)
            )
        })
        .collect();
    let mut out = head;
    out.push_str("<visual><binding template=\"ToastGeneric\">");
    out.push_str(&img);
    out.push_str(&format!("<text>{}</text><text>{}</text>", escape(&clean(title, 120)), escape(&clean(msg, MAX_TEXT))));
    out.push_str("</binding></visual>");
    if !acts.is_empty() {
        out.push_str(&format!("<actions>{acts}</actions>"));
    }
    out.push_str("</toast>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;

    #[test]
    fn golden_build_xml() {
        let g = golden::load("toasts");
        let mut n = 0;
        for c in g["cases"].as_array().unwrap() {
            let s = |k: &str| c[k].as_str().unwrap().to_string();
            let buttons: Vec<(String, String)> = c["buttons"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| (b[0].as_str().unwrap().into(), b[1].as_str().unwrap().into()))
                .collect();
            let bref: Vec<(&str, &str)> = buttons.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let icon_file = s("icon_file");
            let xml = build_xml(&s("title"), &s("msg"), &s("icon"), &bref, &s("launch"), &|p| p == icon_file);
            assert_eq!(xml, s("xml"), "{c}");
            assert_eq!(clean(&s("title"), 120), s("clean_title"));
            n += 1;
        }
        assert!(n > 30);
    }

    #[test]
    fn hostile_text_is_data() {
        let x = build_xml("a & b", "c < d", "", &[("x\"y", "agentstart://game-off")], "agentstart://show", &|_| false);
        assert!(x.contains("a &amp; b") && x.contains("c &lt; d") && x.contains("content='x\"y'"), "{x}");
        assert!(x.contains("launch=\"agentstart://show\"") && x.contains("activationType=\"protocol\""));
        assert_eq!(clean("a\u{0}b\u{1b}c", 300), "a b c");
        assert_eq!(clean(&"x".repeat(1000), MAX_TEXT).chars().count(), MAX_TEXT);
        let go = [("Go", "agentstart://game-off\u{0}\u{1b}\n&x=1")];
        let x = build_xml("t", "m", "", &go, "agentstart://show\r\n\u{7}", &|_| false);
        assert!(!x.contains('\u{0}') && !x.contains('\n') && !x.contains("&#10;") && x.contains("&amp;x=1"), "{x}");
        let long = format!("agentstart://{}", "a".repeat(2000));
        let x = build_xml("t", "m", "", &[("Long", &long), ("Ok", "agentstart://ok")], &long, &|_| true);
        assert!(!x.contains("launch=") && x.matches("<action ").count() == 1, "{x}");
        assert!(!build_xml("t", "m", "", &[("Empty", "\u{0}\u{1}")], "", &|_| true).contains("<action"));
    }
}
