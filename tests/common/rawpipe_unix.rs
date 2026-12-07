//! A bare unix-socket "GUI" for client-side tests: accepts one connection, reads one request line, never answers,
//! and reports when the client end goes away. Same API as the Windows `rawpipe`; the serving thread is joined by `finish`.
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

pub struct RawGui {
    got: Receiver<()>,
    gone: Receiver<Instant>,
    thread: std::thread::JoinHandle<()>,
}

impl RawGui {
    pub fn start(name: &str) -> RawGui {
        // bound before this returns, so clients never race the server
        let listener = UnixListener::bind(name).expect("cannot create the test socket");
        let path = name.to_string();
        let (gtx, got) = channel();
        let (dtx, gone) = channel();
        let thread = std::thread::spawn(move || {
            // never block forever: a failed test must not hang the run
            listener.set_nonblocking(true).expect("nonblocking test socket");
            let wait = Instant::now() + Duration::from_secs(30);
            let accepted = loop {
                match listener.accept() {
                    Ok(c) => break Some(c),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < wait => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break None,
                }
            };
            if let Some((mut s, _)) = accepted {
                let _ = s.set_nonblocking(false);
                let mut b = [0u8; 1];
                loop {
                    match s.read(&mut b) {
                        Ok(1) if b[0] == b'\n' => break,
                        Ok(1) => {}
                        _ => break,
                    }
                }
                let _ = gtx.send(());
                let _ = s.set_read_timeout(Some(Duration::from_millis(10)));
                let end = Instant::now() + Duration::from_secs(30);
                while Instant::now() < end {
                    match s.read(&mut b) {
                        Ok(0) => {
                            let _ = dtx.send(Instant::now());
                            break;
                        }
                        Ok(_) => {}
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                        Err(_) => {
                            let _ = dtx.send(Instant::now());
                            break;
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(path);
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
