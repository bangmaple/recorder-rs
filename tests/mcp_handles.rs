#![cfg(windows)]
//! Own test binary (own process): the handle count is process-wide, so parallel tests would make it flaky.
use recorder::control::pipe::{call, pipe_name, serve, Server};
use recorder::control::{Request, Response};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn count() -> i64 {
    let mut c = 0u32;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut c).unwrap() };
    c as i64
}

#[test]
fn many_sequential_calls_do_not_leak_handles() {
    let n = format!("{}-handles-{}", pipe_name().unwrap(), std::process::id());
    let s: Server = serve(&n, Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| Ok(Response::Opened))).unwrap();
    let go = || call(&n, TOKEN, &Request::StopRecording, Duration::from_secs(3)).unwrap();
    assert_eq!(go(), Ok(Response::Opened));
    let before = count();
    for _ in 0..200 {
        assert_eq!(go(), Ok(Response::Opened));
    }
    let grew = count() - before;
    assert!(grew <= 4, "handle count grew by {grew}");
    s.stop().unwrap();
}
