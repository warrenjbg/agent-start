//! Toasts through the native WinRT ToastNotificationManager (Python started a hidden PowerShell with the XML in the
//! environment). No shell, no child process: the XML from core::toasts::build_xml is loaded into an XmlDocument as
//! data and shown. Never panics; false when Windows refused.

use agent_start_core::toasts::build_xml;
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::{HSTRING, Interface};

fn init_winrt() {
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

/// Tests: what Windows' XML parser reads back from the toast XML (the texts, then 'label|url' per button). Shows
/// nothing.
pub fn echo(title: &str, msg: &str, buttons: &[(&str, &str)]) -> windows::core::Result<Vec<String>> {
    let doc = load(&build_xml(title, msg, "", buttons, "", &|_| false))?;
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
}
