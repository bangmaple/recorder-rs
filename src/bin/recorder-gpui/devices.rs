//! The device dialog and the window picker over the shared `DevicePicker` and `WindowPicker`. Window titles live only
//! in the open picker.

use std::sync::{Arc, Mutex};

use gpui::{
    div, img, prelude::FluentBuilder as _, px, AnyElement, AppContext, Context, Entity, FocusHandle, ImageSource,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    searchable_list::SearchableVec,
    select::SelectEvent,
    tooltip::Tooltip,
};
use recorder::app::{
    devices::{DeviceEvent, DevicePicker, DevicePost},
    window_pick::{still_there, WindowPicker},
};
use recorder::capture::dshow::{PREVIEW_H, PREVIEW_W};
use recorder::capture::windows::{self as cw, RealWindows, WinRow, WindowSource};
use recorder::i18n::tr;

use crate::{
    host::Msg,
    modal::{self, act, button, Look},
    state::AppState,
    theme::{self, Tokens},
    widgets::{setting_row, Choice, Opt},
};

type Source = Arc<dyn WindowSource + Send + Sync>;
/// `(hwnd, pid, exe)` of the window chosen this session, with the list it was chosen from.
type Chosen = ((u64, u32, String), Source);

static CHOSEN: Mutex<Option<Chosen>> = Mutex::new(None);

/// The window the user chose, only while it is still that exact window.
pub fn chosen_window(exe: &str) -> Option<u64> {
    let (chosen, source) = CHOSEN.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    still_there(&*source, &chosen, exe)
}

pub struct Devices {
    pub picker: DevicePicker,
    pub windows: WindowPicker,
    /// Tests put a fake list here.
    pub source: Source,
    /// The dialog's still frame, BGRA.
    pub preview: Option<Arc<RenderImage>>,
    /// Bring the window to the front at the next chance (`with_host` has the context).
    pub activate: bool,
}

impl Default for Devices {
    fn default() -> Self {
        Devices {
            picker: DevicePicker::default(),
            windows: WindowPicker::default(),
            source: Arc::new(RealWindows),
            preview: None,
            activate: false,
        }
    }
}

fn picture(mut rgba: Vec<u8>) -> Option<Arc<RenderImage>> {
    rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    let buffer = image::RgbaImage::from_raw(PREVIEW_W, PREVIEW_H, rgba)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl AppState {
    fn device_post(&self) -> DevicePost {
        let jobs = Mutex::new(self.jobs.clone());
        Arc::new(move |ev| jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Devices(ev)).is_ok())
    }

    /// Opens the dialog and lists devices on a worker.
    pub fn open_device(&mut self) {
        let post = self.device_post();
        self.devices.picker.open(&post);
    }

    /// Lists the windows on a worker, then shows the picker. Where the system's dialog picks the window, this is
    /// "choose again": the saved permission is dropped (it would bring back the same window for ever), so the next
    /// REC shows the dialog.
    pub fn open_picker(&mut self) {
        if (self.sys.portal_window)() {
            #[cfg(target_os = "linux")]
            if let Some(dir) = (self.sys.state_dir)().filter(|_| !self.locked()) {
                use recorder::platform::linux::{portal::SourceKind, token_store};
                token_store::forget(&dir, SourceKind::Window);
            }
            return;
        }
        self.devices.activate = true;
        if !self.devices.windows.begin_load() {
            return;
        }
        let (jobs, source, last) = (self.jobs.clone(), self.devices.source.clone(), self.store.stash.window_exe.clone());
        std::thread::spawn(move || {
            let _ = jobs.send(Msg::Windows(cw::pickable(source.list(), last.as_deref())));
        });
    }

    /// Takes over what the dialog changed: the frame (the old one is freed) and the device name on the status line.
    fn device_changed(&mut self, cx: &mut Context<Self>) {
        let changes = self.devices.picker.take_changes();
        if changes.preview || !self.devices.picker.model.open {
            let frame = self.devices.picker.model.preview.clone().filter(|_| self.devices.picker.model.open);
            if let Some(old) = std::mem::replace(&mut self.devices.preview, frame.and_then(picture)) {
                cx.drop_image(old, None);
            }
        }
        self.refresh_summary();
        cx.notify();
    }

    pub fn device_event(&mut self, ev: DeviceEvent, cx: &mut Context<Self>) {
        let (saved, post) = (self.store.stash.clone(), self.device_post());
        self.devices.picker.apply(ev, &saved, &post);
        self.device_changed(cx);
    }

    fn device_pick(&mut self, row: i32, i: i32, cx: &mut Context<Self>) {
        let (saved, post) = (self.store.stash.clone(), self.device_post());
        self.devices.picker.picked(row, i, &saved, &post);
        self.device_changed(cx);
    }

    fn device_refresh(&mut self, cx: &mut Context<Self>) {
        self.open_device();
        self.device_changed(cx);
    }

    fn device_cancel(&mut self, cx: &mut Context<Self>) {
        self.devices.picker.cancel();
        self.device_changed(cx);
    }

    fn device_ok(&mut self, cx: &mut Context<Self>) {
        if let Some(chosen) = self.devices.picker.ok() {
            let stash = &mut self.store.stash;
            stash.device_video = Some(chosen.video);
            stash.device_audio = chosen.audio;
            stash.device_format = chosen.format;
            self.controls.record_mode = 3;
            self.changed(cx);
        }
        self.device_changed(cx);
    }

    pub fn windows_listed(&mut self, rows: Vec<WinRow>, cx: &mut Context<Self>) {
        self.devices.windows.loaded(rows);
        cx.notify();
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.devices.windows.close();
        cx.notify();
    }

    fn choose_window(&mut self, i: i32, cx: &mut Context<Self>) {
        let Some(row) = self.devices.windows.choose(i) else { return };
        let chosen = ((row.hwnd, row.pid, row.exe.clone()), self.devices.source.clone());
        *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(chosen);
        self.store.stash.window_exe = Some(row.exe);
        self.controls.record_mode = 2;
        self.changed(cx);
    }
}

/// The two dialogs; draws nothing while both are closed.
pub struct DeviceViews {
    state: Entity<AppState>,
    choices: [Choice; 3],
    search: Entity<InputState>,
    device_open: bool,
    picker_open: bool,
    dialog: FocusHandle,
    cancel: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

fn lists(s: &AppState) -> [(Vec<SharedString>, i32); 3] {
    let m = &s.devices.picker.model;
    let shared = |v: &[String]| v.iter().map(|x| SharedString::from(x.clone())).collect::<Vec<_>>();
    [(shared(&m.videos), m.video_index), (shared(&m.formats), m.format_index), (shared(&m.audios), m.audio_index)]
}

impl DeviceViews {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let choices = [0; 3].map(|_| Choice::new(Vec::new(), -1, window, cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search windows").into_owned()));
        let mut subscriptions = vec![cx.observe(&state, |_, _, cx| cx.notify())];
        for (row, choice) in choices.iter().enumerate() {
            subscriptions.push(cx.subscribe_in(&choice.state, window, move |this: &mut Self, _, event, _, cx| {
                if let SelectEvent::<SearchableVec<Opt>>::Confirm(Some(index)) = event {
                    let index = *index as i32;
                    this.state.update(cx, |s, cx| s.device_pick(row as i32, index, cx));
                }
            }));
        }
        subscriptions.push(cx.subscribe_in(&search, window, |this: &mut Self, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                this.state.update(cx, |s, cx| {
                    s.devices.windows.search(&q);
                    cx.notify();
                });
            }
        }));
        // the focused control went away (a button disabled itself, a row was searched away): keys would go nowhere
        subscriptions.push(cx.on_focus_lost(window, |this: &mut Self, window, cx| {
            let s = this.state.read(cx);
            if (s.devices.picker.model.open || s.devices.windows.open) && !s.agents.consent.is_open() {
                window.focus(&this.cancel, cx);
            }
        }));
        DeviceViews {
            state,
            choices,
            search,
            device_open: false,
            picker_open: false,
            dialog: cx.focus_handle(),
            cancel: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn picker(&mut self, window: &mut Window, cx: &mut Context<Self>, t: &Tokens) -> AnyElement {
        if !self.picker_open {
            self.search.update(cx, |s, cx| {
                // the language may have changed since the field was made
                s.set_placeholder(tr("Search windows").into_owned(), window, cx);
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        }
        let close = {
            let state = self.state.clone();
            act(move |_, cx| state.update(cx, |s, cx| s.close_picker(cx)))
        };
        let rows: Vec<WinRow> = self.state.read(cx).devices.windows.rows().cloned().collect();
        let ring = t.ring;
        let row = |i: usize, r: &WinRow| {
            let state = self.state.clone();
            let hint: SharedString = format!("{}\n{}", r.title, r.exe).into();
            div()
                .id(("window-row", i))
                .debug_selector(move || format!("window-row-{i}"))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(44.))
                .px(px(8.))
                .border_2()
                .border_color(gpui::transparent_black())
                .rounded(theme::RADIUS_MD)
                .tooltip(move |window, cx| {
                    let hint = hint.clone();
                    Tooltip::element(move |_, _| div().child(hint.clone())).build(window, cx)
                })
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(r.title.clone()))
                .child(
                    div()
                        .max_w(px(160.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(t.muted_foreground)
                        .child(if r.minimized { tr("Restore the window to record it").into_owned() } else { r.exe.clone() }),
                )
                .map(|d| {
                    if r.minimized {
                        d.opacity(0.5)
                    } else {
                        d.cursor_pointer()
                            .tab_index(0)
                            .focus_visible(move |d| d.border_color(ring))
                            .on_click(move |_, _, cx| state.update(cx, |s, cx| s.choose_window(i as i32, cx)))
                    }
                })
        };
        let card = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(modal::title(tr("Choose a window to record").into_owned()))
            .child(div().debug_selector(|| "window-search".into()).child(Input::new(&self.search)))
            .child(
                div()
                    .id("window-rows")
                    .flex()
                    .flex_col()
                    .max_h(px(264.))
                    .overflow_y_scroll()
                    .children(rows.iter().enumerate().map(|(i, r)| row(i, r)))
                    .when(rows.is_empty(), |d| d.child(modal::text(tr("No window to record").into_owned(), t))),
            )
            .child(modal::buttons().child(button("picker-cancel", tr("Cancel").into_owned(), Look::Outline, true, Some(&self.cancel), t, close.clone())));
        modal::modal("window-picker", &self.dialog, card, close, t)
    }

    fn device(&mut self, was_open: bool, window: &mut Window, cx: &mut Context<Self>, t: &Tokens) -> AnyElement {
        let lists = lists(self.state.read(cx));
        for (choice, (labels, index)) in self.choices.iter().zip(lists) {
            choice.sync(labels, index, window, cx);
        }
        if !was_open {
            modal::keep_focus(&self.dialog, &self.cancel, window, cx);
        }
        let run = |f: fn(&mut AppState, &mut Context<AppState>)| {
            let state = self.state.clone();
            act(move |_, cx| state.update(cx, f))
        };
        let s = self.state.read(cx);
        let m = &s.devices.picker.model;
        let (working, chosen, status) = (m.working, m.video_index >= 0, m.status.clone());
        let preview = s.devices.preview.clone();
        let card = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(modal::title(tr("Device recording").into_owned()))
            .children(["Video device", "Format", "Audio"].iter().zip(&self.choices).map(|(label, choice)| { // tr
                setting_row(tr(label).into_owned(), choice.render(working))
            }))
            .child(
                div()
                    .debug_selector(|| "device-preview".into())
                    .h(px(180.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(t.surface_2)
                    .map(|d| match preview {
                        Some(frame) => d.child(img(ImageSource::Render(frame)).size_full().object_fit(ObjectFit::Contain)),
                        None => d.text_color(t.muted_foreground).child(tr("No preview").into_owned()),
                    }),
            )
            .child(modal::text(status, t))
            .child(
                modal::buttons()
                    .child(button("device-refresh", tr("Refresh").into_owned(), Look::Outline, !working, None, t, run(AppState::device_refresh)))
                    .child(button("device-cancel", tr("Cancel").into_owned(), Look::Outline, true, Some(&self.cancel), t, run(AppState::device_cancel)))
                    .child(button("device-ok", "OK", Look::Primary, !working && chosen, None, t, run(AppState::device_ok))),
            );
        modal::modal("device-dialog", &self.dialog, card, run(AppState::device_cancel), t)
    }
}

impl Render for DeviceViews {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let (device, picker) = {
            let s = self.state.read(cx);
            (s.devices.picker.model.open, s.devices.windows.open)
        };
        let was_device = std::mem::replace(&mut self.device_open, device);
        let picker_el = picker.then(|| self.picker(window, cx, &t));
        self.picker_open = picker;
        let device_el = device.then(|| self.device(was_device, window, cx, &t));
        device_el.or(picker_el).unwrap_or_else(|| div().into_any_element())
    }
}

