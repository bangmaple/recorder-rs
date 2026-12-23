//! The microphone picker: a dropdown, a level bar and a notice. It captures only while it is live.

use std::time::Duration;

use gpui::{
    div, px, relative, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Task, Window,
};
use gpui_component::{searchable_list::SearchableVec, select::SelectEvent};
use recorder::audio::{
    devices::{list_inputs, InputDevice},
    preview::{Level, MicPreview},
};
use recorder::i18n::{tr, tr_known, trf};
use recorder::settings::MicChoice;

use crate::{
    state::AppState,
    theme,
    widgets::{hinted, Choice, Opt},
};

/// How often the level bar is read while live.
const TICK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub struct MicDeps {
    pub list: fn() -> Result<Vec<InputDevice>, String>,
    pub preview: fn(Option<String>) -> Box<dyn Level>,
}

impl MicDeps {
    pub fn real() -> MicDeps {
        MicDeps {
            list: list_inputs,
            preview: |mic| Box::new(MicPreview::start(mic)),
        }
    }
}

/// The saved microphone when the list does not have it.
fn unlisted<'a>(devices: &[InputDevice], saved: Option<&'a MicChoice>) -> Option<&'a MicChoice> {
    saved.filter(|m| devices.iter().all(|d| d.id != m.id))
}

/// The dropdown rows: the system default, the devices, then a saved microphone that is not among them.
/// It is only "not connected" once the devices are `listed`.
pub fn labels(devices: &[InputDevice], saved: Option<&MicChoice>, listed: bool) -> Vec<SharedString> {
    let mut rows = vec![SharedString::from(tr("System default").into_owned())];
    rows.extend(devices.iter().map(|d| SharedString::from(d.name.clone())));
    rows.extend(unlisted(devices, saved).map(|m| {
        if listed {
            SharedString::from(trf("{0} (not connected)", &[&m.name]))
        } else {
            SharedString::from(m.name.clone())
        }
    }));
    rows
}

/// What the bar and the notice show of the preview.
#[derive(Default, PartialEq)]
struct Heard {
    level: f32,
    error: Option<String>,
    fell_back: bool,
}

pub struct MicPicker {
    state: Entity<AppState>,
    deps: MicDeps,
    choice: Choice,
    /// The last list; None until the first one arrives.
    devices: Option<Result<Vec<InputDevice>, String>>,
    live: bool,
    preview: Option<Box<dyn Level>>,
    /// The microphone id the preview listens to.
    listening: Option<String>,
    heard: Heard,
    /// Dropped with `live`, which ends them.
    listing: Option<Task<()>>,
    ticking: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl MicPicker {
    pub fn new(state: Entity<AppState>, deps: MicDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = state.read(cx).store.stash.mic.clone();
        let choice = Choice::new(labels(&[], saved.as_ref(), false), index_of(&[], saved.as_ref()), window, cx);
        let subscriptions = vec![
            // a remote client can change the saved microphone under the picker
            cx.observe(&state, |this: &mut Self, state, cx| {
                if this.live && state.read(cx).store.stash.mic.as_ref().map(|m| &m.id) != this.listening.as_ref() {
                    this.listen(cx);
                }
                cx.notify()
            }),
            cx.subscribe_in(&choice.state, window, |this, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    this.pick(*index, cx);
                }
            }),
        ];
        MicPicker {
            state,
            deps,
            choice,
            devices: None,
            live: false,
            preview: None,
            listening: None,
            heard: Heard::default(),
            listing: None,
            ticking: None,
            _subscriptions: subscriptions,
        }
    }

    /// Lists devices and runs the preview only while true.
    pub fn set_live(&mut self, live: bool, cx: &mut Context<Self>) {
        if live == self.live {
            return;
        }
        self.live = live;
        if !live {
            (self.preview, self.listing, self.ticking) = (None, None, None);
            self.heard = Heard::default();
            cx.notify();
            return;
        }
        let list = self.deps.list;
        let job = cx.background_executor().spawn(async move { list() });
        self.listing = Some(cx.spawn(async move |this, cx| {
            let devices = job.await;
            let _ = this.update(cx, |this, cx| {
                this.devices = Some(devices);
                cx.notify();
            });
        }));
        self.listen(cx);
        self.ticking = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                break;
            }
        }));
    }

    /// A preview of the saved microphone, in place of the current one.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let id = self.state.read(cx).store.stash.mic.as_ref().map(|m| m.id.clone());
        self.listening = id.clone();
        // the old capture ends before the new one starts
        self.preview = None;
        self.preview = Some((self.deps.preview)(id));
        self.heard = Heard::default();
        cx.notify();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.preview else { return };
        let heard = Heard {
            level: p.level().clamp(0., 1.),
            error: p.error(),
            fell_back: p.fell_back(),
        };
        if heard != self.heard {
            self.heard = heard;
            cx.notify();
        }
    }

    fn devices(&self) -> &[InputDevice] {
        match &self.devices {
            Some(Ok(list)) => list,
            _ => &[],
        }
    }

    fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        let mic = match index.checked_sub(1) {
            None => None,
            Some(i) => match self.devices().get(i) {
                Some(d) => Some(MicChoice { id: d.id.clone(), name: d.name.clone() }),
                // the row of the unlisted microphone: it is the saved one already
                None => return,
            },
        };
        let changed = self.state.update(cx, |s, cx| {
            if s.locked() || s.store.stash.mic == mic {
                return false;
            }
            s.store.stash.mic = mic;
            if let Err(e) = s.persist() {
                s.put_status(e);
            }
            cx.notify();
            true
        });
        if changed && self.live {
            self.listen(cx);
        }
    }

    fn notice(&self, saved: Option<&MicChoice>) -> Option<SharedString> {
        let list_error = match &self.devices {
            Some(Err(e)) => Some(e),
            _ => None,
        };
        if let Some(e) = self.heard.error.as_ref().or(list_error) {
            return Some(tr_known(e).into_owned().into());
        }
        let missing = matches!(self.devices, Some(Ok(_))) && unlisted(self.devices(), saved).is_some();
        (missing || self.heard.fell_back).then(|| {
            tr("This microphone is not connected. The system default is used.").into_owned().into()
        })
    }
}

/// The row of the saved microphone.
fn index_of(devices: &[InputDevice], saved: Option<&MicChoice>) -> i32 {
    let Some(mic) = saved else { return 0 };
    1 + devices.iter().position(|d| d.id == mic.id).unwrap_or(devices.len()) as i32
}

impl Render for MicPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let s = self.state.read(cx);
        let (saved, locked) = (s.store.stash.mic.clone(), s.locked());
        let lock: Option<SharedString> = s.lock_hint().map(SharedString::from);
        let devices = self.devices();
        let rows = labels(devices, saved.as_ref(), matches!(self.devices, Some(Ok(_))));
        let index = index_of(devices, saved.as_ref());
        self.choice.sync(rows, index, window, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(hinted("mic-select", lock, self.choice.render(locked)))
            .child(
                div().debug_selector(|| "mic-level".into()).w(px(220.)).h(px(4.)).bg(t.muted).child(
                    div()
                        .debug_selector(|| "mic-level-fill".into())
                        .h_full()
                        .w(relative(self.heard.level))
                        .bg(t.primary),
                ),
            )
            .children(self.notice(saved.as_ref()).map(|text| {
                div()
                    .debug_selector(|| "mic-notice".into())
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child(text)
            }))
    }
}
