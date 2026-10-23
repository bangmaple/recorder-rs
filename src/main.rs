use recorder::engine::{self, Recorder};
use recorder::settings::{ensure_output_dir, file_name, AudioSource, Codec, Engine, Quality, Settings};
use slint::{SharedString, Timer, TimerMode, Weak};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use windows::core::{w, PCWSTR};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F12};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

slint::include_modules!();

const ENGINES: [Engine; 2] = [Engine::Ffmpeg, Engine::Native];
const AUDIOS: [AudioSource; 4] = [AudioSource::None, AudioSource::System, AudioSource::Mic, AudioSource::Both];
const CODECS: [Codec; 2] = [Codec::Hevc, Codec::H264];
const QUALITIES: [Quality; 3] = [Quality::Small, Quality::Balanced, Quality::High];

fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

fn pick<T: Copy>(all: &[T], i: i32) -> T {
    all[(i.max(0) as usize).min(all.len() - 1)]
}

fn apply_settings(ui: &App, s: &Settings) {
    ui.set_engine_index(index_of(&ENGINES, &s.engine));
    ui.set_audio_index(index_of(&AUDIOS, &s.audio));
    ui.set_codec_index(index_of(&CODECS, &s.codec));
    ui.set_quality_index(index_of(&QUALITIES, &s.quality));
    ui.set_fps_index(if s.fps == 30 { 0 } else { 1 });
    ui.set_out_dir(s.output_dir.to_string_lossy().as_ref().into());
    ui.set_auto_play(s.auto_play);
}

fn read_settings(ui: &App) -> Settings {
    Settings {
        engine: pick(&ENGINES, ui.get_engine_index()),
        audio: pick(&AUDIOS, ui.get_audio_index()),
        codec: pick(&CODECS, ui.get_codec_index()),
        quality: pick(&QUALITIES, ui.get_quality_index()),
        fps: if ui.get_fps_index() == 0 { 30 } else { 60 },
        output_dir: PathBuf::from(ui.get_out_dir().as_str()),
        auto_play: ui.get_auto_play(),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Rec = Box<dyn Recorder>;

/// `busy` gates the UI (cleared on the UI thread); `working` marks a live worker so shutdown can wait for it.
#[derive(Clone, Default)]
struct Ctx {
    rec: Arc<Mutex<Option<Rec>>>,
    busy: Arc<AtomicBool>,
    working: Arc<AtomicBool>,
    session: Arc<Mutex<Option<(Instant, PathBuf)>>>,
}

fn set_status(ui: &App, s: impl Into<SharedString>) {
    ui.set_status(s.into());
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
            let s = read_settings(ui);
            let path = s.output_dir.join(file_name(SystemTime::now()));
            std::thread::spawn(move || {
                let res = ensure_output_dir(&s.output_dir)
                    .and_then(|_| engine::start(&s, &path))
                    .map(|r| {
                        *lock(&c.rec) = Some(r);
                        path
                    });
                c.working.store(false, SeqCst);
                finish_start(weak, c, res);
            });
        }
    }
}

fn finish_start(weak: Weak<App>, c: Ctx, res: Result<PathBuf, String>) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        match res {
            Ok(path) => {
                *lock(&c.session) = Some((Instant::now(), path.clone()));
                ui.set_elapsed("00:00:00".into());
                ui.set_file_size("0.0".into());
                ui.set_recording(true);
                set_status(&ui, format!("Recording {}", path.display()));
            }
            Err(e) => set_status(&ui, e),
        }
    });
}

fn open_default(path: &std::path::Path) -> Result<(), String> {
    let file: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // ShellExecuteW returns a value > 32 on success.
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as usize > 32 { Ok(()) } else { Err(format!("auto-play failed (ShellExecute code {})", r.0 as usize)) }
}

fn finish_stop(weak: Weak<App>, c: Ctx, res: Result<(), String>) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        c.busy.store(false, SeqCst);
        ui.set_busy(false);
        ui.set_recording(false);
        let session = lock(&c.session).take();
        match (res, session) {
            (Ok(()), Some((_, path))) => {
                let mb = std::fs::metadata(&path).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
                set_status(&ui, format!("Saved {} ({mb:.1} MB)", path.display()));
                if ui.get_auto_play() {
                    if let Err(e) = open_default(&path) {
                        set_status(&ui, format!("Saved {} ({mb:.1} MB); {e}", path.display()));
                    }
                }
            }
            (Err(e), _) => set_status(&ui, e),
            (Ok(()), None) => {}
        }
    });
}

fn tick(ui: &App, c: &Ctx) {
    if let Some((start, path)) = lock(&c.session).as_ref() {
        let s = start.elapsed().as_secs();
        ui.set_elapsed(format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60).into());
        let mb = std::fs::metadata(path).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
        ui.set_file_size(format!("{mb:.1}").into());
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    let settings_path = Settings::default_path();
    apply_settings(&ui, &Settings::load(&settings_path));
    let ctx = Ctx::default();

    {
        let weak = ui.as_weak();
        ui.on_settings_changed(move || {
            if let Some(ui) = weak.upgrade() {
                if let Err(e) = read_settings(&ui).save(&settings_path) {
                    set_status(&ui, e);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let ctx = ctx.clone();
        ui.on_toggle_record(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui, &ctx);
            }
        });
    }

    set_status(&ui, "Ready — F12 to record");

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

    ui.run()?;

    // Closing mid-start/stop: let the worker finish so no ffmpeg child is orphaned.
    let deadline = Instant::now() + Duration::from_secs(30);
    while ctx.working.load(SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let rec = lock(&ctx.rec).take();
    if let Some(rec) = rec {
        let _ = rec.stop();
    }
    Ok(())
}
