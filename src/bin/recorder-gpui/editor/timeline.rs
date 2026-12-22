//! The timeline (`ui/components/timeline.slint`): kept parts are filled blocks, removed parts show the striped track,
//! the playhead is a red line with a grip, and the part under the playhead has a trim handle on each edge. Pressing or
//! dragging the track seeks; pressing next to a handle drags that edge instead.
//! Keys (when focused): Left/Right = 0.1 s, Shift+Left/Right = 1 s, Home/End = start/end, S = split,
//! Delete/Backspace = remove the part under the playhead.

use gpui::{
    canvas, div, fill, point, px, quad, size, App, BorderStyle, Bounds, ContentMask, Context, CursorStyle,
    DispatchPhase, Entity, FocusHandle, Hitbox, HitboxBehavior, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, Rgba, Styled,
    Subscription, Window,
};
use recorder::app::editor::Edit;

use crate::{state::AppState, theme};

/// Room beside the track so the handles and the grip at 0 and 1 stay inside.
pub const PAD: f32 = 8.0;
/// How close to an edge a press takes its handle.
pub const GRAB: f32 = 9.0;
const HEIGHT: f32 = 44.0;
const TRACK_Y: f32 = 12.0;
const TRACK_H: f32 = 28.0;

/// The fraction of the clip at `x` pixels from the left of a timeline `width` wide.
pub fn frac(x: f32, width: f32) -> f32 {
    ((x - PAD) / (width - 2.0 * PAD)).clamp(0.0, 1.0)
}

/// 1 / 2 when `x` is within reach of the start / end edge of `seg`, the part under the playhead (the nearer one),
/// else 0 (the playhead).
pub fn hit(x: f32, width: f32, seg: Option<(f32, f32)>, locked: bool) -> u8 {
    let Some((from, to)) = seg.filter(|_| !locked) else {
        return 0;
    };
    let track = width - 2.0 * PAD;
    let (start, end) = ((x - PAD - from * track).abs(), (x - PAD - to * track).abs());
    if start <= GRAB && start <= end {
        1
    } else if end <= GRAB {
        2
    } else {
        0
    }
}

/// What a key asks for.
#[derive(Debug, PartialEq)]
pub enum Key {
    Step(f64),
    Seek(f32),
    Split,
    Remove,
}

pub fn key(name: &str, shift: bool, ctrl_alt_meta: bool) -> Option<Key> {
    let step = if shift { 1.0 } else { 0.1 };
    Some(match name {
        _ if ctrl_alt_meta => return None,
        "left" => Key::Step(-step),
        "right" => Key::Step(step),
        "home" => Key::Seek(0.0),
        "end" => Key::Seek(1.0),
        "s" => Key::Split,
        "delete" | "backspace" => Key::Remove,
        _ => return None,
    })
}

/// What the current press moves, latched when the button went down.
#[derive(Clone, Copy)]
struct Press {
    /// 0 = the playhead, 1 = start handle, 2 = end handle.
    kind: u8,
    /// The part the handle was taken from.
    seg: i32,
}

/// What one frame draws.
struct Look {
    segments: Vec<(f32, f32)>,
    playhead: f32,
    /// The part whose handles can be grabbed.
    handles: Option<(f32, f32)>,
}

/// Playhead, kept parts and trim handles.
pub struct TimelineView {
    state: Entity<AppState>,
    focus: FocusHandle,
    press: Option<Press>,
    _observe: Subscription,
}

impl TimelineView {
    pub fn new(state: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> TimelineView {
        // a window closed in the middle of a drag never saw the release
        state.update(cx, |s, cx| end_scrub(s, cx));
        TimelineView {
            _observe: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
            focus: cx.focus_handle().tab_stop(true),
            press: None,
        }
    }

    fn edit(&self, edit: Edit, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| s.edit_session(edit, cx));
    }

    fn down(&mut self, x: f32, width: f32, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let s = self.state.read(cx);
        let Some(view) = s.ed.editor.view() else {
            return;
        };
        let part = view.playhead_seg.and_then(|i| Some((i, *view.segments.get(i)?)));
        let kind = hit(x, width, part.map(|p| p.1), s.ed.export.view.exporting);
        let seg = part.and_then(|p| i32::try_from(p.0).ok()).unwrap_or(0);
        self.press = Some(Press { kind, seg });
        if kind == 0 {
            self.edit(Edit::Seek(frac(x, width)), cx);
        }
        cx.notify();
    }

    fn drag(&mut self, x: f32, width: f32, cx: &mut Context<Self>) {
        let Some(Press { kind, seg }) = self.press else {
            return;
        };
        let f = frac(x, width);
        self.state.update(cx, |s, cx| {
            s.ed.scrubbing = true;
            // the controller drops a trim while an export runs
            let edit = if kind == 0 {
                Edit::Seek(f)
            } else {
                Edit::Trim(seg, kind == 1, f)
            };
            s.edit_session(edit, cx);
        });
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if self.press.take().is_some() {
            self.state.update(cx, |s, cx| end_scrub(s, cx));
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        let Some(key) = key(&event.keystroke.key, m.shift, m.control || m.alt || m.platform) else {
            return;
        };
        cx.stop_propagation();
        let s = self.state.read(cx);
        let exporting = s.ed.export.view.exporting;
        let edit = match key {
            Key::Step(d) => Some(Edit::Step(d)),
            Key::Seek(f) => Some(Edit::Seek(f)),
            Key::Split => (!exporting).then_some(Edit::Split),
            Key::Remove => s
                .ed
                .editor
                .view()
                .filter(|v| !exporting && v.segments.len() > 1)
                .and_then(|v| i32::try_from(v.playhead_seg?).ok())
                .map(Edit::RemoveSegment),
        };
        if let Some(edit) = edit {
            self.edit(edit, cx);
        }
    }
}

/// A drag is over: its last position is loaded without waiting.
fn end_scrub(s: &mut AppState, cx: &mut Context<AppState>) {
    if std::mem::take(&mut s.ed.scrubbing) {
        let fx = s.ed.preview.flush();
        s.preview_fx(fx, cx);
    }
}

impl Render for TimelineView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let locked = s.ed.export.view.exporting;
        let look = s.ed.editor.view().map(|v| Look {
            handles: v
                .playhead_seg
                .filter(|_| !locked)
                .and_then(|i| v.segments.get(i).copied()),
            playhead: v.playhead,
            segments: v.segments,
        });
        let (view, focus) = (cx.entity(), self.focus.clone());
        let holds_handle = self.press.is_some_and(|p| p.kind != 0);
        div()
            .debug_selector(|| "timeline".into())
            .w_full()
            .min_w(px(40.))
            .h(px(HEIGHT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(TimelineView::key_down))
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        if let Some(look) = &look {
                            draw(bounds, look, focus.is_focused(window), window, cx);
                        }
                        let cursor = if holds_handle {
                            CursorStyle::ResizeLeftRight
                        } else {
                            CursorStyle::PointingHand
                        };
                        window.set_cursor_style(cursor, &hitbox);
                        listen(view, bounds, hitbox, window);
                    },
                )
                .size_full(),
            )
    }
}

/// The pointer: a press starts on the timeline, its moves and release are followed anywhere.
fn listen(view: Entity<TimelineView>, bounds: Bounds<Pixels>, hitbox: Hitbox, window: &mut Window) {
    let width = bounds.size.width.as_f32();
    let left = bounds.left();
    let down = view.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx: &mut App| {
        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left && hitbox.is_hovered(window) {
            // the focus this sets must not be taken back by the default handling
            window.prevent_default();
            let x = (event.position.x - left).as_f32();
            down.update(cx, |this, cx| this.down(x, width, window, cx));
        }
    });
    let moved = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx: &mut App| {
        if phase == DispatchPhase::Bubble && moved.read(cx).press.is_some() {
            let x = (event.position.x - left).as_f32();
            moved.update(cx, |this, cx| match event.pressed_button {
                Some(MouseButton::Left) => this.drag(x, width, cx),
                // the release went elsewhere
                _ => this.release(cx),
            });
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx: &mut App| {
        // capture: nothing above may swallow the end of a drag
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            view.update(cx, |this, cx| this.release(cx));
        }
    });
}

fn draw(bounds: Bounds<Pixels>, look: &Look, focused: bool, window: &mut Window, cx: &mut App) {
    let t = theme::current(cx);
    let at = |x: f32, y: f32, w: f32, h: f32| {
        Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h)))
    };
    let width = bounds.size.width.as_f32();
    let track_w = width - 2.0 * PAD;
    let track = at(PAD, TRACK_Y, track_w, TRACK_H);
    let ring = if focused { t.ring } else { t.border_hairline };
    window.paint_quad(quad(track, theme::RADIUS_SM, t.surface_1, px(1.), ring, BorderStyle::Solid));
    // the border is the cut line between two blocks that touch
    let cut = Rgba {
        r: t.info.r / 1.6,
        g: t.info.g / 1.6,
        b: t.info.b / 1.6,
        a: t.info.a,
    };
    window.with_content_mask(Some(ContentMask { bounds: track }), |window| {
        // removed parts show these stripes (the kept blocks cover them)
        for k in 0..(track_w / 7.0).floor().max(0.0) as u32 {
            window.paint_quad(fill(at(PAD + k as f32 * 7.0, TRACK_Y, 2.0, TRACK_H), t.surface_3));
        }
        for &(from, to) in &look.segments {
            let block = at(PAD + from * track_w, TRACK_Y, ((to - from) * track_w).max(2.0), TRACK_H);
            window.paint_quad(quad(block, px(0.), t.info, px(1.), cut, BorderStyle::Solid));
        }
    });
    if let Some((from, to)) = look.handles {
        for x in [PAD + from * track_w + 3.0, PAD + to * track_w - 7.0] {
            let handle = at(x, TRACK_Y + 5.0, 4.0, TRACK_H - 10.0);
            window.paint_quad(fill(handle, t.on_accent).corner_radii(px(2.)));
        }
    }
    let x = PAD + look.playhead.clamp(0.0, 1.0) * track_w;
    window.paint_quad(fill(at(x - 1.0, 4.0, 2.0, HEIGHT - 4.0), t.rec));
    window.paint_quad(fill(at(x - 5.0, 0.0, 10.0, 10.0), t.rec).corner_radii(px(5.)));
}

#[cfg(all(test, feature = "gpui-test", target_os = "linux"))]
mod tests;
