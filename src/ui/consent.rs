//! Slint's side of the agent consent dialog; the rules and the wording are in `recorder::app::consent`.

use super::mcp::{Answer, Consent};
use super::settings::read_settings;
#[cfg(windows)]
use super::dialogs;
use super::editor;
use crate::App;
use recorder::app::agent::AgentHost;
use recorder::app::consent::{ConsentCore, Tick};
pub use recorder::app::consent::{TIMEOUT, WITHDREW};
use recorder::control::{Request, BUSY, TIMED_OUT};
use super::set_status;
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(250);
struct Inner {
    core: RefCell<ConsentCore<Answer>>,
    timer: Timer,
    weak: slint::Weak<App>,
}

/// The dialog's owner. Clones share one state: the dispatcher holds one, the window callbacks another.
#[derive(Clone)]
pub struct DialogConsent(Rc<Inner>);

impl DialogConsent {
    pub fn new(ui: &App) -> Self {
        DialogConsent(Rc::new(Inner { core: Default::default(), timer: Timer::default(), weak: ui.as_weak() }))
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
        self.0.core.borrow().is_open()
    }

    pub fn answer_at(&self, ui: &App, allow: bool, now: Instant) {
        let answered = self.0.core.borrow_mut().answer_at(allow, now);
        self.close(ui);
        if let Some((answer, res)) = answered {
            answer(ui, res);
        }
    }

    /// The 250 ms timer.
    pub fn tick(&self, ui: &App, now: Instant) {
        let tick = self.0.core.borrow_mut().tick(now);
        match tick {
            Tick::Idle => self.0.timer.stop(),
            Tick::Withdrawn(answer) => {
                self.close(ui);
                answer(ui, Err(WITHDREW));
                set_status(ui, WITHDREW);
            }
            Tick::TimedOut(answer) => {
                self.close(ui);
                answer(ui, Err(TIMED_OUT));
            }
            Tick::Running { armed, seconds_left } => {
                ui.set_consent_armed(armed);
                ui.set_consent_seconds_left(seconds_left);
            }
        }
    }

    /// Closes the dialog.
    fn close(&self, ui: &App) {
        self.0.timer.stop();
        let was_open = ui.get_consent_open();
        ui.set_consent_open(false);
        ui.set_consent_armed(false);
        if was_open {
            ui.invoke_focus_after_consent();
        }
    }

    /// `withdrawn` is polled by the timer: true once nobody is waiting for the answer any more.
    pub fn ask_at(&self, ui: &App, req: &Request, network: bool, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>, now: Instant) {
        if self.is_open() {
            return answer(ui, Err(BUSY));
        }
        let editor_name = editor::with_session(|s| s.selected_path().file_name().map(|n| n.to_string_lossy().into_owned())).flatten();
        let audio = read_settings(ui).audio;
        let asked = self.0.core.borrow_mut().ask(req, network, audio, editor_name.as_deref(), answer, withdrawn, now);
        let t = match asked {
            Ok(t) => t,
            Err(answer) => return answer(ui, Err(BUSY)),
        };
        ui.set_consent_title(t.title.into());
        ui.set_consent_detail(t.detail.into());
        ui.set_consent_warning(t.warning.into());
        ui.set_consent_seconds_left(TIMEOUT.as_secs() as i32);
        // Rust owns this: a reopened dialog starts unarmed
        ui.set_consent_armed(false);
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
    fn ask(&self, h: &dyn AgentHost, req: &Request, network: bool, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>) {
        // no window left to ask in: refused
        match self.0.weak.upgrade() {
            Some(ui) => self.ask_at(&ui, req, network, answer, withdrawn, Instant::now()),
            None => answer(h, Err(recorder::control::DENIED)),
        }
    }

    fn cancel(&self, _: &dyn AgentHost, why: &'static str) {
        let Some(ui) = self.0.weak.upgrade() else { return };
        let ui = &ui;
        let pending = self.0.core.borrow_mut().cancel();
        self.close(ui);
        if let Some(answer) = pending {
            answer(ui, Err(why));
        }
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
    use recorder::control::{AudioArg, DENIED};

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
        c.ask_at(ui, req, false, Box::new(move |_, r| g.borrow_mut().push(r)), Rc::new(|| false), now);
        got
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
