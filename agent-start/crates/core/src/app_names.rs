//! An app's name the way people write it ("Brave Browser", "Steam", "Visual Studio Code") for the close-apps list,
//! from its exe's version info, falling back to the process name. Display text only: never part of a command, never
//! used to match or pick a process.

/// Version strings longer than this are not names (a description sentence).
const MAX: usize = 32;

fn clean(s: &str) -> Option<String> {
    let t: String = s
        .chars()
        .filter(|c| !matches!(c, '®' | '™' | '©'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty() && t.chars().count() <= MAX && t.chars().any(char::is_alphabetic)).then_some(t)
}

fn stem(process: &str) -> String {
    let base = process.rsplit(['\\', '/']).next().unwrap_or(process).trim();
    let low = base.to_lowercase();
    match low.strip_suffix(".exe") {
        Some(_) => base[..base.len() - 4].to_string(),
        None => base.to_string(),
    }
}

/// The name to show. A version string counts only when it names the same program as the process (its exe name
/// is in it, ignoring case and spaces: "steam" in "Steam", "code" in "Visual Studio Code"), so a generic product
/// ("Microsoft Windows Operating System" for explorer.exe) is not shown for it. The product name is preferred (it
/// is the shorter brand: Steam's description is "Steam Client Bootstrapper"), then the description; otherwise
/// the process name with its first letter raised ("explorer" -> "Explorer"); "unknown" for nothing usable.
pub fn display_name(process: &str, product: Option<&str>, description: Option<&str>) -> String {
    let stem = stem(process);
    let key: String = stem.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    let names = |s: &String| {
        let flat: String = s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
        !key.is_empty() && flat.contains(&key)
    };
    if let Some(n) = [product, description].into_iter().flatten().filter_map(clean).find(names) {
        return n;
    }
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => "unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_people_use() {
        // the strings these exes carry
        assert_eq!(display_name("brave.exe", Some("Brave Browser"), Some("Brave Browser")), "Brave Browser");
        assert_eq!(display_name("steam.exe", Some("Steam"), Some("Steam Client Bootstrapper")), "Steam");
        assert_eq!(display_name("Spotify.exe", Some("Spotify"), Some("Spotify")), "Spotify");
        assert_eq!(display_name("Code.exe", Some("Visual Studio Code"), Some("Visual Studio Code")),
                   "Visual Studio Code");
        assert_eq!(display_name("chrome.exe", Some("Google Chrome"), Some("Google Chrome")), "Google Chrome");
        // a generic product that does not name the exe: the description that does
        assert_eq!(display_name("explorer.exe", Some("Microsoft® Windows® Operating System"),
                                Some("Windows Explorer")), "Windows Explorer");
        // neither names it: the process name, raised
        assert_eq!(display_name("explorer.exe", Some("Microsoft® Windows® Operating System"), None), "Explorer");
        assert_eq!(display_name("msedge.exe", Some("Microsoft Edge"), Some("Microsoft Edge")), "Msedge");
        // the description when only it names the program
        assert_eq!(display_name("discord.exe", Some("Electron"), Some("Discord")), "Discord");
    }

    #[test]
    fn junk_is_not_a_name() {
        assert_eq!(display_name("notepad.exe", None, None), "Notepad");
        assert_eq!(display_name("tool.exe", Some(""), Some("   ")), "Tool");
        assert_eq!(display_name("tool.exe", Some("1.0.0.0"), None), "Tool", "no letters");
        let long = "Tool that does a great many things for a great many people";
        assert_eq!(display_name("tool.exe", Some(long), None), "Tool", "a sentence is not a name");
        assert_eq!(display_name("tool.exe", Some("Tool\u{7}\nPro"), None), "Tool Pro", "control characters go");
        assert_eq!(display_name("C:\\Apps\\TOOL.EXE", None, None), "TOOL");
        assert_eq!(display_name("", Some("Anything"), None), "unknown");
        assert_eq!(display_name("x.exe", Some("Xylophone ™"), None), "Xylophone");
    }
}
