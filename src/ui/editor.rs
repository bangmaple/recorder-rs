//! Editor page glue: the edit `Session` (UI thread), the page callbacks that change it, and the refresh of the Slint
//! properties from `view(&session)` after every operation. Probing a clip (ffprobe) runs on a worker; a result that
//! arrives for a replaced session is dropped (see `recorder::editor::open::Loader`).

use super::{export, output};
use super::preview::{self, Target};
use super::settings::effective_dir;
use super::{dialogs, set_status, status_generation};
use crate::{Adj, App, ClipRow, TimelineSeg};
use recorder::editor::adjust::Adjustments;
use recorder::editor::adjust_ui;
use recorder::editor::preview_state::frame_key;
use recorder::editor::open::{opening, read_clip, replace_needs_question, unreadable, Landing, Loader, Open, PendingReplace, Ticket};
use recorder::editor::probe::MediaInfo;
use recorder::editor::session::Session;
use recorder::editor::view::{seek_fraction, step_playhead, trim_to_fraction, view};
use recorder::videos_state::run_off_thread;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// UI-thread state of the editor page. The two models are handed to the page once and updated in place.
#[derive(Default)]
struct EditorState {
    session: Option<Session>,
    loader: Loader,
    /// Files waiting for the "Replace the current edit?" answer.
    pending: PendingReplace,
    /// Status generation right after "Opening <name>…" was shown.
    opening_gen: Option<u64>,
    segments: Rc<VecModel<TimelineSeg>>,
    clips: Rc<VecModel<ClipRow>>,
}

thread_local! {
    static EDITOR: RefCell<EditorState> = RefCell::new(EditorState::default());
    /// A file dialog is up (UI thread): the dialog has no owner window on every path, so a second click could stack one.
    static FILES_DIALOG_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// Makes `model` hold `new`, touching only the rows that differ (scroll position and hover survive).
fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, new: Vec<T>) {
    let have = model.row_count();
    for (i, row) in new.iter().enumerate() {
        if i >= have {
            model.push(row.clone());
        } else if model.row_data(i).as_ref() != Some(row) {
            model.set_row_data(i, row.clone());
        }
    }
    while model.row_count() > new.len() {
        model.remove(model.row_count() - 1);
    }
}

/// Copies the session into the page properties and brings the preview along. `drag`: the change is one of a stream
/// (a drag on the timeline, held arrow keys), so the preview waits for it to rest.
fn refresh_with(ui: &App, drag: bool) {
    let (v, target, adjust, segments, clips) = EDITOR.with(|e| {
        let e = e.borrow();
        let target = e.session.as_ref().map(|s| Target { key: frame_key(s), adjust: s.adjust.clone() });
        (e.session.as_ref().map(view), target, e.session.as_ref().map(|s| adj_of(&s.adjust)), e.segments.clone(), e.clips.clone())
    });
    preview::update(ui, target, drag);
    export::sync(ui); // whether Export is possible follows the session too
    let Some(v) = v else {
        ui.set_editor_open(false);
        return;
    };
    ui.set_editor_open(true);
    ui.set_playhead(v.playhead);
    ui.set_playhead_seg(v.playhead_seg.map_or(-1, |i| i as i32));
    ui.set_playhead_text(v.playhead_text.into());
    ui.set_duration_text(v.duration_text.into());
    ui.set_selected_clip(v.selected as i32);
    if let Some(adjust) = adjust {
        ui.set_adjust(adjust); // the session is the source of truth: opening or switching a clip shows its sliders
    }
    output::push(ui); // the Output and Subtitles panels follow the session too
    sync_model(&segments, v.segments.into_iter().map(|(from, to)| TimelineSeg { from, to }).collect());
    sync_model(&clips, v.clips.into_iter().map(|(name, duration)| ClipRow { name: name.into(), duration: duration.into() }).collect());
}

pub(super) fn refresh(ui: &App) {
    refresh_with(ui, false);
}

/// Runs `f` on the session (UI thread); `None` without one. For the Output and Subtitles glue.
pub(super) fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    EDITOR.with(|e| e.borrow_mut().session.as_mut().map(f))
}

/// The adjustments in the session changed: the preview is rendered again once the sliders rest (150 ms). The
/// Adjustments panel calls this after every slider change.
pub fn schedule_render(ui: &App) {
    refresh(ui);
}

/// The page's sliders as session values (what a user change stores), every slider inside its engine range.
fn adjustments_of(a: &Adj) -> Adjustments {
    adjust_ui::clamped(&Adjustments {
        exposure: a.exposure,
        highlights: a.highlights,
        shadows: a.shadows,
        contrast: a.contrast,
        brightness: a.brightness,
        black_point: a.black_point,
        saturation: a.saturation,
        vibrance: a.vibrance,
        warmth: a.warmth,
        tint: a.tint,
        sharpness: a.sharpness,
        definition: a.definition,
        noise_reduction: a.noise_reduction,
        vignette: a.vignette,
    })
}

/// The session's adjustments as the page's sliders.
fn adj_of(a: &Adjustments) -> Adj {
    Adj {
        exposure: a.exposure,
        highlights: a.highlights,
        shadows: a.shadows,
        contrast: a.contrast,
        brightness: a.brightness,
        black_point: a.black_point,
        saturation: a.saturation,
        vibrance: a.vibrance,
        warmth: a.warmth,
        tint: a.tint,
        sharpness: a.sharpness,
        definition: a.definition,
        noise_reduction: a.noise_reduction,
        vignette: a.vignette,
    }
}

/// A slider moved (`adjust-changed`, once per user change): the page's values go into the session (clamped; being
/// different from the defaults is what makes the session dirty) and `schedule` brings the preview along. While an
/// export runs the sliders are locked: nothing is stored and the page gets the session's values back. Nothing
/// happens without a session.
fn adjust_changed_with(ui: &App, schedule: impl FnOnce(&App)) {
    if ui.get_exporting() {
        refresh(ui);
        return;
    }
    let adjust = adjustments_of(&ui.get_adjust());
    let stored = EDITOR.with(|e| e.borrow_mut().session.as_mut().map(|s| s.adjust = adjust.clone()).is_some());
    if stored {
        ui.set_adjust(adj_of(&adjust));
        schedule(ui);
    }
}

/// `reset-adjust(target)`: `"all"`, a section id or one slider's name goes back to 0 in the session, then the page
/// shows the session's values and `schedule` brings the preview along. An unknown target or a locked panel changes
/// nothing.
fn reset_adjust_with(ui: &App, target: &str, schedule: impl FnOnce(&App)) {
    if ui.get_exporting() {
        refresh(ui);
        return;
    }
    let done = EDITOR.with(|e| e.borrow_mut().session.as_mut().map(|s| adjust_ui::reset(&mut s.adjust, target)));
    if done == Some(true) {
        schedule(ui);
    }
}

/// Applies `op` to the session (nothing without one); a refusal goes to the status line. The page is refreshed either
/// way, `drag` as for `refresh_with`.
fn edit_with(ui: &App, drag: bool, op: impl FnOnce(&mut Session) -> Result<(), String>) {
    let res = EDITOR.with(|e| e.borrow_mut().session.as_mut().map(op));
    if let Some(Err(e)) = res {
        set_status(ui, e);
    }
    refresh_with(ui, drag);
}

fn edit(ui: &App, op: impl FnOnce(&mut Session) -> Result<(), String>) {
    edit_with(ui, false, op);
}

/// `edit_with` for operations that cannot be refused.
fn apply_with(ui: &App, drag: bool, op: impl FnOnce(&mut Session)) {
    edit_with(ui, drag, |s| {
        op(s);
        Ok(())
    });
}

fn apply(ui: &App, op: impl FnOnce(&mut Session)) {
    apply_with(ui, false, op);
}

/// Editing is locked while an export runs: false (and the page shows the session as it is) when `ui` is exporting.
/// Looking around (seek, select a clip) stays possible, it changes the view only.
fn editing_allowed(ui: &App) -> bool {
    if ui.get_exporting() {
        refresh(ui);
        return false;
    }
    true
}

fn index(i: i32, what: &str) -> Result<usize, String> {
    usize::try_from(i).map_err(|_| format!("No such {what}"))
}

/// Where one probed clip goes: `None` when its request was replaced meanwhile (ignore it), else the outcome.
fn land_clip(
    session: &mut Option<Session>,
    loader: &mut Loader,
    ticket: Ticket,
    path: &Path,
    info: Result<MediaInfo, String>,
) -> Option<Result<(), String>> {
    let landing = loader.land(ticket, session.is_some());
    if landing == Landing::Drop {
        return None;
    }
    Some(info.and_then(|info| match (landing, session.as_mut()) {
        (Landing::Add, Some(s)) => s.add_clip(path.to_path_buf(), info).map_err(|e| unreadable(path, &e)),
        _ => Session::open(path.to_path_buf(), info).map_err(|e| unreadable(path, &e)).map(|mut s| {
            (s.sub_model, s.sub_language) = recorder::transcript::choice();
            *session = Some(s);
            loader.opened(ticket);
        }),
    }))
}

/// A replace request whose probe returns after the session became dirty must not wipe it: the files go through the
/// "Replace the current edit?" question like a fresh Edit would (a lone file the session already holds is only
/// selected). True when that happened (nothing else may land). Only files that probed fine count: a failure has
/// nothing to replace the session with.
fn ask_before_replacing(ui: &App, ticket: Ticket, results: &[(PathBuf, Result<MediaInfo, String>)]) -> bool {
    let readable: Vec<PathBuf> = results.iter().filter(|(_, info)| info.is_ok()).map(|(p, _)| p.clone()).collect();
    if readable.is_empty() {
        return false; // nothing would replace the session: the failures show as usual
    }
    let decision = EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        let e = &mut *e;
        let ask = ticket.is_replace() && replace_needs_question(e.loader.land(ticket, e.session.is_some()), ticket, e.session.as_ref());
        ask.then(|| {
            let decision = e.pending.request(e.session.as_ref(), readable);
            if let (Open::Select(i), Some(s)) = (&decision, e.session.as_mut()) {
                s.select(*i);
            }
            (decision, e.opening_gen.take())
        })
    });
    let Some((decision, opening)) = decision else { return false };
    match decision {
        Open::Replace(_) => false,
        Open::Select(_) => {
            refresh(ui);
            ui.set_page(4);
            clear_opening_status(ui, opening);
            true
        }
        Open::Ask => {
            clear_opening_status(ui, opening);
            ui.set_replace_edit_open(true);
            true
        }
    }
}

/// "Opening <name>…" is done, unless something else has been said since it was shown (`opening` = its generation).
fn clear_opening_status(ui: &App, opening: Option<u64>) {
    if opening == Some(status_generation()) {
        set_status(ui, "");
    }
}

/// Probe results arrived on the UI thread. Unreadable clips are skipped and named in the status line. The first clip
/// of an Edit (replace) request that lands switches the page to the editor.
fn landed(ui: &App, ticket: Ticket, results: Vec<(PathBuf, Result<MediaInfo, String>)>) {
    EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        for (path, _) in &results {
            e.loader.probe_finished(path, ticket);
        }
    });
    if ask_before_replacing(ui, ticket, &results) {
        return;
    }
    let mut failures = Vec::new();
    let mut opened = false;
    for (path, info) in results {
        let outcome = EDITOR.with(|e| {
            let mut e = e.borrow_mut();
            let e = &mut *e;
            land_clip(&mut e.session, &mut e.loader, ticket, &path, info)
        });
        match outcome {
            None => return, // the request was replaced: nothing of it may show
            Some(Err(msg)) => failures.push(msg),
            Some(Ok(())) => opened = true,
        }
    }
    if !failures.is_empty() {
        set_status(ui, failures.join("; "));
    }
    if opened {
        output::recheck(); // a model may have been added or removed since the last session
    }
    refresh(ui);
    if opened && ticket.is_replace() {
        ui.set_page(4);
        let opening = EDITOR.with(|e| e.borrow_mut().opening_gen.take());
        clear_opening_status(ui, opening);
    }
}

/// What a probe request does with its files.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Start a new session (asks first if it holds work by the time the probe returns).
    Replace,
    /// The user already answered "Replace": start a new session.
    Confirmed,
    /// Join the current session.
    Add,
}

/// Probes `paths` on a worker and lands them as `mode` says.
/// A file that is already being probed for a current request is not probed again.
fn load(ui: &App, paths: Vec<PathBuf>, mode: Mode) {
    let replace = mode != Mode::Add;
    let started = EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        let paths = e.loader.not_in_flight(paths);
        if paths.is_empty() {
            return None;
        }
        let ticket = match mode {
            Mode::Replace => e.loader.begin_replace(),
            Mode::Confirmed => e.loader.begin_confirmed_replace(),
            Mode::Add => e.loader.begin_add(),
        };
        for p in &paths {
            e.loader.probe_started(p, ticket);
        }
        Some((ticket, paths))
    });
    let Some((ticket, paths)) = started else { return };
    if replace {
        set_status(ui, opening(&paths));
        EDITOR.with(|e| e.borrow_mut().opening_gen = Some(status_generation()));
    }
    let failed_paths = paths.clone();
    let weak = ui.as_weak();
    let spawned = run_off_thread(
        "editor-probe",
        move || {
            paths
                .into_iter()
                .map(|p| {
                    let info = read_clip(&p);
                    (p, info)
                })
                .collect::<Vec<_>>()
        },
        move |results| {
            let _ = weak.upgrade_in_event_loop(move |ui| landed(&ui, ticket, results));
        },
    );
    if !spawned {
        EDITOR.with(|e| failed_paths.iter().for_each(|p| e.borrow_mut().loader.probe_finished(p, ticket)));
        set_status(ui, "cannot start the probe worker");
    }
}

/// Opens `paths` in the editor (Edit in Videos). A lone file that is already in the session is just selected. If the
/// session holds work the user is asked first ("Replace the current edit?") and nothing changes until they answer;
/// otherwise a new session replaces it. The page switches to the editor when the first clip has landed.
pub fn open_editor_with(ui: &App, paths: Vec<PathBuf>) {
    let decision = EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        let e = &mut *e;
        e.pending.request(e.session.as_ref(), paths)
    });
    match decision {
        Open::Select(i) => {
            EDITOR.with(|e| {
                if let Some(s) = e.borrow_mut().session.as_mut() {
                    s.select(i);
                }
            });
            refresh(ui);
            ui.set_page(4);
        }
        Open::Replace(paths) => load(ui, paths, Mode::Replace),
        Open::Ask => ui.set_replace_edit_open(true),
    }
}

/// Add files: the dialog opens at the output folder, owned by the app window, on a worker thread. The pick joins the
/// current session (or starts one). Editing is allowed while recording, so nothing here checks the recorder.
pub fn wire_add_files(ui: &App, opener: dialogs::FilesOpener, spawn: dialogs::Spawner) {
    let weak = ui.as_weak();
    ui.on_add_clips(move || {
        let Some(ui) = weak.upgrade() else { return };
        if FILES_DIALOG_OPEN.with(Cell::get) || !editing_allowed(&ui) {
            return;
        }
        let start = effective_dir(PathBuf::from(ui.get_out_dir().as_str()));
        let owner = dialogs::owner_of(ui.window());
        let prepared = dialogs::prepare_files(owner.as_ref(), Some(start), true);
        FILES_DIALOG_OPEN.with(|open| open.set(true));
        let weak_done = weak.clone();
        let started = dialogs::pick_files_with(opener, spawn, prepared, move |picked| {
            let _ = weak_done.upgrade_in_event_loop(move |ui| apply_pick(&ui, picked));
        });
        if let Err(e) = started {
            FILES_DIALOG_OPEN.with(|open| open.set(false));
            set_status(&ui, format!("Could not open the file dialog: {e}"));
        }
    });
}

fn apply_pick(ui: &App, picked: Vec<PathBuf>) {
    FILES_DIALOG_OPEN.with(|open| open.set(false));
    if !picked.is_empty() {
        load(ui, picked, Mode::Add);
    }
}

/// Hands the page its models and wires its callbacks.
pub fn wire(ui: &App) {
    EDITOR.with(|e| {
        let e = e.borrow();
        ui.set_segments(ModelRc::from(e.segments.clone()));
        ui.set_clips(ModelRc::from(e.clips.clone()));
    });
    wire_add_files(ui, dialogs::native_files, dialogs::spawn_thread);
    output::wire(ui);
    export::wire(ui);
    {
        let weak = ui.as_weak();
        ui.on_replace_edit_confirmed(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(paths) = EDITOR.with(|e| e.borrow_mut().pending.confirm()) {
                load(&ui, paths, Mode::Confirmed);
            }
        });
        ui.on_replace_edit_cancelled(|| EDITOR.with(|e| e.borrow_mut().pending.cancel()));
    }
    macro_rules! on {
        ($on:ident, |$app:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$on(move |$($a),*| {
                if let Some($app) = weak.upgrade() {
                    $body
                }
            });
        }};
    }
    preview::wire(ui);
    // a press on the timeline seeks once (a click: its frame shows at once); moving on seeks in a stream (a drag)
    on!(on_seek, |ui, f| apply_with(&ui, ui.get_scrubbing(), |s| seek_fraction(s, f)));
    on!(on_step_playhead, |ui, d| apply_with(&ui, true, |s| step_playhead(s, f64::from(d)))); // auto-repeat is a stream
    on!(on_split, |ui| if editing_allowed(&ui) { edit(&ui, |s| s.split_at_playhead()) });
    on!(on_remove_segment, |ui, i| if editing_allowed(&ui) { edit(&ui, |s| s.remove_segment(index(i, "part")?)) });
    on!(on_trim_segment, |ui, i, start, f| if editing_allowed(&ui) {
        edit_with(&ui, true, |s| {
            trim_to_fraction(s, index(i, "part")?, start, f);
            Ok(())
        })
    });
    on!(on_undo_cuts, |ui| if editing_allowed(&ui) { apply(&ui, Session::undo_cuts) });
    on!(on_adjust_changed, |ui| adjust_changed_with(&ui, schedule_render));
    on!(on_reset_adjust, |ui, name| reset_adjust_with(&ui, name.as_str(), schedule_render));
    on!(on_select_clip, |ui, i| edit(&ui, |s| {
        s.select(index(i, "clip")?);
        Ok(())
    }));
    on!(on_remove_clip, |ui, i| if editing_allowed(&ui) { edit(&ui, |s| s.remove_clip(index(i, "clip")?)) });
    on!(on_move_clip, |ui, a, b| if editing_allowed(&ui) {
        edit(&ui, |s| {
            s.move_clip(index(a, "clip")?, index(b, "clip")?);
            Ok(())
        })
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn info(dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            width: 1280,
            height: 720,
            fps: 30.0,
            fps_num: 30,
            fps_den: 1,
            pix_fmt: "yuv420p".into(),
            vcodec: "h264".into(),
            acodec: None,
            bit_rate: None,
            size_bytes: 0,
        }
    }

    /// An App wired like the real one, with a session of one 10 s clip already landed.
    pub(in crate::ui) fn app_with_session() -> App {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        wire(&ui);
        preview::fakes::use_recorder();
        let ticket = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, ticket, vec![(PathBuf::from("D:/v/a.mp4"), Ok(info(10.0)))]);
        ui
    }

    /// The session is gone (what closing it would do).
    pub(in crate::ui) fn close_session() {
        EDITOR.with(|e| e.borrow_mut().session = None);
    }

    fn texts(model: &VecModel<ClipRow>) -> Vec<String> {
        model.iter().map(|c| format!("{} {}", c.name, c.duration)).collect()
    }

    #[test]
    fn sync_model_edits_rows_in_place() {
        let m = VecModel::from(vec![1, 2, 3]);
        sync_model(&m, vec![1, 5, 3]);
        assert_eq!(m.iter().collect::<Vec<_>>(), [1, 5, 3]);
        sync_model(&m, vec![1]);
        assert_eq!(m.iter().collect::<Vec<_>>(), [1]);
        sync_model(&m, vec![1, 2, 3, 4]);
        assert_eq!(m.iter().collect::<Vec<_>>(), [1, 2, 3, 4]);
        sync_model(&m, vec![]);
        assert_eq!(m.row_count(), 0);
    }

    #[test]
    fn page_follows_the_session_through_every_operation() {
        let ui = app_with_session();
        assert!(ui.get_editor_open());
        assert_eq!((ui.get_duration_text().as_str(), ui.get_playhead_text().as_str()), ("0:10.0", "0:00.0"));
        let (segs, clips) = EDITOR.with(|e| (e.borrow().segments.clone(), e.borrow().clips.clone()));
        assert_eq!(texts(&clips), ["a.mp4 0:10.0"]);
        ui.invoke_seek(0.4);
        assert!((ui.get_playhead() - 0.4).abs() < 1e-6);
        assert_eq!(ui.get_playhead_text().as_str(), "0:04.0");
        ui.invoke_split();
        assert_eq!(segs.row_count(), 2);
        assert_eq!(ui.get_playhead_seg(), 1);
        ui.invoke_trim_segment(1, true, 0.5);
        assert!((segs.row_data(1).map_or(0.0, |s| s.from) - 0.5).abs() < 1e-6);
        assert!((ui.get_playhead() - 0.5).abs() < 1e-6, "the playhead follows the dragged edge");
        ui.invoke_step_playhead(1.0);
        assert!((ui.get_playhead() - 0.6).abs() < 1e-6, "{}", ui.get_playhead());
        ui.invoke_remove_segment(0);
        assert_eq!(segs.row_count(), 1);
        assert_eq!(ui.get_duration_text().as_str(), "0:05.0");
        // a refusal reaches the status line
        ui.invoke_remove_segment(0);
        assert_eq!(ui.get_status().as_str(), "Keep at least one part");
        ui.invoke_undo_cuts();
        assert_eq!((segs.row_count(), ui.get_duration_text().as_str()), (1, "0:10.0"));
        ui.invoke_split(); // in the gap's former place: playhead 5.0 is inside the whole clip again
        assert_eq!(segs.row_count(), 2);
        ui.invoke_split();
        assert_eq!(ui.get_status().as_str(), "Nothing to split here");
        // out-of-range input from the UI changes nothing
        ui.invoke_remove_segment(-1);
        ui.invoke_trim_segment(9, false, 0.1);
        ui.invoke_select_clip(7);
        assert_eq!(segs.row_count(), 2);
    }

    #[test]
    fn clips_are_added_selected_moved_and_removed() {
        let ui = app_with_session();
        let ticket = EDITOR.with(|e| e.borrow().loader.begin_add());
        landed(&ui, ticket, vec![(PathBuf::from("D:/v/b.mkv"), Ok(info(20.0))), (PathBuf::from("D:/v/c.mp4"), Ok(info(30.0)))]);
        let clips = EDITOR.with(|e| e.borrow().clips.clone());
        assert_eq!(texts(&clips), ["a.mp4 0:10.0", "b.mkv 0:20.0", "c.mp4 0:30.0"]);
        ui.invoke_select_clip(2);
        assert_eq!(ui.get_selected_clip(), 2);
        ui.invoke_move_clip(2, 0);
        assert_eq!(texts(&clips), ["c.mp4 0:30.0", "a.mp4 0:10.0", "b.mkv 0:20.0"]);
        assert_eq!(ui.get_selected_clip(), 0, "the selection follows its clip");
        ui.invoke_remove_clip(0);
        assert_eq!(texts(&clips), ["a.mp4 0:10.0", "b.mkv 0:20.0"]);
        assert_eq!(ui.get_duration_text().as_str(), "0:30.0");
    }

    #[test]
    fn unreadable_clips_are_skipped_and_named_and_late_results_ignored() {
        let ui = app_with_session();
        let add = EDITOR.with(|e| e.borrow().loader.begin_add());
        landed(&ui, add, vec![(PathBuf::from("D:/v/bad.mp4"), Err("Could not read bad.mp4: no video stream".into())), (PathBuf::from("D:/v/tiny.mp4"), Ok(info(0.05))), (PathBuf::from("D:/v/ok.mp4"), Ok(info(2.0)))]);
        assert_eq!(ui.get_status().as_str(), "Could not read bad.mp4: no video stream; Could not read tiny.mp4: Clip is too short to edit");
        assert_eq!(texts(&EDITOR.with(|e| e.borrow().clips.clone())), ["a.mp4 0:10.0", "ok.mp4 0:02.0"]);
        ui.invoke_remove_clip(1); // back to a clean session, so a replace lands without a question
        // Edit on another recording replaced the session while a pick was still probing
        let stale = EDITOR.with(|e| e.borrow().loader.begin_add());
        let first = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        let second = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, second, vec![(PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert_eq!(texts(&EDITOR.with(|e| e.borrow().clips.clone())), ["new.mp4 0:05.0"]);
        super::set_status(&ui, "untouched");
        landed(&ui, first, vec![(PathBuf::from("D:/v/late.mp4"), Ok(info(9.0)))]);
        landed(&ui, stale, vec![(PathBuf::from("D:/v/late2.mp4"), Err("boom".into()))]);
        assert_eq!(texts(&EDITOR.with(|e| e.borrow().clips.clone())), ["new.mp4 0:05.0"], "a late probe result changed the session");
        assert_eq!(ui.get_status().as_str(), "untouched", "a late failure must not show");
    }

    #[test]
    fn a_probe_that_lands_after_the_session_became_dirty_asks_instead_of_replacing() {
        let ui = app_with_session();
        ui.set_page(0);
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]); // clean: starts a probe
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace()); // (the ticket of that probe)
        ui.invoke_seek(0.4);
        ui.invoke_split(); // the user cut meanwhile
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert!(ui.get_replace_edit_open(), "the late landing must ask");
        assert_eq!((ui.get_page(), clip_names(), EDITOR.with(|e| e.borrow().segments.row_count())), (0, vec!["a.mp4 0:10.0".to_string()], 2), "the cuts survive");
        assert_eq!(ui.get_status().as_str(), "");
        // Keep editing forgets the file; Replace would open it (confirm starts a probe, nothing lands in this test)
        ui.invoke_replace_edit_cancelled();
        assert_eq!(EDITOR.with(|e| e.borrow_mut().pending.confirm()), None);
        // a clean session still lands without a question
        ui.invoke_undo_cuts();
        ui.set_replace_edit_open(false);
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert!(!ui.get_replace_edit_open());
        assert_eq!((ui.get_page(), clip_names()), (4, vec!["new.mp4 0:05.0".to_string()]));
        // an unreadable result on a dirty session shows its error, no question
        ui.invoke_seek(0.4);
        ui.invoke_split();
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/bad.mp4"), Err("Could not read bad.mp4: x".into()))]);
        assert!(!ui.get_replace_edit_open());
        assert_eq!(ui.get_status().as_str(), "Could not read bad.mp4: x");
    }

    const RED: [u8; 4] = [255, 0, 0, 255];

    #[test]
    fn a_click_loads_its_frame_at_once_while_a_drag_and_held_keys_wait_for_the_release() {
        use preview::fakes::{land_loads, take_counts, tick_after};
        let ui = app_with_session();
        assert_eq!(land_loads(&ui, RED), 1, "opening the clip loads the frame at 0 s");
        ui.invoke_seek(0.4); // a click on the timeline: not scrubbing
        assert_eq!(land_loads(&ui, RED), 1);
        ui.set_scrubbing(true); // the press moved: a drag
        ui.invoke_seek(0.5);
        ui.invoke_seek(0.6);
        ui.invoke_split();
        ui.invoke_trim_segment(1, true, 0.7);
        ui.invoke_trim_segment(1, true, 0.75);
        ui.invoke_step_playhead(0.1);
        ui.invoke_step_playhead(0.1);
        assert_eq!(land_loads(&ui, RED), 1, "only the split (not part of the stream) loads; the stream waits");
        assert_eq!(take_counts(), (0, 0));
        ui.set_scrubbing(false);
        ui.invoke_scrub_end(); // the release loads the last position
        assert_eq!(land_loads(&ui, RED), 1);
        ui.invoke_scrub_end();
        assert_eq!(take_counts(), (0, 0), "nothing left to load");
        ui.invoke_select_clip(0); // same clip, same frame: no reload
        assert_eq!(take_counts(), (0, 0));
        // held arrow keys: one load after they rest
        ui.invoke_step_playhead(1.0);
        ui.invoke_step_playhead(1.0);
        assert_eq!(take_counts(), (0, 0));
        tick_after(&ui, 1000);
        assert_eq!(land_loads(&ui, RED), 1);
    }

    #[test]
    fn schedule_render_renders_the_current_frame_after_the_debounce() {
        let ui = app_with_session();
        assert_eq!(preview::fakes::land_loads(&ui, RED), 1);
        assert_eq!(preview::fakes::shown_pixel(&ui), RED);
        assert_eq!(preview::fakes::take_counts(), (0, 0), "neutral adjustments: nothing to render");
        // the Adjustments panel changes the session, then asks for a render
        EDITOR.with(|e| e.borrow_mut().session.as_mut().map(|s| s.adjust.brightness = 40));
        schedule_render(&ui);
        schedule_render(&ui);
        preview::fakes::tick_after(&ui, 10);
        assert_eq!(preview::fakes::take_counts(), (0, 0), "the sliders have not rested yet");
        preview::fakes::tick_after(&ui, 1000);
        assert_eq!(preview::fakes::take_counts(), (0, 1), "one render of the frame already loaded, no new load");
        assert!(ui.get_preview_busy());
        // the noise note follows the session's adjustments at once
        EDITOR.with(|e| e.borrow_mut().session.as_mut().map(|s| s.adjust.noise_reduction = 20));
        schedule_render(&ui);
        assert!(ui.get_preview_note().as_str().starts_with("Noise reduction is not shown accurately"));
        // closing the session empties the preview
        EDITOR.with(|e| e.borrow_mut().session = None);
        refresh(&ui);
        assert_eq!((ui.get_preview_image().size().width, ui.get_preview_note().as_str()), (0, ""));
    }

    fn all(v: i32) -> Adj {
        Adj { exposure: v, highlights: v, shadows: v, contrast: v, brightness: v, black_point: v, saturation: v, vibrance: v, warmth: v, tint: v, sharpness: v, definition: v, noise_reduction: v, vignette: v }
    }

    fn session_adjust() -> Adjustments {
        EDITOR.with(|e| e.borrow().session.as_ref().map(|s| s.adjust.clone())).expect("a session")
    }

    #[test]
    fn adj_and_adjustments_map_field_for_field_and_clamp() {
        // 14 distinct values in table order: field i holds i + 1 (every field compared, none left out)
        let mut a = Adjustments::default();
        for (i, f) in adjust_ui::ADJ_FIELDS.iter().enumerate() {
            assert!(adjust_ui::set(&mut a, f.0, i as i32 + 1));
        }
        let expected = Adj {
            exposure: 1,
            highlights: 2,
            shadows: 3,
            contrast: 4,
            brightness: 5,
            black_point: 6,
            saturation: 7,
            vibrance: 8,
            warmth: 9,
            tint: 10,
            sharpness: 11,
            definition: 12,
            noise_reduction: 13,
            vignette: 14,
        };
        assert_eq!(adj_of(&a), expected);
        assert_eq!(adjustments_of(&expected), a, "round trip");
        let wild = Adj { exposure: 500, tint: -500, sharpness: -20, vignette: 101, ..Default::default() };
        let c = adjustments_of(&wild);
        assert_eq!((c.exposure, c.tint, c.sharpness, c.vignette), (100, -100, 0, 100));
        assert_eq!(adjustments_of(&all(i32::MAX)), adjustments_of(&all(1000)));
        assert_eq!(adjustments_of(&all(0)), Adjustments::default());
    }

    #[test]
    fn a_user_change_is_stored_clamped_and_schedules_exactly_one_render() {
        let ui = app_with_session();
        let calls = Cell::new(0);
        ui.set_adjust(Adj { exposure: 40, sharpness: -5, vignette: 130, ..Default::default() });
        adjust_changed_with(&ui, |_| calls.set(calls.get() + 1));
        assert_eq!(calls.get(), 1);
        let a = session_adjust();
        assert_eq!((a.exposure, a.sharpness, a.vignette), (40, 0, 100), "the Session holds engine values");
        let shown = ui.get_adjust();
        assert_eq!((shown.exposure, shown.sharpness, shown.vignette), (40, 0, 100), "the page shows what the session kept");
        // the change makes the session dirty (it has work worth asking about)
        assert!(EDITOR.with(|e| e.borrow().session.as_ref().is_some_and(|s| s.is_dirty())));
        // no session: nothing to store, nothing to schedule
        EDITOR.with(|e| e.borrow_mut().session = None);
        adjust_changed_with(&ui, |_| calls.set(calls.get() + 1));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_locked_panel_stores_and_schedules_nothing_and_gets_the_session_back() {
        let ui = app_with_session();
        let calls = Cell::new(0);
        ui.set_adjust(Adj { exposure: 40, ..Default::default() });
        adjust_changed_with(&ui, |_| calls.set(calls.get() + 1));
        ui.set_exporting(true);
        ui.set_adjust(Adj { exposure: -70, tint: 9, ..Default::default() });
        adjust_changed_with(&ui, |_| calls.set(calls.get() + 1));
        reset_adjust_with(&ui, "all", |_| calls.set(calls.get() + 1));
        assert_eq!(calls.get(), 1);
        assert_eq!((session_adjust().exposure, session_adjust().tint), (40, 0));
        assert_eq!((ui.get_adjust().exposure, ui.get_adjust().tint), (40, 0), "the page shows the session again");
        // editing stays possible while a recording runs: only `exporting` locks
        ui.set_exporting(false);
        ui.set_recording(true);
        ui.set_adjust(Adj { exposure: 12, ..Default::default() });
        adjust_changed_with(&ui, |_| calls.set(calls.get() + 1));
        assert_eq!((calls.get(), session_adjust().exposure), (2, 12));
    }

    #[test]
    fn resets_happen_in_the_session_and_unknown_targets_change_nothing() {
        let ui = app_with_session();
        let calls = Cell::new(0);
        let count = |_: &App| calls.set(calls.get() + 1);
        ui.set_adjust(all(30));
        adjust_changed_with(&ui, count);
        assert_eq!(calls.get(), 1);
        reset_adjust_with(&ui, "tint", count);
        assert_eq!((session_adjust().tint, session_adjust().warmth), (0, 30));
        reset_adjust_with(&ui, "detail", count);
        assert_eq!((session_adjust().sharpness, session_adjust().vignette, session_adjust().saturation), (0, 0, 30));
        reset_adjust_with(&ui, "bogus", count);
        reset_adjust_with(&ui, "Light", count);
        assert_eq!(calls.get(), 3, "an unknown target schedules nothing");
        assert_eq!(session_adjust().saturation, 30);
        reset_adjust_with(&ui, "all", count);
        assert_eq!((calls.get(), session_adjust()), (4, Adjustments::default()));
        // no session: nothing
        EDITOR.with(|e| e.borrow_mut().session = None);
        reset_adjust_with(&ui, "all", count);
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn the_wired_callbacks_render_once_after_the_sliders_rest() {
        use preview::fakes::{land_loads, take_counts, tick_after};
        let ui = app_with_session();
        assert_eq!(land_loads(&ui, RED), 1);
        // a drag: several changes in a row, one render after they rest
        for v in [10, 20, 30] {
            ui.set_adjust(Adj { brightness: v, ..Default::default() });
            ui.invoke_adjust_changed();
        }
        assert_eq!(session_adjust().brightness, 30);
        tick_after(&ui, 10);
        assert_eq!(take_counts(), (0, 0), "still moving");
        tick_after(&ui, 1000);
        assert_eq!(take_counts(), (0, 1), "one render of the loaded frame");
        // a reset through the page renders the neutral frame again (no render needed, the cache shows it)
        ui.invoke_reset_adjust("all".into());
        assert_eq!((session_adjust(), ui.get_adjust().brightness), (Adjustments::default(), 0));
        tick_after(&ui, 1000);
        assert_eq!(take_counts(), (0, 0));
    }

    #[test]
    fn opening_or_switching_clips_shows_the_sessions_sliders() {
        let ui = app_with_session();
        assert_eq!(ui.get_adjust().exposure, 0);
        EDITOR.with(|e| e.borrow_mut().session.as_mut().map(|s| s.adjust.exposure = 25));
        ui.set_adjust(Adj { exposure: -90, ..Default::default() }); // a stale page
        ui.invoke_select_clip(0);
        assert_eq!(ui.get_adjust().exposure, 25);
        // a replaced session starts from neutral sliders
        EDITOR.with(|e| e.borrow_mut().session = None);
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert_eq!(ui.get_adjust().exposure, 0);
    }

    #[test]
    fn a_late_landing_asks_only_for_readable_files_and_never_overwrites_a_newer_status() {
        let ui = app_with_session();
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        assert_eq!(ui.get_status().as_str(), "Opening new.mp4…");
        ui.invoke_seek(0.4);
        ui.invoke_split();
        super::set_status(&ui, "something newer");
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/bad.mp4"), Err("Could not read bad.mp4: x".into())), (PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert!(ui.get_replace_edit_open());
        assert_eq!(ui.get_status().as_str(), "something newer", "the question must not wipe a newer status");
        assert_eq!(EDITOR.with(|e| e.borrow_mut().pending.confirm()), Some(vec![PathBuf::from("D:/v/new.mp4")]), "the unreadable file is not offered");
        // the Opening status, when still the latest, ends with the question
        ui.set_replace_edit_open(false);
        ui.invoke_replace_edit_cancelled();
        super::set_status(&ui, "Opening new.mp4…");
        EDITOR.with(|e| e.borrow_mut().opening_gen = Some(status_generation()));
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Ok(info(5.0)))]);
        assert_eq!(ui.get_status().as_str(), "", "the Opening status ends with the question");
    }

    #[test]
    fn a_late_landing_of_a_file_the_dirty_session_already_holds_selects_it_without_asking() {
        let ui = app_with_session();
        let add = EDITOR.with(|e| e.borrow().loader.begin_add());
        landed(&ui, add, vec![(PathBuf::from("D:/v/b.mp4"), Ok(info(20.0)))]);
        ui.set_page(0);
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/b.mp4"), Ok(info(20.0)))]);
        assert!(!ui.get_replace_edit_open(), "no question for a file that is already open");
        assert_eq!((ui.get_page(), ui.get_selected_clip(), EDITOR.with(|e| e.borrow().clips.row_count())), (4, 1, 2));
    }

    #[test]
    fn a_failed_open_keeps_the_old_session() {
        let ui = app_with_session();
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/bad.mp4"), Err("Could not read bad.mp4: x".into()))]);
        assert_eq!(texts(&EDITOR.with(|e| e.borrow().clips.clone())), ["a.mp4 0:10.0"]);
        assert!(ui.get_editor_open());
    }

    #[test]
    fn edit_of_a_file_already_open_selects_it_instead_of_replacing() {
        let ui = app_with_session();
        let ticket = EDITOR.with(|e| e.borrow().loader.begin_add());
        landed(&ui, ticket, vec![(PathBuf::from("D:/v/b.mp4"), Ok(info(20.0)))]);
        ui.invoke_seek(0.5);
        ui.invoke_split(); // a cut in clip 0 that must survive
        ui.set_page(0);
        open_editor_with(&ui, vec![PathBuf::from("D:/v/b.mp4")]);
        assert_eq!((ui.get_page(), ui.get_replace_edit_open()), (4, false), "an open file is shown at once, without a question");
        assert_eq!(ui.get_selected_clip(), 1);
        assert_eq!(EDITOR.with(|e| e.borrow().clips.row_count()), 2, "the session was replaced");
        ui.invoke_select_clip(0);
        assert_eq!(EDITOR.with(|e| e.borrow().segments.row_count()), 2, "the cut is gone");
    }

    fn clip_names() -> Vec<String> {
        texts(&EDITOR.with(|e| e.borrow().clips.clone()))
    }

    #[test]
    fn edit_on_a_session_with_work_asks_first_and_each_answer_works() {
        let ui = app_with_session();
        ui.set_page(0);
        ui.invoke_seek(0.4);
        ui.invoke_split(); // work worth keeping
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        assert!(ui.get_replace_edit_open(), "no question for a session with cuts");
        assert_eq!((ui.get_page(), clip_names()), (0, vec!["a.mp4 0:10.0".to_string()]), "nothing changed before the answer");
        // a second Edit click while the question is up replaces the waiting file
        open_editor_with(&ui, vec![PathBuf::from("D:/v/other.mp4")]);
        // Keep editing: the files are forgotten, the session and the page stay
        ui.invoke_replace_edit_cancelled();
        super::set_status(&ui, "untouched");
        ui.invoke_replace_edit_confirmed();
        assert_eq!(ui.get_status().as_str(), "untouched", "a confirm after Keep editing has nothing to open");
        assert_eq!((ui.get_page(), clip_names()), (0, vec!["a.mp4 0:10.0".to_string()]));
        // Replace: the newest request opens; the editor shows when its first clip lands
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        open_editor_with(&ui, vec![PathBuf::from("D:/v/newer.mp4")]);
        ui.invoke_replace_edit_confirmed();
        assert_eq!(ui.get_status().as_str(), "Opening newer.mp4…");
        assert_eq!(ui.get_page(), 0, "the page switches only once a clip landed");
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_confirmed_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/newer.mp4"), Ok(info(5.0)))]);
        assert_eq!((ui.get_page(), clip_names()), (4, vec!["newer.mp4 0:05.0".to_string()]));
        assert_eq!(ui.get_status().as_str(), "", "the Opening status is cleared");
    }

    #[test]
    fn a_clean_session_is_replaced_without_a_question_and_a_failed_probe_stays_put() {
        let ui = app_with_session();
        ui.set_page(0);
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        assert!(!ui.get_replace_edit_open());
        assert_eq!((ui.get_status().as_str(), ui.get_page()), ("Opening new.mp4…", 0));
        // the probe fails: the user stays where they were and sees why
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Err("Could not read new.mp4: no video stream".into()))]);
        assert_eq!((ui.get_page(), ui.get_status().as_str()), (0, "Could not read new.mp4: no video stream"));
        assert_eq!(clip_names(), ["a.mp4 0:10.0"], "the old session is kept");
    }

    #[test]
    fn a_second_open_of_the_same_file_while_it_is_probing_is_ignored() {
        let ui = app_with_session();
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        let gen_before = status_generation();
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        assert_eq!(status_generation(), gen_before, "the repeated request started a second probe");
        // another file is a new request
        open_editor_with(&ui, vec![PathBuf::from("D:/v/other.mp4")]);
        assert_eq!(ui.get_status().as_str(), "Opening other.mp4…");
        // once the probe returned the file can be asked for again
        let t = EDITOR.with(|e| e.borrow_mut().loader.begin_replace());
        landed(&ui, t, vec![(PathBuf::from("D:/v/new.mp4"), Err("x".into())), (PathBuf::from("D:/v/other.mp4"), Err("x".into()))]);
        open_editor_with(&ui, vec![PathBuf::from("D:/v/new.mp4")]);
        assert_eq!(ui.get_status().as_str(), "Opening new.mp4…");
    }

    static OPENS: AtomicUsize = AtomicUsize::new(0);

    fn fake_files(prepared: dialogs::Prepared) -> Vec<PathBuf> {
        assert!(!prepared.owned);
        OPENS.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }

    #[test]
    fn add_files_opens_one_dialog_and_recovers_when_it_cannot_start() {
        super::super::test_support::install_platform();
        let ui = App::new().expect("app");
        let refuse: dialogs::Spawner = |_job| Err("no threads left".to_string());
        wire_add_files(&ui, fake_files, refuse);
        ui.invoke_add_clips();
        assert!(!FILES_DIALOG_OPEN.with(Cell::get), "a dialog that never started left Add files locked");
        assert_eq!(ui.get_status().as_str(), "Could not open the file dialog: no threads left");
        wire_add_files(&ui, fake_files, dialogs::spawn_thread);
        ui.invoke_add_clips();
        ui.invoke_add_clips(); // while the first one is up: ignored
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while OPENS.load(Ordering::SeqCst) < 1 {
            assert!(std::time::Instant::now() < deadline, "the dialog did not open");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(OPENS.load(Ordering::SeqCst), 1, "a second dialog stacked");
        // the pick lands on the UI thread (no event loop in tests: applied directly); an empty pick changes nothing
        apply_pick(&ui, Vec::new());
        assert!(!FILES_DIALOG_OPEN.with(Cell::get));
        assert!(!ui.get_editor_open());
    }
}
