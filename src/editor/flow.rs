//! The export flow behind the Editor page's Export button: one video export from a `Snapshot` of the session, then
//! (when subtitles are on) a second pass on the finished file, because the engine only takes subtitles for an export
//! that is not cut or joined (`project::validate`). Pure orchestration: the three things that touch ffmpeg are behind
//! `Steps`, so the order of the stages is tested without running anything.
//!
//! Once the first export has been published, nothing that goes wrong afterwards turns the result into an `Err`: the
//! finished video exists, so a failed or cancelled subtitle step becomes a note and the video is still reported.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::adjust::Adjustments;
use super::export::{self, Exported};
use super::output_ui::{model_name, model_present_in};
use super::probe::{self, MediaInfo};
use super::project::{Clip, EditProject, Output, SubtitleMode};
use super::session::{Session, SubtitleChoice};
use super::subtitles::{self, ModelChoice};
use crate::engine::ffmpeg_args::Encoder;
use crate::settings::Codec;

/// What the worker exports: everything is copied out of the `Session` when Export is pressed (the sliders and
/// pickers stay live, or are locked, on the page; the export must never see a later change).
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub project: EditProject,
    pub subtitles: Option<SubtitleChoice>,
    pub language: String,
    pub model: ModelChoice,
    /// The Videos folder: where the export goes when the folder of the first clip refuses new files.
    pub fallback_dir: Option<PathBuf>,
}

impl Snapshot {
    /// `Err` is the engine's reason the session cannot be exported (`Session::to_project`).
    pub fn of(s: &Session, fallback_dir: Option<PathBuf>) -> Result<Snapshot, String> {
        Ok(Snapshot {
            project: s.to_project()?,
            subtitles: s.subtitles_after_export,
            language: s.sub_language.clone(),
            model: s.sub_model,
            fallback_dir,
        })
    }
}

/// How a flow ended. `video` is the file to show; `leftover_part` a `.part.mp4` that could not be deleted;
/// `notes` are lines for the user ("Kept the version without subtitles: ...").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowResult {
    pub video: PathBuf,
    pub srt: Option<PathBuf>,
    pub leftover_part: Option<PathBuf>,
    pub notes: Vec<String>,
}

/// The three steps that run programs; tests replace them.
pub trait Steps {
    /// `fallback`: the folder to use when the one next to the first clip refuses new files.
    fn export(&self, p: &EditProject, fallback: Option<&Path>, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String>;
    /// Claims a free `.srt` name next to `video` (an empty file) for the transcript.
    fn claim_srt(&self, video: &Path) -> Result<PathBuf, String>;
    fn transcribe(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String>;
    /// `transcribe` that also says how far it is (`0..=1`); steps that cannot tell stay silent.
    #[allow(clippy::too_many_arguments, reason = "`transcribe` plus its progress")]
    fn transcribe_with_progress(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        let _ = progress;
        self.transcribe(video, model, language, use_gpu, srt, cancel)
    }
    fn probe(&self, path: &Path) -> Result<MediaInfo, String>;
    /// The encoder setting these steps export with; `None` for fakes.
    fn encoder_pref(&self) -> Option<crate::settings::EncoderPref> {
        None
    }
}

/// The real steps. `choose_encoder` replaces the hardware probe of the engine (tests pass `software_only`).
pub struct Real {
    choose_encoder: Option<fn(Codec) -> Encoder>,
    pref: crate::settings::EncoderPref,
}

impl Real {
    /// NVENC, then AMF, then software, as the engine picks it.
    pub fn auto() -> Real {
        Real { choose_encoder: None, pref: Default::default() }
    }

    /// `auto` with the encoder the user chose in Settings.
    pub fn with_pref(pref: crate::settings::EncoderPref) -> Real {
        Real { choose_encoder: None, pref }
    }

    /// Software encoders only, no GPU probe.
    pub fn software_only() -> Real {
        Real { choose_encoder: Some(|_| Encoder::Software), pref: Default::default() }
    }
}

impl Steps for Real {
    fn export(&self, p: &EditProject, fallback: Option<&Path>, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
        // `pref` is ignored when `choose_encoder` is set: that is the tests' fixed chooser (software_only), never the user's choice
        match self.choose_encoder {
            Some(choose) => export::export_report_fallback(p, &|c| (choose(c), None), fallback, on_progress, cancel),
            None => export::export_report_fallback(p, &|c| export::pick_encoder_pref(c, self.pref), fallback, on_progress, cancel),
        }
    }

    fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
        claim_srt(video)
    }

    fn transcribe(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
        subtitles::transcribe(video, model, language, use_gpu, srt, cancel)
    }

    fn transcribe_with_progress(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        subtitles::transcribe_with_progress(video, model, language, use_gpu, srt, cancel, progress)
    }

    fn probe(&self, path: &Path) -> Result<MediaInfo, String> {
        probe::probe(path)
    }

    fn encoder_pref(&self) -> Option<crate::settings::EncoderPref> {
        Some(self.pref)
    }
}

/// The stages the page names while the flow runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Exporting,
    Transcribing,
    AddingSubtitles,
}

/// Claims `<video stem>.srt` next to `video` with `create_new` (an empty file), or `<stem>_2.srt`, `<stem>_3.srt`...
/// when the name is taken: the transcriber deletes whatever it finds at its output path, so it must never be handed a
/// name that already belongs to someone (a transcript kept from an earlier export).
pub fn claim_srt(video: &Path) -> Result<PathBuf, String> {
    let dir = video.parent().unwrap_or_else(|| Path::new(""));
    let stem = video.file_stem().map_or_else(|| "subtitles".into(), |s| s.to_string_lossy().into_owned());
    for n in 1u32..10_000 {
        let path = dir.join(if n == 1 { format!("{stem}.srt") } else { format!("{stem}_{n}.srt") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(crate::i18n::trf("cannot create {0}: {1}", &[&path.display(), &e])),
        }
    }
    Err(crate::i18n::trf("no free subtitle name for {0}", &[&video.display()]))
}

/// Deletes `path` when it is still the empty file `claim_srt` made (the transcriber did not get to write it).
pub fn release_srt(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

/// The stage line: `Exporting 42 %` (`fraction` is the export's own 0..1), `Transcribing…`, `Adding subtitles…`.
pub fn stage_text(stage: Stage, fraction: f64) -> String {
    match stage {
        Stage::Exporting => crate::i18n::trf("Exporting {0} %", &[&((fraction.clamp(0.0, 1.0) * 100.0).floor() as u32)]),
        Stage::Transcribing => crate::i18n::tr("Transcribing\u{2026}").into_owned(),
        Stage::AddingSubtitles => crate::i18n::tr("Adding subtitles\u{2026}").into_owned(),
    }
}

/// ISO 639-2 code for the player's track label (`validate` wants exactly three letters); `und` = undetermined.
pub fn iso639_2(code: &str) -> &'static str {
    match code {
        "en" => "eng",
        "vi" => "vie",
        "ja" => "jpn",
        "ko" => "kor",
        "zh" => "zho",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        _ => "und",
    }
}

/// Forwards progress (overall, never going back) and stage text (only when it changes) to the callbacks.
struct Report<'a> {
    progress: &'a mut dyn FnMut(f64),
    stage: &'a mut dyn FnMut(&str),
    text: String,
    at: f64,
}

impl Report<'_> {
    fn stage(&mut self, text: String) {
        if text != self.text {
            (self.stage)(&text);
            self.text = text;
        }
    }

    fn overall(&mut self, p: f64) {
        let p = p.clamp(0.0, 1.0).max(self.at);
        if p != self.at || p == 0.0 {
            self.at = p;
            (self.progress)(p);
        }
    }

    /// One export's own `fraction` mapped onto `lo..hi` of the whole flow.
    fn export(&mut self, stage: Stage, lo: f64, hi: f64, fraction: f64) {
        self.stage(stage_text(stage, fraction));
        self.overall(lo + fraction.clamp(0.0, 1.0) * (hi - lo));
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Runs the export from `snap`. `model_dir`: where the Whisper models live. Reports overall progress `0..=1` and the
/// stage line; `cancel` ends it (the engine deletes its `.part.mp4`). The model is checked before anything runs.
pub fn run_export_flow(
    snap: &Snapshot,
    model_dir: &Path,
    steps: &dyn Steps,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
    stage: &mut dyn FnMut(&str),
) -> Result<FlowResult, String> {
    let model = match snap.subtitles {
        None => None,
        Some(_) => Some(
            model_present_in(model_dir, snap.model)
                .ok_or_else(|| crate::i18n::trf("Download the {0} model first (Output \u{25b8} Subtitles)", &[&model_name(snap.model)]))?,
        ),
    };
    let export_hi = match snap.subtitles {
        None => 1.0,
        Some(SubtitleChoice::Sidecar) => 0.8,
        Some(_) => 0.5,
    };
    let mut report = Report { progress, stage, text: String::new(), at: 0.0 };
    report.export(Stage::Exporting, 0.0, export_hi, 0.0);
    let fallback = snap.fallback_dir.as_deref();
    let first = steps.export(&snap.project, fallback, &mut |f| report.export(Stage::Exporting, 0.0, export_hi, f), cancel)?;
    let mut res = FlowResult { video: first.path.clone(), srt: None, leftover_part: first.leftover_part, notes: first.note.map(str::to_string).into_iter().collect() };
    // the engine only leaves the first clip's folder when that folder refuses new files
    if first.path.parent() != snap.project.clips[0].path.parent() {
        let dir = first.path.parent().map_or_else(String::new, |d| d.display().to_string());
        res.notes.push(crate::i18n::trf("The folder of the original does not accept new files; saved in {0}", &[&dir]));
    }
    let (Some(choice), Some(model)) = (snap.subtitles, model) else {
        return Ok(res);
    };

    if cancel.load(Ordering::SeqCst) {
        res.notes.push(crate::i18n::tr("Cancelled before the subtitles were made; the video was saved without them").into_owned());
        return Ok(res);
    }
    report.stage(stage_text(Stage::Transcribing, 0.0));
    report.overall(export_hi);
    let srt = match steps.claim_srt(&first.path) {
        Ok(p) => p,
        Err(e) => {
            res.notes.push(crate::i18n::trf("Could not make the subtitles: {0}; the video was saved without them", &[&e]));
            return Ok(res);
        }
    };
    // a machine without a usable GPU for whisper gets one more try on the CPU; a cancel is not retried
    let lang = subtitles::effective_language(snap.model, &snap.language);
    // the transcript's share of the bar; the second pass, when there is one, starts at 0.55
    let done = if choice == SubtitleChoice::Sidecar { 1.0 } else { 0.55 };
    let mut moved = |f: f64| report.overall(export_hi + f.clamp(0.0, 1.0) * (done - export_hi));
    let mut made = steps.transcribe_with_progress(&first.path, &model, lang, true, &srt, cancel, &mut moved);
    if made.is_err() && !cancel.load(Ordering::SeqCst) {
        made = steps.transcribe_with_progress(&first.path, &model, lang, false, &srt, cancel, &mut moved);
    }
    if let Err(e) = made {
        let why = if cancel.load(Ordering::SeqCst) { crate::i18n::tr("Cancelled while making the subtitles").into_owned() } else { crate::i18n::trf("Could not make the subtitles: {0}", &[&e]) };
        res.notes.push(crate::i18n::trf("{0}; the video was saved without them", &[&why]));
        release_srt(&srt);
        return Ok(res);
    }
    res.srt = Some(srt.clone());
    let mode = match choice {
        SubtitleChoice::Sidecar => {
            report.overall(1.0);
            return Ok(res);
        }
        SubtitleChoice::Embed => SubtitleMode::Embed { path: srt.clone(), language: iso639_2(&snap.language).into() },
        SubtitleChoice::Burn => SubtitleMode::Burn(srt.clone()),
    };

    // second pass: the finished video alone, whole clip, with the subtitles
    let lost = |res: &mut FlowResult, why: String| {
        res.notes.push(crate::i18n::trf("{0}; the video without subtitles was saved, the subtitles are in {1}", &[&why, &file_name(&srt)]));
    };
    let info = match steps.probe(&first.path) {
        Ok(i) => i,
        Err(e) => {
            lost(&mut res, crate::i18n::trf("Could not add the subtitles: {0}", &[&e]));
            return Ok(res);
        }
    };
    let second = EditProject {
        clips: vec![Clip { path: first.path.clone(), info, segments: Vec::new() }],
        adjust: Adjustments::default(),
        output: Output {
            fps: None,
            smooth_fps: false,
            scale: None,
            codec: snap.project.output.codec,
            codec_auto: snap.project.output.codec_auto,
            opus: snap.project.output.opus,
            quality: snap.project.output.quality,
            subtitles: mode,
        },
    };
    report.stage(stage_text(Stage::AddingSubtitles, 0.0));
    match steps.export(&second, fallback, &mut |f| report.overall(0.55 + f.clamp(0.0, 1.0) * 0.45), cancel) {
        Ok(done) => {
            res.notes.push(crate::i18n::trf("Kept the version without subtitles: {0}", &[&file_name(&res.video)]));
            res.video = done.path;
            res.leftover_part = res.leftover_part.or(done.leftover_part);
        }
        Err(e) if cancel.load(Ordering::SeqCst) => lost(&mut res, crate::i18n::trf("Cancelled while adding the subtitles ({0})", &[&e])),
        Err(e) => lost(&mut res, crate::i18n::trf("Could not add the subtitles: {0}", &[&e])),
    }
    Ok(res)
}

/// Sets every cancel flag.
pub fn cancel_all(cancels: &[&AtomicBool]) {
    for c in cancels {
        c.store(true, Ordering::SeqCst);
    }
}

/// Closing the app: sets every cancel flag, then waits until `busy` says the work has stopped, at most `limit`
/// (polling every `poll`). True when it stopped in time.
pub fn cancel_and_wait(cancels: &[&AtomicBool], busy: &dyn Fn() -> bool, limit: Duration, poll: Duration) -> bool {
    cancel_all(cancels);
    wait_until_idle(busy, limit, poll)
}

/// Waits until `busy` is false, at most `limit` (polling every `poll`). True when it stopped in time.
pub fn wait_until_idle(busy: &dyn Fn() -> bool, limit: Duration, poll: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while busy() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Quality;
    use std::cell::RefCell;
    use std::sync::atomic::AtomicUsize;

    fn info() -> MediaInfo {
        MediaInfo {
            duration_s: 10.0,
            width: 1280,
            height: 720,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }

    fn session() -> Session {
        Session::open(PathBuf::from("D:/v/a.mp4"), info()).unwrap_or_else(|e| panic!("{e}"))
    }

    /// A model folder holding a file big enough to count as `choice` (zero filled; nothing reads it).
    fn model_dir(tag: &str, choice: ModelChoice) -> PathBuf {
        let d = std::env::temp_dir().join(format!("flow_unit_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        let f = std::fs::File::create(d.join(choice.file_name())).unwrap_or_else(|e| panic!("{e}"));
        f.set_len(choice.bytes()).unwrap_or_else(|e| panic!("{e}"));
        d
    }

    fn empty_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("flow_unit_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        d
    }

    /// Steps that only write down what they were asked, in order.
    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        projects: RefCell<Vec<EditProject>>,
        /// result of the n-th transcribe call
        transcribe: RefCell<Vec<Result<(), String>>>,
        fail_second_export: bool,
        cancel_during_transcribe: bool,
        /// the `.srt` name `claim_srt` hands out (default: `<video stem>.srt`)
        srt_name: Option<&'static str>,
        /// the folder the first export lands in (default `D:/v`)
        export_dir: Option<&'static str>,
        fallbacks: RefCell<Vec<Option<PathBuf>>>,
    }

    impl Steps for Fake {
        fn export(&self, p: &EditProject, fallback: Option<&Path>, on_progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<Exported, String> {
            self.fallbacks.borrow_mut().push(fallback.map(Path::to_path_buf));
            let n = self.projects.borrow().len();
            self.projects.borrow_mut().push(p.clone());
            self.log.borrow_mut().push(format!("export {}", p.clips[0].path.display()));
            if n == 1 && self.fail_second_export {
                if cancel.load(Ordering::SeqCst) {
                    return Err("export cancelled".into());
                }
                return Err("ffmpeg exited with 1".into());
            }
            for f in [0.0, 0.25, 0.5, 0.999, 1.0] {
                on_progress(f);
            }
            let dir = self.export_dir.unwrap_or("D:/v");
            let name = if n == 0 { format!("{dir}/a_edited.mp4") } else { format!("{dir}/a_edited_edited.mp4") };
            Ok(Exported { path: PathBuf::from(name), leftover_part: None, note: None })
        }

        fn transcribe(&self, video: &Path, model: &Path, language: &str, use_gpu: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
            self.log.borrow_mut().push(format!("transcribe {} {} {language} gpu={use_gpu} -> {}", video.display(), model.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), srt.display()));
            if self.cancel_during_transcribe {
                cancel.store(true, Ordering::SeqCst);
                return Err("transcription cancelled".into());
            }
            let mut q = self.transcribe.borrow_mut();
            if q.is_empty() { Ok(()) } else { q.remove(0) }
        }

        fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
            Ok(match self.srt_name {
                Some(n) => video.with_file_name(n),
                None => video.with_extension("srt"),
            })
        }

        fn probe(&self, path: &Path) -> Result<MediaInfo, String> {
            self.log.borrow_mut().push(format!("probe {}", path.display()));
            Ok(info())
        }
    }

    fn run(s: &Session, dir: &Path, fake: &Fake, cancel: &AtomicBool) -> (Result<FlowResult, String>, Vec<f64>, Vec<String>) {
        let snap = Snapshot::of(s, None).unwrap_or_else(|e| panic!("{e}"));
        let (mut progress, mut stages) = (Vec::new(), Vec::new());
        let r = run_export_flow(&snap, dir, fake, cancel, &mut |p| progress.push(p), &mut |t| stages.push(t.to_string()));
        (r, progress, stages)
    }

    #[test]
    fn without_subtitles_the_flow_is_one_export() {
        let fake = Fake::default();
        let (r, progress, stages) = run(&session(), &empty_dir("plain"), &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r, FlowResult { video: "D:/v/a_edited.mp4".into(), srt: None, leftover_part: None, notes: vec![] });
        assert_eq!(*fake.log.borrow(), ["export D:/v/a.mp4"]);
        assert_eq!(progress.last(), Some(&1.0));
        assert_eq!(stages, ["Exporting 0 %", "Exporting 25 %", "Exporting 50 %", "Exporting 99 %", "Exporting 100 %"]);
    }

    #[test]
    fn subtitles_run_on_the_finished_export() {
        let dir = model_dir("order", ModelChoice::TinyEn);
        for (choice, second_pass) in [(SubtitleChoice::Embed, true), (SubtitleChoice::Burn, true), (SubtitleChoice::Sidecar, false)] {
            let mut s = session();
            s.subtitles_after_export = Some(choice);
            s.sub_language = "vi".into();
            let fake = Fake::default();
            let (r, progress, stages) = run(&s, &dir, &fake, &AtomicBool::new(false));
            let r = r.unwrap_or_else(|e| panic!("{choice:?}: {e}"));
            let log = fake.log.borrow().clone();
            let srt = format!("D:/v/a_edited.srt").replace('/', std::path::MAIN_SEPARATOR_STR);
            // the transcript is made from the FINISHED export (a_edited.mp4), never from the source, and after the export
            assert_eq!(log[0], "export D:/v/a.mp4", "{choice:?}");
            assert!(log[1].starts_with("transcribe D:/v/a_edited.mp4 ggml-tiny.en.bin en gpu=true -> "), "{choice:?}: {}", log[1]);
            assert!(log[1].ends_with("a_edited.srt"), "{}", log[1]);
            assert_eq!(r.srt.as_ref().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())), Some(Some("a_edited.srt".to_string())), "{srt}");
            assert!(progress.windows(2).all(|w| w[0] <= w[1]), "progress went back: {progress:?}");
            assert_eq!(progress.last(), Some(&1.0));
            if second_pass {
                assert_eq!(log.len(), 4, "{choice:?}: {log:?}");
                assert_eq!(log[2], "probe D:/v/a_edited.mp4");
                // the second pass starts from the finished video alone, whole clip, no other edit
                assert_eq!(log[3], "export D:/v/a_edited.mp4");
                let p = &fake.projects.borrow()[1];
                assert_eq!((p.clips.len(), p.clips[0].segments.len(), p.adjust.clone()), (1, 0, Adjustments::default()));
                assert!(p.output.fps.is_none() && p.output.scale.is_none());
                let want = match choice {
                    SubtitleChoice::Embed => SubtitleMode::Embed { path: r.srt.clone().unwrap_or_default(), language: "vie".into() },
                    _ => SubtitleMode::Burn(r.srt.clone().unwrap_or_default()),
                };
                assert_eq!(p.output.subtitles, want);
                assert_eq!(r.video, PathBuf::from("D:/v/a_edited_edited.mp4"));
                assert_eq!(r.notes, ["Kept the version without subtitles: a_edited.mp4"]);
                assert_eq!(stages.last().map(String::as_str), Some("Adding subtitles\u{2026}"));
            } else {
                assert_eq!(log.len(), 2, "sidecar: export, transcribe, nothing more: {log:?}");
                assert_eq!(r.video, PathBuf::from("D:/v/a_edited.mp4"));
                assert!(r.notes.is_empty());
                assert_eq!(stages.last().map(String::as_str), Some("Transcribing\u{2026}"));
            }
            // the first export itself carries no subtitles (the engine rejects them on a cut project)
            assert_eq!(fake.projects.borrow()[0].output.subtitles, SubtitleMode::None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_model_fails_before_any_export() {
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Sidecar);
        let fake = Fake::default();
        let (r, progress, stages) = run(&s, &empty_dir("nomodel"), &fake, &AtomicBool::new(false));
        assert_eq!(r, Err("Download the base.en model first (Output \u{25b8} Subtitles)".replace("base.en", "tiny.en")));
        assert!(fake.log.borrow().is_empty(), "something ran: {:?}", fake.log.borrow());
        assert!(progress.is_empty() && stages.is_empty());
        // a model that is only the other one does not count
        s.sub_model = ModelChoice::BaseEn;
        let dir = model_dir("othermodel", ModelChoice::TinyEn);
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        assert!(r.err().is_some_and(|e| e.contains("base.en")));
        assert!(fake.log.borrow().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcribing_retries_once_without_the_gpu_and_a_failure_keeps_the_video() {
        let dir = model_dir("retry", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Sidecar);
        // GPU fails, CPU works
        let fake = Fake { transcribe: RefCell::new(vec![Err("no GPU".into())]), ..Fake::default() };
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert!(r.srt.is_some() && r.notes.is_empty());
        let log = fake.log.borrow().clone();
        assert_eq!(log.len(), 3);
        assert!(log[1].contains("gpu=true") && log[2].contains("gpu=false"), "{log:?}");
        // both fail: the finished video is still the result, with the reason
        let fake = Fake { transcribe: RefCell::new(vec![Err("no GPU".into()), Err("whisper crashed".into())]), ..Fake::default() };
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((r.video.clone(), r.srt.clone()), (PathBuf::from("D:/v/a_edited.mp4"), None));
        assert_eq!(r.notes, ["Could not make the subtitles: whisper crashed; the video was saved without them"]);
        assert_eq!(fake.log.borrow().len(), 3, "exactly one retry");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancel_is_never_retried_and_never_discards_the_finished_video() {
        let dir = model_dir("cancel", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Embed);
        // cancelled while transcribing: one attempt, no second pass, the first video is reported
        let fake = Fake { cancel_during_transcribe: true, ..Fake::default() };
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fake.log.borrow().len(), 2, "{:?}", fake.log.borrow());
        assert_eq!((r.video, r.srt), (PathBuf::from("D:/v/a_edited.mp4"), None));
        assert_eq!(r.notes, ["Cancelled while making the subtitles; the video was saved without them"]);
        // already cancelled when the export has finished: nothing more is started
        let fake = Fake::default();
        let cancel = AtomicBool::new(true);
        let (r, ..) = run(&s, &dir, &fake, &cancel);
        assert_eq!(fake.log.borrow().len(), 1);
        assert!(r.is_ok_and(|r| r.notes.len() == 1 && r.srt.is_none()));
        // the second pass fails or is cancelled: the first video and the transcript are kept and named
        let fake = Fake { fail_second_export: true, ..Fake::default() };
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.video, PathBuf::from("D:/v/a_edited.mp4"));
        assert!(r.srt.is_some());
        assert_eq!(r.notes, ["Could not add the subtitles: ffmpeg exited with 1; the video without subtitles was saved, the subtitles are in a_edited.srt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_first_export_is_the_flows_error() {
        struct Failing;
        impl Steps for Failing {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
                Err("ffmpeg exited with 1: boom".into())
            }
            fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
                panic!("nothing may follow a failed export")
            }
            fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
                Ok(video.with_extension("srt"))
            }

            fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
                panic!("nothing may follow a failed export")
            }
        }
        let dir = model_dir("failing", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Burn);
        let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
        let r = run_export_flow(&snap, &dir, &Failing, &AtomicBool::new(false), &mut |_| {}, &mut |_| {});
        assert_eq!(r, Err("ffmpeg exited with 1: boom".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_encoder_fallback_note_reaches_the_flow_result() {
        struct Noted(Option<&'static str>);
        impl Steps for Noted {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
                Ok(Exported { path: "D:/v/o.mp4".into(), leftover_part: None, note: self.0 })
            }
            fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
                Ok(())
            }
            fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
                Ok(video.with_extension("srt"))
            }
            fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
                Ok(info())
            }
        }
        let dir = model_dir("encnote", ModelChoice::TinyEn);
        let snap = Snapshot::of(&session(), None).unwrap_or_else(|e| panic!("{e}"));
        let run = |n| run_export_flow(&snap, &dir, &Noted(n), &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).map(|r| r.notes);
        assert_eq!(run(Some(crate::engine::ENCODER_FALLBACK)), Ok(vec![crate::engine::ENCODER_FALLBACK.to_string()]));
        assert_eq!(run(None), Ok(vec![]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftover_part_files_are_reported_from_either_export() {
        struct Leftover(AtomicUsize);
        impl Steps for Leftover {
            fn export(&self, _: &EditProject, _: Option<&Path>, _: &mut dyn FnMut(f64), _: &AtomicBool) -> Result<Exported, String> {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Exported { path: format!("D:/v/o{n}.mp4").into(), leftover_part: (n == 1).then(|| PathBuf::from("D:/v/o1.part.mp4")), note: None })
            }
            fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, _: &Path, _: &AtomicBool) -> Result<(), String> {
                Ok(())
            }
            fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
                Ok(video.with_extension("srt"))
            }

            fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
                Ok(info())
            }
        }
        let dir = model_dir("leftover", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Embed);
        let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
        let r = run_export_flow(&snap, &dir, &Leftover(AtomicUsize::new(0)), &AtomicBool::new(false), &mut |_| {}, &mut |_| {});
        assert_eq!(r.map(|r| r.leftover_part), Ok(Some(PathBuf::from("D:/v/o1.part.mp4"))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_snapshot_is_a_copy_and_an_unexportable_session_has_none() {
        let mut s = session();
        s.adjust.brightness = 20;
        s.subtitles_after_export = Some(SubtitleChoice::Burn);
        s.sub_language = "ja".into();
        s.sub_model = ModelChoice::BaseEn;
        s.quality = Quality::High;
        let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
        // the page's sliders and pickers move on after Export was pressed
        s.adjust.brightness = -50;
        s.subtitles_after_export = None;
        s.sub_language = "de".into();
        s.sub_model = ModelChoice::TinyEn;
        s.quality = Quality::Small;
        assert_eq!(snap.project.adjust.brightness, 20);
        assert_eq!((snap.subtitles, snap.language.as_str(), snap.model, snap.project.output.quality), (Some(SubtitleChoice::Burn), "ja", ModelChoice::BaseEn, Quality::High));
        // the engine's refusal comes out as the text
        s.fps = Some(0);
        assert!(Snapshot::of(&s, None).err().is_some_and(|e| e.contains("fps")));
    }

    #[test]
    fn overall_progress_never_goes_back_and_a_stage_line_repeats_only_when_it_changes() {
        let (mut seen, mut texts) = (Vec::new(), Vec::new());
        {
            let mut r = Report { progress: &mut |p| seen.push(p), stage: &mut |t| texts.push(t.to_string()), text: String::new(), at: 0.0 };
            for f in [0.5, 0.2, 0.5, 0.9, 0.1] {
                r.export(Stage::Exporting, 0.0, 1.0, f);
            }
        }
        assert_eq!(seen, [0.5, 0.9], "a lower or equal value is not reported");
        assert_eq!(texts, ["Exporting 50 %", "Exporting 20 %", "Exporting 50 %", "Exporting 90 %", "Exporting 10 %"], "every change of text is");
    }

    #[test]
    fn claim_srt_never_takes_a_name_that_exists() {
        let d = empty_dir("claim");
        let video = d.join("a_edited.mp4");
        // an earlier export's transcript (its video was deleted, the transcript was kept)
        assert!(std::fs::write(d.join("a_edited.srt"), b"old transcript").is_ok());
        let second = claim_srt(&video).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(second, d.join("a_edited_2.srt"));
        assert_eq!(std::fs::read(d.join("a_edited.srt")).unwrap_or_default(), b"old transcript", "the old transcript was touched");
        assert_eq!(std::fs::metadata(&second).map(|m| m.len()).ok(), Some(0), "the claim is an empty file");
        let third = claim_srt(&video).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(third, d.join("a_edited_3.srt"), "a claimed name is taken even before anything is written to it");
        // releasing removes an untouched claim and nothing that has content
        release_srt(&third);
        assert!(!third.exists());
        assert!(std::fs::write(&second, b"new").is_ok());
        release_srt(&second);
        release_srt(&d.join("a_edited.srt"));
        assert!(second.exists() && d.join("a_edited.srt").exists());
        // a folder that is not there is an error, not a panic
        assert!(claim_srt(&d.join("gone").join("a.mp4")).err().is_some_and(|e| e.starts_with("cannot create ")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_flow_transcribes_into_the_name_it_claimed() {
        let dir = model_dir("claimed", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Embed);
        let fake = Fake { srt_name: Some("a_edited_2.srt"), ..Fake::default() };
        let (r, ..) = run(&s, &dir, &fake, &AtomicBool::new(false));
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        let log = fake.log.borrow().clone();
        assert!(log[1].ends_with("a_edited_2.srt"), "{}", log[1]);
        assert_eq!(r.srt, Some(PathBuf::from("D:/v/a_edited_2.srt")));
        // and the second pass embeds that transcript, not the default name
        assert_eq!(fake.projects.borrow()[1].output.subtitles, SubtitleMode::Embed { path: "D:/v/a_edited_2.srt".into(), language: "und".into() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Steps whose claim is the real one (files in a real folder); everything else is the fake.
    struct RealClaim(Fake);

    impl Steps for RealClaim {
        fn export(&self, p: &EditProject, f: Option<&Path>, on: &mut dyn FnMut(f64), c: &AtomicBool) -> Result<Exported, String> {
            self.0.export(p, f, on, c)
        }
        fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
            claim_srt(video)
        }
        fn transcribe(&self, v: &Path, m: &Path, l: &str, g: bool, o: &Path, c: &AtomicBool) -> Result<(), String> {
            self.0.transcribe(v, m, l, g, o, c)
        }
        fn probe(&self, p: &Path) -> Result<MediaInfo, String> {
            self.0.probe(p)
        }
    }

    /// The fake with an engine that says how far it is.
    struct Halfway(Fake);

    impl Steps for Halfway {
        fn export(&self, p: &EditProject, f: Option<&Path>, on: &mut dyn FnMut(f64), c: &AtomicBool) -> Result<Exported, String> {
            self.0.export(p, f, on, c)
        }
        fn claim_srt(&self, video: &Path) -> Result<PathBuf, String> {
            self.0.claim_srt(video)
        }
        fn transcribe(&self, v: &Path, m: &Path, l: &str, g: bool, o: &Path, c: &AtomicBool) -> Result<(), String> {
            self.0.transcribe(v, m, l, g, o, c)
        }
        fn transcribe_with_progress(&self, v: &Path, m: &Path, l: &str, g: bool, o: &Path, c: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
            progress(0.5);
            self.transcribe(v, m, l, g, o, c)
        }
        fn probe(&self, p: &Path) -> Result<MediaInfo, String> {
            self.0.probe(p)
        }
    }

    #[test]
    fn transcription_progress_moves_the_bar_inside_its_share() {
        let dir = model_dir("halfway", ModelChoice::TinyEn);
        for (choice, want) in [(SubtitleChoice::Sidecar, 0.9), (SubtitleChoice::Embed, 0.525)] {
            let mut s = session();
            s.subtitles_after_export = Some(choice);
            let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
            let mut seen = Vec::new();
            run_export_flow(&snap, &dir, &Halfway(Fake::default()), &AtomicBool::new(false), &mut |p| seen.push(p), &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
            assert!(seen.iter().any(|p: &f64| (p - want).abs() < 1e-9), "{choice:?}: {seen:?}");
            assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_transcript_releases_its_own_empty_claim_and_nothing_else() {
        let work = empty_dir("release");
        let dir = model_dir("release_models", ModelChoice::TinyEn);
        let mut s = session();
        s.subtitles_after_export = Some(SubtitleChoice::Sidecar);
        assert!(std::fs::write(work.join("a_edited.srt"), b"keep me").is_ok());
        // the fake "exports" into `work`, so the real claim lands next to an old transcript there
        let work_str: &'static str = Box::leak(work.to_string_lossy().replace('\\', "/").into_boxed_str());
        let fake = Fake { export_dir: Some(work_str), transcribe: RefCell::new(vec![Err("no GPU".into()), Err("crashed".into())]), ..Fake::default() };
        let snap = Snapshot::of(&s, None).unwrap_or_else(|e| panic!("{e}"));
        let r = run_export_flow(&snap, &dir, &RealClaim(fake), &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
        assert!(r.srt.is_none() && r.notes.iter().any(|n| n.contains("crashed")), "{:?}", r.notes);
        let mut left: Vec<String> = std::fs::read_dir(&work).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        left.sort();
        assert_eq!(left, ["a_edited.srt"], "the failed run left its empty claim, or touched the old transcript");
        assert_eq!(std::fs::read(work.join("a_edited.srt")).unwrap_or_default(), b"keep me");
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_export_that_left_the_originals_folder_says_so_and_the_fallback_reaches_the_engine() {
        let mut s = session(); // the clip is D:/v/a.mp4
        s.adjust.brightness = 10;
        let snap = Snapshot::of(&s, Some(PathBuf::from("E:/Videos"))).unwrap_or_else(|e| panic!("{e}"));
        let fake = Fake { export_dir: Some("E:/Videos"), ..Fake::default() };
        let r = run_export_flow(&snap, Path::new("none"), &fake, &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(*fake.fallbacks.borrow(), [Some(PathBuf::from("E:/Videos"))], "the Videos folder is handed to the engine");
        assert_eq!(r.video, PathBuf::from("E:/Videos/a_edited.mp4"));
        assert_eq!(r.notes, ["The folder of the original does not accept new files; saved in E:/Videos"]);
        // next to the original: no note
        let fake = Fake::default();
        let r = run_export_flow(&snap, Path::new("none"), &fake, &AtomicBool::new(false), &mut |_| {}, &mut |_| {}).unwrap_or_else(|e| panic!("{e}"));
        assert!(r.notes.iter().all(|n| !n.contains("does not accept")), "{:?}", r.notes);
    }

    #[test]
    fn progress_and_stage_text_formats() {
        assert_eq!(stage_text(Stage::Exporting, 0.0), "Exporting 0 %");
        assert_eq!(stage_text(Stage::Exporting, 0.426), "Exporting 42 %");
        assert_eq!(stage_text(Stage::Exporting, 0.999), "Exporting 99 %");
        assert_eq!(stage_text(Stage::Exporting, 1.0), "Exporting 100 %");
        assert_eq!(stage_text(Stage::Exporting, 7.0), "Exporting 100 %");
        assert_eq!(stage_text(Stage::Exporting, -1.0), "Exporting 0 %");
        assert_eq!(stage_text(Stage::Exporting, f64::NAN), "Exporting 0 %");
        assert_eq!(stage_text(Stage::Transcribing, 0.5), "Transcribing\u{2026}");
        assert_eq!(stage_text(Stage::AddingSubtitles, 0.5), "Adding subtitles\u{2026}");
    }

    #[test]
    fn every_language_row_has_a_three_letter_track_code() {
        for l in super::super::output_ui::LANGUAGES {
            let c = iso639_2(l);
            assert!(c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()), "{l} -> {c}");
        }
        assert_eq!([iso639_2("en"), iso639_2("zh"), iso639_2("auto"), iso639_2("xx")], ["eng", "zho", "und", "und"]);
    }

    #[test]
    fn close_cancels_export() {
        // the work stops after a few polls: the flags are set at once and the wait ends early
        let (a, b) = (AtomicBool::new(false), AtomicBool::new(false));
        let polls = AtomicUsize::new(0);
        let busy = || {
            assert!(a.load(Ordering::SeqCst) && b.load(Ordering::SeqCst), "the flags must be set before the wait starts");
            polls.fetch_add(1, Ordering::SeqCst) < 3
        };
        assert!(cancel_and_wait(&[&a, &b], &busy, Duration::from_secs(5), Duration::from_millis(1)));
        assert_eq!(polls.load(Ordering::SeqCst), 4);
        // nothing running: returns at once, flags set (harmless)
        let c = AtomicBool::new(false);
        assert!(cancel_and_wait(&[&c], &|| false, Duration::from_secs(5), Duration::from_millis(1)));
        assert!(c.load(Ordering::SeqCst));
    }

    #[test]
    fn close_waits_a_bounded_time_for_work_that_does_not_stop() {
        // run on a thread, so a helper that waits forever fails the test instead of hanging it
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let started = Instant::now();
            let stopped = cancel_and_wait(&[&AtomicBool::new(false)], &|| true, Duration::from_millis(150), Duration::from_millis(10));
            let _ = tx.send((stopped, started.elapsed()));
        });
        let (stopped, took) = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| panic!("cancel_and_wait never returned"));
        assert!(!stopped);
        assert!(took >= Duration::from_millis(150) && took < Duration::from_secs(2), "{took:?}");
    }
}
