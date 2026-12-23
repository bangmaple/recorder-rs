//! `AppState`: ports of the Slint glue's settings tests.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use gpui::{AppContext, Entity, TestAppContext};
use recorder::meeting::MeetingApp;
use recorder::platform::caps::{Capability, Support};
use recorder::settings::{AudioSource, Codec, Engine, LanguagePref, Settings};

use super::{app_names, english_os, temp_settings, test_ctx, yes, LANG};
use crate::state::AppState;

static RESOLVES: AtomicUsize = AtomicUsize::new(0);

fn japanese_os() -> Vec<String> {
    RESOLVES.fetch_add(1, Ordering::SeqCst);
    vec!["ja-JP".into()]
}

fn state(cx: &mut TestAppContext, path: PathBuf, os: fn() -> Vec<String>) -> Entity<AppState> {
    app_names();
    cx.update(gpui_component::init);
    let state = cx.new(|cx| AppState::new(path, Some((1920, 1080)), yes, os, test_ctx(), cx));
    // no settings file means first run, and setup holds saving back; these tests are about after it
    cx.update(|cx| state.update(cx, |s, _| s.setup = None));
    state
}

fn saved(path: &std::path::Path) -> Settings {
    Settings::load_with_report(path).0
}

#[gpui::test]
fn the_same_value_saves_nothing_and_a_change_saves(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let path = temp_settings("edit");
    let state = state(cx, path.clone(), english_os);
    state.update(cx, |s, cx| s.edit(cx, |_| {}));
    assert!(!path.exists());
    state.update(cx, |s, cx| s.edit(cx, |c| c.codec_index = 1));
    assert_eq!(saved(&path).codec, Codec::H264);
}

#[gpui::test]
fn language_resolves_only_when_the_pick_changes_and_follows_while_locked(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    RESOLVES.store(0, Ordering::SeqCst);
    let state = state(cx, temp_settings("lang"), japanese_os);
    let now = || (RESOLVES.load(Ordering::SeqCst), recorder::i18n::lang());
    assert!(
        state.read_with(cx, |s, _| s.summary.contains("1920×1080")),
        "first summary has the display size"
    );
    assert_eq!(now(), (1, recorder::i18n::Lang::Ja));
    state.update(cx, |s, cx| s.edit(cx, |c| c.fps_index ^= 1)); // unrelated edit
    assert_eq!(now().0, 1, "no re-resolve");
    state.update(cx, |s, cx| {
        s.recording = true; // settings are locked, the language still follows
        s.set_language(3, cx);
    });
    assert_eq!(now(), (2, recorder::i18n::Lang::Fr));
    recorder::i18n::set_lang(recorder::i18n::Lang::En);
}

#[gpui::test]
fn autosave_keeps_what_the_meetings_page_changed(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let path = temp_settings("autosave");
    let state = state(cx, path.clone(), english_os);
    state.update(cx, |s, cx| {
        s.edit(cx, |c| {
            c.meeting_detect = true;
            c.meeting_zoom_index = 1;
        });
        // a later change elsewhere (the toolbar mic toggle) saves the Meetings choices again, not a stale copy
        s.edit(cx, |c| c.audio_index = 2);
    });
    let s = saved(&path);
    assert_eq!(
        (s.meeting_detect, s.meeting_auto, s.audio),
        (true, vec![MeetingApp::Zoom], AudioSource::Mic)
    );
}

#[gpui::test]
fn first_time_notice_opens_once(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let path = temp_settings("notice");
    let state = state(cx, path.clone(), english_os);
    state.update(cx, |s, cx| s.edit(cx, |c| c.fps_index ^= 1));
    assert!(
        !state.read_with(cx, |s, _| s.meeting_notice_open),
        "notice opened with detection off"
    );
    state.update(cx, |s, cx| s.edit(cx, |c| c.meeting_detect = true));
    assert!(state.read_with(cx, |s, _| s.meeting_notice_open));
    assert!(!saved(&path).meeting_notice_seen);
}

#[gpui::test]
fn notice_reopens_at_startup_when_detect_was_saved_unanswered(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    for seen in [false, true] {
        let path = temp_settings(if seen { "startup-seen" } else { "startup" });
        Settings {
            meeting_detect: true,
            meeting_notice_seen: seen,
            ..Settings::default()
        }
        .save_if_changed(&path, &mut Settings::default())
        .unwrap();
        let state = state(cx, path, english_os);
        assert_eq!(state.read_with(cx, |s, _| s.meeting_notice_open), !seen);
    }
}

#[gpui::test]
fn update_keys_load_and_autosave_keeps_them(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let path = temp_settings("update-keys");
    let want = Settings {
        auto_check_updates: false,
        last_update_check: 1_700_000_000,
        update_backoff_until: 1_700_003_600,
        update_dismissed_version: "1.2.3".into(),
        ui_mode: recorder::settings::UiMode::Advanced,
        ..Settings::default()
    };
    want.save_if_changed(&path, &mut Settings::default()).unwrap();
    let state = state(cx, path.clone(), english_os);
    state.update(cx, |s, cx| s.edit(cx, |c| c.engine_index = 1));
    assert_eq!(
        saved(&path),
        Settings {
            engine: Engine::Native,
            ..want
        }
    );
}

#[gpui::test]
fn overlay_text_is_saved_on_commit_only_and_not_while_locked(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let path = temp_settings("overlay");
    let state = state(cx, path.clone(), english_os);
    state.update(cx, |s, cx| {
        s.recording = true;
        s.commit_overlay_text("late", cx);
    });
    assert!(!path.exists());
    state.update(cx, |s, cx| {
        s.recording = false;
        s.commit_overlay_text("Li\u{202E}ve", cx);
        assert_eq!(s.controls.overlay_text, "Live");
    });
    assert_eq!(saved(&path).overlay_text, "Live");
}

#[gpui::test]
fn an_unsupported_native_engine_is_not_left_selected(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    fn no(_: Capability) -> Support {
        Support::No("x")
    }
    app_names();
    let path = temp_settings("engine");
    Settings {
        engine: Engine::Native,
        language: LanguagePref::En,
        ..Settings::default()
    }
    .save_if_changed(&path, &mut Settings::default())
    .unwrap();
    cx.update(gpui_component::init);
    let state = cx.new(|cx| AppState::new(path, None, no, english_os, test_ctx(), cx));
    assert_eq!(state.read_with(cx, |s, _| s.controls.engine_index), 0);
}

#[gpui::test]
fn a_capability_reason_is_translated_in_the_language_on_screen(cx: &mut TestAppContext) {
    let _lang = LANG.lock().unwrap_or_else(|e| e.into_inner());
    fn no_camera(c: Capability) -> Support {
        match c {
            Capability::DeviceCapture => Support::No("Camera and HDMI capture is only available on Windows"),
            _ => Support::Yes,
        }
    }
    app_names();
    cx.update(gpui_component::init);
    let path = temp_settings("reason-lang");
    Settings {
        language: LanguagePref::Fr,
        ..Settings::default()
    }
    .save_if_changed(&path, &mut Settings::default())
    .unwrap();
    let state = cx.new(|cx| AppState::new(path, None, no_camera, english_os, crate::tests::test_ctx(), cx));
    let shown = |cx: &mut TestAppContext| state.read_with(cx, |s, _| s.reasons.get(Capability::DeviceCapture).to_owned());
    assert_eq!(
        shown(cx),
        "La capture caméra et HDMI n'est disponible que sous Windows",
        "starts in French"
    );
    state.update(cx, |s, cx| s.set_language(1, cx)); // English
    assert_eq!(shown(cx), "Camera and HDMI capture is only available on Windows");
    state.update(cx, |s, cx| s.set_language(3, cx)); // French, live
    assert_eq!(shown(cx), "La capture caméra et HDMI n'est disponible que sous Windows");
    recorder::i18n::set_lang(recorder::i18n::Lang::En);
}
