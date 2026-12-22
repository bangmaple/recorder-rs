//! The Slint side of the overlays and the webcam preview; the logic is `recorder::app::overlay`.

#[cfg(test)]
pub use recorder::app::overlay::*;

pub mod webcam {
    pub use recorder::app::overlay::webcam::*;

    use crate::ui::settings;
    use crate::App;
    use recorder::capture::webcam::CAMERA_UNAVAILABLE;
    use recorder::i18n::trf;
    use recorder::settings::Settings;
    use slint::ComponentHandle;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;

    /// Status-line reporter for camera failures, posted to the UI thread.
    pub fn fail_to_status(ui: &App) -> Fail {
        let w = ui.as_weak();
        Arc::new(move |e: String| {
            let _ = w.upgrade_in_event_loop(move |ui| crate::ui::set_status(&ui, trf(CAMERA_UNAVAILABLE, &[&e])));
        })
    }

    thread_local! {
        static TIMER: slint::Timer = slint::Timer::default();
        static SAVED: RefCell<Option<Rc<dyn Fn(&App)>>> = RefCell::new(None);
    }

    impl CamHost for App {
        fn recording(&self) -> bool {
            self.get_recording()
        }
        fn settings(&self) -> Settings {
            settings::read_settings(self)
        }
        fn webcam_on(&self) -> bool {
            self.get_webcam()
        }
        fn set_status(&self, s: String) {
            crate::ui::set_status(self, s);
        }
        fn found_camera(&self, alt: String) {
            settings::stash_mut(|s| s.webcam_device = Some(alt));
            self.set_camera_present(true);
        }
        fn no_camera(&self, present: bool) {
            self.set_webcam(false);
            self.set_camera_present(present);
        }
        fn save(&self) {
            if let Some(f) = SAVED.with(|s| s.borrow().clone()) {
                f(self);
            }
        }
        fn fail(&self) -> Fail {
            fail_to_status(self)
        }
        fn post(&self) -> Post {
            let w = self.as_weak();
            Arc::new(move |job: Job| w.upgrade_in_event_loop(move |ui| job(&ui)).is_ok())
        }
        fn every_250ms(&self, expire: Box<dyn Fn() -> bool>) {
            TIMER.with(|t| {
                t.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
                    if expire() {
                        TIMER.with(|t| t.stop());
                    }
                })
            });
        }
    }

    /// `saved` persists the settings after the lookup changed them. Nothing is spawned here.
    pub fn wire(ui: &App, saved: impl Fn(&App) + 'static) {
        SAVED.with(|s| *s.borrow_mut() = Some(Rc::new(saved)));
        let w = ui.as_weak();
        ui.on_webcam_preview(move || {
            if let Some(ui) = w.upgrade() {
                preview(&ui);
            }
        });
    }

    #[cfg(test)]
    mod tests {
        use crate::ui::record::{fake as rec, start_from, stop_from};
        use crate::ui::settings::{read_settings, stash_mut};
        use crate::ui::{session_hooks, test_support};
        use super::fake::*;
        use super::*;
        use std::cell::Cell;
        use std::sync::atomic::Ordering::SeqCst;
        use std::time::Instant;
        use recorder::control::policy::Origin;
        use recorder::engine::CaptureSource;
        use recorder::settings::Settings;

        fn wait(mut done: impl FnMut() -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < end, "timed out");
                test_support::pump();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn cam(src: CaptureSource) -> Settings {
            Settings { webcam: true, webcam_device: Some("@device_pnp_cam".into()), source: src, ..Settings::default() }
        }

        #[test]
        fn camera_child_only_while_recording_or_preview() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_running();
            let (ui, _, _) = rec::app();
            assert_eq!(LIVE.load(SeqCst), 0, "idle");
            session_hooks::started(&ui, &cam(CaptureSource::Fullscreen), Origin::User);
            wait(|| LIVE.load(SeqCst) == 1);
            session_hooks::stopped(&ui);
            assert_eq!(LIVE.load(SeqCst), 0, "after stop");
            session_hooks::started(&ui, &cam(CaptureSource::Area { hmonitor: 0, crop: [0; 4] }), Origin::User);
            wait(|| LIVE.load(SeqCst) == 1);
            session_hooks::stopped(&ui);
            assert_eq!(LIVE.load(SeqCst), 0);
            let before = SPAWNS.load(SeqCst);
            for (s, o) in [
                (cam(CaptureSource::Window { hwnd: 1 }), Origin::User),
                (cam(CaptureSource::Device { video: "@v".into(), audio: None, fmt: None }), Origin::User),
                (cam(CaptureSource::Fullscreen), Origin::Agent),
                (cam(CaptureSource::Fullscreen), Origin::Meeting),
                (cam(CaptureSource::Fullscreen), Origin::Game),
                (Settings { webcam: false, ..cam(CaptureSource::Fullscreen) }, Origin::User),
            ] {
                session_hooks::started(&ui, &s, o);
                std::thread::sleep(Duration::from_millis(50));
                assert_eq!(LIVE.load(SeqCst), 0, "{:?} {o:?}", s.source);
                session_hooks::stopped(&ui);
            }
            assert_eq!(SPAWNS.load(SeqCst), before, "never spawned");
            // preview: 10 s, ends by itself; a recording start ends it too
            stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
            assert!(!ui.get_webcam(), "the preview does not need the toggle (spec F6: its own button)");
            preview(&ui);
            wait(|| LIVE.load(SeqCst) == 1);
            session_hooks::started(&ui, &Settings::default(), Origin::User);
            assert_eq!(LIVE.load(SeqCst), 0, "recording start ends the preview");
            session_hooks::stopped(&ui);
            stash_mut(|s| *s = Settings::default());
        }

        /// Privacy: no camera while paused; it comes back on resume and goes at the final stop.
        #[test]
        fn pause_stops_the_camera_and_resume_restarts_it() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_running();
            let (ui, _, _) = rec::app();
            session_hooks::started(&ui, &cam(CaptureSource::Fullscreen), Origin::User);
            wait(|| LIVE.load(SeqCst) == 1);
            session_hooks::paused();
            assert_eq!(LIVE.load(SeqCst), 0, "camera off while paused");
            session_hooks::resumed(&ui);
            wait(|| LIVE.load(SeqCst) == 1);
            session_hooks::paused();
            session_hooks::stopped(&ui);
            assert_eq!(LIVE.load(SeqCst), 0);
            session_hooks::resumed(&ui); // after the stop: nothing to restart
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(LIVE.load(SeqCst), 0, "no camera after the final stop");
        }

        #[test]
        fn preview_child_killed_after_10_s() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_running();
            let (ui, _, _) = rec::app();
            stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
            let t0 = Instant::now();
            start_preview(&ui, t0);
            wait(|| LIVE.load(SeqCst) == 1);
            assert!(!preview_expire(t0 + Duration::from_secs(9)));
            let spawns = SPAWNS.load(SeqCst);
            start_preview(&ui, t0 + Duration::from_secs(9)); // second click restarts the 10 s
            assert_eq!(SPAWNS.load(SeqCst), spawns, "the second click spawns no new child");
            assert!(!preview_expire(t0 + Duration::from_secs(18)), "restarted");
            assert_eq!(LIVE.load(SeqCst), 1);
            assert!(preview_expire(t0 + Duration::from_secs(19)));
            assert_eq!(LIVE.load(SeqCst), 0, "killed after 10 s");
            ui.set_recording(true);
            preview(&ui);
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(LIVE.load(SeqCst), 0, "no preview while recording");
            stash_mut(|s| *s = Settings::default());
        }

        #[test]
        fn camera_failure_keeps_recording() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_exiting();
            let (ui, ctx, _) = rec::app();
            ui.set_webcam(true);
            stash_mut(|s| s.webcam_device = Some("@device_pnp_cam".into()));
            start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
            wait(|| ui.get_status().starts_with("Camera unavailable:"));
            assert!(ui.get_recording(), "the screen recording goes on");
            assert!(ui.get_status().contains(recorder::capture::dshow::BLOCKED), "known dshow cause: {}", ui.get_status());
            stop_from(&ui, &ctx).unwrap();
            wait(|| !ui.get_recording() && !ui.get_busy());
            use_running();
            stash_mut(|s| *s = Settings::default());
        }

        #[test]
        fn no_dshow_spawn_at_startup() {
            let _l = test_support::lang_lock();
            let _g = test_support::pump_lock();
            set_list(list_cam);
            let lists = LISTS.load(SeqCst);
            let (ui, _, _) = rec::app();
            let dir = std::env::temp_dir().join(format!("recorder-rs-webcam-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("settings.json");
            Settings { webcam: true, ..Settings::default() }.save(&path).unwrap();
            crate::ui::settings::load_from(&ui, &path);
            crate::ui::settings::wire_at(&ui, None, path.clone());
            assert!(ui.get_webcam());
            std::thread::sleep(Duration::from_millis(50));
            test_support::pump();
            assert_eq!(LISTS.load(SeqCst), lists, "no listing at startup");
            // the user's switch-on looks for a camera, once
            ui.set_webcam(false);
            ui.invoke_settings_changed();
            ui.set_webcam(true);
            ui.invoke_settings_changed();
            wait(|| read_settings(&ui).webcam_device.is_some());
            assert_eq!(LISTS.load(SeqCst), lists + 1);
            assert_eq!(Settings::load_with_report(&path).0.webcam_device.as_deref(), Some("@device_pnp_cam"), "saved");
            stash_mut(|s| *s = Settings::default());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn lookup_finishing_after_rec_starts_no_preview() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_running();
            set_list(list_cam);
            let (ui, _, _) = rec::app();
            stash_mut(|s| *s = Settings::default());
            let spawns = SPAWNS.load(SeqCst);
            preview(&ui); // no camera known: lookup on a worker, preview on its result
            ui.set_recording(true); // REC pressed before the result reaches the UI thread
            wait(|| read_settings(&ui).webcam_device.is_some());
            std::thread::sleep(Duration::from_millis(50));
            test_support::pump();
            assert_eq!(SPAWNS.load(SeqCst), spawns, "no camera child while recording");
            assert_eq!(LIVE.load(SeqCst), 0);
            start_preview(&ui, Instant::now()); // the guard sits in start_preview too
            assert_eq!(SPAWNS.load(SeqCst), spawns);
            stop_preview();
            stash_mut(|s| *s = Settings::default());
        }


        #[test]
        fn preview_refused_when_device_mode_uses_the_camera() {
            let _o = test_support::overlay_lock();
            let _g = test_support::pump_lock();
            use_running();
            let (ui, _, _) = rec::app();
            stash_mut(|s| {
                s.webcam_device = Some("@device_pnp_cam".into());
                s.device_video = Some("@device_pnp_cam".into());
            });
            ui.set_record_mode(3); // Device
            let spawns = SPAWNS.load(SeqCst);
            preview(&ui);
            assert_eq!(ui.get_status(), recorder::capture::webcam::CAMERA_IN_USE_AS_SOURCE);
            assert_eq!(SPAWNS.load(SeqCst), spawns, "not opened twice");
            ui.set_status("".into());
            ui.set_webcam(true);
            on_settings(&ui); // the toggle path tells too
            assert_eq!(ui.get_status(), recorder::capture::webcam::CAMERA_IN_USE_AS_SOURCE);
            stash_mut(|s| *s = Settings::default());
        }



        #[test]
        fn app_exit_cancels_the_lookup() {
            let _g = test_support::pump_lock();
            set_list(list_waits_for_cancel);
            let (ui, _, _) = rec::app();
            stash_mut(|s| *s = Settings::default());
            ui.set_webcam(true);
            on_settings(&ui);
            wait(|| LIST_RUNNING.load(SeqCst));
            session_hooks::exit();
            wait(|| !LIST_RUNNING.load(SeqCst));
        }

        #[test]
        fn no_camera_found_reverts_toggle() {
            let _g = test_support::pump_lock();
            set_list(list_none);
            let (ui, _, _) = rec::app();
            let saves = Rc::new(Cell::new(0));
            let n = saves.clone();
            wire(&ui, move |_| n.set(n.get() + 1));
            stash_mut(|s| *s = Settings::default());
            ui.set_webcam(true);
            on_settings(&ui);
            wait(|| !ui.get_webcam());
            assert!(!ui.get_camera_present());
            assert_eq!(ui.get_status(), "No camera found");
            assert_eq!(saves.get(), 1, "the reverted toggle is saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::{fake, start_from, stop_from};
    use super::super::session_hooks;
    use super::super::test_support;
    use super::*;
    use recorder::control::policy::Origin;
    use recorder::settings::Settings;

    #[test]
    fn no_overlay_thread_when_all_off_or_game() {
        let _o = test_support::overlay_lock();
        let _g = test_support::pump_lock();
        let (ui, ctx, _) = fake::app();
        for (clicks, origin, want) in [(false, Origin::User, false), (true, Origin::Game, false), (true, Origin::User, true)] {
            ui.set_clicks(clicks);
            let s = Settings { clicks, ..Settings::default() };
            session_hooks::started(&ui, &s, origin);
            assert_eq!(running(), want, "clicks={clicks} {origin:?}");
            session_hooks::stopped(&ui);
            assert!(!running(), "after stop");
        }
        // the real start path
        ui.set_clicks(true);
        start_from(&ui, &ctx, Origin::User, None, None, None).unwrap();
        fake::pump_until(|| ui.get_recording());
        assert!(running());
        stop_from(&ui, &ctx).unwrap();
        fake::pump_until(|| !ui.get_recording() && !ui.get_busy());
        assert!(!running());
    }
}
