//! The real work of the steps: trim, transcript sidecar and the one encode. The recording is only read; temporary ASS
//! files and fonts live in a folder per job that is removed afterwards.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::Arc;

use super::fonts::{fonts_dir, scripts_of, Script};
use super::narrate;
use super::runner::{Exec, Run};
use super::shrink::{self, Budget};
use super::title::{ass, encode_args, intro_lines, output_size, parse_srt, shift_srt, AssStyle, Encode, INTRO_S};
use super::{trim, Captions, Job, TitleOpts, Voice};
use crate::editor::export::export_new;
use crate::editor::flow::claim_srt;
use crate::editor::probe::{probe_lenient, MediaInfo};
use crate::engine::ffmpeg::software_encoder;
use crate::i18n::{tr, trf};
use crate::settings::Codec;
use crate::transcript::{self, Outcome};

pub struct Steps {
    deps: Arc<dyn transcript::Deps>,
    /// Where outputs go when the recording's folder refuses new files.
    fallback: Option<PathBuf>,
}

/// A job's own temporary folder, removed with everything in it.
struct JobDir(PathBuf);

impl JobDir {
    fn new() -> Result<JobDir, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let name = format!("recorder-workflow-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst));
            let dir = std::env::temp_dir().join(name);
            // never adopt a folder that is already there
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(JobDir(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(trf("cannot create {0}: {1}", &[&dir.display(), &e])),
            }
        }
    }

    fn write(&self, name: &str, text: &str) -> Result<PathBuf, String> {
        let p = self.0.join(name);
        std::fs::write(&p, text).map_err(|e| trf("cannot create {0}: {1}", &[&p.display(), &e]))?;
        Ok(p)
    }
}

impl Drop for JobDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Steps {
    pub fn new(deps: Arc<dyn transcript::Deps>, fallback: Option<PathBuf>) -> Self {
        Steps { deps, fallback }
    }

    fn transcribe(&self, mut run: Run, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<Run, String> {
        let existing = run.media.with_extension("srt");
        // an empty file is a name another job has claimed, not a transcript
        if std::fs::metadata(&existing).is_ok_and(|m| m.len() > 0) {
            run.srt = Some(existing);
            return Ok(run);
        }
        let skipped = if self.deps.probe(&run.media)?.acodec.is_none() {
            tr("No transcript: the recording has no audio")
        } else if self.deps.model().is_none() {
            tr("No transcript: the model is not downloaded")
        } else {
            match transcript::transcribe_sidecar_with_progress(&*self.deps, &run.media, cancel, progress) {
                Outcome::Saved(name) => {
                    run.srt = Some(run.media.with_file_name(name));
                    return Ok(run);
                }
                Outcome::Skipped => tr("No transcript: the recording is too short"),
                Outcome::Failed => return Err(tr("Transcript failed").into_owned()),
                Outcome::Cancelled => return Err("cancelled".into()),
            }
        };
        run.notes.push(skipped.into_owned());
        Ok(run)
    }

    fn encode(
        &self,
        mut run: Run,
        limit_mb: Option<u32>,
        title: Option<TitleOpts>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f64),
    ) -> Result<Run, String> {
        let info = self.deps.probe(&run.media)?;
        let srt = run.srt.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let cues = parse_srt(&srt);
        let captions = title.map_or(Captions::Off, |t| t.captions);
        let burned = captions == Captions::Burned && !cues.is_empty();
        let selectable = captions == Captions::Selectable && !cues.is_empty();
        let card = if title.is_some_and(|t| t.intro) { intro_lines(&run.meta).join("\n") } else { String::new() };
        let extra_s = if card.is_empty() { 0.0 } else { INTRO_S };
        let changes = burned || selectable || !card.is_empty();
        let budget = match limit_mb {
            // a re-encode can grow a file that fits, so it gets a rate too (`budget` gives none without extra length)
            Some(mb) => shrink::budget(&info, if changes { extra_s.max(0.001) } else { 0.0 }, mb)?,
            None => None,
        };
        if !changes && budget.is_none() {
            let note = if limit_mb.is_some() { tr("Already under the limit") } else { tr("Nothing to add to the video") };
            run.notes.push(note.into_owned());
            return Ok(run);
        }

        let job = JobDir::new()?;
        let language = transcript::choice().1;
        let size = output_size(&info, budget);
        let mut texts: Vec<&str> = vec![&card];
        if burned {
            texts.extend(cues.iter().map(|c| c.2.as_str()));
        }
        let fonts_path = job.0.join("fonts");
        let fonts = if burned || !card.is_empty() {
            // Latin always: digits and punctuation take it, and the Thai font has none
            let mut needed = vec![Script::Latin];
            for (_, script) in texts.iter().flat_map(|t| scripts_of(t, &language)) {
                if !needed.contains(&script) {
                    needed.push(script);
                }
            }
            fonts_dir(&needed, &fonts_path)?
        } else {
            Vec::new()
        };
        let intro_ass = (!card.is_empty())
            .then(|| job.write("intro.ass", &ass(size, &[(0.0, INTRO_S, card.clone())], &fonts, &language, AssStyle::Intro)))
            .transpose()?;
        let caption_ass = burned
            .then(|| job.write("captions.ass", &ass(size, &cues, &fonts, &language, AssStyle::Caption)))
            .transpose()?;
        let soft_srt = selectable.then(|| job.write("soft.srt", &shift_srt(&srt, extra_s))).transpose()?;
        let encoder = software_encoder(Codec::H264)?;

        let encode = |budget: Option<Budget>, progress: &mut dyn FnMut(f64)| {
            let args = |part: &Path| {
                let e = Encode {
                    source: &run.media,
                    info: &info,
                    budget,
                    intro_ass: intro_ass.as_deref(),
                    caption_ass: caption_ass.as_deref(),
                    soft_srt: soft_srt.as_deref(),
                    fonts_dir: &fonts_path,
                    encoder,
                };
                encode_args(&e, part)
            };
            export_new(&run.media, "shared", self.fallback.as_deref(), info.duration_s + extra_s, &args, progress, cancel)
        };
        let out = encode(budget, progress)?;
        let out = match (limit_mb, budget) {
            (Some(mb), Some(b)) => within_limit(out, mb, b, |b| encode(Some(b), progress))?,
            _ => out,
        };

        if !cues.is_empty() {
            save_sidecar(&mut run, &out, &shift_srt(&srt, extra_s));
        }
        run.media = out;
        Ok(run)
    }

    fn narrate(
        &self,
        mut run: Run,
        voice: Voice,
        command: &str,
        limit_mb: Option<u32>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f64),
    ) -> Result<Run, String> {
        let text = run.meta.note.trim().to_string();
        if text.is_empty() {
            run.notes.push(tr("No narration: there is no note").into_owned());
            return Ok(run);
        }
        let language = narrate::language_of(&text, &transcript::choice().1);
        let job = JobDir::new()?;
        let wav = job.0.join("narration.wav");
        narrate::speak(voice, command, &text, &language, &wav, cancel)?;
        let spoken = job.0.join("narration.m4a");
        narrate::to_aac(&wav, &spoken, cancel)?;
        let total_s = self.deps.probe(&run.media)?.duration_s.max(probe_lenient(&spoken)?.duration_s);
        let args = |part: &Path| narrate::mux_args(&run.media, &spoken, part);
        let out = export_new(&run.media, "narrated", self.fallback.as_deref(), total_s, &args, progress, cancel)?;
        if let Some(mb) = limit_mb {
            if std::fs::metadata(&out).is_ok_and(|m| m.len() > u64::from(mb) * 1_000_000) {
                run.notes.push(trf("The narrated copy is larger than {0} MB", &[&mb]));
            }
        }
        if let Some(srt) = run.srt.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).filter(|s| !s.is_empty()) {
            save_sidecar(&mut run, &out, &srt);
        }
        run.media = out;
        Ok(run)
    }
}

/// Gives the new output its own `.srt`; a failure leaves a note on the card, not a failed step.
fn save_sidecar(run: &mut Run, out: &Path, srt: &str) {
    let saved = claim_srt(out).and_then(|p| {
        std::fs::write(&p, srt).map_err(|e| e.to_string())?;
        Ok(p)
    });
    match saved {
        Ok(p) => run.srt = Some(p),
        Err(e) => {
            run.srt = None;
            run.notes.push(trf("Could not save the subtitle file: {0}", &[&e]));
        }
    }
}

/// `out` when it is within `limit_mb`. Otherwise it is deleted and `again` encodes once more at a lower rate; a second
/// miss deletes that file too and fails.
fn within_limit(
    out: PathBuf,
    limit_mb: u32,
    mut budget: Budget,
    mut again: impl FnMut(Budget) -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    let limit = u64::from(limit_mb) * 1_000_000;
    let size_of = |p: &Path| std::fs::metadata(p).map(|m| m.len()).map_err(|e| e.to_string());
    let actual = size_of(&out)?;
    if actual <= limit {
        return Ok(out);
    }
    let _ = std::fs::remove_file(&out);
    budget.video_bps = (budget.video_bps as f64 * limit as f64 / actual as f64 * 0.95) as u64;
    let out = again(budget)?;
    let actual = size_of(&out)?;
    if actual <= limit {
        return Ok(out);
    }
    let _ = std::fs::remove_file(&out);
    let mb = format!("{:.1}", actual as f64 / 1_000_000.0);
    Err(trf("Cannot fit in {0} MB: the result is {1} MB", &[&limit_mb, &mb]))
}

impl Exec for Steps {
    fn exec(&self, job: &Job, mut run: Run, cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<Run, String> {
        match *job {
            Job::TrimIdle { keep_s } => {
                match trim::trim(&run.media, keep_s, self.fallback.as_deref(), progress, cancel)? {
                    Some(out) => run.media = out,
                    None => run.notes.push(tr("Nothing to trim").into_owned()),
                }
                Ok(run)
            }
            Job::Transcribe => self.transcribe(run, cancel, progress),
            Job::Encode { limit_mb, title } => self.encode(run, limit_mb, title, cancel, progress),
            Job::Narrate { voice, ref command, limit_mb } => {
                self.narrate(run, voice, command, limit_mb, cancel, progress)
            }
            // the runner does these itself
            Job::Copy | Job::Open(_) | Job::Unsupported => Ok(run),
        }
    }

    fn probe(&self, media: &Path) -> Result<MediaInfo, String> {
        self.deps.probe(media)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::Meta;

    struct Fake {
        audio: bool,
        model: bool,
        size: u64,
    }

    impl transcript::Deps for Fake {
        fn model(&self) -> Option<(PathBuf, String)> {
            self.model.then(|| (PathBuf::from("m.bin"), "en".into()))
        }
        fn probe(&self, _v: &Path) -> Result<MediaInfo, String> {
            Ok(MediaInfo {
                duration_s: 10.0,
                width: 64,
                height: 64,
                fps: 30.0,
                fps_num: 30,
                fps_den: 1,
                pix_fmt: "yuv420p".into(),
                vcodec: "h264".into(),
                acodec: self.audio.then(|| "aac".to_string()),
                bit_rate: None,
                size_bytes: self.size,
            })
        }
        fn claim_srt(&self, v: &Path) -> Result<PathBuf, String> {
            claim_srt(v)
        }
        fn transcribe_with_progress(&self, v: &Path, m: &Path, l: &str, g: bool, srt: &Path, c: &AtomicBool, p: &mut dyn FnMut(f64)) -> Result<(), String> {
            p(0.25);
            self.transcribe(v, m, l, g, srt, c)
        }
        fn transcribe(&self, _v: &Path, _m: &Path, _l: &str, _g: bool, srt: &Path, _c: &AtomicBool) -> Result<(), String> {
            std::fs::write(srt, "1\n00:00:00,000 --> 00:00:01,000\nhi\n").map_err(|e| e.to_string())
        }
    }

    fn steps(audio: bool, model: bool) -> Steps {
        Steps::new(Arc::new(Fake { audio, model, size: 1_000 }), None)
    }

    fn exec(s: &Steps, job: Job, media: &Path) -> Run {
        let run = Run {
            source: media.into(),
            media: media.into(),
            srt: None,
            meta: Meta::default(),
            notes: Vec::new(),
            confirmed: true,
        };
        s.exec(&job, run, &AtomicBool::new(false), &mut |_| {}).unwrap()
    }

    #[test]
    fn the_transcribe_step_reports_its_progress() {
        let d = JobDir::new().unwrap();
        let video = d.0.join("a.mp4");
        let run = Run { source: video.clone(), media: video, srt: None, meta: Meta::default(), notes: Vec::new(), confirmed: true };
        let mut seen = Vec::new();
        steps(true, true).exec(&Job::Transcribe, run, &AtomicBool::new(false), &mut |p| seen.push(p)).unwrap();
        assert_eq!(seen, [0.25]);
    }

    #[test]
    fn transcribe_writes_or_reuses_the_sidecar() {
        let d = JobDir::new().unwrap();
        let video = d.0.join("a.mp4");
        assert_eq!(exec(&steps(true, true), Job::Transcribe, &video).srt, Some(d.0.join("a.srt")));
        std::fs::write(d.0.join("a.srt"), "mine").unwrap();
        // no model is needed for a transcript that is already there
        assert_eq!(exec(&steps(true, false), Job::Transcribe, &video).srt, Some(d.0.join("a.srt")));
        assert_eq!(std::fs::read_to_string(d.0.join("a.srt")).unwrap(), "mine");
        assert!(!d.0.join("a_2.srt").exists());
    }

    #[test]
    fn transcribe_without_model_or_audio_adds_a_note_and_goes_on() {
        let d = JobDir::new().unwrap();
        let video = d.0.join("a.mp4");
        let run = exec(&steps(true, false), Job::Transcribe, &video);
        assert_eq!((run.srt, run.notes), (None, vec!["No transcript: the model is not downloaded".to_string()]));
        let run = exec(&steps(false, true), Job::Transcribe, &video);
        assert_eq!((run.srt, run.notes), (None, vec!["No transcript: the recording has no audio".to_string()]));
        assert!(!d.0.join("a.srt").exists());
    }

    #[test]
    fn steps_encode_nothing_when_the_file_already_fits() {
        let s = steps(true, true);
        let title = Some(TitleOpts { intro: true, captions: Captions::Burned });
        // an empty card and no captions leave only the limit
        let run = exec(&s, Job::Encode { limit_mb: Some(5), title }, Path::new("a.mp4"));
        assert_eq!((run.media, run.notes), (PathBuf::from("a.mp4"), vec!["Already under the limit".to_string()]));
    }

    #[test]
    fn steps_retry_an_oversize_file_once_then_fail() {
        let d = JobDir::new().unwrap();
        let file = |name: &str, len: usize| {
            let p = d.0.join(name);
            std::fs::write(&p, vec![0; len]).unwrap();
            p
        };
        let b = Budget { video_bps: 1_000_000, audio_bps: 0, height: 720, fps: 30 };
        let mut rates = Vec::new();
        let out = within_limit(file("a", 2_000_000), 1, b, |b| {
            rates.push(b.video_bps);
            Ok(file("b", 900_000))
        });
        assert_eq!((out, rates, d.0.join("a").exists()), (Ok(d.0.join("b")), vec![475_000], false));
        let err = within_limit(file("c", 2_000_000), 1, b, |_| Ok(file("e", 1_500_000))).unwrap_err();
        assert!(err.contains("1.5"), "{err}");
        assert!(!d.0.join("c").exists() && !d.0.join("e").exists());
    }

    #[test]
    fn steps_job_folder_is_removed() {
        let d = JobDir::new().unwrap();
        let path = d.0.clone();
        d.write("x", "y").unwrap();
        drop(d);
        assert!(!path.exists());
    }
}
