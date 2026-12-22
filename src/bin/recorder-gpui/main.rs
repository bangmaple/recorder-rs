//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

mod assets;
mod lang;
mod shell;
mod state;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
mod theme;
mod widgets;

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
        let exit = state.clone();
        cx.on_app_quit(move |cx| {
            exit.update(cx, |s, _| s.save_at_exit());
            async {}
        })
        .detach();
        let window = shell::open(cx);
        cx.spawn(async move |_| {
            if let Err(error) = window.await {
                eprintln!("recorder-gpui: cannot open a window: {error}");
                std::process::exit(1);
            }
        })
        .detach();
    });
}
