//! UI logic with no toolkit (neither slint nor gpui), shared by the front ends.

pub mod about;
pub mod agent;
pub mod area_select;
pub mod caps;
pub mod cli;
pub mod consent;
pub mod devices;
pub mod dialogs;
pub mod dir_commit;
pub mod editor;
pub mod errlog;
pub mod export;
pub mod games;
pub mod hotkey;
pub mod indicator;
#[cfg(unix)]
pub mod local_ctl;
pub mod meeting;
pub mod models;
pub mod overlay;
pub mod preview;
pub mod record;
pub mod screenshot;
pub mod session_hooks;
pub mod settings;
pub mod shell_open;
pub mod shutdown;
pub mod simple;
pub mod source;
pub mod status;
#[cfg(target_os = "linux")]
pub mod tray;
pub mod update;
pub mod videos;
pub mod window_pick;
