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
    let _videos_timer = ui::videos::wire(&ui);
    ui::editor::wire(&ui);

    // a settings file that could not be read is the first thing the user must see
    // (and so is an exit-save that failed last time)
    ui::set_status(&ui, ui::startup_status(load_report, ui::take_exit_failure()));

    ui.run()?;
    ui::settings::save_at_exit(&ui);
    // an export or a model download that is still running is told to stop (the engine deletes its .part.mp4) and waited for
    ui::export::shutdown();
    ctx.shutdown();
    Ok(())
}
