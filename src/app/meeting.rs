//! Meeting detection without a toolkit: a 2 s poll on a worker feeds the `Tracker`; a detected meeting opens the
//! non-modal prompt, and every start/stop goes through the same `record::start_from`/`stop_from` as REC and F12.
//!
//! Stop rule: only a recording with `Origin::Meeting` is stopped when the meeting ends, and that holds even after
//! detection was turned off mid-recording (polling continues until that recording is over), so it is never stranded.
//! A recording the user started (REC/F12) or an agent started is never stopped here.

use crate::app::record::{start_from, stop_from, Ctx, Host, Origin};
use crate::meeting::tracker::{Event, Tracker};
use crate::meeting::win::{looks_blocked, mean_luma_of_window_excluding, Rect};
use crate::meeting::{decide_action, detect, detector_may_run, Action, Gui, Meeting, MeetingApp, Sources};
use crate::settings::AudioSource;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Work for the UI thread from the meeting workers.
pub type MeetingJob = Box<dyn FnOnce(&dyn MeetingHost) + Send>;
/// Queues a `MeetingJob` on the UI thread; false: the UI is gone.
pub type MeetingPost = Arc<dyn Fn(MeetingJob) -> bool + Send + Sync>;

/// What meeting detection asks of the front end. Every method is called on the UI thread.
pub trait MeetingHost: Host {
    fn exporting(&self) -> bool;
    fn agent_job(&self) -> bool;
    fn meeting_post(&self) -> MeetingPost;
    /// The status line as it stands.
    fn status(&self) -> String;
    /// Opens the prompt for `app` (`prompt_text`, `never_text`), or closes it.
    fn set_prompt(&self, app: Option<MeetingApp>);
    /// Taskbar flash until the window is in front, never taking the focus.
    fn flash(&self, _on: bool) {}
    /// The strip for a meeting recording; its Stop button is the same stop as REC.
    fn show_indicator(&self, app: MeetingApp, ctx: &Ctx) -> Result<(), String>;
    fn indicator_rect(&self) -> Option<Rect>;
    /// The advisory "may be blocking screen capture" banner.
    fn set_capture_warning(&self, text: Option<String>);
    /// The saved choice for `app` becomes Never.
    fn set_never(&self, app: MeetingApp);
}

pub const POLL: Duration = Duration::from_secs(2);
/// The meeting window needs a moment to paint after the recording starts; then 3 samples, 1 s apart.
pub const SAMPLE_DELAY: Duration = Duration::from_secs(5);
pub const SAMPLE_GAP: Duration = Duration::from_secs(1);
pub const SAMPLES: usize = 3;

pub fn capture_warning(app: MeetingApp) -> String {
    crate::i18n::trf("{0} may be blocking screen capture: its window may be black in the recording.", &[&app.label()])
}

/// What the capture check measures and waits with; tests swap in a fake clock so nothing really sleeps.
pub trait Probe: Send + Sync {
    fn luma(&self, hwnd: isize, avoid: Option<Rect>) -> Option<f64>;
    fn sleep(&self, d: Duration);
}

pub struct RealProbe;

impl Probe for RealProbe {
    fn luma(&self, hwnd: isize, avoid: Option<Rect>) -> Option<f64> {
        mean_luma_of_window_excluding(hwnd, avoid)
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// `live` is asked before each sample: a recording that is over is never measured.
/// True only when every one of the samples looks black. A window that cannot be measured (minimised, cloaked, off
/// screen: `None`) or any bright sample means no warning: the check is advisory and must not cry wolf.
pub fn all_blocked(p: &dyn Probe, hwnd: isize, avoid: Option<Rect>, live: &dyn Fn() -> bool) -> bool {
    p.sleep(SAMPLE_DELAY);
    for i in 0..SAMPLES {
        if i > 0 {
            p.sleep(SAMPLE_GAP);
        }
        if !live() || !p.luma(hwnd, avoid).is_some_and(looks_blocked) {
            return false;
        }
    }
    true
}

#[derive(Default)]
pub struct State {
    pub tracker: Tracker,
    /// A Started meeting not acted on yet (the user was recording, busy or exporting); re-evaluated each poll.
    pub pending: Option<MeetingApp>,
    pub prompt: Option<MeetingApp>,
    /// The meeting ended; a meeting-origin recording is stopped once no start/stop is in flight.
    pub stop_due: bool,
    /// Our stop is in flight; its Saved line becomes `Recording saved …` when it lands.
    pub saving: bool,
    pub in_flight: Option<JoinHandle<()>>,
    /// The capture check of the current meeting recording; never joined while it may still be waiting.
    pub sampler: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// None: the real screen; tests inject a fake.
    pub probe: Option<Arc<dyn Probe>>,
}

pub type Shared = Arc<Mutex<State>>;

pub fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn gui(h: &dyn MeetingHost, ctx: &Ctx) -> Gui {
    Gui { recording: h.recording(), busy: ctx.is_busy() || h.busy(), exporting: h.exporting(), agent_job: h.agent_job() }
}

/// The prompt's line.
pub fn prompt_text(a: MeetingApp) -> String {
    // off Windows no window title is read, so a browser holding the mic may be Meet or anything else
    if a == MeetingApp::Meet && !cfg!(windows) {
        return crate::i18n::tr("Your browser is using the microphone (Google Meet?) — Record?").into_owned();
    }
    crate::i18n::trf("Meeting detected ({0}) — Record?", &[&a.label()])
}

/// The prompt's "never again" button.
pub fn never_text(a: MeetingApp) -> String {
    crate::i18n::trf("Never for {0}", &[&a.label()])
}

fn close_prompt(h: &dyn MeetingHost, st: &mut State) {
    if st.prompt.take().is_some() {
        h.flash(false);
    }
    h.set_prompt(None);
}

fn open_prompt(h: &dyn MeetingHost, st: &mut State, app: MeetingApp) {
    st.prompt = Some(app);
    h.set_prompt(Some(app));
    h.flash(true);
}

/// Whether the poll runs: detection may run, or a meeting recording (or our stop of it) still needs the Ended event.
pub fn should_poll(h: &dyn MeetingHost, ctx: &Ctx, st: &State) -> bool {
    detector_may_run(&h.settings()) || ctx.origin() == Some(Origin::Meeting) || st.stop_due || st.saving
}

/// One poll result, on the UI thread.
pub fn step(h: &dyn MeetingHost, ctx: &Ctx, st: &mut State, seen: Option<Meeting>, now: Instant) {
    match st.tracker.poll(seen, now) {
        Some(Event::Started(m)) => st.pending = Some(m.app),
        Some(Event::Ended(_)) => {
            st.pending = None;
            close_prompt(h, st);
            st.stop_due = true;
        }
        None => {}
    }
    if st.stop_due && !ctx.is_busy() {
        st.stop_due = false;
        if ctx.origin() == Some(Origin::Meeting) {
            st.saving = stop_from(h, ctx).is_ok();
        }
    }
    if st.saving && !ctx.is_busy() {
        st.saving = false;
        if let Some(rest) = h.status().strip_prefix(&crate::i18n::trf("Saved {0}", &[&""])) {
            let s = crate::i18n::trf("Recording saved {0}", &[&rest]);
            h.set_status(s);
        }
    }
    // the user started recording or exporting while the prompt was up: ask again once that is over
    if let Some(app) = st.prompt {
        let g = gui(h, ctx);
        if g.recording || g.busy || g.exporting || g.agent_job {
            close_prompt(h, st);
            st.pending = Some(app);
        }
    }
    let Some(app) = st.pending else { return };
    // gone (or replaced) while it waited: nothing to ask about
    if st.tracker.active().map(|m| m.app) != Some(app) {
        st.pending = None;
        return;
    }
    match decide_action(&h.settings(), app, gui(h, ctx)) {
        Action::Ignore => st.pending = None,
        Action::Wait => {}
        Action::Prompt => {
            st.pending = None;
            open_prompt(h, st, app);
        }
        // never silent: the strip is up before capture starts; without it the user is asked instead
        Action::AutoStart => {
            st.pending = None;
            let Some(m) = st.tracker.active().cloned() else { return };
            match h.show_indicator(app, ctx) {
                Ok(()) => begin(h, ctx, st, &m),
                Err(e) => {
                    h.set_status(e);
                    open_prompt(h, st, app);
                }
            }
        }
    }
}

/// Once per meeting recording, off the UI thread, counted from the moment the recording has landed (a slow start must
/// not eat the wait): after a short wait, measure the meeting window (never the strip) and, only if it looks black
/// every time, show the advisory banner. The window and strip rectangle are taken now, at the start request. No lock
/// is held while sampling; a result that outlives its recording (stopped, restarted, someone else's) is dropped.
/// Nothing here can stop or alter the recording.
pub fn arm_capture_check(h: &dyn MeetingHost, ctx: &Ctx, st: &State, m: &Meeting) {
    let Some(hwnd) = m.hwnd else {
        ctx.set_landed(None);
        return;
    };
    let (avoid, app) = (h.indicator_rect(), m.app);
    let probe = st.probe.clone().unwrap_or_else(|| Arc::new(RealProbe));
    let sampler = st.sampler.clone();
    let post = h.meeting_post();
    ctx.set_landed(Some(Box::new(move |h, ctx| {
        h.close_capture_warning();
        let epoch = ctx.next_epoch();
        let (post, ctx) = (post.clone(), ctx.clone());
        let h = std::thread::spawn(move || {
            if !all_blocked(&*probe, hwnd, avoid, &|| ctx.epoch() == epoch) {
                return;
            }
            post(Box::new(move |h| {
                if ctx.epoch() == epoch && ctx.origin() == Some(Origin::Meeting) {
                    h.set_capture_warning(Some(capture_warning(app)));
                }
            }));
        });
        *sampler.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    })));
}

/// Starts the meeting recording (the strip is already up); a refused start takes the strip down again.
pub fn begin(h: &dyn MeetingHost, ctx: &Ctx, st: &mut State, m: &Meeting) {
    // app-only replaces system sound with the meeting app's; the mic stays so the user's own voice is recorded
    let (audio, pid) = if h.settings().meeting_app_audio_only { (Some(AudioSource::Both), Some(m.pid)) } else { (None, None) };
    arm_capture_check(h, ctx, st, m);
    match start_from(h, ctx, Origin::Meeting, audio, None, pid) {
        Ok(()) => {}
        Err(e) => {
            ctx.set_landed(None);
            h.hide_indicator();
            h.set_status(e);
        }
    }
}

/// Record on the prompt: pid from the meeting as it is now (the app may have restarted since Started).
pub fn record(h: &dyn MeetingHost, ctx: &Ctx, st: &mut State) {
    let Some(app) = st.prompt else { return };
    close_prompt(h, st);
    // the gate is re-checked: an export or recording may have begun since the prompt opened (the poll is 2 s apart)
    let g = gui(h, ctx);
    if g.recording || g.busy || g.exporting || g.agent_job {
        st.pending = Some(app);
        return;
    }
    let Some(m) = st.tracker.active().filter(|m| m.app == app).cloned() else { return };
    match h.show_indicator(app, ctx) {
        Ok(()) => begin(h, ctx, st, &m),
        Err(_) if !h.strip_required() => begin(h, ctx, st, &m),
        Err(e) => h.set_status(e),
    }
}

pub fn not_now(h: &dyn MeetingHost, st: &mut State) {
    close_prompt(h, st);
    st.tracker.dismiss();
}

/// Same path as picking Never on the Meetings page: the control index (so the page shows it, without an echo) and the
/// settings save; `read_settings` builds both lists from those indices, so Never also leaves Start automatically.
pub fn never(h: &dyn MeetingHost, ctx: &Ctx, st: &mut State) {
    let Some(app) = st.prompt else { return };
    h.set_never(app);
    if let Err(e) = ctx.persist(h) {
        h.set_status(e);
    }
    not_now(h, st);
}

/// One timer tick: skipped while the previous poll runs; the sources are read on a worker.
pub fn tick(h: &dyn MeetingHost, ctx: &Ctx, shared: &Shared, src: &Arc<dyn Sources + Send + Sync>) {
    let mut st = lock(shared);
    if st.in_flight.is_some() {
        return;
    }
    if !should_poll(h, ctx, &st) {
        if st.prompt.is_some() || st.pending.is_some() || st.tracker.active().is_some() {
            close_prompt(h, &mut st);
            *st = State::default();
        }
        return;
    }
    let (post, ctx, shared2, src) = (h.meeting_post(), ctx.clone(), shared.clone(), src.clone());
    st.in_flight = Some(std::thread::spawn(move || {
        let seen = detect(&*src);
        post(Box::new(move |h| {
            let mut st = lock(&shared2);
            if let Some(h) = st.in_flight.take() {
                let _ = h.join(); // the worker's last act was posting this
            }
            step(h, &ctx, &mut st, seen, Instant::now());
        }));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::record::host_tests::Mem;
    use std::cell::Cell;
    use std::collections::VecDeque;

    const HW: isize = 42;
    const BLACK3: [Option<f64>; 3] = [Some(0.5), Some(1.0), Some(0.0)];

    struct FakeProbe {
        script: Mutex<VecDeque<Option<f64>>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeProbe {
        fn new(script: &[Option<f64>]) -> Arc<FakeProbe> {
            Arc::new(FakeProbe { script: Mutex::new(script.iter().copied().collect()), log: Default::default() })
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Probe for FakeProbe {
        fn luma(&self, _: isize, _: Option<Rect>) -> Option<f64> {
            self.log.lock().unwrap().push("luma".into());
            self.script.lock().unwrap().pop_front().flatten()
        }
        fn sleep(&self, d: Duration) {
            self.log.lock().unwrap().push(format!("sleep {}ms", d.as_millis()));
        }
    }

    thread_local! {
        static PROMPT: Cell<Option<MeetingApp>> = const { Cell::new(None) };
    }

    impl MeetingHost for Mem {
        fn exporting(&self) -> bool {
            false
        }
        fn agent_job(&self) -> bool {
            false
        }
        fn meeting_post(&self) -> MeetingPost {
            Arc::new(|_| false)
        }
        fn status(&self) -> String {
            String::new()
        }
        fn set_prompt(&self, app: Option<MeetingApp>) {
            PROMPT.with(|p| p.set(app));
        }
        fn show_indicator(&self, _: MeetingApp, _: &Ctx) -> Result<(), String> {
            if self.st.borrow().strip { Ok(()) } else { Err("no strip".into()) }
        }
        fn indicator_rect(&self) -> Option<Rect> {
            None
        }
        fn set_capture_warning(&self, _: Option<String>) {}
        fn set_never(&self, _: MeetingApp) {}
    }

    #[test]
    fn the_rule_is_all_three_black_and_waits_before_the_first_sample() {
        let b = |s: &[Option<f64>]| {
            let p = FakeProbe::new(s);
            (all_blocked(&*p, HW, None, &|| true), p.log())
        };
        let (w, log) = b(&BLACK3);
        assert!(w);
        assert_eq!(log, ["sleep 5000ms", "luma", "sleep 1000ms", "luma", "sleep 1000ms", "luma"]);
        assert!(!b(&[Some(0.5), Some(1.0), Some(2.0)]).0, "2.0 is not black");
        assert!(!b(&[Some(9.0), Some(0.0), Some(0.0)]).0, "bright first");
        assert!(!b(&[Some(0.0), Some(9.0), Some(0.0)]).0, "bright middle");
        assert!(!b(&[Some(0.0), Some(0.0), Some(9.0)]).0, "bright last: 2 of 3 is not enough");
        assert!(!b(&[None, Some(0.0), Some(0.0)]).0, "unmeasurable first");
        assert!(!b(&[Some(0.0), None, Some(0.0)]).0, "unmeasurable middle");
        assert!(!b(&[Some(0.0), Some(0.0), None]).0, "unmeasurable last");
        assert!(!b(&[]).0);
        let (w, log) = b(&[Some(9.0)]);
        assert!(!w);
        assert_eq!(log, ["sleep 5000ms", "luma"], "stops sampling at the first bright sample");
    }

    #[test]
    fn prompt_then_record_starts_once() {
        let h = Mem::new();
        h.st.borrow_mut().strip = true;
        let (start, counts) = crate::app::record::testkit::engine();
        let ctx = Ctx::with_engine(start, crate::app::record::testkit::no_persist);
        let mut st = State::default();
        let m = Meeting { app: MeetingApp::Zoom, pid: 5, hwnd: None };
        // the prompt as `step` opens it, with the meeting still tracked
        st.tracker.poll(Some(m.clone()), Instant::now());
        st.tracker.poll(Some(m.clone()), Instant::now() + Duration::from_secs(2));
        open_prompt(&h, &mut st, MeetingApp::Zoom);
        assert_eq!(PROMPT.with(Cell::get), Some(MeetingApp::Zoom));
        record(&h, &ctx, &mut st);
        record(&h, &ctx, &mut st); // the prompt is gone: a second click does nothing
        h.pump(|s| s.recording && !s.busy);
        assert_eq!((counts.starts(), ctx.origin(), PROMPT.with(Cell::get)), (1, Some(Origin::Meeting), None));
    }

    fn prompted(h: &Mem, st: &mut State, app: MeetingApp) {
        let m = Meeting { app, pid: 5, hwnd: None };
        st.tracker.poll(Some(m.clone()), Instant::now());
        st.tracker.poll(Some(m), Instant::now() + Duration::from_secs(2));
        open_prompt(h, st, app);
    }

    /// Where there is no strip (Linux) the user's own Record still records; where there is one it must be up.
    #[test]
    fn record_without_a_strip_starts_only_where_there_is_none() {
        for (required, starts) in [(true, 0), (false, 1)] {
            let h = Mem::new();
            h.st.borrow_mut().no_strip_here = !required;
            let (start, counts) = crate::app::record::testkit::engine();
            let ctx = Ctx::with_engine(start, crate::app::record::testkit::no_persist);
            let mut st = State::default();
            prompted(&h, &mut st, MeetingApp::Zoom);
            record(&h, &ctx, &mut st);
            if starts == 1 {
                h.pump(|s| s.recording && !s.busy);
            }
            assert_eq!(counts.starts(), starts, "strip required: {required}");
        }
    }

    #[test]
    fn a_browser_prompt_says_the_site_is_unknown_off_windows() {
        assert_eq!(prompt_text(MeetingApp::Meet).contains("browser"), !cfg!(windows));
        assert_eq!(prompt_text(MeetingApp::Zoom), "Meeting detected (Zoom) — Record?");
    }
}
