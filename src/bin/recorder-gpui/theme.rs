//! The colours of the Slint app's palette, laid over gpui-component's theme.

use gpui::{px, rgb, App, Pixels, Rgba, Window};
use gpui_component::{Theme, ThemeMode};

/// `ui/theme/tokens.slint`'s corner radii.
#[allow(dead_code)] // read by the pages, not built yet
pub const RADIUS_SM: Pixels = px(6.);
#[allow(dead_code)]
pub const RADIUS_MD: Pixels = px(8.);
#[allow(dead_code)]
pub const RADIUS_LG: Pixels = px(10.);

pub struct Tokens {
    pub background: Rgba,
    pub foreground: Rgba,
    pub card: Rgba,
    pub primary: Rgba,
    pub primary_foreground: Rgba,
    pub muted_foreground: Rgba,
    pub destructive: Rgba,
    // gpui-component's theme has no colour for the ones below, or another one.
    /// The record button.
    #[allow(dead_code)] // read by the pages, not built yet
    pub rec: Rgba,
    #[allow(dead_code)]
    pub muted: Rgba,
    /// Text and icons on red or blue fills.
    #[allow(dead_code)]
    pub on_accent: Rgba,
    #[allow(dead_code)]
    pub info: Rgba,
    #[allow(dead_code)]
    pub ring: Rgba,
    /// The translucent focus ring.
    #[allow(dead_code)] // read by the editor's own controls
    pub ring_muted: Rgba,
    #[allow(dead_code)]
    pub destructive_text: Rgba,
    #[allow(dead_code)]
    pub border_hairline: Rgba,
    #[allow(dead_code)]
    pub border_hairline_strong: Rgba,
    #[allow(dead_code)]
    pub surface_1: Rgba,
    #[allow(dead_code)]
    pub surface_2: Rgba,
    #[allow(dead_code)]
    pub surface_3: Rgba,
}

pub fn tokens(dark: bool) -> Tokens {
    let pick = |light: u32, dark_: u32| rgb(if dark { dark_ } else { light });
    // white over dark, black over light
    let overlay = |a: f32| {
        let v = if dark { 1. } else { 0. };
        Rgba { r: v, g: v, b: v, a }
    };
    Tokens {
        background: pick(0xfafafa, 0x0a0a0a),
        foreground: pick(0x171717, 0xfafafa),
        card: pick(0xf5f5f5, 0x171717),
        primary: pick(0x171717, 0xe5e5e5),
        primary_foreground: pick(0xfafafa, 0x171717),
        muted_foreground: pick(0x666666, 0xa1a1a1),
        destructive: pick(0xdc2626, 0xff6467),
        rec: rgb(0xdc2626),
        muted: pick(0xf5f5f5, 0x262626),
        on_accent: rgb(0xffffff),
        info: rgb(0x2563eb),
        ring: pick(0x404040, 0x737373),
        ring_muted: Rgba {
            a: 0.5,
            ..pick(0x404040, 0x737373)
        },
        destructive_text: pick(0x991b1b, 0xffa2a2),
        border_hairline: overlay(0.10),
        border_hairline_strong: overlay(0.20),
        surface_1: overlay(0.04),
        surface_2: overlay(0.08),
        surface_3: overlay(0.12),
    }
}

/// The tokens of the theme in use.
pub fn current(cx: &App) -> Tokens {
    tokens(gpui_component::ActiveTheme::theme(cx).mode.is_dark())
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
        theme.ring = t.ring.into();
        theme.border = t.border_hairline.into();
        theme.input = t.border_hairline.into();
        // the Slint switch draws an outlined track; this one has no outline, so its off colour is the outline's
        theme.switch = t.border_hairline_strong.into();
        theme.radius = RADIUS_MD;
        theme.radius_lg = RADIUS_LG;
    });
}

/// Applies the window's light or dark appearance now and whenever the OS changes it.
pub fn follow(window: &mut Window, cx: &mut App) {
    apply(cx, ThemeMode::from(window.appearance()).is_dark());
    window
        .observe_window_appearance(|window, cx| apply(cx, ThemeMode::from(window.appearance()).is_dark()))
        .detach();
}

#[cfg(test)]
mod tests {
    use gpui::{rgb, Rgba};

    use super::tokens;

    /// WCAG relative luminance.
    fn luminance(c: Rgba) -> f32 {
        let lin = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn ratio(a: Rgba, b: Rgba) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn muted_text_reaches_contrast() {
        assert_eq!(tokens(false).muted_foreground, rgb(0x666666));
        for dark in [false, true] {
            let t = tokens(dark);
            for bg in [t.background, t.card, t.muted] {
                let r = ratio(t.muted_foreground, bg);
                assert!(r >= 4.5, "dark={dark}: muted text on {bg:?} is {r:.2}:1");
            }
        }
    }
}
