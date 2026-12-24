//! The closed list of settings a remote client may read and change. A setting not listed here does not exist for it,
//! so new settings are closed by default.

use crate::control::AudioArg;
use crate::settings::{AudioSource, Codec, Corner, LanguagePref, Quality, RecordMode, Settings, WebcamShape, WebcamSize};
use serde::{Deserialize, Serialize};

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub audio: Option<AudioArg>,
    pub codec: Option<Codec>,
    pub quality: Option<Quality>,
    pub fps: Option<u32>,
    pub record_mode: Option<RecordMode>,
    /// An input device id from the app's own list; `""` is the system default.
    pub mic: Option<String>,
    pub webcam: Option<bool>,
    pub webcam_corner: Option<Corner>,
    pub webcam_size: Option<WebcamSize>,
    pub webcam_shape: Option<WebcamShape>,
    pub webcam_mirror: Option<bool>,
    pub clicks: Option<bool>,
    pub click_highlight: Option<bool>,
    pub auto_transcript: Option<bool>,
    pub language: Option<LanguagePref>,
}

impl SettingsPatch {
    /// The patch would make the next recording capture something `now` does not: a sound source, another microphone,
    /// the webcam, or another area of the screen. Callers ask for the start-recording right.
    pub fn enables_capture(&self, now: &Settings) -> bool {
        let has_mic = |a| matches!(a, AudioSource::Mic | AudioSource::Both);
        let has_system = |a| matches!(a, AudioSource::System | AudioSource::Both);
        let more_sound = |a: AudioSource| (has_mic(a) && !has_mic(now.audio)) || (has_system(a) && !has_system(now.audio));
        self.audio.is_some_and(|a| more_sound(a.into()))
            || self.mic.as_deref().is_some_and(|id| id != now.mic.as_ref().map_or("", |m| m.id.as_str()))
            || (self.webcam == Some(true) && !now.webcam)
            // any other mode may show more than the chosen one (the stored area, window or device is not known here)
            || self.record_mode.is_some_and(|m| m != now.record_mode)
    }
}

/// What a remote client may read: the writable keys and nothing else (no path, no token).
pub fn readable(s: &Settings) -> serde_json::Value {
    serde_json::json!({
        "audio": s.audio,
        "codec": s.codec,
        "quality": s.quality,
        "fps": s.fps,
        "record_mode": s.record_mode,
        "mic": s.mic.as_ref().map_or("", |m| m.id.as_str()),
        "webcam": s.webcam,
        "webcam_corner": s.webcam_corner,
        "webcam_size": s.webcam_size,
        "webcam_shape": s.webcam_shape,
        "webcam_mirror": s.webcam_mirror,
        "clicks": s.clicks,
        "click_highlight": s.click_highlight,
        "auto_transcript": s.auto_transcript,
        "language": s.language,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::settings::{apply_patch, controls_from, Store};
    use crate::audio::devices::InputDevice;
    use crate::settings::MicChoice;
    use serde_json::{json, Value};

    const KEYS: [&str; 15] = [
        "audio", "codec", "quality", "fps", "record_mode", "mic", "webcam", "webcam_corner", "webcam_size", "webcam_shape",
        "webcam_mirror", "clicks", "click_highlight", "auto_transcript", "language",
    ];

    fn patch(v: Value) -> SettingsPatch {
        serde_json::from_value(v).unwrap()
    }

    fn mics() -> Vec<InputDevice> {
        vec![InputDevice { id: "usb".into(), name: "USB Mic".into(), is_default: false }]
    }

    /// The live settings after applying `p` over `start`, and the result of the apply.
    fn apply(start: &Settings, p: Value) -> (Settings, Result<(), String>) {
        let mut store = Store { saved: start.clone(), stash: start.clone(), ..Store::default() };
        let mut c = controls_from(start);
        let r = apply_patch(&patch(p), &mut c, &mut store.stash, &mics());
        (store.read(&c), r)
    }

    #[test]
    fn every_other_setting_is_refused() {
        for key in [
            "output_dir", "engine", "encoder", "device_video", "device_audio", "device_format", "after_record",
            "after_record_agent", "meeting_detect", "game_db_sync_choice", "mcp_enabled", "auto_check_updates", "remote_on",
        ] {
            let err = serde_json::from_value::<SettingsPatch>(json!({key: null})).expect_err(key);
            assert!(err.to_string().contains("unknown field"), "{key}: {err}");
        }
    }

    #[test]
    fn readable_holds_the_fifteen_keys_and_no_path() {
        let s = Settings { output_dir: "/secret/videos".into(), mic: Some(MicChoice { id: "usb".into(), name: "USB Mic".into() }), ..Settings::default() };
        let v = readable(&s);
        let mut got: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        let mut want = KEYS.to_vec();
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(got, want);
        assert!(!v.to_string().contains("secret"), "{v}");
        assert_eq!((v["mic"].as_str(), v["fps"].as_u64()), (Some("usb"), Some(u64::from(s.fps))));
        assert_eq!(readable(&Settings::default())["mic"], "");
        // what was read can be sent back
        patch(v);
    }

    #[test]
    fn every_key_is_written() {
        let want = json!({
            "audio": "both", "codec": "av1", "quality": "small", "fps": 30, "record_mode": "fullscreen", "mic": "usb",
            "webcam": true, "webcam_corner": "tl", "webcam_size": "l", "webcam_shape": "rect", "webcam_mirror": false,
            "clicks": true, "click_highlight": false, "auto_transcript": true, "language": "zh-CN",
        });
        let start = Settings { record_mode: RecordMode::Window, ..Settings::default() };
        let (now, r) = apply(&start, want.clone());
        assert_eq!(r, Ok(()));
        assert_eq!(readable(&now), want);
        assert!(!now.fps_auto, "a picked frame rate is a choice");
        assert_eq!(now.mic.map(|m| m.name).as_deref(), Some("USB Mic"));
        let (back, r) = apply(&Settings { mic: Some(MicChoice { id: "usb".into(), name: "USB Mic".into() }), ..start }, json!({"mic": ""}));
        assert_eq!((r, back.mic), (Ok(()), None));
    }

    #[test]
    fn one_bad_field_changes_nothing() {
        let start = Settings { record_mode: RecordMode::Window, ..Settings::default() };
        for (key, bad) in [("fps", json!(45)), ("mic", json!("nope")), ("record_mode", json!("area"))] {
            let mut p = json!({"audio": "both", "webcam": true, "quality": "small", "fps": 30, "mic": "usb"});
            p[key] = bad;
            let mut c = controls_from(&start);
            let mut stash = start.clone();
            let before = c.clone();
            assert!(apply_patch(&patch(p), &mut c, &mut stash, &mics()).is_err(), "{key}");
            assert_eq!((c, stash), (before, start.clone()), "{key}");
        }
    }

    #[test]
    fn widening_the_capture_counts_as_enabling_it() {
        let now = Settings { audio: AudioSource::None, webcam: false, record_mode: RecordMode::Window, ..Settings::default() };
        for p in [json!({"audio": "system"}), json!({"mic": "usb"}), json!({"record_mode": "fullscreen"}), json!({"record_mode": "area"})] {
            assert!(patch(p.clone()).enables_capture(&now), "{p}");
        }
        for p in [json!({"audio": "none"}), json!({"mic": ""}), json!({"record_mode": "window"}), json!({"fps": 30})] {
            assert!(!patch(p.clone()).enables_capture(&now), "{p}");
        }
        let both = Settings { audio: AudioSource::Both, ..now };
        for to in ["system", "mic", "none", "both"] {
            assert!(!patch(json!({"audio": to})).enables_capture(&both), "{to}");
        }
    }

    #[test]
    fn turning_on_mic_or_webcam_enables_capture() {
        let at = |audio, webcam| Settings { audio, webcam, ..Settings::default() };
        for now in [AudioSource::None, AudioSource::System] {
            for to in ["mic", "both"] {
                assert!(patch(json!({"audio": to})).enables_capture(&at(now, false)), "{now:?} -> {to}");
            }
        }
        assert!(patch(json!({"webcam": true})).enables_capture(&at(AudioSource::None, false)));
        for to in ["mic", "none"] {
            assert!(!patch(json!({"audio": to})).enables_capture(&at(AudioSource::Mic, true)), "Mic -> {to}");
        }
        assert!(!patch(json!({"webcam": true})).enables_capture(&at(AudioSource::None, true)));
        assert!(!patch(json!({"webcam": false})).enables_capture(&at(AudioSource::None, true)));
        assert!(!patch(json!({"clicks": true})).enables_capture(&at(AudioSource::None, false)));
    }
}
