//! The agent consent dialog over `recorder::app::consent`. Only a mouse click on an armed Allow grants: Allow is not
//! focusable, Enter, Space, Escape and the backdrop deny.

use recorder::i18n::{tr, trf};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};

use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, Entity, FocusHandle, InteractiveElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, WindowId,
};
use recorder::app::{
    agent::{AgentHost, Answer, Consent},
    consent::{ConsentCore, Texts, Tick, ARM_AFTER, TIMEOUT, WITHDREW},
};
use recorder::control::{Request, BUSY, TIMED_OUT};

use crate::{
    host,
    modal::{self, act, button, face, Look},
    state::AppState,
    theme::Tokens,
};

/// Shared by the dispatcher (which asks) and the window (which shows and answers).
pub struct ConsentUi {
    pub core: RefCell<ConsentCore<Answer>>,
    pub texts: RefCell<Option<Texts>>,
    /// The window that has the dialog on screen, and since when.
    shown: Cell<Option<(WindowId, Instant)>>,
    pub armed: Cell<bool>,
    pub seconds_left: Cell<i32>,
    /// The open question is a phone's pairing, not an agent's request.
    pub pairing: Cell<bool>,
    /// A question was just opened: bring the window forward.
    pub activate: Cell<bool>,
    pub now: RefCell<Box<dyn Fn() -> Instant>>,
}

impl Default for ConsentUi {
    fn default() -> Self {
        ConsentUi {
            core: Default::default(),
            texts: Default::default(),
            shown: Cell::new(None),
            armed: Cell::new(false),
            pairing: Cell::new(false),
            seconds_left: Cell::new(0),
            activate: Cell::new(false),
            now: RefCell::new(Box::new(Instant::now)),
        }
    }
}

impl ConsentUi {
    fn now(&self) -> Instant {
        (self.now.borrow())()
    }

    pub fn is_open(&self) -> bool {
        self.core.borrow().is_open()
    }

    /// Puts the question just asked on screen.
    fn show(&self, texts: Texts, pairing: bool) {
        *self.texts.borrow_mut() = Some(texts);
        self.seconds_left.set(TIMEOUT.as_secs() as i32);
        self.armed.set(false);
        self.pairing.set(pairing);
        self.shown.set(None);
        self.activate.set(true);
    }

    /// "Pair *name*? code". The answer comes straight back with `BUSY` while another question is open.
    #[cfg(feature = "remote")]
    pub fn ask_pairing(&self, h: &dyn AgentHost, name: &str, code4: &str, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>) {
        let texts = recorder::app::consent::pairing_texts(name, code4);
        let now = self.now();
        let asked = self.core.borrow_mut().ask_texts(texts, answer, withdrawn, now);
        match asked {
            Ok(texts) => self.show(texts, true),
            Err(answer) => answer(h, Err(BUSY)),
        }
    }

    fn close(&self) {
        *self.texts.borrow_mut() = None;
        self.shown.set(None);
        self.armed.set(false);
    }
}

/// The dispatcher's handle on the dialog.
pub struct Asker(pub Rc<ConsentUi>);

impl Consent for Asker {
    fn ask(&self, h: &dyn AgentHost, req: &Request, network: bool, answer: Answer, withdrawn: Rc<dyn Fn() -> bool>) {
        let ui = &self.0;
        if ui.is_open() {
            return answer(h, Err(BUSY));
        }
        let (audio, editor_name) = (h.settings().audio, h.editor().name);
        let now = ui.now();
        let asked = ui.core.borrow_mut().ask(req, network, audio, editor_name.as_deref(), answer, withdrawn, now);
        match asked {
            Ok(texts) => ui.show(texts, false),
            Err(answer) => answer(h, Err(BUSY)),
        }
    }

    fn cancel(&self, h: &dyn AgentHost, why: &'static str) {
        let answer = self.0.core.borrow_mut().cancel();
        self.0.close();
        if let Some(answer) = answer {
            answer(h, Err(why));
        }
    }
}

/// The user's click.
pub fn answer(state: &Entity<AppState>, allow: bool, cx: &mut App) {
    let ui = state.read(cx).agents.consent.clone();
    if allow && !ui.armed.get() {
        return;
    }
    let now = ui.now();
    let answered = ui.core.borrow_mut().answer_at(allow, now);
    ui.close();
    host::with_host(state, cx, |h, _| {
        if let Some((answer, result)) = answered {
            answer(h, result);
        }
    });
}

/// The 250 ms timer: arms Allow, counts down, denies at the deadline, takes down a withdrawn question.
pub fn tick(state: &Entity<AppState>, cx: &mut App) {
    let ui = state.read(cx).agents.consent.clone();
    let now = ui.now();
    let tick = ui.core.borrow_mut().tick(now);
    match tick {
        Tick::Idle => {}
        Tick::Running { armed, seconds_left } => {
            let seen = ui.shown.get().is_some_and(|(_, at)| now.saturating_duration_since(at) >= ARM_AFTER);
            ui.armed.set(armed && seen);
            ui.seconds_left.set(seconds_left);
            state.update(cx, |_, cx| cx.notify());
        }
        Tick::Withdrawn(answer) => {
            ui.close();
            let line = if ui.pairing.get() { tr("The phone stopped waiting") } else { WITHDREW.into() };
            host::with_host(state, cx, |h, _| {
                answer(h, Err(WITHDREW));
                recorder::app::record::Host::set_status(h, line.into_owned());
            });
        }
        Tick::TimedOut(answer) => {
            ui.close();
            host::with_host(state, cx, |h, _| answer(h, Err(TIMED_OUT)));
        }
    }
}

/// Drawn above everything while a question is open; the focus starts and stays on Deny.
pub fn overlay(
    state: &Entity<AppState>,
    deny: &FocusHandle,
    dialog: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
    t: &Tokens,
) -> Option<AnyElement> {
    let ui = state.read(cx).agents.consent.clone();
    let texts = ui.texts.borrow();
    let texts = texts.as_ref()?;
    let id = window.window_handle().window_id();
    if ui.shown.get().is_none_or(|(w, _)| w != id) {
        // a window that has not shown the question yet starts unarmed
        ui.shown.set(Some((id, ui.now())));
        ui.armed.set(false);
    }
    modal::keep_focus(dialog, deny, window, cx);
    let refuse = {
        let state = state.clone();
        act(move |_, cx| answer(&state, false, cx))
    };
    let allow = {
        let state = state.clone();
        let armed = ui.armed.get();
        // no handler while unarmed: a press begun then must not count when released after arming
        face("consent-allow", tr("Allow").into_owned(), Look::Primary, armed, t).when(armed, |d| {
            d.on_click(move |e: &ClickEvent, _, cx| {
                // the keyboard can only ever refuse
                if matches!(e, ClickEvent::Mouse(_)) {
                    answer(&state, true, cx);
                }
            })
        })
    };
    let card = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(modal::title(texts.title.clone()))
        .child(div().debug_selector(|| "consent-detail".into()).child(modal::text(texts.detail.clone(), t)))
        .children((!texts.warning.is_empty()).then(|| div().text_size(px(14.)).text_color(t.destructive_text).child(texts.warning.clone())))
        .child(modal::text(trf("Denied automatically in {0} s", &[&ui.seconds_left.get()]), t))
        .child(
            modal::buttons()
                .child(button("consent-deny", tr("Deny").into_owned(), Look::Outline, true, Some(deny), t, refuse.clone()))
                .child(allow),
        );
    Some(modal::top_modal("consent-dialog", dialog, card, refuse, t))
}
