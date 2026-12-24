//! PipeWire frame reader for portal ScreenCast streams (SHM/MemFd buffers only, BGRx/BGRA).
//!
//! One thread owns the PipeWire main loop and the stream; frames are copied out into a small bounded channel
//! (newest-wins: a slow consumer drops frames, never grows memory). Dropping `PwFrames` quits the loop, disconnects
//! the stream and joins the thread.

use pipewire as pw;
use pw::spa;
use std::os::fd::OwnedFd;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

/// Consecutive bad frames after which the stream is reported as `Ended`.
pub const MAX_BAD_FRAMES: u32 = 30;
/// `SPA_CHUNK_FLAG_CORRUPTED`.
const CHUNK_CORRUPTED: u32 = 1;
/// Frames buffered between the PipeWire thread and the consumer.
const QUEUE_DEPTH: usize = 4;

// One definition of the frame types, shared with the pacer (L2.3).
pub use crate::capture::pacer::{Frame, FrameEvent, PixFmt};

/// Verdict for one dequeued buffer.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum FrameCheck {
    Good,
    Bad,
}

/// A buffer is skipped when its chunk is empty, flagged corrupted, or holds fewer than `expected` bytes.
pub fn classify(chunk_size: usize, flags: u32, expected: usize) -> FrameCheck {
    if chunk_size == 0 || flags & CHUNK_CORRUPTED != 0 || chunk_size < expected {
        FrameCheck::Bad
    } else {
        FrameCheck::Good
    }
}

/// The part of `f` the window covers (`SPA_META_VideoCrop`), clamped to the buffer, with rows packed at `w * 4`. An
/// empty or fully outside rect, or rows narrower than `f.w * 4`, returns `f` unchanged.
fn crop_frame(f: Frame, x: i32, y: i32, w: u32, h: u32) -> Frame {
    let clamp = |v: i64, max: u32| v.clamp(0, i64::from(max)) as u32;
    let (x0, x1) = (clamp(x.into(), f.w), clamp(i64::from(x) + i64::from(w), f.w));
    let (y0, y1) = (clamp(y.into(), f.h), clamp(i64::from(y) + i64::from(h), f.h));
    let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let row = cw as usize * 4;
    // short rows cannot be sliced, and a panic here is inside the PipeWire callback
    if f.stride < f.w as usize * 4 || cw == 0 || ch == 0 || (cw == f.w && ch == f.h && f.stride == row) {
        return f;
    }
    let mut data = Vec::with_capacity(row * ch as usize);
    for line in f.data.chunks_exact(f.stride).skip(y0 as usize).take(ch as usize) {
        data.extend_from_slice(&line[x0 as usize * 4..][..row]);
    }
    Frame { w: cw, h: ch, stride: row, format: f.format, data }
}

/// Counts consecutive bad frames; `record` returns true once `MAX_BAD_FRAMES` came in a row.
#[derive(Default)]
pub struct BadFrameCounter(u32);

impl BadFrameCounter {
    pub fn record(&mut self, check: FrameCheck) -> bool {
        match check {
            FrameCheck::Good => self.0 = 0,
            FrameCheck::Bad => self.0 += 1,
        }
        self.0 >= MAX_BAD_FRAMES
    }
}

fn recv_from(rx: &Receiver<FrameEvent>, timeout: Duration) -> FrameEvent {
    match rx.recv_timeout(timeout) {
        Ok(ev) => ev,
        Err(RecvTimeoutError::Timeout) => FrameEvent::Timeout,
        // the PipeWire thread is gone (stream ended or errored) and the queue is drained
        Err(RecvTimeoutError::Disconnected) => FrameEvent::Ended,
    }
}

pub struct PwFrames {
    rx: Receiver<FrameEvent>,
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl PwFrames {
    /// Connects to the portal's PipeWire remote `fd` and starts reading node `node_id`. With `window` the frames are
    /// cut to the stream's crop rect and the size reported is that of the window, not of the buffer.
    pub fn open(fd: OwnedFd, node_id: u32, window: bool) -> Result<PwFrames, String> {
        let (tx, rx) = mpsc::sync_channel(QUEUE_DEPTH);
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("pw-frames".into())
            .spawn(move || {
                if let Err(e) = run(fd, node_id, window, tx, quit_rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("spawn pw thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(PwFrames { rx, quit, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = quit.send(());
                let _ = thread.join();
                Err("PipeWire thread did not start".into())
            }
        }
    }

    pub fn recv(&self, timeout: Duration) -> FrameEvent {
        recv_from(&self.rx, timeout)
    }
}

impl Drop for PwFrames {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Shared {
    info: spa::param::video::VideoInfoRaw,
    size: (u32, u32),
    window: bool,
    /// Window streams: the cropped size last reported.
    sent: (u32, u32),
    bad: BadFrameCounter,
    tx: SyncSender<FrameEvent>,
    main_loop: pw::main_loop::MainLoopRc,
}

fn run(
    fd: OwnedFd,
    node_id: u32,
    window: bool,
    tx: SyncSender<FrameEvent>,
    quit_rx: pw::channel::Receiver<()>,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("pw main loop: {e}"))?;
    let context = pw::context::ContextRc::new(&main_loop, None).map_err(|e| format!("pw context: {e}"))?;
    let core = context.connect_fd_rc(fd, None).map_err(|e| format!("pw connect_fd: {e}"))?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "recorder-rs",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(|e| format!("pw stream: {e}"))?;

    let quit_loop = main_loop.clone();
    let _quit = quit_rx.attach(main_loop.loop_(), move |()| quit_loop.quit());

    let shared = Shared {
        info: Default::default(),
        size: (0, 0),
        window,
        sent: (0, 0),
        bad: BadFrameCounter::default(),
        tx,
        main_loop: main_loop.clone(),
    };
    let _listener = stream
        .add_local_listener_with_user_data(shared)
        .state_changed(|_, sh, _old, new| {
            if matches!(new, pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected) {
                let _ = sh.tx.try_send(FrameEvent::Ended);
                sh.main_loop.quit();
            }
        })
        .param_changed(|_, sh, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((mt, st)) = spa::param::format_utils::parse_format(param) else { return };
            if mt != spa::param::format::MediaType::Video || st != spa::param::format::MediaSubtype::Raw {
                return;
            }
            if sh.info.parse(param).is_err() {
                return;
            }
            let s = sh.info.size();
            if (s.width, s.height) != sh.size {
                sh.size = (s.width, s.height);
                // a window's size comes with its frames: the buffer's size is not it
                if !sh.window {
                    let _ = sh.tx.try_send(FrameEvent::FormatChanged { w: s.width, h: s.height });
                }
            }
        })
        .process(|stream, sh| {
            // dropping `buf` queues it back, on every path out
            let Some(mut buf) = stream.dequeue_buffer() else { return };
            let crop = if sh.window {
                buf.find_meta::<spa::buffer::meta::MetaVideoCrop>().map(|m| m.meta_region()).filter(|r| r.is_valid()).map(|r| (r.position(), r.size()))
            } else {
                None
            };
            let Some(d) = buf.datas_mut().first_mut() else { return };
            let (w, h) = sh.size;
            let format = match sh.info.format() {
                spa::param::video::VideoFormat::BGRA => PixFmt::Bgra,
                _ => PixFmt::Bgrx,
            };
            let chunk = d.chunk();
            let stride = if chunk.stride() > 0 { chunk.stride() as usize } else { w as usize * 4 };
            let expected = stride * h as usize;
            let (size, flags, off) = (chunk.size() as usize, chunk.flags().bits() as u32, chunk.offset() as usize);
            let mut check = classify(size, flags, expected);
            let mapped = d.data();
            let data = match (check, mapped) {
                (FrameCheck::Good, Some(m)) if off + expected <= m.len() => Some(m[off..off + expected].to_vec()),
                _ => {
                    check = FrameCheck::Bad; // DMA-BUF (unmapped) or out-of-range chunk
                    None
                }
            };
            if sh.bad.record(check) {
                let _ = sh.tx.try_send(FrameEvent::Ended);
                sh.main_loop.quit();
                return;
            }
            if let Some(data) = data {
                let mut frame = Frame { w, h, stride, format, data };
                if let Some((at, size)) = crop {
                    frame = crop_frame(frame, at.x, at.y, size.width, size.height);
                }
                let now = (frame.w, frame.h);
                if sh.window && now != sh.sent && sh.tx.try_send(FrameEvent::FormatChanged { w: now.0, h: now.1 }).is_ok() {
                    eprintln!("recorder-rs: window stream {}x{} in a {w}x{h} buffer", now.0, now.1);
                    sh.sent = now;
                }
                match sh.tx.try_send(FrameEvent::Frame(frame)) {
                    Ok(()) | Err(TrySendError::Full(_)) => {} // newest-wins: a slow consumer drops frames
                    Err(TrySendError::Disconnected(_)) => sh.main_loop.quit(),
                }
            }
        })
        .register()
        .map_err(|e| format!("pw listener: {e}"))?;

    let bytes = format_pod();
    // DONT_RECONNECT: when the node goes (the user stopped sharing) the stream ends, instead of waiting in silence for
    // the session manager to link it to some other video source (a camera).
    let crop = crop_meta_pod();
    let mut params = vec![spa::pod::Pod::from_bytes(&bytes).ok_or("format pod")?];
    if window {
        params.push(spa::pod::Pod::from_bytes(&crop).ok_or("crop pod")?);
    }
    // No modifier property in the pod: producers then offer SHM/MemFd buffers, never DMA-BUF.
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::DONT_RECONNECT,
            &mut params,
        )
        .map_err(|e| format!("pw connect: {e}"))?;
    let _ = ready.send(Ok(()));
    main_loop.run();
    let _ = stream.disconnect();
    Ok(())
}

fn format_pod() -> Vec<u8> {
    use spa::param::format::{FormatProperties as P, MediaSubtype, MediaType};
    use spa::param::video::VideoFormat;
    use spa::utils::{Fraction, Rectangle};
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(P::MediaType, Id, MediaType::Video),
        spa::pod::property!(P::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(P::VideoFormat, Choice, Enum, Id, VideoFormat::BGRx, VideoFormat::BGRx, VideoFormat::BGRA),
        spa::pod::property!(
            P::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle { width: 1920, height: 1080 },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: 16384, height: 16384 }
        ),
        spa::pod::property!(
            P::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 60, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 1000, denom: 1 }
        ),
    );
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .expect("serialize format pod")
        .0
        .into_inner()
}

/// Asks the producer to attach the crop rect to each buffer.
fn crop_meta_pod() -> Vec<u8> {
    use spa::pod::{Object, Property, Value};
    let obj = Object {
        type_: spa::utils::SpaTypes::ObjectParamMeta.as_raw(),
        id: spa::param::ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(spa::utils::Id(spa::sys::SPA_META_VideoCrop))),
            Property::new(spa::sys::SPA_PARAM_META_size, Value::Int(std::mem::size_of::<spa::sys::spa_meta_region>() as i32)),
        ],
    };
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("serialize meta pod")
        .0
        .into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    const CORRUPTED: u32 = 1; // SPA_CHUNK_FLAG_CORRUPTED

    #[test]
    fn classify_rules() {
        assert_eq!(classify(8, 0, 8), FrameCheck::Good);
        assert_eq!(classify(0, 0, 8), FrameCheck::Bad);
        assert_eq!(classify(8, CORRUPTED, 8), FrameCheck::Bad);
        assert_eq!(classify(4, 0, 8), FrameCheck::Bad);
        assert_eq!(classify(12, 0, 8), FrameCheck::Good);
    }

    #[test]
    fn crop_keeps_the_window_and_clamps_bad_rects() {
        let f = || Frame { w: 4, h: 2, stride: 16, format: PixFmt::Bgrx, data: (0..32).collect() };
        let c = crop_frame(f(), 1, 1, 2, 1);
        assert_eq!((c.w, c.h, c.stride, c.data), (2, 1, 8, (20..28).collect::<Vec<u8>>()));
        let over = crop_frame(f(), 3, 0, 10, 10);
        assert_eq!((over.w, over.h), (1, 2));
        assert_eq!(crop_frame(f(), 9, 9, 2, 2).w, 4);
        assert_eq!(crop_frame(f(), 0, 0, 0, 0).w, 4);
    }

    #[test]
    fn crop_leaves_a_frame_with_short_rows_alone() {
        // a stride narrower than the row would slice past each line inside the PipeWire callback
        for stride in [0, 8] {
            let c = crop_frame(Frame { w: 4, h: 2, stride, format: PixFmt::Bgrx, data: (0..16).collect() }, 1, 0, 2, 1);
            assert_eq!((c.w, c.h, c.stride, c.data.len()), (4, 2, stride, 16));
        }
    }

    #[test]
    fn bad_frame_counter_ends_after_30() {
        let mut c = BadFrameCounter::default();
        for i in 1..30 {
            assert!(!c.record(FrameCheck::Bad), "ended early at {i}");
        }
        assert!(c.record(FrameCheck::Bad), "30th consecutive bad frame must end");
        // a good frame resets the run
        let mut c = BadFrameCounter::default();
        for _ in 0..29 {
            c.record(FrameCheck::Bad);
        }
        assert!(!c.record(FrameCheck::Good));
        for _ in 0..29 {
            assert!(!c.record(FrameCheck::Bad));
        }
    }

    #[test]
    fn recv_on_a_closed_channel_is_ended() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<FrameEvent>(1);
        drop(tx);
        assert!(matches!(recv_from(&rx, std::time::Duration::from_millis(5)), FrameEvent::Ended));
        let (_tx, rx) = std::sync::mpsc::sync_channel::<FrameEvent>(1);
        assert!(matches!(recv_from(&rx, std::time::Duration::from_millis(5)), FrameEvent::Timeout));
    }

    /// Real-desktop spike (L2.2 step 2): `RECORDER_PORTAL=1 timeout 90 cargo test --lib pw_stream_delivers_frames_from_portal
    /// -- --ignored --nocapture`. Needs the GNOME picker answered. Reads only sizes/counts, never pixels.
    #[test]
    #[ignore = "opens the real portal picker; set RECORDER_PORTAL=1"]
    fn pw_stream_delivers_frames_from_portal() {
        use crate::platform::linux::portal::{AshpdClient, PortalClient, SourceKind};
        if std::env::var("RECORDER_PORTAL").as_deref() != Ok("1") {
            return;
        }
        let mut c = AshpdClient::new();
        let s = c.start_screen(SourceKind::Monitor, None).expect("portal session");
        eprintln!("portal: node={} size={:?}", s.node_id, s.size);
        let pw = PwFrames::open(s.fd, s.node_id, false).expect("pw open");
        let t0 = std::time::Instant::now();
        let (mut frames, mut fmt_changes, mut bytes) = (0u32, 0u32, 0usize);
        let mut first = None;
        while t0.elapsed() < std::time::Duration::from_secs(5) {
            match pw.recv(std::time::Duration::from_millis(250)) {
                FrameEvent::Frame(f) => {
                    frames += 1;
                    bytes += f.data.len();
                    first.get_or_insert((f.w, f.h, f.stride, f.format));
                }
                FrameEvent::FormatChanged { w, h } => {
                    fmt_changes += 1;
                    eprintln!("format {w}x{h}");
                }
                FrameEvent::Ended => {
                    eprintln!("ended");
                    break;
                }
                FrameEvent::Timeout => {}
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        eprintln!("frames={frames} in {secs:.2}s = {:.1} fps, bytes={bytes}, format_changes={fmt_changes}, first={first:?}", frames as f64 / secs);
        drop(pw);
        c.close();
        assert!(frames > 0, "no frame in 5 s (a fully static desktop may legitimately send 1: move a window)");
    }

    /// Portal-free spike: reads `RECORDER_PW_NODE=<id>` (a test node such as `gst-launch-1.0 videotestsrc ! pipewiresink`)
    /// over a plain connection to the default PipeWire socket. Reads only sizes/counts.
    #[test]
    #[ignore = "needs a running PipeWire video node; set RECORDER_PW_NODE=<id>"]
    fn pw_stream_reads_test_node() {
        let Ok(id) = std::env::var("RECORDER_PW_NODE") else { return };
        let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let sock = std::os::unix::net::UnixStream::connect(format!("{dir}/pipewire-0")).expect("pipewire socket");
        let pw = PwFrames::open(sock.into(), id.parse().unwrap(), false).expect("pw open");
        let t0 = std::time::Instant::now();
        let (mut frames, mut first) = (0u32, None);
        while t0.elapsed() < std::time::Duration::from_secs(3) {
            match pw.recv(std::time::Duration::from_millis(250)) {
                FrameEvent::Frame(f) => {
                    frames += 1;
                    assert_eq!(f.data.len(), f.stride * f.h as usize);
                    first.get_or_insert((f.w, f.h, f.stride, f.format));
                }
                FrameEvent::FormatChanged { w, h } => eprintln!("format {w}x{h}"),
                FrameEvent::Ended => break,
                FrameEvent::Timeout => {}
            }
        }
        eprintln!("frames={frames} in {:.2}s first={first:?}", t0.elapsed().as_secs_f64());
        assert!(frames > 0);
    }

    /// Same setup, then the node's producer is killed while this reads (what stopping the screen share does).
    #[test]
    #[ignore = "needs a PipeWire video node that is killed during the run; set RECORDER_PW_NODE=<id>"]
    fn pw_stream_ends_when_the_node_goes() {
        let Ok(id) = std::env::var("RECORDER_PW_NODE") else { return };
        let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let sock = std::os::unix::net::UnixStream::connect(format!("{dir}/pipewire-0")).expect("pipewire socket");
        let pw = PwFrames::open(sock.into(), id.parse().unwrap(), false).expect("pw open");
        let t0 = std::time::Instant::now();
        let mut frames = 0u32;
        while t0.elapsed() < std::time::Duration::from_secs(12) {
            match pw.recv(std::time::Duration::from_millis(250)) {
                FrameEvent::Frame(_) => frames += 1,
                FrameEvent::Ended => {
                    eprintln!("ended after {:.1}s, {frames} frames", t0.elapsed().as_secs_f64());
                    return;
                }
                _ => {}
            }
        }
        panic!("the node went away and the stream never ended ({frames} frames)");
    }
}
