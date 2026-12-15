//! The single-instance hand-over (main.py's parse_protocol and its named events): what a second launch asks the
//! running app to do. Only a fixed allow-list exists; nothing from the command line is passed on as text. A second
//! launch fires one of the named events below and exits; the running app maps the event back to its action.
//!
//! The mutex and event names are the Python app's, so the two hand over to each other: a toast the Python app
//! left behind (`agentstart://game-off`) reaches a running Rust app, and the installer's AppMutex sees it.

/// The single-instance mutex (installer: AppMutex=AgentStart.Singleton).
pub const MUTEX: &str = "AgentStart.Singleton";
pub const SCHEME: &str = "agentstart";

/// What a second launch can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// bring the window forward (a plain second start, or any agentstart: URL not on the list)
    Show,
    /// the game / memory toast's "Turn off"
    GameOff,
    /// the "closed" toast's "Turn on"
    ResumeOn,
    /// the game toast's "Not a game"
    NotGame,
}

impl Action {
    pub const ALL: [Action; 4] = [Action::Show, Action::GameOff, Action::ResumeOn, Action::NotGame];

    /// The named (auto-reset) event a second launch sets for this action.
    pub fn event(self) -> &'static str {
        match self {
            Action::Show => "AgentStart.Show",
            Action::GameOff => "AgentStart.GameOff",
            Action::ResumeOn => "AgentStart.ResumeOn",
            Action::NotGame => "AgentStart.NotGame",
        }
    }
}

/// The action of the first `agentstart:` argument: GameOff / ResumeOn / NotGame for exactly `game-off`,
/// `resume-on`, `not-game` (as `agentstart://verb`, `agentstart:verb` or `agentstart:///verb/`, any case, no
/// query); Show for any other agentstart: URL; None when no argument is one. Nothing else is read from it.
pub fn parse(args: &[String]) -> Option<Action> {
    let n = SCHEME.len() + 1;
    let a = args.iter().find(|a| a.get(..n).is_some_and(|p| p.eq_ignore_ascii_case(&format!("{SCHEME}:"))))?;
    let rest = &a[n..];
    // urlsplit: the fragment goes first, then the query; a query makes it a plain Show
    let rest = rest.split('#').next().unwrap_or("");
    if rest.contains('?') {
        return Some(Action::Show);
    }
    let verb = match rest.strip_prefix("//") {
        // netloc up to the next '/', else the path
        Some(after) => {
            let netloc = after.split('/').next().unwrap_or("");
            if netloc.is_empty() { after.trim_start_matches('/').to_string() } else { netloc.to_string() }
        }
        None => rest.trim_start_matches('/').to_string(),
    };
    Some(match verb.trim_matches('/').to_lowercase().as_str() {
        "game-off" => Action::GameOff,
        "resume-on" => Action::ResumeOn,
        "not-game" => Action::NotGame,
        _ => Action::Show,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &str) -> Option<Action> {
        parse(&["--x".to_string(), a.to_string()])
    }

    #[test]
    fn only_the_listed_verbs_act() {
        assert_eq!(p("agentstart://game-off"), Some(Action::GameOff));
        assert_eq!(p("AgentStart://Resume-On/"), Some(Action::ResumeOn));
        assert_eq!(p("agentstart:not-game"), Some(Action::NotGame));
        assert_eq!(p("agentstart:///game-off"), Some(Action::GameOff));
        assert_eq!(p("agentstart://game-off#x"), Some(Action::GameOff));
        // anything else only opens the window
        assert_eq!(p("agentstart://game-off?pid=4"), Some(Action::Show));
        assert_eq!(p("agentstart://delete-everything"), Some(Action::Show));
        assert_eq!(p("agentstart://game-off/extra"), Some(Action::GameOff), "netloc, as urlsplit reads it");
        assert_eq!(p("agentstart:"), Some(Action::Show));
        assert_eq!(p("agentstart://C:\\Windows\\cmd.exe"), Some(Action::Show));
        assert_eq!(p("https://example.com"), None);
        assert_eq!(parse(&["--tray".to_string()]), None);
        assert_eq!(Action::NotGame.event(), "AgentStart.NotGame");
    }
}
