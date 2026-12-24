//! The "Remote access" block of the Agents page (feature `remote`): the two switches, pairing, the device list and the
//! server's start and stop. The pairing question is the agent consent dialog, so only a click on an armed Allow pairs.
//!
//! `Pairing::cancel` is never called under the store's lock (`Pairing::cancel` says why), and never when the QR code
//! makes way for the question: that would refuse the phone being asked about.

use std::{
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

use gpui::{
    black, canvas, div, fill, point, px, size, white, AnyElement, App, AppContext, Bounds, Context, Entity, IntoElement,
    InteractiveElement, ParentElement, Render, Styled, Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use qrcodegen::{QrCode, QrCodeEcc};
use recorder::app::agent::{AgentHost, Consent, UiGate};
use recorder::control::NOT_RUNNING;
use recorder::i18n::{tr, trf};
use recorder::remote::{
    server::{serve, PairingUi, Running},
    store::{Kind, Store},
};

use crate::{
    agents::{block, heading, note, switch_row},
    consent::Asker,
    host,
    modal::{act, button, Look},
    state::{AppState, Page},
    theme::{self, Tokens},
    widgets::toggle,
};

const STEP: Duration = Duration::from_millis(100);
/// As long as the pairing code lives.
const QR_LIFE: Duration = Duration::from_secs(120);

/// A phone's question, on its way from the server's thread to the dialog.
struct Question {
    name: String,
    code4: String,
    gone: Arc<AtomicBool>,
    reply: mpsc::Sender<bool>,
}

struct Ask(Mutex<mpsc::Sender<Question>>);

impl PairingUi for Ask {
    fn confirm(&self, name: &str, code4: &str, gone: &Arc<AtomicBool>) -> bool {
        let (reply, answer) = mpsc::channel();
        let q = Question { name: name.into(), code4: code4.into(), gone: gone.clone(), reply };
        // a dropped question (the app closing) is a no
        self.0.lock().unwrap_or_else(|e| e.into_inner()).send(q).is_ok() && answer.recv().unwrap_or(false)
    }
}

pub struct Qr {
    pub url: String,
    until: Instant,
}

#[derive(Default)]
pub struct Remote {
    /// `remote.json`; `None`: there is no safe folder for it, and `error` says so.
    file: Option<PathBuf>,
    store: Arc<Mutex<Store>>,
    /// What the page draws: the store as last seen, so drawing never waits for the server.
    pub view: Store,
    running: Option<(Running, Arc<UiGate>)>,
    ask: Option<Arc<Ask>>,
    pub error: String,
    pub qr: Option<Qr>,
    /// A new MCP token, until the page is left.
    pub token: Option<String>,
}

impl Remote {
    /// Where the server listens, while it does.
    pub fn address(&self) -> Option<std::net::SocketAddr> {
        self.running.as_ref().map(|(r, _)| r.addr())
    }

    fn lock(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the store and saves it under its lock. The change stays in memory when the save fails (a removal must
    /// hold); the caller undoes a grant.
    fn change(&mut self, f: impl FnOnce(&mut Store)) -> bool {
        let Some(file) = self.file.clone() else { return false };
        let (saved, view) = {
            let mut store = self.lock();
            f(&mut store);
            (store.save(&file), store.clone())
        };
        self.view = view;
        self.error = match &saved {
            Ok(()) => String::new(),
            Err(e) => trf("Could not save the remote settings: {0}", &[e]),
        };
        saved.is_ok()
    }

    fn cancel_pairing(&mut self) {
        self.qr = None;
        if let Some((running, _)) = &self.running {
            running.pairing().lock().unwrap_or_else(|e| e.into_inner()).cancel();
        }
    }
}

/// Where `remote.json` lives; tests replace it.
pub struct Setup {
    pub file: Result<PathBuf, String>,
}

impl Setup {
    /// Beside the agent token, in this app's private state folder.
    pub fn real() -> Setup {
        Setup { file: recorder::control::wire::token_path().map(|p| p.with_file_name("remote.json")) }
    }
}

/// Loads the saved switches and starts the server if one is on. After `agents::start`, whose log and dispatcher it uses.
pub fn start(state: &Entity<AppState>, setup: Setup, cx: &mut App) {
    let (tx, questions) = mpsc::channel();
    state.update(cx, |s, _| {
        let r = &mut s.remote;
        r.ask = Some(Arc::new(Ask(Mutex::new(tx))));
        match setup.file {
            Ok(file) => {
                r.view = Store::load(&file);
                *r.lock() = r.view.clone();
                r.file = Some(file);
            }
            Err(e) => r.error = trf("Remote access is off: {0}", &[&e]),
        }
    });
    let saved = &state.read(cx).remote.view;
    if saved.web_on || saved.mcp_on {
        listen(state, cx);
    }
    let weak = state.downgrade();
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(STEP).await;
        let Some(state) = weak.upgrade() else { break };
        while let Ok(q) = questions.try_recv() {
            cx.update(|cx| question(&state, q, cx));
        }
        cx.update(|cx| refresh(&state, cx));
    })
    .detach();
}

fn question(state: &Entity<AppState>, q: Question, cx: &mut App) {
    // the code is used up: the QR goes, the pairing stays
    state.update(cx, |s, cx| {
        s.remote.qr = None;
        cx.notify();
    });
    let consent = state.read(cx).agents.consent.clone();
    host::with_host(state, cx, |h, _| {
        let Question { name, code4, gone, reply } = q;
        let answer = Box::new(move |_: &dyn AgentHost, r: Result<(), &'static str>| {
            let _ = reply.send(r.is_ok());
        });
        consent.ask_pairing(h, &name, &code4, answer, Rc::new(move || gone.load(Ordering::SeqCst)));
    });
}

/// Takes the QR code down when its time is up and shows devices the server added or dropped.
fn refresh(state: &Entity<AppState>, cx: &mut App) {
    let now = cx.background_executor().now();
    state.update(cx, |s, cx| {
        let r = &mut s.remote;
        let expired = r.qr.as_ref().is_some_and(|q| now >= q.until);
        if expired {
            r.qr = None;
        }
        // never waits: the server may be saving
        let seen = r.store.try_lock().ok().and_then(|store| {
            let row = |s: &Store| s.devices.iter().map(|d| (d.id, d.may_start)).collect::<Vec<_>>();
            (row(&store) != row(&r.view)).then(|| store.clone())
        });
        let changed = seen.is_some();
        if let Some(view) = seen {
            r.view = view;
        }
        if expired || changed {
            cx.notify();
        }
    });
}

/// Starts the server if it is not running. False: it could not, and `error` says why.
fn listen(state: &Entity<AppState>, cx: &mut App) -> bool {
    let s = state.read(cx);
    let r = &s.remote;
    if r.running.is_some() {
        return true;
    }
    let (Some(file), Some(ask), Some(mcp)) = (r.file.clone(), r.ask.clone(), s.agents.mcp.clone()) else { return false };
    let (store, path) = (r.store.clone(), s.path.clone());
    let post = host::with_host(state, cx, |h, _| h.agent_post());
    let gate = {
        let m = mcp.borrow();
        Arc::new(UiGate::new(post, m.log.clone(), m.gen.clone(), path))
    };
    let served = serve(store, file, gate.clone(), ask);
    state.update(cx, |s, cx| {
        cx.notify();
        match served {
            Ok(running) => {
                s.remote.running = Some((running, gate));
                s.remote.error.clear();
                true
            }
            Err(e) => {
                s.remote.error = trf("Remote access is off: {0}", &[&e]);
                false
            }
        }
    })
}

/// Closes the server and answers what is in flight. Never under the store's lock.
pub fn stop(s: &mut AppState) {
    s.remote.qr = None;
    if let Some((running, gate)) = s.remote.running.take() {
        gate.shutdown();
        running.stop();
    }
}

/// Takes down an open pairing question, as a no.
fn drop_question(state: &Entity<AppState>, cx: &mut App) {
    let consent = state.read(cx).agents.consent.clone();
    if consent.is_open() && consent.pairing.get() {
        host::with_host(state, cx, |h, _| Asker(consent).cancel(h, NOT_RUNNING));
    }
}

fn update<R>(state: &Entity<AppState>, cx: &mut App, f: impl FnOnce(&mut Remote) -> R) -> R {
    state.update(cx, |s, cx| {
        cx.notify();
        f(&mut s.remote)
    })
}

fn set_switch(state: &Entity<AppState>, web: bool, on: bool, cx: &mut App) {
    let set = move |s: &mut Store, on: bool| if web { s.web_on = on } else { s.mcp_on = on };
    let saved = update(state, cx, |r| r.change(|s| set(s, on)));
    if !on {
        if web {
            update(state, cx, Remote::cancel_pairing);
            drop_question(state, cx);
        } else {
            update(state, cx, |r| r.token = None);
        }
        let view = &state.read(cx).remote.view;
        if !view.web_on && !view.mcp_on {
            state.update(cx, |s, cx| {
                stop(s);
                cx.notify();
            });
        }
        return;
    }
    // the reason stays on the page; only the switch and the saved setting go back
    if !saved || !listen(state, cx) {
        update(state, cx, |r| {
            let why = std::mem::take(&mut r.error);
            r.change(|s| set(s, false));
            r.error = why;
        });
    }
}

pub fn set_web(state: &Entity<AppState>, on: bool, cx: &mut App) {
    set_switch(state, true, on, cx);
}

pub fn set_mcp(state: &Entity<AppState>, on: bool, cx: &mut App) {
    set_switch(state, false, on, cx);
}

pub fn set_port(state: &Entity<AppState>, text: &str, cx: &mut App) {
    let Some(port) = text.trim().parse::<u16>().ok().filter(|p| *p >= 1024) else {
        update(state, cx, |r| r.error = tr("The port is a number from 1024 to 65535.").into_owned());
        return;
    };
    if port == state.read(cx).remote.view.port {
        return;
    }
    update(state, cx, |r| r.change(|s| s.port = port));
    if state.read(cx).remote.running.is_some() {
        drop_question(state, cx);
        state.update(cx, |s, _| stop(s));
        listen(state, cx);
    }
}

/// This PC's name in the tailnet, lower case: `*.ts.net`, nothing else.
pub fn ts_name(text: &str) -> Option<String> {
    let name = text.trim().trim_end_matches('.').to_ascii_lowercase();
    let label = |l: &str| {
        !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    (name.len() <= 253 && name.ends_with(".ts.net") && name.split('.').count() >= 3 && name.split('.').all(label)).then_some(name)
}

pub fn set_name(state: &Entity<AppState>, text: &str, cx: &mut App) {
    let name = if text.trim().is_empty() {
        None
    } else if let Some(name) = ts_name(text) {
        Some(name)
    } else {
        update(state, cx, |r| r.error = tr("Enter this PC's Tailscale name, ending in .ts.net.").into_owned());
        return;
    };
    if name != state.read(cx).remote.view.public_host {
        // the QR code holds the old name
        update(state, cx, |r| {
            r.cancel_pairing();
            r.change(|s| s.public_host = name);
        });
    }
}

pub fn pair(state: &Entity<AppState>, cx: &mut App) {
    let until = cx.background_executor().now() + QR_LIFE;
    update(state, cx, |r| {
        let (Some((running, _)), Some(name), true) = (&r.running, &r.view.public_host, r.view.web_on) else { return };
        let code = running.pairing().lock().unwrap_or_else(|e| e.into_inner()).begin(Instant::now());
        match code {
            Ok(code) => r.qr = Some(Qr { url: format!("https://{name}/#pair={code}"), until }),
            Err(e) => r.error = e,
        }
    });
}

pub fn set_may_start(state: &Entity<AppState>, id: u64, on: bool, cx: &mut App) {
    update(state, cx, |r| {
        if !r.change(|s| s.set_may_start(id, on)) && on {
            let why = std::mem::take(&mut r.error);
            r.change(|s| s.set_may_start(id, false));
            r.error = why;
        }
    });
}

pub fn remove(state: &Entity<AppState>, id: u64, cx: &mut App) {
    update(state, cx, |r| r.change(|s| s.remove(id)));
}

/// Also forgets whose Tailscale login this PC belongs to.
pub fn remove_all(state: &Entity<AppState>, cx: &mut App) {
    // first, so a phone being asked about cannot slip in after the list is emptied
    update(state, cx, |r| {
        r.cancel_pairing();
        r.token = None;
    });
    drop_question(state, cx);
    update(state, cx, |r| {
        r.change(|s| {
            s.remove_all();
            s.owner_login = None;
        })
    });
}

pub fn new_token(state: &Entity<AppState>, cx: &mut App) {
    update(state, cx, |r| {
        let mut token = Err(String::new());
        let name = tr("MCP client");
        let saved = r.change(|s| token = s.issue(Kind::Mcp, &name, None, chrono::Utc::now().timestamp()));
        match token {
            Ok(token) if saved => r.token = Some(token),
            Ok(_) => {}
            Err(e) => r.error = e,
        }
    });
}

fn copy(state: &Entity<AppState>, text: &str, cx: &mut App) {
    state.update(cx, |s, cx| {
        let done = (s.sys.copy_text)(text).map_or_else(|e| e, |()| tr("Copied").into_owned());
        s.set_status(done, cx);
    });
}

/// The line every layout shows while the server listens.
pub fn indicator(s: &AppState, t: &Tokens) -> Option<AnyElement> {
    s.remote.address().map(|_| {
        div()
            .debug_selector(|| "remote-on".into())
            .w_full()
            .flex_none()
            .px(px(20.))
            .py(px(4.))
            .text_size(px(13.))
            .text_color(t.destructive_text)
            .child(tr("Phone access on").into_owned())
            .into_any_element()
    })
}

/// Black modules on white with the quiet zone a phone camera needs.
fn qr_code(url: &str) -> Option<AnyElement> {
    const MODULE: f32 = 4.;
    const QUIET: i32 = 4;
    let qr = QrCode::encode_text(url, QrCodeEcc::Medium).ok()?;
    let side = px((qr.size() + 2 * QUIET) as f32 * MODULE);
    let paint = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            window.paint_quad(fill(bounds, white()));
            for y in 0..qr.size() {
                for x in 0..qr.size() {
                    if qr.get_module(x, y) {
                        let at = point(px((x + QUIET) as f32 * MODULE), px((y + QUIET) as f32 * MODULE));
                        window.paint_quad(fill(Bounds::new(bounds.origin + at, size(px(MODULE), px(MODULE))), black()));
                    }
                }
            }
        },
    )
    .size(side);
    Some(div().debug_selector(|| "remote-qr".into()).flex_none().size(side).child(paint).into_any_element())
}

pub struct RemoteView {
    state: Entity<AppState>,
    port: Entity<InputState>,
    name: Entity<InputState>,
    _subscriptions: [Subscription; 3],
}

impl RemoteView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> RemoteView {
        let view = &state.read(cx).remote.view;
        let (port, name) = (view.port.to_string(), view.public_host.clone().unwrap_or_default());
        let field = |value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(value, window, cx);
                input
            })
        };
        let port = field(port, window, cx);
        let name = field(name, window, cx);
        let typed = |e: &InputEvent| matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur);
        let on_port = cx.subscribe(&port, move |this: &mut Self, input, e: &InputEvent, cx| {
            if typed(e) {
                let text = input.read(cx).value().to_string();
                set_port(&this.state.clone(), &text, cx);
            }
        });
        let on_name = cx.subscribe(&name, move |this: &mut Self, input, e: &InputEvent, cx| {
            if typed(e) {
                let text = input.read(cx).value().to_string();
                set_name(&this.state.clone(), &text, cx);
            }
        });
        // leaving the page: the token is not shown again, and a QR code nobody sees stops working
        let left = cx.observe(&state, |_, state, cx| {
            let s = state.read(cx);
            let away = s.page != Page::Agents || s.simple_shown();
            if away && (s.remote.token.is_some() || s.remote.qr.is_some()) {
                state.update(cx, |s, cx| {
                    s.remote.token = None;
                    if s.remote.qr.is_some() {
                        s.remote.cancel_pairing();
                    }
                    cx.notify();
                });
            }
            cx.notify();
        });
        RemoteView { state, port, name, _subscriptions: [on_port, on_name, left] }
    }
}

impl Render for RemoteView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme::current(cx);
        let state = &self.state;
        let s = state.read(cx);
        let r = &s.remote;
        let view = &r.view;
        let on = |f: fn(&Entity<AppState>, &mut App)| {
            let state = state.clone();
            act(move |_, cx| f(&state, cx))
        };
        let copies = |id: &'static str, text: String| {
            let state = state.clone();
            let shown = div().flex_1().min_w_0().text_size(px(13.)).child(text.clone());
            let go = button(id, tr("Copy").into_owned(), Look::Outline, true, None, &t, act(move |_, cx| copy(&state, &text, cx)));
            div().flex().items_center().gap(px(8.)).child(shown).child(go)
        };
        let field = |label: String, input: &Entity<InputState>| {
            block().child(div().text_size(px(13.)).child(label)).child(Input::new(input).h(px(36.)))
        };
        let status = match r.address() {
            Some(addr) => trf("Listening on {0}", &[&addr]),
            None => String::new(),
        };
        let serving = r.address().is_some();
        let token = r.token.clone().unwrap_or_else(|| "<token>".into());
        let host = view.public_host.clone().unwrap_or_else(|| "<name>.ts.net".into());
        let add = format!("claude mcp add --transport http recorder https://{host}/mcp --header \"Authorization: Bearer {token}\"");
        let devices = view.devices.iter().enumerate().map(|(i, d)| {
            let (id, may, state) = (d.id, d.may_start, state.clone());
            let kind = if d.kind == Kind::Phone { tr("Phone") } else { tr("MCP") };
            let right = (d.kind == Kind::Phone).then(|| {
                let state = state.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().debug_selector(move || format!("remote-may-{i}")).child(toggle(("remote-may", i), may, false, move |on, _, cx| set_may_start(&state, id, *on, cx))))
                    .child(div().text_size(px(13.)).child(tr("May start recording").into_owned()))
            });
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().min_w_0().text_size(px(14.)).child(format!("{} ({kind})", d.name)))
                .children(right)
                .child(button(format!("remote-remove-{i}"), tr("Remove").into_owned(), Look::Outline, true, None, &t, act(move |_, cx| remove(&state, id, cx))))
        });
        block()
            .gap(px(10.))
            .pr(px(16.))
            .child(heading(tr("Remote access").into_owned()))
            .child(note(tr("Use the recorder from your phone or another computer through Tailscale. It listens on this PC only until Tailscale serves it.").into_owned(), &t))
            .child(switch_row("remote-web", tr("Phone web page").into_owned(), view.web_on, state, set_web))
            .child(switch_row("remote-mcp", tr("MCP over network").into_owned(), view.mcp_on, state, set_mcp))
            .child(field(tr("Port").into_owned(), &self.port))
            .child(field(tr("Tailscale name of this PC").into_owned(), &self.name))
            .children((!status.is_empty()).then(|| div().debug_selector(|| "remote-listening".into()).text_size(px(13.)).child(status)))
            .children((!r.error.is_empty()).then(|| div().debug_selector(|| "remote-error".into()).text_size(px(13.)).text_color(t.destructive_text).child(r.error.clone())))
            .child(note(tr("Tailscale's HTTPS certificates put this PC's name and your tailnet name in a public log.").into_owned(), &t))
            .children(serving.then(|| copies("remote-copy-serve", format!("tailscale serve --bg {}", view.port))))
            .children((serving && view.web_on).then(|| {
                let ready = view.public_host.is_some();
                let pairing = block()
                    .child(div().flex().child(button("remote-pair", tr("Pair a phone").into_owned(), Look::Outline, ready, None, &t, on(pair))))
                    .children((!ready).then(|| note(tr("Enter this PC's Tailscale name first.").into_owned(), &t)));
                pairing.children(r.qr.as_ref().map(|q| {
                    let state = state.clone();
                    let close = act(move |_, cx| update(&state, cx, Remote::cancel_pairing));
                    block()
                        .children(qr_code(&q.url))
                        .child(note(tr("Scan this with the phone. It works once, for 2 minutes.").into_owned(), &t))
                        .child(div().flex().child(button("remote-qr-close", tr("Cancel").into_owned(), Look::Outline, true, None, &t, close)))
                }))
            }))
            .children((serving && view.mcp_on).then(|| {
                block()
                    .child(div().flex().child(button("remote-token", tr("New MCP token").into_owned(), Look::Outline, true, None, &t, on(new_token))))
                    .children(r.token.clone().map(|token| {
                        block()
                            .debug_selector(|| "remote-token-shown".into())
                            .child(note(tr("Shown once: copy it now.").into_owned(), &t))
                            .child(copies("remote-copy-token", token))
                    }))
                    .child(copies("remote-copy-add", add))
            }))
            .child(heading(tr("Paired devices").into_owned()))
            .children(view.devices.is_empty().then(|| note(tr("No paired devices.").into_owned(), &t)))
            .children(devices)
            .children((!view.devices.is_empty()).then(|| {
                div().flex().child(button("remote-remove-all", tr("Remove all").into_owned(), Look::Danger, true, None, &t, on(remove_all)))
            }))
    }
}
