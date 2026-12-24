//! Home > Videos / Images / Audios (`ui/pages/media.slint`) and the delete dialog, over `recorder::app::videos`.

use recorder::i18n::{trf};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui::{
    div, img, prelude::FluentBuilder as _, px, uniform_list, AnyElement, App, Context, Entity, FocusHandle,
    FontWeight, ImageSource, InteractiveElement, IntoElement, KeyDownEvent, ObjectFit, ParentElement, RenderImage,
    ScrollStrategy, SharedString, StatefulInteractiveElement, Styled, StyledImage, UniformListScrollHandle, Window,
};
use recorder::app::shell_open::open_failed;
use recorder::app::{
    settings::{effective_dir, pick},
    videos::{copy_payload, edit_refusal, Library, Selection, COPY_MAX_BYTES, SORTS},
};
use recorder::i18n::tr;
use recorder::settings::ensure_output_dir;
use recorder::videos::{self, MediaKind, VideoEntry};
use recorder::videos_state::{guard_delete, DeleteError, ProbeKey};

use crate::{
    modal::{self, act, button, Look},
    state::{AppState, Page},
    theme::{self, Tokens},
};

pub const RESCAN: Duration = Duration::from_secs(2);
const ROW: f32 = 36.;

pub type Trash = Box<dyn FnOnce(&Path) -> Result<(), String> + Send>;
pub type Done = Box<dyn FnOnce(Result<(), String>) + Send>;

pub struct VideosUi {
    pub lib: Library,
    pub sort: i32,
    pub details: Vec<SharedString>,
    pub preview: Option<Arc<RenderImage>>,
    /// The delete dialog: the row it was opened for and its name.
    pub confirm: Option<(i32, String)>,
    /// The Recycle Bin call; tests put a fake here.
    pub delete: fn(&Path) -> Result<(), String>,
    pub scroll: UniformListScrollHandle,
    pub list_focus: FocusHandle,
    pub delete_focus: FocusHandle,
    pub dialog: FocusHandle,
    pub cancel_focus: FocusHandle,
}

impl VideosUi {
    pub fn new(cx: &mut App) -> VideosUi {
        VideosUi {
            lib: Library::default(),
            sort: 0,
            details: Vec::new(),
            preview: None,
            confirm: None,
            delete: videos::delete_to_trash,
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            delete_focus: cx.focus_handle(),
            dialog: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
        }
    }
}

fn bgra(w: u32, h: u32, mut px: Vec<u8>) -> Option<Arc<RenderImage>> {
    px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    let buf = image::RgbaImage::from_raw(w, h, px)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

impl AppState {
    /// A media tab is on screen.
    pub fn media_shown(&self) -> bool {
        self.showing(Page::Home) && self.home_tab > 0 && !(self.tray && self.window.is_none())
    }

    /// Lists the folder of the shown tab again; `select` (a new recording) is selected when the list lands.
    pub fn list_videos(&mut self, select: Option<PathBuf>, cx: &mut Context<Self>) {
        let kind = match self.home_tab {
            1 => Some(MediaKind::Video),
            2 => Some(MediaKind::Image),
            3 => Some(MediaKind::Audio),
            _ => None,
        };
        if kind.is_some_and(|k| self.videos.lib.set_kind(k)) {
            self.videos.confirm = None;
            self.videos.details.clear();
            self.set_preview(None, cx);
        }
        let (generation, kind) = self.videos.lib.begin_scan(select);
        let dir = effective_dir(PathBuf::from(&self.controls.out_dir));
        let scan = cx.background_executor().spawn(async move { videos::scan_kind(&dir, kind) });
        cx.spawn(async move |this, cx| {
            let list = scan.await;
            let _ = this.update(cx, |s, cx| s.apply_videos(generation, list, cx));
        })
        .detach();
    }

    fn apply_videos(&mut self, generation: u64, list: Vec<VideoEntry>, cx: &mut Context<Self>) {
        let v = &mut self.videos;
        let name = v.confirm.as_ref().map(|c| c.1.as_str());
        let Some(applied) = v.lib.apply_scan(generation, list, pick(&SORTS, v.sort), name) else {
            return;
        };
        match applied.dialog {
            // the file is gone or was replaced
            Some(None) => v.confirm = None,
            Some(Some(i)) => {
                if let Some(c) = &mut v.confirm {
                    c.0 = i as i32;
                }
            }
            None => {}
        }
        self.select_video(applied.selected, cx);
    }

    fn set_preview(&mut self, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if let Some(old) = std::mem::replace(&mut self.videos.preview, image) {
            cx.drop_image(old, None);
        }
    }

    pub fn select_video(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        cx.notify();
        let Some(selection) = self.videos.lib.select(index) else { return };
        self.videos.details.clear();
        self.set_preview(None, cx);
        match selection {
            Selection::Clear => {}
            Selection::Audio { transcript } => {
                if transcript {
                    self.videos.details.push(tr("Transcript").into_owned().into());
                }
            }
            Selection::Image(path, key) => {
                let job = cx.background_executor().spawn(async move { videos::decode_preview(&path, 480) });
                cx.spawn(async move |this, cx| {
                    let decoded = job.await;
                    let _ = this.update(cx, |s, cx| {
                        if !s.videos.lib.keeps(&key) {
                            return;
                        }
                        if let Ok((w, h, px)) = decoded {
                            s.set_preview(bgra(w, h, px), cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Selection::Video(path, key) => {
                if let Some(job) = self.videos.lib.probe_request((path, key)) {
                    self.run_probe(job, cx);
                }
            }
        }
    }

    fn run_probe(&mut self, (path, key): (PathBuf, ProbeKey), cx: &mut Context<Self>) {
        let job = cx.background_executor().spawn(async move {
            recorder::editor::probe::probe(&path).ok().map(|i| videos::details_badges(&i))
        });
        cx.spawn(async move |this, cx| {
            let badges = job.await;
            let _ = this.update(cx, |s, cx| {
                let next = s.videos.lib.probe_finish();
                if let Some(badges) = badges.filter(|_| s.videos.lib.keeps(&key)) {
                    s.videos.details = badges.into_iter().map(Into::into).collect();
                    cx.notify();
                }
                if let Some(job) = next {
                    s.run_probe(job, cx);
                }
            });
        })
        .detach();
    }

    pub fn sort_videos(&mut self, sort: i32, cx: &mut Context<Self>) {
        self.videos.sort = sort;
        self.videos.lib.sort(pick(&SORTS, sort));
        let at = self.videos.lib.position(self.videos.lib.selected.as_deref());
        self.select_video(at, cx);
    }

    fn selected_video(&self) -> Option<(i32, VideoEntry)> {
        let i = self.videos.lib.position(self.videos.lib.selected.as_deref())?;
        Some((i as i32, self.videos.lib.entries[i].clone()))
    }

    /// Runs the desktop's own handler off the UI thread; a late error never overwrites a newer status.
    pub(crate) fn open_outside(&mut self, work: impl FnOnce(fn(&Path) -> Result<(), usize>) -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        let (play, at) = (self.sys.play, self.status_gen.now());
        let job = cx.background_executor().spawn(async move { work(play) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = job.await {
                let _ = this.update(cx, |s, cx| {
                    if s.status_gen.now() == at {
                        s.set_status(e, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn play_video(&mut self, cx: &mut Context<Self>) {
        let Some((_, e)) = self.selected_video().filter(|_| !self.busy) else { return };
        self.open_outside(
            move |play| play(&e.path).map_err(|code| open_failed(&e.name, code)),
            cx,
        );
    }

    pub fn open_video_folder(&mut self, cx: &mut Context<Self>) {
        let dir = effective_dir(PathBuf::from(&self.controls.out_dir));
        self.open_outside(
            move |play| {
                ensure_output_dir(&dir).and_then(|_| {
                    play(&dir).map_err(|code| open_failed(&dir.display().to_string(), code))
                })
            },
            cx,
        );
    }

    pub fn edit_video(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.videos.lib.kind != MediaKind::Video {
            return;
        }
        let Some((i, e)) = self.selected_video() else { return };
        match self.videos.lib.resolve_edit(i, &e.name) {
            Ok(e) => self.open_editor(vec![e.path], cx),
            Err(err) => {
                if let Some(msg) = edit_refusal(&err, &e.name) {
                    self.set_status(msg, cx);
                }
                if err == DeleteError::Changed {
                    self.list_videos(None, cx);
                }
            }
        }
    }

    pub fn copy_image(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.videos.lib.kind != MediaKind::Image {
            return;
        }
        let Some((i, e)) = self.selected_video() else { return };
        // the row must still be this file, and not be on its way to the Recycle Bin
        let Ok(e) = self.videos.lib.resolve_copy(i, &e.name) else { return };
        let job = cx.background_executor().spawn(async move { copy_payload(&e.path, COPY_MAX_BYTES) });
        cx.spawn(async move |this, cx| {
            let payload = job.await;
            let _ = this.update(cx, |s, cx| match payload.and_then(|d| (s.sys.clipboard)(&d)) {
                Ok(()) => s.set_status(tr("Image copied").into_owned(), cx),
                Err(e) => s.set_status(recorder::i18n::tr_known(&e).into_owned(), cx),
            });
        })
        .detach();
    }

    fn can_delete(&self) -> bool {
        self.selected_video().is_some_and(|(_, e)| {
            !self.busy && self.videos.lib.active.as_ref() != Some(&e.path) && !self.videos.lib.deleting.contains(&e.path)
        })
    }

    /// The Delete button: asks first.
    pub fn ask_delete(&mut self, cx: &mut Context<Self>) {
        if let Some((i, e)) = self.selected_video().filter(|_| self.can_delete()) {
            self.videos.confirm = Some((i, e.name));
            cx.notify();
        }
    }

    /// The dialog's confirm: the row is resolved again, then moved to the Recycle Bin.
    pub fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        let Some((i, name)) = self.videos.confirm.take() else { return };
        cx.notify();
        match self.videos.lib.resolve_delete(i, &name, self.busy) {
            Ok(e) => {
                let delete = self.videos.delete;
                self.trash(e.name, e.path, Box::new(delete), Box::new(|_| {}), cx);
            }
            Err(DeleteError::Busy | DeleteError::InFlight) => {}
            Err(DeleteError::Recording) => self.set_status(trf("{0} is being recorded", &[&name]), cx),
            Err(DeleteError::Changed) => {
                self.set_status(tr("That file changed — nothing deleted").into_owned(), cx);
                self.list_videos(None, cx);
            }
        }
    }

    /// Moves `path` to the Recycle Bin off the UI thread while its row shows it; `done` gets the outcome.
    pub fn trash(&mut self, name: String, path: PathBuf, trash: Trash, done: Done, cx: &mut Context<Self>) {
        self.videos.lib.begin_delete(path.clone());
        cx.notify();
        let at = path.clone();
        let job = cx.background_executor().spawn(async move {
            // a panic in the trash backend must still reach the completion, or the file stays guarded for good
            let res = guard_delete(|| trash(&at));
            done(res.clone());
            res
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            let _ = this.update(cx, |s, cx| {
                s.videos.lib.end_delete(&path);
                match res {
                    Ok(()) => s.set_status(trf("Moved {0} to the {1}", &[&name, &tr(videos::BIN)]), cx),
                    Err(e) => s.set_status(recorder::i18n::tr_known(&e).into_owned(), cx),
                }
                s.list_videos(None, cx);
            });
        })
        .detach();
    }

    fn move_to(&mut self, to: usize, cx: &mut Context<Self>) {
        self.videos.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        self.select_video(Some(to), cx);
    }

    fn list_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let len = self.videos.lib.entries.len();
        if len == 0 {
            return false;
        }
        let at = self.videos.lib.position(self.videos.lib.selected.as_deref());
        match key {
            "down" => self.move_to(at.map_or(0, |i| (i + 1).min(len - 1)), cx),
            "up" => self.move_to(at.map_or(0, |i| i.saturating_sub(1)), cx),
            "home" => self.move_to(0, cx),
            "end" => self.move_to(len - 1, cx),
            "enter" => self.play_video(cx),
            "delete" => self.ask_delete(cx),
            _ => return false,
        }
        true
    }
}

/// Relists when a media tab comes on screen or the recording state changes, then every `RESCAN` while it is shown.
pub fn start(state: &Entity<AppState>, cx: &mut App) {
    let mut seen = (false, 0, false, String::new());
    cx.observe(state, move |state, cx| {
        let s = state.read(cx);
        let now = (s.media_shown(), s.home_tab, s.recording, s.controls.out_dir.clone());
        if now != seen {
            seen = now;
            if seen.0 {
                state.update(cx, |s, cx| s.list_videos(None, cx));
            }
        }
    })
    .detach();
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(RESCAN).await;
        let Some(state) = weak.upgrade() else { break };
        state.update(cx, |s, cx| {
            if s.media_shown() {
                s.list_videos(None, cx);
            }
        });
    })
    .detach();
}

fn on(state: &Entity<AppState>, f: fn(&mut AppState, &mut Context<AppState>)) -> modal::Act {
    let state = state.clone();
    act(move |_, cx| state.update(cx, f))
}

fn rows(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> AnyElement {
    let (len, state, list) = (s.videos.lib.entries.len(), state.clone(), s.videos.list_focus.clone());
    let (selected_bg, hover, line, muted) = (t.surface_2, t.surface_1, t.border_hairline, t.muted_foreground);
    uniform_list("media-rows", len, move |range, _, cx| {
        let s = state.read(cx);
        let lib = &s.videos.lib;
        range
            .filter_map(|i| lib.entries.get(i).map(|e| (i, e)))
            .map(|(i, e)| {
                let (name, size, date) = videos::row_strings(e);
                let selected = lib.selected.as_ref() == Some(&e.path);
                let (state, list) = (state.clone(), list.clone());
                div()
                    .id(("media-row", i))
                    .debug_selector(move || format!("media-row-{i}"))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(12.))
                    .h(px(ROW))
                    .w_full()
                    .border_b_1()
                    .border_color(line)
                    .when(selected, |d| d.bg(selected_bg).font_weight(FontWeight::SEMIBOLD))
                    .when(!selected, |d| d.hover(move |d| d.bg(hover)))
                    .when(lib.deleting.contains(&e.path), |d| d.opacity(0.4))
                    .cursor_pointer()
                    .on_click(move |e, window, cx| {
                        window.focus(&list, cx);
                        state.update(cx, |s, cx| {
                            s.select_video(Some(i), cx);
                            // a double click opens, like Enter
                            if e.click_count() == 2 {
                                s.play_video(cx);
                            }
                        });
                    })
                    .child(div().flex_1().min_w_0().text_size(px(14.)).text_ellipsis().overflow_hidden().whitespace_nowrap().child(name))
                    .child(div().w(px(70.)).flex_none().text_right().text_size(px(13.)).text_color(muted).child(size))
                    .child(div().w(px(120.)).flex_none().text_right().text_size(px(13.)).text_color(muted).child(date))
            })
            .collect::<Vec<_>>()
    })
    .track_scroll(&s.videos.scroll)
    .size_full()
    .into_any_element()
}

/// The tab's page under the tab strip.
pub fn page(state: &Entity<AppState>, s: &AppState, t: &Tokens) -> AnyElement {
    let v = &s.videos;
    let kind = v.lib.kind;
    let dir = effective_dir(PathBuf::from(&s.controls.out_dir)).display().to_string();
    let selected = s.selected_video();
    let has = selected.is_some();
    let recorded = selected.as_ref().is_some_and(|(_, e)| v.lib.active.as_ref() == Some(&e.path));
    let deleting = selected.as_ref().is_some_and(|(_, e)| v.lib.deleting.contains(&e.path));
    let empty = match kind {
        MediaKind::Image => recorder::i18n::trf("No images in {0}", &[&dir]),
        MediaKind::Audio => recorder::i18n::trf("No audio files in {0}", &[&dir]),
        MediaKind::Video => trf("No recordings in {0}", &[&dir]),
    };
    let keys = state.clone();
    let ring = t.ring;
    let sorts = ["Date", "Name", "Size"]; // tr
    let sort = v.sort;
    let sorting = state.clone();
    let link = state.clone();
    let actions = div()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .child(button(
            "media-play",
            if kind == MediaKind::Image { tr("Open").into_owned() } else { tr("Play").into_owned() },
            Look::Primary,
            has && !s.busy,
            None,
            t,
            on(state, AppState::play_video),
        ))
        .when(kind == MediaKind::Image, |d| {
            d.child(button("media-copy", tr("Copy").into_owned(), Look::Outline, has && !s.busy, None, t, on(state, AppState::copy_image)))
        })
        .when(kind == MediaKind::Video, |d| {
            let enabled = has && !s.busy && !recorded && !deleting;
            d.child(button("media-edit", tr("Edit").into_owned(), Look::Outline, enabled, None, t, on(state, AppState::edit_video)))
        })
        .child(button("media-folder", tr("Open folder").into_owned(), Look::Outline, true, None, t, on(state, AppState::open_video_folder)))
        .child(button("media-delete", tr("Delete").into_owned(), Look::Danger, s.can_delete(), Some(&v.delete_focus), t, on(state, AppState::ask_delete)));
    let why = if recorded {
        Some("Being recorded") // tr
    } else if deleting {
        Some(if cfg!(windows) {
            "Moving to the Recycle Bin…" // tr
        } else {
            "Moving to the Trash…" // tr
        })
    } else if s.busy && has {
        Some("Locked while working") // tr
    } else {
        None
    };
    div()
        .flex()
        .flex_1()
        .min_h_0()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .id("media-dir")
                        .debug_selector(|| "media-dir".into())
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .tab_index(0)
                        .border_b_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(move |d| d.border_color(ring))
                        .text_size(px(13.))
                        .text_color(t.muted_foreground)
                        .on_click(move |_, _, cx| link.update(cx, |s, cx| s.open_video_folder(cx)))
                        .child(dir),
                )
                .children(sorts.iter().enumerate().map(|(i, label)| {
                    let state = sorting.clone();
                    let id = ["sort-date", "sort-name", "sort-size"][i];
                    button(
                        id,
                        *label,
                        if sort == i as i32 { Look::Primary } else { Look::Outline },
                        true,
                        None,
                        t,
                        act(move |_, cx| state.update(cx, |s, cx| s.sort_videos(i as i32, cx))),
                    )
                })),
        )
        .child(
            div()
                .id("media-list")
                .debug_selector(|| "media-list".into())
                .track_focus(&v.list_focus)
                .on_key_down(move |e: &KeyDownEvent, _, cx| {
                    if keys.update(cx, |s, cx| s.list_key(&e.keystroke.key, cx)) {
                        cx.stop_propagation();
                    }
                })
                .flex_1()
                .min_h(px(72.))
                .overflow_hidden()
                .bg(t.card)
                .border_1()
                .border_color(t.border_hairline)
                .focus_visible(move |d| d.border_color(ring))
                .rounded(theme::RADIUS_LG)
                .when(v.lib.entries.is_empty(), |d| {
                    d.flex().items_center().justify_center().p(px(16.)).child(
                        div().debug_selector(|| "media-empty".into()).text_center().text_size(px(13.)).text_color(t.muted_foreground).child(empty),
                    )
                })
                .when(!v.lib.entries.is_empty(), |d| d.child(rows(state, s, t))),
        )
        .children(v.preview.clone().filter(|_| kind == MediaKind::Image).map(|p| {
            div()
                .debug_selector(|| "media-preview".into())
                .h(px(110.))
                .flex_none()
                .relative()
                // sized by the box: with a height alone the picture keeps its own size and covers what follows
                .child(img(ImageSource::Render(p)).debug_selector(|| "media-image".into()).absolute().size_full().object_fit(ObjectFit::Contain))
        }))
        // the row keeps its height while the probe runs
        .child(div().flex().flex_none().gap(px(6.)).h(px(22.)).children(v.details.iter().map(|b| {
            div()
                .debug_selector(|| "badge".into())
                .flex()
                .items_center()
                .px(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border_hairline)
                .text_size(px(11.))
                .child(b.clone())
        })))
        .child(actions)
        .children(why.map(|w| div().flex_none().text_size(px(12.)).text_color(t.muted_foreground).child(w)))
        .into_any_element()
}

/// The delete confirmation; focus starts on Cancel.
pub fn overlay(state: &Entity<AppState>, window: &mut Window, cx: &mut App, t: &Tokens) -> Option<AnyElement> {
    let v = &state.read(cx).videos;
    let name = v.confirm.as_ref()?.1.clone();
    let (dialog, cancel, delete) = (v.dialog.clone(), v.cancel_focus.clone(), v.delete_focus.clone());
    modal::keep_focus(&dialog, &cancel, window, cx);
    let close = |confirm: bool| {
        let (state, back) = (state.clone(), delete.clone());
        act(move |window, cx| {
            state.update(cx, |s, cx| {
                if confirm {
                    s.confirm_delete(cx);
                } else {
                    s.videos.confirm = None;
                    cx.notify();
                }
            });
            window.focus(&back, cx);
        })
    };
    let card = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(modal::title(tr("Delete recording").into_owned()))
        .child(
            div()
                .flex()
                .min_w_0()
                .text_size(px(14.))
                .text_color(t.muted_foreground)
                .child(div().flex_none().child(tr("Move \"").into_owned()))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
                .child(div().flex_none().child(trf("\" to the {0}?", &[&tr(videos::BIN)]))),
        )
        .child(
            modal::buttons()
                .child(button("delete-cancel", tr("Cancel").into_owned(), Look::Outline, true, Some(&cancel), t, close(false)))
                .child(button("delete-ok", if cfg!(windows) { tr("Move to Recycle Bin").into_owned() } else { tr("Move to Trash").into_owned() }, Look::Danger, true, None, t, close(true))),
        );
    Some(modal::modal("delete-dialog", &dialog, card, close(false), t))
}
