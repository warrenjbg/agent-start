//! Toasts through the native WinRT ToastNotificationManager (Python started a hidden PowerShell with the XML in the
//! environment). No shell, no child process: the XML from core::toasts::build_xml is loaded into an XmlDocument as
//! data and shown. Never panics; false when Windows refused.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agent_start_core::toasts::{ToastAction, build_action_xml, build_xml};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, IInspectable, Interface};

fn init_winrt() {
    keep_mta();
    // SAFETY: per-thread initialisation; an "already initialised" answer is fine (the result is ignored)
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
}

fn load(xml: &str) -> windows::core::Result<XmlDocument> {
    init_winrt();
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    Ok(doc)
}

/// Show one toast. `app_id` is the AUMID (the installed build's Start-menu shortcut carries it).
pub fn show(title: &str, msg: &str, app_id: &str, icon: &str, buttons: &[(&str, &str)], launch: &str) -> bool {
    let xml = build_xml(title, msg, icon, buttons, launch, &|p| std::path::Path::new(p).is_file());
    let shown = (|| -> windows::core::Result<()> {
        let doc = load(&xml)?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)
    })();
    if let Err(e) = &shown {
        eprintln!("toast not shown: {e}");
    }
    shown.is_ok()
}

/// What a click on an action toast is handed to (any thread; it must only pass the action on).
pub type OnAction = Arc<dyn Fn(ToastAction) + Send + Sync>;

/// The action toasts shown last: each keeps its Activated handler registered while the app runs. Bounded: an older
/// toast's popup is long gone, and a click on it in the notification centre then does nothing.
const KEEP: usize = 16;
static SHOWN: Mutex<VecDeque<ToastNotification>> = Mutex::new(VecDeque::new());

/// The Activated handler is called in the process's multithreaded apartment: kept alive for the app's lifetime
/// (not only while the thread that showed the toast is initialised).
fn keep_mta() {
    static MTA: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    MTA.get_or_init(|| {
        // SAFETY: no arguments; the cookie is deliberately never released (the MTA lives as long as the app)
        if let Err(e) = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() } {
            eprintln!("toasts: the COM apartment for toast clicks could not be kept: {e}");
        }
    });
}

/// The action a click came back with: the toast's own arguments, accepted only when they are exactly one of
/// [`ToastAction`]'s (anything else, unreadable included, is None and nothing happens).
pub fn decode(args: Option<&IInspectable>) -> Option<ToastAction> {
    let a: ToastActivatedEventArgs = args?.cast().ok()?;
    let text = a.Arguments().ok()?;
    ToastAction::from_arg(&String::from_utf16_lossy(&text))
}

/// Show one toast of the running app: its buttons and a click on the toast itself come back to `on_action`
/// (ToastNotification.Activated, in this process; no protocol, no second launch). Once the app has exited a click
/// reaches nothing: the toast names no program to start. Never panics; false when Windows refused.
pub fn show_actions(title: &str, msg: &str, app_id: &str, buttons: &[(&str, ToastAction)], on_action: OnAction)
    -> bool {
    let xml = build_action_xml(title, msg, "", buttons, &|_| false);
    let shown = (|| -> windows::core::Result<()> {
        let doc = load(&xml)?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        let handler = TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, args| {
            if let Some(a) = decode(args.as_ref()) {
                // a Windows thread-pool thread: a panic must not cross back into COM (it would end the app)
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_action(a)));
            }
            Ok(())
        });
        toast.Activated(&handler)?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)?;
        let mut kept = SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.push_back(toast);
        while kept.len() > KEEP {
            kept.pop_front();
        }
        Ok(())
    })();
    if let Err(e) = &shown {
        eprintln!("toast not shown: {e}");
    }
    shown.is_ok()
}

/// Tests: what Windows' XML parser reads back from the toast XML (the texts, then 'label|url' per button). Shows
/// nothing.
pub fn echo(title: &str, msg: &str, buttons: &[(&str, &str)]) -> windows::core::Result<Vec<String>> {
    read_back(&build_xml(title, msg, "", buttons, "", &|_| false))
}

/// Tests: [`echo`] for an action toast, then 'type|launch' of the toast and 'type' per button. Shows nothing.
pub fn echo_actions(title: &str, msg: &str, buttons: &[(&str, ToastAction)]) -> windows::core::Result<Vec<String>> {
    let xml = build_action_xml(title, msg, "", buttons, &|_| false);
    let mut out = read_back(&xml)?;
    let doc = load(&xml)?;
    let attr = |el: &windows::Data::Xml::Dom::XmlElement, k: &str| -> windows::core::Result<String> {
        Ok(String::from_utf16_lossy(&el.GetAttribute(&HSTRING::from(k))?))
    };
    let root = doc.DocumentElement()?;
    out.push(format!("{}|{}", attr(&root, "activationType")?, attr(&root, "launch")?));
    let acts = doc.GetElementsByTagName(&HSTRING::from("action"))?;
    for i in 0..acts.Length()? {
        let el: windows::Data::Xml::Dom::XmlElement = acts.Item(i)?.cast()?;
        out.push(attr(&el, "activationType")?);
    }
    Ok(out)
}

fn read_back(xml: &str) -> windows::core::Result<Vec<String>> {
    let doc = load(xml)?;
    let mut out = Vec::new();
    let texts = doc.GetElementsByTagName(&HSTRING::from("text"))?;
    for i in 0..texts.Length()? {
        out.push(String::from_utf16_lossy(&texts.Item(i)?.InnerText()?));
    }
    let acts = doc.GetElementsByTagName(&HSTRING::from("action"))?;
    for i in 0..acts.Length()? {
        let el: windows::Data::Xml::Dom::XmlElement = acts.Item(i)?.cast()?;
        out.push(format!(
            "{}|{}",
            String::from_utf16_lossy(&el.GetAttribute(&HSTRING::from("content"))?),
            String::from_utf16_lossy(&el.GetAttribute(&HSTRING::from("arguments"))?)
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::toasts::clean;

    #[test]
    fn hostile_text_reads_back_verbatim() {
        // tests/test_toasts.py: nothing in a title or message is evaluated; Windows' own parser reads it back
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "zzz".into());
        for t in [
            "$(7*6) PROBE $env:USERNAME",
            "Cash$Grab `whoami` \"@ quotes \"",
            "<b>bold</b> & ]]> <![CDATA[ x ]]>",
            "'; Remove-Item C:\\nope; '",
            "@\"\n$(1+1)\n\"@",
            "ELDEN RING™ — ünïcødé 日本語",
        ] {
            let msg = format!("{t} started while Strata is running (~49 GB).");
            let out = echo(t, &msg, &[("Turn off Strata", "agentstart://game-off")]).expect("XmlDocument");
            assert_eq!(out.len(), 3, "{out:?}");
            assert_eq!(out[0], clean(t, 120), "title verbatim");
            assert_eq!(out[1], clean(&msg, 300), "message verbatim");
            assert_eq!(out[2], "Turn off Strata|agentstart://game-off");
            assert!(!out[0].contains("42") && !out[0].contains(&user), "nothing evaluated: {}", out[0]);
        }
    }

    #[test]
    fn action_toasts_read_back_with_only_their_actions() {
        let t = "<b>Game</b> $(7*6) & ]]>";
        let b = [("Turn off Strata", ToastAction::GameOff), ("Not a game", ToastAction::NotGame)];
        let out = echo_actions(t, "msg", &b).expect("XmlDocument");
        assert_eq!(out, vec![
            clean(t, 120),
            "msg".to_string(),
            "Turn off Strata|agent-start-action:game-off".to_string(),
            "Not a game|agent-start-action:not-game".to_string(),
            "foreground|agent-start-action:open".to_string(),
            "foreground".to_string(),
            "foreground".to_string(),
        ]);
        let out = echo_actions("Closed", "Turn on?", &[("Turn on Strata", ToastAction::ResumeOn)]).unwrap();
        assert_eq!(out[2], "Turn on Strata|agent-start-action:resume-on");
    }

    #[test]
    fn a_click_without_readable_arguments_does_nothing() {
        assert_eq!(decode(None), None);
        // an object that is not a ToastActivatedEventArgs (a toast's own XML document) is not an action
        let doc = load("<toast/>").expect("XmlDocument");
        let other: IInspectable = doc.cast().unwrap();
        assert_eq!(decode(Some(&other)), None);
    }
}
