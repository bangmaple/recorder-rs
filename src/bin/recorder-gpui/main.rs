//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

mod assets;
mod lang;
mod shell;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
mod theme;
mod widgets;

use recorder::i18n::{os_ui_languages, resolve};

fn main() {
    // first, so the folders (config, state, runtime) are this app's own and never the Slint app's
    recorder::platform::paths::set_app_name("recorder-gpui");
    gpui_platform::application().with_assets(assets::Assets).run(|cx| {
        gpui_component::init(cx);
        lang::apply(resolve(Default::default(), &os_ui_languages()), cx);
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
