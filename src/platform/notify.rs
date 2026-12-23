//! The desktop notification after a recording, one `notify` on every OS. Fire-and-forget on its own thread; a failure (no
//! notification service, no toast support, no osascript) is dropped because the window and the tray already show the state. No click
//! handler: opening the app shows the finished card.

/// The app's id on Linux: the window's `app_id`, the notification's `desktop-entry` and the name of the packaged
/// `.desktop` file. It needs a dot.
pub const APP_ID: &str = "rs.recorder.Gpui";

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

/// `org.freedesktop.Notifications.Notify` arguments: app name, replaces id, icon, summary, body, actions, hints, timeout.
#[cfg(target_os = "linux")]
type Message<'a> = (&'a str, u32, &'a str, &'a str, &'a str, Vec<&'a str>, std::collections::HashMap<&'a str, ashpd::zbus::Variant<'a>>, i32);

#[cfg(target_os = "linux")]
fn message<'a>(title: &'a str, body: &'a str) -> Message<'a> {
    let hints = std::collections::HashMap::from([("desktop-entry", APP_ID.into())]);
    ("recorder-rs", 0, "recorder-rs", title, body, Vec::new(), hints, -1)
}

/// The process's one session-bus connection, never closed: GNOME destroys an app's notifications the moment their
/// sender leaves the bus (notificationDaemon.js `_onNameVanished`).
#[cfg(target_os = "linux")]
fn bus() -> Result<&'static ashpd::zbus::Connection, ashpd::zbus::Error> {
    static BUS: std::sync::OnceLock<ashpd::zbus::Connection> = std::sync::OnceLock::new();
    if let Some(bus) = BUS.get() {
        return Ok(bus);
    }
    let new = pollster::block_on(ashpd::zbus::Connection::session())?;
    Ok(BUS.get_or_init(|| new))
}

/// The freedesktop service, not the portal: the portal takes the app id from how the process was started (an AppImage or
/// a plain binary has none), and GNOME then drops the notification without telling the sender.
#[cfg(target_os = "linux")]
fn show(title: &str, body: &str) -> Result<(), String> {
    let name = "org.freedesktop.Notifications";
    bus()
        .and_then(|bus| pollster::block_on(bus.call_method(Some(name), "/org/freedesktop/Notifications", Some(name), "Notify", &message(title, body))))
        .map(drop)
        .map_err(|e| format!("notification: {e}"))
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_notification_names_the_dotted_app_id() {
        use ashpd::zbus::Variant;
        let (app, _, _, summary, body, _, hints, _) = message("T", "B");
        assert_eq!((app, summary, body), ("recorder-rs", "T", "B"));
        assert_eq!(hints.get("desktop-entry"), Some(&Variant::from(APP_ID)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_sender_stays_on_the_bus() {
        // no session bus (CI): nothing to check. Connecting shows no notification.
        let Ok(first) = bus() else { return };
        assert_eq!(first.unique_name(), bus().unwrap().unique_name());
    }

    #[test]
    fn the_packaged_desktop_file_is_named_after_the_app_id() {
        // GNOME refuses an id without a dot (Gio.Application.id_is_valid)
        assert!(APP_ID.contains('.'), "{APP_ID}");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/linux");
        assert!(root.join(format!("{APP_ID}.desktop")).is_file());
        for f in ["appimage.sh", "recorder-rs.spec", "recorder-rs.metainfo.xml"] {
            let text = std::fs::read_to_string(root.join(f)).unwrap();
            assert!(text.contains(&format!("{APP_ID}.desktop")), "{f}");
        }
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
