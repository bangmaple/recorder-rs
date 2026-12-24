//! The GPUI front end of recorder-rs (feature `gpui-ui`); the Slint app stays the default binary.

// a window app: without this Windows opens a console beside it
#![cfg_attr(windows, windows_subsystem = "windows")]

mod access;
mod agents;
mod assets;
mod consent;
mod devices;
mod ffmpeg_card;
mod finished;
mod editor;
mod games;
mod meetings;
mod mic;
mod host;
mod lang;
mod lifecycle;
mod local_ctl;
mod modal;
mod nav;
mod pages;
#[cfg(feature = "remote")]
mod remote;
mod shell;
mod shortcuts;
mod shutter;
mod simple;
mod state;
mod status;
#[cfg(target_os = "linux")]
mod strip_x11;
#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
mod theme;
mod toolbar;
mod update_card;
#[cfg(target_os = "linux")]
mod tray;
mod videos;
mod widgets;
mod workflow_edit;
#[cfg(any(windows, target_os = "macos", all(test, feature = "gpui-test", target_os = "linux")))]
mod win;

use gpui::AppContext;
use recorder::settings::Settings;

use crate::state::AppState;

fn main() {
    recorder::platform::process::harden_startup();
    // the helper that keeps a copy alive after the app is gone
    if recorder::platform::clipboard::serve_if_asked() {
        return;
    }
    // first, so the folders (config, state, runtime) are this app's own and never the Slint app's
    recorder::platform::paths::use_gpui_app_name();
    // --help and usage errors still reach the terminal that started us
    // SAFETY: no pointer arguments; it fails harmlessly without a parent console
    #[cfg(windows)]
    let _ = unsafe { windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS) };
    // `recorder-gpui --toggle|--pause|--screenshot|--status|--show`: talk to the running app and exit, no window
    if let Some(code) = recorder::app::cli::run(&recorder::app::cli::utf8_args(std::env::args_os().skip(1))) {
        std::process::exit(code);
    }
    // one app: a second launch shows the first one's window
    if recorder::app::cli::second_launch() {
        return;
    }
    gpui_platform::application().with_assets(assets::Assets).run(|cx| {
        gpui_component::init(cx);
        let state = cx.new(|cx| {
            AppState::new(
                Settings::default_path(),
                recorder::platform::primary_size(),
                recorder::platform::caps::support,
                recorder::i18n::os_ui_languages,
                recorder::app::record::Ctx::default(),
                cx,
            )
        });
        lifecycle::wire(&state, cx);
        if cfg!(target_os = "macos") {
            lifecycle::wire_quit_key(&state, cx);
        }
        videos::start(&state, cx);
        games::start(&state, cx);
        meetings::start(&state, cx);
        update_card::start(&state, cx);
        agents::start(&state, agents::Setup::real(), cx);
        #[cfg(feature = "remote")]
        remote::start(&state, remote::Setup::real(), cx);
        host::start_loops(state.clone(), cx);
        shortcuts::wire(&state, cx);
        // the tray starts before the window
        #[cfg(target_os = "linux")]
        let tray = tray::wire(&state, cx);
        #[cfg(not(target_os = "linux"))]
        let tray = false;
        cx.set_quit_mode(lifecycle::quit_mode(tray));
        state.update(cx, |s, cx| {
            s.tray = tray;
            s.check_whisper(cx);
            s.check_codecs(cx);
        });
        // parts of a recording interrupted while paused become visible files
        host::with_host(&state, cx, |h, _| recorder::app::record::sweep_on_start(h));
        local_ctl::wire(&state, cx);
        #[cfg(any(windows, target_os = "macos"))]
        win::install(cx);
        #[cfg(target_os = "linux")]
        strip_x11::install(cx);
        let window = shell::open(state.clone(), cx);
        state.update(cx, |s, _| s.opening = true);
        cx.spawn(async move |cx| match window.await {
            Ok(window) => state.update(cx, |s, _| {
                s.window = Some(window);
                s.opening = false;
            }),
            Err(error) => {
                eprintln!("recorder-gpui: cannot open a window: {error}");
                std::process::exit(1);
            }
        })
        .detach();
    });
}
