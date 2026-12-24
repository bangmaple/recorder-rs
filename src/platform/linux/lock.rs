//! Is the screen locked or blanked? Asks whoever on this desktop can say.

use crate::platform::caps::{support, Capability, Support};
use ashpd::zbus;
use std::sync::OnceLock;
use std::time::Duration;

/// GNOME, then KDE and others, each on the session bus: (service, object); the service name is the interface too.
const SCREENSAVERS: [(&str, &str); 2] =
    [("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"), ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver")];

/// The connection is kept (a start or a tick must not dial the bus each time); a hung service costs half a second.
fn connect(cell: &'static OnceLock<zbus::Connection>, system: bool) -> Option<&'static zbus::Connection> {
    if let Some(c) = cell.get() {
        return Some(c);
    }
    let builder = if system { zbus::connection::Builder::system() } else { zbus::connection::Builder::session() };
    let new = pollster::block_on(builder.method_timeout(Duration::from_millis(500)).build()).ok()?;
    Some(cell.get_or_init(|| new))
}

fn call<B: serde::Serialize + zbus::zvariant::DynamicType>(c: &zbus::Connection, to: &str, path: &str, iface: &str, method: &str, body: &B) -> Option<zbus::message::Body> {
    pollster::block_on(c.call_method(Some(to), path, Some(iface), method, body)).ok().map(|m| m.body())
}

fn screensaver((name, path): (&str, &str)) -> Option<bool> {
    static BUS: OnceLock<zbus::Connection> = OnceLock::new();
    call(connect(&BUS, false)?, name, path, name, "GetActive", &())?.deserialize().ok()
}

/// logind's `LockedHint` of this user's graphical session (`auto`: ours, or the display session for a user service).
fn logind() -> Option<bool> {
    static BUS: OnceLock<zbus::Connection> = OnceLock::new();
    let args = ("org.freedesktop.login1.Session", "LockedHint");
    let body = call(connect(&BUS, true)?, "org.freedesktop.login1", "/org/freedesktop/login1/session/auto", "org.freedesktop.DBus.Properties", "Get", &args)?;
    let value: zbus::zvariant::OwnedVariant = body.deserialize().ok()?;
    bool::try_from(value).ok()
}

/// Any source saying so wins. No source at all: locked where unattended recordings run (`strip_here`, the desktop that
/// draws the lock screen over the strip must be able to say); elsewhere not, there is nothing unattended to stop.
fn any_locked(answers: &[Option<bool>], strip_here: bool) -> bool {
    answers.contains(&Some(true)) || (strip_here && answers.iter().all(Option::is_none))
}

/// The screen is locked or blanked, so nothing of ours can be seen.
pub fn session_locked() -> bool {
    let [gnome, other] = SCREENSAVERS.map(screensaver);
    any_locked(&[gnome, other, logind()], support(Capability::RecIndicator) == Support::Yes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_source_saying_locked_wins_and_silence_is_a_lock_only_where_there_is_a_strip() {
        assert!(any_locked(&[None, Some(true), Some(false)], false));
        assert!(any_locked(&[Some(false), None, Some(true)], true));
        assert!(!any_locked(&[Some(false), None, Some(false)], true));
        assert!(!any_locked(&[None, None, None], false));
        // where unattended recordings run (there is a strip), nobody answering is not "unlocked"
        assert!(any_locked(&[None, None, None], true));
    }

    /// On a real desktop only (`--ignored --nocapture`): what each source answers right now.
    #[test]
    #[ignore = "asks the real session and system bus"]
    fn live_sources() {
        println!("screensavers {:?}, logind {:?}", SCREENSAVERS.map(screensaver), logind());
    }
}
