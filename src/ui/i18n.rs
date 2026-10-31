//! Slint glue for the language: bundled `.slint` translations, the per-window font, and Rust-pushed labels.

use crate::App;
use recorder::i18n::{font_for, set_lang, slint_code, Lang};
use slint::ComponentHandle;

/// Switches every window to `l`. Must run after `App::new` (bundled translations need a component).
pub fn apply(ui: &App, l: Lang) {
    set_lang(l);
    if let Err(e) = slint::select_bundled_translation(slint_code(l)) {
        eprintln!("language {}: {e:?}", slint_code(l));
    }
    ui.global::<crate::Lang>().set_font(font_for(l).into());
    super::indicator::set_font(font_for(l));
    relocalize(ui);
}

/// Re-pushes every stateful label Rust set (`@tr` bindings update by themselves). Later tasks append here.
pub fn relocalize(ui: &App) {
    super::settings::refresh_summary_now(ui);
    super::output::push_settings(ui);
}
