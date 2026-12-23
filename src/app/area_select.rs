//! Area selector (T6): one dimmed, capture-excluded window per monitor; the drag picks a rectangle on one of them.
//! While an Area recording runs, a thin outline sits just outside the recorded area (also excluded from capture,
//! never shown when the OS refuses the exclusion). The windows themselves belong to the front end.

use crate::capture::area::{self, Key, Monitor, SelOutcome, SelState};
use crate::capture::RectPx;
use crate::settings::AreaSel;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Record,
    Shot,
}

/// (monitor device name, `HMONITOR`, area relative to that monitor in physical px), or `None` when cancelled.
pub type Picked = Option<(String, u64, RectPx)>;
pub type Done = Box<dyn FnOnce(Picked) + Send>;

/// The outline window around a desktop rect and whether it is excluded from capture; dropping it hides it.
pub type OutlineOpen = fn(RectPx) -> Option<(Box<dyn std::any::Any>, bool)>;

thread_local! {
    static OPEN: Cell<fn(Purpose, Done)> = const { Cell::new(open_none) };
    static OUTLINE_OPEN: Cell<OutlineOpen> = const { Cell::new(|_| None) };
    static OUTLINE: RefCell<Option<Box<dyn std::any::Any>>> = const { RefCell::new(None) };
    static MONITORS: Cell<fn() -> Vec<Monitor>> = const { Cell::new(area::monitors) };
}

/// No selector window installed: answer "cancelled".
fn open_none(_purpose: Purpose, done: Done) {
    done(None)
}

/// Opens the selector on every monitor (UI thread, returns at once); `done` runs once on the UI thread.
pub fn open(purpose: Purpose, done: Done) {
    OPEN.with(Cell::get)(purpose, done)
}

#[doc(hidden)]
pub fn use_opener(f: fn(Purpose, Done)) {
    OPEN.with(|c| c.set(f));
}

/// Sets this UI thread's outline window factory. Without one there is no outline (`caps::Capability::AreaCapture`).
pub fn use_outline(f: OutlineOpen) {
    OUTLINE_OPEN.with(|c| c.set(f));
}

/// The attached monitors (tests swap the source).
pub fn monitors() -> Vec<Monitor> {
    MONITORS.with(Cell::get)()
}

#[doc(hidden)]
pub fn use_monitors(f: fn() -> Vec<Monitor>) {
    MONITORS.with(|c| c.set(f));
}

/// The saved area in desktop px, when its monitor is still there and it fits.
pub fn saved_rect(a: &AreaSel) -> Option<(u64, RectPx, RectPx)> {
    let mons = monitors();
    let list: Vec<(String, RectPx)> = mons.iter().map(|m| (m.name.clone(), m.rect)).collect();
    let (i, r) = area::validate_saved(a, &list)?;
    Some((mons[i].handle, mons[i].rect, r))
}

/// Shows the outline around desktop rect `r`; false (nothing shown) when it cannot be left out of the recording.
pub fn show_outline(r: RectPx) -> bool {
    hide_outline();
    let Some((w, excluded)) = OUTLINE_OPEN.with(Cell::get)(r) else { return false };
    if !excluded {
        return false; // `w` dropped: an outline inside the video would be worse than none
    }
    OUTLINE.with(|o| *o.borrow_mut() = Some(w));
    true
}

pub fn hide_outline() {
    // try_with: also safe from the exit path, after thread-local destruction has begun
    let w = OUTLINE.try_with(|o| o.borrow_mut().take()).ok().flatten();
    drop(w);
}

#[doc(hidden)]
pub fn outline_shown() -> bool {
    OUTLINE.with(|o| o.borrow().is_some())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Create the native window and keep it hidden (no taskbar button).
    Create,
    Exclude,
    Show,
}

/// Every window is created hidden, excluded from capture, then shown; false as soon as one step fails (the caller
/// cancels and hides them all, so a dimmed window that could end up in the video never stays).
pub fn bring_up_all(n: usize, op: &mut dyn FnMut(usize, Op) -> bool) -> bool {
    (0..n).all(|i| op(i, Op::Create) && op(i, Op::Exclude)) && (0..n).all(|i| op(i, Op::Show))
}

/// The selection across the selector windows (one per monitor, same index): at most one monitor holds a rectangle.
pub struct Selection {
    mons: Vec<(Monitor, SelState)>,
    active: Option<usize>,
}

impl Selection {
    pub fn new(monitors: Vec<Monitor>) -> Self {
        let mons = monitors.into_iter().map(|m| { let s = SelState { mon: m.rect, rect: None }; (m, s) }).collect();
        Selection { mons, active: None }
    }

    /// A drag from `a` to `b` (logical px of window `i`, whose scale factor is `scale`); clears the other monitors.
    pub fn drag(&mut self, i: usize, a: (f32, f32), b: (f32, f32), scale: f32) {
        self.active = Some(i);
        for (j, (m, sel)) in self.mons.iter_mut().enumerate() {
            sel.rect = (j == i).then(|| area::normalize(area::to_physical(m.rect, scale, a.0, a.1), area::to_physical(m.rect, scale, b.0, b.1), m.rect)).flatten();
        }
    }

    /// A key pressed in window `i`, applied to the monitor last dragged on. None: stay open; Some(None): cancel.
    pub fn key(&mut self, i: usize, k: Key, shift: bool) -> Option<Picked> {
        let (m, sel) = self.mons.get_mut(self.active.unwrap_or(i))?;
        match sel.key(k, shift) {
            SelOutcome::Continue => None,
            SelOutcome::Cancel => Some(None),
            SelOutcome::Confirm(r) => Some(Some((m.name.clone(), m.handle, RectPx { x: r.x - m.rect.x, y: r.y - m.rect.y, w: r.w, h: r.h }))),
        }
    }

    /// The `Monitor::handle` of window `i`.
    pub fn handle(&self, i: usize) -> Option<u64> {
        self.mons.get(i).map(|(m, _)| m.handle)
    }

    /// The selection in window `i`'s logical px (x, y, w, h).
    pub fn local(&self, i: usize, scale: f32) -> Option<[f32; 4]> {
        let (m, sel) = self.mons.get(i)?;
        let r = sel.rect?;
        Some([r.x - m.rect.x, r.y - m.rect.y, r.w, r.h].map(|v| v as f32 / scale))
    }

    /// "{w} × {h}" in physical px.
    pub fn label(&self, i: usize) -> Option<String> {
        self.mons.get(i)?.1.rect.map(|r| format!("{} × {}", r.w, r.h))
    }
}

#[doc(hidden)]
pub mod fake {
    use super::*;

    thread_local! {
        /// What the fake selector answers, and the purposes it was opened with.
        static ANSWER: RefCell<Option<(String, u64, RectPx)>> = const { RefCell::new(None) };
        pub static OPENED: RefCell<Vec<Purpose>> = const { RefCell::new(Vec::new()) };
    }

    fn open(p: Purpose, done: Done) {
        OPENED.with(|o| o.borrow_mut().push(p));
        done(ANSWER.with(|a| a.borrow().clone()));
    }

    fn mons() -> Vec<Monitor> {
        vec![Monitor { name: r"\\.\DISPLAY1".into(), rect: RectPx { x: 0, y: 0, w: 1920, h: 1080 }, handle: 65537 }]
    }

    /// An outline that is only remembered; excluded unless `indicator::fake::refuse_exclusion`.
    fn outline(r: RectPx) -> Option<(Box<dyn std::any::Any>, bool)> {
        Some((Box::new(r), !crate::app::indicator::fake::refused()))
    }

    pub fn install(answer: Option<(String, u64, RectPx)>) {
        use_opener(open);
        use_monitors(mons);
        use_outline(outline);
        OPENED.with(|o| o.borrow_mut().clear());
        ANSWER.with(|a| *a.borrow_mut() = answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::area::{Key, Monitor};
    use crate::app::indicator;
    use crate::capture::RectPx;

    fn two() -> Selection {
        Selection::new(vec![
            Monitor { name: "A".into(), rect: RectPx { x: 0, y: 0, w: 1920, h: 1080 }, handle: 1 },
            Monitor { name: "B".into(), rect: RectPx { x: -2560, y: 0, w: 2560, h: 1440 }, handle: 2 },
        ])
    }

    #[test]
    fn a_window_knows_its_monitors_handle() {
        let s = two();
        assert_eq!((s.handle(0), s.handle(1), s.handle(2)), (Some(1), Some(2), None));
    }

    #[test]
    fn drag_scales_and_stays_on_one_monitor() {
        let mut s = two();
        s.drag(1, (10., 10.), (210., 160.), 1.5);
        assert_eq!(s.label(1).as_deref(), Some("300 × 224"));
        assert_eq!(s.local(1, 1.5), Some([10., 10., 200., 224. / 1.5]));
        assert_eq!(s.local(0, 1.0), None);
        s.drag(0, (0., 0.), (200., 200.), 1.0);
        assert_eq!((s.label(1), s.local(1, 1.5)), (None, None), "the other monitor is cleared");
        assert_eq!(s.local(0, 1.0), Some([0., 0., 200., 200.]));
    }

    #[test]
    fn enter_confirms_relative_to_the_monitor() {
        let mut s = two();
        s.drag(1, (10., 10.), (210., 160.), 1.5);
        // the key may arrive in another monitor's window: the selection's monitor answers
        assert_eq!(s.key(0, Key::Enter, false), Some(Some(("B".into(), 2, RectPx { x: 15, y: 15, w: 300, h: 224 }))));
    }

    #[test]
    fn esc_cancels_and_enter_without_selection_stays() {
        let mut s = two();
        assert_eq!(s.key(0, Key::Enter, false), None);
        assert_eq!(s.key(0, Key::Esc, false), Some(None));
        assert_eq!(s.key(9, Key::Esc, false), None, "no such window");
    }

    #[test]
    fn selector_windows_are_excluded_before_they_are_shown() {
        let mut log = Vec::new();
        assert!(bring_up_all(2, &mut |i, op| {
            log.push((i, op));
            true
        }));
        let pos = |i, o| log.iter().position(|e| *e == (i, o)).unwrap();
        for i in 0..2 {
            assert!(pos(i, Op::Create) < pos(i, Op::Exclude) && pos(i, Op::Exclude) < pos(i, Op::Show), "{log:?}");
        }
        assert!(pos(1, Op::Exclude) < pos(0, Op::Show), "no window is shown before every one is excluded");
    }

    #[test]
    fn selector_cancels_unless_every_window_is_up_and_excluded() {
        let mut shown = 0;
        assert!(!bring_up_all(2, &mut |i, op| {
            shown += (op == Op::Show) as u32;
            !(i == 1 && op == Op::Exclude)
        }));
        assert_eq!(shown, 0, "nothing shown when one window cannot be excluded");
        assert!(!bring_up_all(1, &mut |_, op| op != Op::Show));
    }

    #[test]
    fn outline_hidden_when_exclusion_unavailable() {
        indicator::fake::install();
        fake::install(None);
        indicator::fake::refuse_exclusion(true);
        assert!(!show_outline(RectPx { x: 0, y: 0, w: 640, h: 360 }));
        assert!(!outline_shown());
        indicator::fake::refuse_exclusion(false);
        assert!(show_outline(RectPx { x: 0, y: 0, w: 640, h: 360 }));
        assert!(outline_shown());
        hide_outline();
        assert!(!outline_shown());
    }
}
