//! Settings page glue: UI <-> `Settings` mapping, the saved-copy bookkeeping, autosave, and the summary line.

use super::set_status;
use crate::App;
use slint::ComponentHandle;
use recorder::settings::{AudioSource, Codec, Engine, Quality, Settings};
use std::cell::RefCell;
use std::path::PathBuf;

const ENGINES: [Engine; 2] = [Engine::Ffmpeg, Engine::Native];
const AUDIOS: [AudioSource; 4] = [AudioSource::None, AudioSource::System, AudioSource::Mic, AudioSource::Both];
const CODECS: [Codec; 2] = [Codec::Hevc, Codec::H264];
const QUALITIES: [Quality; 3] = [Quality::Small, Quality::Balanced, Quality::High];

fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

pub fn pick<T: Copy>(all: &[T], i: i32) -> T {
    all[(i.max(0) as usize).min(all.len() - 1)]
}

fn apply_settings(ui: &App, s: &Settings) {
    ui.set_engine_index(index_of(&ENGINES, &s.engine));
    ui.set_audio_index(index_of(&AUDIOS, &s.audio));
    ui.set_codec_index(index_of(&CODECS, &s.codec));
    ui.set_quality_index(index_of(&QUALITIES, &s.quality));
    ui.set_fps_index(if s.fps == 30 { 0 } else { 1 });
    ui.set_out_dir(s.output_dir.to_string_lossy().as_ref().into());
    ui.set_auto_play(s.auto_play);
}

pub fn read_settings(ui: &App) -> Settings {
    Settings {
        engine: pick(&ENGINES, ui.get_engine_index()),
        audio: pick(&AUDIOS, ui.get_audio_index()),
        codec: pick(&CODECS, ui.get_codec_index()),
        quality: pick(&QUALITIES, ui.get_quality_index()),
        fps: if ui.get_fps_index() == 0 { 30 } else { 60 },
        output_dir: PathBuf::from(ui.get_out_dir().as_str()),
        auto_play: ui.get_auto_play(),
    }
}

/// Left status text, e.g. `Fullscreen · 3840×2160 · 60 fps · HEVC`; the size segment is dropped when unknown.
fn summary_text(s: &Settings, size: Option<(u32, u32)>) -> String {
    let codec = match s.codec {
        Codec::Hevc => "HEVC",
        Codec::H264 => "H.264",
    };
    let dims = size.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default();
    format!("Fullscreen{dims} · {} fps · {codec}", s.fps)
}

thread_local! {
    /// What settings.json holds, as far as this process knows (UI thread).
    static SAVED: RefCell<Settings> = RefCell::new(Settings::default());
}

/// Writes the live settings if they differ from what is saved. The output folder text is used by REC the moment
/// it is typed but only committed on Enter or focus loss, so start and exit also call this.
pub fn persist_settings(ui: &App) -> Result<bool, String> {
    SAVED.with(|s| read_settings(ui).save_if_changed(&Settings::default_path(), &mut s.borrow_mut()))
}

fn refresh_summary(ui: &App, size: Option<(u32, u32)>) {
    ui.set_summary(summary_text(&read_settings(ui), size).into());
}

/// Blank folder field -> default folder; otherwise `create_dir_all("")` and `join` would target the working directory.
pub fn effective_dir(dir: PathBuf) -> PathBuf {
    if dir.to_string_lossy().trim().is_empty() { Settings::default().output_dir } else { dir }
}

/// Loads settings.json into the UI; returns the load report (a file that could not be read) for the status line.
pub fn load(ui: &App) -> Option<String> {
    let (loaded, load_report) = Settings::load_with_report(&Settings::default_path());
    SAVED.with(|s| *s.borrow_mut() = loaded.clone());
    apply_settings(ui, &loaded);
    load_report
}

/// Shows the summary line and autosaves on every settings change. `display` is fixed for the session.
pub fn wire(ui: &App, display: Option<(u32, u32)>) {
    refresh_summary(ui, display);
    let weak = ui.as_weak();
    ui.on_settings_changed(move || {
        if let Some(ui) = weak.upgrade() {
            refresh_summary(&ui, display);
            if let Err(e) = persist_settings(&ui) {
                set_status(&ui, e);
            }
        }
    });
}

/// A typed output folder that was never committed (closed with X right after typing) is still saved.
pub fn save_at_exit(ui: &App) {
    if let Err(e) = persist_settings(ui) {
        eprintln!("{e}");
        super::record_exit_save_failure(&super::app_dir(), &e);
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
        assert_eq!(summary_text(&s, Some((3840, 2160))), "Fullscreen · 3840×2160 · 60 fps · HEVC");
        s.fps = 30;
        s.codec = Codec::H264;
        assert_eq!(summary_text(&s, Some((1920, 1080))), "Fullscreen · 1920×1080 · 30 fps · H.264");
        assert_eq!(summary_text(&s, None), "Fullscreen · 30 fps · H.264");
    }
}
