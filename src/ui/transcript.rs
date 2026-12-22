//! UI side of the automatic transcript: the recording stop queues a file, the 500 ms tick polls the queue with the
//! app's busy state, the closing sequence cancels it. The decisions live in `recorder::transcript`.

use super::set_status;
use crate::App;
use recorder::transcript::{Busy, Real, Transcriber};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The most the closing sequence waits for the transcript worker to stop.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

thread_local! {
    static T: RefCell<Transcriber> = RefCell::new(Transcriber::new(Arc::new(Real)));
}

/// A finished recording whose transcript should be made when the app is idle.
pub fn enqueue(path: PathBuf) {
    T.with(|t| t.borrow_mut().enqueue(path));
}

/// UI tick: starts, cancels or collects the job; its result lines go to the status line.
pub fn poll(ui: &App) {
    let busy = Busy {
        recording: ui.get_recording() || ui.get_busy(),
        // an installing update holds starts like an export does (no cancel: install already waits for this job)
        export: ui.get_exporting() || super::update::start_blocked().is_some(),
        agent_job: super::mcp::agent_job_running(),
    };
    for line in T.with(|t| t.borrow_mut().poll(busy)) {
        set_status(ui, line);
    }
}

/// UI thread: a transcript job is running (the updater must not replace the exe under it).
pub fn running() -> bool {
    T.with(|t| t.borrow().is_running())
}

/// UI thread: a recording waits in the queue (it would start the moment the update stops blocking, or right after the swap).
pub fn queued() -> bool {
    T.with(|t| t.borrow().queued() > 0)
}

/// Closing the app: drop the queue and tell the running job to stop (no waiting).
pub fn begin_close() {
    T.with(|t| t.borrow_mut().cancel_all());
}

/// Closing the app: wait (bounded) for the stopped job and join its thread. True when nothing runs.
pub fn join_close(limit: Duration) -> bool {
    T.with(|t| t.borrow_mut().join_bounded(limit.min(CLOSE_LIMIT)))
}

#[cfg(test)]
mod tests {
    use super::super::record::{fake, start_from, stop_from, Ctx, Origin, StartFn};
    use super::super::test_support;
    use super::*;
    use recorder::editor::probe::MediaInfo;
    use recorder::engine::Recorder;
    use recorder::transcript::Deps;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::time::Instant;

    struct Quick(Arc<AtomicBool>);
    impl Deps for Quick {
        fn model(&self) -> Option<(PathBuf, String)> {
            Some((PathBuf::from("m.bin"), "auto".to_string()))
        }
        fn probe(&self, _: &Path) -> Result<MediaInfo, String> {
            Ok(MediaInfo {
                duration_s: 5.0,
                width: 1,
                height: 1,
                fps: 30.0,
                fps_num: 30,
                fps_den: 1,
                pix_fmt: String::new(),
                vcodec: String::new(),
                acodec: Some("aac".into()),
                bit_rate: None,
                size_bytes: 1,
            })
        }
        fn claim_srt(&self, v: &Path) -> Result<PathBuf, String> {
            recorder::editor::flow::claim_srt(v)
        }
        /// Runs until cancelled while the flag is set, else writes a transcript at once.
        fn transcribe(&self, _: &Path, _: &Path, _: &str, _: bool, srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
            while self.0.load(SeqCst) && !cancel.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            if cancel.load(SeqCst) {
                return Err("cancelled".into());
            }
            std::fs::write(srt, "1\n").map_err(|e| e.to_string())
        }
    }

    fn install(hold: &Arc<AtomicBool>) {
        T.with(|t| *t.borrow_mut() = Transcriber::new(Arc::new(Quick(hold.clone()))));
    }

    fn queued() -> usize {
        T.with(|t| t.borrow().queued())
    }

    fn no_persist(_: &dyn super::super::record::Host) -> Result<bool, String> {
        Ok(false)
    }

    struct Writes(Option<&'static str>);
    impl Recorder for Writes {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.0.map_or(Ok(()), |e| Err(e.to_string()))
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    /// A context whose recordings leave `content` in the file (nothing for None); the stop fails with `stop_err`.
    fn ctx(content: Option<&'static str>, stop_err: Option<&'static str>) -> Ctx {
        let start: StartFn = Arc::new(move |_, path| {
            if let Some(c) = content {
                std::fs::write(path, c).map_err(|e| e.to_string())?;
            }
            Ok(Box::new(Writes(stop_err)) as Box<dyn Recorder>)
        });
        Ctx::with_engine(start, no_persist)
    }

    fn record(ui: &App, c: &Ctx, origin: Origin) {
        start_from(ui, c, origin, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        stop_from(ui, c).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
    }

    fn until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_stopped_recording_is_queued_for_user_and_agent_origin_only_when_the_setting_is_on_and_the_file_is_real() {
        let _g = test_support::pump_lock();
        install(&Arc::new(AtomicBool::new(false)));
        for (origin, on, content, stop_err, want) in [
            (Origin::User, true, Some("v"), None, 1),
            (Origin::Agent, true, Some("v"), None, 1),
            (Origin::User, false, Some("v"), None, 0),
            (Origin::User, true, Some(""), None, 0),
            (Origin::User, true, None, None, 0),
            (Origin::User, true, Some("v"), Some("ffmpeg exited with 1"), 0),
        ] {
            install(&Arc::new(AtomicBool::new(false)));
            let (ui, _, _) = fake::app();
            ui.set_auto_transcript(on);
            let c = ctx(content, stop_err);
            record(&ui, &c, origin);
            assert_eq!(queued(), want, "{origin:?} on={on} content={content:?} stop_err={stop_err:?}");
        }
    }

    #[test]
    fn transcript_enqueued_for_m4a() {
        let _g = test_support::pump_lock();
        install(&Arc::new(AtomicBool::new(false)));
        let (ui, _, _) = fake::app();
        ui.set_auto_transcript(true);
        ui.set_record_mode(5);
        ui.set_audio_index(1);
        record(&ui, &ctx(Some("a"), None), Origin::User);
        assert_eq!(queued(), 1);
        let a = recorder::editor::subtitles::whisper_args(Path::new("audio_x.m4a"), Path::new("m.bin"), "auto", false, Path::new("o.srt"));
        assert!(a.iter().any(|x| x == "-vn") && !a.iter().any(|x| x == "-map" || x == "0:v"), "{a:?}");
    }

    #[test]
    fn the_tick_starts_only_when_idle_and_reports_the_result_by_bare_name() {
        let hold = Arc::new(AtomicBool::new(false));
        install(&hold);
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("tick");
        let video = dir.0.join("a.mp4");
        std::fs::write(&video, "v").unwrap();
        enqueue(video);
        let idle = Ctx::default();
        for lock in [0, 1, 2] {
            ui.set_recording(lock == 0);
            ui.set_exporting(lock == 1);
            ui.set_busy(lock == 2);
            super::super::record::tick(&ui, &idle);
            assert_eq!((queued(), running()), (1, false), "started while locked ({lock})");
        }
        ui.set_busy(false);
        ui.set_exporting(false);
        until(|| {
            super::super::record::tick(&ui, &idle);
            !running() && queued() == 0
        });
        assert_eq!(ui.get_status().as_str(), "Transcript saved a.srt");
    }

    #[test]
    fn busy_while_an_auto_transcript_is_queued() {
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("busy-queued");
        let video = dir.0.join("a.mp4");
        std::fs::write(&video, "v").unwrap();
        enqueue(video);
        assert!(super::queued() && !running());
        assert_eq!(super::super::update::busy_for_update(&ui), Some("Wait for the transcript to finish"));
        begin_close();
        assert_eq!(super::super::update::busy_for_update(&ui), None);
    }

    #[test]
    fn busy_while_auto_transcript_runs() {
        let hold = Arc::new(AtomicBool::new(true));
        install(&hold);
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("busy");
        let video = dir.0.join("a.mp4");
        std::fs::write(&video, "v").unwrap();
        assert_eq!(super::super::update::busy_for_update(&ui), None);
        enqueue(video);
        poll(&ui);
        assert!(running());
        assert_eq!(super::super::update::busy_for_update(&ui), Some("Wait for the transcript to finish"));
        hold.store(false, SeqCst);
        until(|| {
            poll(&ui);
            !running()
        });
        assert_eq!(super::super::update::busy_for_update(&ui), None);
    }

    #[test]
    fn the_queue_does_not_start_while_an_update_installs() {
        install(&Arc::new(AtomicBool::new(false)));
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("updating");
        let video = dir.0.join("a.mp4");
        std::fs::write(&video, "v").unwrap();
        enqueue(video);
        super::super::update::set_pending_for_test(true);
        poll(&ui);
        let blocked = (queued(), running());
        super::super::update::set_pending_for_test(false);
        assert_eq!(blocked, (1, false), "started while the update installs");
        poll(&ui);
        assert!(running());
        until(|| {
            poll(&ui);
            !running()
        });
    }

    #[test]
    fn closing_cancels_the_running_job_and_waits_for_it() {
        let hold = Arc::new(AtomicBool::new(true));
        install(&hold);
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("close");
        let video = dir.0.join("a.mp4");
        std::fs::write(&video, "v").unwrap();
        enqueue(video);
        poll(&ui);
        assert!(running());
        let stopped = super::super::export::shutdown_around_with(|| {}, Duration::from_secs(5), Duration::from_millis(10));
        let still_running = running();
        hold.store(false, SeqCst); // lets a job that was not cancelled end, so its thread is joined either way
        join_close(Duration::from_secs(5));
        assert!(stopped && !still_running && queued() == 0, "stopped={stopped} still_running={still_running}");
        assert!(!dir.0.join("a.srt").exists());
    }
}
