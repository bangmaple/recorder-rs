//! Switching the UI language at run time.

use gpui::App;
use gpui_component::Theme;
use recorder::i18n::{font_for, set_lang, Lang};

/// gpui's name for the OS's UI font; gpui-component's theme starts with it.
const SYSTEM_FONT: &str = ".SystemUIFont";

/// Sets the language and the font its script needs, then redraws every window.
pub fn apply(l: Lang, cx: &mut App) {
    set_lang(l);
    // Linux: a named CJK family resolves to the variable font's default (Thin) face; system fallback asks it for the
    // UI font's weight instead. Han shapes then follow the OS locale.
    let family = if cfg!(target_os = "linux") { "" } else { font_for(l) };
    Theme::update(cx, |theme| {
        theme.font_family = if family.is_empty() { SYSTEM_FONT } else { family }.into();
    });
    cx.refresh_windows();
}
