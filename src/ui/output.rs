//! Output and Subtitles panels glue: a pick on the page goes into the `Session` drafts (`output_ui::apply_output`), the
//! page is refreshed from the session afterwards (`push`, called by every editor refresh), and the Whisper model
//! download runs on a worker. Echo-safe: Rust only ever writes the page's values, and a Select announces nothing for
//! that, so there is no loop. Nothing here touches the network itself: the downloader is a parameter (tests inject a
//! fake; the app passes `subtitles::download_model`).

use super::editor::{refresh, with_session};
use crate::App;
use recorder::editor::output_ui::{self, ModelStatus, OutputDraftView, OutputPage};
use recorder::editor::subtitles::{self, ModelChoice};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Hands a job to a thread. A parameter so a refused spawn can be tested.
pub type Spawner = fn(Box<dyn FnOnce() + Send>) -> Result<(), String>;

pub fn spawn_thread(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    std::thread::Builder::new().name("model-download".into()).spawn(job).map(drop).map_err(|e| e.to_string())
}

/// The one download that is running (the guard against a second one): which model, and its cancel flag.
struct Running {
    choice: ModelChoice,
    cancel: Arc<AtomicBool>,
    /// True until the worker has stopped (cleared by the worker itself, so it also works with no event loop left:
    /// closing the app waits on it).
    working: Arc<AtomicBool>,
}

struct State {
    running: Option<Running>,
    /// The last failed download (not a cancelled one), shown for its model until the next attempt.
    error: Option<(ModelChoice, String)>,
    /// Both models on disk as last looked at (`recheck`): a stat on every editor refresh would be needless disk work.
    status: [ModelStatus; 5],
    /// Bytes of the running download so far (`None` until the first report).
    progress: Option<u64>,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { running: None, error: None, status: [ModelStatus::Missing; 5], progress: None }) };
    /// Tests look at their own folder, never at the real model folder.
    #[cfg(test)]
    static TEST_DIR: RefCell<PathBuf> = RefCell::new(std::env::temp_dir().join("recorder-rs-test-no-models"));
}

/// The folder the models live in (what Export looks at; a test folder under test).
pub(super) fn model_folder() -> PathBuf {
    #[cfg(test)]
    {
        TEST_DIR.with(|d| d.borrow().clone())
    }
    #[cfg(not(test))]
    {
        subtitles::model_dir()
    }
}

fn slot(c: ModelChoice) -> usize {
    output_ui::model_to_index(c) as usize
}

/// Looks at the model folder again (two stats). Called when the folder can have changed: a session opens, a pick on
/// the page, a download ends.
pub fn recheck() {
    let dir = model_folder();
    let status = subtitles::ALL.map(|c| output_ui::model_status(&dir, c));
    STATE.with(|s| s.borrow_mut().status = status);
}

/// Tests look at this folder from now on (and the cached state is read from it).
#[cfg(test)]
pub(super) fn use_model_folder(dir: PathBuf) {
    TEST_DIR.with(|d| *d.borrow_mut() = dir);
    recheck();
}

/// The running download's `(cancel flag, still working flag)`, for closing the app.
pub(super) fn download_job() -> Option<(Arc<AtomicBool>, Arc<AtomicBool>)> {
    STATE.with(|s| s.borrow().running.as_ref().map(|r| (r.cancel.clone(), r.working.clone())))
}

/// What the two panels show for the session, from the model state kept here.
fn page() -> Option<(OutputPage, bool)> {
    with_session(|s| {
        STATE.with(|st| {
            let st = st.borrow();
            let c = s.sub_model;
            let downloading = st.running.as_ref().is_some_and(|r| r.choice == c);
            let error = st.error.as_ref().filter(|(e, _)| *e == c).map(|(_, e)| e.as_str());
            (output_ui::page_of(s, st.status[slot(c)], downloading, error), st.running.is_some())
        })
    })
}

/// Copies the session's output and subtitle drafts and the derived texts into the page. Nothing without a session.
pub fn push(ui: &App) {
    let Some((p, any_download)) = page() else { return };
    let d = p.drafts;
    ui.set_out_fps_index(d.fps_index);
    ui.set_out_smooth(d.smooth);
    ui.set_out_res_index(d.res_index);
    ui.set_out_codec_index(d.codec_index);
    ui.set_out_quality_index(d.quality_index);
    ui.set_sub_mode_index(d.sub_mode_index);
    ui.set_sub_lang_index(d.sub_lang_index);
    ui.set_sub_model_index(d.sub_model_index);
    ui.set_out_estimate(p.estimate.into());
    ui.set_out_upscale(p.upscale);
    ui.set_sub_model_status(p.model_status.into());
    ui.set_sub_model_present(p.model_present);
    ui.set_sub_downloading(any_download);
    ui.set_sub_warning(p.warning.into());
    ui.set_sub_lang_lock(p.language_lock.into());
}

/// The page's choices as plain values.
fn draft_view(ui: &App) -> OutputDraftView {
    OutputDraftView {
        fps_index: ui.get_out_fps_index(),
        smooth: ui.get_out_smooth(),
        res_index: ui.get_out_res_index(),
        codec_index: ui.get_out_codec_index(),
        quality_index: ui.get_out_quality_index(),
        sub_mode_index: ui.get_sub_mode_index(),
        sub_lang_index: ui.get_sub_lang_index(),
        sub_model_index: ui.get_sub_model_index(),
    }
}

/// `output-changed` (once per user pick): the page's choices go into the session, then the page shows the session's
/// values (smooth is back off for Keep) and the new estimate / model status. While an export runs the controls are
/// locked: nothing is stored and the page gets the session's values back. Nothing happens without a session.
fn output_changed(ui: &App) {
    if !ui.get_exporting() {
        let v = draft_view(ui);
        with_session(|s| output_ui::apply_output(s, v));
        recheck();
        // the editor's model and language are the settings' values: write them back (the settings glue saves them)
        if let Some((m, l)) = with_session(|s| (s.sub_model, s.sub_language.clone())) {
            if (ui.get_transcript_model_index(), ui.get_transcript_language_index()) != (output_ui::model_to_index(m), output_ui::lang_to_index(&l)) {
                ui.set_transcript_model_index(output_ui::model_to_index(m));
                ui.set_transcript_language_index(output_ui::lang_to_index(&l));
                ui.invoke_settings_changed();
            }
        }
    }
    refresh(ui);
}

/// How a download ended, on the worker; `finish` applies it on the UI thread.
pub struct Finished {
    choice: ModelChoice,
    cancelled: bool,
    result: Result<PathBuf, String>,
}

/// `download-model`: downloads the model chosen on the page with `downloader` on a worker; `deliver` gets the outcome
/// on that worker and must hand it to `finish` on the UI thread. Refused (nothing started) while an export runs, while
/// another download runs (the guard), and when the model is on disk already. The guard is released by `finish`, or
/// here when the worker could not be started; a panicking downloader still reaches `deliver`.
pub fn start_download(
    ui: &App,
    choice: ModelChoice,
    downloader: impl FnOnce(ModelChoice, &AtomicBool) -> Result<PathBuf, String> + Send + 'static,
    spawn: Spawner,
    deliver: impl FnOnce(Finished) + Send + 'static,
) {
    if ui.get_exporting() {
        return;
    }
    if let Some(m) = super::update::start_blocked() {
        super::set_status(ui, m);
        return;
    }
    recheck();
    let cancel = Arc::new(AtomicBool::new(false));
    let working = Arc::new(AtomicBool::new(true));
    let begun = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.running.is_some() || s.status[slot(choice)] != ModelStatus::Missing {
            return false;
        }
        s.running = Some(Running { choice, cancel: cancel.clone(), working: working.clone() });
        s.error = None;
        s.progress = None;
        true
    });
    if !begun {
        push(ui); // the page shows "Ready" if the model turned up on disk
        push_settings(ui);
        return;
    }
    let job = Box::new(move || {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| downloader(choice, &cancel)))
            .unwrap_or_else(|_| Err("the download stopped unexpectedly".to_string()));
        working.store(false, Ordering::SeqCst);
        deliver(Finished { choice, cancelled: cancel.load(Ordering::SeqCst), result });
    });
    match spawn(job) {
        Ok(()) => {
            push(ui);
            push_settings(ui);
        }
        Err(e) => finish(ui, Finished { choice, cancelled: false, result: Err(format!("cannot start the download: {e}")) }),
    }
}

/// A download ended: the guard is released, a failure (not a cancel) is remembered for its model, and the page shows
/// the new state.
pub fn finish(ui: &App, done: Finished) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.running = None;
        s.progress = None;
        s.error = match done.result {
            Err(e) if !done.cancelled => Some((done.choice, e)),
            _ => None,
        };
    });
    recheck();
    push(ui);
    push_settings(ui);
}

thread_local! {
    /// Why every transcript control is greyed (no whisper filter in ffmpeg); empty until the probe says so.
    static NO_WHISPER: RefCell<&'static str> = const { RefCell::new("") };
}

/// Settings > General: the model list, the chosen model's state and both lock reasons, from the settings indices. The
/// open editor session follows the same values (one source of truth).
pub fn push_settings(ui: &App) {
    let m = output_ui::model_from_index(ui.get_transcript_model_index());
    let items: Vec<crate::SelectItem> = subtitles::ALL
        .iter()
        .map(|c| crate::SelectItem { value: c.name().into(), label: format!("{} \u{b7} {} \u{b7} {} MiB", c.name(), recorder::i18n::tr(c.tier()), (c.bytes() + (1 << 19)) >> 20).into() })
        .collect();
    ui.set_transcript_model_items(std::rc::Rc::new(slint::VecModel::from(items)).into());
    let (state, text) = STATE.with(|s| {
        let s = s.borrow();
        let downloading = s.running.as_ref().is_some_and(|r| r.choice == m);
        let error = s.error.as_ref().filter(|(e, _)| *e == m).map(|(_, e)| e.as_str());
        let st = s.status[slot(m)];
        let state = if downloading { 1 } else if st != ModelStatus::Missing { 2 } else if error.is_some() { 3 } else { 0 };
        let mut text = match (downloading, s.progress) {
            (true, Some(b)) => recorder::i18n::trf("Downloading\u{2026} {0} %", &[&(b.saturating_mul(100) / m.bytes().max(1)).min(99)]), // tr
            _ => output_ui::status_text(st, downloading, error),
        };
        if m.unverified() {
            text = format!("{text} \u{b7} {}", recorder::i18n::tr("not verified yet")); // tr
        }
        (state, text)
    });
    ui.set_transcript_state(state);
    ui.set_transcript_status(text.into());
    ui.set_transcript_model_lock(recorder::i18n::tr(NO_WHISPER.with(|n| *n.borrow())).into_owned().into());
    ui.set_transcript_language_lock(if m.english_only() { recorder::i18n::tr(output_ui::ENGLISH_ONLY).into_owned().into() } else { Default::default() });
    let lang = output_ui::lang_from_index(ui.get_transcript_language_index()).to_string();
    if with_session(|s| (s.sub_model, s.sub_language.clone()) != (m, lang.clone())).unwrap_or(false) {
        with_session(|s| (s.sub_model, s.sub_language) = (m, lang));
        push(ui);
    }
}

/// `delete-transcript-model`: removes the file (not while it downloads or an export runs).
pub fn delete_model(ui: &App, i: i32) {
    let m = output_ui::model_from_index(i);
    if ui.get_exporting() || STATE.with(|s| s.borrow().running.as_ref().is_some_and(|r| r.choice == m)) {
        return;
    }
    if let Err(e) = subtitles::delete_model(&model_folder(), m) {
        super::set_status(ui, e);
    }
    recheck();
    push(ui);
    push_settings(ui);
}

/// `cancel-download`: asks the running download to stop. The page keeps saying "Downloading…" until the worker has
/// stopped (`finish`), so a new download cannot start under the dying one. Locked while an export runs, like the
/// button.
pub fn cancel_download(ui: &App) {
    if ui.get_exporting() {
        return;
    }
    STATE.with(|s| {
        if let Some(r) = &s.borrow().running {
            r.cancel.store(true, Ordering::SeqCst);
        }
    });
}

/// The running download reported `bytes` (UI thread): the settings status shows the percentage.
pub fn set_progress(ui: &App, bytes: u64) {
    if STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.progress = Some(bytes);
        s.running.is_some()
    }) {
        push_settings(ui);
    }
}

/// Passes at most one report per `every` on to `apply` (the first one always); worker side.
fn throttled(apply: impl Fn(u64) + Send + Sync, every: std::time::Duration) -> impl Fn(u64) + Send + Sync {
    let last = std::sync::Mutex::new(None::<std::time::Instant>);
    move |b| {
        let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
        if l.is_none_or(|t| t.elapsed() >= every) {
            *l = Some(std::time::Instant::now());
            apply(b);
        }
    }
}

type Downloader = fn(ModelChoice, &AtomicBool, &dyn Fn(u64)) -> Result<PathBuf, String>;

/// `start_download` with progress: the downloader's reports are throttled (5 per second) before `apply` gets them.
fn download_via(ui: &App, choice: ModelChoice, dl: Downloader, apply: impl Fn(u64) + Send + Sync + 'static, spawn: Spawner, deliver: impl FnOnce(Finished) + Send + 'static) {
    let sink = throttled(apply, std::time::Duration::from_millis(200));
    start_download(ui, choice, move |m, c| dl(m, c, &sink), spawn, deliver);
}

/// A Download click (editor or settings): the only way a model download starts.
fn download_clicked(ui: &App, choice: ModelChoice, weak: slint::Weak<App>) {
    let w = weak.clone();
    download_via(
        ui,
        choice,
        subtitles::download_model,
        move |b| {
            let _ = w.upgrade_in_event_loop(move |ui| set_progress(&ui, b));
        },
        spawn_thread,
        move |done| {
            let _ = weak.upgrade_in_event_loop(move |ui| finish(&ui, done));
        },
    );
}

pub fn wire(ui: &App) {
    recheck();
    let weak = ui.as_weak();
    ui.on_output_changed(move || {
        if let Some(ui) = weak.upgrade() {
            output_changed(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_download_model(move || {
        let Some(ui) = weak.upgrade() else { return };
        let choice = output_ui::model_from_index(ui.get_sub_model_index());
        download_clicked(&ui, choice, weak.clone());
    });
    let weak = ui.as_weak();
    ui.on_download_transcript_model(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        download_clicked(&ui, output_ui::model_from_index(i), weak.clone());
    });
    let weak = ui.as_weak();
    ui.on_cancel_transcript_download(move || {
        if let Some(ui) = weak.upgrade() {
            cancel_download(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_delete_transcript_model(move |i| {
        if let Some(ui) = weak.upgrade() {
            delete_model(&ui, i);
        }
    });
    #[cfg(not(test))]
    {
        // asked once on a worker (it starts ffmpeg); the answer greys the transcript controls with the reason
        let weak = ui.as_weak();
        let _ = spawn_thread(Box::new(move || {
            if let Err(why) = subtitles::whisper_ready() {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    NO_WHISPER.with(|n| *n.borrow_mut() = why);
                    push_settings(&ui);
                });
            }
        }));
    }
    push_settings(ui);
    let weak = ui.as_weak();
    ui.on_cancel_download(move || {
        if let Some(ui) = weak.upgrade() {
            cancel_download(&ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::editor::tests::app_with_session;
    use super::*;
    use std::sync::mpsc;

    thread_local! {
        /// Jobs the test spawner was given and has not run yet (each test is its own thread).
        static JOBS: RefCell<Vec<Box<dyn FnOnce() + Send>>> = const { RefCell::new(Vec::new()) };
    }

    fn defer(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        JOBS.with(|j| j.borrow_mut().push(job));
        Ok(())
    }

    fn refuse(_job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        Err("no threads left".into())
    }

    fn run_deferred() -> usize {
        let jobs = JOBS.with(|j| std::mem::take(&mut *j.borrow_mut()));
        let n = jobs.len();
        jobs.into_iter().for_each(|j| j());
        n
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("output_glue_unit_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        d
    }

    /// The test folder, optionally with a complete-looking model of `choice` in it.
    fn use_folder(tag: &str, with: Option<ModelChoice>) -> PathBuf {
        let d = temp_dir(tag);
        if let Some(c) = with {
            let f = std::fs::File::create(d.join(c.file_name())).unwrap_or_else(|e| panic!("{e}"));
            f.set_len(c.bytes()).unwrap_or_else(|e| panic!("{e}"));
        }
        TEST_DIR.with(|t| *t.borrow_mut() = d.clone());
        recheck();
        d
    }

    /// A page with a session, the glue wired, a folder without models. Nothing is downloaded by anything here.
    fn page_with_session(tag: &str) -> (App, PathBuf) {
        let dir = use_folder(tag, None);
        let ui = app_with_session(); // wired like the app (editor::wire wires this module too)
        (ui, dir)
    }

    type Outcome = Result<PathBuf, String>;

    /// A `start_download` whose outcome the test applies itself: `(started jobs, results receiver)`.
    fn start(ui: &App, downloader: impl FnOnce(ModelChoice, &AtomicBool) -> Outcome + Send + 'static, spawn: Spawner) -> mpsc::Receiver<Finished> {
        let (tx, rx) = mpsc::channel();
        start_download(ui, output_ui::model_from_index(ui.get_sub_model_index()), downloader, spawn, move |f| {
            let _ = tx.send(f);
        });
        rx
    }

    fn fail(_: ModelChoice, _: &AtomicBool) -> Outcome {
        Err("boom".into())
    }

    fn never(_: ModelChoice, _: &AtomicBool) -> Outcome {
        panic!("the downloader must not run");
    }

    fn done(ui: &App, rx: &mpsc::Receiver<Finished>) {
        finish(ui, rx.try_recv().unwrap_or_else(|e| panic!("no outcome: {e}")));
    }

    #[test]
    fn a_pick_is_stored_in_the_session_and_the_page_shows_the_derived_values() {
        let (ui, _dir) = page_with_session("pick");
        assert_eq!(ui.get_out_estimate().as_str(), "Estimated output: 1280\u{d7}720, 30 fps, 0:10.0");
        ui.set_out_fps_index(3);
        ui.set_out_smooth(true);
        ui.set_out_res_index(3);
        ui.set_sub_mode_index(2);
        ui.invoke_output_changed();
        assert_eq!(with_session(|s| (s.fps, s.smooth_fps, s.scale_height, s.is_dirty())), Some((Some(60), true, Some(1080), true)));
        assert_eq!(ui.get_out_estimate().as_str(), "Estimated output: 1920\u{d7}1080, 60 fps, 0:10.0");
        assert!(ui.get_out_upscale(), "1080p from a 720p clip");
        assert_eq!(ui.get_sub_warning().as_str(), "Download the tiny.en model to make subtitles");
        // Keep: smooth is forced off in the session and on the page
        ui.set_out_fps_index(0);
        ui.invoke_output_changed();
        assert_eq!(with_session(|s| s.smooth_fps), Some(false));
        assert!(!ui.get_out_smooth());
        // back to the defaults: clean again
        ui.set_out_res_index(0);
        ui.set_sub_mode_index(0);
        ui.invoke_output_changed();
        assert_eq!(with_session(|s| s.is_dirty()), Some(false));
        assert_eq!((ui.get_sub_warning().as_str(), ui.get_out_upscale()), ("", false));
    }

    #[test]
    fn pushing_the_session_to_the_page_announces_nothing() {
        let (ui, _dir) = page_with_session("echo");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = calls.clone();
        ui.on_output_changed(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        with_session(|s| {
            s.fps = Some(24);
            s.sub_language = "vi".into();
            s.sub_model = ModelChoice::Small; // multilingual: the row shows the stored language
        });
        push(&ui);
        assert_eq!((ui.get_out_fps_index(), ui.get_sub_lang_index()), (1, 2));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn switching_the_model_refreshes_the_status_from_the_disk() {
        let (ui, _dir) = page_with_session("switch");
        use_folder("switch2", Some(ModelChoice::BaseEn));
        assert_eq!((ui.get_sub_model_status().as_str(), ui.get_sub_model_present()), ("Not downloaded", false));
        ui.set_sub_model_index(1);
        ui.invoke_output_changed();
        assert_eq!(with_session(|s| s.sub_model), Some(ModelChoice::BaseEn));
        assert!(ui.get_sub_model_status().starts_with("Ready ("), "{}", ui.get_sub_model_status());
        assert!(ui.get_sub_model_present());
        ui.set_sub_model_index(0);
        ui.invoke_output_changed();
        assert_eq!((ui.get_sub_model_status().as_str(), ui.get_sub_model_present()), ("Not downloaded", false));
    }

    #[test]
    fn a_download_cannot_start_twice_and_the_guard_is_released_by_finish() {
        let (ui, _dir) = page_with_session("twice");
        let rx = start(&ui, fail, defer);
        assert!(ui.get_sub_downloading());
        assert_eq!(ui.get_sub_model_status().as_str(), "Downloading\u{2026}");
        // a second click while the first runs: refused (the downloader would panic if it ran)
        let rx2 = start(&ui, never, defer);
        assert_eq!(run_deferred(), 1, "one worker only");
        assert!(rx2.try_recv().is_err());
        done(&ui, &rx);
        assert!(!ui.get_sub_downloading());
        assert_eq!(ui.get_sub_model_status().as_str(), "Download failed: boom");
        // the guard is free again; a new attempt clears the old error
        let _rx = start(&ui, fail, defer);
        assert!(ui.get_sub_downloading());
        assert_eq!(ui.get_sub_model_status().as_str(), "Downloading\u{2026}");
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn no_download_starts_while_an_update_installs() {
        let (ui, _dir) = page_with_session("update-block");
        super::super::update::set_pending_for_test(true);
        let rx = start(&ui, never, defer);
        super::super::update::set_pending_for_test(false);
        assert!(!ui.get_sub_downloading() && download_job().is_none());
        assert_eq!(run_deferred(), 0, "no worker was spawned");
        assert!(rx.try_recv().is_err());
        let _rx = start(&ui, fail, defer);
        assert!(ui.get_sub_downloading(), "starts again once unblocked");
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn the_guard_is_released_on_every_way_a_download_can_end() {
        let (ui, _dir) = page_with_session("exits");
        // success
        let ok = |_: ModelChoice, _: &AtomicBool| -> Outcome { Ok(PathBuf::from("x")) };
        let rx = start(&ui, ok, defer);
        run_deferred();
        done(&ui, &rx);
        assert!(!ui.get_sub_downloading());
        // an error
        let rx = start(&ui, fail, defer);
        run_deferred();
        done(&ui, &rx);
        assert!(!ui.get_sub_downloading());
        // a panic in the downloader still delivers an outcome
        let boom = |_: ModelChoice, _: &AtomicBool| -> Outcome { panic!("curl blew up") };
        let rx = start(&ui, boom, defer);
        assert!(ui.get_sub_downloading());
        run_deferred();
        done(&ui, &rx);
        assert!(!ui.get_sub_downloading());
        assert_eq!(ui.get_sub_model_status().as_str(), "Download failed: the download stopped unexpectedly");
        // the worker cannot be started
        let rx = start(&ui, never, refuse);
        assert!(!ui.get_sub_downloading(), "a refused spawn left the guard set");
        assert_eq!(ui.get_sub_model_status().as_str(), "Download failed: cannot start the download: no threads left");
        assert!(rx.try_recv().is_err());
        // and after all of that a download still starts
        let _rx = start(&ui, fail, defer);
        assert!(ui.get_sub_downloading());
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn nothing_is_downloaded_while_the_model_is_on_disk() {
        let (ui, _dir) = page_with_session("present");
        use_folder("present2", Some(ModelChoice::TinyEn));
        let rx = start(&ui, never, defer);
        assert_eq!(run_deferred(), 0, "no worker was started");
        assert!(rx.try_recv().is_err());
        assert!(!ui.get_sub_downloading());
        assert!(ui.get_sub_model_present());
        assert!(ui.get_sub_model_status().starts_with("Ready ("), "{}", ui.get_sub_model_status());
        // the other model is not on disk: it can be downloaded
        ui.set_sub_model_index(1);
        ui.invoke_output_changed();
        let _rx = start(&ui, fail, defer);
        assert_eq!(run_deferred(), 1);
    }

    #[test]
    fn cancel_stops_the_worker_and_the_status_returns_to_not_downloaded() {
        let (ui, _dir) = page_with_session("cancel");
        // a downloader that waits for the flag like the real one polls it
        let wait = |_: ModelChoice, cancel: &AtomicBool| -> Outcome {
            for _ in 0..100 {
                if cancel.load(Ordering::SeqCst) {
                    return Err("download cancelled".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err("never cancelled".into())
        };
        let rx = start(&ui, wait, spawn_thread);
        assert!(ui.get_sub_downloading());
        cancel_download(&ui);
        let f = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|e| panic!("worker did not stop: {e}"));
        // until the worker is confirmed gone a second download is refused
        assert!(ui.get_sub_downloading());
        finish(&ui, f);
        assert!(!ui.get_sub_downloading());
        assert_eq!(ui.get_sub_model_status().as_str(), "Not downloaded", "a cancel is not an error");
        // cancelling with nothing running does nothing
        cancel_download(&ui);
    }

    fn emitting(_: ModelChoice, _: &AtomicBool, p: &dyn Fn(u64)) -> Outcome {
        for b in 0..1000 {
            p(b);
        }
        Err("boom".into())
    }

    #[test]
    fn progress_is_throttled_shown_and_cleared() {
        let (ui, _dir) = page_with_session("progress");
        ui.set_transcript_model_index(3); // small
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = seen.clone();
        let (tx, rx) = mpsc::channel();
        download_via(&ui, ModelChoice::Small, emitting, move |b| s.lock().unwrap().push(b), defer, move |f| {
            let _ = tx.send(f);
        });
        assert_eq!(run_deferred(), 1);
        assert_eq!(seen.lock().unwrap().len(), 1, "1000 reports in a tight loop: one passes the 200 ms throttle");
        // the worker is done but `finish` has not run yet: the guard still holds, so a report shows
        set_progress(&ui, ModelChoice::Small.bytes() / 2);
        assert_eq!(ui.get_transcript_status().as_str(), "Downloading\u{2026} 49 %");
        done(&ui, &rx);
        assert_eq!(ui.get_transcript_status().as_str(), "Download failed: boom", "the percentage clears on failure");
        // cancel clears it too
        let rx = start(&ui, fail, defer);
        set_progress(&ui, 1);
        cancel_download(&ui);
        run_deferred();
        done(&ui, &rx);
        assert!(!ui.get_transcript_status().contains('%'));
    }

    #[test]
    fn only_the_quantised_model_says_it_is_not_verified() {
        let (ui, _dir) = page_with_session("unverified");
        for m in subtitles::ALL {
            ui.set_transcript_model_index(output_ui::model_to_index(m));
            push_settings(&ui);
            assert_eq!(ui.get_transcript_status().contains("not verified yet"), m == ModelChoice::TurboQ5, "{m:?}: {}", ui.get_transcript_status());
        }
    }

    #[test]
    fn nothing_starts_stops_or_changes_while_exporting() {
        let (ui, _dir) = page_with_session("exporting");
        ui.set_exporting(true);
        let rx = start(&ui, never, defer);
        assert_eq!(run_deferred(), 0);
        assert!(rx.try_recv().is_err() && !ui.get_sub_downloading());
        ui.set_exporting(false);
        let _rx = start(&ui, fail, defer);
        ui.set_exporting(true);
        cancel_download(&ui);
        STATE.with(|s| assert!(s.borrow().running.as_ref().is_some_and(|r| !r.cancel.load(Ordering::SeqCst)), "cancel reached the download"));
        // a pick that gets through (a bug in the page) is not stored
        ui.set_out_fps_index(2);
        ui.invoke_output_changed();
        assert_eq!(with_session(|s| s.fps), Some(None));
        assert_eq!(ui.get_out_fps_index(), 0, "the page got the session's value back");
        run_deferred();
    }

    #[test]
    fn a_failure_is_shown_for_its_own_model_only() {
        let (ui, _dir) = page_with_session("owner");
        let rx = start(&ui, fail, defer);
        run_deferred();
        done(&ui, &rx);
        assert_eq!(ui.get_sub_model_status().as_str(), "Download failed: boom");
        ui.set_sub_model_index(1);
        ui.invoke_output_changed();
        assert_eq!(ui.get_sub_model_status().as_str(), "Not downloaded");
        ui.set_sub_model_index(0);
        ui.invoke_output_changed();
        assert_eq!(ui.get_sub_model_status().as_str(), "Download failed: boom");
    }
}
