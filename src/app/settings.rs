//! `Settings` <-> control values, and the summary line. No toolkit: both front ends use this.

use crate::audio::devices::InputDevice;
use crate::control::settings_patch::SettingsPatch;
use crate::i18n::{tr, trf};
use crate::meeting::{should_show_notice, MeetingApp};
use crate::settings::{AfterRecord, AudioSource, Codec, Corner, Engine, EncoderPref, GameDbChoice, LanguagePref, MicChoice, Quality, RecordMode, Settings};
use std::path::{Path, PathBuf};

pub const CORNERS: [Corner; 4] = [Corner::Tl, Corner::Tr, Corner::Bl, Corner::Br];
pub const ENGINES: [Engine; 2] = [Engine::Ffmpeg, Engine::Native];
pub const AUDIOS: [AudioSource; 4] = [AudioSource::None, AudioSource::System, AudioSource::Mic, AudioSource::Both];
pub const CODECS: [Codec; 3] = [Codec::Hevc, Codec::H264, Codec::Av1];
pub const CAM_SIZES: [crate::settings::WebcamSize; 3] = { use crate::settings::WebcamSize::*; [S, M, L] };
pub const CAM_SHAPES: [crate::settings::WebcamShape; 2] = { use crate::settings::WebcamShape::*; [Circle, Rect] };
pub const LANGUAGES: [LanguagePref; 6] =
    [LanguagePref::System, LanguagePref::En, LanguagePref::Vi, LanguagePref::Fr, LanguagePref::ZhCn, LanguagePref::Ja];
/// `record-mode` in app.slint: 0 Area, 1 Fullscreen, 2 Window, 3 Device, 4 Game, 5 Audio.
pub const RECORD_MODES: [RecordMode; 6] =
    [RecordMode::Area, RecordMode::Fullscreen, RecordMode::Window, RecordMode::Device, RecordMode::Game, RecordMode::Audio];
pub const AFTER_RECORDS: [AfterRecord; 4] = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing, AfterRecord::Guide];
/// Agents page order: Do nothing, Open in editor, Play in default player.
pub const AFTER_AGENT: [AfterRecord; 3] = [AfterRecord::Nothing, AfterRecord::Editor, AfterRecord::Play];
/// The encoder Select, per OS: only what the OS can run. Software stays at index 3 where there are four entries (a
/// chosen index past the end reads as the last entry, which is Software everywhere).
#[cfg(windows)]
pub const ENCODERS: [EncoderPref; 4] = [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Amf, EncoderPref::Software];
#[cfg(target_os = "linux")]
pub const ENCODERS: [EncoderPref; 4] = [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Vaapi, EncoderPref::Software];
#[cfg(not(any(windows, target_os = "linux")))]
pub const ENCODERS: [EncoderPref; 3] = [EncoderPref::Auto, EncoderPref::Videotoolbox, EncoderPref::Software];

/// The Select entry (`value`, label) of an encoder choice; the labels are product names, not translated.
fn encoder_item(e: EncoderPref) -> (&'static str, &'static str) {
    match e {
        EncoderPref::Auto => ("auto", "Automatic"), // tr
        EncoderPref::Nvenc => ("nvenc", "NVENC"),
        EncoderPref::Amf => ("amf", "AMF"),
        EncoderPref::Software => ("software", "Software"), // tr
        EncoderPref::Vaapi => ("vaapi", "VAAPI"),
        EncoderPref::Videotoolbox => ("videotoolbox", "VideoToolbox"),
    }
}
pub const QUALITIES: [Quality; 3] = [Quality::Small, Quality::Balanced, Quality::High];
pub const MEETING_APPS: [MeetingApp; 3] = [MeetingApp::Teams, MeetingApp::Zoom, MeetingApp::Meet];

/// Per-app Select index: 0 Ask me, 1 Start automatically, 2 Never. Never wins when a hand-edited file lists an app in both.
pub fn choice_of(s: &Settings, app: MeetingApp) -> i32 {
    if s.meeting_never.contains(&app) { 2 } else if s.meeting_auto.contains(&app) { 1 } else { 0 }
}

/// The two lists from the three per-app indices (Teams, Zoom, Meet): one choice per app, so they cannot overlap or repeat.
pub fn lists_from(choices: [i32; 3]) -> (Vec<MeetingApp>, Vec<MeetingApp>) {
    let with = |c: i32| MEETING_APPS.iter().zip(choices).filter(|(_, x)| *x == c).map(|(a, _)| *a).collect();
    (with(1), with(2))
}

pub fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

pub fn pick<T: Copy>(all: &[T], i: i32) -> T {
    all[(i.max(0) as usize).min(all.len() - 1)]
}

/// The encoder Select entries of this OS as (`value`, label).
pub fn encoder_items() -> Vec<(&'static str, &'static str)> {
    ENCODERS.map(encoder_item).to_vec()
}

/// One field per control, named as the Slint App properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Controls {
    pub record_mode: i32,
    pub engine_index: i32,
    pub audio_index: i32,
    pub codec_index: i32,
    pub encoder_index: i32,
    pub quality_index: i32,
    pub fps_index: i32,
    /// The frame rate was picked in the UI, even to the value it already had: `read` treats it as a choice.
    pub fps_picked: bool,
    pub out_dir: String,
    pub after_record_index: i32,
    pub language_index: i32,
    pub after_record_agent_index: i32,
    pub auto_transcript: bool,
    pub transcript_model_index: i32,
    pub transcript_language_index: i32,
    pub clicks: bool,
    pub screenshot_copy: bool,
    pub click_highlight: bool,
    pub webcam: bool,
    pub webcam_mirror: bool,
    pub webcam_corner_index: i32,
    pub webcam_size_index: i32,
    pub webcam_shape_index: i32,
    pub text_overlay: bool,
    pub overlay_clock: bool,
    pub overlay_text: String,
    pub overlay_corner_index: i32,
    pub meeting_detect: bool,
    pub meeting_teams_index: i32,
    pub meeting_zoom_index: i32,
    pub meeting_meet_index: i32,
    pub meeting_audio_only: bool,
    pub mcp_enabled: bool,
    pub mcp_can_stop_user: bool,
    pub auto_check_updates: bool,
}

/// The control values that show `s`.
pub fn controls_from(s: &Settings) -> Controls {
    Controls {
        record_mode: index_of(&RECORD_MODES, &s.record_mode),
        engine_index: index_of(&ENGINES, &s.engine),
        audio_index: index_of(&AUDIOS, &s.audio),
        codec_index: index_of(&CODECS, &s.codec),
        encoder_index: index_of(&ENCODERS, &s.encoder),
        quality_index: index_of(&QUALITIES, &s.quality),
        fps_index: if s.fps == 30 { 0 } else { 1 },
        fps_picked: false,
        out_dir: s.output_dir.to_string_lossy().into_owned(),
        after_record_index: index_of(&AFTER_RECORDS, &s.after_record),
        language_index: index_of(&LANGUAGES, &s.language),
        after_record_agent_index: index_of(&AFTER_AGENT, &s.after_record_agent),
        auto_transcript: s.auto_transcript,
        transcript_model_index: index_of(&crate::editor::subtitles::ALL, &s.transcript_model),
        transcript_language_index: crate::editor::output_ui::lang_to_index(&s.transcript_language),
        clicks: s.clicks,
        screenshot_copy: s.screenshot_copy,
        click_highlight: s.click_highlight,
        webcam: s.webcam,
        webcam_mirror: s.webcam_mirror,
        webcam_corner_index: index_of(&CORNERS, &s.webcam_corner),
        webcam_size_index: index_of(&CAM_SIZES, &s.webcam_size),
        webcam_shape_index: index_of(&CAM_SHAPES, &s.webcam_shape),
        text_overlay: s.text_overlay,
        overlay_clock: s.overlay_clock,
        overlay_text: s.overlay_text.clone(),
        overlay_corner_index: index_of(&CORNERS, &s.overlay_corner),
        meeting_detect: s.meeting_detect,
        meeting_teams_index: choice_of(s, MeetingApp::Teams),
        meeting_zoom_index: choice_of(s, MeetingApp::Zoom),
        meeting_meet_index: choice_of(s, MeetingApp::Meet),
        meeting_audio_only: s.meeting_app_audio_only,
        mcp_enabled: s.mcp_enabled,
        mcp_can_stop_user: s.mcp_can_stop_user_recordings,
        auto_check_updates: s.auto_check_updates,
    }
}

/// Writes `p` into the controls and the stash (the microphone has no control). All or nothing: on `Err` neither changed.
pub fn apply_patch(p: &SettingsPatch, c: &mut Controls, stash: &mut Settings, mics: &[InputDevice]) -> Result<(), String> {
    // every check first, so a refused patch writes nothing
    if p.fps.is_some_and(|f| f != 30 && f != 60) {
        return Err("fps must be 30 or 60".into());
    }
    if p.record_mode.is_some_and(|m| m != RecordMode::Fullscreen) {
        return Err("record_mode must be fullscreen".into());
    }
    let mic = match p.mic.as_deref() {
        None => None,
        Some("") => Some(None),
        Some(id) => {
            let d = mics.iter().find(|d| d.id == id).ok_or("unknown microphone")?;
            Some(Some(MicChoice { id: d.id.clone(), name: d.name.clone() }))
        }
    };
    if let Some(v) = mic {
        stash.mic = v;
    }
    if let Some(v) = p.audio {
        c.audio_index = index_of(&AUDIOS, &v.into());
    }
    if let Some(v) = p.codec {
        c.codec_index = index_of(&CODECS, &v);
    }
    if let Some(v) = p.quality {
        c.quality_index = index_of(&QUALITIES, &v);
    }
    if let Some(v) = p.fps {
        c.fps_index = if v == 30 { 0 } else { 1 };
        c.fps_picked = true;
    }
    if let Some(v) = p.record_mode {
        c.record_mode = index_of(&RECORD_MODES, &v);
    }
    if let Some(v) = p.webcam {
        c.webcam = v;
    }
    if let Some(v) = p.webcam_corner {
        c.webcam_corner_index = index_of(&CORNERS, &v);
    }
    if let Some(v) = p.webcam_size {
        c.webcam_size_index = index_of(&CAM_SIZES, &v);
    }
    if let Some(v) = p.webcam_shape {
        c.webcam_shape_index = index_of(&CAM_SHAPES, &v);
    }
    if let Some(v) = p.webcam_mirror {
        c.webcam_mirror = v;
    }
    if let Some(v) = p.clicks {
        c.clicks = v;
    }
    if let Some(v) = p.click_highlight {
        c.click_highlight = v;
    }
    if let Some(v) = p.auto_transcript {
        c.auto_transcript = v;
    }
    if let Some(v) = p.language {
        c.language_index = index_of(&LANGUAGES, &v);
    }
    Ok(())
}

/// The pick to apply when the language select differs from the one last applied.
pub fn language_repick(last: Option<LanguagePref>, language_index: i32) -> Option<LanguagePref> {
    let pref = pick(&LANGUAGES, language_index);
    (last != Some(pref)).then_some(pref)
}

/// The lock line of the settings pages.
pub fn lock_text(recording: bool) -> &'static str {
    if recording {
        "Locked while recording" // tr
    } else {
        "Locked while working" // tr
    }
}

/// The toolbar speaker toggle: flips the system-audio bit of the audio select (0 none, 1 system, 2 mic, 3 both).
pub fn toggle_speaker(audio_index: i32) -> i32 {
    if audio_index % 2 == 0 { audio_index + 1 } else { audio_index - 1 }
}

/// The toolbar mic toggle: flips the mic bit of the audio select.
pub fn toggle_mic(audio_index: i32) -> i32 {
    if audio_index < 2 { audio_index + 2 } else { audio_index - 2 }
}

/// Facts the summary shows that are not in `Settings` (looked up by the mode tasks).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SummaryExtra {
    pub area_display: Option<u32>,
    pub device_name: Option<String>,
    /// HEVC would be encoded on the CPU, so an automatic codec records H.264.
    pub hevc_on_cpu: bool,
    /// No GPU AV1 encoder, so a picked AV1 records as an automatic codec would.
    pub av1_unavailable: bool,
}

/// Left status text, e.g. `Fullscreen · 3840×2160 · 60 fps · HEVC`; the size segment is dropped when unknown.
pub fn summary_text(s: &Settings, size: Option<(u32, u32)>, extra: &SummaryExtra) -> String {
    let codec = match s.codec {
        // what `engine::ffmpeg` records then
        Codec::Av1 if extra.av1_unavailable && extra.hevc_on_cpu => "H.264",
        Codec::Av1 if extra.av1_unavailable => "HEVC",
        Codec::Hevc if s.codec_auto && extra.hevc_on_cpu => "H.264",
        Codec::Hevc => "HEVC",
        Codec::H264 => "H.264",
        Codec::Av1 => "AV1",
    };
    // what `engine::ffmpeg::tune_software` records then
    let rate = if s.fps_auto && extra.hevc_on_cpu { s.fps.min(30) } else { s.fps };
    let fps = trf("{0} fps", &[&rate]);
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

/// Blank folder field -> default folder; otherwise `create_dir_all("")` and `join` would target the working directory.
pub fn effective_dir(dir: PathBuf) -> PathBuf {
    if dir.to_string_lossy().trim().is_empty() { Settings::default().output_dir } else { expand_home(dir) }
}

/// A typed `~` or `~/…` is the home folder; no shell expands it for us.
fn expand_home(dir: PathBuf) -> PathBuf {
    match (dir.strip_prefix("~"), std::env::home_dir()) {
        (Ok(rest), Some(home)) if rest.as_os_str().is_empty() => home,
        (Ok(rest), Some(home)) => home.join(rest),
        _ => dir,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameDb {
    pub choice: GameDbChoice,
    pub last_synced: Option<i64>,
    pub dismissed_until: Option<i64>,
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

/// What the process keeps about settings.json beside the controls.
pub struct Store {
    /// What settings.json holds, as far as this process knows.
    pub saved: Settings,
    /// The keys `read` takes from here instead of a control (C23).
    pub stash: Settings,
    /// The first-run notice was acknowledged; it has no control, so it lives here instead of in the UI.
    pub notice_seen: bool,
    /// game database sync keys; no control, set by the Games page.
    pub game_db: GameDb,
    /// The update keys other than `auto_check_updates` (that one is the General page switch) have no control, so the live
    /// values live here and `read` carries them: an autosave never writes a stale copy over them.
    pub update_keys: UpdateKeys,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            saved: Settings::default(),
            stash: Settings::default(),
            notice_seen: false,
            game_db: GameDb { choice: GameDbChoice::Ask, last_synced: None, dismissed_until: None },
            update_keys: UpdateKeys::default(),
        }
    }
}

impl Store {
    /// Loads settings.json; also returns the control values to show and the load report (a file that could not be read).
    pub fn load(path: &Path) -> (Store, Controls, Option<String>) {
        let (loaded, load_report) = Settings::load_with_report(path);
        let controls = controls_from(&loaded);
        let store = Store {
            notice_seen: loaded.meeting_notice_seen,
            update_keys: UpdateKeys {
                last_update_check: loaded.last_update_check,
                update_backoff_until: loaded.update_backoff_until,
                update_dismissed_version: loaded.update_dismissed_version.clone(),
            },
            game_db: GameDb { choice: loaded.game_db_sync_choice, last_synced: loaded.game_db_last_synced, dismissed_until: loaded.game_db_hint_dismissed_until },
            stash: loaded.clone(),
            saved: loaded,
        };
        (store, controls, load_report)
    }

    /// The live settings: the controls, plus everything that has no control.
    pub fn read(&self, c: &Controls) -> Settings {
        let (meeting_auto, meeting_never) = lists_from([c.meeting_teams_index, c.meeting_zoom_index, c.meeting_meet_index]);
        Settings {
            record_mode: pick(&RECORD_MODES, c.record_mode),
            engine: pick(&ENGINES, c.engine_index),
            audio: pick(&AUDIOS, c.audio_index),
            codec: pick(&CODECS, c.codec_index),
            // picking another codec is a choice; until then it stays automatic
            codec_auto: self.saved.codec_auto && pick(&CODECS, c.codec_index) == self.saved.codec,
            encoder: pick(&ENCODERS, c.encoder_index),
            quality: pick(&QUALITIES, c.quality_index),
            fps: if c.fps_index == 0 { 30 } else { 60 },
            // the same for the frame rate: only an untouched one may be lowered for the software encoder
            fps_auto: self.saved.fps_auto && !c.fps_picked && (if c.fps_index == 0 { 30 } else { 60 }) == self.saved.fps,
            output_dir: expand_home(PathBuf::from(&c.out_dir)),
            after_record: pick(&AFTER_RECORDS, c.after_record_index),
            language: pick(&LANGUAGES, c.language_index),
            after_record_agent: pick(&AFTER_AGENT, c.after_record_agent_index),
            auto_transcript: c.auto_transcript,
            transcript_model: pick(&crate::editor::subtitles::ALL, c.transcript_model_index),
            transcript_language: crate::editor::output_ui::lang_from_index(c.transcript_language_index).to_string(),
            clicks: c.clicks,
            screenshot_copy: c.screenshot_copy,
            click_highlight: c.click_highlight,
            webcam: c.webcam,
            webcam_mirror: c.webcam_mirror,
            webcam_corner: pick(&CORNERS, c.webcam_corner_index),
            webcam_size: pick(&CAM_SIZES, c.webcam_size_index),
            webcam_shape: pick(&CAM_SHAPES, c.webcam_shape_index),
            text_overlay: c.text_overlay,
            overlay_clock: c.overlay_clock,
            overlay_corner: pick(&CORNERS, c.overlay_corner_index),
            meeting_detect: c.meeting_detect,
            meeting_auto,
            meeting_app_audio_only: c.meeting_audio_only,
            meeting_never,
            meeting_notice_seen: self.notice_seen,
            game_db_sync_choice: self.game_db.choice,
            game_db_last_synced: self.game_db.last_synced,
            game_db_hint_dismissed_until: self.game_db.dismissed_until,
            mcp_enabled: c.mcp_enabled,
            mcp_can_stop_user_recordings: c.mcp_can_stop_user,
            auto_check_updates: c.auto_check_updates,
            last_update_check: self.update_keys.last_update_check,
            update_backoff_until: self.update_keys.update_backoff_until,
            update_dismissed_version: self.update_keys.update_dismissed_version.clone(),
            ..self.stash.clone()
        }
    }

    /// Writes the live settings if they differ from what is saved.
    pub fn persist(&mut self, c: &Controls, path: &Path) -> Result<bool, String> {
        self.read(c).save_if_changed(path, &mut self.saved)
    }

    /// The overlay text field was committed: the sanitised text, and whether the stashed one changed.
    pub fn commit_overlay_text(&mut self, raw: &str) -> (String, bool) {
        let clean = crate::capture::text::sanitize_overlay(raw);
        let changed = self.stash.overlay_text != clean;
        if changed {
            self.stash.overlay_text = clean.clone();
        }
        (clean, changed)
    }

    /// Turning detection on for the first time opens the notice (once: OK marks it seen).
    pub fn notice_due(&self, c: &Controls) -> bool {
        should_show_notice(c.meeting_detect, self.notice_seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_tilde_in_the_output_dir_is_the_home_folder() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(effective_dir(PathBuf::from("~")), home);
        assert_eq!(effective_dir(PathBuf::from("~/clips")), home.join("clips"));
        assert_eq!(effective_dir(PathBuf::from("~other/x")), PathBuf::from("~other/x"));
        assert_eq!(effective_dir(PathBuf::from("/a/~/b")), PathBuf::from("/a/~/b"));
    }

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
    fn summary_names_the_codec_that_records_without_a_hardware_encoder() {
        let cpu = SummaryExtra { hevc_on_cpu: true, ..SummaryExtra::default() };
        let mut s = Settings::default();
        assert_eq!(summary_text(&s, None, &cpu), "Fullscreen · 30 fps · H.264");
        s.record_mode = RecordMode::Game;
        assert_eq!(summary_text(&s, None, &cpu), "Game · 30 fps · H.264");
        // a picked HEVC records HEVC, on the CPU if need be
        s.codec_auto = false;
        assert_eq!(summary_text(&s, None, &cpu), "Game · 30 fps · HEVC");
    }

    #[test]
    fn summary_names_the_frame_rate_that_records_without_a_hardware_encoder() {
        let cpu = SummaryExtra { hevc_on_cpu: true, ..SummaryExtra::default() };
        let mut s = Settings::default();
        assert_eq!(summary_text(&s, None, &cpu), "Fullscreen · 30 fps · H.264");
        // a picked rate is recorded as picked
        s.fps_auto = false;
        assert_eq!(summary_text(&s, None, &cpu), "Fullscreen · 60 fps · H.264");
    }

    #[test]
    fn summary_names_the_codec_that_records_when_av1_has_no_encoder() {
        let s = Settings { codec: Codec::Av1, codec_auto: false, ..Settings::default() };
        assert_eq!(summary_text(&s, None, &SummaryExtra::default()), "Fullscreen · 60 fps · AV1");
        let none = SummaryExtra { av1_unavailable: true, ..SummaryExtra::default() };
        assert_eq!(summary_text(&s, None, &none), "Fullscreen · 60 fps · HEVC");
        let cpu = SummaryExtra { hevc_on_cpu: true, ..none };
        assert_eq!(summary_text(&s, None, &cpu), "Fullscreen · 30 fps · H.264");
    }

    #[test]
    fn summary_per_mode() {
        use crate::settings::AreaSel;
        let x = SummaryExtra { area_display: Some(2), device_name: Some("Cam Link 4K".into()), ..SummaryExtra::default() };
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
    fn controls_round_trip_the_meeting_lists() {
        let s = Settings { meeting_auto: vec![MeetingApp::Zoom, MeetingApp::Teams], meeting_never: vec![MeetingApp::Zoom], ..Settings::default() };
        let c = controls_from(&s);
        assert_eq!((c.meeting_teams_index, c.meeting_zoom_index, c.meeting_meet_index), (1, 2, 0));
    }

    #[test]
    fn speaker_and_mic_flip_their_bit() {
        assert_eq!([toggle_mic(1), toggle_speaker(3), toggle_mic(2), toggle_speaker(0)], [3, 2, 0, 1]);
    }

    #[test]
    fn repick_only_on_change() {
        assert_eq!(language_repick(Some(LanguagePref::System), 0), None);
        assert_eq!(language_repick(Some(LanguagePref::System), 3), Some(LanguagePref::Fr));
        assert_eq!(language_repick(None, 0), Some(LanguagePref::System));
    }

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("recorder-rs-app-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    #[test]
    fn autosave_keeps_keys_that_have_no_control() {
        let path = temp_file("keep");
        let want = Settings { mcp_enabled: true, meeting_auto: vec![MeetingApp::Zoom], last_update_check: 7, update_dismissed_version: "1.2.3".into(),
            game_db_sync_choice: GameDbChoice::Yes, device_video: Some("@v".into()), overlay_text: "hi".into(), ..Settings::default() };
        want.save_if_changed(&path, &mut Settings::default()).unwrap();
        let (mut st, mut c, _) = Store::load(&path);
        c.audio_index = 2;
        assert_eq!(st.persist(&c, &path), Ok(true));
        let back = Settings::load_with_report(&path).0;
        assert_eq!(back, Settings { audio: AudioSource::Mic, ..want });
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn store_carries_the_simple_mode_keys_with_no_control() {
        use crate::settings::{MicChoice, SimpleMode, Toggles, UiMode};
        let path = temp_file("simple-keys");
        let (mut st, c, _) = Store::load(&path);
        let want = Settings {
            ui_mode: UiMode::Advanced,
            simple_mode: SimpleMode::Meeting,
            simple_toggles: [Toggles { mic: false, sound: true, webcam: true }, Toggles::default(), Toggles::default()],
            simple_target: RecordMode::Window,
            advanced_hint_seen: true,
            mic: Some(MicChoice { id: "{abc}".into(), name: "Desk mic".into() }),
            ..Settings::default()
        };
        st.stash = want.clone();
        assert_eq!(st.persist(&c, &path), Ok(true));
        assert_eq!(Settings::load_with_report(&path).0, want);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn per_recording_keys_never_come_from_the_stash() {
        use crate::settings::AreaSel;
        let mut st = Store::default();
        let area = Some(AreaSel { monitor: r"\.\DISPLAY1".into(), x: 2, y: 4, w: 640, h: 360, mon_w: 0, mon_h: 0 });
        st.stash.area = area.clone();
        st.stash.overlay_text = "hi".into();
        let s = st.read(&Controls::default());
        assert_eq!((s.area, s.overlay_text.as_str()), (area, "hi"));
        assert_eq!((s.loopback_pid, s.game, s.source), (None, None, Default::default()), "per-recording keys never come from the stash");
    }

    #[test]
    fn overlay_text_commit_sanitises() {
        let mut st = Store::default();
        assert_eq!(st.commit_overlay_text("Li\u{202E}ve"), ("Live".to_string(), true));
        assert_eq!(st.commit_overlay_text("Live"), ("Live".to_string(), false));
    }

    #[test]
    fn choosing_another_codec_ends_the_automatic_default() {
        let (store, mut c, _) = Store::load(&std::env::temp_dir().join(format!("codec-auto-{}.json", std::process::id())));
        assert!(store.read(&c).codec_auto);
        c.codec_index = 2;
        let s = store.read(&c);
        assert_eq!((s.codec, s.codec_auto), (Codec::Av1, false));
    }

    #[test]
    fn picking_another_frame_rate_is_a_choice() {
        let (store, mut c, _) = Store::load(&std::env::temp_dir().join(format!("fps-auto-{}.json", std::process::id())));
        assert!(store.read(&c).fps_auto);
        c.fps_index = 0;
        assert!(!store.read(&c).fps_auto);
    }

    #[test]
    fn picking_the_same_frame_rate_again_is_a_choice() {
        let (store, mut c, _) = Store::load(&std::env::temp_dir().join(format!("fps-pick-{}.json", std::process::id())));
        assert!(store.read(&c).fps_auto);
        c.fps_picked = true;
        assert_eq!((store.read(&c).fps, store.read(&c).fps_auto), (60, false));
    }
}
