//! The colours of the Slint app's palette, laid over gpui-component's theme.

use gpui::{rgb, App, Rgba, Window};
use gpui_component::{Theme, ThemeMode};

pub struct Tokens {
    pub background: Rgba,
    pub foreground: Rgba,
    pub card: Rgba,
    pub primary: Rgba,
    pub primary_foreground: Rgba,
    pub muted_foreground: Rgba,
    pub destructive: Rgba,
    /// The record button; gpui-component's theme has no colour for it.
    #[allow(dead_code)] // read by the record button, not built yet
    pub rec: Rgba,
}

pub fn tokens(dark: bool) -> Tokens {
    let [background, foreground, card, primary, primary_foreground, muted_foreground, destructive] = if dark {
        [0x0a0a0a, 0xfafafa, 0x171717, 0xe5e5e5, 0x171717, 0xa1a1a1, 0xff6467]
    } else {
        [0xfafafa, 0x171717, 0xf5f5f5, 0x171717, 0xfafafa, 0x737373, 0xdc2626]
    }
    .map(rgb);
    Tokens {
        background,
        foreground,
        card,
        primary,
        primary_foreground,
        muted_foreground,
        destructive,
        rec: rgb(0xdc2626),
    }
}

/// Sets gpui-component's theme mode and colours, and redraws every window.
pub fn apply(cx: &mut App, dark: bool) {
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    // A second edit: changing the mode reloads gpui-component's own colours.
    let t = tokens(dark);
    Theme::update(cx, |theme| {
        theme.background = t.background.into();
        theme.foreground = t.foreground.into();
        theme.group_box = t.card.into();
        theme.primary = t.primary.into();
        theme.primary_foreground = t.primary_foreground.into();
        theme.button_primary = t.primary.into();
        theme.button_primary_foreground = t.primary_foreground.into();
        theme.muted_foreground = t.muted_foreground.into();
        theme.danger = t.destructive.into();
    });
}

/// Applies the window's light or dark appearance now and whenever the OS changes it.
pub fn follow(window: &mut Window, cx: &mut App) {
    apply(cx, ThemeMode::from(window.appearance()).is_dark());
    window
        .observe_window_appearance(|window, cx| apply(cx, ThemeMode::from(window.appearance()).is_dark()))
        .detach();
}
