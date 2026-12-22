//! Facade for the per-user control transport. The names are the same on every OS (`Config`, `Handler`, `Server`,
//! `serve`, `serve_with`, `call`, `call_cancellable`, `pipe_name`, `client_gone`); `ipc` picks the backend. The Windows
//! named pipe keeps its security helpers public for the pipe tests.

pub use super::ipc::{call, call_cancellable, client_gone, pipe_name, windows_pipe_name, serve, serve_with, Config, Handler, Server};
#[cfg(windows)]
pub use super::ipc::{current_sid, pipe_flags, qos_flags, sddl_for};
#[cfg(unix)]
pub use super::ipc::{call_local, peer_uid_matches, runtime_dir_is_safe, serve_local, ui_socket_name, LocalHandler};
