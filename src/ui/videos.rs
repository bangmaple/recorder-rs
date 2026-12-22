//! Videos page glue over `recorder::app::videos`: the row model, the workers, delete, play / open folder.

use super::settings::{effective_dir, pick};
pub use recorder::app::shell_open::shell_open_worker;
use recorder::app::videos::{copy_payload, edit_refusal, Library, Selection, COPY_MAX_BYTES, SORTS};
use recorder::i18n::tr;
use super::{apply_if_status_unchanged_since, set_status, status_generation};
use crate::{App, VideoRow};
use recorder::settings::ensure_output_dir;
use recorder::videos::{self, MediaKind, SortBy, VideoEntry};
use recorder::videos_state::{guard_delete, run_off_thread, DeleteError, ProbeKey, ScanDiff};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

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

/// The shared model plus the one row model the page shows; it is updated in place so scroll, hover and the delete
/// dialog survive rescans.
#[derive(Default)]
struct VideosState {
    rows: Rc<VecModel<VideoRow>>,
    lib: Library,
}

impl std::ops::Deref for VideosState {
    type Target = Library;
    fn deref(&self) -> &Library {
        &self.lib
    }
}

impl std::ops::DerefMut for VideosState {
    fn deref_mut(&mut self) -> &mut Library {
        &mut self.lib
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
    VIDEOS.with(|v| v.borrow_mut().begin_delete(path.clone()));
    sync_deleting();
    let weak = ui.as_weak();
    let worker_path = path.clone();
    let spawned = std::thread::Builder::new().name("trash".into()).spawn(move || {
        // a panic in the trash backend must still reach the completion below, or the file stays guarded for good
        let res = guard_delete(|| trash(&worker_path));
        done(res.clone());
        let _ = weak.upgrade_in_event_loop(move |ui| {
            VIDEOS.with(|v| v.borrow_mut().end_delete(&worker_path));
            sync_deleting();
            match res {
                Ok(()) => set_status(&ui, format!("Moved {name} to the Recycle Bin")),
                Err(e) => set_status(&ui, e),
            }
            refresh_videos(&ui, None);
        });
    });
    if spawned.is_err() {
        VIDEOS.with(|v| v.borrow_mut().end_delete(&path));
        sync_deleting();
        set_status(ui, "cannot start the delete worker");
    }
}

/// The Delete action for any kind: re-resolves the row, then moves the file to the Recycle Bin through `trash`.
fn delete_selected(ui: &App, i: i32, name: &str, trash: impl FnOnce(&std::path::Path) -> Result<(), String> + Send + 'static) {
    let resolved = VIDEOS.with(|v| v.borrow().resolve_delete(i, name, ui.get_busy()));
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
    let (generation, kind) = VIDEOS.with(|v| v.borrow_mut().begin_scan(select));
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("scan".into()).spawn(move || {
        let list = videos::scan_kind(&dir, kind);
        let _ = weak.upgrade_in_event_loop(move |ui| apply_scan(&ui, generation, list));
    });
}

/// Applies a scan: rows are rewritten in place when only their data changed, rebuilt only when files came or went.
fn apply_scan(ui: &App, generation: u64, list: Vec<VideoEntry>) {
    let dialog_name = ui.get_confirm_open().then(|| ui.get_confirm_name());
    let by = sort_by(ui);
    let update = VIDEOS.with(|v| {
        let mut v = v.borrow_mut();
        let applied = v.apply_scan(generation, list, by, dialog_name.as_deref())?;
        let row = |i: usize| row_of(&v.entries[i], &v.deleting);
        let (changed, all) = match &applied.diff {
            ScanDiff::None => (Vec::new(), None),
            ScanDiff::Rows(ix) => (ix.iter().map(|&i| (i, row(i))).collect(), None),
            ScanDiff::Replace => (Vec::new(), Some((0..v.entries.len()).map(row).collect::<Vec<_>>())),
        };
        Some((applied, changed, all, v.rows.clone()))
    });
    let Some((applied, changed, all, rows)) = update else { return };
    changed.into_iter().for_each(|(i, row)| rows.set_row_data(i, row));
    if let Some(all) = all {
        rows.set_vec(all);
    }
    if let Some(idx) = applied.dialog {
        // if the file is gone or was replaced the page closes the dialog
        ui.set_confirm_index(idx.map_or(-1, |i| i as i32));
    }
    mark(ui, applied.selected);
}

/// Points the list selection at `want` (-1 when it is gone) and starts the details probe if the file changed.
fn select_path(ui: &App, want: Option<PathBuf>) {
    let found = VIDEOS.with(|v| v.borrow().position(want.as_deref()));
    mark(ui, found);
}

fn mark(ui: &App, found: Option<usize>) {
    ui.set_selected_video(found.map_or(-1, |i| i as i32));
    set_selected(ui, found);
}

fn set_selected(ui: &App, index: Option<usize>) {
    let Some(selection) = VIDEOS.with(|v| v.borrow_mut().select(index)) else { return };
    ui.set_selected_details(strings_model(Vec::new()));
    ui.set_media_preview(slint::Image::default());
    match selection {
        Selection::Clear => {}
        Selection::Audio { transcript } => {
            if transcript {
                ui.set_selected_details(strings_model(vec![tr("Transcript").into_owned()]));
            }
        }
        Selection::Image(path, key) => {
            let weak = ui.as_weak();
            run_off_thread("preview", move || videos::decode_preview(&path, 480), move |res| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if !VIDEOS.with(|v| v.borrow().keeps(&key)) {
                        return;
                    }
                    if let Ok((w, h, px)) = res {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&px, w, h);
                        ui.set_media_preview(slint::Image::from_rgba8(buf));
                    }
                });
            });
        }
        Selection::Video(path, key) => request_probe(ui.as_weak(), (path, key)),
    }
}

/// One ffprobe at a time (`Library::probe_request`).
fn request_probe(weak: Weak<App>, job: (PathBuf, ProbeKey)) {
    if let Some(job) = VIDEOS.with(|v| v.borrow_mut().probe_request(job)) {
        run_probe(weak, job);
    }
}

fn run_probe(weak: Weak<App>, (path, key): (PathBuf, ProbeKey)) {
    let w = weak.clone();
    let spawned = videos::probe_badges_async(path, move |_, badges| {
        let _ = w.upgrade_in_event_loop(move |ui| {
            let next = VIDEOS.with(|v| v.borrow_mut().probe_finish());
            if let Some(badges) = badges {
                if VIDEOS.with(|v| v.borrow().keeps(&key)) {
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
        if let Some(job) = VIDEOS.with(|v| v.borrow_mut().probe_finish()) {
            run_probe(weak, job);
        }
    }
}

fn entry_at(i: i32) -> Option<VideoEntry> {
    VIDEOS.with(|v| v.borrow().entry(i))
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
                v.sort(by);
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
                set_selected(&ui, usize::try_from(i).ok());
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
            let resolved = VIDEOS.with(|v| v.borrow().resolve_edit(i, name.as_str()));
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
            let resolved = VIDEOS.with(|v| v.borrow().resolve_copy(i, name.as_str()));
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
    let changed = VIDEOS.with(|v| v.borrow_mut().set_kind(k));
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

    use super::super::test_support::{install_platform, pump, pump_lock};
    use super::super::visible;

    /// The clipboard payload header: a 40-byte BITMAPINFOHEADER on Windows, width and height as two `u32` elsewhere.
    const PAYLOAD_HEADER: usize = if cfg!(windows) { 40 } else { 8 };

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
