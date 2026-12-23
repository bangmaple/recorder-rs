//! Control transports behind the `control::pipe` facade: the Windows named pipe, the Unix domain socket, or the
//! "unavailable" stub for any other system. Exactly one is compiled; all export the same names.

/// The Windows pipe name of the app named `app` for the user `sid` (pure, so it is tested on every OS).
pub fn windows_pipe_name(app: &str, sid: &str) -> String {
    format!(r"\\.\pipe\{app}-{sid}")
}

/// The DACL and label of the video feed pipe: the current user only, and nothing below medium integrity.
#[cfg_attr(not(windows), allow(dead_code))] // the Windows feed pipe
pub fn feed_pipe_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})S:(ML;;NWNR;;;ME)")
}

#[cfg(test)]
mod feed_tests {
    #[test]
    fn the_feed_pipe_is_closed_to_others_and_to_low_integrity() {
        assert_eq!(super::feed_pipe_sddl("S-1-5-21-1"), "D:P(A;;GA;;;S-1-5-21-1)S:(ML;;NWNR;;;ME)");
    }
}

#[cfg(windows)]
mod windows_pipe;
#[cfg(windows)]
pub use windows_pipe::{call, call_cancellable, client_gone, current_sid, pipe_flags, pipe_name, qos_flags, sddl_for, serve, serve_with, Config, Handler, Server};
#[cfg(windows)]
pub(in crate::control) use windows_pipe::create_private_file;
#[cfg(windows)]
pub(crate) use windows_pipe::create_feed_pipe;

#[cfg(unix)]
mod unix_socket;
#[cfg(unix)]
pub use unix_socket::{
    call, call_cancellable, call_local, client_gone, peer_uid_matches, pipe_name, runtime_dir_is_safe, serve, serve_local, serve_with, ui_socket_name, Config, Handler, LocalHandler, Server,
};

#[cfg(not(any(windows, unix)))]
mod unsupported;
#[cfg(not(any(windows, unix)))]
pub use unsupported::{call, call_cancellable, client_gone, pipe_name, serve, serve_with, Config, Handler, Server};
#[cfg(not(any(windows, unix)))]
pub(in crate::control) use unsupported::create_private_file;

#[cfg(test)]
mod name_tests {
    #[test]
    fn the_windows_pipe_name_follows_the_app_name() {
        assert_eq!(super::windows_pipe_name("recorder-rs", "S-1"), r"\\.\pipe\recorder-rs-S-1");
        assert_eq!(super::windows_pipe_name("recorder-gpui", "S-1"), r"\\.\pipe\recorder-gpui-S-1");
    }
}
