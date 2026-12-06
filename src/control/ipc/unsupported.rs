//! Transport for systems that have no control channel yet: nothing is served and nothing is dialled, every entry point
//! says why. The real transports replace this per OS behind the same names.

use crate::control::{Reply, Request};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const AGENT_ACCESS_UNAVAILABLE: &str = "Agent access is not available on this system"; // tr

/// Server-side deadlines, same shape as the Windows pipe so callers build it the same way.
#[derive(Clone, Copy)]
pub struct Config {
    pub frame: Duration,
    pub idle: Duration,
    pub stop_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config { frame: Duration::from_secs(5), idle: Duration::from_secs(30), stop_timeout: Duration::from_secs(3) }
    }
}

pub type Handler = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

/// Never constructed here (`serve*` always fail); the methods exist so callers compile unchanged.
pub struct Server {
    closing: Arc<AtomicBool>,
}

impl Server {
    pub fn closing(&self) -> Arc<AtomicBool> {
        self.closing.clone()
    }

    pub fn stop(self) -> Result<(), String> {
        Ok(())
    }
}

pub fn pipe_name() -> Result<String, String> {
    Err(AGENT_ACCESS_UNAVAILABLE.into())
}

pub fn client_gone() -> bool {
    false
}

pub fn serve(_name: &str, _token: Arc<Mutex<String>>, _handler: Handler) -> Result<Server, String> {
    Err(AGENT_ACCESS_UNAVAILABLE.into())
}

pub fn serve_with(_name: &str, _token: Arc<Mutex<String>>, _handler: Handler, _cfg: Config, _closing: Arc<AtomicBool>) -> Result<Server, String> {
    Err(AGENT_ACCESS_UNAVAILABLE.into())
}

pub fn call(_name: &str, _token: &str, _req: &Request, _timeout: Duration) -> Result<Reply, String> {
    Err(AGENT_ACCESS_UNAVAILABLE.into())
}

pub fn call_cancellable(_name: &str, _token: &str, _req: &Request, _timeout: Duration, _cancel: Arc<AtomicBool>) -> Result<Reply, String> {
    Err(AGENT_ACCESS_UNAVAILABLE.into())
}

/// A token file is never world-readable: `create_new` (no clobbering, no following a planted symlink) with mode 0600.
/// Directory modes, ownership checks and the socket are the Linux transport's job.
pub(in crate::control) fn create_private_file(path: &std::path::Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_point_reports_the_reason() {
        let h: Handler = Arc::new(|_| Err("x".into()));
        let t = Arc::new(Mutex::new(String::new()));
        assert_eq!(pipe_name(), Err(AGENT_ACCESS_UNAVAILABLE.to_string()));
        assert_eq!(serve("n", t.clone(), h.clone()).err().as_deref(), Some(AGENT_ACCESS_UNAVAILABLE));
        assert_eq!(serve_with("n", t, h, Config::default(), Arc::new(AtomicBool::new(false))).err().as_deref(), Some(AGENT_ACCESS_UNAVAILABLE));
        assert_eq!(call("n", "t", &Request::Status, Duration::from_millis(1)).err().as_deref(), Some(AGENT_ACCESS_UNAVAILABLE));
        let c = call_cancellable("n", "t", &Request::Status, Duration::from_millis(1), Arc::new(AtomicBool::new(false)));
        assert_eq!(c.err().as_deref(), Some(AGENT_ACCESS_UNAVAILABLE));
        assert!(!client_gone());
    }

    #[test]
    fn private_file_is_0600_new_only_and_refuses_a_symlink() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("rs-unsupported-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t");
        let f = create_private_file(&p).unwrap();
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(create_private_file(&p).is_err());
        let l = d.join("l");
        symlink(&p, &l).unwrap();
        assert!(create_private_file(&l).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
