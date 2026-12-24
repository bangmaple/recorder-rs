//! The one owner of what the pages show: views render from `AppState` and every edit goes through it.

use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::Duration,
};

use gpui::{Context, SharedString, Window, WindowHandle};
use gpui_component::Root;
use recorder::platform::macos::pure::{Ask, Grants};
use recorder::settings::EncoderPref;
use recorder::engine::ffmpeg::{self, CodecCaps};
use recorder::app::{
    caps::{correct_engine, Reasons},
    dialogs::{apply_picked_dir, pick_folder_with, prepare_folder, spawn_thread, usable_owner, FolderOpener, Spawner},
    dir_commit::DirCommit,
    errlog,
    models::{download_via, Downloader, Downloads, Finished, Start},
    record::Ctx,
    simple,
    settings::{language_repick, lock_text, pick, summary_text, Controls, Store, SummaryExtra, LANGUAGES},
    status::StatusGen,
};
use recorder::editor::{
    output_ui::model_from_index,
    subtitles::{self, ModelChoice},
};
use recorder::i18n::trf;
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{AreaSel, LanguagePref, RecordMode, Settings, UiMode};
use recorder::transcript::Transcriber;
use recorder::workflow::{runner::{Event, Runner}, steps::Steps, store::Store as Workflows};

use crate::{
    agents::Agents,
    devices::Devices,
    games::Games,
    update_card::UpdateUi,
    meetings::Meetings,
    editor::model::EditorModel,
    host::{self, Cam, Msg, Sys, UiHost},
    lang,
    videos::VideosUi,
};

/// What the download worker reports.
enum Download {
    Progress(u64),
    Done(Finished),
}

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
    pub dir_commit: DirCommit,
    /// A folder dialog is up: a second click does nothing.
    pub dialog_open: bool,
    /// The blocking native dialog and the thread it runs on; tests put fakes here.
    pub opener: FolderOpener,
    pub spawner: Spawner,
    pub downloads: Downloads,
    pub model_folder: PathBuf,
    /// Why every transcript control is greyed; empty when whisper is there or not checked yet.
    pub no_whisper: &'static str,
    /// What the trial encodes found (`check_codecs`); AV1 is offered only after it.
    pub codec_caps: CodecCaps,
    /// Fetches a model from the network; tests put a fake here.
    pub downloader: Downloader,
    pub ed: EditorModel,
    /// A recording waiting to open in the editor.
    pub edit_next: Option<Vec<std::path::PathBuf>>,
    /// An agent's open, already allowed where the user had to be asked.
    pub agent_open: Option<Vec<std::path::PathBuf>>,
    /// A remote client changed the settings.
    pub patched: bool,
    /// A later launch (or `--show`) asked for the window.
    pub show_requested: bool,
    /// The recording workflow's shared state.
    pub rec: Ctx,
    /// Workers report here; `host::start_loops` takes the other end.
    pub jobs: mpsc::Sender<Msg>,
    pub inbox: Option<mpsc::Receiver<Msg>>,
    pub sys: Sys,
    /// What the microphone picker lists and listens with.
    pub mic_deps: crate::mic::MicDeps,
    /// macOS: what the permission buttons show; `None` elsewhere.
    pub access: Option<Grants>,
    /// What a permission button does; tests put a fake here.
    pub asker: fn(Ask),
    pub paused: bool,
    pub elapsed: SharedString,
    pub file_size: SharedString,
    pub recording_name: SharedString,
    /// Audio levels; None hides the meter.
    pub meter: Option<(f32, f32)>,
    pub status_gen: StatusGen,
    /// The generation of the finished card's last "copied" message.
    pub(crate) card_said: Option<u64>,
    /// Overlay text typed but not committed yet.
    pub overlay_draft: Option<String>,
    pub transcriber: Transcriber,
    /// The main window while one is open.
    pub window: Option<WindowHandle<Root>>,
    /// The window is not being presented (minimised, or covered where the platform reports it).
    pub window_hidden: bool,
    /// Quit was asked for with no window to confirm it in.
    pub quit_asked: bool,
    /// The full layout is up although the saved mode is Simple.
    pub peek: bool,
    /// There was no settings file at start (a damaged one is not a first run).
    pub first_run: bool,
    pub gear_open: bool,
    /// The window went away for a recording and comes back when it stops.
    pub minimized_for_record: bool,
    /// A recording just started: `with_host` minimises the window.
    pub minimize_request: bool,
    /// Bytes free on the disk of the save folder, as the Simple panel last read it.
    pub simple_free: Option<u64>,
    /// The save folder holds a recording, or one is remembered: "last recording" has something to open.
    pub simple_has_last: bool,
    /// The last recording the card showed.
    pub newest: Option<PathBuf>,
    /// The first-run setup step (0 to 2) while it is open; nothing is saved then.
    pub setup: Option<u8>,
    /// A window was asked for and has not appeared yet.
    pub opening: bool,
    /// A tray keeps the app running without a window.
    pub tray: bool,
    pub home_tab: usize,
    pub videos: VideosUi,
    /// A rescan the recording workflow asked for, with the file to select.
    pub relist: Option<Option<PathBuf>>,
    /// The last saved recording, until it is dismissed.
    pub finished: Option<crate::finished::Card>,
    /// Cards put away while their run had not ended; one that waits for details can be brought back.
    pub parked: Vec<crate::finished::Card>,
    /// The workflow set-up dialog is open, on this workflow.
    pub editing_workflows: Option<Option<u32>>,
    /// The user's after-recording workflows and the runs of this session.
    pub workflows: Workflows,
    pub runner: Runner,
    /// What the runner left for the UI thread; `with_host` does it.
    pub workflow_events: Vec<Event>,
    pub agents: Agents,
    #[cfg(feature = "remote")]
    pub remote: crate::remote::Remote,
    pub games: Games,
    pub update: UpdateUi,
    pub ffmpeg: crate::ffmpeg_card::FfmpegUi,
    pub devices: Devices,
    pub meetings: Meetings,
    /// Why no recording may start now (an installing update).
    pub update_blocked: Option<&'static str>,
    /// The command socket; dropped at shutdown.
    #[cfg(unix)]
    pub server: Option<recorder::control::pipe::Server>,
    pub(crate) store: Store,
    pub(crate) path: PathBuf,
    display: Option<(u32, u32)>,
    last_pref: Option<LanguagePref>,
    os_langs: fn() -> Vec<String>,
    /// Asked again whenever the language changes: a reason is translated when it is built.
    pub(crate) support: fn(Capability) -> Support,
}

impl AppState {
    /// Loads the settings and applies them, in the order of the Slint app's startup.
    pub fn new(
        path: PathBuf,
        display: Option<(u32, u32)>,
        support: fn(Capability) -> Support,
        os_langs: fn() -> Vec<String>,
        rec: Ctx,
        cx: &mut Context<Self>,
    ) -> AppState {
        let first_run = !path.exists();
        let (store, mut controls, load_report) = Store::load(&path);
        controls.engine_index = correct_engine(controls.engine_index, support(Capability::NativeEngine));
        let (jobs, inbox) = host::channel();
        let (workflows, unreadable) = Workflows::load(&path.with_file_name("workflows.json"));
        let fallback = Some(recorder::platform::paths::video_dir());
        let steps = Steps::new(Arc::new(recorder::transcript::Real), fallback);
        let mut state = AppState {
            controls,
            recording: false,
            busy: false,
            camera_present: true,
            page: Page::Home,
            last_screen_mode: 1,
            status: errlog::startup_status(load_report.or(unreadable), errlog::take_exit_failure()).into(),
            summary: String::new(),
            area_link: false,
            encoder_line: String::new(),
            ffmpeg_version: None,
            shortcuts_text: String::new(),
            portal_available: false,
            reasons: Reasons::default(),
            meeting_notice_open: false,
            dir_commit: DirCommit::default(),
            dialog_open: false,
            opener: |p| p.with_start().pick_folder(),
            spawner: spawn_thread,
            downloads: Downloads::default(),
            model_folder: subtitles::model_dir(),
            no_whisper: "",
            codec_caps: CodecCaps::default(),
            downloader: subtitles::download_model,
            ed: EditorModel::default(),
            edit_next: None,
            agent_open: None,
            patched: false,
            show_requested: false,
            rec,
            jobs,
            inbox: Some(inbox),
            sys: Sys::real(),
            mic_deps: crate::mic::MicDeps::real(),
            access: None,
            asker: |_| {},
            paused: false,
            elapsed: "00:00:00".into(),
            file_size: "0.0".into(),
            recording_name: SharedString::default(),
            meter: None,
            status_gen: StatusGen::default(),
            card_said: None,
            overlay_draft: None,
            transcriber: Transcriber::new(Arc::new(recorder::transcript::Real)),
            window: None,
            window_hidden: false,
            quit_asked: false,
            peek: false,
            first_run,
            gear_open: false,
            minimized_for_record: false,
            minimize_request: false,
            simple_free: None,
            simple_has_last: false,
            newest: None,
            setup: first_run.then_some(0),
            opening: false,
            tray: false,
            home_tab: 0,
            videos: VideosUi::new(cx),
            relist: None,
            finished: None,
            parked: Vec::new(),
            editing_workflows: None,
            workflows,
            runner: Runner::new(Arc::new(steps)),
            workflow_events: Vec::new(),
            agents: Agents::default(),
            #[cfg(feature = "remote")]
            remote: Default::default(),
            games: Games::default(),
            update: UpdateUi::default(),
            ffmpeg: Default::default(),
            devices: Devices::default(),
            meetings: Meetings::default(),
            update_blocked: None,
            #[cfg(unix)]
            server: None,
            store,
            path,
            display,
            last_pref: None,
            os_langs,
            support,
        };
        // not through `changed`: starting writes nothing
        if state.simple_shown() {
            state.controls = state.simple_controls();
        }
        state.dir_commit.external(&state.controls.out_dir, false);
        state.apply_language(cx);
        state.refresh_summary();
        state.apply_transcript_choice();
        state.downloads.recheck(&state.model_folder);
        state.meeting_notice_open = state.store.notice_due(&state.controls);
        #[cfg(target_os = "macos")]
        state.watch_access(cx);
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

    /// Reads the permissions once a second: the user changes them in another app.
    #[cfg(target_os = "macos")]
    fn watch_access(&mut self, cx: &mut Context<Self>) {
        use recorder::platform::macos;
        self.access = Some(macos::grants(None));
        self.asker = macos::ask;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let looked = this.update(cx, |this, cx| {
                let now = macos::grants(this.access.map(|g| g.screen_at_start));
                if this.access != Some(now) {
                    this.access = Some(now);
                    cx.notify();
                }
            });
            if looked.is_err() {
                break;
            }
        })
        .detach();
    }

    /// A permission button was clicked.
    pub fn ask_access(&mut self, ask: Ask, cx: &mut Context<Self>) {
        (self.asker)(ask);
        if let (Ask::ScreenPrompt, Some(g)) = (ask, self.access.as_mut()) {
            g.screen_asked = true;
        }
        cx.notify();
    }

    /// The Simple panel is what the window draws.
    pub fn simple_shown(&self) -> bool {
        self.store.stash.ui_mode == UiMode::Simple && !self.peek
    }

    /// `page` is on screen: nothing behind the Simple panel may poll, listen or take the focus.
    pub fn showing(&self, page: Page) -> bool {
        !self.simple_shown() && self.page == page
    }

    /// Switches the layout and remembers it.
    pub fn set_ui_mode(&mut self, m: UiMode, window: &mut Window, cx: &mut Context<Self>) {
        self.store.stash.ui_mode = m;
        self.peek = false;
        if m == UiMode::Simple {
            self.apply_simple(cx);
        }
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        self.show_layout(window, cx);
    }

    /// The full layout on `page` for a moment; the remembered mode stays Simple.
    #[allow(dead_code)] // tests only; the app peeks through `peek_editor`, which has no window
    pub fn peek_advanced(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = true;
        self.page = page;
        self.show_layout(window, cx);
    }

    /// `peek_advanced` on the editor, for callers that hold no window.
    pub fn peek_editor(&mut self, cx: &mut Context<Self>) {
        if !self.simple_shown() {
            return;
        }
        self.peek = true;
        self.page = Page::Editor;
        self.gear_open = false;
        if let Some(window) = self.window {
            let state = cx.entity();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| state.update(cx, |s, cx| s.show_layout(window, cx)));
            });
        }
        cx.notify();
    }

    pub fn back_to_simple(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = false;
        self.apply_simple(cx);
        self.show_layout(window, cx);
    }

    fn show_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gear_open = false;
        // a maximised window keeps its size
        if window.is_maximized() {
            window.zoom_window();
        }
        window.resize(crate::shell::window_size(self.simple_shown()));
        cx.notify();
    }

    /// Copies the panel's mode, toggles and target into the live settings. Nothing changes while locked.
    pub fn apply_simple(&mut self, cx: &mut Context<Self>) {
        if !self.locked() {
            let controls = self.simple_controls();
            self.edit(cx, |c| *c = controls);
        }
    }

    fn simple_controls(&self) -> Controls {
        let s = &self.store.stash;
        let toggles = s.simple_toggles[s.simple_mode as usize].clone();
        let offered = simple::targets(self.support).contains(&s.simple_target);
        let target = if offered { s.simple_target } else { RecordMode::Fullscreen };
        let mut controls = self.controls.clone();
        simple::apply(&mut controls, s.simple_mode, toggles, target);
        controls
    }

    /// The line about the old layout was read.
    pub fn dismiss_advanced_hint(&mut self, cx: &mut Context<Self>) {
        self.store.stash.advanced_hint_seen = true;
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        cx.notify();
    }

    /// Finish or Skip: setup is over and what was picked is saved.
    pub fn finish_setup(&mut self, cx: &mut Context<Self>) {
        self.setup = None;
        // a new user has no old layout to look for; it also makes all-default settings differ, so the file is written
        self.store.stash.advanced_hint_seen = true;
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        cx.notify();
    }

    /// Settings are locked while recording or working.
    pub fn locked(&self) -> bool {
        self.recording || self.busy
    }

    /// Whether this system records an area: the selector, the outline and the recording overlays.
    pub fn has_area(&self) -> bool {
        self.reasons.get(Capability::AreaCapture).is_empty()
    }

    /// The area the selector gave; the caller persists.
    pub fn set_area(&mut self, area: AreaSel) {
        self.store.stash.area = Some(area);
        self.refresh_summary();
    }

    /// The camera the lookup found; the caller persists.
    pub fn found_camera(&mut self, alt: String) {
        self.store.stash.webcam_device = Some(alt);
        self.camera_present = true;
    }

    /// The "Preview 10 s" button.
    pub fn preview_camera(&mut self, cx: &mut Context<Self>) {
        if self.reasons.get(Capability::WebcamBubble).is_empty() {
            let preview = self.sys.preview;
            preview(&Cam(&UiHost::new(self)));
            cx.notify();
        }
    }

    /// The transcript model the settings pick.
    pub fn model(&self) -> ModelChoice {
        model_from_index(self.controls.transcript_model_index)
    }

    /// Asks ffmpeg off the UI thread whether it can transcribe.
    pub fn check_whisper(&mut self, cx: &mut Context<Self>) {
        let ready = cx.background_executor().spawn(async { subtitles::whisper_ready() });
        cx.spawn(async move |this, cx| {
            if let Err(why) = ready.await {
                let _ = this.update(cx, |this, cx| {
                    this.no_whisper = why;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Whether the codec is still the automatic default.
    pub fn codec_auto(&self) -> bool {
        self.store.read(&self.controls).codec_auto
    }

    pub fn set_codec_caps(&mut self, caps: CodecCaps) {
        self.codec_caps = caps;
        self.refresh_summary();
    }

    /// Trial-encodes off the UI thread to see which codecs to offer.
    pub fn check_codecs(&mut self, cx: &mut Context<Self>) {
        let caps = cx.background_executor().spawn(async { ffmpeg::codec_caps() });
        cx.spawn(async move |this, cx| {
            let caps = caps.await;
            let _ = this.update(cx, |this, cx| {
                this.set_codec_caps(caps);
                cx.notify();
            });
        })
        .detach();
    }

    /// Downloads the picked model on a worker; nothing starts while locked or without whisper.
    pub fn download(&mut self, downloader: Downloader, cx: &mut Context<Self>) {
        if self.locked() || !self.no_whisper.is_empty() {
            return;
        }
        self.download_model(self.model(), downloader, cx);
    }

    /// Downloads `choice` on a worker; nothing starts while an export runs.
    pub fn download_model(&mut self, choice: ModelChoice, downloader: Downloader, cx: &mut Context<Self>) {
        if self.ed.export.view.exporting {
            return;
        }
        let (send, reports) = mpsc::channel();
        let progress = send.clone();
        let job = download_via(downloader, move |bytes| {
            let _ = progress.send(Download::Progress(bytes));
        });
        let blocked = self.update_blocked.map(Into::into);
        let started = self
            .downloads
            .start(&self.model_folder, choice, blocked, job, self.spawner, move |done| {
                let _ = send.send(Download::Done(done));
            });
        cx.notify();
        match started {
            Start::Blocked(why) => self.set_status(why, cx),
            Start::Refused => {}
            Start::Started => cx
                .spawn(async move |this, cx| loop {
                    let report = match reports.try_recv() {
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => {
                            cx.background_executor().timer(Duration::from_millis(50)).await;
                            continue;
                        }
                        Ok(report) => report,
                    };
                    let updated = this.update(cx, |this, cx| match report {
                        Download::Progress(bytes) => {
                            this.downloads.set_progress(bytes);
                            cx.notify();
                        }
                        Download::Done(done) => this.finish_download(done, cx),
                    });
                    if updated.is_err() {
                        break;
                    }
                })
                .detach(),
        }
    }

    pub fn finish_download(&mut self, done: Finished, cx: &mut Context<Self>) {
        self.downloads.finish(&self.model_folder, done);
        cx.notify();
    }

    pub fn cancel_download(&mut self, cx: &mut Context<Self>) {
        self.downloads.cancel();
        cx.notify();
    }

    pub fn delete_model(&mut self, cx: &mut Context<Self>) {
        if self.locked() || self.ed.export.view.exporting {
            return;
        }
        let choice = self.model();
        if let Err(e) = self.downloads.delete(&self.model_folder, choice) {
            self.set_status(e, cx);
        }
        cx.notify();
    }

    /// The encoder picked in Settings, for the editor's export.
    pub fn encoder_pref(&self) -> recorder::settings::EncoderPref {
        self.store.read(&self.controls).encoder
    }

    pub fn lock_hint(&self) -> Option<&'static str> {
        self.locked().then(|| lock_text(self.recording))
    }

    /// A user edit of the controls; an edit that changes nothing does nothing.
    pub fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Controls)) {
        let before = self.controls.clone();
        f(&mut self.controls);
        if self.controls != before {
            let video = |c: &Controls| (c.engine_index, c.codec_index, c.encoder_index, c.quality_index, c.fps_index);
            if video(&before) != video(&self.controls) && !self.recording {
                self.encoder_line.clear();
            }
            self.changed(cx);
        }
    }

    /// The first-time meeting notice was read.
    pub fn notice_ok(&mut self, cx: &mut Context<Self>) {
        self.store.notice_seen = true;
        self.meeting_notice_open = false;
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        cx.notify();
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
        if mode <= 2 {
            self.last_screen_mode = mode;
        }
        self.edit(cx, |c| c.record_mode = mode);
        if mode == 0 {
            host::pick_area(self, None);
        }
        if mode == 2 {
            self.open_picker();
        }
        if mode == 3 {
            self.open_device();
            cx.notify();
        }
        if mode == 4 {
            self.page = Page::Games;
            cx.notify();
        }
    }

    /// Enter or focus loss on the output folder: saved when it differs from what was last committed.
    pub fn commit_dir(&mut self, cx: &mut Context<Self>) {
        let locked = self.locked();
        if self.dir_commit.commit(&self.controls.out_dir, locked) {
            self.changed(cx);
        }
    }

    /// Opens the native folder dialog on the spawner's thread; `apply_pick` gets the result.
    pub fn browse(&mut self, owner: Option<&Window>, opener: FolderOpener, spawn: Spawner, cx: &mut Context<Self>) {
        if self.locked() || self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let start = (!self.controls.out_dir.trim().is_empty()).then(|| PathBuf::from(&self.controls.out_dir));
        let prepared = prepare_folder(owner.filter(|w| usable_owner(*w)), start);
        let (send, picked) = mpsc::channel();
        let started = pick_folder_with(opener, spawn, prepared, move |dir| {
            let _ = send.send(dir);
        });
        if let Err(e) = started {
            self.dialog_open = false;
            self.set_status(trf("Could not open the folder dialog: {0}", &[&e]), cx);
            return;
        }
        cx.spawn(async move |this, cx| loop {
            match picked.try_recv() {
                Err(mpsc::TryRecvError::Empty) => cx.background_executor().timer(Duration::from_millis(50)).await,
                result => {
                    let _ = this.update(cx, |this, cx| this.apply_pick(result.ok().flatten(), cx));
                    break;
                }
            }
        })
        .detach();
    }

    /// The dialog closed. A pick made after the lock began is dropped.
    pub fn apply_pick(&mut self, picked: Option<PathBuf>, cx: &mut Context<Self>) {
        self.dialog_open = false;
        if !self.locked() {
            if let Some(dir) = apply_picked_dir(Path::new(&self.controls.out_dir), picked) {
                self.controls.out_dir = dir.display().to_string();
                self.commit_dir(cx);
            }
        }
        cx.notify();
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
        self.overlay_draft = None;
        let (clean, changed) = self.store.commit_overlay_text(raw);
        self.controls.overlay_text = clean;
        if changed {
            self.changed(cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.put_status(status);
        cx.notify();
    }

    /// `set_status` without the redraw, for callers that redraw themselves.
    pub fn put_status(&mut self, status: impl Into<SharedString>) {
        self.status_gen.bump();
        // consts and engine notes arrive in English
        self.status = recorder::i18n::tr_parts(&status.into()).into();
    }

    /// Drops a message that no longer applies.
    pub fn put_ready(&mut self) {
        self.put_status(errlog::startup_status(None, None));
    }

    /// The live settings.
    pub fn settings(&self) -> Settings {
        self.store.read(&self.controls)
    }

    pub fn persist(&mut self) -> Result<bool, String> {
        // a quit in the middle of setup must show it again
        if self.setup.is_some() {
            return Ok(false);
        }
        self.store.persist(&self.controls, &self.path)
    }

    /// Typed text that was never committed becomes the overlay text, unless the field is locked.
    pub fn apply_overlay_draft(&mut self) {
        if self.locked() {
            return;
        }
        if let Some(raw) = self.overlay_draft.take() {
            self.controls.overlay_text = self.store.commit_overlay_text(&raw).0;
        }
    }

    /// Asks for the primary display again: it can change while the app runs.
    pub fn read_display(&mut self) {
        self.display = (self.sys.display)();
        self.refresh_summary();
    }

    /// A typed output folder that was never committed (closed right after typing) is still saved.
    pub fn save_at_exit(&mut self) {
        self.apply_overlay_draft();
        if let Err(e) = self.persist() {
            eprintln!("{e}");
            errlog::record_exit_failure(&e);
        }
    }

    /// Mirrors the Slint app's `settings_changed`.
    pub(crate) fn changed(&mut self, cx: &mut Context<Self>) {
        // The OS language is read only when the pick changes: an unrelated edit must not follow a language change.
        if language_repick(self.last_pref, self.controls.language_index).is_some() {
            self.apply_language(cx);
        }
        self.refresh_summary();
        // the picked model's file may have come or gone since it was last looked at
        self.downloads.recheck(&self.model_folder);
        self.apply_transcript_choice();
        self.follow_transcript_settings(cx);
        if let Err(e) = self.persist() {
            self.put_status(e);
        }
        // the webcam was just switched on with no camera known yet: look for one
        if self.reasons.get(Capability::WebcamBubble).is_empty() {
            let camera = self.sys.camera;
            camera(&Cam(&UiHost::new(self)));
        }
        if self.store.notice_due(&self.controls) {
            self.meeting_notice_open = true;
        }
        cx.notify();
    }

    fn apply_transcript_choice(&self) {
        let s = self.settings();
        recorder::transcript::set_choice(s.transcript_model, &s.transcript_language);
    }

    fn apply_language(&mut self, cx: &mut Context<Self>) {
        let pref = pick(&LANGUAGES, self.controls.language_index);
        self.last_pref = Some(pref);
        lang::apply(recorder::i18n::resolve(pref, &(self.os_langs)()), cx);
        self.reasons = Reasons::new(self.support);
        // the meeting strip may be up
        recorder::app::indicator::set_font(recorder::i18n::font_for(recorder::i18n::lang()));
    }

    pub(crate) fn refresh_summary(&mut self) {
        let s = self.store.read(&self.controls);
        self.area_link = s.record_mode == RecordMode::Area;
        let extra = SummaryExtra {
            device_name: self.devices.picker.name.clone(),
            hevc_on_cpu: self.codec_caps.software_only || s.encoder == EncoderPref::Software,
            // until the trial encodes answer, the picked codec stands
            av1_unavailable: s.encoder == EncoderPref::Software || (self.codec_caps.probed && !self.codec_caps.av1_record),
            ..SummaryExtra::default()
        };
        self.summary = summary_text(&s, self.display, &extra);
    }
}
