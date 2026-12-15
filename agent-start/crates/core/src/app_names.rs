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

/// Build words that end some exe names ("EOSOverlayRenderer-Win64-Shipping"): not part of the name people use.
const BUILD_WORDS: [&str; 8] = ["win32", "win64", "x64", "x86", "amd64", "arm64", "shipping", "release"];

/// A one-word name the way people write it: build words at the end dropped ("-Win64-Shipping"), the joins as spaces,
/// and a word that starts with a capital split at its inner capitals ("EpicGamesLauncher" -> "Epic Games Launcher",
/// "EOSOverlayRenderer" -> "EOS Overlay Renderer"); a word that starts in lower case ("msedge", "iCUE") is kept.
/// The first letter raised. Empty for nothing usable.
fn pretty(word: &str) -> String {
    let mut parts: Vec<&str> = word.split(['-', '_', '.', ' ']).filter(|p| !p.is_empty()).collect();
    while parts.len() > 1 && parts.last().is_some_and(|p| BUILD_WORDS.contains(&p.to_lowercase().as_str())) {
        parts.pop();
    }
    let split = |p: &str| -> String {
        let cs: Vec<char> = p.chars().collect();
        if !cs.first().is_some_and(|c| c.is_uppercase()) {
            return p.to_string();
        }
        let mut out = String::new();
        for (i, &c) in cs.iter().enumerate() {
            if i > 0 && c.is_uppercase() {
                let prev = cs[i - 1];
                let next_lower = cs.get(i + 1).is_some_and(|n| n.is_lowercase());
                if prev.is_lowercase() || (prev.is_uppercase() && next_lower) {
                    out.push(' ');
                }
            }
            out.push(c);
        }
        out
    };
    let joined = parts.iter().map(|p| split(p)).collect::<Vec<_>>().join(" ");
    let mut c = joined.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The name to show. A version string counts only when it names the same program as the process (its exe name
/// is in it, ignoring case and spaces: "steam" in "Steam", "code" in "Visual Studio Code"), so a generic product
/// ("Microsoft Windows Operating System" for explorer.exe) is not shown for it. The product name is preferred (it
/// is the shorter brand: Steam's description is "Steam Client Bootstrapper"), then the description; a one-word
/// string is written out ("EpicGamesLauncher" -> "Epic Games Launcher"). Otherwise the process name, written out
/// the same way ("explorer" -> "Explorer", "EOSOverlayRenderer-Win64-Shipping" -> "EOS Overlay Renderer");
/// "unknown" for nothing usable.
pub fn display_name(process: &str, product: Option<&str>, description: Option<&str>) -> String {
    let stem = stem(process);
    let key: String = stem.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    let names = |s: &String| {
        let flat: String = s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
        !key.is_empty() && flat.contains(&key)
    };
    if let Some(n) = [product, description].into_iter().flatten().filter_map(clean).find(names) {
        return if n.contains(' ') { n } else { pretty(&n) };
    }
    let p = pretty(&stem);
    if p.is_empty() { "unknown".into() } else { p }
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
    fn exe_style_names_are_written_out() {
        // as the owner's PC has them: the launcher says "Unreal Engine" / "EpicGamesLauncher", the overlay nothing
        let epic = r"C:\Program Files\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe";
        assert_eq!(display_name(epic, Some("Unreal Engine"), Some("EpicGamesLauncher")), "Epic Games Launcher");
        assert_eq!(display_name("EpicGamesLauncher", None, None), "Epic Games Launcher", "the process name alone");
        assert_eq!(display_name("EOSOverlayRenderer-Win64-Shipping.exe", None, None), "EOS Overlay Renderer");
        // not split: a lower-case start, digits, a single word (the first letter raised, as before)
        assert_eq!(display_name("iCUE.exe", None, None), "ICUE");
        assert_eq!(display_name("Cyberpunk2077.exe", None, None), "Cyberpunk2077");
        assert_eq!(display_name("obs64.exe", None, None), "Obs64");
        assert_eq!(display_name("x64.exe", None, None), "X64", "a build word alone is the name");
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
