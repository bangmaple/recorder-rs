//! The editor preview: the frame under the playhead, with the adjustments applied, shown in `preview-image`.
//!
//! Decoding a frame (`load_frame`) and filtering it (`render`) run ffmpeg, so both happen on workers; their results
//! come back through `upgrade_in_event_loop` and are dropped unless they are the newest of their kind
//! (`PreviewGen`). A drag on the timeline moves the playhead on every step, so while one is going on the frame is
//! only asked for once the playhead has rested 100 ms (and at the release); slider changes wait 150 ms. The decisions
//! are made on the UI thread under one `RefCell` borrow that is never held while a Slint property is set or a worker
//! is started: each step returns the `Effects` to apply afterwards.

use crate::App;
use recorder::editor::adjust::Adjustments;
use recorder::editor::preview::{load_frame, render, FrameCache};
use recorder::editor::preview_state::{need_reload, note_for, shown, Debouncer, FrameCacheSet, FrameKey, PreviewGen, Shown};
use recorder::videos_state::run_off_thread;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};
use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Width the frames are decoded at (`load_frame` never upscales a narrower source).
const PREVIEW_WIDTH: u32 = 960;
/// How long the playhead must rest during a drag before its frame is loaded.
const SEEK_DELAY: Duration = Duration::from_millis(100);
/// How long the sliders must rest before the frame is filtered again.
const ADJUST_DELAY: Duration = Duration::from_millis(150);
/// How often the debounce timers are looked at while one is pending.
const TICK: Duration = Duration::from_millis(20);

/// Largest picture `decode_png` accepts (a preview is 960 px wide; this only stops a corrupt header from asking for gigabytes).
const MAX_PIXELS: u64 = 64_000_000;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Decodes a PNG into RGBA8 pixels (palette, gray, alpha-less and 16-bit images are expanded).
fn decode_png(data: &[u8]) -> Result<Pixels, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| format!("not a PNG: {e}"))?;
    let (w, h) = reader.info().size();
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err("the picture is too large".to_string()); // before anything is allocated for it
    }
    let mut raw = vec![0u8; reader.output_buffer_size().ok_or("the picture is too large")?];
    let frame = reader.next_frame(&mut raw).map_err(|e| format!("bad PNG: {e}"))?;
    if frame.width == 0 || frame.height == 0 {
        return Err("the picture is empty".to_string());
    }
    let raw = &raw[..frame.buffer_size()];
    let mut pixels = Pixels::new(frame.width, frame.height);
    let out = pixels.make_mut_slice().iter_mut();
    match frame.color_type {
        png::ColorType::Rgba => out.zip(raw.chunks_exact(4)).for_each(|(o, p)| *o = Rgba8Pixel::new(p[0], p[1], p[2], p[3])),
        png::ColorType::Rgb => out.zip(raw.chunks_exact(3)).for_each(|(o, p)| *o = Rgba8Pixel::new(p[0], p[1], p[2], 255)),
        png::ColorType::Grayscale => out.zip(raw.iter()).for_each(|(o, &g)| *o = Rgba8Pixel::new(g, g, g, 255)),
        png::ColorType::GrayscaleAlpha => out.zip(raw.chunks_exact(2)).for_each(|(o, p)| *o = Rgba8Pixel::new(p[0], p[0], p[0], p[1])),
        png::ColorType::Indexed => return Err("the picture has an unexpanded palette".to_string()),
    }
    Ok(pixels)
}

/// A PNG (what ffmpeg writes) as a Slint image. The workers decode to pixel buffers instead (an `Image` cannot leave
/// the UI thread), so this one-call form is only used by tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn png_to_image(png: &[u8]) -> Result<Image, String> {
    decode_png(png).map(Image::from_rgba8)
}

/// What the preview should show: the frame at `key`, filtered with `adjust`.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub key: FrameKey,
    pub adjust: Adjustments,
}

/// Work for a worker thread.
#[derive(Clone, Debug)]
enum Work {
    /// Decode the frame at `key` (or just unpack `have`, a frame already decoded earlier).
    Load { gen: u64, key: FrameKey, have: Option<Arc<FrameCache>> },
    Render { gen: u64, cache: Arc<FrameCache>, adj: Adjustments },
}

struct LoadDone {
    gen: u64,
    key: FrameKey,
    /// The frame was decoded now (not taken from the cache set).
    fresh: bool,
    result: Result<(Arc<FrameCache>, Pixels), String>,
}

struct RenderDone {
    gen: u64,
    adj: Adjustments,
    result: Result<Pixels, String>,
}

/// Runs a worker job; a panic becomes an error, so the in-flight count always comes back down.
fn guarded<T>(job: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(job)).unwrap_or_else(|_| Err("the preview worker crashed".to_string()))
}

fn run_load(gen: u64, key: FrameKey, have: Option<Arc<FrameCache>>) -> LoadDone {
    let fresh = have.is_none();
    let result = guarded(|| {
        let cache = match have {
            Some(c) => c,
            None => Arc::new(load_frame(&key.path, key.time_ms as f64 / 1000.0, PREVIEW_WIDTH)?),
        };
        let pixels = decode_png(&cache.png)?;
        Ok((cache, pixels))
    });
    LoadDone { gen, key, fresh, result }
}

fn run_render(gen: u64, cache: &FrameCache, adj: Adjustments) -> RenderDone {
    let result = guarded(|| decode_png(&render(cache, &adj)?));
    RenderDone { gen, adj, result }
}

/// Starts `work` on a thread; false when none could be started.
type Spawner = fn(&App, Work) -> bool;

fn spawn_worker(ui: &App, work: Work) -> bool {
    let weak = ui.as_weak();
    match work {
        Work::Load { gen, key, have } => run_off_thread(
            "preview-load",
            move || run_load(gen, key, have),
            move |done| {
                let _ = weak.upgrade_in_event_loop(move |ui| load_landed(&ui, done));
            },
        ),
        Work::Render { gen, cache, adj } => run_off_thread(
            "preview-render",
            move || run_render(gen, &cache, adj),
            move |done| {
                let _ = weak.upgrade_in_event_loop(move |ui| render_landed(&ui, done));
            },
        ),
    }
}

/// Tests never start ffmpeg: the default spawner starts nothing (they install `fakes::record` to see the work).
fn default_spawner() -> Spawner {
    if cfg!(test) {
        |_, _| true
    } else {
        spawn_worker
    }
}

struct Ctl {
    gen: PreviewGen,
    frames: FrameCacheSet,
    /// The frame last asked for (decoded, or being decoded).
    requested: Option<FrameKey>,
    /// The newest playhead key of a drag that has not rested long enough yet.
    pending: Option<FrameKey>,
    seek_wait: Debouncer,
    render_wait: Debouncer,
    adj: Adjustments,
    compare: bool,
    /// The decoded frame behind the picture, its key and its unmodified pixels.
    frame: Option<(FrameKey, Arc<FrameCache>, Image)>,
    /// The frame run through the adjustments it was rendered with.
    rendered: Option<(Adjustments, Image)>,
    /// The render asked for last (running or waiting), with the adjustments it is for.
    rendering: Option<(u64, Adjustments)>,
    /// At most one load and one render run at a time (ffmpeg on a 4K source is heavy and a recording may be going on):
    /// the generation of the one running, and the newest request that arrived meanwhile (it starts when the running one
    /// returns, whether or not that one is still wanted).
    load_running: Option<u64>,
    render_running: Option<u64>,
    want_load: Option<(u64, FrameKey)>,
    want_render: Option<(u64, Arc<FrameCache>, Adjustments)>,
    error: Option<String>,
    timer: Timer,
    spawner: Spawner,
}

impl Ctl {
    fn new() -> Ctl {
        Ctl {
            gen: PreviewGen::default(),
            frames: FrameCacheSet::default(),
            requested: None,
            pending: None,
            seek_wait: Debouncer::default(),
            render_wait: Debouncer::default(),
            adj: Adjustments::default(),
            compare: false,
            frame: None,
            rendered: None,
            rendering: None,
            load_running: None,
            render_running: None,
            want_load: None,
            want_render: None,
            error: None,
            timer: Timer::default(),
            spawner: default_spawner(),
        }
    }

    /// Asks for the frame at `key` now.
    fn begin_frame(&mut self, fx: &mut Effects, key: FrameKey) {
        self.pending = None;
        self.seek_wait.reset();
        self.requested = Some(key.clone());
        let gen = self.gen.begin_load(); // the load that is running (if any) is stale from now on
        if self.load_running.is_some() {
            self.want_load = Some((gen, key));
        } else {
            self.start_load(fx, gen, key);
        }
    }

    fn start_load(&mut self, fx: &mut Effects, gen: u64, key: FrameKey) {
        self.load_running = Some(gen);
        let have = self.frames.get(&key);
        fx.spawn.push(Work::Load { gen, key, have });
    }

    fn start_render(&mut self, fx: &mut Effects, gen: u64, cache: Arc<FrameCache>, adj: Adjustments) {
        self.render_running = Some(gen);
        fx.spawn.push(Work::Render { gen, cache, adj });
    }

    /// Something is running or waiting whose result would still be shown.
    fn busy(&self) -> bool {
        self.load_running.is_some_and(|g| self.gen.accept_load(g))
            || self.render_running.is_some_and(|g| self.gen.accept_render(g))
            || self.want_load.is_some()
            || self.want_render.is_some()
    }

    /// Shows what the current frame, adjustments and compare state call for; starts a render when one is missing.
    fn show(&mut self, fx: &mut Effects) {
        let Some((_, cache, original)) = self.frame.clone() else { return };
        let needs_render = shown(&self.adj, false) == Shown::Adjusted;
        if !needs_render {
            self.gen.begin_render(); // whatever is rendering is for adjustments that no longer apply
            self.rendering = None;
            fx.image = Some(original);
        } else if self.compare {
            fx.image = Some(original);
        } else if let Some((_, image)) = self.rendered.as_ref().filter(|(a, _)| *a == self.adj) {
            fx.image = Some(image.clone());
        } else if !self.rendering.as_ref().is_some_and(|(g, a)| self.gen.accept_render(*g) && *a == self.adj) {
            let gen = self.gen.begin_render();
            self.rendering = Some((gen, self.adj.clone()));
            if self.render_running.is_some() {
                self.want_render = Some((gen, cache, self.adj.clone()));
            } else {
                self.start_render(fx, gen, cache, self.adj.clone());
            }
        }
    }

    /// The frame asked for last is the one behind the picture (nothing is loading).
    fn settled(&self) -> bool {
        match (&self.requested, &self.frame) {
            (Some(r), Some((k, _, _))) => r == k,
            (None, _) => true,
            (Some(_), None) => false,
        }
    }

    fn note(&self) -> String {
        match &self.error {
            Some(e) => format!("Preview failed: {e}"),
            None => note_for(&self.adj).unwrap_or_default().to_string(),
        }
    }

    /// The editor has no session any more: forget everything; results still in flight are stale.
    fn reset(&mut self, fx: &mut Effects) {
        self.gen.begin_load();
        self.frames = FrameCacheSet::default();
        self.requested = None;
        self.pending = None;
        self.seek_wait.reset();
        self.render_wait.reset();
        self.adj = Adjustments::default();
        self.compare = false;
        self.frame = None;
        self.rendered = None;
        self.rendering = None;
        self.want_load = None;
        self.want_render = None;
        self.error = None;
        self.timer.stop();
        fx.image = Some(Image::default());
        fx.close_compare = true;
    }
}

/// What a step decided; applied to the page after the state borrow ended.
#[derive(Default)]
struct Effects {
    image: Option<Image>,
    spawn: Vec<Work>,
    close_compare: bool,
}

thread_local! {
    static CTL: RefCell<Ctl> = RefCell::new(Ctl::new());
}

fn with<R>(f: impl FnOnce(&mut Ctl, &mut Effects) -> R) -> (R, Effects) {
    let mut fx = Effects::default();
    let r = CTL.with(|c| f(&mut c.borrow_mut(), &mut fx));
    (r, fx)
}

/// Puts `fx` on the page, starts its workers and keeps the debounce timer running while something waits.
fn apply(ui: &App, fx: Effects) {
    let (busy, note, spawner, ticking) = CTL.with(|c| {
        let c = c.borrow();
        (c.busy(), c.note(), c.spawner, c.seek_wait.pending() || c.render_wait.pending())
    });
    if let Some(image) = fx.image {
        ui.set_preview_image(image);
    }
    if fx.close_compare {
        ui.set_compare_original(false);
    }
    ui.set_preview_busy(busy);
    ui.set_preview_note(note.into());
    if ticking {
        let weak = ui.as_weak();
        CTL.with(|c| {
            let c = c.borrow();
            if !c.timer.running() {
                c.timer.start(TimerMode::Repeated, TICK, move || {
                    if let Some(ui) = weak.upgrade() {
                        tick(&ui, Instant::now());
                    }
                });
            }
        });
    }
    for work in fx.spawn {
        let failed = !spawner(ui, work.clone());
        if failed {
            work_failed(ui, work);
        }
    }
}

/// A worker could not be started: the request fails like a failed run.
fn work_failed(ui: &App, work: Work) {
    let err = "cannot start the preview worker".to_string();
    match work {
        Work::Load { gen, key, .. } => load_landed(ui, LoadDone { gen, key, fresh: false, result: Err(err) }),
        Work::Render { gen, adj, .. } => render_landed(ui, RenderDone { gen, adj, result: Err(err) }),
    }
}

/// The session changed: show `target` (nothing: the editor has no session). `drag` marks a change that is part of a
/// stream (a drag on the timeline, held arrow keys): the frame is then only loaded once the stream rests.
pub fn update(ui: &App, target: Option<Target>, drag: bool) {
    update_at(ui, target, drag, Instant::now());
}

fn update_at(ui: &App, target: Option<Target>, drag: bool, now: Instant) {
    let ((), fx) = with(|c, fx| {
        let Some(t) = target else {
            c.reset(fx);
            return;
        };
        if t.adjust != c.adj {
            c.adj = t.adjust;
            c.render_wait.touch(now);
        }
        if need_reload(c.requested.as_ref(), &t.key) {
            if drag {
                c.pending = Some(t.key);
                c.seek_wait.touch(now);
            } else {
                c.begin_frame(fx, t.key);
            }
        } else {
            // back on the frame that is already there: nothing to load
            c.pending = None;
            c.seek_wait.reset();
        }
    });
    apply(ui, fx);
}

/// The debounce timers, looked at with the clock `now`.
fn tick(ui: &App, now: Instant) {
    let ((), fx) = with(|c, fx| {
        if c.seek_wait.due(now, SEEK_DELAY) {
            c.seek_wait.reset();
            if let Some(key) = c.pending.take().filter(|k| need_reload(c.requested.as_ref(), k)) {
                c.begin_frame(fx, key);
            }
        }
        if c.render_wait.due(now, ADJUST_DELAY) {
            c.render_wait.reset();
            if c.settled() {
                c.show(fx);
            } // else the frame being loaded renders with the newest adjustments when it lands
        }
        if !c.seek_wait.pending() && !c.render_wait.pending() {
            c.timer.stop();
        }
    });
    apply(ui, fx);
}

/// A drag on the timeline ended: its last position is loaded without waiting.
pub fn flush(ui: &App) {
    let ((), fx) = with(|c, fx| {
        c.seek_wait.reset();
        if let Some(key) = c.pending.take().filter(|k| need_reload(c.requested.as_ref(), k)) {
            c.begin_frame(fx, key);
        }
    });
    apply(ui, fx);
}

/// The Compare button went down (true: show the frame as it is) or up.
pub fn set_compare(ui: &App, on: bool) {
    let ((), fx) = with(|c, fx| {
        c.compare = on;
        c.show(fx);
    });
    apply(ui, fx);
}

fn load_landed(ui: &App, done: LoadDone) {
    let ((), fx) = with(|c, fx| {
        c.load_running = None;
        if let (true, Ok((cache, _))) = (done.fresh, &done.result) {
            c.frames.insert(done.key.clone(), cache.clone()); // a frame the user has moved on from is still worth keeping
        }
        if c.gen.accept_load(done.gen) {
            match done.result {
                Ok((cache, pixels)) => {
                    c.frame = Some((done.key, cache, Image::from_rgba8(pixels)));
                    c.rendered = None;
                    c.rendering = None;
                    c.error = None;
                    c.show(fx);
                }
                Err(e) => {
                    c.error = Some(e);
                    c.requested = None; // asking for this frame again must try again
                    // a frame of another clip must not stay behind the next slider change
                    if c.frame.as_ref().is_some_and(|(k, _, _)| k.path != done.key.path) {
                        c.frame = None;
                        c.rendered = None;
                        c.rendering = None;
                        c.gen.begin_render();
                        fx.image = Some(Image::default());
                    }
                }
            }
        }
        if let Some((gen, key)) = c.want_load.take() {
            c.start_load(fx, gen, key); // the newest request, made while that one ran
        }
    });
    apply(ui, fx);
}

fn render_landed(ui: &App, done: RenderDone) {
    let ((), fx) = with(|c, fx| {
        c.render_running = None;
        if c.gen.accept_render(done.gen) {
            c.rendering = None;
            match done.result {
                Ok(pixels) => {
                    let image = Image::from_rgba8(pixels);
                    c.error = None;
                    // adjustments that moved on meanwhile render again when their debounce is over
                    c.rendered = Some((done.adj, image.clone()));
                    if !c.compare {
                        fx.image = Some(image);
                    }
                }
                Err(e) => c.error = Some(e),
            }
        }
        if let Some((gen, cache, adj)) = c.want_render.take().filter(|(g, _, _)| c.gen.accept_render(*g)) {
            c.start_render(fx, gen, cache, adj);
        }
    });
    apply(ui, fx);
}

/// Hands the page its callbacks.
pub fn wire(ui: &App) {
    let weak = ui.as_weak();
    ui.on_compare_changed(move |on| {
        if let Some(ui) = weak.upgrade() {
            set_compare(&ui, on);
        }
    });
    let weak = ui.as_weak();
    ui.on_scrub_end(move || {
        if let Some(ui) = weak.upgrade() {
            flush(&ui);
        }
    });
}

/// Test scaffolding: the workers replaced by a recorder, their results fed in by hand.
#[cfg(test)]
pub(in crate::ui) mod fakes {
    use super::*;

    thread_local! {
        static SPAWNED: RefCell<Vec<Work>> = const { RefCell::new(Vec::new()) };
    }

    fn record(_: &App, work: Work) -> bool {
        SPAWNED.with(|s| s.borrow_mut().push(work));
        true
    }

    /// From now on this thread's preview records its work instead of starting workers.
    pub fn use_recorder() {
        CTL.with(|c| c.borrow_mut().spawner = record);
        SPAWNED.with(|s| s.borrow_mut().clear());
    }

    pub(super) fn spawned() -> Vec<Work> {
        SPAWNED.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    /// (loads, renders) recorded since the last call.
    pub fn take_counts() -> (usize, usize) {
        let w = spawned();
        let loads = w.iter().filter(|w| matches!(w, Work::Load { .. })).count();
        (loads, w.len() - loads)
    }

    pub(super) fn cache(name: &str, t: f64) -> Arc<FrameCache> {
        Arc::new(FrameCache { png: vec![1], width: 960, source: std::path::PathBuf::from(name), time_s: t })
    }

    pub(super) fn solid(rgba: [u8; 4]) -> Pixels {
        let mut p = Pixels::new(4, 2);
        p.make_mut_slice().iter_mut().for_each(|o| *o = Rgba8Pixel::new(rgba[0], rgba[1], rgba[2], rgba[3]));
        p
    }

    /// The frame the worker would have loaded for `work`, in the colour `rgba`.
    pub(super) fn land_load(ui: &App, work: &Work, rgba: [u8; 4]) {
        let Work::Load { gen, key, have } = work else { panic!("not a load: {work:?}") };
        let c = have.clone().unwrap_or_else(|| cache(&key.path.to_string_lossy(), key.time_ms as f64 / 1000.0));
        load_landed(ui, LoadDone { gen: *gen, key: key.clone(), fresh: have.is_none(), result: Ok((c, solid(rgba))) });
    }

    pub(super) fn land_render(ui: &App, work: &Work, rgba: [u8; 4]) {
        let Work::Render { gen, adj, .. } = work else { panic!("not a render: {work:?}") };
        render_landed(ui, RenderDone { gen: *gen, adj: adj.clone(), result: Ok(solid(rgba)) });
    }

    /// Lands every recorded load in `rgba`; how many there were.
    pub fn land_loads(ui: &App, rgba: [u8; 4]) -> usize {
        let w = spawned();
        w.iter().filter(|w| matches!(w, Work::Load { .. })).map(|w| land_load(ui, w, rgba)).count()
    }

    /// The debounce timers as they would be `ms` from now.
    pub fn tick_after(ui: &App, ms: u64) {
        tick(ui, Instant::now() + Duration::from_millis(ms));
    }

    pub fn shown_pixel(ui: &App) -> [u8; 4] {
        let px = ui.get_preview_image().to_rgba8().unwrap_or_else(|| panic!("no picture"));
        let p = px.as_slice()[0];
        [p.r, p.g, p.b, p.a]
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::{self, land_load, land_render, shown_pixel, spawned};
    use super::*;
    use crate::ui::test_support::install_platform;
    use recorder::editor::preview_state::key;
    use std::path::PathBuf;

    fn encode(width: u32, height: u32, color: png::ColorType, depth: png::BitDepth, data: &[u8], palette: Option<&[u8]>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(color);
        enc.set_depth(depth);
        if let Some(p) = palette {
            enc.set_palette(p.to_vec());
        }
        let mut w = enc.write_header().unwrap_or_else(|e| panic!("{e}"));
        w.write_image_data(data).unwrap_or_else(|e| panic!("{e}"));
        w.finish().unwrap_or_else(|e| panic!("{e}"));
        out
    }

    fn first_pixel(img: &Image) -> [u8; 4] {
        let px = img.to_rgba8().unwrap_or_else(|| panic!("no pixels"));
        let p = px.as_slice()[0];
        [p.r, p.g, p.b, p.a]
    }

    #[test]
    fn png_to_image_decodes_size_and_pixels() {
        // 4x2 RGBA: first pixel (10, 20, 30, 40), the rest grey
        let mut rgba = vec![100u8; 4 * 2 * 4];
        rgba[..4].copy_from_slice(&[10, 20, 30, 40]);
        let img = png_to_image(&encode(4, 2, png::ColorType::Rgba, png::BitDepth::Eight, &rgba, None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((img.size().width, img.size().height), (4, 2));
        assert_eq!(first_pixel(&img), [10, 20, 30, 40]);
        // RGB: no alpha in the file means opaque
        let mut rgb = vec![7u8; 3 * 3 * 3];
        rgb[..3].copy_from_slice(&[1, 2, 3]);
        let img = png_to_image(&encode(3, 3, png::ColorType::Rgb, png::BitDepth::Eight, &rgb, None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((img.size().width, img.size().height, first_pixel(&img)), (3, 3, [1, 2, 3, 255]));
        // gray 8 bit, and gray with alpha
        let img = png_to_image(&encode(2, 1, png::ColorType::Grayscale, png::BitDepth::Eight, &[9, 200], None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first_pixel(&img), [9, 9, 9, 255]);
        let img = png_to_image(&encode(2, 1, png::ColorType::GrayscaleAlpha, png::BitDepth::Eight, &[9, 50, 200, 255], None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first_pixel(&img), [9, 9, 9, 50]);
        // 16 bit RGB keeps the high byte
        let img = png_to_image(&encode(1, 1, png::ColorType::Rgb, png::BitDepth::Sixteen, &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc], None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first_pixel(&img), [0x12, 0x56, 0x9a, 255]);
        // palette: index 1 is (255, 0, 0)
        let img = png_to_image(&encode(2, 1, png::ColorType::Indexed, png::BitDepth::Eight, &[1, 0], Some(&[0, 0, 0, 255, 0, 0]))).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first_pixel(&img), [255, 0, 0, 255]);
        // 1 bit gray
        let img = png_to_image(&encode(8, 1, png::ColorType::Grayscale, png::BitDepth::One, &[0b1000_0000], None)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((img.size().width, first_pixel(&img)), (8, [255, 255, 255, 255]));
        // garbage and empty input are errors, not panics
        assert!(png_to_image(b"not a png").is_err());
        assert!(png_to_image(&[]).is_err());
    }

    /// A PNG with this header size and a stub of image data (enough for the decoder to start on it).
    fn png_with_header_size(w: u32, h: u32) -> Vec<u8> {
        fn crc(bytes: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in bytes {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let body: Vec<u8> = kind.iter().chain(data).copied().collect();
            out.extend(&body);
            out.extend(crc(&body).to_be_bytes());
        }
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend(w.to_be_bytes());
        ihdr.extend(h.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]); // 8 bit RGBA
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &[0x78, 0x01, 0x00]);
        out
    }

    #[test]
    fn a_corrupt_or_absurd_png_is_an_error_not_a_crash_or_a_huge_allocation() {
        // the header claims 100000 x 100000 RGBA (40 GB): refused before any buffer is made
        let e = decode_png(&png_with_header_size(100_000, 100_000)).err().unwrap_or_default();
        assert_eq!(e, "the picture is too large");
        let e = decode_png(&png_with_header_size(8_001, 8_000)).err().unwrap_or_default();
        assert!(!e.is_empty(), "just over 64 Mpx");
        // a real PNG cut short
        let full = encode(64, 64, png::ColorType::Rgba, png::BitDepth::Eight, &vec![7u8; 64 * 64 * 4], None);
        for cut in [4, 20, full.len() / 2, full.len() - 20] {
            assert!(decode_png(&full[..cut]).is_err(), "cut at {cut} of {}", full.len());
        }
        // bytes that are not a PNG at all
        assert!(decode_png(&[0x89, b'P', b'N', b'G', 0, 0, 0, 0]).is_err());
        // and a small valid one still decodes
        assert!(decode_png(&full).is_ok());
    }

    fn app() -> App {
        install_platform();
        let ui = App::new().unwrap_or_else(|e| panic!("{e}"));
        wire(&ui);
        fakes::use_recorder();
        ui
    }

    fn tgt(name: &str, t: f64, adjust: Adjustments) -> Target {
        Target { key: key(&PathBuf::from(name), t), adjust }
    }

    fn bright() -> Adjustments {
        Adjustments { brightness: 40, ..Adjustments::default() }
    }

    fn loads(w: &[Work]) -> usize {
        w.iter().filter(|w| matches!(w, Work::Load { .. })).count()
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    #[test]
    fn compare_original_shows_cache_unmodified() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, bright())), false);
        let w = spawned();
        assert_eq!(w.len(), 1, "one load first");
        land_load(&ui, &w[0], RED);
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Render { .. }]), "then the render of that frame: {w:?}");
        land_render(&ui, &w[0], GREEN);
        assert_eq!(shown_pixel(&ui), GREEN);
        set_compare(&ui, true);
        assert_eq!(shown_pixel(&ui), RED, "held: the decoded frame, untouched");
        assert!(spawned().is_empty(), "no ffmpeg run for the comparison");
        set_compare(&ui, false);
        assert_eq!(shown_pixel(&ui), GREEN, "released: the adjusted picture is back at once");
        assert!(spawned().is_empty(), "and it was not rendered again");
    }

    #[test]
    fn neutral_adjust_skips_render_and_reuses_cache() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        let w = spawned();
        land_load(&ui, &w[0], RED);
        assert!(spawned().is_empty(), "neutral adjustments need no render");
        assert_eq!(shown_pixel(&ui), RED);
        // a slider moves: after the debounce one render, on the cached frame
        let t0 = Instant::now();
        update_at(&ui, Some(tgt("a.mp4", 1.0, bright())), false, t0);
        assert!(spawned().is_empty(), "a render waits for the sliders to rest");
        tick(&ui, t0 + Duration::from_millis(149));
        assert!(spawned().is_empty());
        tick(&ui, t0 + Duration::from_millis(150));
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Render { adj, .. }] if adj.brightness == 40), "{w:?}");
        land_render(&ui, &w[0], GREEN);
        assert_eq!(shown_pixel(&ui), GREEN);
        // back to neutral: the cached frame shows at once, nothing is run
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        tick(&ui, Instant::now() + Duration::from_millis(500));
        assert!(spawned().is_empty());
        assert_eq!(shown_pixel(&ui), RED);
        // visiting other frames and coming back reuses the cached frame: no ffmpeg load
        for t in [2.0, 3.0] {
            update(&ui, Some(tgt("a.mp4", t, Adjustments::default())), false);
            let w = spawned();
            land_load(&ui, &w[0], BLUE);
        }
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Load { have: Some(_), .. }]), "the first frame is still cached: {w:?}");
        land_load(&ui, &w[0], RED);
        assert_eq!(shown_pixel(&ui), RED);
    }

    #[test]
    fn noise_note_appears_only_when_noise_used() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        assert_eq!(ui.get_preview_note().as_str(), "");
        let noisy = Adjustments { noise_reduction: 30, ..Adjustments::default() };
        update(&ui, Some(tgt("a.mp4", 1.0, noisy.clone())), false);
        assert_eq!(ui.get_preview_note().as_str(), "Noise reduction is not shown accurately in the preview. Export a short section to judge it.");
        update(&ui, Some(tgt("a.mp4", 1.0, bright())), false);
        assert_eq!(ui.get_preview_note().as_str(), "");
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments { noise_reduction: 0, ..noisy })), false);
        assert_eq!(ui.get_preview_note().as_str(), "");
    }

    fn no_picture(ui: &App) -> bool {
        ui.get_preview_image().size().width == 0
    }

    #[test]
    fn stale_preview_results_are_dropped_and_only_the_latest_request_follows_the_running_one() {
        let ui = app();
        let neutral = Adjustments::default;
        // three requests while a load runs: one worker only; the newest is started when the running one returns
        update(&ui, Some(tgt("a.mp4", 1.0, neutral())), false);
        update(&ui, Some(tgt("a.mp4", 2.0, neutral())), false);
        update(&ui, Some(tgt("a.mp4", 3.0, neutral())), false);
        let w = spawned();
        assert_eq!(loads(&w), 1, "at most one load runs: {w:?}");
        assert!(ui.get_preview_busy());
        land_load(&ui, &w[0], BLUE); // the running one is stale (two newer requests): nothing of it shows
        assert!(no_picture(&ui));
        let next = spawned();
        assert!(matches!(next.as_slice(), [Work::Load { key, .. }] if key.time_ms == 3000), "exactly one more load, of the latest key: {next:?}");
        assert!(ui.get_preview_busy(), "still busy: the newest request is running");
        land_load(&ui, &next[0], RED);
        assert_eq!(shown_pixel(&ui), RED);
        assert!(spawned().is_empty() && !ui.get_preview_busy());
        // the same for renders: three adjustments while one renders
        let at = || Instant::now() + Duration::from_secs(1);
        for b in [10, 60, 90] {
            update_at(&ui, Some(tgt("a.mp4", 3.0, Adjustments { brightness: b, ..neutral() })), false, Instant::now());
            tick(&ui, at());
        }
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Render { adj, .. }] if adj.brightness == 10), "one render runs: {w:?}");
        land_render(&ui, &w[0], BLUE);
        assert_eq!(shown_pixel(&ui), RED, "the stale render must not show");
        let next = spawned();
        assert!(matches!(next.as_slice(), [Work::Render { adj, .. }] if adj.brightness == 90), "one more render, of the latest adjustments: {next:?}");
        land_render(&ui, &next[0], GREEN);
        assert_eq!(shown_pixel(&ui), GREEN);
        assert!(spawned().is_empty());
        // a new frame load makes the render of the old frame stale
        update_at(&ui, Some(tgt("a.mp4", 3.0, Adjustments { brightness: 30, ..neutral() })), false, Instant::now());
        tick(&ui, at());
        let old_frame_render = spawned();
        assert_eq!(old_frame_render.len(), 1);
        update(&ui, Some(tgt("a.mp4", 5.0, Adjustments { brightness: 30, ..neutral() })), false);
        let load = spawned();
        assert_eq!(loads(&load), 1, "a load is not held back by a running render");
        land_render(&ui, &old_frame_render[0], BLUE);
        assert_eq!(shown_pixel(&ui), GREEN, "a render of the frame the playhead left must not show");
        land_load(&ui, &load[0], RED);
        let render_of_new = spawned();
        assert!(matches!(render_of_new.as_slice(), [Work::Render { cache, .. }] if (cache.time_s - 5.0).abs() < 1e-9), "{render_of_new:?}");
        // a failure of a stale request is not shown either, and the slot is free for the newest one
        update(&ui, Some(tgt("a.mp4", 6.0, neutral())), false);
        update(&ui, Some(tgt("a.mp4", 7.0, neutral())), false);
        let w = spawned();
        assert_eq!(loads(&w), 1);
        let Work::Load { gen, key, .. } = &w[0] else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen: *gen, key: key.clone(), fresh: true, result: Err("late boom".into()) });
        assert_eq!(ui.get_preview_note().as_str(), "");
        assert!(matches!(spawned().as_slice(), [Work::Load { key, .. }] if key.time_ms == 7000));
    }

    #[test]
    fn a_failed_worker_still_frees_its_slot_for_the_waiting_request() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        update(&ui, Some(tgt("a.mp4", 2.0, Adjustments::default())), false);
        let w = spawned();
        let Work::Load { gen, key, .. } = &w[0] else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen: *gen, key: key.clone(), fresh: true, result: Err("boom".into()) });
        assert_eq!(loads(&spawned()), 1, "the waiting load started although the running one failed");
        // a worker that could not even start: its failure lands at once and frees the slot
        CTL.with(|c| *c.borrow_mut() = Ctl::new());
        CTL.with(|c| c.borrow_mut().spawner = |_, _| false);
        update(&ui, Some(tgt("a.mp4", 3.0, Adjustments::default())), false);
        assert!(!ui.get_preview_busy(), "busy must not stick");
        CTL.with(|c| assert!(c.borrow().load_running.is_none()));
        // a panicking worker body is an error result, not a lost one
        let r: Result<(), String> = guarded(|| panic!("worker bug"));
        assert_eq!(r, Err("the preview worker crashed".to_string()));
    }

    #[test]
    fn busy_only_counts_work_whose_result_would_still_show() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        assert!(ui.get_preview_busy());
        update(&ui, None, false); // the session closed while the load runs
        assert!(!ui.get_preview_busy(), "the running load is stale");
        let w = spawned();
        land_load(&ui, &w[0], RED);
        assert!(!ui.get_preview_busy() && no_picture(&ui));
    }

    #[test]
    fn a_failed_load_of_another_clip_drops_the_old_frame() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, bright())), false);
        land_load(&ui, &spawned()[0], RED);
        land_render(&ui, &spawned()[0], GREEN);
        assert_eq!(shown_pixel(&ui), GREEN);
        update(&ui, Some(tgt("b.mp4", 0.0, bright())), false);
        let Work::Load { gen, key, .. } = spawned().remove(0) else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen, key, fresh: true, result: Err("no video stream".into()) });
        assert_eq!(ui.get_preview_note().as_str(), "Preview failed: no video stream");
        assert!(no_picture(&ui), "the picture of the other clip must not stay");
        // a slider change must not render the old clip's frame
        update_at(&ui, Some(tgt("b.mp4", 0.0, Adjustments { brightness: 70, ..Adjustments::default() })), false, Instant::now());
        tick(&ui, Instant::now() + Duration::from_secs(1));
        let retry = spawned();
        assert!(matches!(retry.as_slice(), [Work::Load { .. }]), "only a retry of the load, no render of the old frame: {retry:?}");
        let Work::Load { gen, key, .. } = &retry[0] else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen: *gen, key: key.clone(), fresh: true, result: Err("still no video stream".into()) });
        // the same clip failing at another time keeps its picture
        update(&ui, Some(tgt("c.mp4", 0.0, bright())), false);
        land_load(&ui, &spawned()[0], RED);
        land_render(&ui, &spawned()[0], GREEN);
        update(&ui, Some(tgt("c.mp4", 2.0, bright())), false);
        let Work::Load { gen, key, .. } = spawned().remove(0) else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen, key, fresh: true, result: Err("no frame at 2 s".into()) });
        assert_eq!(shown_pixel(&ui), GREEN);
    }

    #[test]
    fn a_drag_loads_only_when_the_debounced_key_changed() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        land_load(&ui, &spawned()[0], RED);
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // a drag: every step moves the playhead
        for (i, t) in [1.5, 2.0, 2.5, 3.0].iter().enumerate() {
            update_at(&ui, Some(tgt("a.mp4", *t, Adjustments::default())), true, ms(i as u64 * 30));
        }
        assert!(spawned().is_empty(), "no load while the playhead keeps moving");
        tick(&ui, ms(90 + 99));
        assert!(spawned().is_empty(), "100 ms of rest are needed");
        tick(&ui, ms(90 + 100));
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Load { key, .. }] if key.time_ms == 3000), "one load, of the last position: {w:?}");
        tick(&ui, ms(10_000));
        assert!(spawned().is_empty(), "the debounce fired once");
        land_load(&ui, &w[0], BLUE);
        // a drag that returns to the frame already shown: the debounced key did not change, no reload
        update_at(&ui, Some(tgt("a.mp4", 4.0, Adjustments::default())), true, ms(20_000));
        update_at(&ui, Some(tgt("a.mp4", 3.04, Adjustments::default())), true, ms(20_050)); // same 100 ms slot as 3.0
        tick(&ui, ms(30_000));
        flush(&ui);
        assert!(spawned().is_empty(), "back on the same frame: no reload");
        // the release loads the last position at once
        update_at(&ui, Some(tgt("a.mp4", 5.0, Adjustments::default())), true, ms(40_000));
        assert!(spawned().is_empty());
        flush(&ui);
        let w = spawned();
        assert!(matches!(w.as_slice(), [Work::Load { key, .. }] if key.time_ms == 5000), "{w:?}");
        // a click (not a drag) asks at once: it waits only for the load that is still running
        update(&ui, Some(tgt("a.mp4", 7.0, Adjustments::default())), false);
        assert!(spawned().is_empty());
        land_load(&ui, &w[0], BLUE);
        let next = spawned();
        assert!(matches!(next.as_slice(), [Work::Load { key, .. }] if key.time_ms == 7000), "{next:?}");
    }

    #[test]
    fn busy_while_in_flight_and_a_failure_keeps_the_picture_and_explains() {
        let ui = app();
        assert!(!ui.get_preview_busy());
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        assert!(ui.get_preview_busy(), "the load is in flight");
        land_load(&ui, &spawned()[0], RED);
        assert!(!ui.get_preview_busy());
        // the next frame fails to load
        update(&ui, Some(tgt("a.mp4", 2.0, Adjustments::default())), false);
        let Work::Load { gen, key, .. } = spawned().remove(0) else { panic!("load expected") };
        load_landed(&ui, LoadDone { gen, key, fresh: true, result: Err("no frame at 2 s".into()) });
        assert_eq!(ui.get_preview_note().as_str(), "Preview failed: no frame at 2 s");
        assert_eq!(shown_pixel(&ui), RED, "the previous image stays");
        assert!(!ui.get_preview_busy());
        // asking for the same frame again tries again; success clears the note
        update(&ui, Some(tgt("a.mp4", 2.0, Adjustments::default())), false);
        let w = spawned();
        assert_eq!(loads(&w), 1);
        land_load(&ui, &w[0], BLUE);
        assert_eq!((ui.get_preview_note().as_str(), shown_pixel(&ui)), ("", BLUE));
        // a failed render keeps the picture too
        update_at(&ui, Some(tgt("a.mp4", 2.0, bright())), false, Instant::now());
        tick(&ui, Instant::now() + Duration::from_secs(1));
        let Work::Render { gen, adj, .. } = spawned().remove(0) else { panic!("render expected") };
        render_landed(&ui, RenderDone { gen, adj, result: Err("preview timed out".into()) });
        assert_eq!(ui.get_preview_note().as_str(), "Preview failed: preview timed out");
        assert_eq!(shown_pixel(&ui), BLUE);
    }

    #[test]
    fn a_worker_that_cannot_start_fails_the_request_instead_of_hanging() {
        let ui = app();
        CTL.with(|c| c.borrow_mut().spawner = |_, _| false);
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        assert!(!ui.get_preview_busy());
        assert_eq!(ui.get_preview_note().as_str(), "Preview failed: cannot start the preview worker");
    }

    #[test]
    fn no_session_clears_the_preview() {
        let ui = app();
        update(&ui, Some(tgt("a.mp4", 1.0, Adjustments::default())), false);
        land_load(&ui, &spawned()[0], RED);
        ui.set_compare_original(true);
        update(&ui, None, false);
        assert_eq!(ui.get_preview_image().size().width, 0);
        assert!(!ui.get_compare_original() && !ui.get_preview_busy());
        assert_eq!(ui.get_preview_note().as_str(), "");
        // a load that was in flight lands late: nothing shows
        update(&ui, Some(tgt("a.mp4", 2.0, Adjustments::default())), false);
        let w = spawned();
        update(&ui, None, false);
        land_load(&ui, &w[0], BLUE);
        assert_eq!(ui.get_preview_image().size().width, 0);
    }

    /// `-c:v` for an H.264 encoder this ffmpeg has (`libx264`, else `libopenh264`); the bin crate cannot see the lib's test helper.
    fn h264_args() -> Vec<&'static str> {
        let out = std::process::Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output();
        if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264")) {
            vec!["-c:v", "libx264", "-preset", "ultrafast"]
        } else {
            vec!["-c:v", "libopenh264", "-b:v", "4M"]
        }
    }

    /// Needs ffmpeg on PATH: `cargo test --bin recorder-rs preview_end_to_end -- --ignored --nocapture`.
    #[test]
    #[ignore = "runs ffmpeg"]
    fn preview_end_to_end_on_generated_clip() {
        use recorder::editor::preview::mean_luma;
        let dir = std::env::temp_dir().join(format!("preview_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let clip = dir.join("clip.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=25:d=3"])
            .args(h264_args())
            .args(["-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        assert!(made.is_ok_and(|s| s.success()), "ffmpeg could not generate the clip");
        let t = Instant::now();
        let cache = load_frame(&clip, 1.0, PREVIEW_WIDTH).unwrap_or_else(|e| panic!("load_frame: {e}"));
        let load_ms = t.elapsed().as_millis();
        assert_eq!(cache.width, 960);
        let t = Instant::now();
        let neutral = render(&cache, &Adjustments::default()).unwrap_or_else(|e| panic!("neutral: {e}"));
        let neutral_ms = t.elapsed().as_millis();
        let t = Instant::now();
        let adjusted = render(&cache, &Adjustments { brightness: 40, ..Adjustments::default() }).unwrap_or_else(|e| panic!("render: {e}"));
        let render_ms = t.elapsed().as_millis();
        let t = Instant::now();
        let image = png_to_image(&adjusted).unwrap_or_else(|e| panic!("png_to_image: {e}"));
        let decode_ms = t.elapsed().as_millis();
        assert_eq!((image.size().width, image.size().height), (960, 540));
        let (base, lifted) = (mean_luma(&neutral).unwrap_or(0.0), mean_luma(&adjusted).unwrap_or(0.0));
        assert!(lifted > base + 5.0, "brightness +40: {lifted} vs neutral {base}");
        println!("preview latency: load_frame {load_ms} ms, neutral render {neutral_ms} ms, brightness render {render_ms} ms, png_to_image {decode_ms} ms (luma {base:.1} -> {lifted:.1})");
        // the same through the pipeline's own worker functions
        let done = run_load(1, recorder::editor::preview_state::key(&clip, 1.0), None);
        let (frame, _) = done.result.unwrap_or_else(|e| panic!("run_load: {e}"));
        let rendered = run_render(2, &frame, Adjustments { brightness: 40, ..Adjustments::default() });
        assert!(rendered.result.is_ok_and(|p| p.width() == 960));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
