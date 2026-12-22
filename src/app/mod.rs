//! UI logic with no toolkit (neither slint nor gpui), shared by the front ends.

#[cfg(unix)]
pub mod cli;
pub mod errlog;
pub mod hotkey;
#[cfg(unix)]
pub mod local_ctl;
pub mod record;
pub mod screenshot;
pub mod shell_open;
pub mod shutdown;
pub mod source;
pub mod settings;
pub mod status;
#[cfg(target_os = "linux")]
pub mod tray;
