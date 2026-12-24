//! The Remote access block: the real server on a port the system picks, and requests as Tailscale Serve forwards them.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::mpsc,
};

use gpui::{px, size, TestAppContext};
use recorder::remote::store::{Kind, Store};

use super::agents::{agent, Agent};
use crate::{
    remote::{self, ts_name, Setup},
    state::Page,
};

const HOST: &str = "pc.tail1.ts.net";

/// The app on the Agents page with `remote.json` holding `saved`.
fn remote_app<'a>(cx: &'a mut TestAppContext, tag: &str, saved: Store) -> (Agent<'a>, PathBuf) {
    let mut a = agent(cx, tag, false);
    let file = a.ui.fx.path.with_file_name("remote.json");
    saved.save(&file).expect("remote.json");
    let state = a.ui.fx.state.clone();
    let setup = Setup { file: Ok(file.clone()) };
    a.ui.cx.update(|_, cx| remote::start(&state, setup, cx));
    a.ui.set(|s, _| s.page = Page::Agents);
    // tall enough that the whole block can be clicked
    a.ui.cx.simulate_resize(size(px(720.), px(2600.)));
    a.ui.cx.run_until_parked();
    (a, file)
}

fn saved() -> Store {
    Store { port: 0, public_host: Some(HOST.into()), ..Store::default() }
}

fn web_on() -> Store {
    Store { web_on: true, ..saved() }
}

fn address(a: &mut Agent) -> Option<SocketAddr> {
    a.ui.get(|s| s.remote.address())
}

/// One request; the whole response comes back on the channel.
fn post(addr: SocketAddr, path: &str, body: String) -> mpsc::Receiver<String> {
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {HOST}\r\nTailscale-User-Login: me@x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream.write_all(request.as_bytes()).expect("send");
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        let _ = tx.send(response);
    });
    rx
}

fn answer(a: &mut Agent, from: &mpsc::Receiver<String>) -> String {
    let mut got = None;
    a.pump(|_| {
        got = got.take().or_else(|| from.try_recv().ok());
        got.is_some()
    });
    got.unwrap_or_default()
}

/// Shows the QR, scans it and waits for the question: the phone's pending request and the 4 digits.
fn scan(a: &mut Agent) -> (mpsc::Receiver<String>, String) {
    let addr = address(a).expect("listening");
    a.ui.click("remote-pair");
    a.ui.at("remote-qr");
    let url = a.ui.get(|s| s.remote.qr.as_ref().map(|q| q.url.clone())).expect("qr");
    let code = url.strip_prefix(&format!("https://{HOST}/#pair=")).expect("url").to_string();
    let offered = post(addr, "/api/pair", format!("{{\"code\":\"{code}\",\"name\":\"iPhone\"}}"));
    let offered = answer(a, &offered);
    let digits = offered.split("\"confirm\":\"").nth(1).expect(&offered)[..4].to_string();
    let waiting = post(addr, "/api/pair/wait", format!("{{\"code\":\"{code}\"}}"));
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    assert!(a.ui.get(|s| s.remote.qr.is_none()), "the used QR code goes");
    let title = a.ui.get(|s| s.agents.consent.texts.borrow().as_ref().map(|t| t.title.clone()));
    assert_eq!(title, Some(format!("Pair \"iPhone\"? Code {digits}")));
    (waiting, digits)
}

#[gpui::test]
fn with_both_switches_off_nothing_listens(cx: &mut TestAppContext) {
    let (mut a, _) = remote_app(cx, "remote-off", saved());
    a.wait(std::time::Duration::from_secs(1));
    assert_eq!(address(&mut a), None);
    assert!(a.ui.cx.debug_bounds("remote-on").is_none());
    assert!(a.ui.cx.debug_bounds("remote-pair").is_none());
}

#[gpui::test]
fn the_switches_start_and_stop_the_server_and_are_saved(cx: &mut TestAppContext) {
    let (mut a, file) = remote_app(cx, "remote-switch", saved());
    a.ui.click("remote-web");
    assert!(address(&mut a).is_some_and(|x| x.ip().is_loopback()));
    a.ui.at("remote-on");
    a.ui.click("remote-mcp");
    assert_eq!((Store::load(&file).web_on, Store::load(&file).mcp_on), (true, true));
    a.ui.click("remote-web");
    assert!(address(&mut a).is_some(), "MCP still needs it");
    let addr = address(&mut a).expect("listening");
    a.ui.click("remote-mcp");
    assert_eq!(address(&mut a), None);
    assert!(a.ui.cx.debug_bounds("remote-on").is_none());
    assert!(TcpStream::connect(addr).is_err(), "the port is closed");
}

#[gpui::test]
fn a_saved_switch_starts_the_server(cx: &mut TestAppContext) {
    let (mut a, _) = remote_app(cx, "remote-restart", web_on());
    assert!(address(&mut a).is_some());
}

#[gpui::test]
fn a_busy_port_is_said_and_the_switch_goes_back(cx: &mut TestAppContext) {
    let taken = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = taken.local_addr().expect("address").port();
    let (mut a, file) = remote_app(cx, "remote-busy", Store { port, ..saved() });
    a.ui.click("remote-web");
    assert_eq!(address(&mut a), None);
    assert!(!Store::load(&file).web_on);
    let why = a.ui.get(|s| s.remote.error.clone());
    assert!(why.contains(&format!("Cannot listen on 127.0.0.1:{port}")), "{why}");
    a.ui.at("remote-error");
}

#[gpui::test]
fn pairing_needs_an_armed_click(cx: &mut TestAppContext) {
    let (mut a, file) = remote_app(cx, "remote-pair", web_on());
    let (waiting, _) = scan(&mut a);
    a.arm();
    a.ui.press("enter");
    assert!(answer(&mut a, &waiting).starts_with("HTTP/1.1 403"));
    assert!(Store::load(&file).devices.is_empty(), "Enter pairs nothing");

    let (waiting, _) = scan(&mut a);
    a.ui.click("consent-allow");
    assert!(a.ui.get(|s| s.agents.consent.is_open()), "unarmed");
    a.arm();
    a.ui.click("consent-allow");
    let response = answer(&mut a, &waiting);
    assert!(response.starts_with("HTTP/1.1 204") && response.contains("SameSite=Strict"), "{response}");
    let devices = Store::load(&file).devices;
    assert_eq!(devices.len(), 1);
    assert_eq!((devices[0].name.as_str(), devices[0].may_start), ("iPhone", false));
    a.pump(|ui| ui.get(|s| s.remote.view.devices.len() == 1));

    a.ui.click("remote-may-0");
    assert!(Store::load(&file).devices[0].may_start, "the right is saved");
    a.ui.click("remote-remove-0");
    assert!(Store::load(&file).devices.is_empty());
}

#[gpui::test]
fn remove_all_and_web_off_refuse_a_waiting_phone(cx: &mut TestAppContext) {
    let mut old = web_on();
    old.issue(Kind::Phone, "Old", Some("me@x".into()), chrono::Utc::now().timestamp()).expect("issue");
    old.owner_login = Some("me@x".into());
    let (mut a, file) = remote_app(cx, "remote-removeall", old);
    let (waiting, _) = scan(&mut a);
    a.ui.set(|_, _| {});
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| remote::remove_all(&state, cx));
    a.ui.cx.run_until_parked();
    assert!(!a.ui.get(|s| s.agents.consent.is_open()));
    assert!(answer(&mut a, &waiting).starts_with("HTTP/1.1 403"));
    let store = Store::load(&file);
    assert!(store.devices.is_empty() && store.owner_login.is_none());

    let (waiting, _) = scan(&mut a);
    a.ui.cx.update(|_, cx| remote::set_web(&state, false, cx));
    a.ui.cx.run_until_parked();
    assert!(!a.ui.get(|s| s.agents.consent.is_open()));
    let response = answer(&mut a, &waiting);
    assert!(!response.starts_with("HTTP/1.1 204"), "{response}");
    assert!(Store::load(&file).devices.is_empty());
}

#[gpui::test]
fn a_new_token_is_gone_after_leaving_the_page(cx: &mut TestAppContext) {
    let (mut a, file) = remote_app(cx, "remote-token", Store { mcp_on: true, ..saved() });
    a.ui.click("remote-token");
    a.ui.at("remote-token-shown");
    assert_eq!(Store::load(&file).devices.len(), 1);
    a.ui.set(|s, _| s.page = Page::Home);
    a.ui.set(|s, _| s.page = Page::Agents);
    assert!(a.ui.cx.debug_bounds("remote-token-shown").is_none());
    assert!(a.ui.get(|s| s.remote.token.is_none()));
}

#[test]
fn only_a_tailscale_name_is_taken() {
    assert_eq!(ts_name(" PC.Tail1.ts.net. ").as_deref(), Some("pc.tail1.ts.net"));
    for bad in ["", "ts.net", "pc.ts.net.evil.com", "evil.com/.ts.net", "a b.t.ts.net", "-a.t.ts.net", "a..ts.net", "https://a.t.ts.net", "a.t.ts.net:443"] {
        assert_eq!(ts_name(bad), None, "{bad}");
    }
}
