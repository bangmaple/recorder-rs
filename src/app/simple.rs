//! Simple mode rules: what a panel mode and its toggles mean for the live settings. No toolkit.

use crate::app::record::FinishedKind;
use crate::app::settings::{index_of, Controls, AUDIOS, RECORD_MODES};
use crate::engine::ffmpeg_args::NO_AUDIO_SOURCE;
use crate::platform::caps::{Capability, Support};
use crate::settings::{AudioSource, RecordMode, Settings, SimpleMode, Toggles};

/// Copies a Simple mode into the controls. Audio mode records sound only, so `target` and the webcam do not apply.
pub fn apply(c: &mut Controls, mode: SimpleMode, t: Toggles, target: RecordMode) {
    let audio_only = mode == SimpleMode::Audio;
    c.record_mode = index_of(&RECORD_MODES, &if audio_only { RecordMode::Audio } else { target });
    c.audio_index = index_of(&AUDIOS, &match (t.mic, t.sound) {
        (true, true) => AudioSource::Both,
        (true, false) => AudioSource::Mic,
        (false, true) => AudioSource::System,
        (false, false) => AudioSource::None,
    });
    c.webcam = !audio_only && t.webcam;
}

/// Why REC is off for this choice (a msgid), None when it can record.
pub fn record_refusal(mode: SimpleMode, t: Toggles) -> Option<&'static str> {
    (mode == SimpleMode::Audio && !t.mic && !t.sound).then_some(NO_AUDIO_SOURCE)
}

/// What the target chip offers, in the order Fullscreen, Window, Area.
pub fn targets(support: fn(Capability) -> Support) -> Vec<RecordMode> {
    let offered = |c| support(c) == Support::Yes;
    let mut v = vec![RecordMode::Fullscreen];
    if offered(Capability::WindowCapture) {
        v.push(RecordMode::Window);
    }
    if offered(Capability::AreaCapture) {
        v.push(RecordMode::Area);
    }
    v
}

/// The line under the mode words (a msgid).
pub fn hint(mode: SimpleMode) -> &'static str {
    match mode {
        SimpleMode::Test => "Records your screen, then asks Pass or Fail.", // tr
        SimpleMode::Meeting => "Records your screen and sound, with a transcript after.", // tr
        SimpleMode::Audio => "Records sound only, with a transcript after.", // tr
    }
}

/// An Advanced option that Simple does not show is away from its default.
pub fn custom_settings(s: &Settings) -> bool {
    let d = Settings::default();
    (s.clicks, s.click_highlight, s.text_overlay, s.codec, s.encoder, s.engine, s.quality, s.fps)
        != (d.clicks, d.click_highlight, d.text_overlay, d.codec, d.encoder, d.engine, d.quality, d.fps)
}

/// The kind the after-recording workflow sees: a manual Meeting or Audio recording uses the meeting default.
pub fn workflow_kind(simple: Option<SimpleMode>, kind: FinishedKind) -> FinishedKind {
    match (simple, kind) {
        (Some(SimpleMode::Meeting | SimpleMode::Audio), FinishedKind::Screen) => FinishedKind::Meeting,
        _ => kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::settings::{controls_from, pick};
    use crate::settings::{Codec, EncoderPref, Engine, Quality};

    fn toggles(mic: bool, sound: bool, webcam: bool) -> Toggles {
        Toggles { mic, sound, webcam }
    }

    fn applied(mode: SimpleMode, t: Toggles, target: RecordMode) -> (RecordMode, AudioSource, bool) {
        let mut c = controls_from(&Settings { webcam: true, ..Settings::default() });
        apply(&mut c, mode, t, target);
        (pick(&RECORD_MODES, c.record_mode), pick(&AUDIOS, c.audio_index), c.webcam)
    }

    #[test]
    fn test_and_meeting_record_video_with_the_chosen_target() {
        for mode in [SimpleMode::Test, SimpleMode::Meeting] {
            for target in [RecordMode::Fullscreen, RecordMode::Window, RecordMode::Area] {
                assert_eq!(applied(mode, toggles(true, true, false), target), (target, AudioSource::Both, false));
            }
            assert_eq!(applied(mode, toggles(true, false, true), RecordMode::Window), (RecordMode::Window, AudioSource::Mic, true));
            assert_eq!(applied(mode, toggles(false, true, false), RecordMode::Area), (RecordMode::Area, AudioSource::System, false));
            assert_eq!(applied(mode, toggles(false, false, false), RecordMode::Area), (RecordMode::Area, AudioSource::None, false));
        }
    }

    #[test]
    fn audio_mode_is_audio_only_without_webcam() {
        let got = applied(SimpleMode::Audio, toggles(true, true, true), RecordMode::Window);
        assert_eq!(got, (RecordMode::Audio, AudioSource::Both, false));
    }

    #[test]
    fn audio_with_both_off_is_refused() {
        assert_eq!(record_refusal(SimpleMode::Audio, toggles(false, false, false)), Some(NO_AUDIO_SOURCE));
        assert_eq!(record_refusal(SimpleMode::Audio, toggles(true, false, false)), None);
        assert_eq!(record_refusal(SimpleMode::Audio, toggles(false, true, false)), None);
        assert_eq!(record_refusal(SimpleMode::Test, toggles(false, false, false)), None);
    }

    #[test]
    fn targets_follow_support() {
        use RecordMode::{Area, Fullscreen, Window};
        assert_eq!(targets(|_| Support::Yes), [Fullscreen, Window, Area]);
        assert_eq!(targets(|_| Support::No("no")), [Fullscreen]);
        assert_eq!(targets(|c| if c == Capability::WindowCapture { Support::Yes } else { Support::No("no") }), [Fullscreen, Window]);
        assert_eq!(targets(|c| if c == Capability::AreaCapture { Support::Yes } else { Support::No("no") }), [Fullscreen, Area]);
    }

    #[test]
    fn hints() {
        assert_eq!(hint(SimpleMode::Test), "Records your screen, then asks Pass or Fail.");
        assert_eq!(hint(SimpleMode::Meeting), "Records your screen and sound, with a transcript after.");
        assert_eq!(hint(SimpleMode::Audio), "Records sound only, with a transcript after.");
    }

    #[test]
    fn custom_settings_flags() {
        assert!(!custom_settings(&Settings::default()));
        let changes: [fn(&mut Settings); 8] = [
            |s| s.clicks = true,
            |s| s.click_highlight = false,
            |s| s.text_overlay = true,
            |s| s.codec = Codec::Av1,
            |s| s.encoder = EncoderPref::Software,
            |s| s.engine = Engine::Native,
            |s| s.quality = Quality::High,
            |s| s.fps = 30,
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let mut s = Settings::default();
            change(&mut s);
            assert!(custom_settings(&s), "change {i}");
        }
    }

    #[test]
    fn manual_meeting_and_audio_use_the_meeting_default() {
        use FinishedKind::{Game, Meeting, Screen};
        for mode in [SimpleMode::Meeting, SimpleMode::Audio] {
            assert_eq!(workflow_kind(Some(mode), Screen), Meeting);
            assert_eq!(workflow_kind(Some(mode), Game), Game);
            assert_eq!(workflow_kind(Some(mode), Meeting), Meeting);
        }
        for kind in [Screen, Meeting, Game] {
            assert_eq!(workflow_kind(Some(SimpleMode::Test), kind), kind);
            assert_eq!(workflow_kind(None, kind), kind);
        }
    }
}
