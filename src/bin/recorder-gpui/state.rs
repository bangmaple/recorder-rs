//! The one owner of what the pages show: views render from `AppState` and every edit goes through it.

use std::path::PathBuf;

use gpui::{App, Context, Entity, SharedString};
use recorder::app::{
    caps::{correct_engine, Reasons},
    errlog,
    settings::{language_repick, lock_text, pick, summary_text, Controls, Store, SummaryExtra, LANGUAGES},
};
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{LanguagePref, RecordMode};

use crate::lang;

/// The page numbers of `ui/app.slint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // the out-of-scope pages are only reached by their number
pub enum Page {
    Home = 0,
    General = 1,
    Video = 2,
    Audio = 3,
    Editor = 4,
    About = 5,
    Meetings = 6,
    Agents = 7,
    Games = 8,
}

/// Saves what was never committed when the app quits (closing the last window quits it).
pub fn save_on_quit(state: &Entity<AppState>, cx: &mut App) {
    let state = state.clone();
    cx.on_app_quit(move |cx| {
        state.update(cx, |s, _| s.save_at_exit());
        async {}
    })
    .detach();
}

#[allow(dead_code)] // some facts have no reader before the recording step
pub struct AppState {
    pub controls: Controls,
    pub recording: bool,
    pub busy: bool,
    pub camera_present: bool,
    pub page: Page,
    /// The screen mode the "Screen" segment returns to (`last-screen-mode` in `ui/app.slint`).
    pub last_screen_mode: i32,
    pub status: SharedString,
    pub summary: String,
    pub area_link: bool,
    pub encoder_line: String,
    pub ffmpeg_version: Option<String>,
    pub shortcuts_text: String,
    pub portal_available: bool,
    pub reasons: Reasons,
    pub meeting_notice_open: bool,
    store: Store,
    path: PathBuf,
    display: Option<(u32, u32)>,
    last_pref: Option<LanguagePref>,
    os_langs: fn() -> Vec<String>,
}

impl AppState {
    /// Loads the settings and applies them, in the order of the Slint app's startup.
    pub fn new(
        path: PathBuf,
        display: Option<(u32, u32)>,
        support: fn(Capability) -> Support,
        os_langs: fn() -> Vec<String>,
        cx: &mut Context<Self>,
    ) -> AppState {
        let (store, mut controls, load_report) = Store::load(&path);
        controls.engine_index = correct_engine(controls.engine_index, support(Capability::NativeEngine));
        let mut state = AppState {
            controls,
            recording: false,
            busy: false,
            camera_present: true,
            page: Page::Home,
            last_screen_mode: 1,
            status: errlog::startup_status(load_report, errlog::take_exit_failure()).into(),
            summary: String::new(),
            area_link: false,
            encoder_line: String::new(),
            ffmpeg_version: None,
            shortcuts_text: String::new(),
            portal_available: false,
            reasons: Reasons::new(support),
            meeting_notice_open: false,
            store,
            path,
            display,
            last_pref: None,
            os_langs,
        };
        state.apply_language(cx);
        state.refresh_summary();
        state.meeting_notice_open = state.store.notice_due(&state.controls);
        let version = cx
            .background_executor()
            .spawn(async { recorder::app::about::ffmpeg_version() });
        cx.spawn(async move |this, cx| {
            let version = version.await;
            let _ = this.update(cx, |this, cx| {
                this.ffmpeg_version = Some(version);
                cx.notify();
            });
        })
        .detach();
        state
    }

    /// Settings are locked while recording or working.
    pub fn locked(&self) -> bool {
        self.recording || self.busy
    }

    pub fn lock_hint(&self) -> Option<&'static str> {
        self.locked().then(|| lock_text(self.recording))
    }

    /// A user edit of the controls; an edit that changes nothing does nothing.
    pub fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Controls)) {
        let before = self.controls.clone();
        f(&mut self.controls);
        if self.controls != before {
            self.changed(cx);
        }
    }

    /// A mode segment: a mode this system cannot record is ignored. Game opens the game library.
    pub fn pick_mode(&mut self, mode: i32, cx: &mut Context<Self>) {
        let needs = match mode {
            0 => Some(Capability::AreaCapture),
            2 => Some(Capability::WindowCapture),
            3 => Some(Capability::DeviceCapture),
            4 => Some(Capability::GameLibrary),
            _ => None,
        };
        if needs.is_some_and(|c| !self.reasons.get(c).is_empty()) {
            return;
        }
        self.edit(cx, |c| c.record_mode = mode);
        if mode == 4 {
            self.page = Page::Games;
            cx.notify();
        }
    }

    /// Applies live, also while recording.
    pub fn set_language(&mut self, index: i32, cx: &mut Context<Self>) {
        self.edit(cx, |c| c.language_index = index);
    }

    /// Enter or focus loss on the overlay text: sanitised, then saved.
    pub fn commit_overlay_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        if self.locked() {
            return; // the field is disabled, a late focus loss must not touch the saved file
        }
        let (clean, changed) = self.store.commit_overlay_text(raw);
        self.controls.overlay_text = clean;
        if changed {
            self.changed(cx);
        } else {
            cx.notify();
        }
    }

    #[allow(dead_code)] // first used by the General page
    pub fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = status.into();
        cx.notify();
    }

    /// A typed output folder that was never committed (closed right after typing) is still saved.
    pub fn save_at_exit(&mut self) {
        if let Err(e) = self.store.persist(&self.controls, &self.path) {
            eprintln!("{e}");
            errlog::record_exit_failure(&e);
        }
    }

    /// Mirrors the Slint app's `settings_changed`.
    fn changed(&mut self, cx: &mut Context<Self>) {
        // The OS language is read only when the pick changes: an unrelated edit must not follow a language change.
        if language_repick(self.last_pref, self.controls.language_index).is_some() {
            self.apply_language(cx);
        }
        self.refresh_summary();
        let s = self.store.read(&self.controls);
        recorder::transcript::set_choice(s.transcript_model, &s.transcript_language);
        if let Err(e) = self.store.persist(&self.controls, &self.path) {
            self.status = e.into();
        }
        if self.store.notice_due(&self.controls) {
            self.meeting_notice_open = true;
        }
        cx.notify();
    }

    fn apply_language(&mut self, cx: &mut Context<Self>) {
        let pref = pick(&LANGUAGES, self.controls.language_index);
        self.last_pref = Some(pref);
        lang::apply(recorder::i18n::resolve(pref, &(self.os_langs)()), cx);
    }

    fn refresh_summary(&mut self) {
        let s = self.store.read(&self.controls);
        self.area_link = s.record_mode == RecordMode::Area;
        self.summary = summary_text(&s, self.display, &SummaryExtra::default());
    }
}
