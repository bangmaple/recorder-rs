mod ui;

use slint::ComponentHandle;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    let load_report = ui::settings::load(&ui);
    // After App::new so the process is already DPI aware; fixed for the session.
    ui::settings::wire(&ui, recorder::engine::native::primary_size());
    ui::show_ffmpeg_version(&ui);

    let ctx = ui::record::Ctx::default();
    let _record_timers = ui::record::wire(&ui, &ctx);
    ui::videos::wire(&ui);
    ui::visible::wire(&ui);
    let _games = ui::games::wire(&ui, &ctx);
    ui::editor::wire(&ui);

    // a settings file that could not be read is the first thing the user must see
    // (and so is an exit-save that failed last time)
    ui::set_status(&ui, ui::startup_status(load_report, ui::take_exit_failure()));
    // after the startup status: an agent-access failure (off by default) replaces it
    let mcp = ui::mcp::wire(&ui, &ctx);
    let _meeting_timer = ui::meeting::wire(&ui, &ctx);

    ui.window().on_close_requested(|| ui::on_main_close(|| drop(slint::quit_event_loop())));
    ui.run()?;
    ui::settings::save_at_exit(&ui);
    // an export, an agent job or a model download that is still running is told to stop at once (the engine deletes its .part.mp4),
    // agent requests are refused and the pipe closed, the recorder shuts down meanwhile, then they are waited for
    // (at most 5 s)
    ui::export::shutdown_around(|| {
        mcp.borrow_mut().shutdown();
        ctx.shutdown();
    });
    Ok(())
}
