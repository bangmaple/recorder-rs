//! StatusNotifierItem tray and desktop notifications. Stock GNOME has no `org.kde.StatusNotifierWatcher` (it needs the
//! AppIndicator extension), so everything here degrades silently: no watcher -> `start` returns `None` and the app runs on its
//! window, the CLI and notifications alone. Nothing in this file may panic on a D-Bus error.
use crate::platform::paths::app_name;
use super::shortcuts::HotAction;
use crate::i18n::tr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const L_RECORD: &str = "Record"; // tr
const L_STOP: &str = "Stop"; // tr
const L_PAUSE: &str = "Pause"; // tr
const L_SHOT: &str = "Screenshot"; // tr
const L_SHOW: &str = "Show window"; // tr
const L_QUIT: &str = "Quit"; // tr
const T_RECORDING: &str = "Recording"; // tr
const N_STARTED: &str = "Recording started"; // tr
const N_STOPPED: &str = "Recording stopped"; // tr

/// What a tray menu click asks the app to do. Show window and Quit are not hotkey actions, hence the wider enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Hot(HotAction),
    ShowWindow,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    Record,
    Pause,
    Shot,
    ShowWindow,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: MenuId,
    pub label: String,
    pub enabled: bool,
}

/// What the tray shows: whether a recording runs and how long (seconds).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayView {
    pub recording: bool,
    pub elapsed: u64,
}

/// Menu contents for a state: Record becomes Stop while recording, Pause only makes sense while recording.
pub fn menu_entries(recording: bool) -> Vec<MenuEntry> {
    let e = |id, label: &'static str, enabled| MenuEntry { id, label: tr(label).into_owned(), enabled };
    vec![
        e(MenuId::Record, if recording { L_STOP } else { L_RECORD }, true),
        e(MenuId::Pause, L_PAUSE, recording),
        e(MenuId::Shot, L_SHOT, true),
        e(MenuId::ShowWindow, L_SHOW, true),
        e(MenuId::Quit, L_QUIT, true),
    ]
}

pub fn menu_action(id: MenuId) -> TrayAction {
    match id {
        MenuId::Record => TrayAction::Hot(HotAction::Record),
        MenuId::Pause => TrayAction::Hot(HotAction::Pause),
        MenuId::Shot => TrayAction::Hot(HotAction::Shot),
        MenuId::ShowWindow => TrayAction::ShowWindow,
        MenuId::Quit => TrayAction::Quit,
    }
}

/// Tooltip/title: the app name, plus "Recording hh:mm:ss" while recording.
pub fn tray_title(v: TrayView) -> String {
    if !v.recording {
        return app_name().to_string();
    }
    let s = v.elapsed;
    format!("{} {:02}:{:02}:{:02}", tr(T_RECORDING), s / 3600, s / 60 % 60, s % 60)
}

/// What closing the main window does. Without a tray the window is the only way to reach the app, so closing it quits
/// (explicitly, never "hidden and unreachable"); with a tray it hides and "Show window" brings it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    Quit,
    HideToTray,
}

pub fn close_action(tray_active: bool) -> CloseAction {
    if tray_active {
        CloseAction::HideToTray
    } else {
        CloseAction::Quit
    }
}

/// A recording state change worth telling the user about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    Started,
    Stopped,
}

pub fn transition(was_recording: bool, now_recording: bool) -> Option<Note> {
    match (was_recording, now_recording) {
        (false, true) => Some(Note::Started),
        (true, false) => Some(Note::Stopped),
        _ => None,
    }
}

/// Notification text (title, body) for a note.
pub fn note_text(n: Note) -> (String, String) {
    let t = match n {
        Note::Started => N_STARTED,
        Note::Stopped => N_STOPPED,
    };
    (tr(t).into_owned(), app_name().to_string())
}

/// A running tray the view can be pushed to.
pub trait TrayLive: Send {
    fn update(&self, view: TrayView);
}

/// Creates the tray; `Err` means there is none to show (no watcher, no bus, ...).
pub trait TrayBackend: Send + 'static {
    fn spawn(&self, view: TrayView, on_menu: Arc<dyn Fn(MenuId) + Send + Sync>) -> Result<Box<dyn TrayLive>, String>;
}

pub struct TrayHandle {
    live: Box<dyn TrayLive>,
    last: Mutex<TrayView>,
}

impl TrayHandle {
    /// Pushes the recording state to the tray; repeated identical states cost nothing (no D-Bus signal).
    pub fn set_recording(&self, recording: bool, elapsed: u64) {
        let v = TrayView { recording, elapsed: if recording { elapsed } else { 0 } };
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if *last != v {
            *last = v;
            self.live.update(v);
        }
    }
}

/// Starts the tray on `backend`, giving up after `wait`. `None` (no error) when it cannot be shown.
pub fn start_with(backend: impl TrayBackend, on_action: Box<dyn Fn(TrayAction) + Send>, wait: Duration) -> Option<TrayHandle> {
    let on_action = Mutex::new(on_action);
    let on_menu: Arc<dyn Fn(MenuId) + Send + Sync> = Arc::new(move |id| {
        let f = on_action.lock().unwrap_or_else(|e| e.into_inner());
        f(menu_action(id));
    });
    let view = TrayView::default();
    let (tx, rx) = std::sync::mpsc::channel();
    // a hung bus must not hang startup: the spawn runs on its own thread and is abandoned after `wait`
    std::thread::Builder::new()
        .name("tray-start".into())
        .spawn(move || {
            let _ = tx.send(backend.spawn(view, on_menu));
        })
        .ok()?;
    match rx.recv_timeout(wait) {
        Ok(Ok(live)) => Some(TrayHandle { live, last: Mutex::new(view) }),
        _ => None,
    }
}

/// The real tray (ksni). `None` on stock GNOME without the AppIndicator extension, or on any D-Bus failure.
pub fn start(on_action: Box<dyn Fn(TrayAction) + Send>) -> Option<TrayHandle> {
    start_with(KsniBackend, on_action, Duration::from_secs(3))
}

struct KsniBackend;

struct KsniTray {
    view: TrayView,
    on_menu: Arc<dyn Fn(MenuId) + Send + Sync>,
}

impl ksni::Tray for KsniTray {
    fn id(&self) -> String {
        app_name().into()
    }
    fn title(&self) -> String {
        tray_title(self.view)
    }
    fn icon_name(&self) -> String {
        if self.view.recording { "media-record" } else { "video-display" }.into()
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        menu_entries(self.view.recording)
            .into_iter()
            .map(|e| {
                let id = e.id;
                ksni::menu::StandardItem {
                    label: e.label,
                    enabled: e.enabled,
                    activate: Box::new(move |t: &mut Self| (t.on_menu)(id)),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}

struct KsniLive(ksni::blocking::Handle<KsniTray>);

impl TrayLive for KsniLive {
    fn update(&self, view: TrayView) {
        let _ = self.0.update(|t: &mut KsniTray| t.view = view);
    }
}

impl TrayBackend for KsniBackend {
    fn spawn(&self, view: TrayView, on_menu: Arc<dyn Fn(MenuId) + Send + Sync>) -> Result<Box<dyn TrayLive>, String> {
        use ksni::blocking::TrayMethods;
        // no `assume_sni_available`: without a StatusNotifierWatcher owner spawn fails and we show no tray
        KsniTray { view, on_menu }
            .spawn()
            .map(|h| Box::new(KsniLive(h)) as Box<dyn TrayLive>)
            .map_err(|e| e.to_string())
    }
}

/// Fire-and-forget desktop notification through the portal. Errors (no portal, sandbox rules) are dropped: the window and the
/// tray already show the state.
pub fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
        let _ = pollster::block_on(async {
            use ashpd::desktop::notification::{Notification, NotificationProxy};
            let p = NotificationProxy::new().await?;
            p.add_notification(app_name(), Notification::new(&title).body(body.as_str())).await
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A tray backend with no D-Bus: either "no watcher" or a recorder of what it was shown.
    struct Fake {
        fail: bool,
        seen: Arc<Mutex<Vec<TrayView>>>,
        menu: Arc<Mutex<Option<Arc<dyn Fn(MenuId) + Send + Sync>>>>,
    }
    struct FakeLive(Arc<Mutex<Vec<TrayView>>>);
    impl TrayLive for FakeLive {
        fn update(&self, v: TrayView) {
            self.0.lock().unwrap().push(v);
        }
    }
    impl TrayBackend for Fake {
        fn spawn(&self, _v: TrayView, on_menu: Arc<dyn Fn(MenuId) + Send + Sync>) -> Result<Box<dyn TrayLive>, String> {
            if self.fail {
                return Err("org.kde.StatusNotifierWatcher has no owner".into());
            }
            *self.menu.lock().unwrap() = Some(on_menu);
            Ok(Box::new(FakeLive(self.seen.clone())))
        }
    }
    fn fake(fail: bool) -> (Fake, Arc<Mutex<Vec<TrayView>>>, Arc<Mutex<Option<Arc<dyn Fn(MenuId) + Send + Sync>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let menu = Arc::new(Mutex::new(None));
        (Fake { fail, seen: seen.clone(), menu: menu.clone() }, seen, menu)
    }
    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn tray_none_without_a_watcher() {
        let (f, _, _) = fake(true);
        assert!(start_with(f, Box::new(|_| {}), WAIT).is_none());
    }

    #[test]
    fn tray_none_when_the_bus_hangs() {
        struct Hang;
        impl TrayBackend for Hang {
            fn spawn(&self, _: TrayView, _: Arc<dyn Fn(MenuId) + Send + Sync>) -> Result<Box<dyn TrayLive>, String> {
                std::thread::sleep(Duration::from_millis(600));
                Err("late".into())
            }
        }
        assert!(start_with(Hang, Box::new(|_| {}), Duration::from_millis(50)).is_none());
    }

    #[test]
    fn menu_items_follow_recording_state() {
        let idle = menu_entries(false);
        let ids: Vec<_> = idle.iter().map(|e| e.id).collect();
        assert_eq!(ids, [MenuId::Record, MenuId::Pause, MenuId::Shot, MenuId::ShowWindow, MenuId::Quit]);
        assert_eq!(idle[0].label, "Record");
        assert!(!idle[1].enabled, "pause is meaningless while idle");
        let rec = menu_entries(true);
        assert_eq!(rec[0].label, "Stop");
        assert!(rec[1].enabled);
        assert!(rec.iter().all(|e| e.enabled));
    }

    #[test]
    fn menu_clicks_map_to_actions_and_reach_the_callback() {
        assert_eq!(menu_action(MenuId::Record), TrayAction::Hot(HotAction::Record));
        assert_eq!(menu_action(MenuId::Pause), TrayAction::Hot(HotAction::Pause));
        assert_eq!(menu_action(MenuId::Shot), TrayAction::Hot(HotAction::Shot));
        assert_eq!(menu_action(MenuId::ShowWindow), TrayAction::ShowWindow);
        assert_eq!(menu_action(MenuId::Quit), TrayAction::Quit);
        let (f, _, menu) = fake(false);
        let got = Arc::new(AtomicUsize::new(0));
        let g = got.clone();
        let _h = start_with(f, Box::new(move |a| {
            assert_eq!(a, TrayAction::Quit);
            g.fetch_add(1, Ordering::SeqCst);
        }), WAIT).unwrap();
        (menu.lock().unwrap().clone().unwrap())(MenuId::Quit);
        assert_eq!(got.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn set_recording_pushes_only_changes() {
        let (f, seen, _) = fake(false);
        let h = start_with(f, Box::new(|_| {}), WAIT).unwrap();
        h.set_recording(false, 7); // idle stays idle: nothing to push
        h.set_recording(true, 1);
        h.set_recording(true, 1);
        h.set_recording(true, 2);
        h.set_recording(false, 9);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                TrayView { recording: true, elapsed: 1 },
                TrayView { recording: true, elapsed: 2 },
                TrayView { recording: false, elapsed: 0 }
            ]
        );
    }

    #[test]
    fn title_shows_elapsed_only_while_recording() {
        assert_eq!(tray_title(TrayView::default()), "recorder-rs");
        assert_eq!(tray_title(TrayView { recording: true, elapsed: 3725 }), "Recording 01:02:05");
    }

    #[test]
    fn closing_the_window_quits_unless_a_tray_can_bring_it_back() {
        assert_eq!(close_action(false), CloseAction::Quit);
        assert_eq!(close_action(true), CloseAction::HideToTray);
    }

    #[test]
    fn notes_fire_on_start_and_stop_edges_only() {
        assert_eq!(transition(false, true), Some(Note::Started));
        assert_eq!(transition(true, false), Some(Note::Stopped));
        assert_eq!(transition(true, true), None);
        assert_eq!(transition(false, false), None);
        assert_eq!(note_text(Note::Started).0, "Recording started");
        assert_eq!(note_text(Note::Stopped).0, "Recording stopped");
    }
}
