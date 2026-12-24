//! The loopback HTTP server: one thread (`remote-http`) with its own runtime. Order per request: Host allowlist ->
//! Origin -> route and declared size -> Tailscale login and token -> body (64 KiB) -> rate limit (not Stop) -> handler.
//!
//! Locks: the caller's store mutex is held only for a check or a save, never across a wait. Do not call `stop` (or drop
//! `Running`) while holding it: the server thread may be waiting for it.

use crate::control::Gate;
use crate::remote::guard::{host_ok, login_ok, origin_ok, read_headers, Headers};
use crate::remote::limit::Limits;
use crate::remote::store::{Device, Kind, Pairing, Store};
use hyper::body::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Incoming};
use hyper::header::{HeaderValue, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY};
use hyper::{server::conn::http1, service::service_fn, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{oneshot, Semaphore};

const CSP: &str = "default-src 'self'; frame-ancestors 'none'";
pub(super) const MAX_BODY: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 16;
/// Also how long an idle kept-alive connection lasts.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a request in flight is checked against the switch and the device list.
pub(super) const REVOKE_CHECK: Duration = Duration::from_millis(100);
/// A response no byte of which the client takes for this long ends the connection.
const WRITE_STALL: Duration = Duration::from_secs(10);
/// A connection closes after this long: the request in flight is finished, within `CLOSE_GRACE`.
const LIFETIME: Duration = Duration::from_secs(120);
/// Longer than the longest answer (a 60 s question on the PC).
const CLOSE_GRACE: Duration = Duration::from_secs(90);
/// At most one refusal of each status is reported in this time.
const REPORT_EVERY: Duration = Duration::from_secs(30);
/// `last_used_unix` goes to disk only when what is there is this old.
const SAVE_AFTER_SECS: i64 = 3600;

/// Shows "Pair *name*? code" on the PC and waits for the answer (the pairing routes use it).
pub trait PairingUi: Send + Sync {
    /// Blocking. True only for the owner's Allow; `gone` turns true when the phone left.
    fn confirm(&self, name: &str, code4: &str, gone: &Arc<AtomicBool>) -> bool;
}

pub(super) struct Shared {
    pub(super) store: Arc<Mutex<Store>>,
    pub(super) file: PathBuf,
    pub(super) gate: Arc<dyn Gate>,
    pub(super) ui: Arc<dyn PairingUi>,
    pub(super) pairing: Arc<Mutex<Pairing>>,
    pub(super) limits: Mutex<Limits>,
    /// Device id -> the `last_used_unix` the file holds, as far as this server knows.
    pub(super) saved: Mutex<HashMap<u64, i64>>,
    /// For 401 and 403 each: when the last refusal was reported, and how many were left out since.
    reported: Mutex<[(Option<Instant>, u64); 2]>,
    port: u16,
}

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A listening server; dropping it stops it.
pub struct Running {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    pairing: Arc<Mutex<Pairing>>,
}

impl Running {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The one live pairing code. The PC `begin`s it, and `cancel`s it when the QR is closed, the web page is switched
    /// off and on Remove all (see `Pairing::cancel`); the pairing routes use it up.
    pub fn pairing(&self) -> Arc<Mutex<Pairing>> {
        self.pairing.clone()
    }

    /// Closes the listener and every connection; requests in flight see their client gone. Never waits for the app.
    pub fn stop(self) {}
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.pairing).cancel();
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Listens on 127.0.0.1 and the store's port. `file` is where the store is saved.
pub fn serve(store: Arc<Mutex<Store>>, file: PathBuf, gate: Arc<dyn Gate>, pairing: Arc<dyn PairingUi>) -> Result<Running, String> {
    let port = lock(&store).port;
    let fail = |e: std::io::Error| format!("Cannot listen on 127.0.0.1:{port}: {e}");
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(fail)?;
    listener.set_nonblocking(true).map_err(fail)?;
    let addr = listener.local_addr().map_err(fail)?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build().map_err(fail)?;
    let codes: Arc<Mutex<Pairing>> = Default::default();
    let shared = Arc::new(Shared { store, file, gate, ui: pairing, pairing: codes.clone(), limits: Default::default(), saved: Default::default(), reported: Default::default(), port: addr.port() });
    let (stop, stopped) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("remote-http".into())
        .spawn(move || {
            runtime.block_on(accept(listener, shared, stopped));
            // drops every connection and tool call (which cancels them); a gate call still blocking is left to notice
            runtime.shutdown_background();
        })
        .map_err(fail)?;
    Ok(Running { addr, stop: Some(stop), thread: Some(thread), pairing: codes })
}

/// Until `stopped` fires or its sender is dropped.
async fn accept(listener: std::net::TcpListener, shared: Arc<Shared>, mut stopped: oneshot::Receiver<()>) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let stream = tokio::select! {
            _ = &mut stopped => return,
            a = listener.accept() => a,
        };
        let Ok((stream, _)) = stream else {
            tokio::time::sleep(REVOKE_CHECK).await; // out of file handles: do not spin
            continue;
        };
        // full: the new connection is closed at once
        let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
        let shared = shared.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| {
                let shared = shared.clone();
                async move {
                    let mut r = answer(shared, req).await;
                    for (name, value) in [(CACHE_CONTROL, "no-store"), (CONTENT_SECURITY_POLICY, CSP), (REFERRER_POLICY, "no-referrer")] {
                        r.headers_mut().insert(name, HeaderValue::from_static(value));
                    }
                    Ok::<_, Infallible>(r)
                }
            });
            serve_one(stream, service, LIFETIME, CLOSE_GRACE, WRITE_STALL).await;
            drop(permit);
        });
    }
}

pub(super) type Reply = Response<BoxBody<Bytes, Infallible>>;

/// One connection, never longer than `lifetime` plus `grace`, and dropped when its writes stall for `stall`.
async fn serve_one<I, S>(io: I, service: S, lifetime: Duration, grace: Duration, stall: Duration)
where
    I: AsyncRead + AsyncWrite + Unpin,
    S: hyper::service::HttpService<Incoming, ResBody = BoxBody<Bytes, Infallible>>,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let io = TokioIo::new(Stall { io, limit: stall, since: None });
    let connection = http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT).serve_connection(io, service);
    tokio::pin!(connection);
    if tokio::time::timeout(lifetime, connection.as_mut()).await.is_err() {
        connection.as_mut().graceful_shutdown();
        let _ = tokio::time::timeout(grace, connection).await;
    }
}

/// hyper has no write timeout: a write that stays pending for `limit` fails.
struct Stall<I> {
    io: I,
    limit: Duration,
    since: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<I> Stall<I> {
    fn watch<T>(&mut self, cx: &mut Context<'_>, r: Poll<std::io::Result<T>>) -> Poll<std::io::Result<T>> {
        if r.is_ready() {
            self.since = None;
            return r;
        }
        let limit = self.limit;
        match self.since.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit))).as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(std::io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for Stall<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Stall<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.io).poll_write(cx, buf);
        self.watch(cx, r)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let r = Pin::new(&mut self.io).poll_flush(cx);
        self.watch(cx, r)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let r = Pin::new(&mut self.io).poll_shutdown(cx);
        self.watch(cx, r)
    }
}

pub(super) fn refuse(status: StatusCode) -> Reply {
    let body = serde_json::json!({ "error": status.canonical_reason().unwrap_or("refused") }).to_string();
    let mut r = Response::new(Full::new(Bytes::from(body)).boxed());
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // a refused client does not keep its connection slot
    r.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
    r
}

/// `refuse` for a 401 or 403, reported to the app at most once every `REPORT_EVERY` per status.
pub(super) fn deny(shared: &Shared, status: StatusCode, why: &'static str) -> Reply {
    let unlogged = {
        let mut reported = lock(&shared.reported);
        let (last, left_out) = &mut reported[usize::from(status == StatusCode::FORBIDDEN)];
        if last.is_some_and(|t| t.elapsed() < REPORT_EVERY) {
            *left_out += 1;
            None
        } else {
            *last = Some(Instant::now());
            Some(std::mem::take(left_out))
        }
    };
    if let Some(unlogged) = unlogged {
        shared.gate.refused(status.as_u16(), why, unlogged);
    }
    refuse(status)
}

/// A `tools/call` of `stop_recording`: never refused for the request budget.
fn is_stop(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|v| v["method"] == "tools/call" && v["params"]["name"] == "stop_recording")
}

/// The one `Authorization: Bearer` value.
fn bearer(map: &hyper::HeaderMap) -> Option<&str> {
    let mut all = map.get_all(AUTHORIZATION).iter();
    match (all.next(), all.next()) {
        (Some(v), None) => v.to_str().ok()?.strip_prefix("Bearer "),
        _ => None,
    }
}

async fn answer(shared: Arc<Shared>, req: Request<Incoming>) -> Reply {
    let (mut parts, body) = req.into_parts();
    let Some(Headers { host, origin, login, proxied }) = read_headers(&parts.headers) else { return deny(&shared, StatusCode::FORBIDDEN, "bad headers") };
    let (public, mcp_on) = {
        let s = lock(&shared.store);
        (s.public_host.clone(), s.mcp_on)
    };
    let Some(host) = host.filter(|h| host_ok(Some(h), public.as_deref(), shared.port)) else { return deny(&shared, StatusCode::FORBIDDEN, "bad host") };
    if !origin_ok(origin, host) {
        return deny(&shared, StatusCode::FORBIDDEN, "foreign origin");
    }
    if parts.uri.path() != "/mcp" {
        return super::api::answer(shared.clone(), &parts, body, host, proxied, login).await;
    }
    if !mcp_on {
        return refuse(StatusCode::NOT_FOUND);
    }
    if body.size_hint().lower() > MAX_BODY as u64 {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (id, token) = match authorize(&shared, Kind::Mcp, host, proxied, login, bearer(&parts.headers)) {
        Ok(device) => (device.id, device.name),
        Err(status) => return unauthorized(&shared, status),
    };
    // rmcp checks the pair again: give it the page's own origin for this host
    let own = match origin {
        Some(o) => o.to_string(),
        None => format!("http://{host}"),
    };
    let host = host.to_string();
    let body = match tokio::time::timeout(BODY_TIMEOUT, Limited::new(body, MAX_BODY).collect()).await {
        Err(_) => return refuse(StatusCode::REQUEST_TIMEOUT),
        Ok(Err(e)) if e.downcast_ref::<LengthLimitError>().is_some() => return refuse(StatusCode::PAYLOAD_TOO_LARGE),
        Ok(Err(_)) => return refuse(StatusCode::BAD_REQUEST),
        Ok(Ok(b)) => b.to_bytes(),
    };
    // after the body, which says whether this is a Stop
    if !is_stop(&body) && !lock(&shared.limits).request(Instant::now(), true) {
        return refuse(StatusCode::TOO_MANY_REQUESTS);
    }
    // the token goes no further
    parts.headers.remove(AUTHORIZATION);
    let call = super::mcp::handle(shared.gate.clone(), token, Request::from_parts(parts, Full::new(body)), host, own, MAX_BODY);
    tokio::pin!(call);
    loop {
        tokio::select! {
            r = &mut call => return r,
            _ = tokio::time::sleep(REVOKE_CHECK) => {
                let s = lock(&shared.store);
                if !s.mcp_on || !s.devices.iter().any(|d| d.id == id) {
                    // dropping the call cancels it: nothing is started for a removed device
                    return refuse(StatusCode::UNAUTHORIZED);
                }
            }
        }
    }
}

/// The answer to a request `authorize` turned down.
pub(super) fn unauthorized(shared: &Shared, status: StatusCode) -> Reply {
    match status {
        StatusCode::FORBIDDEN => deny(shared, status, "wrong Tailscale login"),
        StatusCode::UNAUTHORIZED => deny(shared, status, "no valid token"),
        _ => refuse(status),
    }
}

pub(super) fn now_unix() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The device a request comes from, or the status to refuse it with. One lock for the whole check.
pub(super) fn authorize(shared: &Shared, kind: Kind, host: &str, proxied: bool, login: Option<&str>, token: Option<&str>) -> Result<Device, StatusCode> {
    let now = now_unix();
    let at = Instant::now();
    let mut store = lock(&shared.store);
    if !login_ok(kind == Kind::Mcp, host, proxied, login, store.owner_login.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let before: HashMap<u64, i64> = store.devices.iter().map(|d| (d.id, d.last_used_unix)).collect();
    let device = token.and_then(|t| store.authenticate(kind, t, login, now));
    let mut limits = lock(&shared.limits);
    let Some(device) = device else {
        // only strangers are ever answered 429 for failing, so nobody can lock out a valid token
        let blocked = limits.auth_blocked(at);
        // a page without its cookie polls: that is no guess, and must not use up the pairing attempts
        if kind == Kind::Mcp || token.is_some() {
            limits.auth_failed(at);
        }
        return Err(if blocked || !limits.request(at, false) { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::UNAUTHORIZED });
    };
    drop(limits);
    let mut saved = lock(&shared.saved);
    let on_disk = *saved.entry(device.id).or_insert_with(|| before.get(&device.id).copied().unwrap_or(0));
    let new_owner = store.owner_login.is_none() && login.is_some();
    if new_owner {
        store.owner_login = login.map(String::from);
    }
    if new_owner || now.saturating_sub(on_disk) >= SAVE_AFTER_SECS {
        match store.save(&shared.file) {
            Ok(()) => saved.extend(store.devices.iter().map(|d| (d.id, d.last_used_unix))),
            // retried on the next request; the request itself is good
            Err(e) => eprintln!("remote: cannot save the device list: {e}"),
        }
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// A connection whose client sends `requests` and then does nothing more; how long the server keeps it.
    async fn kept(requests: usize, lifetime: Duration, stall: Duration) -> Duration {
        let (mut client, server) = tokio::io::duplex(256);
        let service = service_fn(|_: Request<Incoming>| async { Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(vec![b'x'; 4096])).boxed())) });
        let from = Instant::now();
        let serving = tokio::spawn(serve_one(server, service, lifetime, Duration::from_millis(100), stall));
        client.write_all("GET / HTTP/1.1\r\nHost: a\r\n\r\n".repeat(requests).as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), serving).await.expect("the slot is still held").unwrap();
        drop(client);
        from.elapsed()
    }

    #[tokio::test]
    async fn a_client_that_never_reads_is_dropped() {
        let held = kept(3, Duration::from_secs(60), Duration::from_millis(200)).await;
        assert!(held >= Duration::from_millis(200), "{held:?}");
    }

    #[tokio::test]
    async fn no_connection_outlives_its_lifetime() {
        // never stalls long enough, never finishes: only the lifetime ends it
        let held = kept(1, Duration::from_millis(300), Duration::from_secs(60)).await;
        assert!(held >= Duration::from_millis(300), "{held:?}");
    }
}
