//! Meeting detection glue: a 2 s poll on a worker feeds the `Tracker`; a detected meeting opens the non-modal prompt,
//! and every start/stop goes through the same `record::start_from`/`stop_from` as REC and F12.
//!
//! Stop rule: only a recording with `Origin::Meeting` is stopped when the meeting ends, and that holds even after
//! detection was turned off mid-recording (polling continues until that recording is over), so it is never stranded.
//! A recording the user started (REC/F12) or an agent started is never stopped here.

use super::indicator;
use super::record::{start_from, stop_from, stop_when_ready, Ctx, Origin};
use super::set_status;
use super::settings::read_settings;
use crate::App;
#[cfg(all(not(test), windows))]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recorder::meeting::tracker::{Event, Tracker};
use recorder::meeting::win::{looks_blocked, mean_luma_of_window_excluding, Rect, WinSources};
use recorder::meeting::{decide_action, detect, detector_may_run, Action, Gui, Meeting, MeetingApp, Sources};
use recorder::settings::AudioSource;
use slint::{ComponentHandle, Timer, TimerMode};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
#[cfg(all(not(test), windows))]
use windows::Win32::Foundation::HWND;
#[cfg(all(not(test), windows))]
use windows::Win32::UI::WindowsAndMessaging::{FlashWindowEx, FLASHWINFO, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY};

const POLL: Duration = Duration::from_secs(2);
/// The meeting window needs a moment to paint after the recording starts; then 3 samples, 1 s apart.
const SAMPLE_DELAY: Duration = Duration::from_secs(5);
const SAMPLE_GAP: Duration = Duration::from_secs(1);
const SAMPLES: usize = 3;

pub fn capture_warning(app: MeetingApp) -> String {
    format!("{} may be blocking screen capture: its window may be black in the recording.", app.label())
}

/// What the capture check measures and waits with; tests swap in a fake clock so nothing really sleeps.
trait Probe: Send + Sync {
    fn luma(&self, hwnd: isize, avoid: Option<Rect>) -> Option<f64>;
    fn sleep(&self, d: Duration);
}

struct RealProbe;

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
fn all_blocked(p: &dyn Probe, hwnd: isize, avoid: Option<Rect>, live: &dyn Fn() -> bool) -> bool {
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
struct State {
    tracker: Tracker,
    /// A Started meeting not acted on yet (the user was recording, busy or exporting); re-evaluated each poll.
    pending: Option<MeetingApp>,
    prompt: Option<MeetingApp>,
    /// The meeting ended; a meeting-origin recording is stopped once no start/stop is in flight.
    stop_due: bool,
    /// Our stop is in flight; its Saved line becomes `Recording saved …` when it lands.
    saving: bool,
    in_flight: Option<JoinHandle<()>>,
    /// The capture check of the current meeting recording; never joined while it may still be waiting.
    sampler: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// None: the real screen; tests inject a fake.
    probe: Option<Arc<dyn Probe>>,
}

type Shared = Arc<Mutex<State>>;

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn gui(ui: &App, ctx: &Ctx) -> Gui {
    Gui { recording: ui.get_recording(), busy: ctx.is_busy() || ui.get_busy(), exporting: ui.get_exporting(), agent_job: super::mcp::agent_job_running() }
}

fn close_prompt(ui: &App, st: &mut State) {
    if st.prompt.take().is_some() {
        flash(ui, false);
    }
    ui.set_meeting_prompt_open(false);
}

fn open_prompt(ui: &App, st: &mut State, app: MeetingApp) {
    st.prompt = Some(app);
    ui.set_meeting_prompt_text(format!("Meeting detected ({}) — Record?", app.label()).into());
    ui.set_meeting_never_text(format!("Never for {}", app.label()).into());
    ui.set_meeting_prompt_open(true);
    flash(ui, true);
}

/// Tests record the calls instead of touching the OS.
#[cfg(test)]
fn flash(_: &App, on: bool) {
    tests::FLASHES.with(|f| f.borrow_mut().push(on));
}

/// `on`: taskbar flash until the window is in front, never taking the focus; off: stop it. Nothing for a window
/// without a Win32 handle.
#[cfg(all(not(test), windows))]
fn flash(ui: &App, on: bool) {
    let Ok(h) = ui.window().window_handle().window_handle().map(|h| h.as_raw()) else { return };
    if let RawWindowHandle::Win32(w) = h {
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: HWND(w.hwnd.get() as _),
            dwFlags: if on { FLASHW_TRAY | FLASHW_TIMERNOFG } else { FLASHW_STOP },
            uCount: 0,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }
}

/// Off Windows there is no taskbar flash (the meeting prompt itself is the notice).
#[cfg(all(not(test), not(windows)))]
fn flash(_: &App, _on: bool) {}

/// Whether the poll runs: detection may run, or a meeting recording (or our stop of it) still needs the Ended event.
fn should_poll(ui: &App, ctx: &Ctx, st: &State) -> bool {
    detector_may_run(&read_settings(ui)) || ctx.origin() == Some(Origin::Meeting) || st.stop_due || st.saving
}

/// One poll result, on the UI thread.
fn step(ui: &App, ctx: &Ctx, st: &mut State, seen: Option<Meeting>, now: Instant) {
    match st.tracker.poll(seen, now) {
        Some(Event::Started(m)) => st.pending = Some(m.app),
        Some(Event::Ended(_)) => {
            st.pending = None;
            close_prompt(ui, st);
            st.stop_due = true;
        }
        None => {}
    }
    if st.stop_due && !ctx.is_busy() {
        st.stop_due = false;
        if ctx.origin() == Some(Origin::Meeting) {
            st.saving = stop_from(ui, ctx).is_ok();
        }
    }
    if st.saving && !ctx.is_busy() {
        st.saving = false;
        if let Some(rest) = ui.get_status().strip_prefix("Saved ") {
            let s = format!("Recording saved {rest}");
            set_status(ui, s);
        }
    }
    // the user started recording or exporting while the prompt was up: ask again once that is over
    if let Some(app) = st.prompt {
        let g = gui(ui, ctx);
        if g.recording || g.busy || g.exporting || g.agent_job {
            close_prompt(ui, st);
            st.pending = Some(app);
        }
    }
    let Some(app) = st.pending else { return };
    // gone (or replaced) while it waited: nothing to ask about
    if st.tracker.active().map(|m| m.app) != Some(app) {
        st.pending = None;
        return;
    }
    match decide_action(&read_settings(ui), app, gui(ui, ctx)) {
        Action::Ignore => st.pending = None,
        Action::Wait => {}
        Action::Prompt => {
            st.pending = None;
            open_prompt(ui, st, app);
        }
        // never silent: the strip is up before capture starts; without it the user is asked instead
        Action::AutoStart => {
            st.pending = None;
            let Some(m) = st.tracker.active().cloned() else { return };
            match show_indicator(ui, ctx, app) {
                Ok(()) => begin(ui, ctx, st, &m),
                Err(e) => {
                    set_status(ui, e);
                    open_prompt(ui, st, app);
                }
            }
        }
    }
}

/// The strip for a meeting recording; its Stop button is the same `stop_from` as REC.
fn show_indicator(ui: &App, ctx: &Ctx, app: MeetingApp) -> Result<(), String> {
    let (weak, ctx) = (ui.as_weak(), ctx.clone());
    indicator::show(
        app,
        Box::new(move || {
            if let Some(ui) = weak.upgrade() {
                stop_when_ready(&ui, &ctx);
            }
        }),
    )
    .map(|_| ())
}

/// Once per meeting recording, off the UI thread, counted from the moment the recording has landed (a slow start must
/// not eat the wait): after a short wait, measure the meeting window (never the strip) and, only if it looks black
/// every time, show the advisory banner. The window and strip rectangle are taken now, at the start request. No lock
/// is held while sampling; a result that outlives its recording (stopped, restarted, someone else's) is dropped.
/// Nothing here can stop or alter the recording.
fn arm_capture_check(ui: &App, ctx: &Ctx, st: &State, m: &Meeting) {
    let Some(hwnd) = m.hwnd else {
        ctx.set_landed(None);
        return;
    };
    let (avoid, app) = (indicator::rect(), m.app);
    let probe = st.probe.clone().unwrap_or_else(|| Arc::new(RealProbe));
    let sampler = st.sampler.clone();
    let weak = ui.as_weak();
    ctx.set_landed(Some(Box::new(move |_, ctx| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_capture_warning_open(false);
        let epoch = ctx.next_epoch();
        let (weak, ctx) = (ui.as_weak(), ctx.clone());
        let h = std::thread::spawn(move || {
            if !all_blocked(&*probe, hwnd, avoid, &|| ctx.epoch() == epoch) {
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ctx.epoch() == epoch && ctx.origin() == Some(Origin::Meeting) {
                    ui.set_capture_warning_text(capture_warning(app).into());
                    ui.set_capture_warning_open(true);
                }
            });
        });
        *sampler.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    })));
}

/// Starts the meeting recording (the strip is already up); a refused start takes the strip down again.
fn begin(ui: &App, ctx: &Ctx, st: &mut State, m: &Meeting) {
    // app-only replaces system sound with the meeting app's; the mic stays so the user's own voice is recorded
    let (audio, pid) = if read_settings(ui).meeting_app_audio_only { (Some(AudioSource::Both), Some(m.pid)) } else { (None, None) };
    arm_capture_check(ui, ctx, st, m);
    match start_from(ui, ctx, Origin::Meeting, audio, None, pid) {
        Ok(()) => {}
        Err(e) => {
            ctx.set_landed(None);
            indicator::hide();
            set_status(ui, e);
        }
    }
}

/// Record on the prompt: pid from the meeting as it is now (the app may have restarted since Started).
fn record(ui: &App, ctx: &Ctx, st: &mut State) {
    let Some(app) = st.prompt else { return };
    close_prompt(ui, st);
    // the gate is re-checked: an export or recording may have begun since the prompt opened (the poll is 2 s apart)
    let g = gui(ui, ctx);
    if g.recording || g.busy || g.exporting || g.agent_job {
        st.pending = Some(app);
        return;
    }
    let Some(m) = st.tracker.active().filter(|m| m.app == app).cloned() else { return };
    match show_indicator(ui, ctx, app) {
        Ok(()) => begin(ui, ctx, st, &m),
        Err(e) => set_status(ui, e),
    }
}

fn not_now(ui: &App, st: &mut State) {
    close_prompt(ui, st);
    st.tracker.dismiss();
}

/// Same path as picking Never on the Meetings page: the control index (so the page shows it, without an echo) and the
/// settings save; `read_settings` builds both lists from those indices, so Never also leaves Start automatically.
fn never(ui: &App, ctx: &Ctx, st: &mut State) {
    let Some(app) = st.prompt else { return };
    match app {
        MeetingApp::Teams => ui.set_meeting_teams_index(2),
        MeetingApp::Zoom => ui.set_meeting_zoom_index(2),
        MeetingApp::Meet => ui.set_meeting_meet_index(2),
    }
    if let Err(e) = ctx.persist(ui) {
        set_status(ui, e);
    }
    not_now(ui, st);
}

/// One timer tick: skipped while the previous poll runs; the sources are read on a worker.
fn tick(ui: &App, ctx: &Ctx, shared: &Shared, src: &Arc<dyn Sources + Send + Sync>) {
    let mut st = lock(shared);
    if st.in_flight.is_some() {
        return;
    }
    if !should_poll(ui, ctx, &st) {
        if st.prompt.is_some() || st.pending.is_some() || st.tracker.active().is_some() {
            close_prompt(ui, &mut st);
            *st = State::default();
        }
        return;
    }
    let (weak, ctx, shared2, src) = (ui.as_weak(), ctx.clone(), shared.clone(), src.clone());
    st.in_flight = Some(std::thread::spawn(move || {
        let seen = detect(&*src);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let mut st = lock(&shared2);
            if let Some(h) = st.in_flight.take() {
                let _ = h.join(); // the worker's last act was posting this
            }
            step(&ui, &ctx, &mut st, seen, Instant::now());
        });
    }));
}

fn wire_with(ui: &App, ctx: &Ctx, src: Arc<dyn Sources + Send + Sync>) -> (Timer, Shared) {
    let shared: Shared = Default::default();
    let cb = |f: fn(&App, &Ctx, &mut State)| {
        let (weak, ctx, shared) = (ui.as_weak(), ctx.clone(), shared.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui, &ctx, &mut lock(&shared));
            }
        }
    };
    ui.on_meeting_record(cb(record));
    ui.on_meeting_not_now(cb(|ui, _, st| not_now(ui, st)));
    ui.on_meeting_never(cb(never));
    let timer = Timer::default();
    let (weak, ctx, sh) = (ui.as_weak(), ctx.clone(), shared.clone());
    timer.start(TimerMode::Repeated, POLL, move || {
        if let Some(ui) = weak.upgrade() {
            tick(&ui, &ctx, &sh, &src);
        }
    });
    (timer, shared)
}

/// Wires the prompt and the 2 s poll; the timer must live as long as the UI runs.
pub fn wire(ui: &App, ctx: &Ctx) -> Timer {
    wire_with(ui, ctx, Arc::new(WinSources)).0
}

#[cfg(test)]
mod tests {
    use super::super::record::fake::{pump_until, TempDir};
    use super::super::{settings, test_support};
    use super::*;
    use recorder::engine::Recorder;
    use recorder::meeting::{MicUser, Proc, Win};
    use recorder::settings::Settings;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    thread_local! {
        pub(super) static FLASHES: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
        static PERSISTS: Cell<usize> = const { Cell::new(0) };
    }
    fn count_persist(_: &dyn super::super::record::Host) -> Result<bool, String> {
        PERSISTS.with(|p| p.set(p.get() + 1));
        Ok(true)
    }

    struct Fake(Arc<AtomicUsize>, Arc<AtomicBool>);
    impl Recorder for Fake {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.0.fetch_add(1, SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            !self.1.load(SeqCst)
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    /// (audio, loopback_pid) of each start.
    type Starts = Arc<Mutex<Vec<(AudioSource, Option<u32>)>>>;

    struct H {
        ui: App,
        ctx: Ctx,
        st: State,
        t0: Instant,
        n: u64,
        starts: Starts,
        stops: Arc<AtomicUsize>,
        /// the running fake capture reports dead; the next start fails
        dead: Arc<AtomicBool>,
        fail_start: Arc<AtomicBool>,
        _dir: TempDir,
        probes: Vec<Arc<FakeProbe>>,
        /// a start waits here until the test sends
        hold: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    }

    impl H {
        fn new() -> H {
            test_support::install_platform();
            let ui = App::new().expect("app");
            let dir = TempDir::new("meeting");
            ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
            ui.set_after_record_index(2);
            ui.set_meeting_detect(true);
            settings::set_notice_seen(true);
            let (starts, stops): (Starts, Arc<AtomicUsize>) = Default::default();
            let (dead, fail_start): (Arc<AtomicBool>, Arc<AtomicBool>) = Default::default();
            let hold: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>> = Default::default();
            let (s2, st2, d2, f2, hold2) = (starts.clone(), stops.clone(), dead.clone(), fail_start.clone(), hold.clone());
            indicator::fake::install();
            let ctx = Ctx::with_engine(
                Arc::new(move |s: &Settings, _: &std::path::Path| {
                    lock_v(&s2).push((s.audio, s.loopback_pid));
                    let gate = lock_v(&hold2).take();
                    if let Some(rx) = gate {
                        rx.recv_timeout(Duration::from_secs(10)).expect("start never released");
                    }
                    if f2.load(SeqCst) {
                        return Err("fake start failed".into());
                    }
                    Ok(Box::new(Fake(st2.clone(), d2.clone())) as Box<dyn Recorder>)
                }),
                count_persist,
            );
            H { ui, ctx, st: State::default(), t0: Instant::now(), n: 0, starts, stops, dead, fail_start, _dir: dir, probes: Vec::new(), hold }
        }
        /// One poll 2 s after the previous one.
        fn poll(&mut self, seen: Option<Meeting>) {
            self.n += 2;
            step(&self.ui, &self.ctx, &mut self.st, seen, self.t0 + Duration::from_secs(self.n));
        }
        fn polls(&mut self, seen: Option<Meeting>, k: usize) {
            for _ in 0..k {
                self.poll(seen.clone());
            }
        }
        fn open(&self) -> bool {
            self.ui.get_meeting_prompt_open()
        }
        fn record(&mut self) {
            record(&self.ui, &self.ctx, &mut self.st);
        }
        fn settle(&self) {
            pump_until(|| !self.ctx.is_busy());
        }
        fn starts(&self) -> Vec<(AudioSource, Option<u32>)> {
            lock_v(&self.starts).clone()
        }
        /// Polls with the meeting gone until Ended has been handled and any stop finished.
        fn end(&mut self) {
            self.polls(None, 7);
            self.settle();
            self.poll(None);
        }
    }

    fn lock_v<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn zoom(pid: u32) -> Option<Meeting> {
        Some(Meeting { app: MeetingApp::Zoom, pid, hwnd: None })
    }

    #[test]
    fn prompt_then_record_starts_once_with_meeting_origin_and_pid_at_click() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.poll(zoom(1));
        assert!(!h.open(), "one sighting is not a meeting");
        h.poll(zoom(1));
        assert!(h.open());
        assert_eq!(h.ui.get_meeting_prompt_text(), "Meeting detected (Zoom) — Record?");
        assert_eq!(h.ui.get_meeting_never_text(), "Never for Zoom");
        assert!(h.starts().is_empty(), "the prompt itself never starts anything");
        h.poll(zoom(77)); // Zoom restarted while the prompt was up
        h.record();
        h.settle();
        assert!(!h.open());
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        assert_eq!(h.starts(), vec![(AudioSource::Both, Some(77))]);
        h.record();
        assert_eq!(h.starts().len(), 1, "a second Record without a prompt does nothing");
    }

    #[test]
    fn record_audio_for_each_saved_source_and_app_only_setting() {
        let _g = test_support::pump_lock();
        use AudioSource::*;
        // saved audio index (None, System, Mic, Both) x app-only -> (audio, pid) of the start
        for (i, saved) in [None, System, Mic, Both].into_iter().enumerate() {
            for app_only in [true, false] {
                let mut h = H::new();
                h.ui.set_meeting_audio_only(app_only);
                h.ui.set_audio_index(i as i32);
                h.polls(zoom(5), 2);
                h.record();
                h.settle();
                let want = if app_only { (Both, Some(5)) } else { (saved, Option::None) };
                assert_eq!(h.starts(), vec![want], "saved {saved:?} app_only {app_only}");
            }
        }
    }

    #[test]
    fn meeting_end_stops_meeting_recording_and_says_saved() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        h.record();
        h.settle();
        h.polls(zoom(5), 3);
        assert_eq!(h.stops.load(SeqCst), 0);
        h.end();
        assert_eq!(h.stops.load(SeqCst), 1);
        assert!(!h.ui.get_recording());
        assert!(h.ui.get_status().starts_with("Recording saved "), "{}", h.ui.get_status());
    }

    #[test]
    fn meeting_end_never_stops_a_user_recording() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        not_now(&h.ui, &mut h.st);
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        h.end();
        assert_eq!(h.stops.load(SeqCst), 0);
        assert_eq!(h.ctx.origin(), Some(Origin::User));
        // and while the user records, a new meeting does not prompt
        h.polls(zoom(5), 3);
        assert!(!h.open());
    }

    #[test]
    fn not_now_is_not_reprompted_until_the_meeting_ends() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        not_now(&h.ui, &mut h.st);
        assert!(!h.open());
        h.polls(zoom(5), 20);
        assert!(!h.open(), "re-prompted during the same meeting");
        h.end();
        h.polls(zoom(5), 2);
        assert!(h.open(), "a new meeting must prompt again");
        assert!(h.starts().is_empty());
    }

    #[test]
    fn never_writes_the_setting_and_does_not_prompt_again() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_meeting_zoom_index(1); // Start automatically; the strip cannot open, so it asks
        indicator::fake::fail_to_open(true);
        h.polls(zoom(5), 2);
        assert!(h.open());
        let before = PERSISTS.with(Cell::get);
        never(&h.ui, &h.ctx, &mut h.st);
        assert!(!h.open());
        assert_eq!(PERSISTS.with(Cell::get), before + 1, "Never must be saved");
        let s = read_settings(&h.ui);
        assert_eq!((s.meeting_never, s.meeting_auto), (vec![MeetingApp::Zoom], vec![]));
        assert_eq!(h.ui.get_meeting_zoom_index(), 2, "the Meetings page shows Never");
        h.end();
        h.polls(zoom(5), 3);
        assert!(!h.open(), "Never must win over a later meeting");
        assert!(h.starts().is_empty());
    }

    #[test]
    fn blocked_while_exporting_then_prompts() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_exporting(true);
        h.polls(zoom(5), 4);
        assert!(!h.open());
        h.ui.set_exporting(false);
        h.poll(zoom(5));
        assert!(h.open(), "the meeting is still on once the export ends: ask");
    }

    #[test]
    fn ended_clears_a_pending_blocked_meeting() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_exporting(true);
        h.polls(zoom(5), 2);
        h.polls(None, 6); // the meeting ends while the export runs
        h.ui.set_exporting(false);
        h.polls(None, 3);
        assert!(!h.open(), "stale prompt for a meeting that is over");
    }

    #[test]
    fn meeting_gone_while_blocked_does_not_prompt() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_exporting(true);
        h.polls(zoom(5), 2);
        h.st.tracker = Tracker::new(); // the tracker no longer has it, before any Ended reached us
        h.ui.set_exporting(false);
        h.poll(None);
        assert!(!h.open());
    }

    #[test]
    fn notice_unseen_or_detection_off_never_prompts() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        settings::set_notice_seen(false);
        h.polls(zoom(5), 3);
        assert!(!h.open(), "prompted before the notice was acknowledged");
        h.end();
        settings::set_notice_seen(true);
        h.ui.set_meeting_detect(false);
        h.polls(zoom(5), 3);
        assert!(!h.open());
    }

    #[test]
    fn detection_off_mid_recording_still_stops_on_ended() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        h.record();
        h.settle();
        h.ui.set_meeting_detect(false);
        assert!(should_poll(&h.ui, &h.ctx, &h.st), "polling must go on while a meeting recording runs");
        h.end();
        assert_eq!(h.stops.load(SeqCst), 1);
        assert!(!should_poll(&h.ui, &h.ctx, &h.st));
    }

    #[test]
    fn ended_while_meeting_start_in_flight_still_stops_it() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        h.record(); // start worker not landed yet: busy, no origin
        h.polls(None, 7);
        assert_eq!(h.stops.load(SeqCst), 0);
        h.settle();
        h.poll(None);
        h.settle();
        assert_eq!(h.stops.load(SeqCst), 1, "meeting recording stranded after an early end");
    }

    #[test]
    fn prompt_closes_when_meeting_ends_unanswered() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        assert!(h.open());
        h.polls(None, 7);
        assert!(!h.open());
        h.record();
        assert!(h.starts().is_empty());
    }

    #[test]
    fn prompt_closed_when_the_user_gets_busy_and_asked_again_after() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        assert!(h.open());
        h.ui.set_exporting(true);
        h.poll(zoom(5));
        assert!(!h.open(), "prompt left up while an export runs");
        h.ui.set_exporting(false);
        h.poll(zoom(5));
        assert!(h.open(), "the meeting is still on: ask again");
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        h.poll(zoom(5));
        assert!(!h.open(), "prompt left up over a user recording");
        h.record();
        assert_eq!(h.starts().len(), 1, "only the user's recording");
    }

    #[test]
    fn taskbar_flash_starts_with_the_prompt_and_stops_when_it_closes() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        FLASHES.with(|f| f.borrow_mut().clear());
        h.polls(zoom(5), 2);
        not_now(&h.ui, &mut h.st);
        not_now(&h.ui, &mut h.st);
        h.end();
        h.polls(zoom(5), 2);
        h.polls(None, 7); // closed by Ended
        assert_eq!(FLASHES.with(|f| f.borrow().clone()), [true, false, true, false]);
    }

    use super::indicator::fake;

    fn auto(h: &H) {
        h.ui.set_meeting_zoom_index(1);
    }

    #[test]
    fn meeting_prompt_and_auto_start_refuse_while_an_update_installs() {
        let _g = test_support::pump_lock();
        super::super::update::set_pending_for_test(true);
        let mut h = H::new();
        h.polls(zoom(5), 2);
        assert!(h.open(), "asks as usual");
        h.record();
        assert!(h.starts().is_empty() && !h.ctx.is_busy());
        assert_eq!(h.ui.get_status().as_str(), super::super::update::UPDATING);
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        assert!(h.starts().is_empty() && !h.ctx.is_busy() && !indicator::is_shown());
        super::super::update::set_pending_for_test(false);
    }

    #[test]
    fn auto_app_starts_without_prompt_and_shows_indicator_before_capture() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.poll(zoom(5));
        assert!(fake::log().is_empty());
        h.poll(zoom(5));
        assert!(!h.open(), "auto-start must not ask");
        assert_eq!(fake::log(), ["open Zoom"], "the strip is up as the start is requested");
        assert!(!h.ui.get_recording(), "capture has not landed yet");
        h.settle();
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        assert_eq!(h.starts(), vec![(AudioSource::Both, Some(5))]);
        assert!(indicator::is_shown());
        assert_eq!(fake::last_set().unwrap().0, "Recording meeting (Zoom)");
    }

    #[test]
    fn auto_start_uses_the_saved_audio_when_not_app_only() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.ui.set_meeting_audio_only(false);
        h.ui.set_audio_index(2); // Mic
        h.polls(zoom(8), 2);
        h.settle();
        assert_eq!(h.starts(), vec![(AudioSource::Mic, None)]);
    }

    #[test]
    fn prompted_record_also_shows_the_indicator() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.polls(zoom(5), 2);
        assert!(fake::log().is_empty(), "the prompt alone shows no strip");
        h.record();
        h.settle();
        assert_eq!(fake::log(), ["open Zoom"]);
        assert!(indicator::is_shown());
    }

    #[test]
    fn indicator_hidden_when_the_user_stops() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        stop_from(&h.ui, &h.ctx).unwrap(); // what REC and F12 call
        h.settle();
        assert!(!indicator::is_shown());
        assert_eq!(fake::log(), ["open Zoom", "hide"]);
    }

    #[test]
    fn indicator_hidden_when_the_meeting_ends() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        h.polls(zoom(5), 3);
        assert!(indicator::is_shown());
        h.end();
        assert_eq!(h.stops.load(SeqCst), 1);
        assert_eq!(fake::log(), ["open Zoom", "hide"]);
    }

    #[test]
    fn indicator_hidden_when_the_capture_dies() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        h.dead.store(true, SeqCst);
        super::super::record::tick(&h.ui, &h.ctx);
        h.settle();
        assert!(!h.ui.get_recording());
        assert!(!indicator::is_shown(), "strip left up after the capture died");
    }

    #[test]
    fn indicator_hidden_when_the_start_fails() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.fail_start.store(true, SeqCst);
        h.polls(zoom(5), 2);
        h.settle();
        assert!(!h.ui.get_recording());
        assert!(!indicator::is_shown(), "strip left up after a failed start");
        assert_eq!(fake::log(), ["open Zoom", "hide"]);
        assert!(h.ui.get_status().contains("fake start failed"));
    }

    #[test]
    fn indicator_hidden_on_shutdown() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        h.ctx.shutdown(&h.ui);
        assert!(!indicator::is_shown());
        assert_eq!(h.stops.load(SeqCst), 1);
    }

    #[test]
    fn stop_button_on_the_indicator_stops_the_recording() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        fake::press_stop();
        h.settle();
        assert_eq!(h.stops.load(SeqCst), 1);
        assert!(!h.ui.get_recording());
        assert!(!indicator::is_shown());
    }

    #[test]
    fn indicator_that_cannot_be_created_falls_back_to_the_prompt() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        fake::fail_to_open(true);
        h.polls(zoom(5), 2);
        h.settle();
        assert!(h.open(), "auto-start without a strip must ask instead");
        assert!(h.starts().is_empty(), "recorded without an indicator");
        assert!(h.ui.get_status().contains("recording indicator"));
        h.record(); // Record with a broken strip: still no recording
        h.settle();
        assert!(h.starts().is_empty());
        assert!(!indicator::is_shown());
    }

    #[test]
    fn a_meeting_start_without_a_strip_is_refused() {
        let _g = test_support::pump_lock();
        let h = H::new();
        assert!(start_from(&h.ui, &h.ctx, Origin::Meeting, None, None, None).is_err());
        h.settle();
        assert!(h.starts().is_empty());
        assert!(!h.ctx.is_busy());
    }

    #[test]
    fn never_wins_over_auto_and_the_unseen_notice_blocks_auto() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_meeting_zoom_index(2); // Never
        h.polls(zoom(5), 4);
        assert!(!h.open() && fake::log().is_empty() && h.starts().is_empty());
        h.end();
        auto(&h);
        settings::set_notice_seen(false);
        h.polls(zoom(5), 4);
        assert!(!h.open() && fake::log().is_empty() && h.starts().is_empty(), "auto-start before the notice was seen");
    }

    #[test]
    fn auto_start_waits_while_busy_exporting_or_recording_then_starts() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.ui.set_exporting(true);
        h.polls(zoom(5), 4);
        assert!(fake::log().is_empty() && h.starts().is_empty() && !h.open());
        h.ui.set_exporting(false);
        h.ui.set_recording(true); // the user's own recording
        h.poll(zoom(5));
        assert!(fake::log().is_empty() && h.starts().is_empty());
        h.ui.set_recording(false);
        h.poll(zoom(5));
        h.settle();
        assert_eq!(fake::log(), ["open Zoom"]);
        assert_eq!(h.starts().len(), 1);
    }

    #[test]
    fn auto_start_and_record_wait_while_an_agent_job_runs() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        super::super::mcp::set_agent_job_for_test(&h.ctx, true);
        h.polls(zoom(5), 4);
        assert!(fake::log().is_empty() && h.starts().is_empty() && !h.open(), "auto-start ran during an agent job");
        super::super::mcp::set_agent_job_for_test(&h.ctx, false);
        h.poll(zoom(5));
        h.settle();
        assert_eq!(h.starts().len(), 1, "the meeting is still on once the job ends: start");
        let mut h = H::new();
        h.polls(zoom(5), 2);
        assert!(h.open());
        super::super::mcp::set_agent_job_for_test(&h.ctx, true);
        h.record();
        h.settle();
        assert!(h.starts().is_empty(), "Record started during an agent job");
    }

    #[test]
    fn detection_off_mid_recording_keeps_the_indicator_until_the_meeting_ends() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        h.ui.set_meeting_detect(false);
        h.polls(zoom(5), 3);
        assert!(indicator::is_shown());
        h.end();
        assert!(!indicator::is_shown());
        assert_eq!(h.stops.load(SeqCst), 1);
    }

    #[test]
    fn two_meetings_in_a_row_each_get_a_strip() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        for _ in 0..2 {
            h.polls(zoom(5), 2);
            h.settle();
            h.end();
        }
        assert_eq!(fake::log(), ["open Zoom", "hide", "open Zoom", "hide"]);
        assert_eq!(h.starts().len(), 2);
        assert_eq!(h.stops.load(SeqCst), 2);
    }

    #[test]
    fn the_strip_keeps_time_while_recording() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        std::thread::sleep(Duration::from_millis(1100));
        super::super::record::tick(&h.ui, &h.ctx);
        let shown = fake::last_set().unwrap().1;
        assert!(shown == "00:00:01" || shown == "00:00:02", "{shown}");
    }

    #[test]
    fn stop_on_the_strip_while_the_start_is_in_flight_applies_when_it_lands() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2); // start requested, not landed
        assert!(h.ctx.is_busy() && !h.ui.get_recording());
        fake::press_stop();
        assert!(h.ctx.stop_requested(None), "the click was dropped");
        assert!(h.ui.get_status().contains("Stop will apply when ready"));
        h.settle();
        assert_eq!(h.stops.load(SeqCst), 1, "the stop was not honoured once the start landed");
        assert!(!h.ui.get_recording() && !indicator::is_shown());
        assert!(!h.ctx.stop_requested(None));
    }

    #[test]
    fn a_failed_start_forgets_the_pending_stop() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.fail_start.store(true, SeqCst);
        h.polls(zoom(5), 2);
        fake::press_stop();
        assert!(h.ctx.stop_requested(None));
        h.settle();
        assert!(!h.ctx.stop_requested(None), "stale stop request survived a failed start");
        h.fail_start.store(false, SeqCst);
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        assert!(h.ui.get_recording(), "a later recording was stopped by a stale request");
        assert_eq!(h.stops.load(SeqCst), 0);
    }

    #[test]
    fn a_new_start_clears_a_stale_stop_request() {
        let _g = test_support::pump_lock();
        let h = H::new();
        h.ctx.stop_requested(Some(true));
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        assert!(h.ui.get_recording());
        assert_eq!(h.stops.load(SeqCst), 0);
    }

    #[test]
    fn a_second_stop_while_stopping_is_not_remembered() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.polls(zoom(5), 2);
        h.settle();
        fake::press_stop(); // stop in flight
        fake::press_stop(); // BUSY, but the recording exists: nothing to defer
        assert!(!h.ctx.stop_requested(None));
        h.settle();
        assert_eq!(h.stops.load(SeqCst), 1);
    }

    #[test]
    fn a_meeting_start_refused_at_once_takes_the_strip_down() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap(); // in flight: busy
        show_indicator(&h.ui, &h.ctx, MeetingApp::Zoom).unwrap();
        begin(&h.ui, &h.ctx, &mut h.st, &Meeting { app: MeetingApp::Zoom, pid: 5, hwnd: None });
        assert!(!indicator::is_shown(), "strip left up after the start was refused");
        h.settle();
        assert_eq!(h.starts().len(), 1);
    }

    #[test]
    fn unexcluded_strip_is_still_shown_and_recording_starts() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        fake::refuse_exclusion(true);
        h.polls(zoom(5), 2);
        h.settle();
        assert!(indicator::is_shown() && h.ui.get_recording());
    }

    use std::collections::VecDeque;
    use std::sync::mpsc;
    use std::thread::ThreadId;

    /// Scripted luma values and a clock that only logs. The first sleep waits for `release()`, so the check cannot
    /// finish before the recording it belongs to has landed (the real 5 s wait guarantees that in production).
    struct FakeProbe {
        tx: Mutex<mpsc::Sender<()>>,
        script: Mutex<VecDeque<Option<f64>>>,
        log: Mutex<Vec<String>>,
        threads: Mutex<Vec<ThreadId>>,
        seen: Mutex<Vec<(isize, Option<Rect>)>>,
        gate: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl FakeProbe {
        fn new(script: &[Option<f64>]) -> Arc<FakeProbe> {
            let (tx, rx) = mpsc::channel();
            Arc::new(FakeProbe {
                tx: Mutex::new(tx),
                script: Mutex::new(script.iter().copied().collect()),
                log: Default::default(),
                threads: Default::default(),
                seen: Default::default(),
                gate: Mutex::new(Some(rx)),
            })
        }
        fn release(&self) {
            let _ = lock_v(&self.tx).send(());
        }
        fn log(&self) -> Vec<String> {
            lock_v(&self.log).clone()
        }
        fn lumas(&self) -> usize {
            self.log().iter().filter(|l| *l == "luma").count()
        }
    }

    impl Probe for FakeProbe {
        fn luma(&self, hwnd: isize, avoid: Option<Rect>) -> Option<f64> {
            lock_v(&self.threads).push(std::thread::current().id());
            lock_v(&self.seen).push((hwnd, avoid));
            lock_v(&self.log).push("luma".into());
            lock_v(&self.script).pop_front().flatten()
        }
        fn sleep(&self, d: Duration) {
            lock_v(&self.threads).push(std::thread::current().id());
            lock_v(&self.log).push(format!("sleep {}ms", d.as_millis()));
            let gate = lock_v(&self.gate).take();
            if let Some(rx) = gate {
                rx.recv_timeout(Duration::from_secs(10)).expect("the test never released the check");
            }
        }
    }

    fn zoom_at(pid: u32, hwnd: Option<isize>) -> Option<Meeting> {
        Some(Meeting { app: MeetingApp::Zoom, pid, hwnd })
    }

    const HW: isize = 99;

    impl H {
        fn probe(&mut self, p: &Arc<FakeProbe>) {
            self.st.probe = Some(p.clone());
            self.probes.push(p.clone());
        }
        /// A prompted Record of a meeting whose window is `hwnd`, landed.
        fn record_meeting(&mut self, hwnd: Option<isize>) {
            self.polls(zoom_at(5, hwnd), 2);
            self.record();
            self.settle();
        }
        /// Joins the capture check (if one was started) and delivers what it posted.
        fn checked(&mut self) {
            self.probes.iter().for_each(|p| p.release());
            let j = lock_v(&self.st.sampler).take();
            if let Some(j) = j {
                j.join().expect("capture check panicked");
            }
            for _ in 0..3 {
                test_support::pump();
            }
        }
        fn banner(&self) -> bool {
            self.ui.get_capture_warning_open()
        }
    }

    const BLACK3: [Option<f64>; 3] = [Some(0.5), Some(1.0), Some(0.0)];

    #[test]
    fn the_rule_is_all_three_black_and_waits_before_the_first_sample() {
        let b = |s: &[Option<f64>]| {
            let p = FakeProbe::new(s);
            p.release();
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
    fn three_black_samples_warn_once_off_the_ui_thread_and_leave_the_recording_alone() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        h.record_meeting(Some(HW));
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        h.checked();
        assert!(h.banner(), "all three samples were black");
        assert_eq!(h.ui.get_capture_warning_text(), "Zoom may be blocking screen capture: its window may be black in the recording.");
        // advisory: the recording is untouched and the status line is the recording's own
        assert!(h.ui.get_recording() && !h.ctx.is_busy());
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        assert_eq!(h.stops.load(SeqCst), 0);
        assert!(h.ui.get_status().starts_with("Recording "), "{}", h.ui.get_status());
        // fake clock: it only ever logged its sleeps
        assert_eq!(p.log(), ["sleep 5000ms", "luma", "sleep 1000ms", "luma", "sleep 1000ms", "luma"]);
        // the window and the strip as they were when the recording started
        assert_eq!(lock_v(&p.seen).clone(), vec![(HW, Some(fake::STRIP)); 3]);
        // worker, never the UI thread
        let me = std::thread::current().id();
        let t = lock_v(&p.threads).clone();
        assert!(!t.is_empty() && t.iter().all(|id| *id != me), "sampled on the UI thread");
        assert!(t.windows(2).all(|w| w[0] == w[1]), "one worker");
    }

    #[test]
    fn two_black_one_bright_sample_does_not_warn() {
        let _g = test_support::pump_lock();
        for script in [[Some(0.0), Some(0.0), Some(9.0)], [Some(0.0), Some(9.0), Some(0.0)], [Some(9.0), Some(0.0), Some(0.0)]] {
            let mut h = H::new();
            h.probe(&FakeProbe::new(&script));
            h.record_meeting(Some(HW));
            h.checked();
            assert!(!h.banner(), "{script:?}");
            assert!(h.ui.get_recording());
        }
    }

    #[test]
    fn a_minimised_or_unmeasurable_window_never_warns() {
        let _g = test_support::pump_lock();
        for script in [[None, None, None], [Some(0.0), None, Some(0.0)], [None, Some(0.0), Some(0.0)]] {
            let mut h = H::new();
            h.probe(&FakeProbe::new(&script));
            h.record_meeting(Some(HW));
            h.checked();
            assert!(!h.banner(), "{script:?}");
        }
    }

    #[test]
    fn an_unknown_window_starts_no_check_at_all() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        h.record_meeting(None);
        assert!(lock_v(&h.st.sampler).is_none() && !h.ctx.has_landed(), "a check was armed without a window to measure");
        h.checked();
        assert!(!h.banner() && p.log().is_empty());
        assert!(h.ui.get_recording());
    }

    #[test]
    fn auto_start_checks_the_window_too() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        auto(&h);
        h.probe(&FakeProbe::new(&BLACK3));
        h.polls(zoom_at(5, Some(HW)), 2);
        h.settle();
        h.checked();
        assert!(h.banner());
    }

    #[test]
    fn a_result_that_outlives_its_recording_is_dropped_even_when_another_meeting_recording_runs() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let first = FakeProbe::new(&BLACK3);
        h.probe(&first);
        h.record_meeting(Some(HW));
        let first_worker = lock_v(&h.st.sampler).take().expect("first check");
        // the user stops, then the same meeting is recorded again (origin Meeting once more)
        stop_from(&h.ui, &h.ctx).unwrap();
        h.settle();
        assert!(!h.banner());
        h.probe(&FakeProbe::new(&[Some(9.0)])); // the second recording's window is fine
        show_indicator(&h.ui, &h.ctx, MeetingApp::Zoom).unwrap();
        begin(&h.ui, &h.ctx, &mut h.st, &Meeting { app: MeetingApp::Zoom, pid: 5, hwnd: Some(HW) });
        h.settle();
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        first.release();
        first_worker.join().unwrap();
        for _ in 0..3 {
            test_support::pump();
        }
        assert!(!h.banner(), "a stale sample warned about the second recording");
        h.checked();
        assert!(!h.banner());
    }

    #[test]
    fn a_late_result_never_warns_over_a_recording_that_is_not_a_meeting_one() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        h.fail_start.store(true, SeqCst); // the meeting start is refused after the check was scheduled
        h.polls(zoom_at(5, Some(HW)), 2);
        h.record();
        h.settle();
        assert!(!h.ui.get_recording());
        h.fail_start.store(false, SeqCst);
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        assert_eq!(h.ctx.origin(), Some(Origin::User));
        h.checked();
        assert!(!h.banner(), "warned about a recording the user started");
    }

    #[test]
    fn the_banner_clears_when_the_recording_stops_by_any_route() {
        let _g = test_support::pump_lock();
        for route in ["user", "meeting end"] {
            let mut h = H::new();
            h.probe(&FakeProbe::new(&BLACK3));
            h.record_meeting(Some(HW));
            h.checked();
            assert!(h.banner());
            if route == "user" {
                stop_from(&h.ui, &h.ctx).unwrap();
                h.settle();
            } else {
                h.end();
            }
            assert!(!h.banner(), "banner left up after a stop ({route})");
            assert!(!h.ui.get_recording());
        }
    }

    #[test]
    fn it_warns_at_most_once_per_recording_and_dismiss_sticks() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&[Some(0.0); 12]);
        h.probe(&p);
        h.record_meeting(Some(HW));
        h.checked();
        assert!(h.banner());
        h.ui.set_capture_warning_open(false); // Dismiss
        h.polls(zoom_at(5, Some(HW)), 10);
        h.checked();
        assert!(!h.banner(), "warned again after Dismiss");
        assert_eq!(p.lumas(), 3, "sampled more than once for one recording");
    }

    #[test]
    fn a_user_recording_is_never_sampled() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        h.checked();
        assert!(lock_v(&h.st.sampler).is_none() && p.log().is_empty() && !h.banner());
    }

    #[test]
    fn a_new_recording_starts_with_the_banner_closed() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.ui.set_capture_warning_open(true); // left over from somewhere
        h.probe(&FakeProbe::new(&[Some(9.0)]));
        h.record_meeting(Some(HW));
        assert!(!h.banner());
        h.checked();
    }

    #[test]
    fn a_slow_start_does_not_eat_the_wait_and_the_warning_still_comes() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        p.release(); // the fake clock is instant: any early worker would finish at once
        let (tx, rx) = std::sync::mpsc::channel();
        *lock_v(&h.hold) = Some(rx);
        h.polls(zoom_at(5, Some(HW)), 2);
        h.record();
        std::thread::sleep(Duration::from_millis(150)); // an early worker would have posted its result by now
        assert!(p.log().is_empty(), "sampling began before the recording landed: {:?}", p.log());
        assert!(lock_v(&h.st.sampler).is_none());
        tx.send(()).unwrap();
        h.settle();
        h.checked();
        assert!(h.banner(), "a slow start lost the warning");
        assert_eq!(p.lumas(), 3);
    }

    #[test]
    fn a_failed_start_never_samples_and_leaves_nothing_armed() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        h.fail_start.store(true, SeqCst);
        h.record_meeting(Some(HW));
        h.checked();
        assert!(!h.ui.get_recording() && !h.banner());
        assert!(p.log().is_empty(), "sampled for a recording that never started");
        assert!(!h.ctx.has_landed());
    }

    #[test]
    fn a_refused_meeting_start_leaves_nothing_armed() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        h.probe(&FakeProbe::new(&BLACK3));
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap(); // in flight: busy
        show_indicator(&h.ui, &h.ctx, MeetingApp::Zoom).unwrap();
        begin(&h.ui, &h.ctx, &mut h.st, &Meeting { app: MeetingApp::Zoom, pid: 5, hwnd: Some(HW) });
        assert!(!h.ctx.has_landed(), "a refused start left its check armed");
        h.settle();
    }

    #[test]
    fn a_stale_armed_check_never_runs_on_a_later_user_recording() {
        let _g = test_support::pump_lock();
        let h = H::new();
        let weak = h.ui.as_weak();
        h.ctx.set_landed(Some(Box::new(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.set_capture_warning_open(true);
            }
        })));
        start_from(&h.ui, &h.ctx, Origin::User, None, None, None).unwrap();
        h.settle();
        assert!(h.ui.get_recording());
        assert!(!h.banner(), "a leftover check ran for a user recording");
        assert!(!h.ctx.has_landed());
    }

    #[test]
    fn sampling_stops_when_the_recording_is_over() {
        let p = FakeProbe::new(&[Some(0.0); 3]);
        p.release();
        let n = std::cell::Cell::new(0);
        let live = || {
            n.set(n.get() + 1);
            n.get() <= 1
        };
        assert!(!all_blocked(&*p, HW, None, &live));
        assert_eq!(p.lumas(), 1, "measured a window after its recording was over");
        let p = FakeProbe::new(&[Some(0.0); 3]);
        p.release();
        assert!(!all_blocked(&*p, HW, None, &|| false));
        assert_eq!(p.lumas(), 0);
    }

    #[test]
    fn an_epoch_bump_mid_check_stops_the_worker_before_its_first_luma() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let p = FakeProbe::new(&BLACK3);
        h.probe(&p);
        h.record_meeting(Some(HW));
        stop_from(&h.ui, &h.ctx).unwrap(); // epoch bump; the worker is still parked at its first sleep
        h.settle();
        h.checked();
        assert_eq!(p.lumas(), 0, "measured after the recording stopped");
        assert!(!h.banner());
    }

    #[test]
    fn clearing_the_origin_discards_an_armed_check() {
        let _g = test_support::pump_lock();
        let h = H::new();
        h.ctx.set_landed(Some(Box::new(|_, _| {})));
        h.ctx.clear_origin();
        assert!(!h.ctx.has_landed());
    }

    #[test]
    fn a_new_landing_supersedes_a_check_still_waiting() {
        let _g = test_support::pump_lock();
        let mut h = H::new();
        let first = FakeProbe::new(&BLACK3);
        h.probe(&first);
        h.record_meeting(Some(HW));
        let w1 = lock_v(&h.st.sampler).take().expect("first check");
        let second = FakeProbe::new(&[Some(9.0)]);
        h.probe(&second);
        arm_capture_check(&h.ui, &h.ctx, &h.st, &Meeting { app: MeetingApp::Zoom, pid: 5, hwnd: Some(HW) });
        h.ctx.land(&h.ui); // a second landing without any stop in between
        first.release();
        w1.join().unwrap();
        for _ in 0..3 {
            test_support::pump();
        }
        assert!(!h.banner(), "the superseded check still warned");
        h.checked();
        assert!(!h.banner());
    }

    #[test]
    fn record_clicked_while_exporting_recording_or_busy_starts_nothing_and_asks_again_later() {
        let _g = test_support::pump_lock();
        for gate in ["exporting", "recording", "busy"] {
            let mut h = H::new();
            h.polls(zoom(5), 2);
            assert!(h.open());
            match gate {
                "exporting" => h.ui.set_exporting(true),
                "recording" => h.ui.set_recording(true),
                _ => h.ui.set_busy(true),
            }
            h.record(); // the click lands before the next poll
            h.settle();
            assert!(h.starts().is_empty(), "{gate}: a meeting recording started");
            assert!(fake::log().is_empty(), "{gate}: a strip was shown");
            assert!(!h.open(), "{gate}: prompt left up");
            assert_eq!(h.st.pending, Some(MeetingApp::Zoom), "{gate}: not re-pended");
            match gate {
                "exporting" => h.ui.set_exporting(false),
                "recording" => h.ui.set_recording(false),
                _ => h.ui.set_busy(false),
            }
            h.poll(zoom(5));
            assert!(h.open(), "{gate}: not asked again once it was over");
        }
    }

    #[derive(Default)]
    struct CountingSources(AtomicUsize);
    impl Sources for CountingSources {
        fn mic_users(&self) -> Vec<MicUser> {
            self.0.fetch_add(1, SeqCst);
            vec![]
        }
        fn processes(&self) -> Vec<Proc> {
            vec![]
        }
        fn windows(&self) -> Vec<Win> {
            vec![]
        }
    }

    #[test]
    fn detection_off_never_polls_and_on_polls_on_a_worker() {
        let _g = test_support::pump_lock();
        let h = H::new();
        h.ui.set_meeting_detect(false);
        let src = Arc::new(CountingSources::default());
        let dyn_src: Arc<dyn Sources + Send + Sync> = src.clone();
        let (_timer, shared) = wire_with(&h.ui, &h.ctx, dyn_src.clone());
        tick(&h.ui, &h.ctx, &shared, &dyn_src);
        assert!(lock(&shared).in_flight.is_none());
        assert_eq!(src.0.load(SeqCst), 0, "sources read while detection is off");
        h.ui.set_meeting_detect(true);
        tick(&h.ui, &h.ctx, &shared, &dyn_src);
        tick(&h.ui, &h.ctx, &shared, &dyn_src); // skipped: the first poll may still run
        pump_until(|| lock(&shared).in_flight.is_none());
        assert_eq!(src.0.load(SeqCst), 1);
    }

    #[test]
    fn prompt_callbacks_are_wired() {
        let _g = test_support::pump_lock();
        let h = H::new();
        let src: Arc<dyn Sources + Send + Sync> = Arc::new(CountingSources::default());
        let (_timer, shared) = wire_with(&h.ui, &h.ctx, src);
        let show = || {
            let mut st = lock(&shared);
            st.tracker = Tracker::new();
            let t = Instant::now();
            step(&h.ui, &h.ctx, &mut st, zoom(3), t);
            step(&h.ui, &h.ctx, &mut st, zoom(3), t + POLL);
            assert!(h.open());
        };
        show();
        h.ui.invoke_meeting_not_now();
        assert!(!h.open());
        show();
        h.ui.invoke_meeting_record();
        pump_until(|| h.ui.get_recording());
        assert_eq!(h.ctx.origin(), Some(Origin::Meeting));
        pump_until(|| !h.ctx.is_busy());
        h.ui.set_meeting_zoom_index(0);
        stop_from(&h.ui, &h.ctx).unwrap();
        pump_until(|| !h.ctx.is_busy());
        show();
        h.ui.invoke_meeting_never();
        assert_eq!(h.ui.get_meeting_zoom_index(), 2);
    }
}
