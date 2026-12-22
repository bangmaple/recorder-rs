//! The editor preview state machine: the frame under the playhead, with the adjustments applied, for any front end.
//!
//! Decoding a frame (`load_frame`) and filtering it (`render`) run ffmpeg, so both happen on workers (`run`); their
//! results come back through `Preview::land` and are dropped unless they are the newest of their kind (`PreviewGen`).
//! A drag on the timeline moves the playhead on every step, so while one is going on the frame is only asked for once
//! the playhead has rested 100 ms (and at the release); slider changes wait 150 ms. Each step returns the `Effects`
//! for the front end to apply: the picture, the workers to start, the Compare button to release.

use crate::editor::adjust::Adjustments;
use crate::editor::preview::{load_frame, render, FrameCache};
use crate::editor::preview_state::{need_reload, note_for, shown, Debouncer, FrameCacheSet, FrameKey, PreviewGen, Shown};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Width the frames are decoded at (`load_frame` never upscales a narrower source).
pub const PREVIEW_WIDTH: u32 = 960;
/// How long the playhead must rest during a drag before its frame is loaded.
const SEEK_DELAY: Duration = Duration::from_millis(100);
/// How long the sliders must rest before the frame is filtered again.
const ADJUST_DELAY: Duration = Duration::from_millis(150);
/// How often the debounce timers are looked at while one is pending.
pub const TICK: Duration = Duration::from_millis(20);

/// Largest picture `decode_png` accepts (a preview is 960 px wide; this only stops a corrupt header from asking for gigabytes).
const MAX_PIXELS: u64 = 64_000_000;

/// A decoded picture: RGBA8, row by row.
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes a PNG into RGBA8 pixels (palette, gray, alpha-less and 16-bit images are expanded).
pub fn decode_png(data: &[u8]) -> Result<Pixels, String> {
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
    let mut rgba = vec![0u8; frame.width as usize * frame.height as usize * 4];
    let out = rgba.as_chunks_mut::<4>().0.iter_mut();
    match frame.color_type {
        png::ColorType::Rgba => out.zip(raw.as_chunks::<4>().0.iter()).for_each(|(o, p)| o.copy_from_slice(p)),
        png::ColorType::Rgb => out.zip(raw.as_chunks::<3>().0.iter()).for_each(|(o, p)| o.copy_from_slice(&[p[0], p[1], p[2], 255])),
        png::ColorType::Grayscale => out.zip(raw.iter()).for_each(|(o, &g)| o.copy_from_slice(&[g, g, g, 255])),
        png::ColorType::GrayscaleAlpha => out.zip(raw.as_chunks::<2>().0.iter()).for_each(|(o, p)| o.copy_from_slice(&[p[0], p[0], p[0], p[1]])),
        png::ColorType::Indexed => return Err("the picture has an unexpanded palette".to_string()),
    }
    Ok(Pixels { width: frame.width, height: frame.height, rgba })
}

/// What the preview should show: the frame at `key`, filtered with `adjust`.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub key: FrameKey,
    pub adjust: Adjustments,
}

/// Work for a worker thread.
#[derive(Clone, Debug)]
pub enum Work {
    /// Decode the frame at `key` (or just unpack `have`, a frame already decoded earlier).
    Load { gen: u64, key: FrameKey, have: Option<Arc<FrameCache>> },
    Render { gen: u64, cache: Arc<FrameCache>, adj: Adjustments },
}

pub struct LoadDone {
    pub gen: u64,
    pub key: FrameKey,
    /// The frame was decoded now (not taken from the cache set).
    pub fresh: bool,
    pub result: Result<(Arc<FrameCache>, Pixels), String>,
}

pub struct RenderDone {
    pub gen: u64,
    pub adj: Adjustments,
    pub result: Result<Pixels, String>,
}

/// Runs a worker job; a panic becomes an error, so the in-flight count always comes back down.
pub fn guarded<T>(job: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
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

/// What a worker hands back.
pub enum Done {
    Load(LoadDone),
    Render(RenderDone),
}

/// Runs `work` (blocking); a panic becomes an error result.
pub fn run(work: Work) -> Done {
    match work {
        Work::Load { gen, key, have } => Done::Load(run_load(gen, key, have)),
        Work::Render { gen, cache, adj } => Done::Render(run_render(gen, &cache, adj)),
    }
}

/// A worker could not be started: the request fails like a failed run.
pub fn failed(work: Work, err: &str) -> Done {
    let err = err.to_string();
    match work {
        Work::Load { gen, key, .. } => Done::Load(LoadDone { gen, key, fresh: false, result: Err(err) }),
        Work::Render { gen, adj, .. } => Done::Render(RenderDone { gen, adj, result: Err(err) }),
    }
}

/// What a step decided; applied by the front end afterwards.
pub struct Effects<I> {
    /// The new picture; `Some(None)` clears it.
    pub image: Option<Option<I>>,
    pub spawn: Vec<Work>,
    pub close_compare: bool,
}

impl<I> Default for Effects<I> {
    fn default() -> Self {
        Effects { image: None, spawn: Vec::new(), close_compare: false }
    }
}

/// The preview of one editor; `I` is the front end's picture type, `make` builds one from decoded pixels.
pub struct Preview<I: Clone> {
    make: fn(&Pixels) -> I,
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
    frame: Option<(FrameKey, Arc<FrameCache>, I)>,
    /// The frame run through the adjustments it was rendered with.
    rendered: Option<(Adjustments, I)>,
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
}

impl<I: Clone> Preview<I> {
    pub fn new(make: fn(&Pixels) -> I) -> Self {
        Preview {
            make,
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
        }
    }

    /// Asks for the frame at `key` now.
    fn begin_frame(&mut self, fx: &mut Effects<I>, key: FrameKey) {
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

    fn start_load(&mut self, fx: &mut Effects<I>, gen: u64, key: FrameKey) {
        self.load_running = Some(gen);
        let have = self.frames.get(&key);
        fx.spawn.push(Work::Load { gen, key, have });
    }

    fn start_render(&mut self, fx: &mut Effects<I>, gen: u64, cache: Arc<FrameCache>, adj: Adjustments) {
        self.render_running = Some(gen);
        fx.spawn.push(Work::Render { gen, cache, adj });
    }

    /// Something is running or waiting whose result would still be shown.
    pub fn busy(&self) -> bool {
        self.load_running.is_some_and(|g| self.gen.accept_load(g))
            || self.render_running.is_some_and(|g| self.gen.accept_render(g))
            || self.want_load.is_some()
            || self.want_render.is_some()
    }

    /// Shows what the current frame, adjustments and compare state call for; starts a render when one is missing.
    fn show(&mut self, fx: &mut Effects<I>) {
        let Some((_, cache, original)) = self.frame.clone() else { return };
        let needs_render = shown(&self.adj, false) == Shown::Adjusted;
        if !needs_render {
            self.gen.begin_render(); // whatever is rendering is for adjustments that no longer apply
            self.rendering = None;
            fx.image = Some(Some(original));
        } else if self.compare {
            fx.image = Some(Some(original));
        } else if let Some((_, image)) = self.rendered.as_ref().filter(|(a, _)| *a == self.adj) {
            fx.image = Some(Some(image.clone()));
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

    pub fn note(&self) -> String {
        match &self.error {
            Some(e) => crate::i18n::trf("Preview failed: {0}", &[&e]),
            None => note_for(&self.adj).unwrap_or_default().to_string(),
        }
    }

    /// The editor has no session any more: forget everything; results still in flight are stale.
    fn reset(&mut self, fx: &mut Effects<I>) {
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
        fx.image = Some(None);
        fx.close_compare = true;
    }

    /// The session changed: show `target` (nothing: the editor has no session). `drag` marks a change that is part of a
    /// stream (a drag on the timeline, held arrow keys): the frame is then only loaded once the stream rests.
    pub fn update(&mut self, target: Option<Target>, drag: bool, now: Instant) -> Effects<I> {
        let mut fx = Effects::default();
        let Some(t) = target else {
                self.reset(&mut fx);
                return fx;
            };
            if t.adjust != self.adj {
                self.adj = t.adjust;
                self.render_wait.touch(now);
            }
            if need_reload(self.requested.as_ref(), &t.key) {
                if drag {
                    self.pending = Some(t.key);
                    self.seek_wait.touch(now);
                } else {
                    self.begin_frame(&mut fx, t.key);
                }
            } else {
                // back on the frame that is already there: nothing to load
                self.pending = None;
                self.seek_wait.reset();
            }
        fx
    }

    /// The debounce timers, looked at with the clock `now`.
    pub fn tick(&mut self, now: Instant) -> Effects<I> {
        let mut fx = Effects::default();
            if self.seek_wait.due(now, SEEK_DELAY) {
                self.seek_wait.reset();
                if let Some(key) = self.pending.take().filter(|k| need_reload(self.requested.as_ref(), k)) {
                    self.begin_frame(&mut fx, key);
                }
            }
            if self.render_wait.due(now, ADJUST_DELAY) {
                self.render_wait.reset();
                if self.settled() {
                    self.show(&mut fx);
                } // else the frame being loaded renders with the newest adjustments when it lands
            }
        fx
    }

    /// A drag on the timeline ended: its last position is loaded without waiting.
    pub fn flush(&mut self) -> Effects<I> {
        let mut fx = Effects::default();
            self.seek_wait.reset();
            if let Some(key) = self.pending.take().filter(|k| need_reload(self.requested.as_ref(), k)) {
                self.begin_frame(&mut fx, key);
            }
        fx
    }

    /// The Compare button went down (true: show the frame as it is) or up.
    pub fn set_compare(&mut self, on: bool) -> Effects<I> {
        let mut fx = Effects::default();
            self.compare = on;
            self.show(&mut fx);
        fx
    }

    /// A worker's result arrived.
    pub fn land(&mut self, done: Done) -> Effects<I> {
        match done {
            Done::Load(done) => self.load_landed(done),
            Done::Render(done) => self.render_landed(done),
        }
    }

    fn load_landed(&mut self, done: LoadDone) -> Effects<I> {
        let mut fx = Effects::default();
            self.load_running = None;
            if let (true, Ok((cache, _))) = (done.fresh, &done.result) {
                self.frames.insert(done.key.clone(), cache.clone()); // a frame the user has moved on from is still worth keeping
            }
            if self.gen.accept_load(done.gen) {
                match done.result {
                    Ok((cache, pixels)) => {
                        self.frame = Some((done.key, cache, (self.make)(&pixels)));
                        self.rendered = None;
                        self.rendering = None;
                        self.error = None;
                        self.show(&mut fx);
                    }
                    Err(e) => {
                        self.error = Some(e);
                        self.requested = None; // asking for this frame again must try again
                        // a frame of another clip must not stay behind the next slider change
                        if self.frame.as_ref().is_some_and(|(k, _, _)| k.path != done.key.path) {
                            self.frame = None;
                            self.rendered = None;
                            self.rendering = None;
                            self.gen.begin_render();
                            fx.image = Some(None);
                        }
                    }
                }
            }
            if let Some((gen, key)) = self.want_load.take() {
                self.start_load(&mut fx, gen, key); // the newest request, made while that one ran
            }
        fx
    }

    fn render_landed(&mut self, done: RenderDone) -> Effects<I> {
        let mut fx = Effects::default();
            self.render_running = None;
            if self.gen.accept_render(done.gen) {
                self.rendering = None;
                match done.result {
                    Ok(pixels) => {
                        let image = (self.make)(&pixels);
                        self.error = None;
                        // adjustments that moved on meanwhile render again when their debounce is over
                        self.rendered = Some((done.adj, image.clone()));
                        if !self.compare {
                            fx.image = Some(Some(image));
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            if let Some((gen, cache, adj)) = self.want_render.take().filter(|(g, _, _)| self.gen.accept_render(*g)) {
                self.start_render(&mut fx, gen, cache, adj);
            }
        fx
    }

    /// A debounce timer is waiting: the front end keeps calling `tick` every `TICK`.
    pub fn ticking(&self) -> bool {
        self.seek_wait.pending() || self.render_wait.pending()
    }

    /// A load worker is out (whether or not its result is still wanted).
    pub fn load_in_flight(&self) -> bool {
        self.load_running.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::preview_state;
    use std::path::Path;

    fn target() -> Target {
        Target { key: preview_state::key(Path::new("a.mp4"), 1.0), adjust: Adjustments::default() }
    }

    #[test]
    fn a_drag_waits_for_the_playhead_to_rest() {
        let mut p: Preview<u32> = Preview::new(|px| px.width);
        let t0 = Instant::now();
        assert!(p.update(Some(target()), true, t0).spawn.is_empty());
        assert!(p.tick(t0 + Duration::from_millis(99)).spawn.is_empty());
        assert_eq!(p.tick(t0 + Duration::from_millis(100)).spawn.len(), 1);
    }

    #[test]
    fn no_session_clears_the_picture() {
        let mut p: Preview<u32> = Preview::new(|px| px.width);
        let fx = p.update(None, false, Instant::now());
        assert_eq!(fx.image, Some(None));
        assert!(fx.close_compare && fx.spawn.is_empty());
    }

    #[test]
    fn a_worker_that_could_not_start_frees_its_slot() {
        let mut p: Preview<u32> = Preview::new(|px| px.width);
        let mut fx = p.update(Some(target()), false, Instant::now());
        assert!(p.busy());
        let work = fx.spawn.remove(0);
        p.land(failed(work, "cannot start the preview worker"));
        assert!(!p.busy());
        assert!(p.note().starts_with("Preview failed: "), "{}", p.note());
    }
}
