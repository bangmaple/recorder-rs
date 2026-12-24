//! The phone's side: the embedded page, pairing and `/api`. Every app call runs as `Caller::Remote`, so it never gets
//! the rights of the click on the PC.

use crate::app::agent::{RECORD_FAILED, TRASH_FAILED};
use crate::app::record::NOT_RECORDING;
use crate::app::update::UPDATING;
use crate::control::policy::{NOT_REMOTE, REMOTE_NO_START};
use crate::control::settings_patch::SettingsPatch;
use crate::control::{self, Caller, Request, Response as App, BUSY, DENIED, JOB_BUSY, NOT_RUNNING, RATE, TIMED_OUT};
use crate::platform::caps::{support, Capability, Support};
use crate::remote::assets;
use crate::remote::guard::login_ok;
use crate::remote::server::{authorize, deny, lock, now_unix, refuse, unauthorized, Reply, Shared, BODY_TIMEOUT, MAX_BODY, REVOKE_CHECK};
use crate::remote::store::Kind;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{HeaderValue, CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::http::request::Parts;
use hyper::{HeaderMap, Method, Response, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Instant;

const COOKIE_NAME: &str = "rr";
/// The store drops a device unused this long.
const COOKIE_AGE_SECS: u32 = 30 * 86_400;

#[derive(Clone, Copy, PartialEq)]
enum Route {
    Pair,
    PairWait,
    Status,
    Start,
    Stop,
    Files,
    Settings,
    SetSettings,
}

fn route(method: &Method, path: &str) -> Option<Route> {
    Some(match (method.as_str(), path) {
        ("POST", "/api/pair") => Route::Pair,
        ("POST", "/api/pair/wait") => Route::PairWait,
        ("GET", "/api/status") => Route::Status,
        ("POST", "/api/record/start") => Route::Start,
        ("POST", "/api/record/stop") => Route::Stop,
        ("GET", "/api/files") => Route::Files,
        ("GET", "/api/settings") => Route::Settings,
        ("PATCH", "/api/settings") => Route::SetSettings,
        _ => return None,
    })
}

fn reply(status: StatusCode, kind: &'static str, body: impl Into<Bytes>) -> Reply {
    let mut r = Response::new(Full::new(body.into()).boxed());
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    r
}

fn json_reply(status: StatusCode, v: Value) -> Reply {
    reply(status, "application/json", v.to_string())
}

fn fail(status: StatusCode, error: &str) -> Reply {
    json_reply(status, json!({ "error": error }))
}

/// The one `rr` cookie.
fn cookie(map: &HeaderMap) -> Option<&str> {
    let mut found = map.get_all(COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).filter_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == COOKIE_NAME).then_some(value)
    });
    match (found.next(), found.next()) {
        (Some(v), None) => Some(v),
        _ => None,
    }
}

fn is_json(map: &HeaderMap) -> bool {
    let kind = map.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    kind.split(';').next().is_some_and(|k| k.trim().eq_ignore_ascii_case("application/json"))
}

async fn read_body(body: Incoming) -> Result<Bytes, Reply> {
    match tokio::time::timeout(BODY_TIMEOUT, Limited::new(body, MAX_BODY).collect()).await {
        Err(_) => Err(refuse(StatusCode::REQUEST_TIMEOUT)),
        Ok(Err(e)) if e.downcast_ref::<LengthLimitError>().is_some() => Err(refuse(StatusCode::PAYLOAD_TOO_LARGE)),
        Ok(Err(_)) => Err(refuse(StatusCode::BAD_REQUEST)),
        Ok(Ok(b)) => Ok(b.to_bytes()),
    }
}

/// Everything but `/mcp`. `host` has passed the Host and Origin checks.
pub(super) async fn answer(shared: Arc<Shared>, parts: &Parts, body: Incoming, host: &str, proxied: bool, login: Option<&str>) -> Reply {
    if !lock(&shared.store).web_on {
        return refuse(StatusCode::NOT_FOUND);
    }
    let path = parts.uri.path();
    let Some(route) = route(&parts.method, path) else {
        let Some((kind, bytes)) = assets::get(path).filter(|_| parts.method == Method::GET) else { return refuse(StatusCode::NOT_FOUND) };
        if !lock(&shared.limits).request(Instant::now(), false) {
            return refuse(StatusCode::TOO_MANY_REQUESTS);
        }
        return reply(StatusCode::OK, kind, bytes);
    };
    if body.size_hint().lower() > MAX_BODY as u64 {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let pairing = matches!(route, Route::Pair | Route::PairWait);
    let device = if pairing {
        // no token yet, but Tailscale's word for who this is
        if !login_ok(false, host, proxied, login, lock(&shared.store).owner_login.as_deref()) {
            return deny(&shared, StatusCode::FORBIDDEN, "wrong Tailscale login");
        }
        None
    } else {
        match authorize(&shared, Kind::Phone, host, proxied, login, cookie(&parts.headers)) {
            Ok(d) => Some(d),
            Err(status) => return unauthorized(&shared, status),
        }
    };
    // a Stop is never limited
    if route != Route::Stop && !lock(&shared.limits).request(Instant::now(), device.is_some()) {
        return refuse(StatusCode::TOO_MANY_REQUESTS);
    }
    if parts.method != Method::GET && !is_json(&parts.headers) {
        return refuse(StatusCode::BAD_REQUEST);
    }
    let body = match read_body(body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(device) = device else {
        // `login_ok` has refused a missing one
        let login = login.unwrap_or_default();
        return match route {
            Route::Pair => pair(&shared, login, &body),
            _ => pair_wait(&shared, host, proxied, login, &body).await,
        };
    };
    let req = match route {
        Route::Status => Request::Status,
        // the phone records what the PC's settings say
        Route::Start => Request::StartRecording { audio: None, max_seconds: None },
        Route::Stop => Request::StopRecording,
        Route::Files => Request::ListRecordings { limit: None },
        Route::Settings => Request::GetSettings,
        Route::SetSettings => match serde_json::from_slice::<SettingsPatch>(&body) {
            Ok(p) => Request::SetSettings(p),
            Err(_) => return fail(StatusCode::BAD_REQUEST, "Unknown setting or value"),
        },
        Route::Pair | Route::PairWait => return refuse(StatusCode::NOT_FOUND),
    };
    let caller = Caller::Remote { device: device.name, may_start: device.may_start };
    let call = call(&shared, caller, req);
    tokio::pin!(call);
    loop {
        tokio::select! {
            r = &mut call => return match r {
                Some(r) => app_reply(r, route, device.may_start),
                None => refuse(StatusCode::INTERNAL_SERVER_ERROR),
            },
            _ = tokio::time::sleep(REVOKE_CHECK) => {
                let s = lock(&shared.store);
                if !s.web_on || !s.devices.iter().any(|d| d.id == device.id) {
                    // dropping the call turns `gone` true: nothing is started for a removed device
                    return refuse(StatusCode::UNAUTHORIZED);
                }
            }
        }
    }
}

/// Turns the gate's flag true when the request future is dropped.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

/// The gate call off the server's thread. Stop has a thread of its own, as MCP's has: it must not queue behind other
/// calls in the blocking pool.
async fn call(shared: &Shared, caller: Caller, req: Request) -> Option<control::Reply> {
    let gone = Gone(Arc::new(AtomicBool::new(false)));
    let (gate, flag) = (shared.gate.clone(), gone.0.clone());
    if req == Request::StopRecording {
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::Builder::new().name("api-stop".into()).spawn(move || tx.send(gate.call(&caller, req, &flag))).ok()?;
        rx.await.ok()
    } else {
        tokio::task::spawn_blocking(move || gate.call(&caller, req, &flag)).await.ok()
    }
}

fn app_reply(r: control::Reply, route: Route, may_start: bool) -> Reply {
    let body = match r {
        Ok(App::Status(s)) => json!({
            "recording": s.recording,
            "busy": s.busy,
            "elapsed_s": s.elapsed_s,
            "name": s.output_name,
            "may_start": may_start,
            "can_start_here": support(Capability::RecIndicator) == Support::Yes,
        }),
        Ok(App::Started { name } | App::Stopped { name }) => json!({ "name": name }),
        Ok(App::Recordings(list)) => json!({ "recordings": list }),
        Ok(App::Settings(v)) => v,
        Ok(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) => return fail(error_status(&e, route), &e),
    };
    json_reply(StatusCode::OK, body)
}

/// The app's refusals are fixed English texts.
fn error_status(e: &str, route: Route) -> StatusCode {
    match e {
        _ if [BUSY, JOB_BUSY, NOT_RECORDING, UPDATING].contains(&e) => StatusCode::CONFLICT,
        RATE => StatusCode::TOO_MANY_REQUESTS,
        REMOTE_NO_START | NOT_REMOTE | DENIED => StatusCode::FORBIDDEN,
        NOT_RUNNING | TIMED_OUT => StatusCode::SERVICE_UNAVAILABLE,
        RECORD_FAILED | TRASH_FAILED => StatusCode::INTERNAL_SERVER_ERROR,
        // a value the app does not take (frame rate, microphone, record mode)
        _ if route == Route::SetSettings => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairBody {
    code: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitBody {
    code: String,
}

fn bad_code(shared: &Shared) -> Reply {
    let at = Instant::now();
    let mut limits = lock(&shared.limits);
    let blocked = limits.auth_blocked(at);
    limits.auth_failed(at);
    drop(limits);
    if blocked {
        refuse(StatusCode::TOO_MANY_REQUESTS)
    } else {
        deny(shared, StatusCode::FORBIDDEN, "bad pairing code")
    }
}

fn pair(shared: &Shared, login: &str, body: &[u8]) -> Reply {
    let Ok(b) = serde_json::from_slice::<PairBody>(body) else { return refuse(StatusCode::BAD_REQUEST) };
    let offered = lock(&shared.pairing).offer(&b.code, &b.name, login, Instant::now());
    match offered {
        Some(code4) => json_reply(StatusCode::OK, json!({ "confirm": code4 })),
        None => bad_code(shared),
    }
}

/// Asks the owner and waits; only a yes for a request that nobody has cancelled stores a device.
async fn pair_wait(shared: &Shared, host: &str, proxied: bool, login: &str, body: &[u8]) -> Reply {
    let Ok(WaitBody { code }) = serde_json::from_slice(body) else { return refuse(StatusCode::BAD_REQUEST) };
    let claimed = lock(&shared.pairing).claim(&code, login, Instant::now());
    let Some((name, code4)) = claimed else { return bad_code(shared) };
    let gone = Gone(Arc::new(AtomicBool::new(false)));
    let (ui, flag, asked) = (shared.ui.clone(), gone.0.clone(), name.clone());
    let (tx, mut answered) = tokio::sync::oneshot::channel();
    // its own thread: a question on the PC must not hold one of the pool's four
    let spawned = std::thread::Builder::new().name("remote-pair".into()).spawn(move || tx.send(ui.confirm(&asked, &code4, &flag)));
    if spawned.is_err() {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let allowed = loop {
        tokio::select! {
            r = &mut answered => break r.unwrap_or(false),
            _ = tokio::time::sleep(REVOKE_CHECK) => {
                let web_on = lock(&shared.store).web_on;
                if !web_on || !lock(&shared.pairing).open(&code) {
                    break false;
                }
            }
        }
    };
    drop(gone);
    // the pairing lock is held over the store change, so a `cancel` cannot fall between the check and the save
    let mut pairing = lock(&shared.pairing);
    if !pairing.finish(&code) || !allowed {
        return refuse(StatusCode::FORBIDDEN);
    }
    let mut store = lock(&shared.store);
    if !store.web_on || !login_ok(false, host, proxied, Some(login), store.owner_login.as_deref()) {
        return refuse(StatusCode::FORBIDDEN);
    }
    let before = store.clone();
    let Ok(token) = store.issue(Kind::Phone, &name, Some(login.into()), now_unix()) else { return refuse(StatusCode::INTERNAL_SERVER_ERROR) };
    store.owner_login.get_or_insert_with(|| login.into());
    if let Err(e) = store.save(&shared.file) {
        // a pairing that would be forgotten on restart is not made
        eprintln!("remote: cannot save the device list: {e}");
        *store = before;
        return refuse(StatusCode::INTERNAL_SERVER_ERROR);
    }
    lock(&shared.saved).extend(store.devices.iter().map(|d| (d.id, d.last_used_unix)));
    let mut r = reply(StatusCode::NO_CONTENT, "application/json", "");
    let cookie = format!("{COOKIE_NAME}={token}; Path=/api; Max-Age={COOKIE_AGE_SECS}; HttpOnly; Secure; SameSite=Strict");
    match HeaderValue::from_str(&cookie) {
        Ok(mut v) => {
            v.set_sensitive(true);
            r.headers_mut().insert(SET_COOKIE, v);
            r
        }
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR),
    }
}
