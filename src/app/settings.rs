//! `Settings` <-> control values, and the summary line. No toolkit: both front ends use this.

use crate::i18n::{tr, trf};
use crate::meeting::MeetingApp;
use crate::settings::{AfterRecord, AudioSource, Codec, Corner, Engine, EncoderPref, LanguagePref, Quality, RecordMode, Settings};
use std::path::PathBuf;

pub const CORNERS: [Corner; 4] = [Corner::Tl, Corner::Tr, Corner::Bl, Corner::Br];
pub const ENGINES: [Engine; 2] = [Engine::Ffmpeg, Engine::Native];
pub const AUDIOS: [AudioSource; 4] = [AudioSource::None, AudioSource::System, AudioSource::Mic, AudioSource::Both];
pub const CODECS: [Codec; 2] = [Codec::Hevc, Codec::H264];
pub const CAM_SIZES: [crate::settings::WebcamSize; 3] = { use crate::settings::WebcamSize::*; [S, M, L] };
pub const CAM_SHAPES: [crate::settings::WebcamShape; 2] = { use crate::settings::WebcamShape::*; [Circle, Rect] };
pub const LANGUAGES: [LanguagePref; 6] =
    [LanguagePref::System, LanguagePref::En, LanguagePref::Vi, LanguagePref::Fr, LanguagePref::ZhCn, LanguagePref::Ja];
/// `record-mode` in app.slint: 0 Area, 1 Fullscreen, 2 Window, 3 Device, 4 Game, 5 Audio.
pub const RECORD_MODES: [RecordMode; 6] =
    [RecordMode::Area, RecordMode::Fullscreen, RecordMode::Window, RecordMode::Device, RecordMode::Game, RecordMode::Audio];
pub const AFTER_RECORDS: [AfterRecord; 3] = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing];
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
        EncoderPref::Auto => ("auto", "Automatic"),
        EncoderPref::Nvenc => ("nvenc", "NVENC"),
        EncoderPref::Amf => ("amf", "AMF"),
        EncoderPref::Software => ("software", "Software"),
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

/// The pick to apply when the language select differs from the one last applied.
pub fn language_repick(last: Option<LanguagePref>, language_index: i32) -> Option<LanguagePref> {
    let pref = pick(&LANGUAGES, language_index);
    (last != Some(pref)).then_some(pref)
}

/// The lock line of the settings pages.
pub fn lock_text(recording: bool) -> &'static str {
    if recording { "Locked while recording" } else { "Locked while working" }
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

/// Blank folder field -> default folder; otherwise `create_dir_all("")` and `join` would target the working directory.
pub fn effective_dir(dir: PathBuf) -> PathBuf {
    if dir.to_string_lossy().trim().is_empty() { Settings::default().output_dir } else { dir }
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
        use crate::settings::AreaSel;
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
}
