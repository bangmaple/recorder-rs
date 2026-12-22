//! xdg-desktop-portal GlobalShortcuts backend: binds record/pause/shot/region and turns `Activated` signals into
//! `HotAction`s. Wayland has no global key grab, so the compositor owns the trigger and tells the user which one it chose.
use crate::platform::paths::app_name;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

/// Mirrors `app::hotkey::HotAction`, variant for variant; the caller maps between the two (`app::hotkey::from_portal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotAction {
    Record,
    Pause,
    Shot,
    RegionShot,
}

/// Status text when there is no shortcut service: the CLI and the window still work.
pub const SHORTCUTS_UNAVAILABLE: &str =
    "Global shortcuts are not available on this desktop. Use the window, or bind a key to: recorder-rs --toggle"; // tr
const L_RECORD: &str = "Record"; // tr
const L_PAUSE: &str = "Pause"; // tr
const L_SHOT: &str = "Screenshot"; // tr
const L_REGION: &str = "Region screenshot"; // tr

/// Portal shortcut ids, descriptions (shown by the compositor) and preferred triggers, in display order.
const ACTIONS: [(&str, HotAction, &str, &str); 4] = [
    ("record", HotAction::Record, L_RECORD, "F12"),
    ("pause", HotAction::Pause, L_PAUSE, "SHIFT+F12"),
    ("shot", HotAction::Shot, L_SHOT, "CTRL+F12"),
    ("region", HotAction::RegionShot, L_REGION, "CTRL+SHIFT+F12"),
];

/// The id a shortcut is bound under: the Slint app keeps the plain ids it has always bound, any other app name
/// prefixes its own so the two do not share triggers.
pub fn portal_id(app: &str, id: &str) -> String {
    if app == "recorder-rs" {
        id.to_string()
    } else {
        format!("{app}-{id}")
    }
}

pub fn action_for_id(id: &str) -> Option<HotAction> {
    let id = id.strip_prefix(app_name()).and_then(|r| r.strip_prefix('-')).unwrap_or(id);
    ACTIONS.iter().find(|a| a.0 == id).map(|a| a.1)
}

/// A shortcut the portal accepted; `trigger` is the compositor's own description, shown verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub action: HotAction,
    pub trigger: String,
}

/// One line per bound action, "<label>: <trigger>", for the settings page.
pub fn settings_text(bound: &[Bound]) -> String {
    use crate::i18n::tr;
    bound
        .iter()
        .filter_map(|b| {
            let a = ACTIONS.iter().find(|a| a.1 == b.action)?;
            Some(format!("{}: {}", tr(a.2), b.trigger))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub trait ShortcutBackend {
    fn bind(&mut self) -> Result<Vec<Bound>, String>;
    /// The stream of activations. Only the first call gets the live receiver; later calls get a closed one.
    fn events(&self) -> Receiver<HotAction>;
}

/// What the portal client must do; the real one is ashpd, tests use a fake.
pub trait ShortcutPortal: Send {
    /// `wanted`: (id, description, preferred trigger). Returns (id, trigger description) per accepted shortcut.
    fn bind(&mut self, wanted: &[(&str, &str, &str)]) -> Result<Vec<(String, String)>, String>;
    /// Shortcut ids as the compositor reports them activated.
    fn activations(&mut self) -> Receiver<String>;
}

pub struct PortalShortcuts {
    client: Box<dyn ShortcutPortal>,
    tx: Sender<HotAction>,
    rx: Mutex<Option<Receiver<HotAction>>>,
}

impl PortalShortcuts {
    pub fn new(client: Box<dyn ShortcutPortal>) -> Self {
        let (tx, rx) = channel();
        Self { client, tx, rx: Mutex::new(Some(rx)) }
    }
}

impl ShortcutBackend for PortalShortcuts {
    fn bind(&mut self) -> Result<Vec<Bound>, String> {
        let ids: Vec<String> = ACTIONS.iter().map(|a| portal_id(app_name(), a.0)).collect();
        let wanted: Vec<(&str, &str, &str)> = ids.iter().zip(&ACTIONS).map(|(id, a)| (id.as_str(), a.2, a.3)).collect();
        let accepted = self.client.bind(&wanted)?;
        let act = self.client.activations();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for id in act {
                if let Some(a) = action_for_id(&id) {
                    if tx.send(a).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(accepted
            .into_iter()
            .filter_map(|(id, trigger)| Some(Bound { action: action_for_id(&id)?, trigger }))
            .collect())
    }
    fn events(&self) -> Receiver<HotAction> {
        self.rx.lock().unwrap().take().unwrap_or_else(|| channel().1)
    }
}

/// No shortcut service: `bind` says why, `events` never fires.
pub struct Unavailable(pub String);

impl ShortcutBackend for Unavailable {
    fn bind(&mut self) -> Result<Vec<Bound>, String> {
        Err(self.0.clone())
    }
    fn events(&self) -> Receiver<HotAction> {
        channel().1
    }
}

/// The real portal client. `bind` blocks until the compositor's dialog is answered: call it off the UI thread. The
/// portal session lives on a detached worker thread that forwards `Activated` signals until the receiver is dropped.
#[derive(Default)]
pub struct AshpdShortcuts {
    act: Option<Receiver<String>>,
}

impl AshpdShortcuts {
    pub fn new() -> Self {
        Self::default()
    }
}

async fn run_session(
    wanted: Vec<(String, String, String)>,
    ready: Sender<Result<Vec<(String, String)>, String>>,
    act: Sender<String>,
) -> Result<(), String> {
    use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
    use ashpd::desktop::CreateSessionOptions;
    use ashpd::zbus::export::futures_core::Stream;
    use std::pin::Pin;
    let gs = GlobalShortcuts::new().await.map_err(|e| e.to_string())?;
    // subscribe before binding so no activation is missed
    let mut sig = Box::pin(gs.receive_activated().await.map_err(|e| e.to_string())?);
    let session = gs.create_session(CreateSessionOptions::default()).await.map_err(|e| e.to_string())?;
    let new: Vec<NewShortcut> = wanted
        .iter()
        .map(|(id, desc, trig)| NewShortcut::new(id.as_str(), desc.as_str()).preferred_trigger(trig.as_str()))
        .collect();
    let req = gs
        .bind_shortcuts(&session, &new, None, BindShortcutsOptions::default())
        .await
        .map_err(|e| e.to_string())?;
    let bound = req.response().map_err(|e| e.to_string())?;
    let list = bound.shortcuts().iter().map(|s| (s.id().to_string(), s.trigger_description().to_string())).collect();
    let _ = ready.send(Ok(list));
    while let Some(a) = std::future::poll_fn(|cx| Pin::new(&mut sig).poll_next(cx)).await {
        if act.send(a.shortcut_id().to_string()).is_err() {
            break;
        }
    }
    let _ = session.close().await;
    Ok(())
}

impl ShortcutPortal for AshpdShortcuts {
    fn bind(&mut self, wanted: &[(&str, &str, &str)]) -> Result<Vec<(String, String)>, String> {
        let wanted: Vec<_> = wanted.iter().map(|w| (w.0.to_string(), w.1.to_string(), w.2.to_string())).collect();
        let (ready_tx, ready_rx) = channel();
        let (act_tx, act_rx) = channel();
        let fail = ready_tx.clone();
        std::thread::spawn(move || {
            if let Err(e) = pollster::block_on(run_session(wanted, ready_tx, act_tx)) {
                let _ = fail.send(Err(e));
            }
        });
        let out = ready_rx.recv().map_err(|_| "the shortcut worker stopped".to_string())??;
        self.act = Some(act_rx);
        Ok(out)
    }
    fn activations(&mut self) -> Receiver<String> {
        self.act.take().unwrap_or_else(|| channel().1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Real-desktop spike (M-L4): opens the compositor's shortcut dialog. Never run by default.
    #[test]
    #[ignore = "opens the real GlobalShortcuts dialog; set RECORDER_PORTAL=1"]
    fn shortcuts_spike() {
        if std::env::var("RECORDER_PORTAL").is_err() {
            return;
        }
        let mut p = PortalShortcuts::new(Box::new(AshpdShortcuts::new()));
        eprintln!("{:?}", p.bind());
    }

    struct Fake {
        accepted: Vec<(String, String)>,
        seen: Vec<String>,
        act: Option<Receiver<String>>,
    }
    impl ShortcutPortal for Fake {
        fn bind(&mut self, wanted: &[(&str, &str, &str)]) -> Result<Vec<(String, String)>, String> {
            self.seen = wanted.iter().map(|w| w.0.to_string()).collect();
            Ok(self.accepted.clone())
        }
        fn activations(&mut self) -> Receiver<String> {
            self.act.take().unwrap()
        }
    }

    fn fake(accepted: &[(&str, &str)]) -> (Sender<String>, PortalShortcuts) {
        let (tx, rx) = channel();
        let f = Fake {
            accepted: accepted.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            seen: vec![],
            act: Some(rx),
        };
        (tx, PortalShortcuts::new(Box::new(f)))
    }

    #[test]
    fn activated_signal_maps_to_hot_action() {
        assert_eq!(action_for_id("record"), Some(HotAction::Record));
        assert_eq!(action_for_id("pause"), Some(HotAction::Pause));
        assert_eq!(action_for_id("shot"), Some(HotAction::Shot));
        assert_eq!(action_for_id("region"), Some(HotAction::RegionShot));
        assert_eq!(action_for_id("nope"), None);

        let (sig, mut p) = fake(&[("pause", "Shift+F12")]);
        p.bind().unwrap();
        let ev = p.events();
        sig.send("bogus".into()).unwrap();
        sig.send("pause".into()).unwrap();
        assert_eq!(ev.recv_timeout(Duration::from_secs(2)), Ok(HotAction::Pause));
        // the second call does not steal the live stream
        assert!(p.events().try_recv().is_err());
    }

    #[test]
    fn portal_ids_carry_the_app_name_except_for_the_slint_app() {
        assert_eq!(portal_id("recorder-rs", "record"), "record");
        assert_eq!(portal_id("recorder-gpui", "record"), "recorder-gpui-record");
    }

    #[test]
    fn unavailable_backend_leaves_cli_and_window_working() {
        let mut u = Unavailable("no GlobalShortcuts portal".into());
        let r = u.bind();
        assert_eq!(r, Err("no GlobalShortcuts portal".to_string()));
        // no event ever arrives and nothing panics; the receiver is simply closed
        assert!(u.events().recv_timeout(Duration::from_millis(50)).is_err());
        assert!(SHORTCUTS_UNAVAILABLE.contains("recorder-rs --toggle"));

        struct Failing;
        impl ShortcutPortal for Failing {
            fn bind(&mut self, _: &[(&str, &str, &str)]) -> Result<Vec<(String, String)>, String> {
                Err("portal refused".into())
            }
            fn activations(&mut self) -> Receiver<String> {
                channel().1
            }
        }
        let mut p = PortalShortcuts::new(Box::new(Failing));
        assert_eq!(p.bind(), Err("portal refused".to_string()));
    }

    #[test]
    fn bound_triggers_are_listed_in_settings_text() {
        let (_s, mut p) = fake(&[("record", "Press F12"), ("pause", "Shift+F12"), ("mystery", "X"), ("region", "")]);
        let bound = p.bind().unwrap();
        assert_eq!(
            bound,
            vec![
                Bound { action: HotAction::Record, trigger: "Press F12".into() },
                Bound { action: HotAction::Pause, trigger: "Shift+F12".into() },
                Bound { action: HotAction::RegionShot, trigger: "".into() },
            ]
        );
        let t = settings_text(&bound);
        assert!(t.contains("Record: Press F12"), "{t}");
        assert!(t.contains("Pause: Shift+F12"), "{t}");
        assert_eq!(t.lines().count(), 3, "{t}");
    }
}
