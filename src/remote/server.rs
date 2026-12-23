//! The loopback HTTP server: one thread (`remote-http`) with its own runtime. Order per request: Host allowlist ->
//! Origin -> route and declared size -> Tailscale login and token -> rate limit -> body (64 KiB) -> handler.
//!
//! Locks: the caller's store mutex is held only for a check or a save, never across a wait. Do not call `stop` (or drop
//! `Running`) while holding it: the server thread may be waiting for it.

use crate::control::Gate;
use crate::remote::guard::{host_ok, login_ok, origin_ok, read_headers, Headers};
use crate::remote::limit::Limits;
use crate::remote::store::{Kind, Pairing, Store};
use hyper::body::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Incoming};
use hyper::header::{HeaderValue, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use hyper::{server::conn::http1, service::service_fn, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{oneshot, Semaphore};

const MAX_BODY: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 16;
/// Also how long an idle kept-alive connection lasts.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a request in flight is checked against the switch and the device list.
const REVOKE_CHECK: Duration = Duration::from_millis(100);
/// `last_used_unix` goes to disk only when what is there is this old.
const SAVE_AFTER_SECS: i64 = 3600;

/// Shows "Pair *name*? code" on the PC and waits for the answer (the pairing routes use it).
pub trait PairingUi: Send + Sync {
    /// Blocking. True only for the owner's Allow; `gone` turns true when the phone left.
    fn confirm(&self, name: &str, code4: &str, gone: &Arc<AtomicBool>) -> bool;
}

struct Shared {
    store: Arc<Mutex<Store>>,
    file: PathBuf,
    gate: Arc<dyn Gate>,
    #[expect(dead_code, reason = "the pairing routes of the web API use it")]
    ui: Arc<dyn PairingUi>,
    #[expect(dead_code, reason = "the pairing routes of the web API use it")]
    pairing: Arc<Mutex<Pairing>>,
    limits: Mutex<Limits>,
    /// Device id -> the `last_used_unix` the file holds, as far as this server knows.
    saved: Mutex<HashMap<u64, i64>>,
    port: u16,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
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
    /// off and on Remove all; the pairing routes `take` it.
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
    let shared = Arc::new(Shared { store, file, gate, ui: pairing, pairing: codes.clone(), limits: Default::default(), saved: Default::default(), port: addr.port() });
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
                    r.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    Ok::<_, Infallible>(r)
                }
            });
            let _ = http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT).serve_connection(TokioIo::new(stream), service).await;
            drop(permit);
        });
    }
}

type Reply = Response<BoxBody<Bytes, Infallible>>;

fn refuse(status: StatusCode) -> Reply {
    let body = serde_json::json!({ "error": status.canonical_reason().unwrap_or("refused") }).to_string();
    let mut r = Response::new(Full::new(Bytes::from(body)).boxed());
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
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
    let Some(Headers { host, origin, login, proxied }) = read_headers(&parts.headers) else { return refuse(StatusCode::FORBIDDEN) };
    let (public, mcp_on) = {
        let s = lock(&shared.store);
        (s.public_host.clone(), s.mcp_on)
    };
    let Some(host) = host.filter(|h| host_ok(Some(h), public.as_deref(), shared.port)) else { return refuse(StatusCode::FORBIDDEN) };
    if !origin_ok(origin, host) {
        return refuse(StatusCode::FORBIDDEN);
    }
    if parts.uri.path() != "/mcp" || !mcp_on {
        return refuse(StatusCode::NOT_FOUND);
    }
    if body.size_hint().lower() > MAX_BODY as u64 {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let id = match authorize(&shared, host, proxied, login, bearer(&parts.headers)) {
        Ok(id) => id,
        Err(status) => return refuse(status),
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
    // the token goes no further
    parts.headers.remove(AUTHORIZATION);
    let call = super::mcp::handle(shared.gate.clone(), Request::from_parts(parts, Full::new(body)), host, own, MAX_BODY);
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

/// The device id of an MCP request, or the status to refuse it with. One lock for the whole check.
fn authorize(shared: &Shared, host: &str, proxied: bool, login: Option<&str>, token: Option<&str>) -> Result<u64, StatusCode> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let at = Instant::now();
    let mut store = lock(&shared.store);
    if !login_ok(true, host, proxied, login, store.owner_login.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let before: HashMap<u64, i64> = store.devices.iter().map(|d| (d.id, d.last_used_unix)).collect();
    let device = token.and_then(|t| store.authenticate(Kind::Mcp, t, login, now));
    let mut limits = lock(&shared.limits);
    let Some(device) = device else {
        // only strangers are ever answered 429 for failing, so nobody can lock out a valid token
        let blocked = limits.auth_blocked(at);
        limits.auth_failed(at);
        return Err(if blocked || !limits.request(at, false) { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::UNAUTHORIZED });
    };
    if !limits.request(at, true) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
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
    Ok(device.id)
}
