mod ui;

use recorder::app::shutdown::ShutdownSteps;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

slint::include_modules!();

/// This app's shutdown steps. The parts are dropped in this order by `release`.
struct Exit<M, U>(Option<(Rc<RefCell<ui::mcp::Mcp>>, M, U, [slint::Timer; 2], ui::record::Ctx, App)>);

impl<M, U> Exit<M, U> {
    fn parts(&self) -> &(Rc<RefCell<ui::mcp::Mcp>>, M, U, [slint::Timer; 2], ui::record::Ctx, App) {
        self.0.as_ref().expect("used before release")
    }
}

impl<M, U> ShutdownSteps for Exit<M, U> {
    fn hide_outline(&mut self) {
        ui::hide_outline_at_exit();
    }
    fn stop_overlays(&mut self) {
        ui::session_hooks::exit();
    }
    fn save_settings(&mut self) {
        ui::settings::save_at_exit(&self.parts().5);
    }
    // an export, an agent job or a model download that is still running is told to stop at once (the engine deletes its
    // .part.mp4), agent requests are refused and the pipe closed, the recorder shuts down meanwhile, then they are waited
    // for (at most 5 s)
    fn around_jobs(&mut self, inner: &mut dyn FnMut(&mut Self)) {
        ui::export::shutdown_around(|| inner(self));
    }
    fn refuse_agents(&mut self) {
        self.parts().0.borrow_mut().shutdown();
    }
    fn stop_recorder(&mut self) {
        let (.., ctx, ui) = self.parts();
        ctx.shutdown(ui);
    }
    fn stop_updater(&mut self) {
        ui::update::shutdown();
    }
    // the pipe and everything holding the recorder go before the updated app starts and serves the pipe
    fn release(&mut self) {
        self.0.take();
    }
}

fn main() -> Result<(), slint::PlatformError> {
    recorder::platform::process::harden_startup();
    // `recorder-rs --toggle|--pause|--screenshot|--status`: talk to the running app and exit, no window
    #[cfg(unix)]
    if let Some(code) = recorder::app::cli::run(&recorder::app::cli::utf8_args(std::env::args_os().skip(1))) {
        std::process::exit(code);
    }
    let ui = App::new()?;
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    let load_report = ui::settings::load(&ui);
    // after App::new: bundled translations are selected per component context
    ui::settings::apply_language(&ui);
    // After App::new so the process is already DPI aware; fixed for the session.
    ui::install_windows();
    ui::settings::wire(&ui, recorder::platform::primary_size());
    ui::ui_caps::wire(&ui); // after the settings load: unsupported features get their reason (and the engine pick is corrected)
    ui::show_ffmpeg_version(&ui);

    let ctx = ui::record::Ctx::default();
    let _record_timers = ui::record::wire(&ui, &ctx);
    #[cfg(target_os = "linux")]
    ui::record::wire_linux(&ui, &ctx);
    // Stock GNOME has no tray: `None` there, and closing the window then quits (see `close_action`)
    #[cfg(target_os = "linux")]
    let _tray = ui::record::wire_tray(&ui, &ctx);
    #[cfg(target_os = "linux")]
    let tray_active = _tray.is_some();
    ui::videos::wire(&ui);
    ui::screenshot::wire(&ui);
    ui::visible::wire(&ui);
    let _games = ui::games::wire(&ui, &ctx);
    ui::editor::wire(&ui);

    // a settings file that could not be read is the first thing the user must see
    // (and so is an exit-save that failed last time)
    ui::set_status(&ui, ui::startup_status(load_report, ui::take_exit_failure()));
    // after the startup status: an agent-access failure (off by default) replaces it
    ui::record::sweep_on_start(&ui); // parts of a recording interrupted while paused become visible files
    let mcp = ui::mcp::wire(&ui, &ctx);
    #[cfg(unix)]
    let _local_ctl = ui::local_ctl::wire(&ui); // the user's own commands; independent of the agent-access switch
    let _meeting_timer = ui::meeting::wire(&ui, &ctx);
    // after settings load (the update keys) and the recording/export wiring the busy gate reads
    let _update_timer = ui::update::wire(&ui, ui::update::real_deps(), ui::update::spawn_thread, chrono::Utc::now());
    let exe = std::env::current_exe().ok();
    if let Some(exe) = exe.clone() {
        // `.old` of the last update survives until this version has run for a while
        ui::update::schedule_cleanup(exe, |d, f| slint::Timer::single_shot(d, f));
    }

    #[cfg(not(target_os = "linux"))]
    ui.window().on_close_requested(|| ui::on_main_close(|| drop(slint::quit_event_loop())));
    #[cfg(target_os = "linux")]
    {
        use recorder::platform::linux::tray::{close_action, CloseAction};
        ui.window().on_close_requested(move || match close_action(tray_active) {
            CloseAction::Quit => ui::on_main_close(|| drop(slint::quit_event_loop())),
            // the tray's "Show window" brings it back; the event loop keeps running without a visible window
            CloseAction::HideToTray => slint::CloseRequestResponse::HideWindow,
        });
    }
    #[cfg(not(target_os = "linux"))]
    ui.run()?;
    #[cfg(target_os = "linux")]
    {
        ui.show()?;
        slint::run_event_loop_until_quit()?;
        ui.hide()?;
    }
    // `ui`, the pipe and everything holding the recorder move in: `release` drops them
    let mut exit = Exit(Some((mcp, _meeting_timer, _update_timer, _record_timers, ctx, ui)));
    recorder::app::shutdown::shutdown(&mut exit);
    if let Some(exe) = exe {
        // last: the new process is detached and never in our kill-on-close job
        ui::update::relaunch_after_exit(&recorder::update::DetachedRelauncher, &exe, ui::record_next_start_message);
    }
    Ok(())
}
