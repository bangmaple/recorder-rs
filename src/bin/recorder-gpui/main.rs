//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

mod lang;
mod shell;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
mod theme;

use recorder::i18n::{os_ui_languages, resolve};

fn main() {
    gpui_platform::application().run(|cx| {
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
