//! The desktop notification after a recording, one `notify` on every OS. Fire-and-forget on its own thread; a failure (no
//! portal, no toast support, no osascript) is dropped because the window and the tray already show the state. No click
//! handler: opening the app shows the finished card.

/// Shows a notification with `title` and `body`. Never blocks and never panics.
pub fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
        let _ = show(&title, &body);
    });
}

/// Windows toast: the XML the toast is built from. Text is escaped, so a title with `<` or `&` shows as typed.
#[cfg(any(windows, test))]
pub(crate) fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(body)
    )
}

#[cfg(any(windows, test))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// macOS: arguments for `/usr/bin/osascript`. The script is fixed; the text goes in as argv (body first, then title), never
/// into the script source, so quotes and backslashes in a folder or ticket name cannot break it.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn mac_args(title: &str, body: &str) -> Vec<String> {
    [
        "-e",
        "on run argv",
        "-e",
        "display notification (item 1 of argv) with title (item 2 of argv)",
        "-e",
        "end run",
        body,
        title,
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(target_os = "linux")]
fn show(title: &str, body: &str) -> Result<(), String> {
    use crate::platform::paths::app_name;
    pollster::block_on(async {
        use ashpd::desktop::notification::{Notification, NotificationProxy};
        let p = NotificationProxy::new().await.map_err(|e| e.to_string())?;
        p.add_notification(app_name(), Notification::new(title).body(body)).await.map_err(|e| e.to_string())
    })
}

#[cfg(windows)]
const AUMID: &str = "recorder-gpui";

#[cfg(windows)]
fn show(title: &str, body: &str) -> Result<(), String> {
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    // SAFETY: plain COM initialisation for this worker thread; "already initialised" comes back as a result we ignore.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    register_aumid()?;
    let doc = XmlDocument::new().map_err(|e| e.to_string())?;
    doc.LoadXml(&HSTRING::from(toast_xml(title, body))).map_err(|e| e.to_string())?;
    let toast = ToastNotification::CreateToastNotification(&doc).map_err(|e| e.to_string())?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)).map_err(|e| e.to_string())?;
    notifier.Show(&toast).map_err(|e| e.to_string())
}

/// Windows toasts need the AUMID registered: `DisplayName` under `HKCU\Software\Classes\AppUserModelId\recorder-gpui`.
#[cfg(windows)]
fn register_aumid() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let sub = wide(&format!(r"Software\Classes\AppUserModelId\{AUMID}"));
    let name = wide("DisplayName");
    let value = wide(crate::platform::paths::app_name());
    // SAFETY: `value` is read for its byte length only; the key is closed on every path after it is opened.
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(|e| format!("notification: {e}"))?;
        let bytes = std::slice::from_raw_parts(value.as_ptr() as *const u8, value.len() * 2);
        let set = RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        let _ = RegCloseKey(key);
        set.ok().map_err(|e| format!("notification: {e}"))
    }
}

#[cfg(target_os = "macos")]
fn show(title: &str, body: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(mac_args(title, body))
        .output()
        .map_err(|e| format!("notification: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("notification: osascript exited with {}", out.status))
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn show(_title: &str, _body: &str) -> Result<(), String> {
    Err("notification: no backend on this OS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_xml_escapes_text() {
        let x = toast_xml("a<b", "c&\"d");
        assert!(x.contains("a&lt;b"), "{x}");
        assert!(x.contains("c&amp;&quot;d"), "{x}");
    }

    #[test]
    fn mac_args_pass_text_as_argv() {
        let (t, b) = ("Title text", "Body text");
        let a = mac_args(t, b);
        assert_eq!(&a[a.len() - 2..], &[b.to_string(), t.to_string()], "body first, then title, as argv");
        for s in &a[..a.len() - 2] {
            assert!(!s.contains(t) && !s.contains(b), "script element carries the text: {s}");
        }
    }
}
