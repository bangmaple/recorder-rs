//! Record page glue: start/stop (REC button, F12 poll), the elapsed/size tick, and the shutdown wait.

use super::settings::{persist_settings, read_settings};
use super::indicator;
use super::set_status;
use super::session_hooks;
use super::source;
use super::videos::{refresh_videos, set_active, shell_off_ui, shell_open_worker};
use crate::App;
use recorder::app::record::{effective_after, Job, Post};
pub use recorder::app::record::{pause_toggle, start_from, start_game, stop_from, stop_when_ready, sweep_on_start, tick, toggle, Ctx, Host, Origin, NOT_RECORDING};
#[cfg(test)]
pub use recorder::app::record::StartFn;
pub use recorder::app::record::game::GameStart;
#[cfg(test)]
pub use recorder::app::record::game::GameHooks;
#[cfg(test)]
use recorder::control::BUSY;
use recorder::engine::{self, CaptureSource};
use recorder::games::GameKey;
use recorder::settings::{AfterRecord, Settings};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::Cell;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::Duration;

impl Host for App {
    fn post(&self) -> Post {
        let weak = Mutex::new(self.as_weak());
        Arc::new(move |job: Job| {
            let weak = weak.lock().unwrap_or_else(|e| e.into_inner());
            weak.upgrade_in_event_loop(move |ui| job(&ui)).is_ok()
        })
    }
    fn recording(&self) -> bool {
        self.get_recording()
    }
    fn set_recording(&self, v: bool) {
        self.set_recording(v);
    }
    fn set_busy(&self, v: bool) {
        self.set_busy(v);
    }
    fn set_paused(&self, v: bool) {
        self.set_paused(v);
    }
    fn record_mode(&self) -> i32 {
        self.get_record_mode()
    }
    fn set_meter(&self, levels: Option<(f32, f32)>) {
        self.set_meter_visible(levels.is_some());
        if let Some((l, r)) = levels {
            self.set_meter_left(l);
            self.set_meter_right(r);
        }
    }
    fn set_elapsed(&self, s: String) {
        self.set_elapsed(s.into());
    }
    fn set_file_size(&self, s: String) {
        self.set_file_size(s.into());
    }
    fn set_recording_name(&self, s: String) {
        self.set_recording_name(s.into());
    }
    fn set_encoder_line(&self, s: String) {
        self.set_encoder_line(s.into());
    }
    fn set_status(&self, s: String) {
        set_status(self, s);
    }
    fn settings(&self) -> Settings {
        read_settings(self)
    }
    fn persist(&self) -> Result<bool, String> {
        persist_settings(self)
    }
    fn commit_overlay_text(&self) {
        self.invoke_overlay_text_committed();
    }
    fn source_sys(&self) -> &'static (dyn source::SourceSys + Sync) {
        &source::RealSys
    }
    fn start_note(&self) -> fn(&CaptureSource) -> Option<String> {
        source::start_note
    }
    fn target_alive(&self, src: &CaptureSource) -> bool {
        source::target_alive(src)
    }
    fn start_blocked(&self) -> Option<&'static str> {
        super::update::start_blocked()
    }
    fn open_device(&self) {
        super::device::open(self);
    }
    fn open_games(&self) {
        super::games::record_running(self);
    }
    fn open_picker(&self) {
        let _ = self.show(); // hotkey or tray while hidden
        super::consent::bring_to_front(self);
        super::window_pick::open(self);
    }
    fn open_area_selector(&self, ctx: &Ctx) {
        super::area_select::pick(self, Some(ctx.clone()));
    }
    fn cancel_art_sync(&self) {
        super::games::cancel_sync();
    }
    fn games_changed(&self, key: Option<GameKey>) {
        super::games::recording_changed(self, key);
    }
    fn indicator_shown(&self) -> bool {
        indicator::is_shown()
    }
    fn hide_indicator(&self) {
        indicator::hide();
    }
    fn tick_indicator(&self, secs: u64, paused: bool) {
        indicator::tick(secs, paused);
    }
    fn close_capture_warning(&self) {
        self.set_capture_warning_open(false);
    }
    fn hook_started(&self, s: &Settings, origin: Origin) {
        session_hooks::started(self, s, origin);
    }
    fn hook_paused(&self) {
        session_hooks::paused();
    }
    fn hook_resumed(&self) {
        session_hooks::resumed(self);
    }
    fn hook_stopped(&self) {
        session_hooks::stopped(self);
    }
    fn set_active_video(&self, p: Option<PathBuf>) {
        set_active(p);
    }
    fn refresh_videos(&self, select: Option<PathBuf>) {
        refresh_videos(self, select);
    }
    fn refresh_display(&self) {
        #[cfg(target_os = "linux")]
        super::settings::refresh_display(self, recorder::platform::primary_size());
    }
    fn enqueue_transcript(&self, p: PathBuf) {
        super::transcript::enqueue(p);
    }
    fn poll_transcript(&self) {
        super::transcript::poll(self);
    }
    fn after_record(&self, action: AfterRecord, path: PathBuf, saved: String) {
        route_after_record(self, action, path, saved, super::editor::open_editor_with, play_off_ui);
    }
}

fn play_off_ui(ui: &App, path: PathBuf, saved: String) {
    shell_off_ui(ui, move || {
        shell_open_worker(&path).map_err(|code| format!("{saved}; auto-play failed (ShellExecute code {code})"))
    });
}

/// What a successfully finished recording triggers. `editor` goes through the same entry as Videos > Edit (it asks
/// before replacing an edit that holds unsaved work, and a file that cannot be probed is reported in the status line).
fn route_after_record(
    ui: &App,
    action: AfterRecord,
    path: PathBuf,
    saved: String,
    editor: impl FnOnce(&App, Vec<PathBuf>),
    play: impl FnOnce(&App, PathBuf, String),
) {
    let action = effective_after(action, &path);
    match action {
        AfterRecord::Editor => editor(ui, vec![path]),
        AfterRecord::Play => play(ui, path, saved),
        AfterRecord::Nothing => {}
    }
}

/// What a decoded hotkey does; the Windows key poll and the Wayland shortcut portal both end here (UI thread).
pub fn run_action(ui: &App, ctx: &Ctx, a: super::hotkey::HotAction) {
    match super::hotkey::dispatch(a) {
        super::hotkey::Do::Toggle => toggle(ui, ctx),
        super::hotkey::Do::Take { region } => super::screenshot::take(ui, region),
        super::hotkey::Do::Pause => {
            let _ = pause_toggle(ui, ctx);
        }
    }
}

/// Status after the Select screen button: the portal's own words when it failed or was cancelled.
#[cfg(target_os = "linux")]
fn select_status(res: &Result<(), String>) -> String {
    match res {
        Ok(()) => recorder::i18n::tr(SCREEN_SELECTED).into_owned(),
        Err(e) => e.clone(),
    }
}

#[cfg(target_os = "linux")]
pub const SCREEN_SELECTED: &str = "Screen chosen. Recordings reuse it and will not ask again"; // tr

/// The Select screen button (Wayland): shows the portal's picker once so that later recordings reuse the answer. `authorize`
/// blocks until the user answers, so it runs on a worker; the busy flag keeps REC from starting meanwhile.
#[cfg(target_os = "linux")]
pub fn wire_select_screen(ui: &App, c: &Ctx, authorize: fn() -> Result<(), String>) {
    use crate::Portal;
    let (weak, c) = (ui.as_weak(), c.clone());
    ui.global::<Portal>().on_select_screen(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_recording() || !c.claim() {
            return;
        }
        ui.set_busy(true);
        set_status(&ui, "Choose the screen in the dialog of your desktop…");
        let (weak, c) = (weak.clone(), c.clone());
        std::thread::spawn(move || {
            let res = authorize();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                c.release();
                ui.set_busy(false);
                set_status(&ui, select_status(&res));
            });
        });
    });
}

/// Linux only, called from `main` (never from `wire`, so tests do not open portal dialogs): the Wayland screen button and the
/// global shortcuts.
#[cfg(target_os = "linux")]
pub fn wire_linux(ui: &App, ctx: &Ctx) {
    use crate::Portal;
    ui.global::<Portal>().set_available(engine::video_input::wayland_session());
    wire_select_screen(ui, ctx, || engine::portal_capture::authorize(engine::SourceKindSetting::Monitor));
    let ctx = ctx.clone();
    super::hotkey::wire_portal(ui, move |ui, a| run_action(ui, &ctx, a));
}

/// Starts the status-notifier tray (menu: Record/Stop, Pause, Screenshot, Show window, Quit) and mirrors the recording state
/// into it, with a desktop notification on start and stop. `None` when the desktop has no tray (stock GNOME without the
/// AppIndicator extension): the caller then keeps the plain window-close-quits behaviour. The tray lives as long as the
/// returned timer.
#[cfg(target_os = "linux")]
pub fn wire_tray(ui: &App, ctx: &Ctx) -> Option<Timer> {
    use recorder::platform::linux::tray::{self, TrayAction};
    let (weak, c) = (ui.as_weak(), ctx.clone());
    let handle = tray::start(Box::new(move |a| {
        let c = c.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| match a {
            TrayAction::Hot(h) => run_action(&ui, &c, super::hotkey::from_portal(h)),
            TrayAction::ShowWindow => {
                let _ = ui.show();
                ui.window().set_minimized(false);
            }
            TrayAction::Quit => {
                let _ = slint::quit_event_loop();
            }
        });
    }))?;
    let (weak, c) = (ui.as_weak(), ctx.clone());
    let was = Cell::new(false);
    let timer = Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = weak.upgrade() else { return };
        let recording = ui.get_recording();
        let secs = c.recorded_secs();
        handle.set_recording(recording, secs);
        if let Some(n) = tray::transition(was.replace(recording), recording) {
            let (title, body) = tray::note_text(n);
            tray::notify(&title, &body);
        }
    });
    Some(timer)
}

/// Wires REC, the 500 ms tick and the F12 poll; the returned timers must live as long as the UI runs.
pub fn wire(ui: &App, ctx: &Ctx) -> [Timer; 2] {
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_record(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui, &ctx);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_pause(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = pause_toggle(&ui, &ctx);
            }
        });
    }

    let timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if let Some(ui) = weak.upgrade() {
                tick(&ui, &ctx);
            }
        });
    }

    // Polled, not registered: RegisterHotKey fails when another process owns F12.
    let key_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        let was_down = Cell::new(false);
        let poll = move || {
            let down = recorder::platform::hotkey::key_down(recorder::platform::hotkey::VK_F12);
            use super::hotkey::decode;
            let action = decode(down && !was_down.get(), super::hotkey::shift_down(), super::hotkey::ctrl_down(), super::hotkey::alt_or_win_down());
            if let (Some(a), Some(ui)) = (action, weak.upgrade()) {
                run_action(&ui, &ctx, a);
            }
            was_down.set(down);
        };
        // nothing is polled off Windows: the timer would only wake every 30 ms to read `false`
        if cfg!(windows) {
            key_timer.start(TimerMode::Repeated, Duration::from_millis(30), poll);
        }
    }
    [timer, key_timer]
}

/// The test stand-ins: an offscreen App and the core's fake recorder.
#[cfg(test)]
pub(in crate::ui) mod fake {
    use super::*;
    pub use recorder::app::record::testkit::{Counts, TempDir};
    use recorder::app::record::testkit::{engine, failing_engine, no_persist};
    use recorder::games::run::GameWin;
    use std::time::Instant;

    pub fn ctx() -> (Ctx, Counts) {
        let (start, c) = engine();
        (Ctx::with_engine(start, no_persist), c)
    }

    /// An engine that fails to start (`start_err`) or whose stop fails (`stop_err`) with the given message.
    pub fn failing_ctx(start_err: Option<&'static str>, stop_err: Option<&'static str>) -> Ctx {
        Ctx::with_engine(failing_engine(start_err, stop_err), no_persist)
    }

    /// Offscreen App whose recordings go to a temp folder and trigger nothing after stop.
    pub fn app() -> (App, Ctx, Counts) {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let dir = TempDir::new("fake");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        ui.set_after_record_index(2); // Nothing
        let (ctx, mut c) = ctx();
        c.dir = Some(Arc::new(dir));
        (ui, ctx, c)
    }

    /// Hooks with no game: no window, not running, no fullscreen; a 4K window on monitor 1 and a gfxcapture ffmpeg.
    pub fn hooks() -> GameHooks {
        GameHooks {
            window_finder: Arc::new(|_| None),
            alive: Arc::new(|_| false),
            fullscreen: Arc::new(|_| false),
            window_facts: Arc::new(|_| Some((3840, 2160, 1))),
            gfxcapture: Arc::new(|| true),
            foreground_pid: Arc::new(|| None),
            min_part: Duration::ZERO,
        }
    }

    /// A window of pid 77 (the pid of `game_start`).
    pub fn gw(hwnd: isize) -> GameWin {
        GameWin { pid: 77, hwnd, w: 800, h: 600, cloaked: false, minimized: false, tool: false, overlay: false }
    }

    pub fn game_start(part: u32) -> GameStart {
        GameStart { key: "steam:7".into(), title: "Portal 2: Beta".into(), pid: 77, pids: vec![(77, 1), (78, 2)], hwnd: 5, part }
    }

    /// Pumps posted closures until `done` (5 s cap).
    pub fn pump_until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "timed out pumping");
            super::super::test_support::pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support;
    use super::*;
    use recorder::app::record::game::{next_game_part, MIN_PART};
    use recorder::app::record::{file_name_of, WINDOW_GONE};
    use recorder::engine::Recorder;
    use recorder::games::run::{GameWin, Stamp};
    use recorder::settings::{AudioSource, Codec, Engine as EngineKind, GameCapture};
    use std::sync::atomic::AtomicBool;
    use std::sync::MutexGuard;
    use std::time::Instant;

    type Rec = Box<dyn Recorder>;

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Recorder whose pause/resume waits for `release`, then fails (`fail`) or panics (`boom`) or succeeds.
    struct Switchy {
        stops: Arc<std::sync::atomic::AtomicUsize>,
        release: Arc<AtomicBool>,
        fail: bool,
        boom: bool,
    }
    impl Switchy {
        fn switch(&self) -> Result<(), String> {
            while !self.release.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!self.boom, "switch worker panic (expected by the test)");
            if self.fail { Err("switch failed".into()) } else { Ok(()) }
        }
    }
    impl Recorder for Switchy {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.stops.fetch_add(1, SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "switchy".into()
        }
        fn pause(&mut self) -> Result<(), String> {
            self.switch()
        }
        fn resume(&mut self) -> Result<(), String> {
            self.switch()
        }
    }

    fn quiet_persist(_: &dyn Host) -> Result<bool, String> {
        Ok(false)
    }

    /// A recording whose pause waits for `release`; returns the stop counter.
    fn switchy(fail: bool, boom: bool) -> (App, Ctx, Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>, fake::TempDir) {
        test_support::install_platform();
        let ui = App::new().expect("app");
        let dir = fake::TempDir::new("switchy");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        ui.set_after_record_index(2);
        let (release, stops) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (r, st) = (release.clone(), stops.clone());
        let start: StartFn = Arc::new(move |_, _| Ok(Box::new(Switchy { stops: st.clone(), release: r.clone(), fail, boom }) as Rec));
        let ctx = Ctx::with_engine(start, quiet_persist);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        (ui, ctx, release, stops, dir)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_screen_status_says_what_happened() {
        assert_eq!(select_status(&Ok(())), recorder::i18n::tr(SCREEN_SELECTED));
        let cancelled = recorder::i18n::tr(recorder::engine::portal_capture::PORTAL_CANCELLED).into_owned();
        assert_eq!(select_status(&Err(cancelled.clone())), cancelled);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_screen_button_runs_the_portal_off_the_ui_thread_and_reports() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _c) = fake::app();
        wire_select_screen(&ui, &ctx, || Ok(()));
        ui.global::<crate::Portal>().invoke_select_screen();
        assert!(ui.get_busy(), "REC is locked while the picker is open");
        fake::pump_until(|| !ui.get_busy());
        assert_eq!(ui.get_status().as_str(), recorder::i18n::tr(SCREEN_SELECTED));
        // a recording in flight is never disturbed
        ui.set_recording(true);
        ui.global::<crate::Portal>().invoke_select_screen();
        assert!(!ui.get_busy());
        ui.set_recording(false);
    }

    #[test]
    fn stop_during_a_part_switch_is_queued_and_applied_once() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, stops, _d) = switchy(false, false);
        pause_toggle(&ui, &ctx).unwrap();
        stop_when_ready(&ui, &ctx);
        assert!(ctx.stop_requested(None), "a Stop during the switch is remembered");
        release.store(true, SeqCst);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1);
        assert!(!ctx.stop_requested(None));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1, "the new recording was stopped by the old request");
    }

    #[test]
    fn second_stop_during_plain_stop_is_not_remembered_across_next_start() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _release, stops, _d) = switchy(false, false);
        stop_when_ready(&ui, &ctx); // plain stop in flight
        stop_when_ready(&ui, &ctx); // second click: BUSY while the stop worker runs
        assert!(!ctx.stop_requested(None), "a second Stop during the plain stop was remembered");
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        assert_eq!(stops.load(SeqCst), 1, "a second Stop during the plain stop hit the next recording");
        assert!(ui.get_recording());
    }

    #[test]
    fn switching_is_cleared_when_the_switch_fails() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, _stops, _d) = switchy(true, false);
        pause_toggle(&ui, &ctx).unwrap();
        assert!(ctx.switching());
        release.store(true, SeqCst);
        fake::pump_until(|| !ui.get_busy());
        assert!(!ctx.switching());
    }

    #[test]
    fn switching_is_cleared_when_the_switch_worker_panics() {
        let _g = test_support::pump_lock();
        let (ui, ctx, release, _stops, _d) = switchy(false, true);
        pause_toggle(&ui, &ctx).unwrap();
        assert!(ctx.switching());
        release.store(true, SeqCst);
        let end = Instant::now() + Duration::from_secs(5);
        while ctx.switching() {
            assert!(Instant::now() < end, "switching stayed set after a panic");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn pause_toggle_flips_and_is_refused_for_agents_games_and_while_busy() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _c) = fake::app();
        assert_eq!(pause_toggle(&ui, &ctx), Err(NOT_RECORDING.into()));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording() && !ui.get_busy());
        pause_toggle(&ui, &ctx).unwrap();
        assert_eq!(pause_toggle(&ui, &ctx), Err(BUSY.into()), "a second press while the part switches is refused");
        fake::pump_until(|| ui.get_paused() && !ui.get_busy());
        assert!(ctx.paused());
        assert_eq!(ui.get_status().as_str(), "Paused");
        pause_toggle(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_paused() && !ui.get_busy());
        assert!(!ctx.paused());
        pause_toggle(&ui, &ctx).unwrap();
        fake::pump_until(|| ui.get_paused() && !ui.get_busy());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert!(!ui.get_paused() && !ctx.paused(), "stop while paused clears the pause");

        let (ui, ctx, _c) = fake::app();
        ui.set_recording(true);
        ctx.set_origin(Origin::Agent, Some(60), Instant::now());
        assert_eq!(pause_toggle(&ui, &ctx), Err("Recordings started by an agent cannot be paused".into()));
        ctx.set_origin(Origin::Game, None, Instant::now());
        assert_eq!(pause_toggle(&ui, &ctx), Err("Game recordings cannot be paused".into()));
        assert!(!ui.get_busy());
        ctx.clear_origin();
        assert_eq!(pause_toggle(&ui, &ctx), Err("Who started this recording is unknown; it cannot be paused".into()), "fails closed");
        assert!(!ui.get_busy());
    }

    #[test]
    fn after_record_routes_to_exactly_one_opener() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        for (action, want) in [(AfterRecord::Editor, "editor:a.mp4"), (AfterRecord::Play, "play:a.mp4:saved"), (AfterRecord::Nothing, "")] {
            let calls = std::cell::RefCell::new(Vec::new());
            route_after_record(
                &ui,
                action,
                PathBuf::from("a.mp4"),
                "saved".into(),
                |_, p| calls.borrow_mut().push(format!("editor:{}", p[0].display())),
                |_, p, s| calls.borrow_mut().push(format!("play:{}:{s}", p.display())),
            );
            assert_eq!(calls.borrow().join(","), want, "{action:?}");
        }
    }

    #[test]
    fn editor_after_record_plays_audio() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let calls = std::cell::RefCell::new(Vec::new());
        route_after_record(&ui, AfterRecord::Editor, PathBuf::from("a.m4a"), "s".into(), |_, _| calls.borrow_mut().push("editor"), |_, _, _| calls.borrow_mut().push("play"));
        assert_eq!(calls.borrow().join(","), "play");
    }

    #[test]
    fn meter_bars_visible_only_while_recording_audio_only() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let c = Ctx::default();
        for (rec, mode, want) in [(true, 5, true), (true, 1, false), (false, 5, false)] {
            ui.set_recording(rec);
            ui.set_record_mode(mode);
            tick(&ui, &c);
            assert_eq!(ui.get_meter_visible(), want, "{rec} {mode}");
        }
    }

    /// The real stop path: the dropped-frames note shows for a Device recording whose flag is set, only then.
    #[test]
    fn finish_stop_adds_the_dropped_note_for_device_recordings_only() {
        let _g = test_support::pump_lock();
        let dev = CaptureSource::Device { video: "@v".into(), audio: None, fmt: None };
        for (src, dropped, want) in [(dev.clone(), true, true), (dev, false, false), (CaptureSource::Fullscreen, true, false)] {
            let (ui, ctx, _) = fake::app();
            let dir = fake::TempDir::new("dropped");
            let path = dir.0.join("a.mp4");
            std::fs::write(&path, "v").unwrap();
            ui.set_recording(true);
            ctx.finish_stop_for_test(&ui, path, Some(src.clone()), dropped, None);
            fake::pump_until(|| !ui.get_recording());
            let note = recorder::capture::dshow::DROPPED_NOTE;
            assert_eq!(ui.get_status().contains(note), want, "{src:?} dropped={dropped}: {}", ui.get_status());
        }
    }

    /// A join that failed saved the parts: the stop is a success with the warning shown, the transcript is skipped.
    #[test]
    fn failed_join_warns_and_skips_the_transcript() {
        let _g = test_support::pump_lock();
        let (ui, ctx, _) = fake::app();
        ui.set_auto_transcript(true);
        let dir = fake::TempDir::new("joinwarn");
        let path = dir.0.join("a.mp4");
        std::fs::write(&path, "v").unwrap();
        ui.set_recording(true);
        let queued = super::super::transcript::queued();
        ctx.finish_stop_for_test(&ui, path, None, false, Some("Saved as 2 parts (joining failed: boom)".into()));
        fake::pump_until(|| !ui.get_recording());
        let st = ui.get_status().to_string();
        assert!(st.contains("Saved as 2 parts (joining failed: boom)"), "{st}");
        assert!(st.contains("Transcript skipped: the recording is in parts"), "{st}");
        assert_eq!(super::super::transcript::queued(), queued, "nothing queued");
    }

    #[test]
    fn only_the_first_instance_owns_the_sweep_lock() {
        let name = format!("recorder-rs-test-sweep-{}", std::process::id());
        assert!(recorder::platform::single_instance::lock(&name), "first owner");
        assert!(!recorder::platform::single_instance::lock(&name), "a second instance must not sweep");
    }

    #[test]
    fn a_finished_recording_follows_the_setting_of_the_origin_that_started_it() {
        struct Quiet;
        impl Recorder for Quiet {
            fn stop(self: Box<Self>) -> Result<(), String> {
                Ok(())
            }
            fn alive(&self) -> bool {
                true
            }
            fn info(&self) -> String {
                "fake".into()
            }
        }
        let _g = test_support::pump_lock();
        // an agent's recording opens the editor (its status line leaves "Saved"), your own and a meeting's do nothing
        for (origin, user, agent, opens) in [
            (Origin::Agent, 2, 1, true),
            (Origin::User, 2, 1, false),
            (Origin::Agent, 0, 0, false),
            (Origin::User, 0, 2, true),
        ] {
            let (ui, _, _) = fake::app();
            ui.set_after_record_index(user); // 0 editor, 2 nothing
            ui.set_after_record_agent_index(agent); // 0 nothing, 1 editor
            let start: StartFn = Arc::new(|_, path| {
                std::fs::write(path, "v").map_err(|e| e.to_string())?;
                Ok(Box::new(Quiet) as Rec)
            });
            let ctx = Ctx::with_engine(start, |_| Ok(false));
            start_from(&ui, &ctx, origin, None, None, None).unwrap();
            fake::pump_until(|| ui.get_recording());
            stop_from(&ui, &ctx).unwrap();
            fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
            let status = ui.get_status().to_string();
            assert_eq!(!status.starts_with("Saved "), opens, "{origin:?} user={user} agent={agent}: {status}");
        }
    }

    /// Records every start (settings and path, the file is written); recorders report dead when `dead` is set
    /// (`dead_on_start`: from the start on).
    struct GameRig {
        ctx: Ctx,
        log: Arc<Mutex<Vec<(Settings, PathBuf)>>>,
        stops: Arc<std::sync::atomic::AtomicUsize>,
        dead: Arc<AtomicBool>,
        window: Arc<Mutex<Option<isize>>>,
        alive: Arc<AtomicBool>,
        dead_on_start: Arc<AtomicBool>,
    }

    struct Flag(Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>);
    impl Recorder for Flag {
        fn stop(self: Box<Self>) -> Result<(), String> {
            self.1.fetch_add(1, SeqCst);
            Ok(())
        }
        fn alive(&self) -> bool {
            !self.0.load(SeqCst)
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    fn game_rig() -> GameRig {
        let log: Arc<Mutex<Vec<(Settings, PathBuf)>>> = Default::default();
        let stops: Arc<std::sync::atomic::AtomicUsize> = Default::default();
        let (dead, dead_on_start) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (l2, s2, d2, dos) = (log.clone(), stops.clone(), dead.clone(), dead_on_start.clone());
        let start: StartFn = Arc::new(move |s, p| {
            std::fs::write(p, "v").map_err(|e| e.to_string())?;
            lock(&l2).push((s.clone(), p.to_path_buf()));
            d2.store(dos.load(SeqCst), SeqCst);
            Ok(Box::new(Flag(d2.clone(), s2.clone())) as Rec)
        });
        let ctx = Ctx::with_engine(start, |_| Ok(false));
        let (window, alive) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(true)));
        let (w2, a2) = (window.clone(), alive.clone());
        ctx.set_game_hooks(GameHooks { window_finder: Arc::new(move |_| lock(&w2).map(fake::gw)), alive: Arc::new(move |_| a2.load(SeqCst)), ..fake::hooks() });
        GameRig { ctx, log, stops, dead, window, alive, dead_on_start }
    }

    fn game_app() -> (App, fake::TempDir) {
        let (ui, _, _) = fake::app();
        let dir = fake::TempDir::new("game");
        ui.set_out_dir(dir.0.to_string_lossy().as_ref().into());
        (ui, dir)
    }

    fn idle(ui: &App) -> bool {
        !ui.get_recording() && !ui.get_busy()
    }

    #[test]
    fn start_game_sets_origin_game_settings_and_file_name() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(r.ctx.origin(), Some(Origin::Game));
        assert_eq!(r.ctx.game().map(|g| g.hwnd), Some(5));
        let log = lock(&r.log);
        let (s, path) = &log[0];
        assert_eq!((s.audio, s.loopback_pid, s.codec, s.engine), (AudioSource::Both, Some(77), Codec::H264, EngineKind::Ffmpeg));
        assert_eq!(s.game, Some(GameCapture { hwnd: 5, window: true, monitor_idx: 1, out_size: Some((1920, 1080)) }));
        let name = file_name_of(path);
        assert!(name.starts_with("Portal 2 Beta - ") && name.ends_with(".mp4") && !name.contains('('), "{name}");
    }

    #[test]
    fn start_game_refused_while_busy_or_recording() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        assert_eq!(start_game(&ui, &r.ctx, fake::game_start(1)), Err(BUSY.into()), "starting");
        fake::pump_until(|| ui.get_recording());
        assert_eq!(start_game(&ui, &r.ctx, fake::game_start(1)), Err(BUSY.into()), "recording");
        assert_eq!(lock(&r.log).len(), 1);
    }

    #[test]
    fn typed_overlay_text_is_used_when_recording_starts_before_enter() {
        let _lang = test_support::lang_lock(); // `wire_at` applies a language (process-wide)
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        super::super::settings::stash_mut(|s| *s = Settings::default());
        super::super::settings::wire_at(&ui, None, dir.0.join("settings.json"));
        ui.set_text_overlay(true);
        ui.set_overlay_text("Li\u{202E}ve".into()); // typed, no Enter, no focus loss
        toggle(&ui, &r.ctx);
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.overlay_text, "Live");
        assert_eq!(ui.get_overlay_text().as_str(), "Live");
        assert!(super::super::overlay::running(), "the text overlay runs while recording");
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert!(!super::super::overlay::running(), "no overlay outlives the test");
    }

    #[test]
    fn typed_overlay_text_is_committed_for_agent_starts_too() {
        let _lang = test_support::lang_lock(); // `wire_at` applies a language (process-wide)
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        super::super::settings::stash_mut(|s| *s = Settings::default());
        super::super::settings::wire_at(&ui, None, dir.0.join("settings.json"));
        ui.set_text_overlay(true);
        ui.set_overlay_text("Li\u{202E}ve".into());
        start_from(&ui, &r.ctx, Origin::Agent, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.overlay_text, "Live");
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert!(!super::super::overlay::running());
    }

    #[test]
    fn capture_end_continues_into_next_part() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        *lock(&r.window) = Some(9);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        r.dead.store(true, SeqCst);
        tick(&ui, &r.ctx);
        fake::pump_until(|| lock(&r.log).len() == 2 && ui.get_recording() && !ui.get_busy());
        assert_eq!((r.stops.load(SeqCst), r.ctx.origin()), (1, Some(Origin::Game)));
        let g = r.ctx.game().unwrap();
        assert_eq!((g.part, g.hwnd), (2, 9));
        let log = lock(&r.log);
        assert_eq!(log[1].0.game.map(|g| g.hwnd), Some(9));
        assert!(file_name_of(&log[1].1).ends_with(" (2).mp4"), "{:?}", log[1].1);
        assert!(ui.get_status().to_string().contains("continuing in a new file"), "{}", ui.get_status());
    }

    fn window_rig(fw: source::FakeWin) -> (App, GameRig, fake::TempDir) {
        let (ui, dir) = game_app();
        *source::FAKE.lock().unwrap() = Some(fw);
        super::super::settings::stash_mut(|s| s.window_exe = Some("notepad.exe".into()));
        ui.set_record_mode(2);
        (ui, game_rig(), dir)
    }

    #[test]
    fn audio_mode_uses_audio_only_source_and_m4a_path() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        for engine in [0, 1] {
            ui.set_record_mode(5);
            ui.set_engine_index(engine);
            ui.set_audio_index(1); // system sound
            start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
            fake::pump_until(|| ui.get_recording());
            stop_from(&ui, &r.ctx).unwrap();
            fake::pump_until(|| idle(&ui));
        }
        *source::FAKE.lock().unwrap() = None;
        let log = lock(&r.log);
        assert_eq!(log.len(), 2);
        for (s, p) in log.iter() {
            assert_eq!((s.engine, &s.source), (EngineKind::Ffmpeg, &CaptureSource::AudioOnly));
            assert!(file_name_of(p).starts_with("audio_") && file_name_of(p).ends_with(".m4a"), "{p:?}");
            let a = recorder::engine::ffmpeg_args::build_args(s, recorder::engine::ffmpeg_args::Encoder::Software, true, p, &Default::default()).unwrap();
            assert!(!a.iter().any(|x| x == "0:v" || x == "-c:v") && a.iter().any(|x| x == "pipe:0"), "{a:?}");
        }
    }

    #[test]
    fn a_new_recording_starts_with_a_zero_meter() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        recorder::audio::meter::METER.update(0.9, 0.9);
        ui.set_record_mode(5);
        ui.set_audio_index(1);
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        let peak = recorder::audio::meter::METER.take();
        *source::FAKE.lock().unwrap() = None;
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        assert_eq!(peak, (0.0, 0.0));
    }

    #[test]
    fn eof_stops_with_window_closed_status() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: Some(7), alive: false, blocks: false });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(lock(&r.log)[0].0.source, CaptureSource::Window { hwnd: 7 });
        r.dead.store(true, SeqCst);
        tick(&ui, &r.ctx);
        fake::pump_until(|| idle(&ui));
        *source::FAKE.lock().unwrap() = None;
        assert_eq!(ui.get_status().as_str(), recorder::capture::windows::WINDOW_CLOSED);
        assert_eq!(r.stops.load(SeqCst), 1);
    }

    #[test]
    fn protected_window_warns_and_still_starts() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: Some(7), alive: true, blocks: true });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert!(ui.get_status().contains(recorder::capture::windows::WINDOW_BLOCKS), "{}", ui.get_status());
        stop_from(&ui, &r.ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        *source::FAKE.lock().unwrap() = None;
        assert_ne!(ui.get_status().as_str(), recorder::capture::windows::WINDOW_CLOSED, "window still there");
    }

    #[test]
    fn window_gone_shows_status_and_records_nothing() {
        let _g = test_support::pump_lock();
        let (ui, r, _d) = window_rig(source::FakeWin { window: None, alive: false, blocks: false });
        start_from(&ui, &r.ctx, Origin::User, None, None, None).unwrap();
        *source::FAKE.lock().unwrap() = None;
        assert_eq!(ui.get_status().as_str(), "Choose what to record first");
        assert!(!ui.get_recording() && !r.ctx.is_busy());
        assert!(lock(&r.log).is_empty());
        fake::pump_until(|| ui.get_picker_open());
    }

    #[test]
    fn capture_end_without_window_finishes_normally() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        // the game still runs but shows no window, then: a window is found but the game is gone
        for (alive, win) in [(true, None), (false, Some(9))] {
            r.alive.store(alive, SeqCst);
            *lock(&r.window) = win;
            let before = lock(&r.log).len();
            start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
            fake::pump_until(|| ui.get_recording());
            r.dead.store(true, SeqCst);
            tick(&ui, &r.ctx);
            fake::pump_until(|| idle(&ui));
            assert_eq!(lock(&r.log).len(), before + 1, "no new file");
            assert_eq!((r.ctx.origin(), r.ctx.game()), (None, None));
        }
        assert_eq!(r.stops.load(SeqCst), 2);
    }

    #[test]
    fn continuation_stops_after_20_parts() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        // every part sees a new window, so only the part cap ends the session
        let n = Arc::new(std::sync::atomic::AtomicIsize::new(100));
        r.ctx.set_game_hooks(GameHooks { window_finder: Arc::new(move |_| Some(fake::gw(n.fetch_add(1, SeqCst)))), alive: Arc::new(|_| true), ..fake::hooks() });
        r.dead_on_start.store(true, SeqCst);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            test_support::pump();
            if ui.get_recording() && !ui.get_busy() {
                tick(&ui, &r.ctx);
            }
            if idle(&ui) && r.ctx.game().is_none() {
                break;
            }
            assert!(Instant::now() < end, "never ended: {} starts", lock(&r.log).len());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(lock(&r.log).len(), 20, "part 21 must never start");
        assert_eq!(r.stops.load(SeqCst), 20);
    }

    #[test]
    fn user_stop_never_continues() {
        let _g = test_support::pump_lock();
        let (ui, _dir) = game_app();
        let r = game_rig();
        *lock(&r.window) = Some(9);
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        r.dead.store(true, SeqCst);
        toggle(&ui, &r.ctx); // REC or F12, even when the capture happens to be dead as well
        fake::pump_until(|| idle(&ui));
        assert_eq!((lock(&r.log).len(), r.stops.load(SeqCst), r.ctx.game()), (1, 1, None));
    }

    fn hooks_with(alive: impl Fn(&[Stamp]) -> bool + Send + Sync + 'static, finder: impl Fn(&[Stamp]) -> Option<GameWin> + Send + Sync + 'static, min_part: Duration) -> GameHooks {
        GameHooks { alive: Arc::new(alive), window_finder: Arc::new(finder), min_part, ..fake::hooks() }
    }

    #[test]
    fn continuation_needs_the_window_owner_alive_not_a_surviving_launcher() {
        // the game (77) exited; its launcher (78) still runs and shows a window
        let h = hooks_with(|s| s.iter().any(|x| x.0 == 78), |s| s.iter().any(|x| x.0 == 78).then(|| GameWin { pid: 78, ..fake::gw(9) }), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "only the window owner's own pid is asked");
        // the finder would offer a window of another pid of the game: not the same pid, no continuation
        let h = hooks_with(|_| true, |_| Some(GameWin { pid: 78, ..fake::gw(9) }), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "another pid's window");
        let h = hooks_with(|_| false, |_| Some(fake::gw(9)), Duration::ZERO);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_secs(60)), None, "owner gone");
        let h = hooks_with(|s| s == [(77, 1)], |s| (s == [(77, 1)]).then(|| fake::gw(9)), Duration::ZERO);
        let n = next_game_part(&h, fake::game_start(1), Duration::from_secs(60)).unwrap();
        assert_eq!((n.pid, n.hwnd, n.part), (77, 9, 2));
    }

    #[test]
    fn continuation_loop_guard_needs_three_seconds_and_a_new_window() {
        let h = hooks_with(|_| true, |_| Some(fake::gw(9)), MIN_PART);
        assert_eq!(next_game_part(&h, fake::game_start(1), Duration::from_millis(2999)), None, "died at once: a failure, not a window change");
        assert!(next_game_part(&h, fake::game_start(1), MIN_PART).is_some());
        let same = hooks_with(|_| true, |_| Some(fake::gw(5)), MIN_PART);
        assert_eq!(next_game_part(&same, fake::game_start(1), Duration::from_secs(60)), None, "the same window: the capture itself failed");
        assert_eq!(GameHooks::default().min_part, MIN_PART);
    }

    #[test]
    fn a_dead_window_never_starts_and_an_empty_output_is_deleted() {
        let _g = test_support::pump_lock();
        let (ui, dir) = game_app();
        let r = game_rig();
        r.ctx.set_game_hooks(GameHooks { window_facts: Arc::new(|_| None), ..fake::hooks() });
        start_game(&ui, &r.ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| idle(&ui) && ui.get_status().to_string() == WINDOW_GONE);
        assert_eq!((lock(&r.log).len(), r.ctx.game()), (0, None), "no engine start for a dead handle");
        // a capture that produced nothing leaves no 0-byte file behind
        let start: StartFn = Arc::new(|_, p| {
            std::fs::write(p, "").map_err(|e| e.to_string())?;
            Ok(Box::new(Flag(Arc::default(), Arc::default())) as Rec)
        });
        let ctx = Ctx::with_engine(start, |_| Ok(false));
        ctx.set_game_hooks(fake::hooks());
        start_game(&ui, &ctx, fake::game_start(1)).unwrap();
        fake::pump_until(|| ui.get_recording());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| idle(&ui));
        let left: Vec<_> = std::fs::read_dir(&dir.0).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "mp4")).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn the_updater_gate_is_asked_by_every_start() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        ctx.set_gate(|| Some("An update is installing"));
        assert_eq!(start_from(&ui, &ctx, Origin::User, None, None, None), Err("An update is installing".into()));
        toggle(&ui, &ctx); // REC and F12 take the same path
        assert_eq!(f.starts(), 0);
        assert_eq!(start_game(&ui, &ctx, fake::game_start(1)), Err("An update is installing".into()));
        assert_eq!((f.starts(), ctx.is_busy(), ui.get_busy()), (0, false, false), "refused before anything started");
        ctx.set_gate(|| None);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(f.starts(), 1);
    }

    #[test]
    fn a_game_recording_is_refused_while_an_update_installs() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        super::super::update::set_pending_for_test(true);
        let r = start_game(&ui, &ctx, fake::game_start(1));
        super::super::update::set_pending_for_test(false);
        assert_eq!(r, Err(super::super::update::UPDATING.into()));
        assert_eq!((f.starts(), ctx.is_busy()), (0, false));
    }

    #[test]
    fn ctx_tracks_origin_and_deadline() {
        let ctx = Ctx::default();
        let t0 = Instant::now();
        assert_eq!(ctx.origin(), None);
        ctx.set_origin(Origin::Agent, Some(60), t0);
        assert_eq!(ctx.origin(), Some(Origin::Agent));
        assert!(ctx.max_reached(t0 + Duration::from_secs(61)));
        assert!(!ctx.max_reached(t0 + Duration::from_secs(59)));
        ctx.set_origin(Origin::User, None, t0);
        assert!(!ctx.max_reached(t0 + Duration::from_secs(1_000_000)), "no max_seconds, no deadline");
        ctx.clear_origin();
        assert_eq!(ctx.origin(), None);
    }

    #[test]
    fn rec_button_records_as_user_and_stop_clears_origin() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        toggle(&ui, &ctx);
        fake::pump_until(|| ui.get_recording());
        assert_eq!(ctx.origin(), Some(Origin::User));
        assert_eq!(f.starts(), 1);
        toggle(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!((ctx.origin(), f.stops()), (None, 1));
    }

    #[test]
    fn max_seconds_stops_through_the_normal_stop_path() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        start_from(&ui, &ctx, Origin::Agent, None, Some(0), None).unwrap();
        fake::pump_until(|| ui.get_recording());
        tick(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert_eq!(f.stops(), 1);
        assert_eq!(ctx.origin(), None);
    }

    #[test]
    fn rec_f12_and_agent_start_refuse_while_an_update_installs() {
        let _g = test_support::pump_lock();
        let (ui, ctx, f) = fake::app();
        super::super::update::set_pending_for_test(true);
        toggle(&ui, &ctx); // REC button and F12
        assert_eq!(ui.get_status().as_str(), super::super::update::UPDATING);
        assert_eq!(start_from(&ui, &ctx, Origin::Agent, None, None, None), Err(super::super::update::UPDATING.into()));
        assert!(!ctx.is_busy() && !ui.get_busy() && f.starts() == 0);
        super::super::update::set_pending_for_test(false);
        toggle(&ui, &ctx);
        fake::pump_until(|| ui.get_recording());
        toggle(&ui, &ctx);
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
    }

    #[test]
    fn stop_from_while_idle_touches_nothing() {
        let (ui, ctx, f) = fake::app();
        assert_eq!(stop_from(&ui, &ctx), Err(NOT_RECORDING.into()));
        assert!(!ctx.is_busy() && !ui.get_busy());
        assert_eq!(f.stops(), 0);
    }

}
