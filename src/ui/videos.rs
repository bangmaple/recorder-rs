//! Videos page glue: the listed entries, rescans, selection + details probe, delete, play / open folder.

use super::settings::{effective_dir, pick};
use recorder::i18n::tr;
use super::{apply_if_status_unchanged_since, set_status, status_generation};
use crate::{App, VideoRow};
use recorder::settings::ensure_output_dir;
use recorder::videos::{self, MediaKind, SortBy, VideoEntry};
use recorder::videos_state::{auto_select_wanted, diff_scan, guard_delete, keep_result, probe_key, remap_dialog, resolve_delete, resolve_edit, run_off_thread, DeleteError, ProbeKey, ProbeSlot, ScanDiff};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// Opens a file with its default app, or a folder in Explorer; Err carries the ShellExecute code.
#[cfg(windows)]
fn shell_open(path: &std::path::Path) -> Result<(), usize> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // ShellExecuteW returns a value > 32 on success.
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as usize > 32 { Ok(()) } else { Err(r.0 as usize) }
}

/// How long the shell worker stays alive (COM initialised) after a successful ShellExecute: the verb handler may
/// run asynchronously on this thread and is cut off by CoUninitialize.
const SHELL_LINGER: Duration = Duration::from_secs(2);

/// After a successful open, `sleep` for `SHELL_LINGER` (nothing on error: no handler is pending then).
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows worker lingers; the test runs everywhere
fn linger_after(r: Result<(), usize>, sleep: impl FnOnce(Duration)) -> Result<(), usize> {
    if r.is_ok() {
        sleep(SHELL_LINGER);
    }
    r
}

/// `shell_open` for a worker thread: ShellExecute wants COM initialised on the calling thread.
#[cfg(windows)]
pub fn shell_open_worker(path: &std::path::Path) -> Result<(), usize> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    // sleeps on the worker, never the UI thread
    let r = linger_after(shell_open(path), |d| if com { std::thread::sleep(d) });
    if com {
        unsafe { CoUninitialize() };
    }
    r
}

/// Opens a file with its default app, or a folder in the file manager, through `platform::open` (the opener process
/// is started and not waited for, so no COM-style linger is needed). `Err(0)`: the reason is not a ShellExecute code;
/// callers that print it say "code 0".
#[cfg(not(windows))]
pub fn shell_open_worker(path: &std::path::Path) -> Result<(), usize> {
    recorder::platform::open::open_path(path).map_err(|_| 0)
}

/// Runs a possibly slow shell call (network path, cold folder) off the UI thread so F12 and the timers keep running;
/// `Err(message)` goes to the status line.
pub fn shell_off_ui(ui: &App, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
    let weak = ui.as_weak();
    let requested_at = status_generation();
    let started = run_off_thread("shell", work, move |res| {
        if let Err(e) = res {
            // a newer status (another action, a recording) is not overwritten by this late error
            let _ = weak.upgrade_in_event_loop(move |ui| apply_if_status_unchanged_since(requested_at, || set_status(&ui, e)));
        }
    });
    if !started {
        set_status(ui, "cannot start the shell worker");
    }
}

/// Status text for an Edit click that could not open the file (`None`: nothing to say, e.g. it is being deleted).
fn edit_refusal(err: &DeleteError, name: &str) -> Option<String> {
    match err {
        DeleteError::Recording => Some(format!("{name} is being recorded")),
        DeleteError::Changed => Some("That file changed — nothing opened".to_string()),
        DeleteError::Busy | DeleteError::InFlight => None,
    }
}

const SORTS: [SortBy; 3] = [SortBy::Date, SortBy::Name, SortBy::Size];

/// UI-thread state of the Videos page: the listed entries (in display order) and the selected file.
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
    /// Which Home tab's files are listed.
    kind: MediaKind,
}

impl Default for VideosState {
    fn default() -> Self {
        VideosState { rows: Default::default(), entries: Vec::new(), selected: None, shown: None, pending_select: None, active: None, deleting: HashSet::new(), probe: Default::default(), generation: 0, kind: MediaKind::Video }
    }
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

/// Moves `path` to the Recycle Bin (`trash`) on a worker while the page shows it as being deleted, then lists the
/// folder again. `done` gets the outcome on the worker (an agent's reply); it is dropped unanswered when no worker starts.
pub(super) fn trash_in_background(
    ui: &App,
    name: String,
    path: PathBuf,
    trash: impl FnOnce(&std::path::Path) -> Result<(), String> + Send + 'static,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    VIDEOS.with(|v| v.borrow_mut().deleting.insert(path.clone()));
    sync_deleting();
    let weak = ui.as_weak();
    let worker_path = path.clone();
    let spawned = std::thread::Builder::new().name("trash".into()).spawn(move || {
        // a panic in the trash backend must still reach the completion below, or the file stays guarded for good
        let res = guard_delete(|| trash(&worker_path));
        done(res.clone());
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
        set_status(ui, "cannot start the delete worker");
    }
}

/// The Delete action for any kind: re-resolves the row, then moves the file to the Recycle Bin through `trash`.
fn delete_selected(ui: &App, i: i32, name: &str, trash: impl FnOnce(&std::path::Path) -> Result<(), String> + Send + 'static) {
    let resolved = VIDEOS.with(|v| {
        let v = v.borrow();
        resolve_delete(&v.entries, i, name, v.active.as_deref(), &v.deleting, ui.get_busy())
    });
    let e = match resolved {
        Ok(e) => e,
        Err(DeleteError::Busy | DeleteError::InFlight) => return,
        Err(DeleteError::Recording) => {
            set_status(ui, format!("{name} is being recorded"));
            return;
        }
        Err(DeleteError::Changed) => {
            set_status(ui, "That file changed — nothing deleted");
            refresh_videos(ui, None);
            return;
        }
    };
    trash_in_background(ui, e.name, e.path, trash, |_| {});
}

/// Largest decoded image (32-bit) put on the clipboard.
const COPY_MAX_BYTES: u64 = 32 << 20;

/// Clipboard image payload of a PNG (decode, BGRA swap, `platform::clipboard::image_payload`), all on the calling worker; declines above `max_bytes`.
fn copy_payload(path: &std::path::Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let (w, h, mut px) = videos::decode_preview(path, 4096)?;
    if w as u64 * h as u64 * 4 > max_bytes {
        return Err(tr("Image too large to copy").into_owned()); // tr
    }
    px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    Ok(recorder::platform::clipboard::image_payload(w, h, &px))
}

#[cfg(not(test))]
pub(super) fn put_on_clipboard(ui: &App, data: &[u8]) -> Result<(), String> {
    recorder::platform::clipboard::set_image_payload(super::dialogs::native_hwnd(ui), data)
}

#[cfg(test)]
thread_local! {
    /// Test seam: payload sizes "put on the clipboard" (the real clipboard is never touched by tests).
    pub(super) static CLIP: RefCell<Vec<usize>> = RefCell::new(Vec::new());
}

#[cfg(test)]
pub(super) fn put_on_clipboard(_: &App, data: &[u8]) -> Result<(), String> {
    CLIP.with(|c| c.borrow_mut().push(data.len()));
    Ok(())
}

/// Hands the page its model (once, at startup).
fn install_videos_model(ui: &App) {
    ui.set_videos(ModelRc::from(VIDEOS.with(|v| v.borrow().rows.clone())));
}

fn strings_model(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

pub fn set_active(path: Option<PathBuf>) {
    VIDEOS.with(|v| v.borrow_mut().active = path);
}

/// Rescans the output folder on a worker thread; `select` (if any) is selected when the result lands.
pub fn refresh_videos(ui: &App, select: Option<PathBuf>) {
    let dir = videos_dir(ui);
    ui.set_videos_dir(dir.to_string_lossy().as_ref().into());
    let (generation, kind) = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        if let Some(p) = select {
            v.pending_select = Some((p, v.selected.clone()));
        }
        v.generation += 1;
        (v.generation, v.kind)
    });
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("scan".into()).spawn(move || {
        let list = videos::scan_kind(&dir, kind);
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
    ui.set_media_preview(slint::Image::default());
    let (Some(entry), Some(key)) = (entry, key) else { return };
    match VIDEOS.with(|v| v.borrow().kind) {
        MediaKind::Video => {}
        MediaKind::Audio => {
            if entry.path.with_extension("srt").is_file() {
                ui.set_selected_details(strings_model(vec![tr("Transcript").into_owned()]));
            }
            return;
        }
        MediaKind::Image => {
            let (weak, path) = (ui.as_weak(), entry.path);
            run_off_thread("preview", move || videos::decode_preview(&path, 480), move |res| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if !VIDEOS.with(|v| keep_result(v.borrow().shown.as_ref(), &key)) {
                        return;
                    }
                    if let Ok((w, h, px)) = res {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&px, w, h);
                        ui.set_media_preview(slint::Image::from_rgba8(buf));
                    }
                });
            });
            return;
        }
    }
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

/// Installs the model, wires the page callbacks and scans once. The 2 s rescan timer is `set_running`'s (only while shown).
pub fn wire(ui: &App) {
    install_videos_model(ui);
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
        ui.on_edit_video(move |i, name| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_busy() || VIDEOS.with(|v| v.borrow().kind) != MediaKind::Video {
                return;
            }
            let resolved = VIDEOS.with(|v| {
                let v = v.borrow();
                resolve_edit(&v.entries, i, name.as_str(), v.active.as_deref(), &v.deleting)
            });
            match resolved {
                Ok(e) => {
                    // the page switches to the editor when the first clip has landed (or at once if it is open)
                    super::editor::open_editor_with(&ui, vec![e.path]);
                }
                Err(err) => {
                    if let Some(msg) = edit_refusal(&err, name.as_str()) {
                        set_status(&ui, msg);
                    }
                    if err == DeleteError::Changed {
                        refresh_videos(&ui, None);
                    }
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_delete_video(move |i, name| {
            let Some(ui) = weak.upgrade() else { return };
            delete_selected(&ui, i, name.as_str(), videos::delete_to_trash);
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_copy_image(move |i, name| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_busy() || VIDEOS.with(|v| v.borrow().kind) != MediaKind::Image {
                return;
            }
            // same re-resolution as Edit: the row must still be this file, and not be on its way to the Recycle Bin
            let resolved = VIDEOS.with(|v| {
                let v = v.borrow();
                resolve_edit(&v.entries, i, name.as_str(), None, &v.deleting)
            });
            let Ok(e) = resolved else { return };
            let weak = ui.as_weak();
            let started = run_off_thread("copy-image", move || copy_payload(&e.path, COPY_MAX_BYTES), move |res| {
                let _ = weak.upgrade_in_event_loop(move |ui| match res.and_then(|d| put_on_clipboard(&ui, &d)) {
                    Ok(()) => set_status(&ui, tr("Image copied").as_ref()),
                    Err(e) => set_status(&ui, e),
                });
            });
            if !started {
                set_status(&ui, tr("cannot start the copy worker").as_ref());
            }
        });
    }

    refresh_videos(ui, None);
}

/// Switches the listed kind (Home tab 1 / 2 / 3): the old rows and selection go, the new folder listing starts.
pub fn set_kind(ui: &App, k: MediaKind) {
    let changed = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        let c = v.kind != k;
        if c {
            v.kind = k;
            v.entries.clear();
            v.selected = None;
            v.shown = None;
            v.pending_select = None;
        }
        c
    });
    if changed {
        VIDEOS.with(|v| v.borrow().rows.set_vec(Vec::new()));
        ui.set_selected_video(-1);
        ui.set_selected_details(strings_model(Vec::new()));
        ui.set_media_preview(slint::Image::default());
        ui.set_confirm_open(false);
        refresh_videos(ui, None);
    }
}

thread_local! {
    /// The Videos rescan timer: runs only while Home > Videos is shown in a window that is not minimised.
    static TICK: Timer = Timer::default();
}

/// Starts (one rescan at once, then every 2 s; cheap, the model only changes if entries do) or stops the rescan timer.
/// Already running: nothing happens, so a repeated notification does not rescan again.
pub fn set_running(ui: &App, on: bool) {
    if !on {
        TICK.with(Timer::stop);
    } else if !timer_running() {
        let weak = ui.as_weak();
        TICK.with(|t| {
            t.start(TimerMode::Repeated, Duration::from_secs(2), move || {
                if let Some(ui) = weak.upgrade() {
                    refresh_videos(&ui, None);
                }
            })
        });
        refresh_videos(ui, None);
    }
}

pub fn timer_running() -> bool {
    TICK.with(Timer::running)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn edit_refusals_are_named() {
        assert_eq!(edit_refusal(&DeleteError::Recording, "a.mp4").as_deref(), Some("a.mp4 is being recorded"));
        assert_eq!(edit_refusal(&DeleteError::Changed, "a.mp4").as_deref(), Some("That file changed — nothing opened"));
        assert_eq!(edit_refusal(&DeleteError::InFlight, "a.mp4"), None);
        assert_eq!(edit_refusal(&DeleteError::Busy, "a.mp4"), None);
    }

    #[test]
    fn shell_worker_lingers_at_least_two_seconds_after_success_only() {
        let slept = Cell::new(None::<Duration>);
        assert_eq!(linger_after(Ok(()), |d| slept.set(Some(d))), Ok(()));
        assert!(slept.get().is_some_and(|d| d >= Duration::from_secs(2)), "{:?}", slept.get());
        slept.set(None);
        assert_eq!(linger_after(Err(31), |d| slept.set(Some(d))), Err(31));
        assert_eq!(slept.get(), None, "an error must not delay the worker");
    }

    use super::super::test_support::{install_platform, pump, pump_lock};
    use super::super::visible;

    /// The clipboard payload header: a 40-byte BITMAPINFOHEADER on Windows, width and height as two `u32` elsewhere.
    const PAYLOAD_HEADER: usize = if cfg!(windows) { 40 } else { 8 };

    #[test]
    fn copy_declines_above_the_cap_and_builds_the_dib_off_the_ui_thread() {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-copycap", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&p).unwrap(), 4, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[255u8; 32]).unwrap();
        assert_eq!(copy_payload(&p, 31), Err("Image too large to copy".to_string()));
        assert_eq!(copy_payload(&p, 32).unwrap().len(), PAYLOAD_HEADER + 32);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn generation() -> u64 {
        VIDEOS.with(|v| v.borrow().generation)
    }

    /// Runs the `changed` handlers a property write queued (what the event loop does before a frame).
    fn changes() {
        slint::platform::update_timers_and_animations();
    }

    /// An app on a temp output folder (the real Videos folder is never listed), page and tab as given.
    fn videos_app(name: &str) -> (App, std::sync::MutexGuard<'static, ()>) {
        let g = pump_lock();
        install_platform();
        let dir = std::env::temp_dir().join(format!("recorder-test-{}-uvideos-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ui = App::new().unwrap();
        ui.set_out_dir(dir.to_string_lossy().as_ref().into());
        ui.show().unwrap();
        visible::wire(&ui);
        changes();
        (ui, g)
    }

    #[test]
    fn videos_timer_runs_only_while_videos_tab_visible() {
        let (ui, _g) = videos_app("tab");
        assert!(!timer_running(), "Home > Get Started");
        ui.set_home_tab(1);
        changes();
        assert!(timer_running(), "Home > Videos");
        ui.set_home_tab(0);
        changes();
        assert!(!timer_running(), "another tab");
        ui.set_home_tab(1);
        changes();
        ui.set_page(8);
        changes();
        assert!(!timer_running(), "another page");
        ui.set_page(0);
        changes();
        assert!(timer_running());
        visible::set_minimized(&ui, true);
        assert!(!timer_running(), "minimised");
        visible::set_minimized(&ui, false);
        assert!(timer_running(), "restored");
        ui.set_page(1);
        changes();
        assert!(!timer_running());
        pump();
    }

    #[test]
    fn videos_rescans_once_when_shown() {
        let (ui, _g) = videos_app("once");
        let g0 = generation();
        ui.set_home_tab(1);
        changes();
        assert_eq!(generation(), g0 + 1, "showing the tab scans at once");
        // the same state announced again (a Home tab click, a restored window) does not scan again
        visible::on_change(&ui);
        visible::set_minimized(&ui, false);
        assert_eq!(generation(), g0 + 1);
        ui.set_home_tab(0);
        changes();
        ui.set_home_tab(1);
        changes();
        assert_eq!(generation(), g0 + 2, "shown again: one more scan");
        ui.set_home_tab(0);
        changes();
        pump();
    }

    #[test]
    fn media_timer_stops_when_hidden_and_tab_switch_resets_selection() {
        let (ui, _g) = videos_app("media");
        for tab in [2, 3] {
            ui.set_home_tab(tab);
            changes();
            assert!(timer_running(), "tab {tab}");
        }
        visible::set_minimized(&ui, true);
        assert!(!timer_running(), "minimised");
        visible::set_minimized(&ui, false);
        ui.set_home_tab(2);
        changes();
        VIDEOS.with(|v| v.borrow_mut().selected = Some(PathBuf::from("x.png")));
        ui.set_selected_video(0);
        let g = generation();
        ui.set_home_tab(3);
        changes();
        assert_eq!(generation(), g + 1, "switching kind rescans");
        assert_eq!(ui.get_selected_video(), -1);
        assert!(VIDEOS.with(|v| v.borrow().selected.is_none() && v.borrow().kind == MediaKind::Audio));
        ui.set_home_tab(0);
        changes();
        assert!(!timer_running());
        pump();
    }

    #[test]
    fn switching_tab_refreshes_and_resets_selection_audio_badge() {
        let (ui, _g) = videos_app("badge");
        let dir = PathBuf::from(ui.get_out_dir().as_str());
        std::fs::write(dir.join("a.m4a"), b"x").unwrap();
        std::fs::write(dir.join("a.srt"), b"x").unwrap();
        ui.set_home_tab(3);
        changes();
        for _ in 0..200 {
            pump();
            if VIDEOS.with(|v| v.borrow().entries.len()) == 1 { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(VIDEOS.with(|v| v.borrow().entries.len()), 1);
        select_path(&ui, Some(dir.join("a.m4a")));
        assert_eq!(ui.get_selected_details().row_data(0).unwrap().as_str(), "Transcript");
        ui.set_home_tab(0);
        changes();
        pump();
    }

    fn png_at(p: &std::path::Path) {
        let mut enc = png::Encoder::new(std::fs::File::create(p).unwrap(), 4, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[255u8; 32]).unwrap();
    }

    fn wait_for(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..300 {
            pump();
            if f() { return true; }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn listed_app(name: &str, tab: i32, file: &str) -> (App, std::sync::MutexGuard<'static, ()>, PathBuf) {
        let (ui, g) = videos_app(name);
        wire(&ui);
        let dir = PathBuf::from(ui.get_out_dir().as_str());
        if file.ends_with(".png") { png_at(&dir.join(file)); } else { std::fs::write(dir.join(file), b"x").unwrap(); }
        ui.set_home_tab(tab);
        changes();
        assert!(wait_for(|| VIDEOS.with(|v| v.borrow().entries.len()) == 1), "listed");
        (ui, g, dir)
    }

    #[test]
    fn copy_image_acts_only_for_an_idle_image_row() {
        let (ui, _g, _d) = listed_app("copyok", 2, "a.png");
        CLIP.with(|c| c.borrow_mut().clear());
        ui.set_busy(true);
        ui.invoke_copy_image(0, "a.png".into());
        std::thread::sleep(Duration::from_millis(200));
        pump();
        assert!(CLIP.with(|c| c.borrow().is_empty()), "busy: no-op");
        ui.set_busy(false);
        ui.invoke_copy_image(0, "a.png".into());
        assert!(wait_for(|| !CLIP.with(|c| c.borrow().is_empty())), "idle image: copied");
        assert_eq!(CLIP.with(|c| c.borrow()[0]), PAYLOAD_HEADER + 32);
        assert_eq!(ui.get_status().as_str(), "Image copied");
        ui.set_home_tab(0);
        changes();
        pump();
    }

    #[test]
    fn copy_image_on_the_wrong_kind_is_a_no_op() {
        let (ui, _g, _d) = listed_app("copykind", 3, "a.m4a");
        CLIP.with(|c| c.borrow_mut().clear());
        ui.invoke_copy_image(0, "a.m4a".into());
        std::thread::sleep(Duration::from_millis(200));
        pump();
        assert!(CLIP.with(|c| c.borrow().is_empty()));
        ui.set_home_tab(0);
        changes();
        pump();
    }

    #[test]
    fn delete_flow_per_kind_goes_through_the_injected_deleter() {
        for (tab, file) in [(2, "a.png"), (3, "a.m4a")] {
            let (ui, _g, dir) = listed_app(&format!("del{tab}"), tab, file);
            let (tx, rx) = std::sync::mpsc::channel();
            delete_selected(&ui, 0, "other.png", {
                let tx = tx.clone();
                move |p| { let _ = tx.send(p.to_path_buf()); Ok(()) }
            });
            assert!(rx.try_recv().is_err(), "a changed name never reaches the deleter");
            delete_selected(&ui, 0, file, move |p| { let _ = tx.send(p.to_path_buf()); Ok(()) });
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), dir.join(file), "tab {tab}: the file goes to the deleter");
            ui.set_home_tab(0);
            changes();
            pump();
        }
    }
}
