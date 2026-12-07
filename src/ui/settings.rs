//! Settings page glue: UI <-> `Settings` mapping, the saved-copy bookkeeping, autosave, and the summary line.

use super::{dialogs, set_status};
use crate::App;
use slint::ComponentHandle;
use recorder::meeting::{should_show_notice, MeetingApp};
use recorder::settings::{AfterRecord, AudioSource, Codec, Corner, Engine, EncoderPref, GameDbChoice, LanguagePref, Quality, RecordMode, Settings};
use recorder::i18n::{tr, trf};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

const CORNERS: [Corner; 4] = [Corner::Tl, Corner::Tr, Corner::Bl, Corner::Br];
const ENGINES: [Engine; 2] = [Engine::Ffmpeg, Engine::Native];
const AUDIOS: [AudioSource; 4] = [AudioSource::None, AudioSource::System, AudioSource::Mic, AudioSource::Both];
const CODECS: [Codec; 2] = [Codec::Hevc, Codec::H264];
const CAM_SIZES: [recorder::settings::WebcamSize; 3] = { use recorder::settings::WebcamSize::*; [S, M, L] };
const CAM_SHAPES: [recorder::settings::WebcamShape; 2] = { use recorder::settings::WebcamShape::*; [Circle, Rect] };
const LANGUAGES: [LanguagePref; 6] =
    [LanguagePref::System, LanguagePref::En, LanguagePref::Vi, LanguagePref::Fr, LanguagePref::ZhCn, LanguagePref::Ja];
/// `record-mode` in app.slint: 0 Area, 1 Fullscreen, 2 Window, 3 Device, 4 Game, 5 Audio.
const RECORD_MODES: [RecordMode; 6] =
    [RecordMode::Area, RecordMode::Fullscreen, RecordMode::Window, RecordMode::Device, RecordMode::Game, RecordMode::Audio];
const AFTER_RECORDS: [AfterRecord; 3] = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing];
/// Agents page order: Do nothing, Open in editor, Play in default player.
const AFTER_AGENT: [AfterRecord; 3] = [AfterRecord::Nothing, AfterRecord::Editor, AfterRecord::Play];
/// The encoder Select, per OS: only what the OS can run. Software stays at index 3 where there are four entries (a
/// chosen index past the end reads as the last entry, which is Software everywhere).
#[cfg(windows)]
const ENCODERS: [EncoderPref; 4] = [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Amf, EncoderPref::Software];
#[cfg(target_os = "linux")]
const ENCODERS: [EncoderPref; 4] = [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Vaapi, EncoderPref::Software];
#[cfg(not(any(windows, target_os = "linux")))]
const ENCODERS: [EncoderPref; 3] = [EncoderPref::Auto, EncoderPref::Videotoolbox, EncoderPref::Software];

/// The Select entry (`value`, label) of an encoder choice; the labels are product names, not translated.
fn encoder_item(e: EncoderPref) -> (&'static str, &'static str) {
    match e {
        EncoderPref::Auto => ("auto", "Automatic"),
        EncoderPref::Nvenc => ("nvenc", "NVENC"),
        EncoderPref::Amf => ("amf", "AMF"),
        EncoderPref::Software => ("software", "Software"),
        EncoderPref::Vaapi => ("vaapi", "VAAPI"),
        EncoderPref::Videotoolbox => ("videotoolbox", "VideoToolbox"),
    }
}
const QUALITIES: [Quality; 3] = [Quality::Small, Quality::Balanced, Quality::High];
const MEETING_APPS: [MeetingApp; 3] = [MeetingApp::Teams, MeetingApp::Zoom, MeetingApp::Meet];

/// Per-app Select index: 0 Ask me, 1 Start automatically, 2 Never. Never wins when a hand-edited file lists an app in both.
fn choice_of(s: &Settings, app: MeetingApp) -> i32 {
    if s.meeting_never.contains(&app) { 2 } else if s.meeting_auto.contains(&app) { 1 } else { 0 }
}

/// The two lists from the three per-app indices (Teams, Zoom, Meet): one choice per app, so they cannot overlap or repeat.
fn lists_from(choices: [i32; 3]) -> (Vec<MeetingApp>, Vec<MeetingApp>) {
    let with = |c: i32| MEETING_APPS.iter().zip(choices).filter(|(_, x)| *x == c).map(|(a, _)| *a).collect();
    (with(1), with(2))
}

fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

pub fn pick<T: Copy>(all: &[T], i: i32) -> T {
    all[(i.max(0) as usize).min(all.len() - 1)]
}

fn apply_settings(ui: &App, s: &Settings) {
    ui.set_record_mode(index_of(&RECORD_MODES, &s.record_mode));
    ui.set_engine_index(index_of(&ENGINES, &s.engine));
    ui.set_audio_index(index_of(&AUDIOS, &s.audio));
    ui.set_codec_index(index_of(&CODECS, &s.codec));
    ui.set_encoder_items(std::rc::Rc::new(slint::VecModel::from(ENCODERS.map(|e| crate::SelectItem { value: encoder_item(e).0.into(), label: encoder_item(e).1.into() }).to_vec())).into());
    ui.set_encoder_index(index_of(&ENCODERS, &s.encoder));
    ui.set_quality_index(index_of(&QUALITIES, &s.quality));
    ui.set_fps_index(if s.fps == 30 { 0 } else { 1 });
    ui.set_out_dir(s.output_dir.to_string_lossy().as_ref().into());
    ui.set_after_record_index(index_of(&AFTER_RECORDS, &s.after_record));
    ui.set_language_index(index_of(&LANGUAGES, &s.language));
    ui.set_after_record_agent_index(index_of(&AFTER_AGENT, &s.after_record_agent));
    ui.set_auto_transcript(s.auto_transcript);
    ui.set_transcript_model_index(index_of(&recorder::editor::subtitles::ALL, &s.transcript_model));
    ui.set_transcript_language_index(recorder::editor::output_ui::lang_to_index(&s.transcript_language));
    recorder::transcript::set_choice(s.transcript_model, &s.transcript_language);
    super::output::push_settings(ui);
    ui.set_clicks(s.clicks);
    ui.set_screenshot_copy(s.screenshot_copy);
    ui.set_click_highlight(s.click_highlight);
    ui.set_webcam(s.webcam);
    ui.set_webcam_mirror(s.webcam_mirror);
    ui.set_webcam_corner_index(index_of(&CORNERS, &s.webcam_corner));
    ui.set_webcam_size_index(index_of(&CAM_SIZES, &s.webcam_size));
    ui.set_webcam_shape_index(index_of(&CAM_SHAPES, &s.webcam_shape));
    ui.set_text_overlay(s.text_overlay);
    ui.set_overlay_clock(s.overlay_clock);
    ui.set_overlay_text(s.overlay_text.as_str().into());
    ui.set_overlay_corner_index(index_of(&CORNERS, &s.overlay_corner));
    ui.set_meeting_detect(s.meeting_detect);
    ui.set_meeting_teams_index(choice_of(s, MeetingApp::Teams));
    ui.set_meeting_zoom_index(choice_of(s, MeetingApp::Zoom));
    ui.set_meeting_meet_index(choice_of(s, MeetingApp::Meet));
    ui.set_meeting_audio_only(s.meeting_app_audio_only);
    ui.set_mcp_enabled(s.mcp_enabled);
    ui.set_mcp_can_stop_user(s.mcp_can_stop_user_recordings);
    ui.set_auto_check_updates(s.auto_check_updates);
}

pub fn read_settings(ui: &App) -> Settings {
    let (meeting_auto, meeting_never) = lists_from([ui.get_meeting_teams_index(), ui.get_meeting_zoom_index(), ui.get_meeting_meet_index()]);
    let update_keys = UPDATE_KEYS.with(|k| k.borrow().clone());
    Settings {
        record_mode: pick(&RECORD_MODES, ui.get_record_mode()),
        engine: pick(&ENGINES, ui.get_engine_index()),
        audio: pick(&AUDIOS, ui.get_audio_index()),
        codec: pick(&CODECS, ui.get_codec_index()),
        encoder: pick(&ENCODERS, ui.get_encoder_index()),
        quality: pick(&QUALITIES, ui.get_quality_index()),
        fps: if ui.get_fps_index() == 0 { 30 } else { 60 },
        output_dir: PathBuf::from(ui.get_out_dir().as_str()),
        after_record: pick(&AFTER_RECORDS, ui.get_after_record_index()),
        language: pick(&LANGUAGES, ui.get_language_index()),
        after_record_agent: pick(&AFTER_AGENT, ui.get_after_record_agent_index()),
        auto_transcript: ui.get_auto_transcript(),
        transcript_model: pick(&recorder::editor::subtitles::ALL, ui.get_transcript_model_index()),
        transcript_language: recorder::editor::output_ui::lang_from_index(ui.get_transcript_language_index()).to_string(),
        clicks: ui.get_clicks(),
        screenshot_copy: ui.get_screenshot_copy(),
        click_highlight: ui.get_click_highlight(),
        webcam: ui.get_webcam(),
        webcam_mirror: ui.get_webcam_mirror(),
        webcam_corner: pick(&CORNERS, ui.get_webcam_corner_index()),
        webcam_size: pick(&CAM_SIZES, ui.get_webcam_size_index()),
        webcam_shape: pick(&CAM_SHAPES, ui.get_webcam_shape_index()),
        text_overlay: ui.get_text_overlay(),
        overlay_clock: ui.get_overlay_clock(),
        overlay_corner: pick(&CORNERS, ui.get_overlay_corner_index()),
        meeting_detect: ui.get_meeting_detect(),
        meeting_auto,
        meeting_app_audio_only: ui.get_meeting_audio_only(),
        meeting_never,
        meeting_notice_seen: NOTICE_SEEN.with(Cell::get),
        game_db_sync_choice: GAME_DB.with(Cell::get).choice,
        game_db_last_synced: GAME_DB.with(Cell::get).last_synced,
        game_db_hint_dismissed_until: GAME_DB.with(Cell::get).dismissed_until,
        mcp_enabled: ui.get_mcp_enabled(),
        mcp_can_stop_user_recordings: ui.get_mcp_can_stop_user(),
        auto_check_updates: ui.get_auto_check_updates(),
        last_update_check: update_keys.last_update_check,
        update_backoff_until: update_keys.update_backoff_until,
        update_dismissed_version: update_keys.update_dismissed_version,
        ..stash()
    }
}

/// Facts the summary shows that are not in `Settings` (looked up by the mode tasks).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SummaryExtra {
    pub area_display: Option<u32>,
    pub device_name: Option<String>,
}

/// Left status text, e.g. `Fullscreen · 3840×2160 · 60 fps · HEVC`; the size segment is dropped when unknown.
pub fn summary_text(s: &Settings, size: Option<(u32, u32)>, extra: &SummaryExtra) -> String {
    let codec = match s.codec {
        Codec::Hevc => "HEVC",
        Codec::H264 => "H.264",
    };
    let fps = trf("{0} fps", &[&s.fps]);
    match s.record_mode {
        RecordMode::Fullscreen => {
            let dims = size.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default();
            format!("{}{dims} · {fps} · {codec}", tr("Fullscreen"))
        }
        RecordMode::Area => {
            let mut t = match &s.area {
                Some(a) => trf("Area {0} × {1}", &[&a.w, &a.h]),
                None => tr("Area").into_owned(),
            };
            if let Some(n) = extra.area_display {
                t.push_str(" · ");
                t.push_str(&trf("Display {0}", &[&n]));
            }
            t
        }
        RecordMode::Window => match &s.window_exe {
            Some(exe) => format!("{} · {exe}", tr("Window")),
            None => tr("Window").into_owned(),
        },
        RecordMode::Device => format!("{} · {}", tr("Device"), extra.device_name.clone().unwrap_or_else(|| tr("Device").into_owned())),
        RecordMode::Game => format!("{} · {fps} · {codec}", tr("Game")),
        RecordMode::Audio => {
            let what = match s.audio {
                AudioSource::System => tr("System"),
                AudioSource::Mic => tr("Mic"),
                AudioSource::Both => tr("System + Mic"),
                AudioSource::None => tr("No sound"),
            };
            format!("{} · {what}", tr("Audio only"))
        }
    }
}

/// Every key without a control of its own (area, window_exe, device_*, webcam_*, overlay_*, ...), UI thread.
pub fn stash() -> Settings {
    STASH.with(|s| s.borrow().clone())
}

/// Changes the stashed keys; the next `persist_settings` writes them.
#[allow(dead_code)] // used by the mode and overlay tasks
pub fn stash_mut(f: impl FnOnce(&mut Settings)) {
    STASH.with(|s| f(&mut s.borrow_mut()));
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameDb {
    pub choice: GameDbChoice,
    pub last_synced: Option<i64>,
    pub dismissed_until: Option<i64>,
}

pub fn game_db() -> GameDb {
    GAME_DB.with(Cell::get)
}

pub fn set_game_db(g: GameDb) {
    GAME_DB.with(|c| c.set(g));
}

/// Changes the game database keys and writes them to `path` (the Games page: dialog answers, hint, sync end).
pub fn update_game_db(ui: &App, path: &Path, f: impl FnOnce(&mut GameDb)) -> Result<bool, String> {
    let mut g = game_db();
    f(&mut g);
    set_game_db(g);
    persist_to(ui, path)
}

thread_local! {
    static DISPLAY: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
    /// The first-run notice was acknowledged (UI thread); it has no control, so it lives here instead of in the UI.
    static NOTICE_SEEN: Cell<bool> = const { Cell::new(false) };
    /// game database sync keys (UI thread); no control, set by the Games page.
    static GAME_DB: Cell<GameDb> = const { Cell::new(GameDb { choice: GameDbChoice::Ask, last_synced: None, dismissed_until: None }) };
    /// What settings.json holds, as far as this process knows (UI thread).
    static SAVED: RefCell<Settings> = RefCell::new(Settings::default());
    /// The keys `read_settings` takes from here instead of a control (C23).
    static STASH: RefCell<Settings> = RefCell::new(Settings::default());
    /// The update keys other than `auto_check_updates` (that one is the General page switch) have no control, so the live
    /// values live here and `read_settings` carries them: an autosave never writes a stale copy over them.
    static UPDATE_KEYS: RefCell<UpdateKeys> = RefCell::new(UpdateKeys::default());
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpdateKeys {
    pub last_update_check: i64,
    pub update_backoff_until: i64,
    pub update_dismissed_version: String,
}

impl Default for UpdateKeys {
    fn default() -> Self {
        let d = Settings::default();
        UpdateKeys {
            last_update_check: d.last_update_check,
            update_backoff_until: d.update_backoff_until,
            update_dismissed_version: d.update_dismissed_version,
        }
    }
}

#[allow(dead_code)] // used by the update wiring (Task 10)
pub fn update_keys() -> UpdateKeys {
    UPDATE_KEYS.with(|k| k.borrow().clone())
}

/// Changes the live update keys (UI thread); the next `persist_settings` writes them.
#[allow(dead_code)] // used by the update wiring (Task 10)
pub fn set_update_keys(f: impl FnOnce(&mut UpdateKeys)) {
    UPDATE_KEYS.with(|k| f(&mut k.borrow_mut()));
}

#[cfg(test)]
pub fn set_notice_seen(seen: bool) {
    NOTICE_SEEN.with(|n| n.set(seen));
}

/// Writes the live settings if they differ from what is saved. The output folder text is used by REC the moment
/// it is typed but only committed on Enter or focus loss, so start and exit also call this.
pub fn persist_settings(ui: &App) -> Result<bool, String> {
    persist_to(ui, &Settings::default_path())
}

fn persist_to(ui: &App, path: &Path) -> Result<bool, String> {
    SAVED.with(|s| read_settings(ui).save_if_changed(path, &mut s.borrow_mut()))
}

/// Turning detection on for the first time opens the notice (once: OK marks it seen).
fn maybe_show_notice(ui: &App) {
    if should_show_notice(ui.get_meeting_detect(), NOTICE_SEEN.with(Cell::get)) {
        ui.set_meeting_notice_open(true);
    }
}

fn notice_ok(ui: &App, path: &Path) {
    NOTICE_SEEN.with(|n| n.set(true));
    ui.set_meeting_notice_open(false);
    if let Err(e) = persist_to(ui, path) {
        set_status(ui, e);
    }
}

fn settings_changed(ui: &App, display: Option<(u32, u32)>, path: &Path) {
    // The OS language is read only when the pick changes: an unrelated edit must not follow a Windows language change.
    if LAST_PREF.with(Cell::get) != Some(pick(&LANGUAGES, ui.get_language_index())) {
        apply_language(ui);
    }
    // the display size may have been learned since `wire` (first PipeWire stream)
    refresh_summary(ui, DISPLAY.with(Cell::get).or(display));
    let s = read_settings(ui);
    recorder::transcript::set_choice(s.transcript_model, &s.transcript_language);
    super::output::push_settings(ui);
    super::overlay::webcam::on_settings(ui);
    if let Err(e) = persist_to(ui, path) {
        set_status(ui, e);
    }
    maybe_show_notice(ui);
}

fn refresh_summary(ui: &App, size: Option<(u32, u32)>) {
    DISPLAY.with(|d| d.set(size));
    let s = read_settings(ui);
    ui.set_area_link_visible(s.record_mode == RecordMode::Area);
    ui.set_summary(summary_text(&s, size, &SummaryExtra { device_name: super::device::shown_name(), ..SummaryExtra::default() }).into());
}

/// The summary with a display size learned after `wire` (the first PipeWire stream on Wayland).
#[cfg(target_os = "linux")]
pub fn refresh_display(ui: &App, size: Option<(u32, u32)>) {
    refresh_summary(ui, size);
}

/// The summary with the display size `wire` was given (for `ui::i18n::relocalize`).
pub fn refresh_summary_now(ui: &App) {
    refresh_summary(ui, DISPLAY.with(Cell::get));
}

thread_local! {
    /// The pick last applied (UI thread).
    static LAST_PREF: Cell<Option<LanguagePref>> = const { Cell::new(None) };
    /// Source of the Windows display languages; tests swap it.
    static OS_LANGS: Cell<fn() -> Vec<String>> = const { Cell::new(recorder::i18n::os_ui_languages) };
}

/// Applies the language the controls select (resolved against the Windows display language) and remembers the pick.
pub fn apply_language(ui: &App) {
    let pref = pick(&LANGUAGES, ui.get_language_index());
    LAST_PREF.with(|p| p.set(Some(pref)));
    super::i18n::apply(ui, recorder::i18n::resolve(pref, &OS_LANGS.with(Cell::get)()));
}

/// Blank folder field -> default folder; otherwise `create_dir_all("")` and `join` would target the working directory.
pub fn effective_dir(dir: PathBuf) -> PathBuf {
    if dir.to_string_lossy().trim().is_empty() { Settings::default().output_dir } else { dir }
}

/// Loads settings.json into the UI; returns the load report (a file that could not be read) for the status line.
pub fn load(ui: &App) -> Option<String> {
    load_from(ui, &Settings::default_path())
}

pub(super) fn load_from(ui: &App, path: &Path) -> Option<String> {
    let (loaded, load_report) = Settings::load_with_report(path);
    SAVED.with(|s| *s.borrow_mut() = loaded.clone());
    STASH.with(|s| *s.borrow_mut() = loaded.clone());
    NOTICE_SEEN.with(|n| n.set(loaded.meeting_notice_seen));
    UPDATE_KEYS.with(|k| {
        *k.borrow_mut() = UpdateKeys {
            last_update_check: loaded.last_update_check,
            update_backoff_until: loaded.update_backoff_until,
            update_dismissed_version: loaded.update_dismissed_version.clone(),
        }
    });
    set_game_db(GameDb { choice: loaded.game_db_sync_choice, last_synced: loaded.game_db_last_synced, dismissed_until: loaded.game_db_hint_dismissed_until });
    apply_settings(ui, &loaded);
    maybe_show_notice(ui);
    load_report
}

/// Shows the summary line and autosaves on every settings change. `display` is fixed for the session.
pub fn wire(ui: &App, display: Option<(u32, u32)>) {
    wire_at(ui, display, Settings::default_path());
}

pub(super) fn wire_at(ui: &App, display: Option<(u32, u32)>, path: PathBuf) {
    refresh_summary(ui, display);
    wire_browse(ui, dialogs::native_folder, dialogs::spawn_thread);
    let weak = ui.as_weak();
    let p = path.clone();
    ui.on_settings_changed(move || {
        if let Some(ui) = weak.upgrade() {
            settings_changed(&ui, display, &p);
        }
    });
    super::window_pick::wire(ui);
    // the text is typed freely and committed on Enter or focus loss only (sanitised, then saved)
    let weak = ui.as_weak();
    let p = path.clone();
    ui.on_overlay_text_committed(move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_recording() || ui.get_busy() {
                return; // locked: the field is disabled, a late focus loss must not touch the saved file
            }
            let clean = recorder::capture::text::sanitize_overlay(ui.get_overlay_text().as_str());
            ui.set_overlay_text(clean.as_str().into());
            if stash().overlay_text != clean {
                stash_mut(|s| s.overlay_text = clean);
                settings_changed(&ui, display, &p);
            }
        }
    });
    // a mode pick is a settings change (record_mode is saved); the mode tasks open their UI here
    let weak = ui.as_weak();
    let p = path.clone();
    ui.on_mode_picked(move |m| {
        if let Some(ui) = weak.upgrade() {
            settings_changed(&ui, display, &p);
            super::window_pick::on_mode_picked(&ui, m);
            super::device::on_mode(&ui, m);
            if m == 4 {
                ui.set_page(super::games::PAGE);
            }
            if m == 0 {
                super::area_select::pick(&ui, None);
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_change_area(move || {
        if let Some(ui) = weak.upgrade() {
            super::area_select::pick(&ui, None);
        }
    });
    let p = path.clone();
    super::overlay::webcam::wire(ui, move |ui| settings_changed(ui, display, &p));
    let p = path.clone();
    super::device::wire(ui, move |ui| settings_changed(ui, display, &p));
    let weak = ui.as_weak();
    ui.on_meeting_notice_ok(move || {
        if let Some(ui) = weak.upgrade() {
            notice_ok(&ui, &path);
        }
    });
}

/// The lock the General page shows (`settings-locked` in app.slint): recording, or a start/stop in flight.
fn settings_locked(ui: &App) -> bool {
    ui.get_recording() || ui.get_busy()
}

thread_local! {
    /// A folder dialog is up (UI thread). The dialog has no owner window, so a second Browse click could stack one.
    static DIALOG_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// Browse: the folder dialog opens at the current folder, owned by the app window, on a worker thread. The pick comes
/// back to the UI thread; a dialog that cannot start frees Browse at once and says why.
pub fn wire_browse(ui: &App, opener: dialogs::FolderOpener, spawn: dialogs::Spawner) {
    let weak = ui.as_weak();
    ui.on_browse_folder(move || {
        let Some(ui) = weak.upgrade() else { return };
        if settings_locked(&ui) || DIALOG_OPEN.with(Cell::get) {
            return;
        }
        let current = ui.get_out_dir().to_string();
        let start = (!current.trim().is_empty()).then(|| PathBuf::from(&current));
        let owner = dialogs::owner_of(ui.window());
        let prepared = dialogs::prepare_folder(owner.as_ref(), start);
        DIALOG_OPEN.with(|open| open.set(true));
        let weak_done = weak.clone();
        let started = dialogs::pick_folder_with(opener, spawn, prepared, move |picked| {
            let _ = weak_done.upgrade_in_event_loop(move |ui| apply_pick(&ui, picked));
        });
        // the lock check above means no recording is running here, so the status line is free to say why
        if let Err(e) = started {
            DIALOG_OPEN.with(|open| open.set(false));
            set_status(&ui, format!("Could not open the folder dialog: {e}"));
        }
    });
}

/// Applies a folder the dialog returned (UI thread). It goes through the General page's Enter path, so it is saved once.
fn apply_pick(ui: &App, picked: Option<PathBuf>) {
    DIALOG_OPEN.with(|open| open.set(false));
    // recording may have started while the dialog was open: the pick is dropped, REC must not change folder mid-recording
    if settings_locked(ui) {
        return;
    }
    let current = PathBuf::from(ui.get_out_dir().as_str());
    if let Some(dir) = dialogs::apply_picked_dir(&current, picked) {
        ui.set_out_dir(dir.to_string_lossy().as_ref().into());
        ui.invoke_commit_out_dir();
    }
}

/// A typed output folder that was never committed (closed with X right after typing) is still saved.
pub fn save_at_exit(ui: &App) {
    if let Err(e) = persist_settings(ui) {
        eprintln!("{e}");
        super::record_exit_failure(&e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_output_dir_falls_back_to_default() {
        assert_eq!(effective_dir(PathBuf::from("  ")), Settings::default().output_dir);
        assert_eq!(effective_dir(PathBuf::new()), Settings::default().output_dir);
        assert_eq!(effective_dir(PathBuf::from("D:/x")), PathBuf::from("D:/x"));
    }

    #[test]
    fn summary_text_cases() {
        let mut s = Settings::default();
        let x = SummaryExtra::default();
        assert_eq!(summary_text(&s, Some((3840, 2160)), &x), "Fullscreen · 3840×2160 · 60 fps · HEVC");
        s.fps = 30;
        s.codec = Codec::H264;
        assert_eq!(summary_text(&s, Some((1920, 1080)), &x), "Fullscreen · 1920×1080 · 30 fps · H.264");
        assert_eq!(summary_text(&s, None, &x), "Fullscreen · 30 fps · H.264");
    }

    #[test]
    fn summary_per_mode() {
        use recorder::settings::AreaSel;
        let x = SummaryExtra { area_display: Some(2), device_name: Some("Cam Link 4K".into()) };
        let m = |record_mode, audio| Settings { record_mode, audio, codec: Codec::H264, ..Settings::default() };
        let mut a = m(RecordMode::Area, AudioSource::System);
        a.area = Some(AreaSel { monitor: "D2".into(), x: 0, y: 0, w: 1280, h: 720, mon_w: 0, mon_h: 0 });
        assert_eq!(summary_text(&a, None, &x), "Area 1280 × 720 · Display 2");
        let w = Settings { window_exe: Some("notepad.exe".into()), ..m(RecordMode::Window, AudioSource::System) };
        assert_eq!(summary_text(&w, None, &x), "Window · notepad.exe");
        assert_eq!(summary_text(&m(RecordMode::Device, AudioSource::System), None, &x), "Device · Cam Link 4K");
        assert_eq!(summary_text(&m(RecordMode::Device, AudioSource::System), None, &SummaryExtra::default()), "Device · Device");
        assert_eq!(summary_text(&m(RecordMode::Game, AudioSource::System), Some((1, 1)), &x), "Game · 60 fps · H.264");
        for (au, t) in [(AudioSource::System, "System"), (AudioSource::Mic, "Mic"), (AudioSource::Both, "System + Mic"), (AudioSource::None, "No sound")] {
            assert_eq!(summary_text(&m(RecordMode::Audio, au), None, &x), format!("Audio only · {t}"));
        }
    }

    #[test]
    fn stash_keys_survive_read_settings() {
        use recorder::settings::AreaSel;
        crate::ui::test_support::install_platform();
        let ui = App::new().unwrap();
        let area = Some(AreaSel { monitor: r"\.\DISPLAY1".into(), x: 2, y: 4, w: 640, h: 360, mon_w: 0, mon_h: 0 });
        stash_mut(|s| {
            s.area = area.clone();
            s.overlay_text = "hi".into();
        });
        let s = read_settings(&ui);
        assert_eq!((s.area, s.overlay_text.as_str()), (area, "hi"));
        assert_eq!((s.loopback_pid, s.game, s.source), (None, None, Default::default()), "per-recording keys never come from the stash");
        stash_mut(|s| *s = Settings::default());
    }

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    static RESOLVES: AtomicUsize = AtomicUsize::new(0);
    fn fake_os() -> Vec<String> {
        RESOLVES.fetch_add(1, Ordering::SeqCst);
        vec!["ja-JP".to_string()]
    }

    #[test]
    fn language_resolves_only_when_the_pick_changes_and_follows_while_locked() {
        let _lang = super::super::test_support::lang_lock();
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        OS_LANGS.with(|o| o.set(fake_os));
        LAST_PREF.with(|p| p.set(None));
        let path = temp_file("lang");
        wire_at(&ui, Some((1920, 1080)), path);
        assert!(ui.get_summary().contains("1920×1080"), "first summary has the display size");
        ui.set_language_index(index_of(&LANGUAGES, &LanguagePref::System));
        ui.invoke_settings_changed();
        assert_eq!((RESOLVES.load(Ordering::SeqCst), recorder::i18n::lang()), (1, recorder::i18n::Lang::Ja));
        ui.set_fps_index(ui.get_fps_index() ^ 1); // unrelated edit
        ui.invoke_settings_changed();
        assert_eq!(RESOLVES.load(Ordering::SeqCst), 1, "no re-resolve");
        ui.set_recording(true); // settings are locked, the language still follows
        ui.set_language_index(index_of(&LANGUAGES, &LanguagePref::Fr));
        ui.invoke_settings_changed();
        assert_eq!((RESOLVES.load(Ordering::SeqCst), recorder::i18n::lang()), (2, recorder::i18n::Lang::Fr));
        assert_eq!(ui.get_language_label(), "Langue");
        recorder::i18n::set_lang(recorder::i18n::Lang::En);
        let _ = slint::select_bundled_translation("");
        OS_LANGS.with(|o| o.set(recorder::i18n::os_ui_languages));
    }

    /// What the fake dialog was given: its start folder and whether the window owns it.
    static SEEN: Mutex<Option<(Option<PathBuf>, bool)>> = Mutex::new(None);
    static OPENS: AtomicUsize = AtomicUsize::new(0);
    static RECOVERY_OPENS: AtomicUsize = AtomicUsize::new(0);

    fn fake_opener(prepared: dialogs::Prepared) -> Option<PathBuf> {
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((prepared.start.clone(), prepared.owned));
        OPENS.fetch_add(1, Ordering::SeqCst);
        Some(PathBuf::from("E:/picked"))
    }

    fn recovery_opener(_prepared: dialogs::Prepared) -> Option<PathBuf> {
        RECOVERY_OPENS.fetch_add(1, Ordering::SeqCst);
        None
    }

    /// Waits (at most 5 s) until `count` reaches `n`: the fake dialog runs on its worker thread.
    fn wait_for(count: &AtomicUsize, n: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < n {
            assert!(std::time::Instant::now() < deadline, "the dialog did not open");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("recorder-rs-ui-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    #[test]
    fn read_settings_takes_the_meeting_keys_from_the_controls_and_never_the_loopback_pid() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        ui.set_meeting_detect(true);
        ui.set_meeting_audio_only(false);
        ui.set_meeting_teams_index(2);
        ui.set_meeting_zoom_index(1);
        ui.set_meeting_meet_index(1);
        NOTICE_SEEN.with(|n| n.set(true));
        // a stale saved copy with other values must not win over the controls
        SAVED.with(|s| *s.borrow_mut() = Settings { meeting_auto: vec![MeetingApp::Teams], loopback_pid: Some(9), ..Settings::default() });
        let read = read_settings(&ui);
        assert_eq!(
            (read.meeting_detect, read.meeting_auto, read.meeting_never, read.meeting_app_audio_only, read.meeting_notice_seen, read.loopback_pid),
            (true, vec![MeetingApp::Zoom, MeetingApp::Meet], vec![MeetingApp::Teams], false, true, None)
        );
    }

    #[test]
    fn read_settings_takes_game_db_keys_from_state() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        set_game_db(GameDb { choice: GameDbChoice::Yes, last_synced: Some(5), dismissed_until: Some(9) });
        // a stale saved copy must not win over the live state
        SAVED.with(|s| *s.borrow_mut() = Settings { game_db_sync_choice: GameDbChoice::Never, ..Settings::default() });
        let read = read_settings(&ui);
        assert_eq!((read.game_db_sync_choice, read.game_db_last_synced, read.game_db_hint_dismissed_until), (GameDbChoice::Yes, Some(5), Some(9)));
        set_game_db(GameDb { choice: GameDbChoice::Ask, last_synced: None, dismissed_until: None });
    }

    #[test]
    fn notice_reopens_at_startup_when_detect_was_saved_unanswered() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let path = temp_file("startup");
        Settings { meeting_detect: true, meeting_notice_seen: false, ..Settings::default() }.save_if_changed(&path, &mut Settings::default()).unwrap();
        load_from(&ui, &path);
        assert!(ui.get_meeting_notice_open(), "an unanswered notice was lost across a restart");
        let seen = temp_file("startup-seen");
        Settings { meeting_detect: true, meeting_notice_seen: true, ..Settings::default() }.save_if_changed(&seen, &mut Settings::default()).unwrap();
        let ui = App::new().expect("app");
        load_from(&ui, &seen);
        assert!(!ui.get_meeting_notice_open());
        for p in [path, seen] {
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }

    #[test]
    fn an_app_is_never_in_both_lists_and_never_wins_on_load() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let both = Settings {
            meeting_auto: vec![MeetingApp::Zoom, MeetingApp::Teams],
            meeting_never: vec![MeetingApp::Zoom],
            ..Settings::default()
        };
        apply_settings(&ui, &both);
        assert_eq!((ui.get_meeting_teams_index(), ui.get_meeting_zoom_index(), ui.get_meeting_meet_index()), (1, 2, 0));
        let read = read_settings(&ui);
        assert_eq!((read.meeting_auto, read.meeting_never), (vec![MeetingApp::Teams], vec![MeetingApp::Zoom]));
        // switching an app from Start automatically to Never moves it, and back
        ui.set_meeting_teams_index(2);
        let read = read_settings(&ui);
        assert_eq!((read.meeting_auto, read.meeting_never), (vec![], vec![MeetingApp::Teams, MeetingApp::Zoom]));
    }

    #[test]
    fn autosave_keeps_what_the_meetings_page_changed() {
        let _lang = super::super::test_support::lang_lock();
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let path = temp_file("autosave");
        apply_settings(&ui, &Settings::default());
        SAVED.with(|s| *s.borrow_mut() = Settings::default());
        ui.set_meeting_detect(true);
        ui.set_meeting_zoom_index(1);
        settings_changed(&ui, None, &path);
        // a later change elsewhere (the toolbar mic toggle) saves the Meetings choices again, not a stale copy
        ui.set_audio_index(2);
        settings_changed(&ui, None, &path);
        let saved = Settings::load_with_report(&path).0;
        assert_eq!((saved.meeting_detect, saved.meeting_auto, saved.audio), (true, vec![MeetingApp::Zoom], AudioSource::Mic));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn update_keys_load_into_read_settings_and_autosave_keeps_them() {
        let _lang = super::super::test_support::lang_lock();
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let path = temp_file("update-keys");
        let want = Settings {
            auto_check_updates: false,
            last_update_check: 1_700_000_000,
            update_backoff_until: 1_700_003_600,
            update_dismissed_version: "1.2.3".into(),
            ..Settings::default()
        };
        want.save_if_changed(&path, &mut Settings::default()).unwrap();
        load_from(&ui, &path);
        let read = read_settings(&ui);
        assert_eq!(
            (read.auto_check_updates, read.last_update_check, read.update_backoff_until, read.update_dismissed_version.as_str()),
            (false, 1_700_000_000, 1_700_003_600, "1.2.3")
        );
        // a stale saved copy must not win over the live keys, and a change elsewhere keeps all four on disk
        SAVED.with(|s| s.borrow_mut().last_update_check = 5);
        ui.set_audio_index(2);
        settings_changed(&ui, None, &path);
        let back = Settings::load_with_report(&path).0;
        assert_eq!((back.audio, back.auto_check_updates, back.last_update_check, back.update_backoff_until, back.update_dismissed_version.as_str()), (AudioSource::Mic, false, 1_700_000_000, 1_700_003_600, "1.2.3"));
        // the switch is the source of truth: a user toggle is saved by the next autosave
        ui.set_auto_check_updates(true);
        settings_changed(&ui, None, &path);
        assert!(Settings::load_with_report(&path).0.auto_check_updates);
        // a later update-flow change is saved by itself and survives the next unrelated autosave
        set_update_keys(|k| k.last_update_check = 1_700_000_999);
        settings_changed(&ui, None, &path);
        ui.set_engine_index(1);
        settings_changed(&ui, None, &path);
        let back = Settings::load_with_report(&path).0;
        assert_eq!((back.engine, back.last_update_check, back.update_dismissed_version.as_str()), (Engine::Native, 1_700_000_999, "1.2.3"));
        // loading a file without the keys resets the live keys to the defaults
        let empty = temp_file("update-keys-old");
        std::fs::write(&empty, r#"{"fps":30}"#).unwrap();
        load_from(&ui, &empty);
        assert_eq!(update_keys(), UpdateKeys::default());
        assert!(ui.get_auto_check_updates(), "loading a file without the key must show the default (on)");
        for p in [path, empty] {
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }

    #[test]
    fn first_time_notice_opens_once_and_ok_saves_it_seen() {
        let _lang = super::super::test_support::lang_lock();
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let path = temp_file("notice");
        apply_settings(&ui, &Settings::default());
        SAVED.with(|s| *s.borrow_mut() = Settings::default());
        NOTICE_SEEN.with(|n| n.set(false));
        settings_changed(&ui, None, &path);
        assert!(!ui.get_meeting_notice_open(), "notice opened with detection off");
        ui.set_meeting_detect(true);
        settings_changed(&ui, None, &path);
        assert!(ui.get_meeting_notice_open());
        assert!(!Settings::load_with_report(&path).0.meeting_notice_seen);
        notice_ok(&ui, &path);
        assert!(!ui.get_meeting_notice_open());
        assert!(Settings::load_with_report(&path).0.meeting_notice_seen, "OK did not save the notice as seen");
        ui.set_meeting_detect(false);
        settings_changed(&ui, None, &path);
        ui.set_meeting_detect(true);
        settings_changed(&ui, None, &path);
        assert!(!ui.get_meeting_notice_open(), "notice came back after OK");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn after_record_agent_round_trips_through_the_agents_select_and_survives_autosave() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        assert_eq!(read_settings(&ui).after_record_agent, AfterRecord::Nothing, "the control starts at Do nothing");
        for a in [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing] {
            apply_settings(&ui, &Settings { after_record_agent: a, after_record: AfterRecord::Editor, ..Settings::default() });
            let s = read_settings(&ui);
            assert_eq!((s.after_record_agent, s.after_record), (a, AfterRecord::Editor));
        }
        let dir = std::env::temp_dir().join(format!("rec-after-agent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut saved = Settings::default();
        ui.set_after_record_agent_index(2);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true), "the select alone is saved");
        ui.set_engine_index(1);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true));
        let (back, _) = Settings::load_with_report(&path);
        assert_eq!((back.after_record_agent, back.engine), (AfterRecord::Play, Engine::Native));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_transcript_round_trips_through_the_general_switch() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        for on in [false, true, false] {
            apply_settings(&ui, &Settings { auto_transcript: on, ..Settings::default() });
            assert_eq!(read_settings(&ui).auto_transcript, on);
        }
        let dir = std::env::temp_dir().join(format!("rec-auto-transcript-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut saved = Settings::default();
        ui.set_auto_transcript(true);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(false), "on is the saved default");
        ui.set_auto_transcript(false);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true));
        assert!(!Settings::load(&path).auto_transcript);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_keys_round_trip_through_the_agents_switches() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        for (enabled, can_stop) in [(true, true), (true, false), (false, true), (false, false)] {
            apply_settings(&ui, &Settings { mcp_enabled: enabled, mcp_can_stop_user_recordings: can_stop, ..Settings::default() });
            let s = read_settings(&ui);
            assert_eq!((s.mcp_enabled, s.mcp_can_stop_user_recordings), (enabled, can_stop));
        }
        ui.set_mcp_enabled(true);
        let s = read_settings(&ui);
        assert!(s.mcp_enabled && !s.mcp_can_stop_user_recordings);
    }

    // an autosave after any other change writes the Agents switches as they are, and a switch change alone is saved
    #[test]
    fn autosave_keeps_the_agent_keys_through_other_changes() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let dir = std::env::temp_dir().join(format!("rec-autosave-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut saved = Settings::default();
        ui.set_mcp_enabled(true);
        ui.set_mcp_can_stop_user(true);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true), "a switch change alone is saved");
        ui.set_engine_index(1);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true));
        let (back, report) = Settings::load_with_report(&path);
        assert_eq!((back.mcp_enabled, back.mcp_can_stop_user_recordings, back.engine, report), (true, true, Engine::Native, None));
        ui.set_mcp_enabled(false);
        assert_eq!(read_settings(&ui).save_if_changed(&path, &mut saved), Ok(true));
        let (back, _) = Settings::load_with_report(&path);
        assert_eq!((back.mcp_enabled, back.mcp_can_stop_user_recordings), (false, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offscreen_window_has_no_owner_handle() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        assert!(dialogs::owner_of(ui.window()).is_none(), "the offscreen window must not hand out a native handle");
    }

    #[test]
    fn browse_result_commits_once() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        ui.set_out_dir("D:/clips".into());
        let changed = std::rc::Rc::new(std::cell::Cell::new(0));
        let c = changed.clone();
        ui.on_settings_changed(move || c.set(c.get() + 1));
        wire_browse(&ui, fake_opener, dialogs::spawn_thread);
        ui.invoke_browse_folder();
        // a second click while the dialog is up opens nothing (the window stays clickable)
        ui.invoke_browse_folder();
        wait_for(&OPENS, 1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(OPENS.load(Ordering::SeqCst), 1, "a second dialog stacked");
        // the dialog starts at the current folder and, in tests, has no owner window
        assert_eq!(*SEEN.lock().unwrap_or_else(|e| e.into_inner()), Some((Some(PathBuf::from("D:/clips")), false)));
        // a result is applied on the UI thread; tests have no event loop, so it is applied directly
        apply_pick(&ui, Some(PathBuf::from("E:/picked")));
        assert_eq!((ui.get_out_dir().to_string(), changed.get()), ("E:/picked".to_string(), 1));
        assert!(!DIALOG_OPEN.with(Cell::get), "the result did not free Browse");
        apply_pick(&ui, Some(PathBuf::from("E:/picked")));
        apply_pick(&ui, None);
        assert_eq!(changed.get(), 1, "same folder or cancel must not commit");
        ui.set_recording(true);
        apply_pick(&ui, Some(PathBuf::from("F:/late")));
        assert_eq!((ui.get_out_dir().to_string(), changed.get()), ("E:/picked".to_string(), 1), "a pick that lands while recording is dropped");
        ui.set_recording(false);
        // the dialog is free again once the result is in
        ui.invoke_browse_folder();
        wait_for(&OPENS, 2);
    }

    #[test]
    fn browse_works_again_after_a_dialog_could_not_start() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        ui.set_out_dir("D:/clips".into());
        let refuse: dialogs::Spawner = |_job| Err("no threads left".to_string());
        wire_browse(&ui, recovery_opener, refuse);
        ui.invoke_browse_folder();
        assert!(!DIALOG_OPEN.with(Cell::get), "a dialog that never started left Browse locked");
        assert_eq!(ui.get_status().to_string(), "Could not open the folder dialog: no threads left");
        assert_eq!(RECOVERY_OPENS.load(Ordering::SeqCst), 0);
        wire_browse(&ui, recovery_opener, dialogs::spawn_thread);
        ui.invoke_browse_folder();
        wait_for(&RECOVERY_OPENS, 1);
    }

    #[test]
    fn overlay_text_saved_on_enter_or_focus_loss_only() {
        let _lang = super::super::test_support::lang_lock();
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let path = temp_file("overlay-text");
        stash_mut(|s| *s = Settings::default());
        SAVED.with(|s| *s.borrow_mut() = Settings::default());
        wire_at(&ui, None, path.clone());
        ui.set_overlay_text("Li\u{202E}ve".into()); // typing alone: nothing saved
        assert!(!path.exists());
        ui.set_text_overlay(true);
        ui.invoke_settings_changed(); // an unrelated change does not take the typed text
        assert_eq!(Settings::load_with_report(&path).0.overlay_text, "");
        ui.invoke_overlay_text_committed(); // Enter or focus loss
        assert_eq!(ui.get_overlay_text().as_str(), "Live");
        assert_eq!(Settings::load_with_report(&path).0.overlay_text, "Live");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
