use gpui::{
    div, px, size, App, AppContext, Context, IntoElement, ParentElement, QuitMode, Render, Styled, Task,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions,
};
use gpui_component::{ActiveTheme, Root};

use crate::theme;

/// The main window's content; for now only the app name and version.
pub struct Shell {
    version: &'static str,
}

impl Shell {
    pub fn new(version: &'static str) -> Shell {
        Shell { version }
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child("recorder-rs")
            .child(div().text_color(cx.theme().muted_foreground).child(self.version))
    }
}

/// Opens the main window; the app quits when the last window closes. A task because gpui opens windows
/// asynchronously: await it to learn whether the window could be created.
pub fn open(cx: &mut App) -> Task<gpui::Result<WindowHandle<Root>>> {
    // With no display server gpui falls back to a headless platform that opens invisible windows, which
    // would leave the app running with nothing to close.
    if cx.compositor_name() == "headless" {
        return Task::ready(Err(gpui::private::anyhow::anyhow!("no Wayland or X11 display")));
    }
    cx.set_quit_mode(QuitMode::LastWindowClosed);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(720.), px(520.)), cx)),
        window_min_size: Some(size(px(640.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("recorder-rs".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        theme::follow(window, cx);
        let view = cx.new(|_| Shell::new(env!("CARGO_PKG_VERSION")));
        cx.new(|cx| Root::new(view, window, cx))
    })
}
