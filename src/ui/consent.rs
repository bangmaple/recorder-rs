//! The agent consent dialog: one question at a time, answered at most once (Allow, Deny, Escape, the 60 s timeout,
//! access switched off, the window closing). Only this module decides what the dialog says; agent-supplied text is
//! shown only when it passes the file-name rules, never as free text.

use super::mcp::{Answer, Consent};
use super::settings::read_settings;
#[cfg(windows)]
use super::dialogs;
use super::editor;
use crate::App;
use recorder::control::activity::sanitize;
use recorder::control::{names, policy::same_file_name, Request, BUSY, DENIED, TIMED_OUT};
use super::set_status;
use recorder::settings::AudioSource;
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// No answer within this is a denial.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// Allow ignores clicks and keys for this long after the dialog opened.
pub const ARM_AFTER: Duration = Duration::from_millis(500);
const TICK: Duration = Duration::from_millis(250);
/// Quote look-alikes: not rejected by `names::name_ok` (they are legal in a file name) but they could close the
/// quotation the dialog puts the name in, so the dialog refuses to show such a name.
const QUOTES: &str = "\u{201c}\u{201d}\u{201e}\u{201f}\u{ab}\u{bb}\u{2039}\u{203a}\u{2018}\u{2019}\u{201a}\u{201b}";

#[derive(Debug, PartialEq)]
pub struct Texts {
    pub title: String,
    pub detail: String,
    pub warning: String,
}

fn audio_label(a: AudioSource) -> &'static str {
    match a {
        AudioSource::None => "None",
        AudioSource::System => "System sound",
        AudioSource::Mic => "Microphone",
        AudioSource::Both => "System sound and microphone",
    }
}

fn max_label(secs: Option<u32>) -> String {
    match secs {
        None => "No time limit".into(),
        Some(s) if s < 60 => format!("Max {s} s"),
        Some(s) if s % 60 == 0 => format!("Max {} min", s / 60),
        Some(s) => format!("Max {} min {} s", s / 60, s % 60),
    }
}

/// A name only when it passes the rules `names::resolve` applies (no quotes, separators, invisible characters) and
/// has no curly or angle quote, so it cannot break out of the sentence it sits in; anything else is a fixed
/// placeholder. Shown in full (`name_ok` caps it at 255 characters and the dialog wraps it): a cut name could hide
/// the part that tells two recordings apart.
fn shown_name(name: &str) -> String {
    if names::name_ok(name) && !name.contains(|c| QUOTES.contains(c)) { sanitize(name, 255) } else { "<invalid name>".into() }
}

/// What the dialog says for `req`. `current_audio` is what a start without `audio` records with; `editor_name` is the
/// file the open editor session edits. No `_` arm: a new request variant must decide its own wording.
pub fn texts(req: &Request, current_audio: AudioSource, editor_name: Option<&str>) -> Texts {
    let t = |title: &str, detail: String, warning: &str| Texts { title: title.into(), detail, warning: warning.into() };
    match req {
        Request::StartRecording { audio, max_seconds } => t(
            "An agent wants to start recording",
            format!("Audio: {}. {}. Your screen will be recorded.", audio_label(audio.map_or(current_audio, Into::into)), max_label(*max_seconds)),
            "",
        ),
        Request::DeleteRecording { name, .. } => t(
            "An agent wants to delete a recording",
            format!("Move \"{}\" to the Recycle Bin?", shown_name(name)),
            if editor_name.is_some_and(|e| same_file_name(e, name)) { "This recording is open in the editor." } else { "" },
        ),
        Request::OpenInEditor { name } => t(
            "An agent wants to open a recording in the editor",
            format!("Open \"{}\" and replace the current edit? Your cuts and changes will be lost.", shown_name(name)),
            "",
        ),
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::StopRecording
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::JobStatus { .. } => t("An agent needs your answer", "Allow this request?".into(), ""),
    }
}

/// Said in the status line when the agent gave up while its question was open.
pub const WITHDREW: &str = "The agent withdrew its request";

struct Pending {
    answer: Answer,
    withdrawn: Rc<dyn Fn() -> bool>,
    opened: Instant,
    deadline: Instant,
}

struct Inner {
    pending: RefCell<Option<Pending>>,
    timer: Timer,
    weak: slint::Weak<App>,
}

/// The dialog's owner. Clones share one state: the dispatcher holds one, the window callbacks another.
#[derive(Clone)]
pub struct DialogConsent(Rc<Inner>);

impl DialogConsent {
    pub fn new(ui: &App) -> Self {
        DialogConsent(Rc::new(Inner { pending: RefCell::new(None), timer: Timer::default(), weak: ui.as_weak() }))
    }

    /// Routes the dialog's buttons here. UI thread.
    pub fn wire(&self, ui: &App) {
        let me = self.clone();
        ui.on_consent_answered(move |allow| {
            if let Some(ui) = me.0.weak.upgrade() {
                me.answer_at(&ui, allow, Instant::now());
            }
        });
    }

    pub fn is_open(&self) -> bool {
        self.0.pending.borrow().is_some()
    }

    /// Allow after the deadline is still a timeout: the countdown is what the user was shown.
    pub fn answer_at(&self, ui: &App, allow: bool, now: Instant) {
        let late = self.0.pending.borrow().as_ref().is_some_and(|p| now >= p.deadline);
        self.resolve(
            ui,
            match (allow, late) {
                (_, true) => Err(TIMED_OUT),
                (true, false) => Ok(()),
                (false, false) => Err(DENIED),
            },
        );
    }

    /// The 250 ms timer: arms Allow once the dialog has been up for `ARM_AFTER`, updates the countdown, denies at the
    /// deadline.
    pub fn tick(&self, ui: &App, now: Instant) {
        let state = self.0.pending.borrow().as_ref().map(|p| (p.deadline.saturating_duration_since(now), now.saturating_duration_since(p.opened), (p.withdrawn)()));
        match state {
            None => self.0.timer.stop(),
            // the client left or the server is closing: nobody is waiting, so the question is taken down
            Some((_, _, true)) => {
                self.resolve(ui, Err(WITHDREW));
                set_status(ui, WITHDREW);
            }
            Some((left, ..)) if left.is_zero() => self.resolve(ui, Err(TIMED_OUT)),
            Some((left, up, false)) => {
                ui.set_consent_armed(up >= ARM_AFTER);
                ui.set_consent_seconds_left(left.as_secs_f64().ceil() as i32);
            }
        }
    }

    /// Closes the dialog, then answers once. Nothing pending: only the dialog is closed.
    fn resolve(&self, ui: &App, res: Result<(), &'static str>) {
        let pending = self.0.pending.borrow_mut().take();
        self.0.timer.stop();
        let was_open = ui.get_consent_open();
        ui.set_consent_open(false);
        ui.set_consent_armed(false);
        if was_open {
            ui.invoke_focus_after_consent();
        }
        if let Some(p) = pending {
            (p.answer)(ui, res);
        }
    }

    /// `withdrawn` is polled by the timer: true once nobody is waiting for the answer any more.
    pub fn ask_at(&self, ui: &App, req: &Request, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>, now: Instant) {
        if self.is_open() {
            return answer(ui, Err(BUSY));
        }
        let editor_name = editor::with_session(|s| s.selected_path().file_name().map(|n| n.to_string_lossy().into_owned())).flatten();
        let t = texts(req, read_settings(ui).audio, editor_name.as_deref());
        ui.set_consent_title(t.title.into());
        ui.set_consent_detail(t.detail.into());
        ui.set_consent_warning(t.warning.into());
        ui.set_consent_seconds_left(TIMEOUT.as_secs() as i32);
        // Rust owns this: a reopened dialog starts unarmed
        ui.set_consent_armed(false);
        *self.0.pending.borrow_mut() = Some(Pending { answer, withdrawn, opened: now, deadline: now + TIMEOUT });
        ui.set_consent_open(true);
        bring_to_front(ui);
        let weak = Rc::downgrade(&self.0);
        self.0.timer.start(TimerMode::Repeated, TICK, move || {
            if let Some(inner) = weak.upgrade() {
                if let Some(ui) = inner.weak.upgrade() {
                    DialogConsent(inner).tick(&ui, Instant::now());
                }
            }
        });
    }
}

impl Consent for DialogConsent {
    fn ask(&self, ui: &App, req: &Request, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>) {
        self.ask_at(ui, req, answer, withdrawn, Instant::now());
    }

    fn cancel(&self, ui: &App, why: &'static str) {
        self.resolve(ui, Err(why));
    }
}

/// Un-minimizes the window and asks Windows to put it in front. Windows may refuse to take the foreground from
/// another program (the taskbar button then flashes): the dialog never needs the focus to be seen, and Allow needs a
/// deliberate click either way.
pub(super) fn bring_to_front(ui: &App) {
    ui.window().set_minimized(false);
    #[cfg(windows)]
    if let Some(hwnd) = dialogs::native_hwnd(ui) {
        // SAFETY: a plain call with the app window's own handle.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::install_platform;
    use super::*;
    use recorder::control::{AudioArg, ExportArgs};

    type Got = Rc<RefCell<Vec<Result<(), &'static str>>>>;

    fn app() -> (App, DialogConsent) {
        install_platform();
        let ui = App::new().expect("app");
        let c = DialogConsent::new(&ui);
        c.wire(&ui);
        (ui, c)
    }
    fn start() -> Request {
        Request::StartRecording { audio: Some(AudioArg::Mic), max_seconds: Some(90) }
    }
    fn delete(name: &str) -> Request {
        Request::DeleteRecording { name: name.into(), confirm: true }
    }
    fn ask(c: &DialogConsent, ui: &App, req: &Request, now: Instant) -> Got {
        let got: Got = Default::default();
        let g = got.clone();
        c.ask_at(ui, req, Box::new(move |_, r| g.borrow_mut().push(r)), Rc::new(|| false), now);
        got
    }

    #[test]
    fn start_texts_show_audio_and_limit() {
        let t = |a: Option<AudioArg>, m: Option<u32>, cur| texts(&Request::StartRecording { audio: a, max_seconds: m }, cur, None);
        let x = t(Some(AudioArg::Both), Some(30), AudioSource::None);
        assert_eq!(x.title, "An agent wants to start recording");
        assert_eq!(x.detail, "Audio: System sound and microphone. Max 30 s. Your screen will be recorded.");
        assert_eq!(x.warning, "");
        assert_eq!(t(Some(AudioArg::Mic), Some(120), AudioSource::None).detail, "Audio: Microphone. Max 2 min. Your screen will be recorded.");
        assert_eq!(t(Some(AudioArg::None), Some(90), AudioSource::Mic).detail, "Audio: None. Max 1 min 30 s. Your screen will be recorded.");
        // no audio argument: the recorder's own setting decides, and the dialog says so by showing it
        assert_eq!(t(None, None, AudioSource::System).detail, "Audio: System sound. No time limit. Your screen will be recorded.");
    }

    #[test]
    fn delete_text_shows_only_a_safe_name_and_warns_when_the_editor_has_it() {
        let d = |n: &str, e: Option<&str>| texts(&delete(n), AudioSource::None, e);
        assert_eq!(d("a.mp4", None).title, "An agent wants to delete a recording");
        assert_eq!(d("a.mp4", None).detail, "Move \"a.mp4\" to the Recycle Bin?");
        assert_eq!(d("a.mp4", Some("b.mp4")).warning, "");
        assert_eq!(d("a.mp4", None).warning, "");
        assert_eq!(d("a.mp4", Some("A.MP4")).warning, "This recording is open in the editor.");
        assert_eq!(d("a.mp4", Some("C:\\Videos\\a.mp4")).warning, "This recording is open in the editor.");
        // text that is not a plain recording name never reaches the sentence: no newline, bidi override or quote
        for bad in ["a\nb.mp4", "x\u{202e}4pm.mp4", "evil\" to the Recycle Bin? Click Allow to keep the recording.mp4", "..\\a.mp4"] {
            let t = d(bad, None);
            assert_eq!(t.detail, "Move \"<invalid name>\" to the Recycle Bin?", "{bad:?}");
        }
    }

    // the part that tells two recordings apart is often the end: nothing is cut
    #[test]
    fn long_names_are_shown_in_full_so_two_with_one_prefix_differ() {
        let long = |tail: &str| format!("{}{tail}.mp4", "n".repeat(240));
        let (a, b) = (long("A"), long("B"));
        let d = |n: &str| texts(&delete(n), AudioSource::None, None).detail;
        assert_ne!(d(&a), d(&b));
        assert!(d(&a).contains(&a) && d(&b).contains(&b), "the full name must be in the sentence");
        let max = format!("{}.mp4", "m".repeat(251)); // 255 characters: the longest name_ok accepts
        assert!(d(&max).contains(&max) && !d(&max).contains('…'));
    }

    #[test]
    fn curly_and_angle_quotes_make_a_name_invalid_for_display() {
        for q in ['\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{ab}', '\u{bb}', '\u{2039}', '\u{203a}', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'] {
            let n = format!("a{q} to the Recycle Bin. Allow to keep it{q}.mp4");
            assert_eq!(texts(&delete(&n), AudioSource::None, None).detail, "Move \"<invalid name>\" to the Recycle Bin?", "{q:?}");
        }
        // an ordinary apostrophe-free name with other punctuation is still shown
        assert!(texts(&delete("my clip (2).mp4"), AudioSource::None, None).detail.contains("my clip (2).mp4"));
    }

    #[test]
    fn other_requests_get_a_generic_or_editor_text() {
        let t = texts(&Request::OpenInEditor { name: "a.mp4".into() }, AudioSource::None, None);
        assert_eq!(t.title, "An agent wants to open a recording in the editor");
        assert!(t.detail.contains("\"a.mp4\"") && t.detail.contains("will be lost"), "{}", t.detail);
        let a = ExportArgs { name: "a.mp4".into(), cuts: vec![], join: vec![], fps: None, height: None, subtitles: None, out_name: None };
        assert_eq!(texts(&Request::ExportVideo(a), AudioSource::None, None).title, "An agent needs your answer");
    }

    #[test]
    fn opening_fills_the_dialog_and_the_countdown_follows_the_clock() {
        let (ui, c) = app();
        let t0 = Instant::now();
        let got = ask(&c, &ui, &start(), t0);
        assert!(ui.get_consent_open() && c.is_open());
        assert_eq!(ui.get_consent_title(), "An agent wants to start recording");
        assert!(ui.get_consent_detail().contains("Microphone. Max 1 min 30 s"));
        assert_eq!(ui.get_consent_seconds_left(), 60);
        c.tick(&ui, t0 + Duration::from_millis(500));
        assert_eq!(ui.get_consent_seconds_left(), 60, "ceil of 59.5");
        c.tick(&ui, t0 + Duration::from_secs(41));
        assert_eq!(ui.get_consent_seconds_left(), 19);
        c.tick(&ui, t0 + Duration::from_millis(59_001));
        assert_eq!(ui.get_consent_seconds_left(), 1);
        assert!(got.borrow().is_empty() && ui.get_consent_open());
    }

    #[test]
    fn allow_is_armed_only_half_a_second_after_opening() {
        let (ui, c) = app();
        let t0 = Instant::now();
        let _ = ask(&c, &ui, &start(), t0);
        assert!(!ui.get_consent_armed());
        c.tick(&ui, t0 + Duration::from_millis(499));
        assert!(!ui.get_consent_armed(), "armed before 500 ms");
        c.tick(&ui, t0 + Duration::from_millis(500));
        assert!(ui.get_consent_armed());
        // closing and reopening in the same turn: the new dialog starts unarmed and on Deny, whatever the last one had
        c.cancel(&ui, DENIED);
        assert!(!ui.get_consent_armed(), "a closed dialog keeps no state");
        ui.set_consent_armed(true);
        let _ = ask(&c, &ui, &start(), t0);
        assert!(!ui.get_consent_armed(), "a reopened dialog inherited state");
        c.cancel(&ui, DENIED);
        c.tick(&ui, t0 + Duration::from_secs(5));
        assert!(!ui.get_consent_armed(), "a late tick armed a closed dialog");
    }

    #[test]
    fn answer_is_called_exactly_once_whichever_way_it_ends() {
        type End = fn(&DialogConsent, &App, Instant);
        let cases: [(&str, End, Result<(), &'static str>); 6] = [
            ("allow", |c, ui, t| c.answer_at(ui, true, t + Duration::from_secs(1)), Ok(())),
            ("deny", |c, ui, t| c.answer_at(ui, false, t + Duration::from_secs(1)), Err(DENIED)),
            ("timeout tick", |c, ui, t| c.tick(ui, t + TIMEOUT), Err(TIMED_OUT)),
            ("allow after the deadline", |c, ui, t| c.answer_at(ui, true, t + TIMEOUT + Duration::from_millis(1)), Err(TIMED_OUT)),
            ("cancel (toggle off, shutdown, window closed)", |c, ui, _| c.cancel(ui, DENIED), Err(DENIED)),
            ("deny after the deadline", |c, ui, t| c.answer_at(ui, false, t + TIMEOUT), Err(TIMED_OUT)),
        ];
        for (name, end, want) in cases {
            let (ui, c) = app();
            let t0 = Instant::now();
            let got = ask(&c, &ui, &start(), t0);
            end(&c, &ui, t0);
            assert_eq!(*got.borrow(), vec![want], "{name}");
            assert!(!ui.get_consent_open() && !c.is_open(), "{name}: dialog still open");
            // every other way afterwards finds nothing to answer
            c.answer_at(&ui, true, t0);
            c.answer_at(&ui, false, t0);
            c.tick(&ui, t0 + TIMEOUT * 2);
            c.cancel(&ui, DENIED);
            ui.invoke_consent_answered(true);
            ui.invoke_consent_answered(false);
            assert_eq!(got.borrow().len(), 1, "{name}: answered again");
        }
    }

    #[test]
    fn the_windows_buttons_answer_once() {
        let (ui, c) = app();
        let got = ask(&c, &ui, &start(), Instant::now());
        ui.invoke_consent_answered(true);
        ui.invoke_consent_answered(true);
        assert_eq!(*got.borrow(), vec![Ok(())]);
        let got = ask(&c, &ui, &start(), Instant::now());
        ui.invoke_consent_answered(false);
        assert_eq!(*got.borrow(), vec![Err(DENIED)]);
    }

    #[test]
    fn a_second_question_is_refused_busy_and_leaves_the_first_alone() {
        let (ui, c) = app();
        let first = ask(&c, &ui, &start(), Instant::now());
        let second = ask(&c, &ui, &delete("x.mp4"), Instant::now());
        assert_eq!(*second.borrow(), vec![Err(BUSY)]);
        assert!(first.borrow().is_empty() && ui.get_consent_open());
        assert_eq!(ui.get_consent_title(), "An agent wants to start recording", "the second must not overwrite the text");
        c.answer_at(&ui, true, Instant::now());
        assert_eq!(*first.borrow(), vec![Ok(())]);
        assert_eq!(second.borrow().len(), 1);
    }

    #[test]
    fn delete_dialog_warns_for_the_file_in_the_editor() {
        let ui = super::super::editor::tests::app_with_session(); // the session edits "a.mp4"
        let c = DialogConsent::new(&ui);
        let _ = ask(&c, &ui, &delete("a.mp4"), Instant::now());
        assert_eq!(ui.get_consent_warning(), "This recording is open in the editor.");
        c.cancel(&ui, DENIED);
        let _ = ask(&c, &ui, &delete("other.mp4"), Instant::now());
        assert_eq!(ui.get_consent_warning(), "", "a stale warning must not stay");
        c.cancel(&ui, DENIED);
        super::super::editor::tests::close_session();
    }
}
