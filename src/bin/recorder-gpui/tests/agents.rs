//! Agent access and the consent dialog: the real server on a socket of the test's own, a fake engine and bin.

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

use gpui::{px, size, AppContext, Modifiers, TestAppContext};
use gpui_component::Root;
use std::rc::Rc;

use recorder::app::{
    agent::{dispatch, AgentHost as _, Dispatcher, ReplyTx},
    record::{testkit, Ctx},
    consent::{ARM_AFTER, TIMEOUT},
    update::UPDATING,
};
use recorder::control::{activity::ActivityLog, names, pipe, settings_patch::SettingsPatch, wire, AudioArg, Reply, Request, Response, BAD_NAME, DENIED, NOT_RUNNING, TIMED_OUT};
use recorder::settings::{AudioSource, Settings};

use super::Ui;
use crate::editor::tests::fakes as editor_fakes;
use crate::{agents, consent::Asker, host, lifecycle, shell::Shell};

static N: AtomicUsize = AtomicUsize::new(0);

/// A folder only this user reads, as the socket needs.
fn private_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rg-ag-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

pub(super) struct Agent<'a> {
    pub(super) ui: Ui<'a>,
    pipe: String,
    token: PathBuf,
    videos: PathBuf,
}

pub(super) fn agent<'a>(cx: &'a mut TestAppContext, tag: &str, on: bool) -> Agent<'a> {
    let dir = private_dir();
    let videos = dir.join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    std::fs::write(videos.join("a.mp4"), "a").unwrap();
    let ui = Ui::new(cx, tag, Settings { output_dir: videos.clone(), mcp_enabled: on, ..Settings::default() });
    let (pipe, token) = (dir.join("s").display().to_string(), dir.join("token"));
    let setup = agents::Setup {
        pipe: Ok(pipe.clone()),
        token: Ok(token.clone()),
        log: ActivityLog::new(dir.join("activity.log"), 50),
        new_token: wire::new_token,
        tune: |d| {
            d.recycle = |_| true;
            d.trash = |p| std::fs::remove_file(p).map_err(|e| e.to_string());
        },
    };
    let state = ui.fx.state.clone();
    ui.cx.update(|_, cx| {
        host::start_loops(state.clone(), cx);
        agents::start(&state, setup, cx);
    });
    ui.cx.run_until_parked();
    Agent { ui, pipe, token, videos }
}

impl Agent<'_> {
    /// The workers and the server are real threads: give them time while the fake clock runs the UI's timers.
    pub(super) fn pump(&mut self, mut done: impl FnMut(&mut Ui) -> bool) {
        for _ in 0..500 {
            if done(&mut self.ui) {
                return;
            }
            std::thread::sleep(Duration::from_millis(4));
            self.ui.cx.executor().advance_clock(Duration::from_millis(20));
            self.ui.cx.run_until_parked();
        }
        panic!("it never happened");
    }

    /// A request as the server's handler hands it over, without the server.
    pub(super) fn ask(&mut self, req: Request) -> mpsc::Receiver<Reply> {
        let (tx, rx) = mpsc::channel();
        let rt = ReplyTx { tx, gone: Default::default(), closing: Default::default(), network: false };
        let state = self.ui.fx.state.clone();
        self.ui.cx.update(|_, cx| host::with_host(&state, cx, |h, _| dispatch(h, req, rt)));
        self.ui.cx.run_until_parked();
        rx
    }

    /// A request through the socket, as `recorder-mcp` sends it.
    fn call(&mut self, req: Request) -> mpsc::Receiver<Result<Reply, String>> {
        let token = std::fs::read_to_string(&self.token).expect("token file");
        let (name, (tx, rx)) = (self.pipe.clone(), mpsc::channel());
        std::thread::spawn(move || tx.send(pipe::call(&name, token.trim(), &req, Duration::from_secs(20))));
        rx
    }

    fn open(&mut self) -> bool {
        self.ui.get(|s| s.agents.consent.is_open())
    }

    pub(super) fn wait(&mut self, time: Duration) {
        self.ui.cx.executor().advance_clock(time);
        self.ui.cx.run_until_parked();
    }

    pub(super) fn arm(&mut self) {
        self.wait(ARM_AFTER);
        self.wait(ARM_AFTER);
        assert!(self.ui.get(|s| s.agents.consent.armed.get()));
    }
}

fn delete() -> Request {
    Request::DeleteRecording { name: "a.mp4".into(), confirm: true }
}

pub(super) fn start() -> Request {
    Request::StartRecording { audio: None, max_seconds: None }
}

#[gpui::test]
fn no_key_grants(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-keys", false);
    for keys in ["enter", "space", "escape", "tab enter", "shift-tab space", "left enter", "right space", "tab tab enter"] {
        let reply = a.ask(start());
        a.arm();
        a.ui.press(keys);
        assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED), "{keys}");
        assert!(!a.open() && !a.ui.get(|s| s.recording || s.busy), "{keys}");
    }
}

#[gpui::test]
fn keys_do_not_reach_the_page_behind(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-behind", false);
    a.ui.click("tab-1");
    let _reply = a.ask(start());
    a.ui.press("right down delete");
    assert_eq!(a.ui.get(|s| (s.home_tab, s.videos.confirm.is_some())), (1, false));
}

#[gpui::test]
fn allow_is_ignored_until_armed_then_answers_once(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-arm", false);
    let reply = a.ask(delete());
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    a.ui.cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(480.)));
    a.ui.cx.run_until_parked();
    super::sweep::inside(&mut a.ui, 640., 480., &["consent-dialog", "consent-allow", "consent-deny"]);
    a.ui.click("consent-allow");
    assert!(a.open() && reply.try_recv().is_err(), "an unarmed click does nothing");
    a.arm();
    a.ui.click("consent-allow");
    a.pump(|_| matches!(reply.try_recv(), Ok(Ok(Response::Deleted))));
    assert!(!a.videos.join("a.mp4").exists());
    assert!(!a.open());
}

#[gpui::test]
fn a_delete_that_would_be_refused_never_asks(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-link", false);
    let outside = a.videos.with_file_name("outside.mp4");
    std::fs::write(&outside, "o").unwrap();
    std::os::unix::fs::symlink(&outside, a.videos.join("link.mp4")).unwrap();
    for name in ["link.mp4", "missing.mp4"] {
        let reply = a.ask(Request::DeleteRecording { name: name.into(), confirm: true });
        let mut got = None;
        a.pump(|ui| {
            assert!(!ui.get(|s| s.agents.consent.is_open()), "{name}: asked");
            got = got.take().or_else(|| reply.try_recv().ok());
            got.is_some()
        });
        assert_eq!(got, Some(Err(format!("{BAD_NAME}: not found"))), "{name}");
    }
    assert!(outside.exists() && a.videos.join("link.mp4").exists());
}

#[gpui::test]
fn the_backdrop_and_deny_refuse(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-scrim", false);
    let reply = a.ask(start());
    a.ui.cx.simulate_click(gpui::point(px(4.), px(200.)), Modifiers::default());
    a.ui.cx.run_until_parked();
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED));
    let reply = a.ask(start());
    a.ui.click("consent-deny");
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED));
}

#[gpui::test]
fn a_new_window_starts_unarmed(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-rearm", false);
    let _reply = a.ask(start());
    a.arm();
    let state = a.ui.fx.state.clone();
    let (_, second) = a.ui.cx.cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Shell::new(state, window, cx));
        Root::new(view, window, cx)
    });
    second.simulate_resize(size(px(720.), px(520.)));
    second.run_until_parked();
    let ui = a.ui.get(|s| s.agents.consent.clone());
    assert!(!ui.armed.get(), "the new window's dialog must arm again");
}

#[gpui::test]
fn it_times_out_and_a_withdrawn_question_closes(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-timeout", false);
    let reply = a.ask(start());
    a.wait(Duration::from_secs(10));
    assert_eq!(a.ui.get(|s| s.agents.consent.seconds_left.get()), 50);
    a.wait(TIMEOUT);
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(TIMED_OUT));
    assert!(!a.open());

    let gone = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let rt = ReplyTx { tx, gone: gone.clone(), closing: Default::default(), network: false };
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| host::with_host(&state, cx, |h, _| dispatch(h, start(), rt)));
    gone.store(true, Ordering::SeqCst);
    a.wait(Duration::from_secs(1));
    assert!(!a.open() && rx.try_recv().is_err());
    assert_eq!(a.ui.get(|s| s.status.clone()), recorder::app::consent::WITHDREW);
}

/// The host's own `editor()`: the trait's default ("none") would open over unsaved edits without asking.
#[gpui::test]
fn an_agent_asks_before_replacing_unsaved_edits(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-editor", false);
    a.ui.set(|s, cx| {
        s.ed.deps = editor_fakes();
        s.open_editor(vec!["/v/other.mp4".into()], cx);
    });
    a.ui.set(|s, _| s.ed.editor.session.as_mut().expect("session").smooth_fps = true);
    let reply = a.ask(Request::OpenInEditor { name: "a.mp4".into() });
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    assert!(reply.try_recv().is_err());
    a.ui.click("consent-deny");
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED));
}

#[gpui::test]
fn nothing_starts_while_an_update_installs(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-update", false);
    a.ui.set(|s, _| s.update_blocked = Some(UPDATING));
    let export = serde_json::from_value(serde_json::json!({"name": "a.mp4", "cuts": [], "join": []})).expect("args");
    for req in [start(), Request::ExportVideo(export)] {
        let reply = a.ask(req);
        if a.open() {
            a.arm();
            a.ui.click("consent-allow");
        }
        assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(UPDATING));
    }
}

#[gpui::test]
fn off_by_default_then_on_and_off(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-switch", false);
    assert!(!a.token.exists());
    a.ui.click("nav-Agents");
    a.ui.click("agents-access");
    assert!(a.token.exists());
    assert!(a.ui.saved().mcp_enabled);
    assert_eq!(a.ui.get(|s| s.agents.state_line.clone()), "");
    a.ui.click("agents-access");
    assert!(!a.token.exists() && !a.ui.saved().mcp_enabled);
}

#[gpui::test]
fn a_start_over_the_socket_needs_allow(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-start", true);
    let reply = a.call(start());
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    assert!(!a.ui.get(|s| s.recording));
    a.ui.click("consent-deny");
    a.pump(|_| matches!(reply.try_recv(), Ok(Ok(Err(ref e))) if e == DENIED));
}

#[gpui::test]
fn a_delete_over_the_socket_needs_allow_and_uses_the_bin(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-delete", true);
    let reply = a.call(delete());
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    assert!(a.videos.join("a.mp4").exists());
    a.arm();
    a.ui.click("consent-allow");
    a.pump(|_| matches!(reply.try_recv(), Ok(Ok(Ok(Response::Deleted)))));
    assert!(!a.videos.join("a.mp4").exists());
}

#[gpui::test]
fn quitting_with_a_question_open_answers_not_running(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-quit", true);
    let reply = a.call(start());
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| lifecycle::on_quit(&state, cx));
    assert!(!a.open() && !a.token.exists() && !Path::new(&a.pipe).exists());
    let got = reply.recv_timeout(Duration::from_secs(10)).expect("the client is answered");
    assert!(!matches!(got, Ok(Ok(_))), "{got:?}");
    if let Ok(Err(e)) = got {
        assert_eq!(e, NOT_RUNNING);
    }
}

#[gpui::test]
fn regenerating_asks_inline_and_clear_stays_cleared(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-page", true);
    let reply = a.call(Request::Status);
    a.pump(|_| reply.try_recv().is_ok());
    a.pump(|ui| ui.get(|s| !s.agents.activity.is_empty()));
    a.ui.click("nav-Agents");
    a.ui.cx.simulate_resize(size(px(720.), px(1000.)));
    a.ui.cx.run_until_parked();
    let before = std::fs::read_to_string(&a.token).unwrap();
    a.ui.click("agents-regenerate");
    a.ui.click("regenerate-no");
    assert_eq!(std::fs::read_to_string(&a.token).unwrap(), before);
    a.ui.click("agents-regenerate");
    a.ui.click("regenerate-yes");
    assert_ne!(std::fs::read_to_string(&a.token).unwrap(), before);
    a.ui.click("agents-clear");
    a.wait(Duration::from_secs(1));
    assert!(a.ui.get(|s| s.agents.activity.is_empty()));
}

#[gpui::test]
fn a_press_begun_before_arming_does_not_grant(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-early-press", false);
    let reply = a.ask(start());
    let at = a.ui.at("consent-allow").center();
    a.ui.cx.simulate_mouse_down(at, gpui::MouseButton::Left, Modifiers::default());
    a.arm();
    a.ui.cx.simulate_mouse_up(at, gpui::MouseButton::Left, Modifiers::default());
    a.ui.cx.run_until_parked();
    let got = reply.try_recv().map(|r| r.map(|_| ()));
    assert!(a.open() && got.is_err(), "the press began unarmed: open={} {got:?}", a.open());
}

/// macOS keeps the token beside `settings.json`, in a folder that saving the settings made with the default mode.
#[gpui::test]
fn access_switches_on_when_the_apps_own_folder_is_open_to_others(cx: &mut TestAppContext) {
    let mut a = agent(cx, "loose-dir", false);
    let dir = a.token.with_file_name("config");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| {
        let mcp = state.read(cx).agents.mcp.clone().expect("mcp");
        mcp.borrow_mut().token_file = dir.join("token");
        agents::set_access(&state, true, cx);
    });
    a.ui.cx.run_until_parked();
    assert!(dir.join("token").exists(), "{}", a.ui.get(|s| s.agents.state_line.clone()));
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    a.ui.cx.update(|_, cx| agents::set_access(&state, false, cx));
}

#[gpui::test]
fn the_switch_goes_back_off_when_access_cannot_start(cx: &mut TestAppContext) {
    let mut a = agent(cx, "no-token", false);
    let blocked = a.token.with_file_name("a-file");
    std::fs::write(&blocked, "x").unwrap();
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| {
        let mcp = state.read(cx).agents.mcp.clone().expect("mcp");
        mcp.borrow_mut().token_file = blocked.join("token");
        agents::set_access(&state, true, cx);
    });
    a.ui.cx.run_until_parked();
    let (on, why) = a.ui.get(|s| (s.controls.mcp_enabled, s.agents.state_line.clone()));
    assert!(why.starts_with("Agent access is off: "), "{why}");
    assert!(!on, "the switch must not claim access that is off");
}

/// A dirty session on `other.mp4`.
fn dirty_session(a: &mut Agent) {
    a.ui.set(|s, cx| {
        s.ed.deps = editor_fakes();
        s.open_editor(vec!["/v/other.mp4".into()], cx);
    });
    a.ui.set(|s, _| s.ed.editor.session.as_mut().expect("session").smooth_fps = true);
}

/// "Opened" means opened: Allow was the answer to "replace the current edit?", so it is not asked again.
#[gpui::test]
fn an_allowed_open_replaces_without_a_second_question(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-open-once", false);
    dirty_session(&mut a);
    let reply = a.ask(Request::OpenInEditor { name: "a.mp4".into() });
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    a.arm();
    a.ui.click("consent-allow");
    a.pump(|_| matches!(reply.try_recv(), Ok(Ok(Response::Opened))));
    a.ui.cx.run_until_parked();
    assert!(!a.ui.get(|s| s.ed.replace_open));
    let name = a.ui.get(|s| s.ed.editor.session.as_ref().and_then(|e| e.selected_path().file_name().map(|n| n.to_owned())));
    assert_eq!(name.as_deref(), Some(std::ffi::OsStr::new("a.mp4")));
}

#[gpui::test]
fn the_consent_is_above_the_replace_question(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-above", false);
    a.ui.click("nav-Editor");
    dirty_session(&mut a);
    a.ui.set(|s, cx| s.open_editor(vec!["/v/third.mp4".into()], cx));
    a.wait(Duration::from_secs(1));
    assert!(a.ui.cx.update(|window, cx| gpui_component::WindowExt::has_active_dialog(window, cx)));
    let reply = a.ask(start());
    a.wait(Duration::from_secs(1));
    a.ui.click("consent-deny");
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED));
    assert!(a.ui.get(|s| s.ed.replace_open), "the user's own question is still there");
    // the keys are the consent's too
    let reply = a.ask(start());
    a.wait(Duration::from_secs(1));
    a.ui.press("escape");
    assert_eq!(reply.try_recv().ok().and_then(Result::err).as_deref(), Some(DENIED));
    assert!(a.ui.get(|s| s.ed.replace_open));
}

#[gpui::test]
fn a_file_changed_while_the_delete_question_was_open_is_kept(cx: &mut TestAppContext) {
    let mut a = agent(cx, "consent-changed", false);
    let reply = a.ask(delete());
    a.pump(|ui| ui.get(|s| s.agents.consent.is_open()));
    std::fs::write(a.videos.join("a.mp4"), "another recording").unwrap();
    a.arm();
    a.ui.click("consent-allow");
    let mut got = None;
    a.pump(|_| {
        got = got.take().or_else(|| reply.try_recv().ok());
        got.is_some()
    });
    assert_eq!(got, Some(Err(recorder::app::agent::CHANGED.to_string())));
    assert!(a.videos.join("a.mp4").exists());
}

/// A change from an agent goes the same way as the user's own: the page and settings.json follow, and turning the
/// webcam on waits for the click.
#[gpui::test]
fn an_agents_settings_change_is_saved_and_capture_waits_for_the_click(cx: &mut TestAppContext) {
    let mut a = agent(cx, "set-settings", false);
    let patch = |v: serde_json::Value| Request::SetSettings(serde_json::from_value(v).unwrap());
    let rx = a.ask(patch(serde_json::json!({"fps": 30, "clicks": true})));
    a.pump(|_| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let saved = Settings::load(&a.ui.fx.path);
    assert_eq!((saved.fps, saved.clicks), (30, true));

    let rx = a.ask(patch(serde_json::json!({"webcam": true})));
    assert!(a.open(), "asked first");
    assert!(!a.ui.get(|s| s.settings().webcam));
    a.arm();
    a.ui.press("escape");
    assert_eq!(rx.try_recv(), Ok(Err(DENIED.into())));
    assert!(!a.ui.get(|s| s.settings().webcam));
}

/// A phone can change the audio while the question is open: the recording takes what the question showed.
#[gpui::test]
fn a_start_records_the_audio_the_question_showed(cx: &mut TestAppContext) {
    let mut a = agent(cx, "agent-audio", false);
    // an agent start needs the strip; the real one exists only on Windows
    a.ui.cx.update(|_, _| recorder::app::indicator::fake::install());
    let (start_engine, counts) = testkit::engine();
    let state = a.ui.fx.state.clone();
    a.ui.cx.update(|_, cx| {
        host::with_host(&state, cx, |h, _| {
            let consent = h.read(|s| s.agents.consent.clone());
            let ctx = Ctx::with_engine(start_engine, testkit::no_persist);
            let d = Dispatcher::new(ctx.clone(), Box::new(Asker(consent)), names::list, names::info);
            h.0.borrow_mut().rec = ctx;
            h.0.borrow_mut().agents.dispatcher = Some(Rc::new(d));
        })
    });
    let shown = a.ui.get(|s| s.settings().audio);
    let other = if shown == AudioSource::Mic { AudioArg::System } else { AudioArg::Mic };
    let _reply = a.ask(start());
    let patch: SettingsPatch = serde_json::from_value(serde_json::json!({ "audio": other })).expect("patch");
    a.ui.cx.update(|_, cx| host::with_host(&state, cx, |h, _| h.apply_patch(&patch, &[])).expect("applied"));
    assert_ne!(a.ui.get(|s| s.settings().audio), shown, "the phone changed it");
    a.arm();
    a.ui.click("consent-allow");
    a.pump(|_| counts.starts() == 1);
    assert_eq!(counts.last_settings().expect("started").audio, shown);
}
