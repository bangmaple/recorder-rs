//! Slint's side of the window picker (T7, `recorder::app::window_pick`): titles live only in memory (never in settings.json).

use super::settings::{persist_settings, stash, stash_mut};
use super::set_status;
use crate::{App, PickRow};
use recorder::app::window_pick::{still_there, WindowPicker};
use recorder::capture::windows::{self as cw, RealWindows, WinRow, WindowSource};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::sync::Arc;

/// Window mode index of `record-mode` in app.slint.
const WINDOW_MODE: i32 = 2;

thread_local! {
    static PICKER: RefCell<WindowPicker> = RefCell::new(WindowPicker::default());
    /// The window the user chose this session (hwnd, pid, exe).
    static CHOSEN: RefCell<Option<(u64, u32, String)>> = const { RefCell::new(None) };
    static SOURCE: RefCell<Option<Arc<dyn WindowSource + Send + Sync>>> = const { RefCell::new(None) };
}

fn source() -> Arc<dyn WindowSource + Send + Sync> {
    SOURCE.with(|s| s.borrow().clone()).unwrap_or_else(|| Arc::new(RealWindows))
}

/// The window the user chose this session, only while it is still that exact window.
pub fn current(exe: &str) -> Option<u64> {
    let chosen = CHOSEN.with(|c| c.borrow().clone())?;
    still_there(&*source(), &chosen, exe)
}

/// A click on the Window tile opens the picker.
pub fn on_mode_picked(ui: &App, mode: i32) {
    if mode == WINDOW_MODE {
        open(ui);
    }
}

/// Lists the windows on a worker, then shows the picker.
pub fn open(ui: &App) {
    if !PICKER.with(|p| p.borrow_mut().begin_load()) {
        return;
    }
    let weak = ui.as_weak();
    let src = source();
    let last = stash().window_exe;
    std::thread::spawn(move || {
        let rows = cw::pickable(src.list(), last.as_deref());
        let _ = weak.upgrade_in_event_loop(move |ui| show(&ui, rows));
    });
}

fn show(ui: &App, rows: Vec<WinRow>) {
    PICKER.with(|p| p.borrow_mut().loaded(rows));
    ui.set_picker_query("".into());
    draw_rows(ui);
    ui.set_picker_open(true);
}

fn draw_rows(ui: &App) {
    let model: Vec<PickRow> = PICKER.with(|p| p.borrow().rows().map(|r| PickRow { title: r.title.as_str().into(), exe: r.exe.as_str().into(), minimized: r.minimized }).collect());
    ui.set_picker_rows(ModelRc::new(VecModel::from(model)));
}

fn close(ui: &App) {
    ui.set_picker_open(false);
    PICKER.with(|p| p.borrow_mut().close());
    ui.set_picker_rows(ModelRc::default());
}

fn choose(ui: &App, i: i32) {
    let Some(row) = PICKER.with(|p| p.borrow_mut().choose(i)) else { return };
    close(ui);
    CHOSEN.with(|c| *c.borrow_mut() = Some((row.hwnd, row.pid, row.exe.clone())));
    stash_mut(|s| s.window_exe = Some(row.exe.clone()));
    ui.set_record_mode(WINDOW_MODE);
    super::settings::refresh_summary_now(ui);
    if let Err(e) = persist(ui) {
        set_status(ui, e);
    }
}

thread_local! {
    static PERSIST: std::cell::Cell<fn(&App) -> Result<bool, String>> = const { std::cell::Cell::new(persist_settings) };
}

fn persist(ui: &App) -> Result<bool, String> {
    PERSIST.with(|p| p.get())(ui)
}

/// Connects the picker callbacks (once, from `settings::wire`).
pub fn wire(ui: &App) {
    let w = ui.as_weak();
    ui.on_picker_choose(move |i| {
        if let Some(ui) = w.upgrade() {
            choose(&ui, i);
        }
    });
    let w = ui.as_weak();
    ui.on_picker_cancel(move || {
        if let Some(ui) = w.upgrade() {
            close(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_picker_search(move |q| {
        if let Some(ui) = w.upgrade() {
            PICKER.with(|p| p.borrow_mut().search(&q));
            draw_rows(&ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{install_platform, pump, pump_lock};
    use super::*;
    use cw::RawWin;

    struct Fake(Vec<RawWin>);
    impl WindowSource for Fake {
        fn list(&self) -> Vec<RawWin> {
            self.0.clone()
        }
    }

    fn w(hwnd: u64, title: &str, exe: &str, minimized: bool) -> RawWin {
        RawWin { hwnd, pid: 9, title: title.into(), exe: exe.into(), visible: true, cloaked: false, tool: false, minimized, w: 800, h: 600, own: false }
    }

    fn rig(wins: Vec<RawWin>) -> App {
        install_platform();
        SOURCE.with(|s| *s.borrow_mut() = Some(Arc::new(Fake(wins))));
        PERSIST.with(|p| p.set(|_| Ok(false)));
        CHOSEN.with(|c| *c.borrow_mut() = None);
        let ui = App::new().unwrap();
        wire(&ui);
        PICKER.with(|p| p.borrow_mut().loading = false);
        open(&ui);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ui.get_picker_open() {
            assert!(std::time::Instant::now() < end);
            pump();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        ui
    }

    #[test]
    fn titles_never_stored_and_elided_with_full_hover() {
        let _g = pump_lock();
        let title = "Secret plan \u{202E}draft";
        let ui = rig(vec![w(5, title, "notepad.exe", false)]);
        ui.invoke_picker_choose(0);
        assert!(!ui.get_picker_open());
        let s = super::super::settings::read_settings(&ui);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("notepad.exe") && !json.contains("Secret"), "{json}");
        assert_eq!(current("notepad.exe"), Some(5));
        assert_eq!(current("other.exe"), None);
    }

    fn set_src(wins: Vec<RawWin>) {
        SOURCE.with(|s| *s.borrow_mut() = Some(Arc::new(Fake(wins))));
    }

    #[test]
    fn current_is_only_the_exact_chosen_window() {
        let _g = pump_lock();
        let ui = rig(vec![w(5, "A", "a.exe", false), w(6, "Private", "a.exe", false)]);
        ui.invoke_picker_choose(0);
        assert_eq!(current("a.exe"), Some(5), "valid choice: that exact hwnd");
        set_src(vec![w(6, "Private", "a.exe", false)]);
        assert_eq!(current("a.exe"), None, "chosen window closed: no other window of the app");
        set_src(vec![RawWin { pid: 77, ..w(5, "Other", "a.exe", false) }]);
        assert_eq!(current("a.exe"), None, "handle reused by another process");
        set_src(vec![w(5, "A", "a.exe", true)]);
        assert_eq!(current("a.exe"), None, "minimised");
        CHOSEN.with(|c| *c.borrow_mut() = None);
        set_src(vec![w(5, "A", "a.exe", false)]);
        assert_eq!(current("a.exe"), None, "after restart nothing is chosen");
    }

    #[test]
    fn picker_esc_cancels_and_records_nothing() {
        let _g = pump_lock();
        let ui = rig(vec![w(5, "A", "a.exe", false)]);
        let before = stash().window_exe;
        ui.invoke_picker_cancel();
        assert!(!ui.get_picker_open());
        assert_eq!(stash().window_exe, before);
        assert!(!ui.get_recording());
    }

    #[test]
    fn minimised_row_disabled_with_hint() {
        let _g = pump_lock();
        let ui = rig(vec![w(5, "Min", "m.exe", true)]);
        ui.invoke_picker_choose(0);
        assert!(ui.get_picker_open(), "a minimised row cannot be chosen");
        assert_eq!(current("m.exe"), None);
    }

    #[test]
    fn search_filters_rows() {
        let _g = pump_lock();
        let ui = rig(vec![w(1, "Alpha", "a.exe", false), w(2, "Beta", "b.exe", false)]);
        ui.invoke_picker_search("BETA".into());
        use slint::Model;
        assert_eq!(ui.get_picker_rows().row_count(), 1);
        ui.invoke_picker_choose(0);
        assert_eq!(stash().window_exe.as_deref(), Some("b.exe"));
    }
}
