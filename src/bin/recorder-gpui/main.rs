//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

mod assets;
mod lang;
mod nav;
mod pages;
mod shell;
mod state;
mod status;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
mod theme;
mod toolbar;
mod widgets;
#[cfg(any(windows, all(test, feature = "gpui-test", target_os = "linux")))]
mod win;

use gpui::AppContext;
use recorder::settings::Settings;

use crate::state::AppState;

fn main() {
    // first, so the folders (config, state, runtime) are this app's own and never the Slint app's
    recorder::platform::paths::set_app_name("recorder-gpui");
    gpui_platform::application().with_assets(assets::Assets).run(|cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            AppState::new(
                Settings::default_path(),
                recorder::platform::primary_size(),
                recorder::platform::caps::support,
                recorder::i18n::os_ui_languages,
                cx,
            )
        });
        state::save_on_quit(&state, cx);
        state.update(cx, |s, cx| s.check_whisper(cx));
        #[cfg(windows)]
        win::install(cx);
        let window = shell::open(state, cx);
        cx.spawn(async move |_| {
            if let Err(error) = window.await {
                eprintln!("recorder-gpui: cannot open a window: {error}");
                std::process::exit(1);
            }
        })
        .detach();
    });
}
