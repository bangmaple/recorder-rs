//! Per-user named pipe: server (one serving thread) and client. Overlapped I/O with polled waits so every
//! read/write has a deadline and `stop` interrupts anything pending.
//!
//! Shutdown contract: `stop`/`Drop` set the `closing` flag FIRST, then wait up to `Config::stop_timeout` for the
//! serving thread. A handler that waits on anything (the UI thread, a consent dialog) must poll `closing` in a
//! loop of short waits and return an error once it is set. A handler that ignores it is detached after the
//! timeout (`stop` returns `Err("handler still running")`) instead of hanging the caller forever.
//!
//! Client: `call` opens the pipe with identification-level QoS (the server cannot impersonate us) and checks
//! the serving process runs as the current user BEFORE the token is written.

use crate::control::wire::{read_frame, token_eq, write_frame, Envelope};
use crate::control::{Reply, Request, NOT_RUNNING};
use std::cell::Cell;
use std::io::{self, BufReader, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Owned, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
    HLOCAL,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_OUTBOUND, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PeekNamedPipe, WaitNamedPipeW, NAMED_PIPE_MODE, PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION};

/// Server-side deadlines: `frame` bounds the first frame of a connection, `idle` every later one.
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

const POLL_MS: u32 = 50;

fn token_sid(proc: HANDLE) -> Result<String, String> {
    unsafe {
        let mut tok = Owned::new(HANDLE::default());
        OpenProcessToken(proc, TOKEN_QUERY, &mut *tok).map_err(|e| e.to_string())?;
        let mut len = 0u32;
        let _ = GetTokenInformation(*tok, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(*tok, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len).map_err(|e| e.to_string())?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).map_err(|e| e.to_string())?;
        let out = s.to_string().map_err(|e| e.to_string());
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        out
    }
}

pub fn current_sid() -> Result<String, String> {
    token_sid(unsafe { GetCurrentProcess() })
}

/// True when the process serving `h` runs as the current user. Never compares the pipe's owner (elevated
/// admin objects are owned by Administrators).
fn server_is_current_user(h: HANDLE) -> bool {
    let mut pid = 0u32;
    if unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.is_err() {
        return false;
    }
    let Ok(p) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
    let p = unsafe { Owned::new(p) };
    matches!((token_sid(*p), current_sid()), (Ok(a), Ok(b)) if a == b)
}

/// Client open flags: overlapped, and identification-only impersonation so the server cannot act as us.
pub fn qos_flags() -> u32 {
    (FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION).0
}

pub fn sddl_for(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})")
}

pub fn pipe_name() -> Result<String, String> {
    Ok(super::windows_pipe_name(crate::platform::paths::app_name(), &current_sid()?))
}

/// Raw (open mode, pipe mode) bits for `CreateNamedPipeW`; only the first instance is exclusive.
pub fn pipe_flags(first: bool) -> (u32, u32) {
    let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    (open.0, (PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS).0)
}

struct SendHandle(Owned<HANDLE>);
// SAFETY: a kernel handle is usable from any thread.
unsafe impl Send for SendHandle {}
impl SendHandle {
    fn into_inner(self) -> Owned<HANDLE> {
        self.0
    }
}

struct Sd(PSECURITY_DESCRIPTOR);
// SAFETY: the descriptor is immutable after creation and only freed in Drop.
unsafe impl Send for Sd {}
impl Sd {
    fn for_current_user() -> Result<Sd, String> {
        Sd::parse(&sddl_for(&current_sid()?))
    }

    fn parse(sddl: &str) -> Result<Sd, String> {
        let mut p = PSECURITY_DESCRIPTOR::default();
        let w = HSTRING::from(sddl);
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&w, SDDL_REVISION_1, &mut p, None) }.map_err(|e| e.to_string())?;
        Ok(Sd(p))
    }
}
impl Drop for Sd {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

/// Creates `path` (must not exist) with a protected DACL that grants only the current user: no inherited ACEs,
/// so no other account (Users, Everyone) can read it even where the folder allows it.
pub(in crate::control) fn create_private_file(path: &std::path::Path) -> Result<std::fs::File, String> {
    use std::os::windows::io::{FromRawHandle, RawHandle};
    let sd = Sd::for_current_user()?;
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
    let w = HSTRING::from(path.as_os_str());
    // `sa` and the descriptor outlive this call, which is the only place they are read.
    let h = unsafe { CreateFileW(&w, FILE_GENERIC_WRITE.0, FILE_SHARE_NONE, Some(&sa), CREATE_NEW, FILE_ATTRIBUTE_NORMAL, None) }.map_err(|e| e.to_string())?;
    // SAFETY: `h` is a fresh, owned file handle; `File` closes it.
    Ok(unsafe { std::fs::File::from_raw_handle(h.0 as RawHandle) })
}

fn create_instance(name: &HSTRING, sd: &Sd, first: bool) -> windows::core::Result<Owned<HANDLE>> {
    let (open, mode) = pipe_flags(first);
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
    // `sa` and the descriptor outlive this call, which is the only place they are read.
    let h = unsafe { CreateNamedPipeW(name, FILE_FLAGS_AND_ATTRIBUTES(open), NAMED_PIPE_MODE(mode), 2, 64 * 1024, 64 * 1024, 0, Some(&sa)) };
    if h.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(unsafe { Owned::new(h) })
}

/// A one-instance, write-only byte pipe for feeding a child process, open to the current user only (the default DACL
/// would let others read). It starts non-blocking so that waiting for the reader can be given up.
pub(crate) fn create_feed_pipe(name: &str) -> Result<std::os::windows::io::OwnedHandle, String> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let sd = Sd::parse(&super::feed_pipe_sddl(&current_sid()?))?;
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
    let open = PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE;
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // `sa` and the descriptor outlive this call, which is the only place they are read.
    let h = unsafe { CreateNamedPipeW(&HSTRING::from(name), open, mode, 1, 1 << 20, 0, 0, Some(&sa)) };
    if h.is_invalid() {
        return Err(windows::core::Error::from_thread().to_string());
    }
    // SAFETY: `h` is a fresh, owned pipe handle
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as _) })
}

/// Overlapped byte stream over a pipe handle it does not own. `deadline` (None = unbounded) and `stop` end any wait.
struct Io {
    h: HANDLE,
    ev: Owned<HANDLE>,
    deadline: Cell<Option<Instant>>,
    stop: Option<Arc<AtomicBool>>,
}

impl Io {
    fn new(h: HANDLE, stop: Option<Arc<AtomicBool>>) -> io::Result<Io> {
        let ev = unsafe { CreateEventW(None, true, false, None) }.map_err(io::Error::from)?;
        Ok(Io { h, ev: unsafe { Owned::new(ev) }, deadline: Cell::new(None), stop })
    }

    fn ov(&self) -> OVERLAPPED {
        OVERLAPPED { hEvent: *self.ev, ..Default::default() }
    }

    fn finish(&self, r: windows::core::Result<()>, ov: &mut OVERLAPPED) -> io::Result<u32> {
        if let Err(e) = r {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(e.into());
            }
            loop {
                let stopped = self.stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst));
                let left = self.deadline.get().map(|d| d.saturating_duration_since(Instant::now()));
                if stopped || left == Some(Duration::ZERO) {
                    let mut n = 0;
                    unsafe {
                        let _ = CancelIoEx(self.h, Some(ov));
                        let _ = GetOverlappedResult(self.h, ov, &mut n, true);
                    }
                    return Err(io::Error::new(io::ErrorKind::TimedOut, if stopped { "stopped" } else { "timed out" }));
                }
                let ms = left.map_or(POLL_MS, |l| (l.as_millis() as u32).clamp(1, POLL_MS));
                if unsafe { WaitForSingleObject(*self.ev, ms) }.0 == 0 {
                    break;
                }
            }
        }
        let mut n = 0;
        unsafe { GetOverlappedResult(self.h, ov, &mut n, false) }.map_err(io::Error::from)?;
        Ok(n)
    }

    fn connect(&self) -> io::Result<()> {
        let mut ov = self.ov();
        match unsafe { ConnectNamedPipe(self.h, Some(&mut ov)) } {
            // NO_DATA: the client connected and closed before we got here; reads then see EOF and the instance is replaced.
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() || e.code() == ERROR_NO_DATA.to_hresult() => Ok(()),
            r => self.finish(r, &mut ov).map(|_| ()),
        }
    }
}

impl Read for &Io {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut ov = self.ov();
        let r = unsafe { ReadFile(self.h, Some(buf), None, Some(&mut ov)) };
        match self.finish(r, &mut ov) {
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE.0 as i32) => Ok(0),
            r => r.map(|n| n as usize),
        }
    }
}

impl Write for &Io {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut ov = self.ov();
        let r = unsafe { WriteFile(self.h, Some(buf), None, Some(&mut ov)) };
        self.finish(r, &mut ov).map(|n| n as usize)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn reply_frame(io: &Io, r: &Reply) -> io::Result<()> {
    let json = serde_json::to_string(r).unwrap_or_else(|_| r#"{"Err":"internal error"}"#.into());
    write_frame(&mut &*io, &json)
}

fn refuse(io: &Io, cfg: Config, text: &str) {
    io.deadline.set(Some(Instant::now() + cfg.frame));
    let _ = reply_frame(io, &Err(text.to_string()));
}

thread_local! {
    /// The connection the handler on this thread is serving (0 = none), for `client_gone`.
    static PEER: Cell<usize> = const { Cell::new(0) };
}

/// True when the client of the request the calling handler is serving has closed its end of the pipe. A handler that
/// waits for the user polls this so that it does not act for a client that is no longer there. False off the serving thread.
pub fn client_gone() -> bool {
    let h = PEER.get();
    h != 0 && unsafe { PeekNamedPipe(HANDLE(h as *mut _), None, 0, None, None, None) }.is_err()
}

fn serve_conn(io: &Io, cfg: Config, token: &Mutex<String>, handler: &Handler) {
    let mut rd = BufReader::new(io);
    let mut limit = cfg.frame;
    loop {
        io.deadline.set(Some(Instant::now() + limit));
        limit = cfg.idle;
        let frame = match read_frame(&mut rd) {
            Ok(Some(f)) => f,
            Ok(None) => return,
            Err(e) => return refuse(io, cfg, if e == "frame too large" { &e } else { "bad request" }),
        };
        let Ok(env) = serde_json::from_str::<Envelope>(&frame) else { return refuse(io, cfg, "bad request") };
        if !token_eq(&env.token, &token.lock().unwrap_or_else(|e| e.into_inner())) {
            return refuse(io, cfg, "bad token");
        }
        PEER.set(io.h.0 as usize);
        let reply = catch_unwind(AssertUnwindSafe(|| handler(env.request))).unwrap_or_else(|_| Err("internal error".into()));
        PEER.set(0);
        io.deadline.set(Some(Instant::now() + cfg.frame));
        if reply_frame(io, &reply).is_err() {
            return;
        }
    }
}

fn run(name: HSTRING, sd: Sd, first: Owned<HANDLE>, stop: Arc<AtomicBool>, token: Arc<Mutex<String>>, handler: Handler, cfg: Config) {
    let mut cur = first;
    let pause = || std::thread::sleep(Duration::from_millis(100));
    while !stop.load(Ordering::SeqCst) {
        let Ok(io) = Io::new(*cur, Some(stop.clone())) else { pause(); continue };
        if io.connect().is_err() {
            drop(io);
            // A failed connect leaves the instance unusable: replace it rather than retry the same handle.
            loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                pause();
                if let Ok(h) = create_instance(&name, &sd, false) {
                    cur = h;
                    break;
                }
            }
            continue;
        }
        // Max instances is 2 (not 1): the next listening instance must exist before this one closes, otherwise
        // clients in between see no pipe (NOT_RUNNING) and a closed instance loses its buffered reply. The cost:
        // a same-user process can take the 2nd slot; accepted, the same user can read the token file anyway.
        // Next listening instance exists before this one closes, so the name never disappears; closing (not
        // disconnecting) lets the client still read a buffered reply.
        let next = loop {
            match create_instance(&name, &sd, false) {
                Ok(h) => break h,
                Err(_) if stop.load(Ordering::SeqCst) => return,
                Err(_) => pause(),
            }
        };
        serve_conn(&io, cfg, &token, &handler);
        drop(io);
        cur = next;
    }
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

pub fn serve(name: &str, token: Arc<Mutex<String>>, handler: Handler) -> Result<Server, String> {
    serve_with(name, token, handler, Config::default(), Arc::new(AtomicBool::new(false)))
}

/// `closing` is shared with the caller so a handler built before `serve_with` can poll it.
pub fn serve_with(name: &str, token: Arc<Mutex<String>>, handler: Handler, cfg: Config, closing: Arc<AtomicBool>) -> Result<Server, String> {
    let sd = Sd::for_current_user()?;
    let wname = HSTRING::from(name);
    let first = create_instance(&wname, &sd, true).map(SendHandle).map_err(|e| {
        if e.code() == ERROR_ACCESS_DENIED.to_hresult() { "pipe already served by another instance".to_string() } else { e.to_string() }
    })?;
    let done = Arc::new(AtomicBool::new(false));
    let (s, d) = (closing.clone(), done.clone());
    let thread = std::thread::Builder::new()
        .name("mcp-pipe".into())
        .spawn(move || {
            run(wname, sd, first.into_inner(), s, token, handler, cfg);
            d.store(true, Ordering::SeqCst);
        })
        .map_err(|e| e.to_string())?;
    Ok(Server { closing, done, thread: Some(thread), stop_timeout: cfg.stop_timeout })
}

fn open_client(name: &str, deadline: Instant) -> Result<Owned<HANDLE>, String> {
    let w = HSTRING::from(name);
    loop {
        let r = unsafe {
            CreateFileW(&w, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(qos_flags()), None)
        };
        match r {
            Ok(h) => return Ok(unsafe { Owned::new(h) }),
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Err(NOT_RUNNING.into()),
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err("timed out waiting for the recorder".into());
                }
                unsafe {
                    let _ = WaitNamedPipeW(PCWSTR(w.as_ptr()), (left.as_millis() as u32).min(1000));
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn call(name: &str, token: &str, req: &Request, timeout: Duration) -> Result<Reply, String> {
    call_with(name, token, req, timeout, &server_is_current_user, None)
}

/// Like `call`, but setting `cancel` ends the wait within ~50 ms: the pipe handle is closed, so the server sees a
/// client that left (and a consent answered later does nothing). Err contains "cancelled".
pub fn call_cancellable(name: &str, token: &str, req: &Request, timeout: Duration, cancel: Arc<AtomicBool>) -> Result<Reply, String> {
    call_with(name, token, req, timeout, &server_is_current_user, Some(cancel))
}

fn call_with(name: &str, token: &str, req: &Request, timeout: Duration, verify: &dyn Fn(HANDLE) -> bool, cancel: Option<Arc<AtomicBool>>) -> Result<Reply, String> {
    let deadline = Instant::now() + timeout;
    let h = open_client(name, deadline)?;
    if !verify(*h) {
        return Err("pipe not owned by this user".into());
    }
    let io = Io::new(*h, cancel.clone()).map_err(|e| e.to_string())?;
    io.deadline.set(Some(deadline));
    let env = Envelope { token: token.to_string(), request: req.clone() };
    let cancelled = || cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
    if cancelled() {
        return Err("cancelled".into());
    }
    write_frame(&mut &io, &serde_json::to_string(&env).map_err(|e| e.to_string())?).map_err(|e| if cancelled() { "cancelled".to_string() } else { e.to_string() })?;
    match read_frame(&mut BufReader::new(&io)).map_err(|e| if cancelled() { "cancelled".to_string() } else { e })? {
        Some(f) => serde_json::from_str(&f).map_err(|_| "bad reply".to_string()),
        None => Err("recorder closed the connection".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The OS normalises SDDL (generic GA becomes FA on the live object, a RID-500 SID -> LA), so compare against the intended string normalised the same way.
    fn normalised(sd: PSECURITY_DESCRIPTOR) -> String {
        use windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows::Win32::Security::DACL_SECURITY_INFORMATION;
        let mut p = PWSTR::null();
        unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut p, None) }.unwrap();
        let out = unsafe { p.to_string().unwrap() };
        unsafe { LocalFree(Some(HLOCAL(p.0.cast()))) };
        out
    }

    #[test]
    fn dacl_is_applied_to_the_live_pipe() {
        use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
        use windows::Win32::Security::DACL_SECURITY_INFORMATION;
        let n = format!("{}-unit-{}", pipe_name().unwrap(), std::process::id());
        let s = serve(&n, Arc::new(Mutex::new(String::new())), Arc::new(|_| Err("x".into()))).unwrap();
        let h = open_client(&n, Instant::now() + Duration::from_secs(1)).unwrap();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe { GetSecurityInfo(*h, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, Some(&mut sd)) }.ok().unwrap();
        let live = normalised(sd);
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        let want = Sd::for_current_user().unwrap();
        assert_eq!(live, normalised(want.0).replace(";GA;", ";FA;"));
        assert!(live.starts_with("D:P(") && live.matches("(A;").count() == 1, "{live}");
        for bad in ["WD", "BU", "AU"] {
            assert!(!live.contains(bad), "{live}");
        }
        drop(h);
        s.stop().unwrap();
    }

    #[test]
    fn qos_is_identification_only_and_own_server_verifies() {
        let f = qos_flags();
        assert_eq!(f & SECURITY_SQOS_PRESENT.0, SECURITY_SQOS_PRESENT.0);
        assert_eq!(f & 0x0003_0000, SECURITY_IDENTIFICATION.0);
        assert_eq!(f & FILE_FLAG_OVERLAPPED.0, FILE_FLAG_OVERLAPPED.0);
        let n = format!("{}-qos-{}", pipe_name().unwrap(), std::process::id());
        let s = serve(&n, Arc::new(Mutex::new(String::new())), Arc::new(|_| Err("x".into()))).unwrap();
        let h = open_client(&n, Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(server_is_current_user(*h));
        drop(h);
        s.stop().unwrap();
    }

    #[test]
    fn token_is_never_sent_when_the_server_fails_verification() {
        let n = format!("{}-noverify-{}", pipe_name().unwrap(), std::process::id());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = calls.clone();
        let tok = "a".repeat(64);
        let s = serve(&n, Arc::new(Mutex::new(tok.clone())), Arc::new(move |_| { c.fetch_add(1, Ordering::SeqCst); Err("x".into()) })).unwrap();
        let e = call_with(&n, &tok, &Request::Status, Duration::from_secs(2), &|_| false, None).unwrap_err();
        assert_eq!(e, "pipe not owned by this user");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(call(&n, &tok, &Request::Status, Duration::from_secs(2)).is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        s.stop().unwrap();
    }
}
