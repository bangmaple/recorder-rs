//! The loopback server and `/mcp` over real sockets, with a fake app behind the gate.
#![cfg(feature = "remote")]

use recorder::platform::caps::{support, Capability, Support};
use recorder::control::{Caller, Gate, RecInfo, Reply, Request, Response, Status, BUSY, RATE};
use recorder::control::policy::REMOTE_NO_START;
use recorder::remote::server::{serve, PairingUi, Running};
use recorder::remote::store::{Kind, Store};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const PUBLIC: &str = "pc.tail1234.ts.net";
static N: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(Caller, Request)>>,
    /// Hold every call until the client is gone.
    hold: AtomicBool,
    left: AtomicBool,
    /// Token names that came with calls, and the refusals reported.
    tokens: Mutex<Vec<String>>,
    refused: Mutex<Vec<(u16, &'static str, u64)>>,
    /// Answer every call with this.
    force: Mutex<Option<Reply>>,
}

impl Gate for Fake {
    fn call(&self, caller: &Caller, req: Request, gone: &Arc<AtomicBool>) -> Reply {
        self.calls.lock().unwrap().push((caller.clone(), req.clone()));
        if self.hold.load(SeqCst) && req != Request::StopRecording {
            let end = Instant::now() + Duration::from_secs(20);
            while !gone.load(SeqCst) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.left.store(gone.load(SeqCst), SeqCst);
            return Err("gone".into());
        }
        if let Some(r) = self.force.lock().unwrap().clone() {
            return r;
        }
        Ok(match req {
            Request::ListRecordings { .. } => Response::Recordings(vec![RecInfo { name: "a.mp4".into(), size_bytes: 9, modified_unix: 5 }]),
            Request::StartRecording { .. } => Response::Started { name: "new.mp4".into() },
            Request::StopRecording => Response::Stopped { name: "old.mp4".into() },
            Request::GetSettings | Request::SetSettings(_) => Response::Settings(json!({"settings": {"fps": 30}, "mics": []})),
            _ => Response::Status(Status { gui_running: true, recording: false, elapsed_s: 0, engine: "fake".into(), output_name: None, started_by_agent: false, game: None, recording_game: false, busy: false }),
        })
    }
    fn call_network(&self, token: &str, req: Request, gone: &Arc<AtomicBool>) -> Reply {
        self.tokens.lock().unwrap().push(token.into());
        self.call(&Caller::Agent, req, gone)
    }
    fn refused(&self, status: u16, why: &'static str, unlogged: u64) {
        self.refused.lock().unwrap().push((status, why, unlogged));
    }
    fn videos_dir(&self) -> PathBuf {
        PathBuf::new()
    }
    fn settings_json(&self) -> Value {
        json!({})
    }
}

struct NoPairing;
impl PairingUi for NoPairing {
    fn confirm(&self, _: &str, _: &str, _: &Arc<AtomicBool>) -> bool {
        false
    }
}

struct Rig {
    server: Option<Running>,
    store: Arc<Mutex<Store>>,
    gate: Arc<Fake>,
    file: PathBuf,
    token: String,
    phone: String,
    port: u16,
}

fn scratch() -> PathBuf {
    let d = std::env::temp_dir().join(format!("rr-server-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn start(store: Store, file: PathBuf, gate: Arc<Fake>) -> Result<Running, String> {
    serve(Arc::new(Mutex::new(store)), file, gate, Arc::new(NoPairing))
}

fn rig() -> Rig {
    let mut s = Store { mcp_on: true, port: 0, public_host: Some(PUBLIC.into()), ..Store::default() };
    let token = s.issue(Kind::Mcp, "Claude", None, now()).unwrap();
    let phone = s.issue(Kind::Phone, "Pixel", Some("me@x".into()), now()).unwrap();
    let (store, gate, file) = (Arc::new(Mutex::new(s)), Arc::new(Fake::default()), scratch().join("remote.json"));
    let server = serve(store.clone(), file.clone(), gate.clone(), Arc::new(NoPairing)).expect("serve");
    let port = server.addr().port();
    Rig { server: Some(server), store, gate, file, token, phone, port }
}

struct Answer {
    status: u16,
    head: String,
    body: String,
}

/// One request on its own connection; `headers` are sent as given (no Host is added).
fn send(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    let mut c = open(port, method, path, headers, body);
    c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut all = Vec::new();
    let _ = c.read_to_end(&mut all);
    let all = String::from_utf8_lossy(&all).into_owned();
    let (head, body) = all.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no answer: {all:?}"));
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Answer { status, head: head.to_ascii_lowercase(), body: body.into() }
}

fn open(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> TcpStream {
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (n, v) in headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    head.push_str("\r\n");
    c.write_all(head.as_bytes()).unwrap();
    // a refusal may close the connection before the body is through
    let _ = c.write_all(body);
    c
}

fn status_call() -> Vec<u8> {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "status", "arguments": {}}}).to_string().into_bytes()
}

impl Rig {
    fn local(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// A good MCP call, with `change` applied to its headers: a value replaces or adds one.
    fn mcp(&self, change: &[(&str, &str)], body: &[u8]) -> Answer {
        let (host, auth) = (self.local(), self.bearer());
        let mut h = vec![("Host", host.as_str()), ("Authorization", auth.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        for &(n, v) in change {
            h.retain(|(have, _)| *have != n);
            if !v.is_empty() {
                h.push((n, v));
            }
        }
        send(self.port, "POST", "/mcp", &h, body)
    }

    fn calls(&self) -> usize {
        self.gate.calls.lock().unwrap().len()
    }
}

#[test]
fn it_listens_on_loopback_only() {
    let r = rig();
    let addr = r.server.as_ref().unwrap().addr();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    assert_ne!(addr.port(), 0);
}

#[test]
fn a_status_call_reaches_the_app_as_an_agent() {
    let r = rig();
    let a = r.mcp(&[], &status_call());
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("\"engine\":\"fake\""), "{}", a.body);
    assert_eq!(*r.gate.calls.lock().unwrap(), [(Caller::Agent, Request::Status)]);
    let public = r.mcp(&[("Host", PUBLIC), ("Tailscale-User-Login", "me@x"), ("Origin", "https://pc.tail1234.ts.net")], &status_call());
    assert_eq!(public.status, 200, "{}", public.body);
}

#[test]
fn every_refusal_happens_before_the_app_hears_of_it() {
    let r = rig();
    let phone = format!("Bearer {}", r.phone);
    let cookie = format!("rr={}", r.phone);
    let big = vec![b' '; 65 * 1024];
    let port80 = "localhost:80";
    let cases: [(&str, &[(&str, &str)], u16); 10] = [
        ("bad host", &[("Host", "evil.example")], 403),
        ("no host", &[("Host", "")], 403),
        ("other port", &[("Host", port80)], 403),
        ("foreign origin", &[("Origin", "https://evil.example")], 403),
        ("null origin", &[("Origin", "null")], 403),
        ("no bearer", &[("Authorization", "")], 401),
        ("phone token", &[("Authorization", &phone), ("Tailscale-User-Login", "me@x")], 401),
        ("cookie only", &[("Authorization", ""), ("Cookie", &cookie)], 401),
        ("ts host without a login", &[("Host", PUBLIC)], 403),
        ("forwarded without a login", &[("X-Forwarded-For", "100.64.0.1")], 403),
    ];
    for (what, change, want) in cases {
        let a = r.mcp(change, &status_call());
        assert_eq!(a.status, want, "{what}: {}", a.body);
        assert!(!a.head.contains("access-control-"), "{what}: {}", a.head);
        assert!(!a.body.contains(&r.token), "{what}");
    }
    assert_eq!(r.mcp(&[], &big).status, 413);
    assert_eq!(r.calls(), 0);
}

#[test]
fn an_oversized_chunked_body_is_refused() {
    let r = rig();
    let mut c = TcpStream::connect(("127.0.0.1", r.port)).unwrap();
    let head = format!("POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n11000\r\n", r.local(), r.bearer());
    c.write_all(head.as_bytes()).unwrap();
    let _ = c.write_all(&vec![b' '; 0x11000]);
    let _ = c.write_all(b"\r\n0\r\n\r\n");
    let mut got = [0u8; 12];
    c.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"HTTP/1.1 413");
}

#[test]
fn nothing_but_mcp_is_served_and_nothing_carries_cors() {
    let r = rig();
    let host = r.local();
    for (method, path) in [("GET", "/"), ("GET", "/api/status"), ("POST", "/mcp/x")] {
        let a = send(r.port, method, path, &[("Host", &host), ("Authorization", &r.bearer())], b"");
        assert_eq!(a.status, 404, "{path}");
    }
    let a = send(r.port, "OPTIONS", "/mcp", &[("Host", &host), ("Origin", &format!("http://{host}")), ("Access-Control-Request-Method", "POST")], b"");
    assert!(a.status >= 400, "{}", a.status);
    assert!(!a.head.contains("access-control-"), "{}", a.head);
}

#[test]
fn a_removed_device_and_a_switched_off_server_are_refused() {
    let r = rig();
    assert_eq!(r.mcp(&[], &status_call()).status, 200);
    r.store.lock().unwrap().mcp_on = false;
    assert_eq!(r.mcp(&[], &status_call()).status, 404);
    r.store.lock().unwrap().mcp_on = true;
    r.store.lock().unwrap().remove_all();
    assert_eq!(r.mcp(&[], &status_call()).status, 401);
    assert_eq!(r.calls(), 1);
}

#[test]
fn the_first_login_seen_with_a_token_becomes_the_owner() {
    let r = rig();
    // a bad token teaches nothing
    assert_eq!(r.mcp(&[("Host", PUBLIC), ("Tailscale-User-Login", "eve@x"), ("Authorization", "Bearer nope")], &status_call()).status, 401);
    assert_eq!(r.store.lock().unwrap().owner_login, None);
    assert_eq!(r.mcp(&[("Host", PUBLIC), ("Tailscale-User-Login", "me@x")], &status_call()).status, 200);
    assert_eq!(Store::load(&r.file).owner_login.as_deref(), Some("me@x"));
    assert_eq!(r.mcp(&[("Host", PUBLIC), ("Tailscale-User-Login", "eve@x")], &status_call()).status, 403);
}

#[test]
fn last_used_is_written_at_most_once_an_hour() {
    let r = rig();
    assert_eq!(r.mcp(&[], &status_call()).status, 200);
    assert!(!r.file.exists(), "a device used a moment ago costs no write");
    r.store.lock().unwrap().devices[0].last_used_unix = now() - 7200;
    // a fresh server: nothing is known about what the file holds
    let mut old = r.store.lock().unwrap().clone();
    old.port = 0;
    let file = scratch().join("remote.json");
    let server = start(old, file.clone(), r.gate.clone()).unwrap();
    let again = Rig { port: server.addr().port(), server: Some(server), store: r.store.clone(), gate: r.gate.clone(), file, token: r.token.clone(), phone: r.phone.clone() };
    assert_eq!(again.mcp(&[], &status_call()).status, 200);
    assert!(Store::load(&again.file).devices[0].last_used_unix >= now() - 60);
    std::fs::remove_file(&again.file).unwrap();
    assert_eq!(again.mcp(&[], &status_call()).status, 200);
    assert!(!again.file.exists(), "once is enough");
}

#[test]
fn ten_bad_tokens_block_strangers_but_not_the_owner() {
    let r = rig();
    for i in 0..10 {
        assert_eq!(r.mcp(&[("Authorization", "Bearer nope")], &status_call()).status, 401, "{i}");
    }
    assert_eq!(r.mcp(&[("Authorization", "Bearer nope")], &status_call()).status, 429);
    assert_eq!(r.mcp(&[], &status_call()).status, 200);
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A call the app is still working on (a consent question, say).
fn held(r: &Rig) -> TcpStream {
    r.gate.hold.store(true, SeqCst);
    let c = open(r.port, "POST", "/mcp", &[("Host", &r.local()), ("Authorization", &r.bearer()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")], &status_call());
    wait_until("the call never arrived", || r.calls() == 1);
    c
}

#[test]
fn a_client_that_leaves_is_reported_to_the_app() {
    let r = rig();
    let c = held(&r);
    c.shutdown(Shutdown::Both).unwrap();
    drop(c);
    wait_until("gone never turned true", || r.gate.left.load(SeqCst));
}

#[test]
fn removing_the_device_drops_its_call_in_flight() {
    let r = rig();
    let mut c = held(&r);
    r.store.lock().unwrap().remove_all();
    wait_until("gone never turned true", || r.gate.left.load(SeqCst));
    let mut got = [0u8; 12];
    c.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"HTTP/1.1 401");
}

#[test]
fn stop_closes_everything_within_a_second_and_frees_the_port() {
    let mut r = rig();
    let mut c = held(&r);
    let from = Instant::now();
    r.server.take().unwrap().stop();
    assert!(from.elapsed() < Duration::from_secs(1), "{:?}", from.elapsed());
    wait_until("gone never turned true", || r.gate.left.load(SeqCst));
    c.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut all = Vec::new();
    let _ = c.read_to_end(&mut all);
    assert!(all.is_empty(), "{}", String::from_utf8_lossy(&all));
    TcpListener::bind(("127.0.0.1", r.port)).expect("the port is free");
}

#[test]
fn a_busy_port_is_an_error() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let s = Store { mcp_on: true, port, ..Store::default() };
    let e = start(s, scratch().join("remote.json"), Arc::default()).err().expect("busy port");
    assert!(e.contains(&port.to_string()), "{e}");
}

/// A real rmcp client; each message it writes is posted over HTTP and the answer is fed back.
#[tokio::test]
async fn an_rmcp_client_lists_the_tools_and_calls_one() {
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let r = Arc::new(rig());
    let (near, far) = tokio::io::duplex(1 << 16);
    let bridge = {
        let r = r.clone();
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(far);
            let mut lines = BufReader::new(read).lines();
            let mut version = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let (r, v) = (r.clone(), version.clone());
                let a = tokio::task::spawn_blocking(move || r.mcp(&[("MCP-Protocol-Version", &v)], line.as_bytes())).await.unwrap();
                assert!(a.status == 200 || a.status == 202, "{} {}", a.status, a.body);
                if !a.body.is_empty() {
                    let v: Value = serde_json::from_str(&a.body).unwrap();
                    if let Some(p) = v["result"]["protocolVersion"].as_str() {
                        version = p.into();
                    }
                    write.write_all(format!("{}\n", a.body).as_bytes()).await.unwrap();
                }
            }
        })
    };
    let client = tokio::time::timeout(Duration::from_secs(20), ().serve(near)).await.unwrap().unwrap();
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "status"), "{tools:?}");
    let s = client.call_tool(rmcp::model::CallToolRequestParams::new("status")).await.unwrap();
    assert_eq!(s.structured_content.unwrap()["engine"], "fake");
    client.cancel().await.unwrap();
    bridge.abort();
}

#[test]
fn a_client_on_2025_11_25_initializes() {
    let r = rig();
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "old", "version": "1"}}});
    let a = r.mcp(&[], init.to_string().as_bytes());
    assert_eq!(a.status, 200, "{}", a.body);
    let v: Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-11-25");
    assert!(!a.head.contains("mcp-session-id"), "no sessions: {}", a.head);
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    let a = r.mcp(&[("MCP-Protocol-Version", "2025-11-25")], list.to_string().as_bytes());
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("start_recording"), "{}", a.body);
}

#[test]
fn the_seventeenth_connection_is_closed() {
    let r = rig();
    let idle: Vec<_> = (0..16).map(|_| TcpStream::connect(("127.0.0.1", r.port)).unwrap()).collect();
    let mut extra = TcpStream::connect(("127.0.0.1", r.port)).unwrap();
    extra.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut b = [0u8; 1];
    assert!(matches!(extra.read(&mut b), Ok(0)), "still open");
    drop(idle);
    wait_until("a slot comes back", || {
        let mut c = TcpStream::connect(("127.0.0.1", r.port)).unwrap();
        c.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        c.read(&mut [0u8; 1]).map_or(true, |n| n != 0)
    });
}

fn stop_call() -> Vec<u8> {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "stop_recording", "arguments": {}}}).to_string().into_bytes()
}

/// The blocking pool has four threads: calls that hang in it must not delay a Stop.
#[test]
fn stop_does_not_wait_behind_held_calls() {
    let r = rig();
    r.gate.hold.store(true, SeqCst);
    let held: Vec<_> = (0..4)
        .map(|_| open(r.port, "POST", "/mcp", &[("Host", &r.local()), ("Authorization", &r.bearer()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")], &status_call()))
        .collect();
    wait_until("the calls never arrived", || r.calls() == 4);
    let from = Instant::now();
    r.mcp(&[], &stop_call());
    assert!(from.elapsed() < Duration::from_secs(5), "{:?}", from.elapsed());
    assert!(r.gate.calls.lock().unwrap().iter().any(|(_, q)| *q == Request::StopRecording));
    drop(held);
}

#[test]
fn stop_is_outside_the_request_budget() {
    let r = rig();
    assert!((0..200).any(|_| r.mcp(&[], &status_call()).status == 429), "never limited");
    let a = r.mcp(&[], &stop_call());
    assert_eq!(a.status, 200, "{}", a.body);
}

/// A refused client gets one answer and loses its slot, whatever else it pipelined.
#[test]
fn a_refused_request_closes_the_connection() {
    let r = rig();
    let mut c = TcpStream::connect(("127.0.0.1", r.port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    c.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\n\r\n", r.local()).as_bytes()).unwrap();
    let mut all = Vec::new();
    c.read_to_end(&mut all).expect("still open");
    let head = String::from_utf8_lossy(&all).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 401") && head.contains("connection: close"), "{head}");
}

#[test]
fn the_app_hears_which_token_acted() {
    let r = rig();
    assert_eq!(r.mcp(&[], &status_call()).status, 200);
    assert_eq!(*r.gate.tokens.lock().unwrap(), ["Claude"]);
}

#[test]
fn refusals_are_reported_once_per_status_and_never_hold_what_was_sent() {
    let r = rig();
    for _ in 0..5 {
        r.mcp(&[("Authorization", "Bearer nope")], &status_call());
        r.mcp(&[("Host", "evil.example")], &status_call());
    }
    assert_eq!(*r.gate.refused.lock().unwrap(), [(401, "no valid token", 0), (403, "bad host", 0)]);
}

// The phone's `/api`, pairing and the embedded page.

/// The PC's "Pair *name*?" dialog.
#[derive(Default)]
struct Dialog {
    allow: AtomicBool,
    /// Do not answer until the phone leaves (or `release`).
    hold: AtomicBool,
    release: AtomicBool,
    left: AtomicBool,
    asked: Mutex<Vec<(String, String)>>,
}

impl PairingUi for Dialog {
    fn confirm(&self, name: &str, code4: &str, gone: &Arc<AtomicBool>) -> bool {
        self.asked.lock().unwrap().push((name.into(), code4.into()));
        let end = Instant::now() + Duration::from_secs(20);
        while self.hold.load(SeqCst) && !self.release.load(SeqCst) && Instant::now() < end {
            if gone.load(SeqCst) {
                self.left.store(true, SeqCst);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.allow.load(SeqCst)
    }
}

/// `rig` with the web page on and a dialog that can say yes.
fn web() -> (Rig, Arc<Dialog>) {
    let mut r = rig();
    r.server.take().unwrap().stop();
    r.store.lock().unwrap().web_on = true;
    let dialog = Arc::new(Dialog::default());
    let server = serve(r.store.clone(), r.file.clone(), r.gate.clone(), dialog.clone()).expect("serve");
    r.port = server.addr().port();
    r.server = Some(server);
    (r, dialog)
}

impl Rig {
    /// A request the phone's page would make through Tailscale Serve; `change` as in `mcp`.
    fn api(&self, method: &str, path: &str, change: &[(&str, &str)], body: &str) -> Answer {
        let cookie = format!("rr={}", self.phone);
        let mut h = vec![("Host", PUBLIC), ("Tailscale-User-Login", "me@x"), ("Cookie", cookie.as_str()), ("Content-Type", "application/json")];
        for &(n, v) in change {
            h.retain(|(have, _)| *have != n);
            if !v.is_empty() {
                h.push((n, v));
            }
        }
        send(self.port, method, path, &h, body.as_bytes())
    }

    fn begin(&self) -> String {
        self.server.as_ref().unwrap().pairing().lock().unwrap().begin(Instant::now()).unwrap()
    }

    /// `POST /api/pair` or `/api/pair/wait` from a phone without a cookie.
    fn pair(&self, path: &str, body: Value) -> Answer {
        self.api("POST", path, &[("Cookie", "")], &body.to_string())
    }

    fn devices(&self) -> usize {
        self.store.lock().unwrap().devices.len()
    }

    fn seen(&self) -> Vec<(Caller, Request)> {
        std::mem::take(&mut self.gate.calls.lock().unwrap())
    }
}

fn parse(a: &Answer) -> Value {
    serde_json::from_str(&a.body).unwrap_or_else(|e| panic!("{e}: {}", a.body))
}

fn phone(may_start: bool) -> Caller {
    Caller::Remote { device: "Pixel".into(), may_start }
}

#[test]
fn every_route_reaches_the_app_as_the_phone() {
    let (r, _) = web();
    let ok = |a: Answer| {
        assert_eq!(a.status, 200, "{}", a.body);
        parse(&a)
    };
    let s = ok(r.api("GET", "/api/status", &[], ""));
    assert_eq!(s, json!({"recording": false, "busy": false, "elapsed_s": 0, "name": null, "may_start": false, "can_start_here": support(Capability::RecIndicator) == Support::Yes}));
    assert_eq!(ok(r.api("POST", "/api/record/start", &[], "{}")), json!({"name": "new.mp4"}));
    assert_eq!(ok(r.api("POST", "/api/record/stop", &[], "{}")), json!({"name": "old.mp4"}));
    assert_eq!(ok(r.api("GET", "/api/files", &[], "")), json!({"recordings": [{"name": "a.mp4", "size_bytes": 9, "modified_unix": 5}]}));
    assert_eq!(ok(r.api("GET", "/api/settings", &[], "")), json!({"settings": {"fps": 30}, "mics": []}));
    ok(r.api("PATCH", "/api/settings", &[], r#"{"fps":60}"#));
    let want = [
        Request::Status,
        Request::StartRecording { audio: None, max_seconds: None },
        Request::StopRecording,
        Request::ListRecordings { limit: None },
        Request::GetSettings,
        Request::SetSettings(serde_json::from_value(json!({"fps": 60})).unwrap()),
    ];
    assert_eq!(r.seen(), want.map(|q| (phone(false), q)));
    assert!(r.gate.tokens.lock().unwrap().is_empty(), "never the agent's way in");
}

#[test]
fn the_right_to_start_is_read_at_each_request() {
    let (r, _) = web();
    let id = r.store.lock().unwrap().devices[1].id;
    r.store.lock().unwrap().set_may_start(id, true);
    assert_eq!(parse(&r.api("GET", "/api/status", &[], ""))["may_start"], true);
    r.store.lock().unwrap().set_may_start(id, false);
    r.api("POST", "/api/record/start", &[], "{}");
    assert_eq!(r.seen().pop().unwrap().0, phone(false));
}

#[test]
fn api_refusals_happen_before_the_app_hears_of_it() {
    let (r, _) = web();
    // as pairing leaves it
    r.store.lock().unwrap().owner_login = Some("me@x".into());
    let bearer = format!("Bearer {}", r.phone);
    let mcp = format!("rr={}", r.token);
    let cases: [(&str, &[(&str, &str)], u16); 9] = [
        ("no cookie", &[("Cookie", "")], 401),
        ("bearer instead", &[("Cookie", ""), ("Authorization", &bearer)], 401),
        ("mcp token", &[("Cookie", &mcp)], 401),
        ("two cookies", &[("Cookie", "rr=a; rr=b")], 401),
        ("no login", &[("Tailscale-User-Login", "")], 403),
        ("other login", &[("Tailscale-User-Login", "eve@x")], 403),
        ("loopback without a login", &[("Host", &r.local()), ("Tailscale-User-Login", "")], 403),
        ("bad host", &[("Host", "evil.example")], 403),
        ("foreign origin", &[("Origin", "https://evil.example")], 403),
    ];
    for (what, change, want) in cases {
        for (method, path, body) in [("GET", "/api/status", ""), ("POST", "/api/record/stop", "{}")] {
            let a = r.api(method, path, change, body);
            assert_eq!(a.status, want, "{what} {path}: {}", a.body);
            assert!(!a.head.contains("access-control-"), "{what}");
        }
    }
    assert_eq!(r.calls(), 0);
}

#[test]
fn a_change_needs_json_and_known_keys() {
    let (r, _) = web();
    for (method, path) in [("POST", "/api/record/start"), ("POST", "/api/record/stop"), ("PATCH", "/api/settings"), ("POST", "/api/pair"), ("POST", "/api/pair/wait")] {
        for kind in ["", "text/plain", "application/x-www-form-urlencoded"] {
            assert_eq!(r.api(method, path, &[("Content-Type", kind)], "{}").status, 400, "{path} {kind}");
        }
    }
    for bad in [r#"{"output_dir":"/tmp"}"#, r#"{"fps":"x"}"#, "[", ""] {
        assert_eq!(r.api("PATCH", "/api/settings", &[], bad).status, 400, "{bad}");
    }
    assert_eq!(r.api("PATCH", "/api/settings", &[], &" ".repeat(65 * 1024)).status, 413);
    for (method, path) in [("GET", "/api/record/stop"), ("POST", "/api/status"), ("DELETE", "/api/files"), ("GET", "/api/nothing")] {
        assert_eq!(r.api(method, path, &[], "{}").status, 404, "{method} {path}");
    }
    assert_eq!(r.calls(), 0);
}

#[test]
fn the_apps_refusals_have_their_status() {
    let (r, _) = web();
    for (error, want) in [(BUSY, 409), (RATE, 429), (REMOTE_NO_START, 403), ("Not recording", 409)] {
        *r.gate.force.lock().unwrap() = Some(Err(error.into()));
        let a = r.api("POST", "/api/record/start", &[], "{}");
        assert_eq!((a.status, parse(&a)), (want, json!({"error": error})), "{}", a.body);
    }
}

#[test]
fn switching_the_web_page_off_ends_it() {
    let (r, _) = web();
    assert_eq!(r.api("GET", "/api/status", &[], "").status, 200);
    r.store.lock().unwrap().web_on = false;
    for path in ["/", "/index.html", "/api/status"] {
        assert_eq!(r.api("GET", path, &[], "").status, 404, "{path}");
    }
    assert_eq!(r.pair("/api/pair", json!({"code": r.begin(), "name": "x"})).status, 404);
}

#[test]
fn a_removed_phone_is_dropped_while_its_request_is_in_flight() {
    let (r, _) = web();
    r.gate.hold.store(true, SeqCst);
    let cookie = format!("rr={}", r.phone);
    let mut c = open(r.port, "POST", "/api/record/start", &[("Host", PUBLIC), ("Tailscale-User-Login", "me@x"), ("Cookie", &cookie), ("Content-Type", "application/json")], b"{}");
    wait_until("the call never arrived", || r.calls() == 1);
    r.store.lock().unwrap().remove_all();
    wait_until("gone never turned true", || r.gate.left.load(SeqCst));
    let mut got = [0u8; 12];
    c.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"HTTP/1.1 401");
}

/// Four hanging calls fill the blocking pool; the phone's Stop must not queue behind them, nor be rate limited.
#[test]
fn the_phones_stop_has_its_own_way() {
    let (r, _) = web();
    r.gate.hold.store(true, SeqCst);
    let cookie = format!("rr={}", r.phone);
    let held: Vec<_> = (0..4)
        .map(|_| open(r.port, "GET", "/api/status", &[("Host", PUBLIC), ("Tailscale-User-Login", "me@x"), ("Cookie", &cookie)], b""))
        .collect();
    wait_until("the calls never arrived", || r.calls() == 4);
    let from = Instant::now();
    assert_eq!(r.api("POST", "/api/record/stop", &[], "{}").status, 200);
    assert!(from.elapsed() < Duration::from_secs(5), "{:?}", from.elapsed());
    drop(held);
    r.gate.hold.store(false, SeqCst);
    assert!((0..200).any(|_| r.api("GET", "/api/files", &[], "").status == 429), "never limited");
    assert_eq!(r.api("POST", "/api/record/stop", &[], "{}").status, 200);
}

#[test]
fn pairing_stores_a_device_only_after_the_owner_says_yes() {
    let (r, dialog) = web();
    let code = r.begin();
    assert_eq!(r.pair("/api/pair", json!({"code": "0".repeat(64), "name": "x"})).status, 403);
    assert_eq!(r.pair("/api/pair/wait", json!({"code": code})).status, 403, "nobody asked yet");
    let a = r.pair("/api/pair", json!({"code": code, "name": " Ta\u{202e}b "}));
    assert_eq!(a.status, 200, "{}", a.body);
    let digits = parse(&a)["confirm"].as_str().unwrap().to_string();
    assert_eq!(digits.len(), 4);
    assert_eq!(r.pair("/api/pair", json!({"code": code, "name": "y"})).status, 403, "one use");
    assert_eq!(r.devices(), 2);
    assert!(dialog.asked.lock().unwrap().is_empty());
    dialog.allow.store(true, SeqCst);
    let a = r.pair("/api/pair/wait", json!({"code": code}));
    assert_eq!(a.status, 204, "{}", a.body);
    assert_eq!(*dialog.asked.lock().unwrap(), [("Tab".to_string(), digits)]);
    let cookie = a.head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).expect("cookie");
    for part in ["; path=/api", "; max-age=2592000", "; httponly", "; secure", "; samesite=strict"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    let token = cookie.strip_prefix("rr=").unwrap().split(';').next().unwrap();
    let saved = Store::load(&r.file);
    let d = saved.devices.last().unwrap();
    assert_eq!((d.kind, d.name.as_str(), d.may_start, d.login.as_deref()), (Kind::Phone, "Tab", false, Some("me@x")));
    assert_eq!(saved.owner_login.as_deref(), Some("me@x"));
    assert!(!std::fs::read_to_string(&r.file).unwrap().contains(token));
    assert_eq!(r.api("GET", "/api/status", &[("Cookie", &format!("other=1; rr={token}"))], "").status, 200);
    assert_eq!(r.pair("/api/pair/wait", json!({"code": code})).status, 403, "one cookie a code");
}

#[test]
fn a_no_on_the_pc_stores_nothing() {
    let (r, _) = web();
    let code = r.begin();
    assert_eq!(r.pair("/api/pair", json!({"code": code, "name": "x"})).status, 200);
    let a = r.pair("/api/pair/wait", json!({"code": code}));
    assert_eq!(a.status, 403);
    assert!(!a.head.contains("set-cookie"), "{}", a.head);
    assert_eq!(r.devices(), 2);
}

#[test]
fn pairing_needs_a_tailscale_login() {
    let (r, _) = web();
    let code = r.begin();
    let body = json!({"code": code, "name": "x"}).to_string();
    assert_eq!(r.api("POST", "/api/pair", &[("Cookie", ""), ("Tailscale-User-Login", ""), ("Host", &r.local())], &body).status, 403);
    assert_eq!(r.api("POST", "/api/pair", &[("Cookie", "")], &body).status, 200, "the code was not used up");
}

/// A dialog that is open, and the phone's request waiting for it.
fn waiting(r: &Rig, dialog: &Dialog) -> TcpStream {
    let code = r.begin();
    assert_eq!(r.pair("/api/pair", json!({"code": code, "name": "x"})).status, 200);
    dialog.hold.store(true, SeqCst);
    dialog.allow.store(true, SeqCst);
    let body = json!({"code": code}).to_string();
    let c = open(r.port, "POST", "/api/pair/wait", &[("Host", PUBLIC), ("Tailscale-User-Login", "me@x"), ("Content-Type", "application/json")], body.as_bytes());
    wait_until("never asked", || dialog.asked.lock().unwrap().len() == 1);
    c
}

#[test]
fn a_phone_that_leaves_takes_the_question_down() {
    let (r, dialog) = web();
    drop(waiting(&r, &dialog));
    wait_until("gone never turned true", || dialog.left.load(SeqCst));
    assert_eq!(r.devices(), 2);
}

#[test]
fn a_yes_after_cancel_or_switch_off_pairs_nothing() {
    for off in [false, true] {
        let (r, dialog) = web();
        let mut c = waiting(&r, &dialog);
        if off {
            r.store.lock().unwrap().web_on = false;
        } else {
            r.server.as_ref().unwrap().pairing().lock().unwrap().cancel();
        }
        wait_until("the question stayed up", || dialog.left.load(SeqCst));
        let mut got = [0u8; 12];
        c.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"HTTP/1.1 403", "off {off}");
        assert_eq!(r.devices(), 2);
    }
}

#[test]
fn the_page_is_the_embedded_one_and_nothing_else() {
    let (r, _) = web();
    let get = |path: &str| send(r.port, "GET", path, &[("Host", &r.local())], b"");
    let index = include_str!("../web/dist/index.html");
    for path in ["/", "/index.html"] {
        let a = get(path);
        assert_eq!((a.status, a.body.as_str()), (200, index), "{path}");
        assert!(a.head.contains("content-type: text/html; charset=utf-8"), "{}", a.head);
    }
    let assets: Vec<&str> = index.split('"').filter(|p| p.starts_with("/assets/")).collect();
    assert_eq!(assets.len(), 2, "{index}");
    for path in assets {
        let a = get(path);
        assert_eq!(a.status, 200, "{path}");
        let kind = if path.ends_with(".js") { "content-type: text/javascript" } else { "content-type: text/css" };
        assert!(a.head.contains(kind), "{path}: {}", a.head);
    }
    for a in [get("/"), r.api("GET", "/api/status", &[], ""), r.api("GET", "/api/status", &[("Cookie", "")], "")] {
        assert!(a.head.contains("content-security-policy: default-src 'self'; frame-ancestors 'none'"), "{}", a.head);
        assert!(a.head.contains("referrer-policy: no-referrer") && a.head.contains("cache-control: no-store"), "{}", a.head);
    }
    for path in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "/assets/../index.html", "/assets", "/Cargo.toml"] {
        assert_eq!(get(path).status, 404, "{path}");
    }
}

#[test]
fn polling_does_not_write_the_device_list() {
    let (r, _) = web();
    r.store.lock().unwrap().owner_login = Some("me@x".into());
    r.store.lock().unwrap().save(&r.file).unwrap();
    let before = std::fs::metadata(&r.file).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..100 {
        r.api("GET", "/api/status", &[], "");
    }
    assert_eq!(std::fs::metadata(&r.file).unwrap().modified().unwrap(), before);
}
