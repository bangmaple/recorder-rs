//! The loopback server and `/mcp` over real sockets, with a fake app behind the gate.
#![cfg(feature = "remote")]

use recorder::control::{Caller, Gate, Reply, Request, Response, Status};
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
        Ok(Response::Status(Status { gui_running: true, recording: false, elapsed_s: 0, engine: "fake".into(), output_name: None, started_by_agent: false, game: None, recording_game: false }))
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
