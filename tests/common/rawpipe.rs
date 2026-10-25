//! A bare named-pipe "GUI" for client-side tests: accepts one connection, reads one request line, never answers,
//! and reports when the client end goes away. Synchronous Win32 calls only; the serving thread is joined by `finish`.
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use windows::core::{Owned, HSTRING};
use windows::Win32::Storage::FileSystem::{ReadFile, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT};

pub struct RawGui {
    got: Receiver<()>,
    gone: Receiver<Instant>,
    thread: std::thread::JoinHandle<()>,
}

impl RawGui {
    pub fn start(name: &str) -> RawGui {
        let n = HSTRING::from(name);
        let h = unsafe { CreateNamedPipeW(&n, PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 65536, 65536, 0, None) };
        assert!(!h.is_invalid(), "cannot create the test pipe");
        let h = h; // the created instance exists before this returns, so clients never race the server
        struct Send(windows::Win32::Foundation::HANDLE);
        unsafe impl std::marker::Send for Send {}
        impl Send {
            fn take(self) -> windows::Win32::Foundation::HANDLE {
                self.0
            }
        }
        let h = Send(h);
        let (gtx, got) = channel();
        let (dtx, gone) = channel();
        let thread = std::thread::spawn(move || {
            let h = unsafe { Owned::new(h.take()) };
            let _ = unsafe { ConnectNamedPipe(*h, None) };
            let mut b = [0u8; 1];
            let mut line = 0;
            while line < 1 {
                let mut n = 0u32;
                if unsafe { ReadFile(*h, Some(&mut b), Some(&mut n), None) }.is_err() || n == 0 {
                    break;
                }
                if b[0] == b'\n' {
                    line += 1;
                }
            }
            let _ = gtx.send(());
            let end = Instant::now() + Duration::from_secs(30);
            while Instant::now() < end {
                if unsafe { PeekNamedPipe(*h, None, 0, None, None, None) }.is_err() {
                    let _ = dtx.send(Instant::now());
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        RawGui { got, gone, thread }
    }

    /// Blocks until the request line arrived.
    pub fn wait_request(&self, limit: Duration) -> bool {
        self.got.recv_timeout(limit).is_ok()
    }

    /// When the client end closed, if it did within `limit`.
    pub fn client_gone(&self, limit: Duration) -> Option<Instant> {
        self.gone.recv_timeout(limit).ok()
    }

    pub fn finish(self) {
        let _ = self.gone.recv_timeout(Duration::from_secs(31));
        self.thread.join().unwrap();
    }
}
