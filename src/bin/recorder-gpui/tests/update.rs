//! The Updates card with a fake release, downloader, installer and relauncher: no network, no file but a temp "exe".

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use gpui::{px, size, TestAppContext};
use recorder::app::update::{Deps, UPDATING};
use recorder::settings::Settings;
use recorder::update::{
    verify::sha256_hex, Asset, Downloader, Installer, Release, ReleaseSource, Relauncher, UpdateError, Verifier,
    EXE_ASSET, SIG_ASSET,
};

use super::Ui;
use crate::{state::Page, update_card};

const BLOB: &[u8] = b"MZ new build";

struct Src(Release);
impl ReleaseSource for Src {
    fn latest(&self) -> Result<Release, UpdateError> {
        Ok(self.0.clone())
    }
}

struct Dl;
impl Downloader for Dl {
    fn fetch(&self, url: &str, _: u64, dest: &Path, _: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        let part = PathBuf::from(format!("{}.part", dest.display()));
        let body = if url.ends_with(EXE_ASSET) { BLOB } else { b"sig" };
        std::fs::write(part, body).unwrap();
        progress(body.len() as u64);
        Ok(url.to_string())
    }
}

struct Trusting;
impl Verifier for Trusting {
    fn verify(&self, _: &[u8], _: &str, _: &str) -> Result<(), UpdateError> {
        Ok(())
    }
    fn verify_read(&self, _: &mut dyn Read, _: &str, _: &str) -> Result<(), UpdateError> {
        Ok(())
    }
}

#[derive(Default)]
struct Counted {
    installs: AtomicUsize,
    relaunches: AtomicUsize,
}
impl Installer for Counted {
    fn install(&self, _: &Path) -> Result<(), UpdateError> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
impl Relauncher for Counted {
    fn relaunch(&self, _: &Path) -> Result<(), UpdateError> {
        self.relaunches.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn open_link(url: &str) {
    OPENED.lock().unwrap().push(url.to_string());
}

fn inline(job: Box<dyn FnOnce() + Send>) -> Result<(), String> {
    job();
    Ok(())
}

fn release(notes: &str) -> Release {
    let base = "https://github.com/o/r/releases/download/v99.0.0";
    let asset = |name: &str, size: u64, digest: Option<String>| Asset { name: name.into(), size, url: format!("{base}/{name}"), digest };
    Release {
        tag: "v99.0.0".into(),
        version: (99, 0, 0),
        notes: notes.into(),
        html_url: "https://github.com/o/r/releases/tag/v99.0.0".into(),
        prerelease: false,
        draft: false,
        assets: vec![
            asset(EXE_ASSET, BLOB.len() as u64, Some(format!("sha256:{}", sha256_hex(BLOB).unwrap()))),
            asset(SIG_ASSET, 3, None),
        ],
    }
}

fn open<'a>(cx: &'a mut TestAppContext, tag: &str, notes: &str) -> (Ui<'a>, Arc<Counted>) {
    let mut ui = Ui::new(cx, tag, Settings { auto_check_updates: false, ..Settings::default() });
    let exe = ui.fx.path.with_file_name("recorder-rs.exe");
    std::fs::write(&exe, b"MZold").unwrap();
    let counted = Arc::new(Counted::default());
    let deps = Deps {
        source: Arc::new(Src(release(notes))),
        dl: Arc::new(Dl),
        verifier: Arc::new(Trusting),
        installer: counted.clone(),
        exe,
        enabled: true,
        tmp: None,
    };
    let (state, relauncher) = (ui.fx.state.clone(), counted.clone());
    ui.cx.update(|_, cx| {
        state.update(cx, |s, _| {
            s.update.deps = Some(deps);
            s.update.spawn = inline;
            s.update.open = open_link;
            s.update.relauncher = relauncher;
        });
        update_card::start(&state, cx);
    });
    ui.cx.simulate_resize(size(px(720.), px(1600.)));
    ui.set(|s, cx| {
        s.page = Page::General;
        cx.notify();
    });
    (ui, counted)
}

fn action(ui: &mut Ui) -> i32 {
    ui.get(|s| s.update.model.as_ref().unwrap().action)
}

fn to_ready(ui: &mut Ui) {
    ui.click("update-main");
    assert_eq!(action(ui), 2);
    ui.click("update-main");
    assert_eq!(action(ui), 3, "{:?}", ui.get(|s| s.update.model.clone()));
}

#[test]
fn tests_never_reach_the_network() {
    use recorder::update::{UPDATE_PUBKEY, UPDATE_REPO};
    assert!(!update_card::production_deps().enabled);
    assert_eq!(UPDATE_REPO, "bangmaple/recorder-rs");
    assert!(UPDATE_PUBKEY.starts_with("RW"));
}

#[gpui::test]
fn check_download_install_then_quit_and_relaunch_once(cx: &mut TestAppContext) {
    let (mut ui, counted) = open(cx, "upd-install", "fixes");
    assert_eq!(action(&mut ui), 1);
    assert!(ui.cx.debug_bounds("update-progress").is_none());
    to_ready(&mut ui);
    ui.click("update-main");
    assert_eq!(counted.installs.load(Ordering::SeqCst), 1);
    assert_eq!(ui.get(|s| s.update_blocked), Some(UPDATING), "recording waits for the restart");
    ui.set(|s, _| {
        s.update_relaunch();
        s.update_relaunch();
    });
    assert_eq!(counted.relaunches.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn install_waits_while_recording_also_by_keyboard(cx: &mut TestAppContext) {
    let (mut ui, counted) = open(cx, "upd-busy", "fixes");
    to_ready(&mut ui);
    ui.set(|s, cx| {
        s.recording = true;
        s.update_refresh(cx);
    });
    ui.click("update-main");
    ui.press("enter space");
    assert_eq!(counted.installs.load(Ordering::SeqCst), 0);
    assert!(ui.get(|s| !s.update.model.as_ref().unwrap().tooltip.is_empty()));
}

#[gpui::test]
fn later_hides_the_version_until_a_manual_check(cx: &mut TestAppContext) {
    let (mut ui, _) = open(cx, "upd-later", "fixes");
    ui.click("update-main");
    ui.click("update-later");
    assert_eq!(ui.saved().update_dismissed_version, "99.0.0");
    assert_eq!(action(&mut ui), 1);
    ui.click("update-main");
    assert_eq!(action(&mut ui), 2, "asked for, so shown again");
}

#[gpui::test]
fn hostile_notes_stay_inside_the_card(cx: &mut TestAppContext) {
    let notes = format!("<b>bold</b>\n{}\n{}", "x".repeat(5000), "y\n".repeat(500));
    let (mut ui, _) = open(cx, "upd-notes", &notes);
    ui.click("update-main");
    let (card, shown) = (ui.at("update-card"), ui.at("update-notes"));
    assert!(shown.size.height <= px(80.) && shown.right() <= card.right() + px(1.), "{shown:?} {card:?}");
    ui.click("update-link");
    assert_eq!(*OPENED.lock().unwrap(), ["https://github.com/o/r/releases/tag/v99.0.0"]);
}

/// Never finishes by itself: the workflow stays busy until it is cancelled.
struct Stuck;
impl recorder::workflow::runner::Exec for Stuck {
    fn exec(
        &self,
        _: &recorder::workflow::Job,
        run: recorder::workflow::runner::Run,
        cancel: &AtomicBool,
        _: &mut dyn FnMut(f64),
    ) -> Result<recorder::workflow::runner::Run, String> {
        for _ in 0..500 {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(run)
    }
}

#[gpui::test]
fn install_waits_while_a_workflow_runs(cx: &mut TestAppContext) {
    let (mut ui, counted) = open(cx, "upd-workflow", "fixes");
    to_ready(&mut ui);
    ui.set(|s, cx| {
        s.runner = recorder::workflow::runner::Runner::new(Arc::new(Stuck));
        s.runner.enqueue(vec![recorder::workflow::Job::Transcribe], PathBuf::from("a.mp4"), Default::default());
        s.update_refresh(cx);
    });
    ui.click("update-main");
    assert_eq!(counted.installs.load(Ordering::SeqCst), 0);
    ui.set(|s, _| s.runner.cancel_all());
}

#[gpui::test]
fn a_changed_video_setting_forgets_the_encoder_of_the_last_recording(cx: &mut TestAppContext) {
    let (mut ui, _) = open(cx, "upd-encoder-line", "fixes");
    ui.set(|s, cx| {
        s.encoder_line = "ffmpeg · hevc_nvenc · 30 fps".into();
        s.edit(cx, |c| c.clicks = !c.clicks);
    });
    assert!(ui.get(|s| !s.encoder_line.is_empty()), "an unrelated setting keeps it");
    ui.set(|s, cx| s.edit(cx, |c| c.codec_index = (c.codec_index + 1) % 2));
    assert_eq!(ui.get(|s| s.encoder_line.clone()), "");
}
