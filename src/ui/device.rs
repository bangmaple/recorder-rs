//! Device recording dialog (T8): lists dshow devices on a worker only when the dialog opens, reads the formats and one
//! still frame of the chosen video device, and saves `device_video` / `device_audio` / `device_format` on OK.

use super::settings::{stash, stash_mut};
use crate::{App, DeviceState, SelectItem};
use recorder::capture::dshow::{self, default_format, preselect_audio, DevEntry, DevKind, PREVIEW_H, PREVIEW_W};
use recorder::engine::ffmpeg::ffmpeg_program;
use recorder::control::activity::sanitize;
use recorder::engine::ffmpeg_args::dshow_input;
use recorder::i18n::tr;
use recorder::settings::DevFmt;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

type Rgba = Result<Vec<u8>, String>;

/// The children the dialog starts; tests swap in fakes.
#[derive(Clone, Copy)]
pub struct Deps {
    pub list: fn(&str, &AtomicBool) -> Result<Vec<DevEntry>, String>,
    pub options: fn(&str, &str, &AtomicBool) -> Result<Vec<DevFmt>, String>,
    pub preview: fn(&str, &str, Option<&DevFmt>, &AtomicBool) -> Rgba,
}

const REAL: Deps = Deps { list: dshow::list_devices, options: dshow::list_options, preview: dshow::preview_rgba };

#[derive(Default)]
struct State {
    videos: Vec<DevEntry>,
    audios: Vec<DevEntry>,
    formats: Vec<DevFmt>,
    /// friendly name of the saved video device, for the summary line
    name: Option<String>,
}

thread_local! {
    static DEPS: Cell<Deps> = const { Cell::new(REAL) };
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// bumped by every listing and device change; a worker result from an older generation is dropped
    static GEN: Cell<u64> = const { Cell::new(0) };
    /// the running worker's kill flag; every new generation sets it, so the old ffmpeg dies at once
    static KILL: RefCell<Arc<AtomicBool>> = RefCell::new(Arc::new(AtomicBool::new(false)));
    static SAVED: RefCell<Option<Rc<dyn Fn(&App)>>> = RefCell::new(None);
}

#[cfg(test)]
pub fn set_deps(d: Deps) {
    DEPS.with(|x| x.set(d));
}

fn label(name: &str) -> String {
    sanitize(name, 80)
}

fn fmt_label(f: &DevFmt) -> String {
    format!("{}×{} · {} fps · {}", f.w, f.h, f.fps, f.codec)
}

fn items(v: impl IntoIterator<Item = String>) -> ModelRc<SelectItem> {
    let v: Vec<SelectItem> = v.into_iter().map(|l| SelectItem { value: l.clone().into(), label: l.into() }).collect();
    ModelRc::new(VecModel::from(v))
}

/// The friendly name of the saved video device, once a listing or OK has seen it.
pub fn shown_name() -> Option<String> {
    STATE.with(|s| s.borrow().name.clone())
}

/// One ffmpeg at a time: a worker holds this from before its first child until its last one is gone.
static SLOT: Mutex<()> = Mutex::new(());

fn next_gen() -> u64 {
    KILL.with(|k| k.replace(Arc::new(AtomicBool::new(false))).store(true, SeqCst));
    GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    })
}

fn kill_flag() -> Arc<AtomicBool> {
    KILL.with(|k| k.borrow().clone())
}

fn current(gen: u64) -> bool {
    GEN.with(Cell::get) == gen
}

/// Wires the dialog callbacks; `saved` persists the settings after OK. Nothing is spawned here.
pub fn wire(ui: &App, saved: impl Fn(&App) + 'static) {
    SAVED.with(|s| *s.borrow_mut() = Some(Rc::new(saved)));
    let st = ui.global::<DeviceState>();
    let w = ui.as_weak();
    st.on_picked(move |row, i| {
        let Some(ui) = w.upgrade() else { return };
        let st = ui.global::<DeviceState>();
        match row {
            0 => {
                st.set_video_index(i);
                load_video(&ui, i, None);
            }
            1 => {
                st.set_format_index(i);
                load_preview(&ui, i);
            }
            _ => st.set_audio_index(i),
        }
    });
    let w = ui.as_weak();
    st.on_refresh(move || {
        if let Some(ui) = w.upgrade() {
            open(&ui);
        }
    });
    let w = ui.as_weak();
    st.on_ok(move || {
        if let Some(ui) = w.upgrade() {
            ok(&ui);
        }
    });
    let w = ui.as_weak();
    st.on_cancel(move || {
        if let Some(ui) = w.upgrade() {
            next_gen();
            ui.global::<DeviceState>().set_open(false);
        }
    });
}

/// A tile or segment picked `m` (app.slint index): Device opens the dialog.
pub fn on_mode(ui: &App, m: i32) {
    if m == 3 {
        open(ui);
    }
}

/// Opens the dialog and lists devices on a worker.
pub fn open(ui: &App) {
    let st = ui.global::<DeviceState>();
    st.set_open(true);
    st.set_working(true);
    st.set_has_preview(false);
    st.set_status(tr("Looking for devices…").as_ref().into());
    let gen = next_gen();
    let deps = DEPS.with(Cell::get);
    let kill = kill_flag();
    let w = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("dshow-list".into())
        .spawn(move || {
            let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
            let r = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.list)(ffmpeg_program(), &kill) };
            let _ = w.upgrade_in_event_loop(move |ui| {
                if current(gen) {
                    listed(&ui, r);
                }
            });
        })
        .is_ok();
    if !spawned {
        st.set_working(false);
        st.set_status(tr("Could not list devices").as_ref().into());
    }
}

fn listed(ui: &App, r: Result<Vec<DevEntry>, String>) {
    let st = ui.global::<DeviceState>();
    let all = match r {
        Ok(a) => a,
        Err(e) => {
            st.set_working(false);
            st.set_status(e.into());
            return;
        }
    };
    let (videos, audios): (Vec<DevEntry>, Vec<DevEntry>) = all.into_iter().partition(|e| e.kind == DevKind::Video);
    let saved = stash();
    let vi = saved.device_video.as_ref().and_then(|a| videos.iter().position(|v| &v.alt == a));
    st.set_videos(items(videos.iter().map(|v| label(&v.name))));
    st.set_audios(items(std::iter::once(tr("None").into_owned()).chain(audios.iter().map(|a| label(&a.name)))));
    st.set_formats(items([]));
    st.set_format_index(-1);
    let ai = saved.device_audio.as_ref().and_then(|a| audios.iter().position(|x| &x.alt == a));
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.name = vi.map(|i| label(&videos[i].name));
        s.videos = videos;
        s.audios = audios;
        s.formats.clear();
    });
    if STATE.with(|s| s.borrow().videos.is_empty()) {
        st.set_video_index(-1);
        st.set_audio_index(0);
        st.set_working(false);
        st.set_status(tr("No capture device found. Connect one and press Refresh").as_ref().into());
        return;
    }
    let i = vi.unwrap_or(0) as i32;
    st.set_video_index(i);
    load_video(ui, i, ai.map(|a| a as i32 + 1));
}

/// Device `i` chosen: its audio partner, then formats and a still frame on a worker.
fn load_video(ui: &App, i: i32, audio: Option<i32>) {
    let st = ui.global::<DeviceState>();
    let Some(v) = STATE.with(|s| s.borrow().videos.get(i.max(0) as usize).cloned()) else { return };
    let a = audio.unwrap_or_else(|| STATE.with(|s| preselect_audio(&v.name, &s.borrow().audios)).map_or(0, |x| x as i32 + 1));
    st.set_audio_index(a);
    st.set_has_preview(false);
    if let Err(e) = dshow_input(&v.alt, None) {
        st.set_working(false);
        st.set_status(format!("{} ({e})", tr("This device cannot be used; pick another one")).into());
        return;
    }
    st.set_working(true);
    st.set_status(tr("Reading the device…").as_ref().into());
    let saved_fmt = stash().device_format.filter(|_| stash().device_video.as_deref() == Some(v.alt.as_str()));
    let gen = next_gen();
    let deps = DEPS.with(Cell::get);
    let kill = kill_flag();
    let w = ui.as_weak();
    let _ = std::thread::Builder::new().name("dshow-options".into()).spawn(move || {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let formats = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.options)(ffmpeg_program(), &v.alt, &kill) };
        let pick = formats.as_ref().ok().and_then(|f| saved_fmt.filter(|s| f.contains(s)).or_else(|| default_format(f)));
        let png = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.preview)(ffmpeg_program(), &v.alt, pick.as_ref(), &kill).and_then(|p| decode(&p)) };
        let _ = w.upgrade_in_event_loop(move |ui| {
            if !current(gen) {
                return;
            }
            let st = ui.global::<DeviceState>();
            let f = formats.unwrap_or_default();
            st.set_formats(items(f.iter().map(fmt_label)));
            st.set_format_index(pick.and_then(|p| f.iter().position(|x| *x == p)).map_or(-1, |x| x as i32));
            STATE.with(|s| s.borrow_mut().formats = f);
            shown(&ui, png);
        });
    });
}

fn load_preview(ui: &App, fi: i32) {
    let st = ui.global::<DeviceState>();
    let (v, f) = STATE.with(|s| {
        let s = s.borrow();
        (s.videos.get(st.get_video_index().max(0) as usize).cloned(), s.formats.get(fi.max(0) as usize).cloned())
    });
    let Some(v) = v else { return };
    st.set_working(true);
    let gen = next_gen();
    let deps = DEPS.with(Cell::get);
    let kill = kill_flag();
    let w = ui.as_weak();
    let _ = std::thread::Builder::new().name("dshow-preview".into()).spawn(move || {
        let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let png = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.preview)(ffmpeg_program(), &v.alt, f.as_ref(), &kill).and_then(|p| decode(&p)) };
        let _ = w.upgrade_in_event_loop(move |ui| {
            if current(gen) {
                shown(&ui, png);
            }
        });
    });
}

fn shown(ui: &App, png: Result<SharedPixelBuffer<Rgba8Pixel>, String>) {
    let st = ui.global::<DeviceState>();
    st.set_working(false);
    match png {
        Ok(px) => {
            st.set_preview(Image::from_rgba8(px));
            st.set_has_preview(true);
            st.set_status("".into());
        }
        Err(e) => {
            st.set_has_preview(false);
            st.set_status(e.into());
        }
    }
}

fn decode(rgba: &[u8]) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    if rgba.len() != (PREVIEW_W * PREVIEW_H * 4) as usize {
        return Err("bad preview frame".into()); // tr
    }
    Ok(SharedPixelBuffer::clone_from_slice(rgba, PREVIEW_W, PREVIEW_H))
}

/// OK: refuses a device whose name ffmpeg cannot take (visible message, dialog stays), else saves and closes.
fn ok(ui: &App) {
    let st = ui.global::<DeviceState>();
    let (v, a, f) = STATE.with(|s| {
        let s = s.borrow();
        let a = st.get_audio_index();
        (
            s.videos.get(st.get_video_index().max(0) as usize).cloned(),
            if a > 0 { s.audios.get(a as usize - 1).cloned() } else { None },
            s.formats.get(st.get_format_index().max(0) as usize).cloned().filter(|_| st.get_format_index() >= 0),
        )
    });
    let Some(v) = v else { return };
    if dshow_input(&v.alt, a.as_ref().map(|a| a.alt.as_str())).is_err() {
        st.set_status(tr("This device cannot be used; pick another one").as_ref().into());
        return;
    }
    stash_mut(|s| {
        s.device_video = Some(v.alt.clone());
        s.device_audio = a.map(|a| a.alt);
        s.device_format = f;
    });
    STATE.with(|s| s.borrow_mut().name = Some(label(&v.name)));
    next_gen();
    st.set_open(false);
    ui.set_record_mode(3);
    if let Some(saved) = SAVED.with(|s| s.borrow().clone()) {
        saved(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::{fake, start_from, stop_from, Ctx, Origin, StartFn};
    use super::super::test_support;
    use super::*;
    use recorder::engine::{CaptureSource, Recorder};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use slint::Model;
    use std::sync::{Arc, Mutex};

    static LISTS: AtomicUsize = AtomicUsize::new(0);

    fn e(name: &str, alt: &str, kind: DevKind) -> DevEntry {
        DevEntry { name: name.into(), alt: alt.into(), kind }
    }
    fn list(_: &str, _: &AtomicBool) -> Result<Vec<DevEntry>, String> {
        LISTS.fetch_add(1, SeqCst);
        Ok(vec![
            e("Cam Link 4K", "@v1", DevKind::Video),
            e("Bad \u{202e}Cam", "@bad:alt", DevKind::Video),
            e("Mic", "@a0", DevKind::Audio),
            e("Digital Audio (Cam Link 4K)", "@a1", DevKind::Audio),
        ])
    }
    fn options(_: &str, _: &str, _: &AtomicBool) -> Result<Vec<DevFmt>, String> {
        Ok(vec![DevFmt { w: 3840, h: 2160, fps: 30, codec: "mjpeg".into() }, DevFmt { w: 1920, h: 1080, fps: 60, codec: "mjpeg".into() }])
    }
    fn preview(_: &str, _: &str, _: Option<&DevFmt>, _: &AtomicBool) -> Rgba {
        Ok(vec![0; (PREVIEW_W * PREVIEW_H * 4) as usize])
    }
    const FAKE: Deps = Deps { list, options, preview };

    fn app() -> App {
        test_support::install_platform();
        set_deps(FAKE);
        let ui = App::new().expect("app");
        wire(&ui, |_| {});
        ui
    }

    #[test]
    fn enumeration_only_on_dialog_open() {
        let _g = test_support::pump_lock();
        let before = LISTS.load(SeqCst);
        let ui = app();
        ui.set_page(0);
        on_mode(&ui, 1);
        test_support::pump();
        assert_eq!(LISTS.load(SeqCst), before, "no listing at startup, on Home or for other modes");
        on_mode(&ui, 3);
        let st = ui.global::<DeviceState>();
        fake::pump_until(|| !st.get_working());
        assert_eq!(LISTS.load(SeqCst), before + 1);
        assert!(st.get_open() && st.get_has_preview(), "{}", st.get_status());
        assert_eq!((st.get_video_index(), st.get_format_index(), st.get_audio_index()), (0, 1, 2), "1080p60 default, Cam Link audio");
    }

    #[test]
    fn unusable_name_is_refused_visibly_and_ok_saves() {
        let _g = test_support::pump_lock();
        let ui = app();
        let st = ui.global::<DeviceState>();
        open(&ui);
        fake::pump_until(|| !st.get_working());
        st.set_video_index(1);
        st.invoke_picked(0, 1);
        assert!(!st.get_status().is_empty());
        st.invoke_ok();
        assert!(st.get_open(), "refused at selection time");
        assert!(stash().device_video.as_deref() != Some("@bad:alt"));
        let label = st.get_videos().row_data(1).unwrap().label.to_string();
        assert!(!label.contains('\u{202e}'), "{label}");
        st.set_video_index(0);
        st.invoke_picked(0, 0);
        fake::pump_until(|| !st.get_working());
        st.invoke_ok();
        assert!(!st.get_open());
        let s = stash();
        assert_eq!((s.device_video.as_deref(), s.device_audio.as_deref(), s.device_format.map(|f| f.fps)), (Some("@v1"), Some("@a1"), Some(60)));
        assert_eq!((ui.get_record_mode(), shown_name().as_deref()), (3, Some("Cam Link 4K")));
    }

    #[test]
    fn new_generation_sets_the_old_kill_flag_and_stale_name_is_dropped() {
        let _g = test_support::pump_lock();
        let old = kill_flag();
        next_gen();
        assert!(old.load(SeqCst) && !kill_flag().load(SeqCst));
        let ui = app();
        stash_mut(|s| s.device_video = Some("@gone".into()));
        STATE.with(|s| s.borrow_mut().name = Some("Stale".into()));
        let st = ui.global::<DeviceState>();
        open(&ui);
        fake::pump_until(|| !st.get_working());
        assert_eq!((shown_name(), st.get_video_index()), (None, 0));
    }

    struct Quiet;
    impl Recorder for Quiet {
        fn stop(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
        fn alive(&self) -> bool {
            true
        }
        fn info(&self) -> String {
            "fake".into()
        }
    }

    #[test]
    fn rec_in_device_mode_passes_device_source() {
        let _g = test_support::pump_lock();
        let (ui, _, _) = fake::app();
        set_deps(FAKE);
        wire(&ui, |_| {});
        let seen = Arc::new(Mutex::new(None));
        let s2 = seen.clone();
        let start: StartFn = Arc::new(move |s, _| {
            *s2.lock().unwrap() = Some(s.source.clone());
            Ok(Box::new(Quiet) as Box<dyn Recorder>)
        });
        let ctx = Ctx::with_engine(start, |_| Ok(false));
        ui.set_record_mode(3);
        stash_mut(|s| (s.device_video, s.device_audio, s.device_format) = (None, None, None));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        assert!(ui.global::<DeviceState>().get_open() && !ui.get_status().is_empty(), "no device yet: the dialog opens with a status");
        assert!(seen.lock().unwrap().is_none());
        fake::pump_until(|| !ui.global::<DeviceState>().get_working());
        ui.global::<DeviceState>().set_open(false);
        stash_mut(|s| (s.device_video, s.device_audio) = (Some("@v1".into()), Some("@a1".into())));
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert_eq!(*seen.lock().unwrap(), Some(CaptureSource::Device { video: "@v1".into(), audio: Some("@a1".into()), fmt: None }));
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
    }
}
