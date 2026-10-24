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

    // a settings file that could not be read is the first thing the user must see
    ui::set_status(&ui, load_report.unwrap_or_else(|| "Ready — F12 to record".to_string()));

    ui.run()?;
    ui::settings::save_at_exit(&ui);
    ctx.shutdown();
    Ok(())
}
