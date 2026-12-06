//! Control transports behind the `control::pipe` facade: the Windows named pipe, or the "unavailable" stub where no
//! transport exists yet. One of the two is compiled; both export the same names.

#[cfg(windows)]
mod windows_pipe;
#[cfg(windows)]
pub use windows_pipe::{call, call_cancellable, client_gone, current_sid, pipe_flags, pipe_name, qos_flags, sddl_for, serve, serve_with, Config, Handler, Server};
#[cfg(windows)]
pub(in crate::control) use windows_pipe::create_private_file;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{call, call_cancellable, client_gone, pipe_name, serve, serve_with, Config, Handler, Server};
#[cfg(not(windows))]
pub(in crate::control) use unsupported::create_private_file;
