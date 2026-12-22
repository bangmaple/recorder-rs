//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

mod shell;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;

fn main() {
    gpui_platform::application().run(|cx| {
        gpui_component::init(cx);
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
