//! Per-user control transport over Unix domain sockets (design 8): server (an accept thread, one thread per connection) and client.
//!
//! Security model, in the order an attacker would try things:
//! * Where: `$XDG_RUNTIME_DIR/recorder-rs/` only. `XDG_RUNTIME_DIR` unset, relative, not ours or not `0700` means the
//!   socket is not created and the reason is shown; there is no `/tmp` fallback anywhere. macOS has no such variable:
//!   it uses `$TMPDIR/rs/` (`TMPDIR` is the per-user private `/var/folders/..../T`, which must pass the same checks)
//!   with the short names `c.sock`/`u.sock`, and every path must fit `sun_path` (104 bytes there, 108 on Linux).
//! * Creation: the directory is made `0700` (`DirBuilder::mode`), then checked with `lstat` (no symlinks, ours, no
//!   group/other bits). The socket is bound, `chmod`ed `0600` and verified with `lstat`. The process umask is never
//!   touched (it is process-global and would change what other threads and child processes create); the `0700` parent
//!   makes the short bind->chmod window unreachable for anyone but this user, and a same-uid peer is the only possible
//!   connector anyway.
//! * One server per name: an `flock` on `<name>.lock` is held for the server's life. A stale socket file is removed
//!   only when it is a socket we own, we hold the lock, and `connect` is refused (ECONNREFUSED); a socket that
//!   answers is a live instance and is never stolen; anything else at the path is left alone.
//! * Peers: the server reads `SO_PEERCRED` (`getpeereid` on macOS) of every connection and drops a peer whose uid is not
//!   ours before reading a byte; the client checks the server's uid before it writes the token.
//! * Frames: at most 64 KiB, one reply, deadlines (`Config`). Connections are read on their own threads (at most 8, the
//!   next one is answered `busy` and closed; the first frame must be complete within `Config::frame`, 1 s by default,
//!   so silent same-user peers cannot starve a CLI call) but handlers run one at a time.
//!
//! Shutdown contract (same as the Windows pipe): `stop`/`Drop` set `closing` FIRST, then wait up to
//! `Config::stop_timeout` for the serving thread; a handler that ignores `closing` is detached (`stop` returns
//! `Err("handler still running")`). The thread removes the socket file on its way out, but only if the path still is
//! the socket it created.

use crate::control::wire::{read_frame, token_eq, write_frame, Envelope, MAX_FRAME};
use crate::control::{Reply, Request, NOT_RUNNING};
use crate::platform::paths::{resolve, Dir, Os};
use nix::fcntl::{Flock, FlockArg};
use nix::sys::socket::{recv, MsgFlags};
use nix::unistd::geteuid;
use std::cell::Cell;
use std::fs::{File, Metadata};
use std::io::{self, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Server-side deadlines: `frame` bounds the first frame of a connection (a pre-auth deadline: a client that has not
/// sent a whole frame by then is closed), `idle` every later one.
#[derive(Clone, Copy)]
pub struct Config {
    pub frame: Duration,
    pub idle: Duration,
    pub stop_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config { frame: Duration::from_secs(1), idle: Duration::from_secs(30), stop_timeout: Duration::from_secs(3) }
    }
}

pub type Handler = Arc<dyn Fn(Request) -> Reply + Send + Sync>;
/// For `ui.sock`: gets the request frame as text, returns the reply frame (one line of JSON).
pub type LocalHandler = Arc<dyn Fn(&str) -> String + Send + Sync>;

const MAX_CONNS: usize = 8;
const POLL: Duration = Duration::from_millis(50);
const ACCEPT_POLL: Duration = Duration::from_millis(5);
const ALREADY: &str = "control socket already served by another instance";

/// True when `meta` (from `symlink_metadata`) describes a real directory owned by `euid` that nobody else can enter.
pub fn runtime_dir_is_safe(meta: &Metadata, euid: u32) -> bool {
    meta.file_type().is_dir() && meta.uid() == euid && meta.permissions().mode() & 0o077 == 0
}

/// A peer may talk to us only when it runs as the same user.
pub fn peer_uid_matches(peer: u32, me: u32) -> bool {
    peer == me
}

fn euid() -> u32 {
    geteuid().as_raw()
}

fn unsafe_dir(what: &Path) -> String {
    format!("{} must be a directory owned by you with mode 0700 (no symlink); the control socket is not created", what.display())
}

fn dir_is_safe(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| runtime_dir_is_safe(&m, euid()))
}

/// `sockaddr_un.sun_path` capacity in bytes, NUL included: 104 on macOS (BSD), 108 on Linux.
pub fn sun_path_capacity(os: Os) -> usize {
    match os {
        Os::Macos => 104,
        _ => 108,
    }
}

/// Which of our two sockets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sock {
    Control,
    Ui,
}

impl Sock {
    /// Linux keeps the long names; macOS gets short ones because `$TMPDIR` (`/var/folders/xx/yyyy.../T`) already eats half of `sun_path`.
    fn file(self, os: Os) -> &'static str {
        match (os, self) {
            (Os::Macos, Sock::Control) => "c.sock",
            (Os::Macos, Sock::Ui) => "u.sock",
            (_, Sock::Control) => "control.sock",
            (_, Sock::Ui) => "ui.sock",
        }
    }
}

/// The variable the per-user private folder comes from on `os`.
fn root_var(os: Os) -> &'static str {
    if os == Os::Macos { "TMPDIR" } else { "XDG_RUNTIME_DIR" }
}

/// Pure: `path` must fit in `sun_path` of `os` (with its NUL), else a message saying how long it is and what to do.
pub fn check_socket_len(os: Os, path: &Path) -> Result<(), String> {
    let (n, cap) = (path.as_os_str().len(), sun_path_capacity(os));
    if n < cap {
        return Ok(());
    }
    let var = root_var(os);
    Err(format!(
        "the socket path {} is {n} bytes but the system allows at most {} bytes; point {var} at a shorter folder. The control socket is not created",
        path.display(),
        cap - 1
    ))
}

/// The socket path for `which` under the per-user private folder of `os` (`$XDG_RUNTIME_DIR/recorder-rs`, or `$TMPDIR/rs` on macOS), or why there is none. Nothing is created here.
fn socket_in(os: Os, env: &dyn Fn(&str) -> Option<String>, which: Sock) -> Result<PathBuf, String> {
    let var = root_var(os);
    let app = resolve(os, env, Dir::Runtime).ok_or_else(|| format!("{var} is not set to an absolute path, so there is no safe place for the control socket"))?;
    let root = app.parent().ok_or_else(|| format!("{var} is not usable"))?;
    if !dir_is_safe(root) {
        return Err(format!("{var} ({}) must be a directory owned by you with mode 0700; the control socket is not created", root.display()));
    }
    match std::fs::symlink_metadata(&app) {
        Ok(m) if !runtime_dir_is_safe(&m, euid()) => return Err(unsafe_dir(&app)),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", app.display())),
    }
    let p = app.join(which.file(os));
    check_socket_len(os, &p)?;
    Ok(p)
}

fn real_socket(which: Sock) -> Result<String, String> {
    let p = socket_in(Os::HOST, &|k| std::env::var(k).ok(), which)?;
    p.into_os_string().into_string().map_err(|_| format!("{} is not valid UTF-8", root_var(Os::HOST)))
}

/// The agent (MCP) socket.
pub fn pipe_name() -> Result<String, String> {
    real_socket(Sock::Control)
}

/// The user's own command socket (`--toggle` and friends).
pub fn ui_socket_name() -> Result<String, String> {
    real_socket(Sock::Ui)
}

/// Creates the socket's directory (`0700`) when missing, then insists it is safe.
fn prepare_parent(path: &Path) -> Result<(), String> {
    let dir = path.parent().ok_or("socket path has no folder")?;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        // the mode of `DirBuilder` is cut by the umask (a 0077 mask is fine, a 0277 one is not): say 0700 explicitly
        Ok(()) => std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    if dir_is_safe(dir) { Ok(()) } else { Err(unsafe_dir(dir)) }
}

/// Binds `path`, makes it `0600` and verifies it. Returns the listener and the (device, inode) of the socket file.
///
/// No umask games: the umask is process-global, so tightening it around `bind` would also change what every other
/// thread (and a forked ffmpeg) creates at that instant. The parent directory is already verified `0700` and ours,
/// so nobody but this user can even reach the path between `bind` (which gives `0777 & !umask`) and the `chmod`
/// below, and a peer of the same uid is the only one that could ever connect (and is who we serve anyway).
fn bind_private(path: &Path) -> Result<(UnixListener, (u64, u64)), String> {
    let listener = UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let fix_and_verify = || -> Result<(u64, u64), String> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        let m = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.file_type().is_socket() || m.uid() != euid() || m.permissions().mode() & 0o777 != 0o600 {
            return Err("the control socket was not created with mode 0600 for this user".into());
        }
        Ok((m.dev(), m.ino()))
    };
    match fix_and_verify() {
        Ok(id) => Ok((listener, id)),
        Err(e) => {
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

/// Takes `<name>.lock`; failing to get it means another instance serves this name.
fn lock_instance(path: &Path) -> Result<Flock<File>, String> {
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&lock).map_err(|e| format!("{}: {e}", Path::new(&lock).display()))?;
    if f.metadata().map_err(|e| e.to_string())?.uid() != euid() {
        return Err("the lock file belongs to another user".into());
    }
    Flock::lock(f, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| if e == nix::errno::Errno::EWOULDBLOCK { ALREADY.to_string() } else { e.to_string() })
}

/// What is at `path` before we bind: nothing, a stale socket of ours (removed), or a reason to refuse.
fn clear_stale(path: &Path) -> Result<(), String> {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !m.file_type().is_socket() {
        return Err(format!("{} exists and is not a socket; refusing to remove it", path.display()));
    }
    if m.uid() != euid() {
        return Err(format!("{} belongs to another user; refusing to remove it", path.display()));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(ALREADY.into()),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(s: &UnixStream) -> Result<u32, String> {
    nix::sys::socket::getsockopt(s, nix::sys::socket::sockopt::PeerCredentials).map(|c| c.uid()).map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(s: &UnixStream) -> Result<u32, String> {
    nix::unistd::getpeereid(s).map(|(u, _)| u.as_raw()).map_err(|e| e.to_string())
}

type PeerOk = fn(&UnixStream) -> bool;

fn peer_is_me(s: &UnixStream) -> bool {
    peer_uid(s).is_ok_and(|u| peer_uid_matches(u, euid()))
}

/// A connection with deadlines: every wait is cut into short slices that look at `stop` and the deadline.
struct Conn {
    s: UnixStream,
    deadline: Cell<Option<Instant>>,
    stop: Option<Arc<AtomicBool>>,
    /// Set while a reply is written: shutdown must not swallow the answer ("not running") a waiting client is owed.
    replying: Cell<bool>,
}

impl Conn {
    fn new(s: UnixStream, stop: Option<Arc<AtomicBool>>) -> Conn {
        Conn { s, deadline: Cell::new(None), stop, replying: Cell::new(false) }
    }

    fn set_deadline(&self, d: Duration) {
        self.deadline.set(Some(Instant::now() + d));
    }

    /// The next slice to wait, or the reason to give up.
    fn slice(&self) -> io::Result<Duration> {
        if !self.replying.get() && self.stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "stopped"));
        }
        match self.deadline.get().map(|d| d.saturating_duration_since(Instant::now())) {
            Some(left) if left.is_zero() => Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")),
            Some(left) => Ok(left.min(POLL)),
            None => Ok(POLL),
        }
    }
}

fn retry(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

impl Read for &Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            self.s.set_read_timeout(Some(self.slice()?.max(Duration::from_millis(1))))?;
            match (&self.s).read(buf) {
                Err(e) if retry(&e) => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe) => return Ok(0),
                r => return r,
            }
        }
    }
}

impl Write for &Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            self.s.set_write_timeout(Some(self.slice()?.max(Duration::from_millis(1))))?;
            match (&self.s).write(buf) {
                Err(e) if retry(&e) => continue,
                r => return r,
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn reply_frame(c: &Conn, json: &str) -> io::Result<()> {
    c.replying.set(true);
    let r = write_frame(&mut &*c, json);
    c.replying.set(false);
    r
}

fn reply_value(c: &Conn, r: &Reply) -> io::Result<()> {
    reply_frame(c, &serde_json::to_string(r).unwrap_or_else(|_| r#"{"Err":"internal error"}"#.into()))
}

fn refuse(c: &Conn, cfg: Config, text: &str) {
    c.set_deadline(cfg.frame);
    let _ = reply_value(c, &Err(text.to_string()));
}

thread_local! {
    /// The connection the handler on this thread is serving (-1 = none), for `client_gone`.
    static PEER: Cell<i32> = const { Cell::new(-1) };
}

/// True when the client of the request the calling handler is serving has closed its end. A handler that waits for the
/// user polls this so that it does not act for a client that is no longer there. False off the serving thread.
pub fn client_gone() -> bool {
    let fd = PEER.get();
    if fd < 0 {
        return false;
    }
    match recv(fd, &mut [0u8; 1], MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT) {
        Ok(0) => true,
        Ok(_) => false,
        Err(nix::errno::Errno::EAGAIN) => false,
        Err(_) => true,
    }
}

/// Reads one frame under the connection's deadline. `Err(Some(text))` is the fixed refusal to send, `Err(None)` means
/// close without a word (the client was too slow, or we are shutting down: nothing it sent was wrong).
fn next_frame(rd: &mut BufReader<&Conn>) -> Result<Option<String>, Option<&'static str>> {
    read_frame(rd).map_err(|e| match e.as_str() {
        "frame too large" => Some("frame too large"),
        "timed out" | "stopped" => None,
        _ => Some("bad request"),
    })
}

/// Handlers run one at a time per server (the consent flow and the recording state assume it), but connections are
/// read concurrently, so a silent peer cannot hold up anybody else. Gives up (None) when shutdown begins while waiting.
fn in_turn<T>(c: &Conn, turn: &Mutex<()>, f: impl FnOnce() -> T) -> Option<T> {
    loop {
        match turn.try_lock() {
            Ok(_g) => return Some(f()),
            Err(std::sync::TryLockError::Poisoned(g)) => {
                let _g = g.into_inner();
                return Some(f());
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if c.stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
                    return None;
                }
                std::thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

fn serve_token_conn(c: &Conn, cfg: Config, token: &Mutex<String>, handler: &Handler, turn: &Mutex<()>) {
    let mut rd = BufReader::new(c);
    let mut limit = cfg.frame;
    loop {
        c.set_deadline(limit);
        limit = cfg.idle;
        let frame = match next_frame(&mut rd) {
            Ok(Some(f)) => f,
            Ok(None) => return,
            Err(Some(e)) => return refuse(c, cfg, e),
            Err(None) => return,
        };
        let Ok(env) = serde_json::from_str::<Envelope>(&frame) else { return refuse(c, cfg, "bad request") };
        if !token_eq(&env.token, &token.lock().unwrap_or_else(|e| e.into_inner())) {
            return refuse(c, cfg, "bad token");
        }
        let Some(reply) = in_turn(c, turn, || {
            PEER.set(c.s.as_raw_fd());
            let reply = catch_unwind(AssertUnwindSafe(|| handler(env.request))).unwrap_or_else(|_| Err("internal error".into()));
            PEER.set(-1);
            reply
        }) else {
            return;
        };
        c.set_deadline(cfg.frame);
        if reply_value(c, &reply).is_err() {
            return;
        }
    }
}

fn serve_local_conn(c: &Conn, cfg: Config, handler: &LocalHandler, turn: &Mutex<()>) {
    let mut rd = BufReader::new(c);
    let mut limit = cfg.frame;
    loop {
        c.set_deadline(limit);
        limit = cfg.idle;
        let frame = match next_frame(&mut rd) {
            Ok(Some(f)) => f,
            Ok(None) => return,
            Err(Some(e)) => return refuse(c, cfg, e),
            Err(None) => return,
        };
        let Some(reply) = in_turn(c, turn, || {
            PEER.set(c.s.as_raw_fd());
            let reply = catch_unwind(AssertUnwindSafe(|| handler(&frame))).unwrap_or_else(|_| r#"{"Err":"internal error"}"#.into());
            PEER.set(-1);
            reply
        }) else {
            return;
        };
        c.set_deadline(cfg.frame);
        if reply_frame(c, &reply).is_err() {
            return;
        }
    }
}

type PerConn = Arc<dyn Fn(&Conn, Config) + Send + Sync>;

struct Bound {
    listener: UnixListener,
    id: (u64, u64),
    path: PathBuf,
    // dropped last: while it is held no other instance may take the name
    _lock: Flock<File>,
}

impl Drop for Bound {
    /// Removes the socket file unless the path has been taken over by something else in the meantime. Runs before the
    /// lock is released, also when the serving thread could not be started.
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.id) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn bind_instance(name: &str) -> Result<Bound, String> {
    let path = PathBuf::from(name);
    prepare_parent(&path)?;
    let lock = lock_instance(&path)?;
    clear_stale(&path)?;
    let (listener, id) = bind_private(&path)?;
    Ok(Bound { listener, id, path, _lock: lock })
}

/// Accepts connections and serves each on its own thread (at most `MAX_CONNS` at a time; one more is told `busy` and
/// closed at once). Returns when `stop` is set and every connection thread has ended.
fn run(b: Bound, stop: Arc<AtomicBool>, cfg: Config, peer_ok: PeerOk, per_conn: PerConn) {
    let _ = b.listener.set_nonblocking(true);
    let active = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        while !stop.load(Ordering::SeqCst) {
            match b.listener.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    if !peer_ok(&s) {
                        continue;
                    }
                    if active.load(Ordering::SeqCst) >= MAX_CONNS {
                        let _ = s.set_write_timeout(Some(Duration::from_millis(50)));
                        let _ = (&s).write_all(b"{\"Err\":\"busy\"}\n");
                        continue;
                    }
                    active.fetch_add(1, Ordering::SeqCst);
                    let (active, per_conn, stop) = (&active, &per_conn, &stop);
                    let spawned = std::thread::Builder::new().name("control-conn".into()).spawn_scoped(sc, move || {
                        per_conn(&Conn::new(s, Some(stop.clone())), cfg);
                        active.fetch_sub(1, Ordering::SeqCst);
                    });
                    if spawned.is_err() {
                        active.fetch_sub(1, Ordering::SeqCst); // the stream went down with the closure
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(ACCEPT_POLL),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    drop(b); // unlinks the socket file
}

pub struct Server {
    closing: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    stop_timeout: Duration,
}

impl Server {
    /// Set as soon as shutdown begins; handlers that wait must poll it.
    pub fn closing(&self) -> Arc<AtomicBool> {
        self.closing.clone()
    }

    pub fn stop(mut self) -> Result<(), String> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), String> {
        self.closing.store(true, Ordering::SeqCst);
        let Some(t) = self.thread.take() else { return Ok(()) };
        let end = Instant::now() + self.stop_timeout;
        while !self.done.load(Ordering::SeqCst) {
            if Instant::now() >= end {
                return Err("handler still running".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = t.join();
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn serve_core(name: &str, cfg: Config, closing: Arc<AtomicBool>, peer_ok: PeerOk, thread: &str, per_conn: PerConn) -> Result<Server, String> {
    let bound = bind_instance(name)?;
    let done = Arc::new(AtomicBool::new(false));
    let (s, d) = (closing.clone(), done.clone());
    let t = std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            run(bound, s, cfg, peer_ok, per_conn);
            d.store(true, Ordering::SeqCst);
        })
        .map_err(|e| e.to_string())?;
    Ok(Server { closing, done, thread: Some(t), stop_timeout: cfg.stop_timeout })
}

pub fn serve(name: &str, token: Arc<Mutex<String>>, handler: Handler) -> Result<Server, String> {
    serve_with(name, token, handler, Config::default(), Arc::new(AtomicBool::new(false)))
}

/// `closing` is shared with the caller so a handler built before `serve_with` can poll it.
pub fn serve_with(name: &str, token: Arc<Mutex<String>>, handler: Handler, cfg: Config, closing: Arc<AtomicBool>) -> Result<Server, String> {
    serve_checked(name, token, handler, cfg, closing, peer_is_me)
}

fn serve_checked(name: &str, token: Arc<Mutex<String>>, handler: Handler, cfg: Config, closing: Arc<AtomicBool>, peer_ok: PeerOk) -> Result<Server, String> {
    serve_core(name, cfg, closing, peer_ok, "mcp-socket", {
        let turn = Mutex::new(());
        Arc::new(move |c, cfg| serve_token_conn(c, cfg, &token, &handler, &turn))
    })
}

/// The command socket: same directory, mode, peer and frame rules, no token (there is no agent; the peer uid is the credential).
pub fn serve_local(name: &str, handler: LocalHandler, cfg: Config, closing: Arc<AtomicBool>) -> Result<Server, String> {
    serve_core(name, cfg, closing, peer_is_me, "ui-socket", {
        let turn = Mutex::new(());
        Arc::new(move |c, cfg| serve_local_conn(c, cfg, &handler, &turn))
    })
}

/// Connects within `deadline`. A blocking `connect` on a socket whose accept queue is full never returns, so the
/// socket is non-blocking: a full queue answers `EAGAIN` and is retried until the deadline.
fn connect(name: &str, deadline: Instant, cancel: Option<&AtomicBool>) -> Result<UnixStream, String> {
    use nix::errno::Errno;
    use nix::sys::socket::{connect, socket, AddressFamily, SockFlag, SockType, UnixAddr};
    let addr = UnixAddr::new(name).map_err(|e| e.to_string())?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = SockFlag::SOCK_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = SockFlag::empty();
    let fd = socket(AddressFamily::Unix, SockType::Stream, flags, None).map_err(|e| e.to_string())?;
    let s = UnixStream::from(fd);
    s.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        match connect(s.as_raw_fd(), &addr) {
            Ok(()) => break,
            Err(Errno::EINTR) => {}
            Err(Errno::ENOENT | Errno::ECONNREFUSED) => return Err(NOT_RUNNING.to_string()),
            Err(Errno::EAGAIN | Errno::EINPROGRESS) => {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Err("cancelled".to_string());
                }
                if Instant::now() >= deadline {
                    return Err("timed out connecting to the recorder".to_string());
                }
                std::thread::sleep(ACCEPT_POLL);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    s.set_nonblocking(false).map_err(|e| e.to_string())?;
    Ok(s)
}

/// Opens the socket and checks that the process serving it runs as us BEFORE anything is written.
fn open_verified(name: &str, verify: &dyn Fn(&UnixStream) -> bool, cancel: Option<Arc<AtomicBool>>, deadline: Instant) -> Result<Conn, String> {
    let s = connect(name, deadline, cancel.as_deref())?;
    if !verify(&s) {
        return Err("socket not owned by this user".into());
    }
    let c = Conn::new(s, cancel);
    c.deadline.set(Some(deadline));
    Ok(c)
}

pub fn call(name: &str, token: &str, req: &Request, timeout: Duration) -> Result<Reply, String> {
    call_checked(name, token, req, timeout, &peer_is_me, None)
}

/// Like `call`, but setting `cancel` ends the wait within ~50 ms: the socket is closed, so the server sees a client
/// that left (and a consent answered later does nothing). Err contains "cancelled".
pub fn call_cancellable(name: &str, token: &str, req: &Request, timeout: Duration, cancel: Arc<AtomicBool>) -> Result<Reply, String> {
    call_checked(name, token, req, timeout, &peer_is_me, Some(cancel))
}

fn exchange(c: &Conn, json: &str, cancel: &Option<Arc<AtomicBool>>) -> Result<Option<String>, String> {
    let cancelled = || cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
    if cancelled() {
        return Err("cancelled".into());
    }
    write_frame(&mut &*c, json).map_err(|e| if cancelled() { "cancelled".to_string() } else { e.to_string() })?;
    read_frame(&mut BufReader::new(c)).map_err(|e| if cancelled() { "cancelled".to_string() } else { e })
}

fn call_checked(name: &str, token: &str, req: &Request, timeout: Duration, verify: &dyn Fn(&UnixStream) -> bool, cancel: Option<Arc<AtomicBool>>) -> Result<Reply, String> {
    let c = open_verified(name, verify, cancel.clone(), Instant::now() + timeout)?;
    let env = Envelope { token: token.to_string(), request: req.clone() };
    match exchange(&c, &serde_json::to_string(&env).map_err(|e| e.to_string())?, &cancel)? {
        Some(f) => serde_json::from_str(&f).map_err(|_| "bad reply".to_string()),
        None => Err("recorder closed the connection".into()),
    }
}

/// One request frame to a command socket, one reply frame back (text as is).
pub fn call_local(name: &str, req: &str, timeout: Duration) -> Result<String, String> {
    let c = open_verified(name, &peer_is_me, None, Instant::now() + timeout)?;
    exchange(&c, req, &None)?.ok_or_else(|| "recorder closed the connection".to_string())
}

const _: () = assert!(MAX_FRAME == 64 * 1024);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Response, Status};
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    static N: AtomicUsize = AtomicUsize::new(0);

    fn euid() -> u32 {
        nix::unistd::geteuid().as_raw()
    }
    /// A fresh 0700 directory we own (the stand-in for `$XDG_RUNTIME_DIR/recorder-rs`).
    fn tdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rs-unix-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }
    fn mode(p: &std::path::Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }
    fn sock(tag: &str) -> (PathBuf, String) {
        let d = tdir(tag);
        let n = d.join("c.sock").to_string_lossy().into_owned();
        (d, n)
    }
    fn cfg() -> Config {
        Config { frame: Duration::from_millis(400), idle: Duration::from_millis(400), stop_timeout: Duration::from_secs(2) }
    }
    fn cl() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    fn status() -> Reply {
        Ok(Response::Status(Status { gui_running: true, recording: false, elapsed_s: 0, engine: "t".into(), output_name: None, started_by_agent: false, game: None, recording_game: false, busy: false }))
    }
    fn counting(n: Arc<AtomicUsize>) -> Handler {
        Arc::new(move |_| {
            n.fetch_add(1, Ordering::SeqCst);
            status()
        })
    }
    fn start(name: &str) -> (Server, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        (serve_with(name, Arc::new(Mutex::new(TOKEN.into())), counting(n.clone()), cfg(), cl()).unwrap(), n)
    }
    fn env_of(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }
    fn exchange(name: &str, bytes: &[u8]) -> String {
        let mut s = UnixStream::connect(name).unwrap();
        let _ = s.write_all(bytes);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn runtime_dir_unset_refuses_to_start() {
        let e = socket_in(Os::Linux, &env_of(vec![("HOME", "/home/x".into()), ("TMPDIR", "/tmp".into())]), Sock::Control).unwrap_err();
        assert!(e.contains("XDG_RUNTIME_DIR"), "{e}");
        assert!(!e.contains("/tmp"), "never a /tmp fallback: {e}");
        let e = socket_in(Os::Linux, &env_of(vec![("XDG_RUNTIME_DIR", "relative/dir".into())]), Sock::Control).unwrap_err();
        assert!(e.contains("XDG_RUNTIME_DIR"), "{e}");
    }

    #[test]
    fn runtime_dir_0755_refused() {
        let root = tdir("rt0755");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = socket_in(Os::Linux, &env_of(vec![("XDG_RUNTIME_DIR", root.to_string_lossy().into_owned())]), Sock::Control).unwrap_err();
        assert!(e.contains("XDG_RUNTIME_DIR") && e.contains("0700"), "{e}");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let ok = socket_in(Os::Linux, &env_of(vec![("XDG_RUNTIME_DIR", root.to_string_lossy().into_owned())]), Sock::Control).unwrap();
        assert_eq!(ok, root.join("recorder-rs").join("control.sock"));
        // an existing app dir that is group-readable is refused as well
        std::fs::DirBuilder::new().mode(0o700).create(root.join("recorder-rs")).unwrap();
        std::fs::set_permissions(root.join("recorder-rs"), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(socket_in(Os::Linux, &env_of(vec![("XDG_RUNTIME_DIR", root.to_string_lossy().into_owned())]), Sock::Control).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn tmpdir_env(root: &std::path::Path) -> impl Fn(&str) -> Option<String> {
        env_of(vec![("TMPDIR", root.to_string_lossy().into_owned()), ("HOME", "/Users/x".into())])
    }

    #[test]
    fn macos_uses_tmpdir_rs_with_short_names_and_linux_names_stay() {
        let root = tdir("mac-ok");
        let e = tmpdir_env(&root);
        assert_eq!(socket_in(Os::Macos, &e, Sock::Control).unwrap(), root.join("rs").join("c.sock"));
        assert_eq!(socket_in(Os::Macos, &e, Sock::Ui).unwrap(), root.join("rs").join("u.sock"));
        let x = env_of(vec![("XDG_RUNTIME_DIR", root.to_string_lossy().into_owned())]);
        assert_eq!(socket_in(Os::Linux, &x, Sock::Control).unwrap(), root.join("recorder-rs").join("control.sock"));
        assert_eq!(socket_in(Os::Linux, &x, Sock::Ui).unwrap(), root.join("recorder-rs").join("ui.sock"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn macos_without_a_private_tmpdir_refuses_and_never_uses_tmp() {
        for pairs in [vec![("HOME", "/Users/x".to_string())], vec![("TMPDIR", "relative/T".into())], vec![("TMPDIR", String::new())]] {
            let pairs: Vec<(&'static str, String)> = pairs.into_iter().collect();
            let e = socket_in(Os::Macos, &env_of(pairs), Sock::Control).unwrap_err();
            assert!(e.contains("TMPDIR") && !e.contains("XDG_RUNTIME_DIR"), "{e}");
        }
        // a shared /tmp is not 0700 and ours, so it is refused even when TMPDIR points at it
        if let Ok(m) = std::fs::symlink_metadata("/tmp") {
            if !runtime_dir_is_safe(&m, euid()) {
                let e = socket_in(Os::Macos, &env_of(vec![("TMPDIR", "/tmp".into())]), Sock::Control).unwrap_err();
                assert!(e.contains("TMPDIR") && e.contains("0700"), "{e}");
            }
        }
    }

    #[test]
    fn macos_tmpdir_0755_and_group_readable_app_dir_refused() {
        let root = tdir("mac-0755");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = socket_in(Os::Macos, &tmpdir_env(&root), Sock::Control).unwrap_err();
        assert!(e.contains("TMPDIR") && e.contains("0700"), "{e}");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(root.join("rs")).unwrap();
        std::fs::set_permissions(root.join("rs"), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(socket_in(Os::Macos, &tmpdir_env(&root), Sock::Control).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn macos_app_dir_symlink_refused() {
        let root = tdir("mac-link");
        let elsewhere = tdir("mac-link-target");
        std::os::unix::fs::symlink(&elsewhere, root.join("rs")).unwrap();
        let e = socket_in(Os::Macos, &tmpdir_env(&root), Sock::Control).unwrap_err();
        assert!(e.contains("0700"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    #[test]
    fn socket_path_length_limits_are_per_os() {
        let of = |n: usize| PathBuf::from(format!("/{}", "a".repeat(n - 1)));
        assert_eq!(sun_path_capacity(Os::Macos), 104);
        assert_eq!(sun_path_capacity(Os::Linux), 108);
        assert!(check_socket_len(Os::Macos, &of(103)).is_ok());
        assert!(check_socket_len(Os::Macos, &of(104)).is_err(), "104 bytes + NUL does not fit");
        assert!(check_socket_len(Os::Linux, &of(104)).is_ok());
        assert!(check_socket_len(Os::Linux, &of(107)).is_ok());
        assert!(check_socket_len(Os::Linux, &of(108)).is_err());
    }

    #[test]
    fn macos_like_prefixes_fit_with_short_names_but_not_with_long_ones() {
        let tmp = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T";
        let short = PathBuf::from(tmp).join("rs").join("c.sock");
        assert!(check_socket_len(Os::Macos, &short).is_ok(), "{} bytes", short.as_os_str().len());
        // a longer, still plausible prefix (a per-user TMPDIR under a long home): only the short names fit
        let tmp = format!("/private/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/{}/T", "x".repeat(24));
        let short = PathBuf::from(&tmp).join("rs").join("c.sock");
        let long = PathBuf::from(&tmp).join("recorder-rs").join("control.sock");
        assert!(check_socket_len(Os::Macos, &short).is_ok(), "{} bytes", short.as_os_str().len());
        let e = check_socket_len(Os::Macos, &long).unwrap_err();
        assert!(e.contains("TMPDIR") && e.contains("103") && e.contains(&long.as_os_str().len().to_string()), "{e}");
    }

    #[test]
    fn macos_too_long_tmpdir_is_refused_with_the_length_and_the_fix() {
        let mut root = tdir("mac-long");
        let base = root.clone();
        while root.as_os_str().len() < 100 {
            root = root.join("d".repeat(20));
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let e = socket_in(Os::Macos, &tmpdir_env(&root), Sock::Control).unwrap_err();
        assert!(e.contains("at most 103") && e.contains("TMPDIR"), "{e}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn runtime_dir_foreign_owner_refused() {
        let d = tdir("foreign");
        let m = std::fs::symlink_metadata(&d).unwrap();
        assert!(runtime_dir_is_safe(&m, euid()));
        assert!(!runtime_dir_is_safe(&m, euid() + 1), "owned by someone else");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!runtime_dir_is_safe(&std::fs::symlink_metadata(&d).unwrap(), euid()), "0755");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o710)).unwrap();
        assert!(!runtime_dir_is_safe(&std::fs::symlink_metadata(&d).unwrap(), euid()), "group bit");
        let f = d.join("f");
        std::fs::write(&f, b"x").unwrap();
        assert!(!runtime_dir_is_safe(&std::fs::symlink_metadata(&f).unwrap(), euid()), "a file is not a directory");
        let l = d.join("l");
        std::os::unix::fs::symlink(&d, &l).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!runtime_dir_is_safe(&std::fs::symlink_metadata(&l).unwrap(), euid()), "a symlink is not trusted");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn serve_refuses_an_unsafe_parent_and_creates_a_missing_one_0700() {
        let d = tdir("parent");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = serve(&d.join("c.sock").to_string_lossy(), Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).err().unwrap();
        assert!(e.contains("0700"), "{e}");
        assert!(!d.join("c.sock").exists());
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sub = d.join("recorder-rs");
        let s = serve(&sub.join("c.sock").to_string_lossy(), Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).unwrap();
        assert_eq!(mode(&sub), 0o700);
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn socket_is_0600_after_bind() {
        let (d, n) = sock("mode");
        let (s, _) = start(&n);
        let m = std::fs::symlink_metadata(&n).unwrap();
        assert!(m.file_type().is_socket());
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        assert_eq!(m.uid(), euid());
        s.stop().unwrap();
        // the listener that `bind_private` hands back is the 0600 socket it verified, usable right away
        let (l, id) = bind_private(&d.join("raw.sock")).unwrap();
        assert_eq!(mode(&d.join("raw.sock")) & 0o777, 0o600);
        let m = std::fs::symlink_metadata(d.join("raw.sock")).unwrap();
        assert_eq!((m.dev(), m.ino()), id);
        assert!(UnixStream::connect(d.join("raw.sock")).is_ok());
        drop(l);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bind_does_not_depend_on_the_process_umask() {
        // The mask is process-global: the socket is bound under whatever it is and fixed with chmod afterwards, in a
        // parent that is 0700 (so nobody else can reach it in between). A bind that needed a tightened mask would
        // give the wrong mode here; one that loosens it must still end at 0600.
        let d = tdir("nomask");
        let raw = d.join("raw.sock");
        let (l, _) = bind_private(&raw).unwrap();
        assert_eq!(mode(&raw) & 0o777, 0o600);
        drop(l);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// S1 regression: serving used to tighten the process-wide umask around `bind`, so anything another thread created
    /// at that instant (a directory, a file, an ffmpeg child's output) came out 0600/0700-masked and unusable.
    #[test]
    fn binds_never_change_what_other_threads_create() {
        let d = tdir("s1");
        let other = tdir("s1-other");
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, od) = (stop.clone(), other.clone());
        let t = std::thread::spawn(move || {
            let (mut bad, mut n) = (0u32, 0u32);
            while !s2.load(Ordering::SeqCst) {
                let p = od.join(format!("d{n}"));
                std::fs::create_dir(&p).unwrap(); // 0777 & !umask
                let f = od.join(format!("f{n}"));
                std::fs::write(&f, b"x").unwrap(); // 0666 & !umask
                // the test process runs with a normal umask (022 or 002): owner x on dirs, group/other read on files
                if mode(&p) & 0o100 == 0 || mode(&f) & 0o044 == 0 {
                    bad += 1;
                }
                n += 1;
            }
            (n, bad)
        });
        let name = d.join("u.sock").to_string_lossy().into_owned();
        for _ in 0..400 {
            let s = serve_local(&name, Arc::new(|_| "{}".into()), cfg(), cl()).unwrap();
            s.stop().unwrap();
        }
        stop.store(true, Ordering::SeqCst);
        let (n, bad) = t.join().unwrap();
        assert!(n > 0);
        assert_eq!(bad, 0, "{bad} of {n} entries created while binding came out with a restricted mode");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn stale_socket_is_removed_only_when_refused() {
        let (d, n) = sock("stale");
        drop(UnixListener::bind(&n).unwrap()); // the file stays, nobody listens: ECONNREFUSED
        assert!(std::fs::symlink_metadata(&n).unwrap().file_type().is_socket());
        let (s, calls) = start(&n);
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(3)), Ok(status()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        s.stop().unwrap();
        // not a socket (a file somebody else put there): refused, left alone
        std::fs::write(&n, b"precious").unwrap();
        let e = serve(&n, Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).err().unwrap();
        assert!(e.contains("not a socket"), "{e}");
        assert_eq!(std::fs::read(&n).unwrap(), b"precious");
        // a symlink at the path is never followed or removed
        std::fs::remove_file(&n).unwrap();
        let target = d.join("target");
        std::fs::write(&target, b"t").unwrap();
        std::os::unix::fs::symlink(&target, &n).unwrap();
        assert!(serve(&n, Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).is_err());
        assert!(std::fs::symlink_metadata(&n).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"t");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn live_socket_of_another_instance_is_not_stolen() {
        let (d, n) = sock("live");
        // a live listener that does not hold our lock file (an older build, another program): connect succeeds, so we refuse
        let live = UnixListener::bind(&n).unwrap();
        let ino = std::fs::symlink_metadata(&n).unwrap().ino();
        let e = serve(&n, Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).err().unwrap();
        assert!(e.contains("already"), "{e}");
        assert_eq!(std::fs::symlink_metadata(&n).unwrap().ino(), ino, "the live socket file was replaced");
        assert!(UnixStream::connect(&n).is_ok());
        drop(live);
        // and two of our own instances: the second refuses politely, the first keeps working
        std::fs::remove_file(&n).unwrap();
        let (s, _) = start(&n);
        let e = serve(&n, Arc::new(Mutex::new(TOKEN.into())), Arc::new(|_| status())).err().unwrap();
        assert!(e.contains("already"), "{e}");
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(3)), Ok(status()));
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stop_removes_its_socket_but_never_a_successors() {
        let (d, n) = sock("stop");
        let (s, _) = start(&n);
        s.stop().unwrap();
        assert!(!std::path::Path::new(&n).exists(), "stop leaves the socket file behind");
        let (s, _) = start(&n); // the name is free again
        std::fs::remove_file(&n).unwrap();
        let other = UnixListener::bind(&n).unwrap(); // somebody else owns the path now
        let ino = std::fs::symlink_metadata(&n).unwrap().ino();
        s.stop().unwrap();
        assert_eq!(std::fs::symlink_metadata(&n).unwrap().ino(), ino, "stop removed a socket that is not ours");
        drop(other);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn peer_uid_mismatch_refused() {
        assert!(peer_uid_matches(1000, 1000));
        assert!(!peer_uid_matches(1001, 1000));
        assert!(!peer_uid_matches(0, 1000), "root is not us either");
        // the server end: a peer that fails the check gets no handler call, even with the right token
        let (d, n) = sock("peer");
        let calls = Arc::new(AtomicUsize::new(0));
        let s = serve_checked(&n, Arc::new(Mutex::new(TOKEN.into())), counting(calls.clone()), cfg(), cl(), |_| false).unwrap();
        let r = exchange(&n, format!("{{\"token\":\"{TOKEN}\",\"request\":{{\"op\":\"status\"}}}}\n").as_bytes());
        assert!(!r.contains("gui_running"), "{r}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        s.stop().unwrap();
        // and the real check admits a peer of our own uid
        let (s, calls) = start(&n);
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(3)), Ok(status()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn token_is_never_sent_when_the_server_fails_verification() {
        let (d, n) = sock("noverify");
        let (s, calls) = start(&n);
        let e = call_checked(&n, TOKEN, &Request::Status, Duration::from_secs(2), &|_| false, None).unwrap_err();
        assert_eq!(e, "socket not owned by this user");
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn call_without_server_says_not_running_also_for_a_stale_file() {
        let (d, n) = sock("norun");
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(1)), Err(crate::control::NOT_RUNNING.to_string()));
        drop(UnixListener::bind(&n).unwrap());
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(1)), Err(crate::control::NOT_RUNNING.to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn token_required_for_mcp_socket_but_not_ui_socket() {
        let (d, n) = sock("tok");
        let (s, calls) = start(&n);
        assert_eq!(call(&n, &"f".repeat(64), &Request::Status, Duration::from_secs(2)), Ok(Err("bad token".to_string())));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        s.stop().unwrap();
        let u = d.join("ui.sock").to_string_lossy().into_owned();
        let s = serve_local(&u, Arc::new(|req| format!("{{\"echo\":{req}}}")), cfg(), cl()).unwrap();
        assert_eq!(call_local(&u, "{\"cmd\":\"toggle\"}", Duration::from_secs(2)).unwrap(), "{\"echo\":{\"cmd\":\"toggle\"}}");
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn frame_over_64k_is_rejected() {
        let (d, n) = sock("big");
        let (s, calls) = start(&n);
        assert_eq!(exchange(&n, &vec![b'x'; 70 * 1024]), "{\"Err\":\"frame too large\"}\n");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(2)), Ok(status()));
        s.stop().unwrap();
        // the local socket has the same cap
        let u = d.join("ui.sock").to_string_lossy().into_owned();
        let s = serve_local(&u, Arc::new(|_| "ok".into()), cfg(), cl()).unwrap();
        assert_eq!(exchange(&u, &vec![b'x'; 70 * 1024]), "{\"Err\":\"frame too large\"}\n");
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn idle_connection_is_closed() {
        let (d, n) = sock("idle");
        let (s, _) = start(&n);
        let mut c = UnixStream::connect(&n).unwrap();
        let t = Instant::now();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out);
        let waited = t.elapsed();
        assert!(waited >= Duration::from_millis(300) && waited < Duration::from_secs(2), "{waited:?}");
        assert_eq!(call(&n, TOKEN, &Request::Status, Duration::from_secs(2)), Ok(status()));
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    fn silent(name: &str, n: usize) -> Vec<UnixStream> {
        (0..n).map(|_| UnixStream::connect(name).unwrap()).collect()
    }

    /// S2: serving used to be one thread, so three connections that never send a byte starved everybody for 3 x frame.
    #[test]
    fn silent_connections_do_not_starve_a_cli_call() {
        let (d, n) = sock("starve");
        let s = serve_local(&n, Arc::new(|_| r#"{"Ok":"x"}"#.into()), Config::default(), cl()).unwrap();
        let _hold = silent(&n, 3);
        let t = Instant::now();
        assert_eq!(call_local(&n, "{\"cmd\":\"status\"}", Duration::from_millis(700)).unwrap(), r#"{"Ok":"x"}"#);
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
        s.stop().unwrap();
        assert_eq!(Config::default().frame, Duration::from_secs(1), "pre-auth first-frame deadline");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn connections_beyond_the_cap_are_refused_at_once() {
        let (d, n) = sock("cap");
        let s = serve_local(&n, Arc::new(|_| r#"{"Ok":"x"}"#.into()), Config { frame: Duration::from_secs(5), ..cfg() }, cl()).unwrap();
        let hold = silent(&n, MAX_CONNS);
        std::thread::sleep(Duration::from_millis(150)); // let the server pick them up
        let mut extra = UnixStream::connect(&n).unwrap();
        extra.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let t = Instant::now();
        let mut out = Vec::new();
        let _ = extra.read_to_end(&mut out);
        assert_eq!(String::from_utf8_lossy(&out), "{\"Err\":\"busy\"}\n");
        assert!(t.elapsed() < Duration::from_millis(400), "{:?}", t.elapsed());
        drop(hold);
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn handlers_still_run_one_at_a_time() {
        let (d, n) = sock("serial");
        let (now, max) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (n2, m2) = (now.clone(), max.clone());
        let h: LocalHandler = Arc::new(move |_| {
            let c = n2.fetch_add(1, Ordering::SeqCst) + 1;
            m2.fetch_max(c, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(150));
            n2.fetch_sub(1, Ordering::SeqCst);
            r#"{"Ok":"x"}"#.into()
        });
        let s = serve_local(&n, h, Config { idle: Duration::from_secs(5), frame: Duration::from_secs(5), ..cfg() }, cl()).unwrap();
        let ts: Vec<_> = (0..3)
            .map(|_| {
                let n = n.clone();
                std::thread::spawn(move || call_local(&n, "{\"cmd\":\"status\"}", Duration::from_secs(5)))
            })
            .collect();
        for t in ts {
            assert_eq!(t.join().unwrap().unwrap(), r#"{"Ok":"x"}"#);
        }
        assert_eq!(max.load(Ordering::SeqCst), 1, "the consent flow assumes one handler at a time");
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// N3: a timeout or a shutdown is a close, not a bogus `{"Err":"bad request"}`.
    #[test]
    fn timeout_and_shutdown_close_without_a_reply() {
        let (d, n) = sock("close");
        let (s, _) = start(&n);
        let mut c = UnixStream::connect(&n).unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out);
        assert_eq!(String::from_utf8_lossy(&out), "", "a silent client timed out and got a reply");
        let mut c = UnixStream::connect(&n).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        s.stop().unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out);
        assert_eq!(String::from_utf8_lossy(&out), "", "shutdown sent a reply to an idle connection");
        // a real malformed frame still gets its refusal
        let (s, _) = start(&n);
        assert_eq!(exchange(&n, b"not json\n"), "{\"Err\":\"bad request\"}\n");
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// N4: a `Bound` dropped before its thread runs (spawn failed) must not leave the socket file behind.
    #[test]
    fn dropping_a_bound_instance_removes_its_socket() {
        let (d, n) = sock("bound");
        let b = bind_instance(&n).unwrap();
        assert!(std::path::Path::new(&n).exists());
        drop(b);
        assert!(!std::path::Path::new(&n).exists(), "an unserved socket file was left behind");
        let (s, _) = start(&n); // and the name is usable again
        s.stop().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A close-on-exec unix stream socket (macOS has no `SOCK_CLOEXEC`: set `FD_CLOEXEC` after creating it).
    fn cloexec_socket() -> std::os::fd::OwnedFd {
        use nix::sys::socket::{socket, AddressFamily, SockFlag, SockType};
        #[cfg(any(target_os = "linux", target_os = "android"))]
        return socket(AddressFamily::Unix, SockType::Stream, SockFlag::SOCK_CLOEXEC, None).unwrap();
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let fd = socket(AddressFamily::Unix, SockType::Stream, SockFlag::empty(), None).unwrap();
            nix::fcntl::fcntl(&fd, nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC)).unwrap();
            fd
        }
    }

    /// A listener with backlog 1 that never accepts, with its queue filled by non-blocking connects.
    fn jammed(tag: &str) -> (PathBuf, String, Vec<UnixStream>, std::os::fd::OwnedFd) {
        use nix::sys::socket::{bind, listen, Backlog, UnixAddr};
        let (d, name) = sock(tag);
        let fd = cloexec_socket();
        bind(fd.as_raw_fd(), &UnixAddr::new(name.as_str()).unwrap()).unwrap();
        listen(&fd, Backlog::new(1).unwrap()).unwrap();
        let mut held = Vec::new();
        for _ in 0..16 {
            let st = UnixStream::from(cloexec_socket());
            st.set_nonblocking(true).unwrap();
            match nix::sys::socket::connect(st.as_raw_fd(), &UnixAddr::new(name.as_str()).unwrap()) {
                Ok(()) => held.push(st),
                Err(nix::errno::Errno::EAGAIN) => return (d, name, held, fd),
                // macOS refuses a connect to a full backlog (ECONNREFUSED) instead of EAGAIN
                #[cfg(target_os = "macos")]
                Err(nix::errno::Errno::ECONNREFUSED) => return (d, name, held, fd),
                Err(e) => panic!("{e}"),
            }
        }
        panic!("backlog never filled");
    }

    #[test]
    fn connect_to_a_full_backlog_times_out_instead_of_hanging() {
        let (d, name, _held, _l) = jammed("full");
        let (tx, rx) = std::sync::mpsc::channel();
        let n = name.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let r = call_local(&n, "{}", Duration::from_millis(300));
            tx.send((r, t.elapsed())).ok();
        });
        let (r, took) = rx.recv_timeout(Duration::from_secs(5)).expect("call_local hung on a full backlog");
        assert!(r.is_err(), "{r:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    // macOS reports a full backlog as ECONNREFUSED, which connect() maps to NOT_RUNNING at once: no polling to cancel there
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_cancelled_call_stops_polling_a_full_backlog() {
        let (d, name, _held, _l) = jammed("cancel");
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.store(true, Ordering::SeqCst);
        });
        let t = Instant::now();
        let r = call_cancellable(&name, "t", &Request::Status, Duration::from_secs(10), cancel);
        assert!(r.unwrap_err().contains("cancel"));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn connect_to_a_missing_socket_is_not_running_at_once() {
        let (d, name) = sock("none");
        let t = Instant::now();
        assert_eq!(call_local(&name, "{}", Duration::from_secs(5)).unwrap_err(), NOT_RUNNING);
        assert!(t.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&d);
    }
}
