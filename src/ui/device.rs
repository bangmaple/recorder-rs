//! Slint's side of the device recording dialog (T8, `recorder::app::devices`): saves `device_video` / `device_audio` /
//! `device_format` on OK.

use super::settings::{stash, stash_mut};
use crate::{App, DeviceState, SelectItem};
use recorder::app::devices::{DevicePicker, DevicePost};
#[cfg(test)]
pub use recorder::app::devices::Deps;
use recorder::capture::dshow::{PREVIEW_H, PREVIEW_W};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
// what the tests name through `super::*`
#[cfg(test)]
use recorder::app::devices::Rgba;
#[cfg(test)]
use recorder::capture::dshow::{DevEntry, DevKind};
#[cfg(test)]
use recorder::settings::DevFmt;
#[cfg(test)]
use std::sync::atomic::AtomicBool;

thread_local! {
    static STATE: RefCell<DevicePicker> = RefCell::new(DevicePicker::default());
    static SAVED: RefCell<Option<Rc<dyn Fn(&App)>>> = RefCell::new(None);
}

#[cfg(test)]
pub fn set_deps(d: Deps) {
    STATE.with(|s| s.borrow_mut().deps = d);
}

#[cfg(test)]
fn next_gen() -> u64 {
    STATE.with(|s| s.borrow_mut().next_gen())
}

#[cfg(test)]
fn kill_flag() -> Arc<std::sync::atomic::AtomicBool> {
    STATE.with(|s| s.borrow().kill_flag())
}

fn items(v: &[String]) -> ModelRc<SelectItem> {
    let v: Vec<SelectItem> = v.iter().map(|l| SelectItem { value: l.as_str().into(), label: l.as_str().into() }).collect();
    ModelRc::new(VecModel::from(v))
}

/// The friendly name of the saved video device, once a listing or OK has seen it.
pub fn shown_name() -> Option<String> {
    STATE.with(|s| s.borrow().name.clone())
}

fn post(ui: &App) -> DevicePost {
    let weak = Mutex::new(ui.as_weak());
    Arc::new(move |ev| {
        let weak = weak.lock().unwrap_or_else(|e| e.into_inner());
        weak.upgrade_in_event_loop(move |ui| {
            let (saved, post) = (stash(), post(&ui));
            with(&ui, |p| p.apply(ev, &saved, &post));
        })
        .is_ok()
    })
}

/// Runs `f` on the picker with the dialog's current values, then draws what it says.
fn with<R>(ui: &App, f: impl FnOnce(&mut DevicePicker) -> R) -> R {
    let st = ui.global::<DeviceState>();
    let (r, changes) = STATE.with(|p| {
        let mut p = p.borrow_mut();
        let m = &mut p.model;
        // the dialog's own controls (and other code closing it) are the truth for these
        m.open = st.get_open();
        m.working = st.get_working();
        m.video_index = st.get_video_index();
        m.format_index = st.get_format_index();
        m.audio_index = st.get_audio_index();
        m.status = st.get_status().into();
        let r = f(&mut p);
        (r, p.take_changes())
    });
    STATE.with(|p| {
        let p = p.borrow();
        let m = &p.model;
        if changes.videos {
            st.set_videos(items(&m.videos));
        }
        if changes.audios {
            st.set_audios(items(&m.audios));
        }
        if changes.formats {
            st.set_formats(items(&m.formats));
        }
        st.set_video_index(m.video_index);
        st.set_format_index(m.format_index);
        st.set_audio_index(m.audio_index);
        if changes.preview {
            if let Some(px) = &m.preview {
                st.set_preview(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(px, PREVIEW_W, PREVIEW_H)));
            }
            st.set_has_preview(m.preview.is_some());
        }
        st.set_status(m.status.as_str().into());
        st.set_working(m.working);
        st.set_open(m.open);
    });
    r
}

/// Wires the dialog callbacks; `saved` persists the settings after OK. Nothing is spawned here.
pub fn wire(ui: &App, saved: impl Fn(&App) + 'static) {
    SAVED.with(|s| *s.borrow_mut() = Some(Rc::new(saved)));
    let st = ui.global::<DeviceState>();
    let w = ui.as_weak();
    st.on_picked(move |row, i| {
        let Some(ui) = w.upgrade() else { return };
        let (saved, post) = (stash(), post(&ui));
        with(&ui, |p| p.picked(row, i, &saved, &post));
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
            with(&ui, DevicePicker::cancel);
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
    let post = post(ui);
    with(ui, |p| p.open(&post));
}

/// OK: saves and closes, unless the picker refuses the device.
fn ok(ui: &App) {
    let Some(c) = with(ui, DevicePicker::ok) else { return };
    stash_mut(|s| {
        s.device_video = Some(c.video);
        s.device_audio = c.audio;
        s.device_format = c.format;
    });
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
