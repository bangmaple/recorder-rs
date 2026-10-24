use recorder::engine::{self, Recorder, CREATE_NO_WINDOW};
use recorder::settings::{ensure_output_dir, file_name, AudioSource, Codec, Engine, Quality, Settings};
use recorder::videos::{self, SortBy, VideoEntry};
use recorder::videos_state::{auto_select_wanted, diff_scan, guard_delete, keep_result, probe_key, remap_dialog, resolve_delete, run_off_thread, DeleteError, ProbeKey, ProbeSlot, ScanDiff};
use slint::{Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use windows::core::{w, PCWSTR};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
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

/// Left status text, e.g. `Fullscreen · 3840×2160 · 60 fps · HEVC`; the size segment is dropped when unknown.
fn summary_text(s: &Settings, size: Option<(u32, u32)>) -> String {
    let codec = match s.codec {
        Codec::Hevc => "HEVC",
        Codec::H264 => "H.264",
    };
    let dims = size.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default();
    format!("Fullscreen{dims} · {} fps · {codec}", s.fps)
}

thread_local! {
    /// What settings.json holds, as far as this process knows (UI thread).
    static SAVED: RefCell<Settings> = RefCell::new(Settings::default());
}

/// Writes the live settings if they differ from what is saved. The output folder text is used by REC the moment
/// it is typed but only committed on Enter or focus loss, so start and exit also call this.
fn persist_settings(ui: &App) -> Result<bool, String> {
    SAVED.with(|s| read_settings(ui).save_if_changed(&Settings::default_path(), &mut s.borrow_mut()))
}

fn refresh_summary(ui: &App, size: Option<(u32, u32)>) {
    ui.set_summary(summary_text(&read_settings(ui), size).into());
}

/// First line of `ffmpeg -version`; blank output counts as not found.
fn version_line(stdout: &str) -> String {
    stdout.lines().next().map(str::trim).filter(|l| !l.is_empty()).unwrap_or("ffmpeg not found").to_string()
}

fn ffmpeg_version() -> String {
    let out = std::process::Command::new("ffmpeg").arg("-version").creation_flags(CREATE_NO_WINDOW).output();
    match out {
        Ok(o) if o.status.success() => version_line(&String::from_utf8_lossy(&o.stdout)),
        _ => "ffmpeg not found".to_string(),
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

/// Opens a file with its default app, or a folder in Explorer; Err carries the ShellExecute code.
fn shell_open(path: &std::path::Path) -> Result<(), usize> {
    let file: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // ShellExecuteW returns a value > 32 on success.
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as usize > 32 { Ok(()) } else { Err(r.0 as usize) }
}

/// `shell_open` for a worker thread: ShellExecute wants COM initialised on the calling thread.
fn shell_open_worker(path: &std::path::Path) -> Result<(), usize> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let r = shell_open(path);
    if com {
        unsafe { CoUninitialize() };
    }
    r
}

/// Runs a possibly slow shell call (network path, cold folder) off the UI thread so F12 and the timers keep running;
/// `Err(message)` goes to the status line.
fn shell_off_ui(ui: &App, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
    let weak = ui.as_weak();
    let started = run_off_thread("shell", work, move |res| {
        if let Err(e) = res {
            let _ = weak.upgrade_in_event_loop(move |ui| set_status(&ui, e));
        }
    });
    if !started {
        set_status(ui, "cannot start the shell worker");
    }
}

const SORTS: [SortBy; 3] = [SortBy::Date, SortBy::Name, SortBy::Size];

/// UI-thread state of the Videos page: the listed entries (in display order) and the selected file.
#[derive(Default)]
struct VideosState {
    /// The one model the page shows; it is updated in place so scroll, hover and the delete dialog survive rescans.
    rows: Rc<VecModel<VideoRow>>,
    entries: Vec<VideoEntry>,
    selected: Option<PathBuf>,
    /// Identity of the file whose details are shown or being probed.
    shown: Option<ProbeKey>,
    /// File to select (and re-probe) when the next scan lands, e.g. the recording that just stopped.
    /// With the selection at the time of the request: if the user picks another file meanwhile, it is left alone.
    pending_select: Option<(PathBuf, Option<PathBuf>)>,
    /// The recording in progress (cannot be deleted; not re-probed while it grows).
    active: Option<PathBuf>,
    /// Files being moved to the Recycle Bin (several deletes can be in flight; each clears only its own mark).
    deleting: HashSet<PathBuf>,
    /// Details probes: one at a time, newest wins.
    probe: ProbeSlot<(PathBuf, ProbeKey)>,
    /// Bumped per scan; a result from an older scan is dropped.
    generation: u64,
}

thread_local! {
    static VIDEOS: RefCell<VideosState> = RefCell::new(VideosState::default());
}

fn sort_by(ui: &App) -> SortBy {
    pick(&SORTS, ui.get_sort_index())
}

fn videos_dir(ui: &App) -> PathBuf {
    effective_dir(PathBuf::from(ui.get_out_dir().as_str()))
}

fn row_of(e: &VideoEntry, deleting: &HashSet<PathBuf>) -> VideoRow {
    let (name, size, date) = videos::row_strings(e);
    VideoRow { name: name.into(), size: size.into(), date: date.into(), deleting: deleting.contains(&e.path) }
}

/// Rewrites the `deleting` flag of the rows whose file entered or left the in-flight set.
fn sync_deleting() {
    let rows = VIDEOS.with(|v| v.borrow().rows.clone());
    let want: Vec<bool> = VIDEOS.with(|v| {
        let v = v.borrow();
        v.entries.iter().map(|e| v.deleting.contains(&e.path)).collect()
    });
    for (i, flag) in want.into_iter().enumerate() {
        if let Some(mut row) = rows.row_data(i) {
            if row.deleting != flag {
                row.deleting = flag;
                rows.set_row_data(i, row);
            }
        }
    }
}

/// Hands the page its model (once, at startup).
fn install_videos_model(ui: &App) {
    ui.set_videos(ModelRc::from(VIDEOS.with(|v| v.borrow().rows.clone())));
}

fn strings_model(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn set_active(path: Option<PathBuf>) {
    VIDEOS.with(|v| v.borrow_mut().active = path);
}

/// Rescans the output folder on a worker thread; `select` (if any) is selected when the result lands.
fn refresh_videos(ui: &App, select: Option<PathBuf>) {
    let dir = videos_dir(ui);
    ui.set_videos_dir(dir.to_string_lossy().as_ref().into());
    let generation = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        if let Some(p) = select {
            v.pending_select = Some((p, v.selected.clone()));
        }
        v.generation += 1;
        v.generation
    });
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("scan".into()).spawn(move || {
        let list = videos::scan(&dir);
        let _ = weak.upgrade_in_event_loop(move |ui| apply_scan(&ui, generation, list));
    });
}

enum Apply {
    Nothing,
    Rows(Vec<(usize, VideoRow)>),
    All(Vec<VideoRow>),
}

/// Applies a scan: rows are rewritten in place when only their data changed, rebuilt only when files came or went.
fn apply_scan(ui: &App, generation: u64, mut list: Vec<VideoEntry>) {
    videos::sort(&mut list, sort_by(ui));
    let update = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        if generation != v.generation {
            return None;
        }
        let selected_now = v.selected.clone();
        let forced = v.pending_select.take().filter(|(_, at)| auto_select_wanted(at.as_deref(), selected_now.as_deref())).map(|(p, _)| p);
        if forced.is_some() {
            v.shown = None; // re-select and re-probe even if it is the same file
        }
        let want = forced.or_else(|| v.selected.clone());
        let apply = match diff_scan(&v.entries, &list) {
            ScanDiff::None => Apply::Nothing,
            ScanDiff::Rows(ix) => Apply::Rows(ix.into_iter().map(|i| (i, row_of(&list[i], &v.deleting))).collect()),
            ScanDiff::Replace => Apply::All(list.iter().map(|e| row_of(e, &v.deleting)).collect()),
        };
        // the open delete dialog follows its file (by name, size and date) through the change
        let dialog = (!matches!(apply, Apply::Nothing) && ui.get_confirm_open())
            .then(|| remap_dialog(&v.entries, &list, ui.get_confirm_name().as_str()));
        if !matches!(apply, Apply::Nothing) {
            v.entries = list;
        }
        Some((apply, want, v.rows.clone(), dialog))
    });
    let Some((apply, want, rows, dialog)) = update else { return };
    match apply {
        Apply::Nothing => {}
        Apply::Rows(r) => r.into_iter().for_each(|(i, row)| rows.set_row_data(i, row)),
        Apply::All(all) => rows.set_vec(all),
    }
    if let Some(idx) = dialog {
        // if the file is gone or was replaced the page closes the dialog
        ui.set_confirm_index(idx.map_or(-1, |i| i as i32));
    }
    select_path(ui, want);
}

/// Points the list selection at `want` (-1 when it is gone) and starts the details probe if the file changed.
fn select_path(ui: &App, want: Option<PathBuf>) {
    let found = VIDEOS.with(|v| {
        let v = v.borrow();
        want.and_then(|p| v.entries.iter().position(|e| e.path == p))
    });
    ui.set_selected_video(found.map_or(-1, |i| i as i32));
    set_selected(ui, found.and_then(|i| entry_at(i as i32)));
}

fn set_selected(ui: &App, entry: Option<VideoEntry>) {
    let key = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        let key = entry.as_ref().map(|e| probe_key(e, v.active.as_deref()));
        v.selected = entry.as_ref().map(|e| e.path.clone());
        if v.shown == key {
            return None;
        }
        v.shown = key.clone();
        Some(key)
    });
    let Some(key) = key else { return };
    ui.set_selected_details(strings_model(Vec::new()));
    let (Some(entry), Some(key)) = (entry, key) else { return };
    request_probe(ui.as_weak(), (entry.path, key));
}

/// One ffprobe at a time (holding Down must not spawn one per row, least of all while recording): a request
/// made while one runs replaces the waiting one, and the newest starts when the running one ends.
fn request_probe(weak: Weak<App>, job: (PathBuf, ProbeKey)) {
    if let Some(job) = VIDEOS.with(|v| v.borrow_mut().probe.request(job)) {
        run_probe(weak, job);
    }
}

fn run_probe(weak: Weak<App>, (path, key): (PathBuf, ProbeKey)) {
    let w = weak.clone();
    let spawned = videos::probe_badges_async(path, move |_, badges| {
        let _ = w.upgrade_in_event_loop(move |ui| {
            let next = VIDEOS.with(|v| v.borrow_mut().probe.finish());
            if let Some(badges) = badges {
                if VIDEOS.with(|v| keep_result(v.borrow().shown.as_ref(), &key)) {
                    ui.set_selected_details(strings_model(badges));
                }
            }
            if let Some(job) = next {
                run_probe(ui.as_weak(), job);
            }
        });
    });
    if !spawned {
        // no thread: free the slot and move on to the waiting request, if any
        if let Some(job) = VIDEOS.with(|v| v.borrow_mut().probe.finish()) {
            run_probe(weak, job);
        }
    }
}

fn entry_at(i: i32) -> Option<VideoEntry> {
    VIDEOS.with(|v| usize::try_from(i).ok().and_then(|i| v.borrow().entries.get(i).cloned()))
}

/// Blank folder field -> default folder; otherwise `create_dir_all("")` and `join` would target the working directory.
fn effective_dir(dir: PathBuf) -> PathBuf {
    if dir.to_string_lossy().trim().is_empty() { Settings::default().output_dir } else { dir }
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
        if res.is_ok() && ui.get_auto_play() {
            let saved = stop_status(&res, &path, len);
            shell_off_ui(&ui, move || {
                shell_open_worker(&path).map_err(|code| format!("{saved}; auto-play failed (ShellExecute code {code})"))
            });
        }
    });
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

fn main() -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    let (loaded, load_report) = Settings::load_with_report(&Settings::default_path());
    SAVED.with(|s| *s.borrow_mut() = loaded.clone());
    apply_settings(&ui, &loaded);
    // After App::new so the process is already DPI aware; fixed for the session.
    let display = recorder::engine::native::primary_size();
    refresh_summary(&ui, display);
    let ctx = Ctx::default();

    // `ffmpeg -version` once, off the UI thread (About page).
    {
        let weak = ui.as_weak();
        let spawned = std::thread::Builder::new().name("ffmpeg-version".into()).spawn(move || {
            let v = ffmpeg_version();
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_ffmpeg_version(v.into()));
        });
        if spawned.is_err() {
            ui.set_ffmpeg_version("ffmpeg not found".into());
        }
    }

    {
        let weak = ui.as_weak();
        ui.on_settings_changed(move || {
            if let Some(ui) = weak.upgrade() {
                refresh_summary(&ui, display);
                if let Err(e) = persist_settings(&ui) {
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

    {
        let weak = ui.as_weak();
        ui.on_sort_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let by = sort_by(&ui);
            let (rows, all, selected) = VIDEOS.with(|v| {
                let mut v = v.borrow_mut();
                videos::sort(&mut v.entries, by);
                (v.rows.clone(), v.entries.iter().map(|e| row_of(e, &v.deleting)).collect::<Vec<_>>(), v.selected.clone())
            });
            rows.set_vec(all);
            select_path(&ui, selected);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_selection_changed(move |i| {
            if let Some(ui) = weak.upgrade() {
                set_selected(&ui, entry_at(i));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_play_video(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(e) = entry_at(i) else { return };
            if ui.get_busy() {
                return;
            }
            let (path, name) = (e.path, e.name);
            shell_off_ui(&ui, move || shell_open_worker(&path).map_err(|code| format!("cannot open {name} (ShellExecute code {code})")));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_open_folder(move || {
            let Some(ui) = weak.upgrade() else { return };
            let dir = videos_dir(&ui);
            shell_off_ui(&ui, move || {
                ensure_output_dir(&dir).and_then(|_| {
                    shell_open_worker(&dir).map_err(|code| format!("cannot open {} (ShellExecute code {code})", dir.display()))
                })
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_delete_video(move |i, name| {
            let Some(ui) = weak.upgrade() else { return };
            let resolved = VIDEOS.with(|v| {
                let v = v.borrow();
                resolve_delete(&v.entries, i, name.as_str(), v.active.as_deref(), &v.deleting, ui.get_busy())
            });
            let e = match resolved {
                Ok(e) => e,
                Err(DeleteError::Busy | DeleteError::InFlight) => return,
                Err(DeleteError::Recording) => {
                    set_status(&ui, format!("{name} is being recorded"));
                    return;
                }
                Err(DeleteError::Changed) => {
                    set_status(&ui, "That file changed — nothing deleted");
                    refresh_videos(&ui, None);
                    return;
                }
            };
            VIDEOS.with(|v| v.borrow_mut().deleting.insert(e.path.clone()));
            sync_deleting();
            let weak = ui.as_weak();
            let (name, path) = (e.name, e.path);
            let worker_path = path.clone();
            let spawned = std::thread::Builder::new().name("trash".into()).spawn(move || {
                // a panic in the trash backend must still reach the completion below, or the file stays guarded for good
                let res = guard_delete(|| videos::delete_to_trash(&worker_path));
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    VIDEOS.with(|v| v.borrow_mut().deleting.remove(&worker_path));
                    sync_deleting();
                    match res {
                        Ok(()) => set_status(&ui, format!("Moved {name} to the Recycle Bin")),
                        Err(e) => set_status(&ui, e),
                    }
                    refresh_videos(&ui, None);
                });
            });
            if spawned.is_err() {
                VIDEOS.with(|v| v.borrow_mut().deleting.remove(&path));
                sync_deleting();
                set_status(&ui, "cannot start the delete worker");
            }
        });
    }

    // a settings file that could not be read is the first thing the user must see
    set_status(&ui, load_report.unwrap_or_else(|| "Ready — F12 to record".to_string()));
    install_videos_model(&ui);
    refresh_videos(&ui, None);

    // While Home > Videos is visible: rescan at once when it opens, then every 2 s (cheap; the model only changes if entries do).
    let videos_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let last_scan = Cell::new(None::<Instant>);
        videos_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_page() != 0 || ui.get_home_tab() != 1 {
                last_scan.set(None);
            } else if last_scan.get().is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                last_scan.set(Some(Instant::now()));
                refresh_videos(&ui, None);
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

    ui.run()?;
    // a typed output folder that was never committed (closed with X right after typing) is still saved
    if let Err(e) = persist_settings(&ui) {
        eprintln!("{e}");
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn blank_output_dir_falls_back_to_default() {
        assert_eq!(effective_dir(PathBuf::from("  ")), Settings::default().output_dir);
        assert_eq!(effective_dir(PathBuf::new()), Settings::default().output_dir);
        assert_eq!(effective_dir(PathBuf::from("D:/x")), PathBuf::from("D:/x"));
    }

    #[test]
    fn summary_text_cases() {
        let mut s = Settings::default();
        assert_eq!(summary_text(&s, Some((3840, 2160))), "Fullscreen · 3840×2160 · 60 fps · HEVC");
        s.fps = 30;
        s.codec = Codec::H264;
        assert_eq!(summary_text(&s, Some((1920, 1080))), "Fullscreen · 1920×1080 · 30 fps · H.264");
        assert_eq!(summary_text(&s, None), "Fullscreen · 30 fps · H.264");
    }

    #[test]
    fn version_line_takes_first_line_or_reports_missing() {
        assert_eq!(version_line("ffmpeg version 7.1 Copyright
built with gcc
"), "ffmpeg version 7.1 Copyright");
        assert_eq!(version_line(""), "ffmpeg not found");
        assert_eq!(version_line("

x"), "ffmpeg not found");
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
