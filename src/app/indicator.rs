//! The always-visible recording strip: one per UI thread, shown for every `Origin::Meeting` recording (auto-started
//! or prompted) and every one a phone or agent started, and hidden on every stop path (`record::finish_stop`, a failed start, shutdown).
//! The window itself sits behind `Surface`/`Open`: each front end installs its own, tests never create a real one.

use crate::meeting::win::Rect;
use crate::meeting::MeetingApp;
use std::cell::{Cell, RefCell};

/// Why the strip is up.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StripFor {
    Meeting(MeetingApp),
    /// A paired phone, by the name given at pairing.
    Remote(String),
    Agent,
}

impl StripFor {
    fn title(&self) -> String {
        match self {
            StripFor::Meeting(app) => crate::i18n::trf("Recording meeting ({0})", &[&app.label()]),
            StripFor::Remote(name) => crate::i18n::trf("Recording, started from {0}", &[name]),
            StripFor::Agent => crate::i18n::tr("Recording, started by an agent").into_owned(),
        }
    }
}

/// (title, elapsed) for the strip; hours are not wrapped.
pub fn indicator_text(elapsed_secs: u64, what: &StripFor, paused: bool) -> (String, String) {
    let s = elapsed_secs;
    let t = if paused { crate::i18n::tr("Paused").into_owned() } else { what.title() };
    (t, format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
}

/// A shown strip; dropping it hides the window.
pub trait Surface {
    fn set(&self, text: &str, elapsed: &str);
    /// Where the strip is on screen (physical pixels), if known.
    fn rect(&self) -> Option<Rect>;
    /// The language font (`Lang.font`); fakes ignore it.
    fn set_font(&self, _font: &str) {}
}

pub type Stop = Box<dyn Fn()>;
/// The surface and whether it is excluded from capture.
pub type Open = fn(&StripFor, Stop) -> Result<(Box<dyn Surface>, bool), String>;

thread_local! {
    static OPEN: Cell<Open> = const { Cell::new(open_unsupported) };
    static SHOWN: RefCell<Option<(StripFor, Box<dyn Surface>)>> = const { RefCell::new(None) };
}

/// Shows the strip (replacing a stale one); `Err` when the window cannot be created. `Ok(false)`: it is shown but
/// the OS would not leave it out of the recording (logged; the strip is never hidden for that).
pub fn show(what: StripFor, on_stop: Stop) -> Result<bool, String> {
    hide();
    let (s, excluded) = OPEN.with(Cell::get)(&what, on_stop)?;
    if !excluded {
        eprintln!("recording indicator: cannot be excluded from capture; it may appear in the video");
    }
    let (t, e) = indicator_text(0, &what, false);
    s.set(&t, &e);
    SHOWN.with(|c| *c.borrow_mut() = Some((what, s)));
    Ok(excluded)
}

/// Re-applies the language font to the strip if it is open (language switched while recording).
pub fn set_font(font: &str) {
    SHOWN.with(|c| if let Some((_, s)) = &*c.borrow() { s.set_font(font) });
}

pub fn hide() {
    let s = SHOWN.with(|c| c.borrow_mut().take()); // dropped outside the borrow
    drop(s);
}

/// The shown strip's screen rectangle, so a capture check can leave it out.
pub fn rect() -> Option<Rect> {
    SHOWN.with(|c| c.borrow().as_ref().and_then(|(_, s)| s.rect()))
}

pub fn is_shown() -> bool {
    SHOWN.with(|c| c.borrow().is_some())
}

/// Refreshes the elapsed time of the shown strip (no-op when none).
pub fn tick(elapsed_secs: u64, paused: bool) {
    SHOWN.with(|c| {
        if let Some((what, s)) = c.borrow().as_ref() {
            let (t, e) = indicator_text(elapsed_secs, what, paused);
            s.set(&t, &e);
        }
    });
}

/// Sets this UI thread's window factory (the front end at startup, tests a fake).
#[doc(hidden)]
pub fn use_opener(o: Open) {
    OPEN.with(|c| c.set(o));
}

/// The default opener: the strip is turned off (`caps::Capability::RecIndicator`), so the reason is the error.
/// On Windows the front end installs its own window with `use_opener`.
pub fn open_unsupported(_what: &StripFor, _on_stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
    use crate::platform::caps::{support, Capability, Support};
    match support(Capability::RecIndicator) {
        Support::Yes => Err("recording indicator: no native window".into()),
        Support::No(why) => Err(crate::i18n::tr_known(why).into_owned()),
    }
}

/// A strip that only logs; tests never create a real window. State is per thread (one test = one thread).
#[doc(hidden)]
pub mod fake {
    use super::*;

    thread_local! {
        static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static SETS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
        static STOP: RefCell<Option<Stop>> = const { RefCell::new(None) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static UNEXCLUDED: Cell<bool> = const { Cell::new(false) };
    }

    struct S;
    impl Surface for S {
        fn set(&self, text: &str, elapsed: &str) {
            SETS.with(|l| l.borrow_mut().push((text.into(), elapsed.into())));
        }
        fn rect(&self) -> Option<Rect> {
            Some(STRIP)
        }
    }

    /// Where the fake strip "is": top-centre of a 1920 screen.
    pub const STRIP: Rect = Rect { left: 760, top: 8, right: 1160, bottom: 48 };
    impl Drop for S {
        fn drop(&mut self) {
            let _ = LOG.try_with(|l| l.borrow_mut().push("hide".into())); // may run at thread exit
        }
    }

    fn name(what: &StripFor) -> String {
        match what {
            StripFor::Meeting(app) => app.label().to_string(),
            StripFor::Remote(n) => ["remote", n].join(" "),
            StripFor::Agent => "agent".into(),
        }
    }

    fn open(what: &StripFor, stop: Stop) -> Result<(Box<dyn Surface>, bool), String> {
        if FAIL.with(Cell::get) {
            return Err("recording indicator: cannot create the window".into());
        }
        LOG.with(|l| l.borrow_mut().push(format!("open {}", name(what))));
        STOP.with(|s| *s.borrow_mut() = Some(stop));
        Ok((Box::new(S), !UNEXCLUDED.with(Cell::get)))
    }

    /// The fake OS refuses to leave the strip out of the recording.
    pub fn refuse_exclusion(on: bool) {
        UNEXCLUDED.with(|f| f.set(on));
    }

    pub fn refused() -> bool {
        UNEXCLUDED.with(Cell::get)
    }

    /// Fresh fake for this thread; no strip is shown.
    pub fn install() {
        hide();
        use_opener(open);
        LOG.with(|l| l.borrow_mut().clear());
        SETS.with(|l| l.borrow_mut().clear());
        STOP.with(|s| s.borrow_mut().take());
        FAIL.with(|f| f.set(false));
        UNEXCLUDED.with(|f| f.set(false));
    }

    pub fn fail_to_open(on: bool) {
        FAIL.with(|f| f.set(on));
    }

    /// "open <app>" / "open remote <name>" / "open agent" / "hide" in order.
    pub fn log() -> Vec<String> {
        LOG.with(|l| l.borrow().clone())
    }

    pub fn last_set() -> Option<(String, String)> {
        SETS.with(|l| l.borrow().last().cloned())
    }

    /// Clicks Stop on the last strip.
    pub fn press_stop() {
        let f = STOP.with(|s| s.borrow_mut().take()).expect("no strip was opened");
        f();
        STOP.with(|s| *s.borrow_mut() = Some(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_names_the_app_and_formats_hours() {
        assert_eq!(indicator_text(0, &StripFor::Meeting(MeetingApp::Teams), false), ("Recording meeting (Teams)".into(), "00:00:00".into()));
        assert_eq!(indicator_text(59, &StripFor::Meeting(MeetingApp::Zoom), false).1, "00:00:59");
        assert_eq!(indicator_text(3_661, &StripFor::Meeting(MeetingApp::Meet), false), ("Recording meeting (Google Meet)".into(), "01:01:01".into()));
        assert_eq!(indicator_text(100 * 3600 + 5, &StripFor::Meeting(MeetingApp::Zoom), false).1, "100:00:05");
    }

    #[test]
    fn indicator_text_paused() {
        assert_eq!(indicator_text(61, &StripFor::Meeting(MeetingApp::Teams), true), ("Paused".into(), "00:01:01".into()));
    }

    #[test]
    fn show_tick_hide_drive_the_surface_and_replace_a_stale_strip() {
        fake::install();
        assert!(!is_shown());
        show(StripFor::Meeting(MeetingApp::Zoom), Box::new(|| {})).unwrap();
        assert!(is_shown());
        assert_eq!(fake::last_set(), Some(("Recording meeting (Zoom)".into(), "00:00:00".into())));
        tick(3725, false);
        assert_eq!(fake::last_set(), Some(("Recording meeting (Zoom)".into(), "01:02:05".into())));
        show(StripFor::Meeting(MeetingApp::Teams), Box::new(|| {})).unwrap(); // replaces, never two strips
        assert_eq!(fake::log(), ["open Zoom", "hide", "open Teams"]);
        hide();
        hide();
        tick(9, false);
        assert!(!is_shown());
        assert_eq!(fake::log(), ["open Zoom", "hide", "open Teams", "hide"]);
    }

    #[test]
    fn exclusion_failure_is_reported_but_the_strip_stays() {
        fake::install();
        assert_eq!(show(StripFor::Meeting(MeetingApp::Zoom), Box::new(|| {})), Ok(true));
        fake::refuse_exclusion(true);
        assert_eq!(show(StripFor::Meeting(MeetingApp::Zoom), Box::new(|| {})), Ok(false));
        assert!(is_shown());
        hide();
    }

    #[test]
    fn a_window_that_cannot_be_created_is_an_error_and_nothing_is_shown() {
        fake::install();
        fake::fail_to_open(true);
        assert!(show(StripFor::Meeting(MeetingApp::Zoom), Box::new(|| {})).is_err());
        assert!(!is_shown());
    }
}
