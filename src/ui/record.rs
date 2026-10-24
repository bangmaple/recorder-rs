//! Record page glue: start/stop (REC button, F12 poll), the elapsed/size tick, and the shutdown wait.

use super::settings::{effective_dir, persist_settings, read_settings};
use super::set_status;
use super::videos::{refresh_videos, set_active, shell_off_ui, shell_open_worker};
use crate::App;
use recorder::engine::{self, Recorder};
use recorder::settings::{ensure_output_dir, file_name, AfterRecord};
use slint::{ComponentHandle, Timer, TimerMode, Weak};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F12};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Rec = Box<dyn Recorder>;

/// `busy` gates the UI (cleared on the UI thread); `working` marks a live worker so shutdown can wait for it.
#[derive(Clone, Default)]
pub struct Ctx {
    rec: Arc<Mutex<Option<Rec>>>,
    busy: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
    session: Arc<Mutex<Option<(Instant, PathBuf)>>>,
}

impl Ctx {
    /// Closing mid-start/stop: let the worker finish so no ffmpeg child is orphaned.
    pub fn shutdown(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.working.load(SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let rec = lock(&self.rec).take();
        if let Some(rec) = rec {
            let _ = rec.stop();
        }
    }
}

fn toggle(ui: &App, c: &Ctx) {
    if c.busy.swap(true, SeqCst) {
        return;
    }
    ui.set_busy(true);
    let weak = ui.as_weak();
    let c = c.clone();
    let taken = lock(&c.rec).take();
    c.working.store(true, SeqCst);
    match taken {
        Some(rec) => {
            set_status(ui, "Saving…");
            std::thread::spawn(move || {
                let res = rec.stop();
                c.working.store(false, SeqCst);
                finish_stop(weak, c, res);
            });
        }
        None => {
            set_status(ui, "Starting…");
            if let Err(e) = persist_settings(ui) {
                eprintln!("{e}"); // not fatal for recording; the same save is retried on the next change and at exit
            }
            let mut s = read_settings(ui);
            s.output_dir = effective_dir(s.output_dir);
            let path = s.output_dir.join(file_name(SystemTime::now()));
            std::thread::spawn(move || {
                let res = ensure_output_dir(&s.output_dir)
                    .and_then(|_| engine::start(&s, &path))
                    .map(|r| {
                        let info = r.info();
                        *lock(&c.rec) = Some(r);
                        (path, info)
                    });
                c.working.store(false, SeqCst);
                finish_start(weak, c, res);
            });
        }
    }
}

fn finish_start(weak: Weak<App>, c: Ctx, res: Result<(PathBuf, String), String>) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        match res {
            Ok((path, info)) => {
                *lock(&c.session) = Some((Instant::now(), path.clone()));
                set_active(Some(path.clone()));
                ui.set_recording_name(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into());
                ui.set_elapsed("00:00:00".into());
                ui.set_file_size("0.0".into());
                ui.set_recording(true);
                set_status(&ui, format!("Recording {} · {info}", path.display()));
                ui.set_encoder_line(info.into());
            }
            Err(e) => set_status(&ui, e),
        }
    });
}

/// `file_len` is None when the file is missing. A failed stop with a non-empty file is still a usable recording.
fn stop_status(res: &Result<(), String>, path: &std::path::Path, file_len: Option<u64>) -> String {
    let mb = file_len.unwrap_or(0) as f64 / 1e6;
    match (res, file_len) {
        (Ok(()), _) => format!("Saved {} ({mb:.1} MB)", path.display()),
        (Err(e), Some(n)) if n > 0 => format!("Saved {} (ended early: {e})", path.display()),
        (Err(e), _) => e.clone(),
    }
}

fn finish_stop(weak: Weak<App>, c: Ctx, res: Result<(), String>) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        ui.set_recording(false);
        ui.set_recording_name("".into());
        set_active(None);
        let session = lock(&c.session).take();
        let Some((_, path)) = session else {
            if let Err(e) = res {
                set_status(&ui, e);
            }
            return;
        };
        let len = std::fs::metadata(&path).ok().map(|m| m.len());
        set_status(&ui, stop_status(&res, &path, len));
        if len.is_some_and(|n| n > 0) {
            refresh_videos(&ui, Some(path.clone()));
        }
        if res.is_ok() {
            let saved = stop_status(&res, &path, len);
            route_after_record(&ui, read_settings(&ui).after_record, path, saved, super::editor::open_editor_with, play_off_ui);
        }
    });
}

fn play_off_ui(ui: &App, path: PathBuf, saved: String) {
    shell_off_ui(ui, move || {
        shell_open_worker(&path).map_err(|code| format!("{saved}; auto-play failed (ShellExecute code {code})"))
    });
}

/// What a successfully finished recording triggers. `editor` goes through the same entry as Videos > Edit (it asks
/// before replacing an edit that holds unsaved work, and a file that cannot be probed is reported in the status line).
fn route_after_record(
    ui: &App,
    action: AfterRecord,
    path: PathBuf,
    saved: String,
    editor: impl FnOnce(&App, Vec<PathBuf>),
    play: impl FnOnce(&App, PathBuf, String),
) {
    match action {
        AfterRecord::Editor => editor(ui, vec![path]),
        AfterRecord::Play => play(ui, path, saved),
        AfterRecord::Nothing => {}
    }
}

fn tick(ui: &App, c: &Ctx) {
    // Capture died by itself (ffmpeg exited, native worker ended): take the normal stop path so the reason is shown.
    if lock(&c.rec).as_ref().is_some_and(|r| !r.alive()) {
        toggle(ui, c);
        return;
    }
    if let Some((start, path)) = lock(&c.session).as_ref() {
        let s = start.elapsed().as_secs();
        ui.set_elapsed(format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60).into());
        let mb = std::fs::metadata(path).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
        ui.set_file_size(format!("{mb:.1}").into());
    }
}

/// Wires REC, the 500 ms tick and the F12 poll; the returned timers must live as long as the UI runs.
pub fn wire(ui: &App, ctx: &Ctx) -> [Timer; 2] {
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_record(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui, &ctx);
            }
        });
    }

    let timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if let Some(ui) = weak.upgrade() {
                tick(&ui, &ctx);
            }
        });
    }

    // Polled, not registered: RegisterHotKey fails when another process owns F12.
    let key_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        let was_down = Cell::new(false);
        key_timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
            let down = unsafe { GetAsyncKeyState(VK_F12.0 as i32) } as u16 & 0x8000 != 0;
            if down && !was_down.get() {
                if let Some(ui) = weak.upgrade() {
                    toggle(&ui, &ctx);
                }
            }
            was_down.set(down);
        });
    }
    [timer, key_timer]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn after_record_routes_to_exactly_one_opener() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        for (action, want) in [(AfterRecord::Editor, "editor:a.mp4"), (AfterRecord::Play, "play:a.mp4:saved"), (AfterRecord::Nothing, "")] {
            let calls = std::cell::RefCell::new(Vec::new());
            route_after_record(
                &ui,
                action,
                PathBuf::from("a.mp4"),
                "saved".into(),
                |_, p| calls.borrow_mut().push(format!("editor:{}", p[0].display())),
                |_, p, s| calls.borrow_mut().push(format!("play:{}:{s}", p.display())),
            );
            assert_eq!(calls.borrow().join(","), want, "{action:?}");
        }
    }

    #[test]
    fn stop_status_cases() {
        let p = Path::new("a.mp4");
        assert_eq!(stop_status(&Ok(()), p, Some(2_000_000)), "Saved a.mp4 (2.0 MB)");
        let err: Result<(), String> = Err("ffmpeg exited with 1".into());
        assert_eq!(stop_status(&err, p, Some(10)), "Saved a.mp4 (ended early: ffmpeg exited with 1)");
        assert_eq!(stop_status(&err, p, Some(0)), "ffmpeg exited with 1");
        assert_eq!(stop_status(&err, p, None), "ffmpeg exited with 1");
    }
}
