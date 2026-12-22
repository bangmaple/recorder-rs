//! Pure helpers behind the Output and Subtitles panels of the Editor page: the Select indices of the page <-> the
//! output drafts in `Session`, the "Estimated output" line, and the state of the Whisper models on disk. No UI, no
//! network; the glue (`src/ui/output.rs`) and the tests use these.

use std::path::{Path, PathBuf};

use super::session::{format_time, scale_for, Session, SubtitleChoice};
use super::subtitles::{model_dir, ModelChoice, ALL};
use crate::settings::{Codec, Quality};

/// Select rows of the frame rate: Keep, 24, 30, 60, 120.
pub const FPS_CHOICES: [Option<u32>; 5] = [None, Some(24), Some(30), Some(60), Some(120)];
/// Select rows of the resolution (target height): Keep, 2160p, 1440p, 1080p, 720p, 480p.
pub const RES_CHOICES: [Option<u32>; 6] = [None, Some(2160), Some(1440), Some(1080), Some(720), Some(480)];
/// Select rows of the subtitle language: Whisper codes, Auto first. Every one passes `subtitles::valid_language`.
pub const LANGUAGES: [&str; 9] = ["auto", "en", "vi", "ja", "ko", "zh", "es", "fr", "de"];

const MIB: u64 = 1024 * 1024;

fn pos<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).map_or(0, |i| i as i32)
}

fn at<T: Copy>(all: &[T], i: i32, default: T) -> T {
    usize::try_from(i).ok().and_then(|i| all.get(i)).copied().unwrap_or(default)
}

/// Index outside the Select (or no choice): Keep.
pub fn fps_from_index(i: i32) -> Option<u32> {
    at(&FPS_CHOICES, i, None)
}

/// A frame rate that is not a row (nothing in the app makes one) shows as Keep.
pub fn fps_to_index(fps: Option<u32>) -> i32 {
    pos(&FPS_CHOICES, &fps)
}

pub fn res_from_index(i: i32) -> Option<u32> {
    at(&RES_CHOICES, i, None)
}

pub fn res_to_index(height: Option<u32>) -> i32 {
    pos(&RES_CHOICES, &height)
}

pub fn codec_from_index(i: i32) -> Codec {
    at(&[Codec::Hevc, Codec::H264, Codec::Av1], i, Codec::Hevc)
}

pub fn codec_to_index(c: Codec) -> i32 {
    match c {
        Codec::Hevc => 0,
        Codec::H264 => 1,
        Codec::Av1 => 2,
    }
}

pub fn quality_from_index(i: i32) -> Quality {
    at(&[Quality::Small, Quality::Balanced, Quality::High], i, Quality::Balanced)
}

pub fn quality_to_index(q: Quality) -> i32 {
    match q {
        Quality::Small => 0,
        Quality::Balanced => 1,
        Quality::High => 2,
    }
}

/// 0 off, 1 sidecar .srt, 2 embed, 3 burn in.
pub fn mode_from_index(i: i32) -> Option<SubtitleChoice> {
    at(&[None, Some(SubtitleChoice::Sidecar), Some(SubtitleChoice::Embed), Some(SubtitleChoice::Burn)], i, None)
}

pub fn mode_to_index(m: Option<SubtitleChoice>) -> i32 {
    match m {
        None => 0,
        Some(SubtitleChoice::Sidecar) => 1,
        Some(SubtitleChoice::Embed) => 2,
        Some(SubtitleChoice::Burn) => 3,
    }
}

pub fn lang_from_index(i: i32) -> &'static str {
    at(&LANGUAGES, i, "auto")
}

/// A code that is not a row (a hand-edited draft) shows as Auto.
pub fn lang_to_index(code: &str) -> i32 {
    LANGUAGES.iter().position(|l| *l == code).map_or(0, |i| i as i32)
}

pub fn model_from_index(i: i32) -> ModelChoice {
    at(&ALL, i, ModelChoice::TinyEn)
}

pub fn model_to_index(m: ModelChoice) -> i32 {
    ALL.iter().position(|x| *x == m).unwrap_or(0) as i32
}

pub fn model_name(m: ModelChoice) -> &'static str {
    m.name()
}

/// The page's Output and Subtitles controls as plain values (what `out-*` / `sub-*` hold).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputDraftView {
    pub fps_index: i32,
    pub smooth: bool,
    pub res_index: i32,
    pub codec_index: i32,
    /// 0 AAC, 1 Opus (AV1 only).
    pub opus_index: i32,
    pub quality_index: i32,
    pub sub_mode_index: i32,
    pub sub_lang_index: i32,
    pub sub_model_index: i32,
}

/// Stores the page's choices in the session drafts. Smooth only means something with a chosen frame rate: it is
/// forced off for Keep.
pub fn apply_output(s: &mut Session, v: OutputDraftView) {
    s.fps = fps_from_index(v.fps_index);
    s.smooth_fps = v.smooth && s.fps.is_some();
    s.scale_height = res_from_index(v.res_index);
    s.codec_auto &= codec_from_index(v.codec_index) == s.codec;
    s.codec = codec_from_index(v.codec_index);
    s.opus = v.opus_index == 1;
    s.quality = quality_from_index(v.quality_index);
    s.subtitles_after_export = mode_from_index(v.sub_mode_index);
    let model = model_from_index(v.sub_model_index);
    // the locked row shows English for an English-only model, so the row is read only when the model was and stays
    // multilingual (switching away from an English-only model must not store that "English")
    let keep = model.english_only() || s.sub_model.english_only();
    s.sub_model = model;
    if !keep {
        s.sub_language = lang_from_index(v.sub_lang_index).to_string();
    }
}

/// The session's drafts as the page's choices.
pub fn view_of(s: &Session) -> OutputDraftView {
    OutputDraftView {
        fps_index: fps_to_index(s.fps),
        smooth: s.smooth_fps && s.fps.is_some(),
        res_index: res_to_index(s.scale_height),
        codec_index: codec_to_index(s.codec),
        opus_index: i32::from(s.opus),
        quality_index: quality_to_index(s.quality),
        sub_mode_index: mode_to_index(s.subtitles_after_export),
        sub_lang_index: lang_to_index(&s.sub_language),
        sub_model_index: model_to_index(s.sub_model),
    }
}

/// The chosen height is above the first clip's: the picture is enlarged.
pub fn is_upscaling(s: &Session) -> bool {
    s.scale_height.is_some_and(|h| h > s.first_info().height)
}

/// `Estimated output: 1280×720, 30 fps, 0:10.0`: size from `scale_for` on the first clip (the clip's own size for Keep),
/// the chosen frame rate or the first clip's (rounded), the kept length of all clips.
pub fn estimate_line(s: &Session) -> String {
    let first = s.first_info();
    let (w, h) = match s.scale_height {
        Some(height) => scale_for(height, first.width, first.height),
        None => (first.width, first.height),
    };
    let fps = s.fps.unwrap_or_else(|| if first.fps.is_finite() && first.fps > 0.0 { first.fps.round() as u32 } else { 0 });
    let fps = if fps == 0 { "? fps".to_string() } else { format!("{fps} fps") };
    crate::i18n::trf("Estimated output: {0}\u{d7}{1}, {2}, {3}", &[&w, &h, &fps, &format_time(s.total_duration_s())])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelStatus {
    Missing,
    /// A complete-looking file of this many bytes.
    Present(u64),
}

/// The model file inside `dir`, if it is there with its exact pinned size (a cut-off or foreign file is not the model;
/// the sha256 is checked once, when it is downloaded).
pub fn model_present_in(dir: &Path, choice: ModelChoice) -> Option<PathBuf> {
    let path = dir.join(choice.file_name());
    std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() == choice.bytes()).map(|_| path)
}

/// `model_present_in` the app's model folder (what Export checks).
pub fn model_present(choice: ModelChoice) -> Option<PathBuf> {
    model_present_in(&model_dir(), choice)
}

pub fn model_status(dir: &Path, choice: ModelChoice) -> ModelStatus {
    match model_present_in(dir, choice).and_then(|p| std::fs::metadata(p).ok()) {
        Some(m) => ModelStatus::Present(m.len()),
        None => ModelStatus::Missing,
    }
}

/// The line under the model Select. A running download wins, then a model on disk, then the last failure.
pub fn status_text(status: ModelStatus, downloading: bool, error: Option<&str>) -> String {
    match (downloading, status, error) {
        (true, _, _) => crate::i18n::tr("Downloading\u{2026}").into_owned(),
        (_, ModelStatus::Present(bytes), _) => crate::i18n::trf("Ready ({0} MiB)", &[&((bytes + MIB / 2) / MIB)]),
        (_, ModelStatus::Missing, Some(e)) => crate::i18n::trf("Download failed: {0}", &[&e]),
        (_, ModelStatus::Missing, None) => crate::i18n::tr("Not downloaded").into_owned(),
    }
}

/// Shown (and checked by Export) when subtitles are on but the chosen model is not on disk.
pub fn missing_model_message(s: &Session, status: ModelStatus) -> Option<String> {
    (s.subtitles_after_export.is_some() && status == ModelStatus::Missing)
        .then(|| crate::i18n::trf("Download the {0} model to make subtitles", &[&model_name(s.sub_model)]))
}

/// Everything the two panels show besides the Select indices, for the session's chosen model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputPage {
    pub drafts: OutputDraftView,
    pub estimate: String,
    pub upscale: bool,
    pub model_status: String,
    pub model_present: bool,
    pub warning: String,
    /// Why the language row is locked (an English-only model); empty when it is free.
    pub language_lock: String,
}

pub const ENGLISH_ONLY: &str = "English-only model; pick a multilingual model"; // tr

/// `status`: the chosen model on disk; `downloading`: it is being downloaded; `error`: its last failed download.
pub fn page_of(s: &Session, status: ModelStatus, downloading: bool, error: Option<&str>) -> OutputPage {
    let en = s.sub_model.english_only();
    let mut drafts = view_of(s);
    if en {
        drafts.sub_lang_index = lang_to_index("en");
    }
    OutputPage {
        language_lock: if en { ENGLISH_ONLY.to_string() } else { String::new() },
        drafts,
        estimate: estimate_line(s),
        upscale: is_upscaling(s),
        model_status: status_text(status, downloading, error),
        model_present: status != ModelStatus::Missing,
        warning: if downloading { String::new() } else { missing_model_message(s, status).unwrap_or_default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::probe::MediaInfo;

    fn info(w: u32, h: u32, fps: f64, dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            width: w,
            height: h,
            fps,
            fps_num: fps.round() as u32,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }

    fn sess(w: u32, h: u32, fps: f64, dur: f64) -> Session {
        Session::open(PathBuf::from("a.mp4"), info(w, h, fps, dur)).unwrap_or_else(|e| panic!("{e}"))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("output_ui_unit_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        d
    }

    /// A file of `len` bytes (zero filled; nothing reads it).
    fn file_of(dir: &Path, name: &str, len: u64) {
        let f = std::fs::File::create(dir.join(name)).unwrap_or_else(|e| panic!("{e}"));
        f.set_len(len).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn indices_map_to_choices_and_back() {
        assert_eq!([0, 1, 2, 3, 4].map(fps_from_index), [None, Some(24), Some(30), Some(60), Some(120)]);
        assert_eq!([0, 1, 2, 3, 4, 5].map(res_from_index), [None, Some(2160), Some(1440), Some(1080), Some(720), Some(480)]);
        assert_eq!([0, 1].map(codec_from_index), [Codec::Hevc, Codec::H264]);
        assert_eq!([0, 1, 2].map(quality_from_index), [Quality::Small, Quality::Balanced, Quality::High]);
        assert_eq!(
            [0, 1, 2, 3].map(mode_from_index),
            [None, Some(SubtitleChoice::Sidecar), Some(SubtitleChoice::Embed), Some(SubtitleChoice::Burn)]
        );
        assert_eq!([0, 1, 2, 3, 4, 5, 6, 7, 8].map(lang_from_index), ["auto", "en", "vi", "ja", "ko", "zh", "es", "fr", "de"]);
        assert_eq!([0, 1].map(model_from_index), [ModelChoice::TinyEn, ModelChoice::BaseEn]);
        for i in 0..5 {
            assert_eq!(fps_to_index(fps_from_index(i)), i);
        }
        for i in 0..6 {
            assert_eq!(res_to_index(res_from_index(i)), i);
        }
        for i in 0..2 {
            assert_eq!(codec_to_index(codec_from_index(i)), i);
            assert_eq!(model_to_index(model_from_index(i)), i);
        }
        for i in 0..3 {
            assert_eq!(quality_to_index(quality_from_index(i)), i);
        }
        for i in 0..4 {
            assert_eq!(mode_to_index(mode_from_index(i)), i);
        }
        for i in 0..9 {
            assert_eq!(lang_to_index(lang_from_index(i)), i);
        }
    }

    #[test]
    fn an_index_outside_the_select_is_the_default_row() {
        for bad in [-1, 99, i32::MIN, i32::MAX] {
            assert_eq!(fps_from_index(bad), None);
            assert_eq!(res_from_index(bad), None);
            assert_eq!(codec_from_index(bad), Codec::Hevc);
            assert_eq!(quality_from_index(bad), Quality::Balanced);
            assert_eq!(mode_from_index(bad), None);
            assert_eq!(lang_from_index(bad), "auto");
            assert_eq!(model_from_index(bad), ModelChoice::TinyEn);
        }
        assert_eq!((fps_to_index(Some(25)), res_to_index(Some(999)), lang_to_index("xx")), (0, 0, 0));
    }

    #[test]
    fn every_language_row_is_accepted_by_the_transcriber() {
        for l in LANGUAGES {
            assert!(crate::editor::subtitles::valid_language(l), "{l}");
        }
        assert_eq!(LANGUAGES.len(), 9);
    }

    #[test]
    fn language_is_locked_with_a_reason_on_english_only_models() {
        for m in ALL {
            let mut s = sess(1920, 1080, 30.0, 10.0);
            s.sub_model = m;
            s.sub_language = "vi".into();
            let p = page_of(&s, ModelStatus::Missing, false, None);
            if m.english_only() {
                assert_eq!(p.language_lock, ENGLISH_ONLY, "{m:?}");
                assert_eq!(p.drafts.sub_lang_index, 1, "{m:?}: the row shows English, what whisper gets");
            } else {
                assert_eq!((p.language_lock.as_str(), p.drafts.sub_lang_index), ("", 2), "{m:?}");
            }
        }
    }

    #[test]
    fn apply_stores_every_choice_and_view_reads_them_back() {
        let mut s = sess(1920, 1080, 30.0, 10.0);
        s.sub_model = ModelChoice::Small; // the row is read only while a multilingual model is chosen
        let v = OutputDraftView { fps_index: 3, smooth: true, res_index: 4, codec_index: 1, opus_index: 0, quality_index: 2, sub_mode_index: 3, sub_lang_index: 2, sub_model_index: 3 };
        apply_output(&mut s, v);
        assert_eq!((s.fps, s.smooth_fps, s.scale_height, s.codec, s.quality), (Some(60), true, Some(720), Codec::H264, Quality::High));
        assert_eq!((s.subtitles_after_export, s.sub_language.as_str(), s.sub_model), (Some(SubtitleChoice::Burn), "vi", ModelChoice::Small));
        assert_eq!(view_of(&s), v);
        assert!(s.is_dirty());
        apply_output(&mut s, OutputDraftView { quality_index: 1, ..OutputDraftView::default() });
        assert!(!s.is_dirty(), "the page's defaults are the session's defaults");
        // tiny.en is English-only: its locked row does not overwrite the stored language
        assert_eq!((s.sub_model, s.sub_language.as_str()), (ModelChoice::TinyEn, "vi"));
        assert_eq!(view_of(&s), OutputDraftView { quality_index: 1, sub_lang_index: 2, ..OutputDraftView::default() });
        // back to a multilingual model: the locked "English" row is not stored, the earlier choice is back
        apply_output(&mut s, OutputDraftView { quality_index: 1, sub_lang_index: 1, sub_model_index: 3, ..OutputDraftView::default() });
        assert_eq!((s.sub_model, s.sub_language.as_str()), (ModelChoice::Small, "vi"));
    }

    #[test]
    fn smooth_is_forced_off_without_a_frame_rate() {
        let mut s = sess(1280, 720, 30.0, 10.0);
        apply_output(&mut s, OutputDraftView { fps_index: 0, smooth: true, quality_index: 1, ..OutputDraftView::default() });
        assert!(!s.smooth_fps);
        assert!(!view_of(&s).smooth);
        apply_output(&mut s, OutputDraftView { fps_index: 2, smooth: true, quality_index: 1, ..OutputDraftView::default() });
        assert!(s.smooth_fps);
        // back to Keep: the stored flag goes with it, and a hand-set flag does not show
        apply_output(&mut s, OutputDraftView { fps_index: 0, smooth: true, quality_index: 1, ..OutputDraftView::default() });
        assert!(!s.smooth_fps);
        s.smooth_fps = true;
        assert!(!view_of(&s).smooth);
    }

    #[test]
    fn estimate_line_for_keep_and_chosen_values() {
        let mut s = sess(1280, 720, 30.0, 10.0);
        assert_eq!(estimate_line(&s), "Estimated output: 1280\u{d7}720, 30 fps, 0:10.0");
        s.fps = Some(60);
        s.scale_height = Some(480);
        assert_eq!(estimate_line(&s), "Estimated output: 852\u{d7}480, 60 fps, 0:10.0");
        // 1080p -> 720p/60 fps; a cut shortens the duration
        let mut s = sess(1920, 1080, 29.97, 100.0);
        assert_eq!(estimate_line(&s), "Estimated output: 1920\u{d7}1080, 30 fps, 1:40.0");
        s.fps = Some(60);
        s.scale_height = Some(720);
        s.set_playhead(40.0);
        assert_eq!(s.split_at_playhead(), Ok(()));
        assert_eq!(s.remove_segment(0), Ok(()));
        assert_eq!(estimate_line(&s), "Estimated output: 1280\u{d7}720, 60 fps, 1:00.0");
    }

    #[test]
    fn estimate_line_with_odd_and_unusual_sources() {
        // odd size: Keep shows what the file is; a target height gets scale_for's even rounding
        let mut s = sess(1281, 721, 59.94, 5.0);
        assert_eq!(estimate_line(&s), "Estimated output: 1281\u{d7}721, 60 fps, 0:05.0");
        s.scale_height = Some(720);
        assert_eq!(estimate_line(&s), "Estimated output: 1278\u{d7}720, 60 fps, 0:05.0");
        // portrait source
        let mut s = sess(1080, 1920, 30.0, 5.0);
        s.scale_height = Some(720);
        assert_eq!(estimate_line(&s), "Estimated output: 404\u{d7}720, 30 fps, 0:05.0");
        // a source without a readable frame rate
        for bad in [0.0, f64::NAN, -5.0] {
            let s = sess(1280, 720, bad, 5.0);
            assert_eq!(estimate_line(&s), "Estimated output: 1280\u{d7}720, ? fps, 0:05.0", "fps {bad}");
        }
        // the estimate follows the FIRST clip even when another one is selected, and sums all clips
        let mut s = sess(1920, 1080, 30.0, 10.0);
        assert_eq!(s.add_clip("b.mp4".into(), info(640, 360, 24.0, 5.0)), Ok(()));
        s.select(1);
        s.scale_height = Some(720);
        assert_eq!(estimate_line(&s), "Estimated output: 1280\u{d7}720, 30 fps, 0:15.0");
    }

    #[test]
    fn upscaling_is_a_target_above_the_first_clips_height() {
        let mut s = sess(1280, 720, 30.0, 10.0);
        assert!(!is_upscaling(&s), "Keep");
        for (h, up) in [(480, false), (720, false), (1080, true), (1440, true), (2160, true)] {
            s.scale_height = Some(h);
            assert_eq!(is_upscaling(&s), up, "{h}");
        }
        // only the first clip counts
        let mut s = sess(1920, 1080, 30.0, 10.0);
        assert_eq!(s.add_clip("b.mp4".into(), info(640, 360, 30.0, 5.0)), Ok(()));
        s.select(1);
        s.scale_height = Some(1080);
        assert!(!is_upscaling(&s));
    }

    #[test]
    fn model_status_reflects_files_on_disk() {
        let d = temp_dir("status");
        let tiny = ModelChoice::TinyEn;
        let base = ModelChoice::BaseEn;
        assert_eq!(model_status(&d, tiny), ModelStatus::Missing, "empty folder");
        assert_eq!(model_present_in(&d, tiny), None);
        assert_eq!(model_status(&d.join("no-such-folder"), tiny), ModelStatus::Missing);
        // too small (a cut-off download under its final name, or a .part file)
        file_of(&d, tiny.file_name(), tiny.bytes() / 10 * 9 - 1);
        assert_eq!(model_status(&d, tiny), ModelStatus::Missing);
        file_of(&d, &format!("{}.part", base.file_name()), base.bytes());
        assert_eq!(model_status(&d, base), ModelStatus::Missing, "a .part file is not the model");
        // one byte too many is not the model either; only the exact pinned size counts
        file_of(&d, tiny.file_name(), tiny.bytes() + 1);
        assert_eq!(model_status(&d, tiny), ModelStatus::Missing);
        file_of(&d, tiny.file_name(), tiny.bytes());
        assert_eq!(model_status(&d, tiny), ModelStatus::Present(tiny.bytes()));
        assert_eq!(model_present_in(&d, tiny), Some(d.join("ggml-tiny.en.bin")));
        // the other model is judged by its own file
        assert_eq!(model_status(&d, base), ModelStatus::Missing);
        file_of(&d, base.file_name(), 147_964_211);
        assert_eq!(model_status(&d, base), ModelStatus::Present(147_964_211));
        // a folder with the model's name is not a model
        let dir_named = temp_dir("status_dirname");
        assert!(std::fs::create_dir_all(dir_named.join(tiny.file_name())).is_ok());
        assert_eq!(model_status(&dir_named, tiny), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&dir_named);
    }

    #[test]
    fn status_text_covers_every_state() {
        let present = ModelStatus::Present(77_704_715);
        assert_eq!(status_text(ModelStatus::Missing, false, None), "Not downloaded");
        assert_eq!(status_text(present, false, None), "Ready (74 MiB)");
        assert_eq!(status_text(ModelStatus::Present(147_964_211), false, None), "Ready (141 MiB)");
        assert_eq!(status_text(ModelStatus::Missing, true, None), "Downloading\u{2026}");
        assert_eq!(status_text(ModelStatus::Missing, true, Some("old")), "Downloading\u{2026}");
        assert_eq!(status_text(ModelStatus::Missing, false, Some("download incomplete")), "Download failed: download incomplete");
        assert_eq!(status_text(present, false, Some("stale")), "Ready (74 MiB)", "a model on disk beats an old error");
    }

    #[test]
    fn subtitles_without_the_model_say_what_to_download() {
        let mut s = sess(1280, 720, 30.0, 10.0);
        assert_eq!(missing_model_message(&s, ModelStatus::Missing), None, "mode Off needs no model");
        s.subtitles_after_export = Some(SubtitleChoice::Sidecar);
        assert_eq!(missing_model_message(&s, ModelStatus::Missing).as_deref(), Some("Download the tiny.en model to make subtitles"));
        assert_eq!(missing_model_message(&s, ModelStatus::Present(80_000_000)), None);
        s.sub_model = ModelChoice::BaseEn;
        assert_eq!(missing_model_message(&s, ModelStatus::Missing).as_deref(), Some("Download the base.en model to make subtitles"));
        for m in [SubtitleChoice::Embed, SubtitleChoice::Burn] {
            s.subtitles_after_export = Some(m);
            assert!(missing_model_message(&s, ModelStatus::Missing).is_some());
        }
    }

    #[test]
    fn page_of_collects_what_the_panels_show() {
        let mut s = sess(1280, 720, 30.0, 10.0);
        s.subtitles_after_export = Some(SubtitleChoice::Embed);
        s.scale_height = Some(1080);
        let p = page_of(&s, ModelStatus::Missing, false, Some("boom"));
        assert_eq!(p.estimate, "Estimated output: 1920\u{d7}1080, 30 fps, 0:10.0");
        assert!(p.upscale && !p.model_present);
        assert_eq!((p.model_status.as_str(), p.warning.as_str()), ("Download failed: boom", "Download the tiny.en model to make subtitles"));
        assert_eq!(p.drafts, OutputDraftView { sub_lang_index: 1, ..view_of(&s) }, "tiny.en is English-only: the row shows English");
        let p = page_of(&s, ModelStatus::Present(77_704_715), false, None);
        assert!(p.model_present);
        assert_eq!((p.model_status.as_str(), p.warning.as_str()), ("Ready (74 MiB)", ""));
        let p = page_of(&s, ModelStatus::Missing, true, None);
        assert_eq!(p.model_status, "Downloading\u{2026}");
        assert_eq!(p.warning, "", "no red hint while the model is on its way");
        // Export's own check does not look at the download: it still refuses a missing model
        assert_eq!(missing_model_message(&s, ModelStatus::Missing).as_deref(), Some("Download the tiny.en model to make subtitles"));
    }

    #[test]
    fn av1_and_opus_drafts() {
        let mut s = sess(1280, 720, 30.0, 5.0);
        let v = view_of(&s);
        apply_output(&mut s, v);
        assert!(s.codec_auto, "an unrelated change is not a codec choice");
        let v = OutputDraftView { codec_index: 2, opus_index: 1, ..view_of(&s) };
        apply_output(&mut s, v);
        assert_eq!((s.codec, s.codec_auto, s.opus), (Codec::Av1, false, true));
        assert_eq!((view_of(&s).codec_index, view_of(&s).opus_index), (2, 1));
    }
}
