//! The arithmetic of the macOS capture adapters, compiled on every OS so that the Linux and Windows gates test it.
use crate::capture::windows::RawWin;
use crate::capture::RectPx;

pub const MIC_DENIED: &str = "Microphone access is off: allow it in System Settings > Privacy & Security > Microphone"; // tr

/// `channels` of float sound (`planar`: one plane after the other, else interleaved) as interleaved stereo: mono is
/// doubled, further channels are left out.
pub fn stereo(data: &[f32], channels: usize, planar: bool) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }
    let frames = data.len() / channels;
    let right = usize::from(channels > 1);
    let at = |frame: usize, ch: usize| data[if planar { ch * frames + frame } else { frame * channels + ch }];
    (0..frames).flat_map(|f| [at(f, 0), at(f, right)]).collect()
}

/// A display's rect in desktop pixels and its pixels per point, from its place and size in points and the pixel width
/// of its mode. Each display is scaled by its own factor: areas are only ever compared with their own display.
pub fn display_px(origin: (f64, f64), size: (f64, f64), pixel_width: usize) -> (RectPx, f64) {
    let scale = if pixel_width > 0 && size.0 > 0. { pixel_width as f64 / size.0 } else { 1.0 };
    let px = |v: f64| (v * scale).round() as i32;
    (RectPx { x: px(origin.0), y: px(origin.1), w: px(size.0), h: px(size.1) }, scale)
}

/// What `SCStreamConfiguration` needs for an area: `sourceRect` in points of the display, and the video size in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub out: (u32, u32),
}

/// `crop` is left, top, right, bottom in pixels of a `display` (`capture::area::crop_for`); `None` under 2x2.
pub fn source_rect(crop: [u32; 4], display: (u32, u32), scale: f64) -> Option<SourceRect> {
    let [l, t, r, b] = crop;
    let side = |all: u32, a: u32, b: u32| all.checked_sub(a.checked_add(b)?).map(|v| v & !1).filter(|&v| v >= 2);
    let (w, h) = (side(display.0, l, r)?, side(display.1, t, b)?);
    let pt = |v: u32| f64::from(v) / scale;
    Some(SourceRect { x: pt(l), y: pt(t), w: pt(w), h: pt(h), out: (w, h) })
}

/// From `AVAuthorizationStatus`: restricted and denied record silence, so they are refused up front.
pub fn mic_access(status: i64) -> Result<(), &'static str> {
    if matches!(status, 1 | 2) { Err(MIC_DENIED) } else { Ok(()) }
}

/// One entry of the macOS window list (`CGWindowListCopyWindowInfo`), already out of its dictionary.
#[derive(Clone, Debug, Default)]
pub struct CgWindow {
    pub number: u32,
    pub pid: u32,
    /// The owning app's name.
    pub owner: String,
    /// The title; empty without Screen Recording permission, and for many windows with it.
    pub name: String,
    /// 0 is an ordinary window; the Dock, the menu bar and overlays sit on other layers.
    pub layer: i64,
    pub alpha: f64,
    pub w: f64,
    pub h: f64,
}

/// The picker's row of `c`. There is no executable name here: the app's name stands in for it, made acceptable to
/// `settings::bad_exe` (it is saved as the last chosen app). A window without a title shows the app's name.
pub fn window_row(c: CgWindow, own_pid: u32) -> RawWin {
    // room left under `bad_exe`'s limit; a reserved Windows device name gets a prefix
    let app: String = c.owner.chars().map(|ch| if matches!(ch, '/' | '\\' | ':') || ch.is_control() { '-' } else { ch }).take(60).collect();
    let mut exe = app.trim_end_matches(['.', ' ']).to_string();
    if !exe.is_empty() && crate::settings::bad_exe(&exe) {
        exe.insert(0, '_');
    }
    RawWin {
        hwnd: u64::from(c.number),
        pid: c.pid,
        title: if c.name.trim().is_empty() { c.owner } else { c.name },
        exe,
        visible: true,
        cloaked: false,
        tool: c.layer != 0 || c.alpha <= 0.0,
        minimized: false,
        w: c.w as i32,
        h: c.h as i32,
        own: c.pid == own_pid,
    }
}

/// The video size of a window of `size` points on a display of `scale` pixels per point; `None` under 2x2.
pub fn window_video(size: (f64, f64), scale: f64) -> Option<(u32, u32)> {
    let side = |v: f64| Some((v * scale) as u32 & !1).filter(|&v| v >= 2);
    Some((side(size.0)?, side(size.1)?))
}

/// The outline window's thickness, in points.
pub const OUTLINE_BAND: f64 = 2.0;

/// Where the outline window of the area `r` (desktop pixels) goes, as an AppKit frame (points, origin at the bottom
/// left of the main display): around the area, on whole points, so that its border never reaches a recorded pixel.
/// `displays` are (rect in pixels, pixels per point); `None` when no display holds the area.
pub fn outline_frame(r: RectPx, displays: &[(RectPx, f64)], main_height_pt: f64) -> Option<(f64, f64, f64, f64)> {
    let inside = |d: &RectPx| (d.x..d.x + d.w).contains(&r.x) && (d.y..d.y + d.h).contains(&r.y);
    let &(_, scale) = displays.iter().find(|(d, _)| inside(d))?;
    let pt = |v: i32| f64::from(v) / scale;
    let (left, top) = (pt(r.x).floor() - OUTLINE_BAND, pt(r.y).floor() - OUTLINE_BAND);
    let (right, bottom) = (pt(r.x + r.w).ceil() + OUTLINE_BAND, pt(r.y + r.h).ceil() + OUTLINE_BAND);
    Some((left, main_height_pt - bottom, right - left, bottom - top))
}

pub const AFTER_ALLOWING: &str = "After allowing screen recording, quit the app and open it again"; // tr
pub const ALLOWED_RESTART: &str = "Screen recording is allowed: quit the app and open it again to use it"; // tr

/// What this process may do, as the permission buttons see it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grants {
    pub screen: bool,
    /// `screen` when the app started: a later grant only counts after a restart.
    pub screen_at_start: bool,
    /// The system was asked before (now or in an earlier run): it shows its prompt only once.
    pub screen_asked: bool,
    /// `AVAuthorizationStatus`: 0 not asked yet, 1 restricted, 2 denied, 3 allowed.
    pub mic: i64,
}

/// What a click on a permission button does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    ScreenPrompt,
    ScreenSettings,
    MicPrompt,
    MicSettings,
}

/// The buttons to draw and the lines under them (msgids).
#[derive(Debug, Default, PartialEq)]
pub struct Access {
    pub screen: Option<Ask>,
    pub mic: Option<Ask>,
    pub notes: Vec<&'static str>,
}

pub fn access(g: Grants) -> Access {
    let mut a = Access::default();
    if !g.screen {
        a.screen = Some(if g.screen_asked { Ask::ScreenSettings } else { Ask::ScreenPrompt });
        if g.screen_asked {
            a.notes.push(AFTER_ALLOWING);
        }
    } else if !g.screen_at_start {
        a.notes.push(ALLOWED_RESTART);
    }
    match g.mic {
        0 => a.mic = Some(Ask::MicPrompt),
        1 | 2 => {
            a.mic = Some(Ask::MicSettings);
            a.notes.push(MIC_DENIED);
        }
        _ => {}
    }
    a
}

/// A process as the app audio tap needs it.
#[derive(Clone, Debug)]
pub struct Proc {
    pub ppid: u32,
    /// The process macOS holds responsible for it: itself, or the app an XPC service or helper works for.
    pub responsible: u32,
    /// Its executable.
    pub path: String,
}

/// The outermost `.app` directory of `path`.
fn bundle(path: &str) -> Option<&str> {
    path.find(".app/").map(|i| &path[..i + 4])
}

/// Whether `p` is a helper of the app `root`: a service (`.xpc`) or an executable inside the same bundle.
fn part_of(p: &Proc, root: &Proc) -> bool {
    p.path.contains(".xpc/") || bundle(&p.path).is_some_and(|b| Some(b) == bundle(&root.path))
}

/// The app `pid` belongs to (a meeting is seen as whichever of its processes holds the microphone).
pub fn app_root(pid: u32, look: impl Fn(u32) -> Option<Proc>) -> u32 {
    let Some(p) = look(pid) else { return pid };
    let responsible = look(p.responsible).filter(|r| p.responsible != pid && bundle(&r.path).is_some() && part_of(&p, r));
    if responsible.is_some() {
        return p.responsible;
    }
    let (mut root, mut at) = (pid, p.clone());
    while at.ppid > 1 && at.ppid != root {
        match look(at.ppid) {
            Some(parent) if bundle(&p.path).is_some() && bundle(&parent.path) == bundle(&p.path) => (root, at) = (at.ppid, parent),
            _ => break,
        }
    }
    root
}

/// Whether `pid` is `root`, one of its descendants, or a helper macOS started for it.
pub fn in_app(pid: u32, root: u32, look: impl Fn(u32) -> Option<Proc>) -> bool {
    let mut at = pid;
    // bounded: a reused pid could close a loop
    for _ in 0..64 {
        if at == root {
            return true;
        }
        match look(at) {
            Some(p) if p.ppid > 1 => at = p.ppid,
            _ => break,
        }
    }
    matches!((look(pid), look(root)), (Some(p), Some(r)) if p.responsible == root && part_of(&p, &r))
}

/// Interleaved stereo from one sample rate to another, piece by piece.
// ponytail: linear interpolation, fine for speech from a 44.1 kHz output; AudioConverter if music ever matters
pub struct Resampler {
    step: f64,
    pos: f64,
    held: Vec<f32>,
}

impl Resampler {
    pub fn new(from: f64, to: f64) -> Resampler {
        Resampler { step: from / to, pos: 0.0, held: Vec::new() }
    }

    pub fn push(&mut self, data: &[f32]) -> Vec<f32> {
        self.held.extend_from_slice(data);
        let frames = self.held.len() / 2;
        let mut out = Vec::new();
        loop {
            let (i, frac) = (self.pos as usize, self.pos.fract() as f32);
            if i >= frames || (frac > 0.0 && i + 1 >= frames) {
                break;
            }
            let next = (i + 1).min(frames - 1);
            out.extend((0..2).map(|c| self.held[2 * i + c] + (self.held[2 * next + c] - self.held[2 * i + c]) * frac));
            self.pos += self.step;
        }
        let done = (self.pos as usize).min(frames);
        self.held.drain(..2 * done);
        self.pos -= done as f64;
        out
    }
}

/// What is known right after the recording strip was put up.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    /// (the screen is locked, this session is the one on the screen); `None`: no desktop session.
    pub session: Option<(bool, bool)>,
    pub asleep: bool,
    /// The window server lists the strip on screen.
    pub on_screen: bool,
}

/// Why nothing of ours can be seen on the screen (`session` as in `Seen`); `None`: it can.
pub fn screen_hidden(session: Option<(bool, bool)>, asleep: bool) -> Option<&'static str> {
    match (session, asleep) {
        (None, _) => Some("there is no desktop session"),
        (Some((true, _)), _) => Some("the screen is locked"),
        (Some((_, false)), _) => Some("another user's session is on screen"),
        (_, true) => Some("the display is asleep"),
        _ => None,
    }
}

/// Why the strip cannot be counted on to be seen; `None`: it is on screen.
pub fn strip_unseen(s: Seen) -> Option<&'static str> {
    screen_hidden(s.session, s.asleep).or((!s.on_screen).then_some("its window is not on screen"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_counts_as_seen_only_on_an_unlocked_awake_console_session() {
        let ok = Seen { session: Some((false, true)), asleep: false, on_screen: true };
        assert_eq!(strip_unseen(ok), None);
        for (bad, why) in [
            (Seen { session: None, ..ok }, "desktop"),
            (Seen { session: Some((true, true)), ..ok }, "locked"),
            (Seen { session: Some((false, false)), ..ok }, "another user"),
            (Seen { asleep: true, ..ok }, "asleep"),
            (Seen { on_screen: false, ..ok }, "not on screen"),
        ] {
            assert!(strip_unseen(bad).is_some_and(|w| w.contains(why)), "{bad:?}");
        }
    }

    #[test]
    fn the_screen_counts_as_hidden_when_locked_asleep_off_console_or_unknown() {
        assert_eq!(screen_hidden(Some((false, true)), false), None);
        for (session, asleep) in [(None, false), (Some((true, true)), false), (Some((false, false)), false), (Some((false, true)), true)] {
            assert!(screen_hidden(session, asleep).is_some(), "{session:?} asleep={asleep}");
        }
    }

    #[test]
    fn sound_becomes_interleaved_stereo() {
        // ScreenCaptureKit: one plane per channel, left first
        assert_eq!(stereo(&[1., 2., 3., 4.], 2, true), [1., 3., 2., 4.]);
        // the microphone: mono, the same in both ears
        assert_eq!(stereo(&[1., 2.], 1, false), [1., 1., 2., 2.]);
        assert_eq!(stereo(&[1., 2., 3., 4.], 2, false), [1., 2., 3., 4.]);
        // more than two channels: the first two, both layouts
        assert_eq!(stereo(&[1., 2., 3., 4., 5., 6.], 3, false), [1., 2., 4., 5.]);
        assert_eq!(stereo(&[1., 2., 3., 4., 5., 6.], 3, true), [1., 3., 2., 4.]);
        // a torn block loses its tail, never panics
        assert_eq!(stereo(&[1., 2., 3.], 2, false), [1., 2.]);
        assert!(stereo(&[1.], 0, false).is_empty());
    }

    #[test]
    fn a_display_is_measured_in_its_own_pixels() {
        // a Retina display left of the main one: 1920x1200 points, 3840 pixels wide
        let d = display_px((-1920., 0.), (1920., 1200.), 3840);
        assert_eq!(d, (RectPx { x: -3840, y: 0, w: 3840, h: 2400 }, 2.0));
        // a mode that reports no pixel width counts as 1:1
        assert_eq!(display_px((0., 0.), (800., 600.), 0), (RectPx { x: 0, y: 0, w: 800, h: 600 }, 1.0));
    }

    #[test]
    fn an_area_becomes_a_source_rect_in_points_and_an_even_video() {
        let r = source_rect([100, 50, 2460, 1630], (3840, 2400), 2.0).unwrap();
        assert_eq!(r, SourceRect { x: 50., y: 25., w: 640., h: 360., out: (1280, 720) });
        // odd sides lose a pixel, and the rect shrinks with them so that nothing is scaled
        let r = source_rect([0, 0, 3840 - 301, 2400 - 201], (3840, 2400), 2.0).unwrap();
        assert_eq!((r.w, r.h, r.out), (150., 100., (300, 200)));
        assert!(source_rect([2000, 0, 2000, 0], (3840, 2400), 2.0).is_none(), "nothing left");
        assert!(source_rect([3839, 0, 0, 0], (3840, 2400), 2.0).is_none(), "one pixel is no video");
    }

    #[test]
    fn a_refused_microphone_is_an_error_before_anything_records() {
        // AVAuthorizationStatus: 0 not asked yet (starting asks), 1 restricted, 2 denied, 3 allowed
        assert_eq!(mic_access(0), Ok(()));
        assert_eq!(mic_access(3), Ok(()));
        assert_eq!(mic_access(1), Err(MIC_DENIED));
        assert_eq!(mic_access(2), Err(MIC_DENIED));
    }

    fn cg(owner: &str, name: &str) -> CgWindow {
        CgWindow { number: 7, pid: 40, owner: owner.into(), name: name.into(), layer: 0, alpha: 1.0, w: 800.0, h: 600.0 }
    }

    #[test]
    fn a_window_list_entry_becomes_a_picker_row() {
        let r = window_row(cg("Safari", "Apple"), 1);
        assert_eq!((r.hwnd, r.pid, r.title.as_str(), r.exe.as_str(), r.w, r.h), (7, 40, "Apple", "Safari", 800, 600));
        assert!(r.visible && !r.tool && !r.own && !r.minimized && !r.cloaked);
        assert_eq!(window_row(cg("Safari", ""), 1).title, "Safari", "untitled shows the app");
        assert!(window_row(CgWindow { layer: 25, ..cg("Dock", "") }, 1).tool, "not an ordinary window");
        assert!(window_row(CgWindow { alpha: 0.0, ..cg("a", "") }, 1).tool, "invisible");
        assert!(window_row(cg("recorder", ""), 40).own);
    }

    #[test]
    fn every_app_name_can_be_saved_as_the_last_choice() {
        let long = "x".repeat(200);
        for name in ["AC/DC: Live", "Sketch ", "Dot.", "CON", "a\\b", "tab\tname", long.as_str()] {
            let exe = window_row(cg(name, "t"), 1).exe;
            assert!(!crate::settings::bad_exe(&exe), "{name:?} -> {exe:?}");
        }
        assert_eq!(window_row(cg("AC/DC: Live", "t"), 1).exe, "AC-DC- Live");
        assert!(window_row(cg("", "t"), 1).exe.is_empty(), "no owner: not listed");
    }

    #[test]
    fn a_window_video_is_even_and_in_pixels() {
        assert_eq!(window_video((800.0, 600.5), 2.0), Some((1600, 1200)));
        assert_eq!(window_video((301.0, 201.0), 1.0), Some((300, 200)));
        assert_eq!(window_video((1.0, 100.0), 1.0), None);
    }

    #[test]
    fn the_outline_surrounds_the_area_without_touching_it() {
        let main = (RectPx { x: 0, y: 0, w: 3840, h: 2400 }, 2.0);
        // odd pixels: rounded outwards to whole points
        let f = outline_frame(RectPx { x: 201, y: 101, w: 640, h: 360 }, &[main], 1200.0).unwrap();
        // points: x 100.5..420.5, y from the top 50.5..230.5
        assert_eq!(f, (98.0, 1200.0 - 233.0, 325.0, 185.0));
        // a second display right of it, 1:1
        let second = (RectPx { x: 1920, y: 0, w: 1280, h: 720 }, 1.0);
        let f = outline_frame(RectPx { x: 2000, y: 10, w: 100, h: 50 }, &[(RectPx { w: 1920, h: 1200, ..main.0 }, 1.0), second], 1200.0);
        assert_eq!(f, Some((1998.0, 1138.0, 104.0, 54.0)));
        assert_eq!(outline_frame(RectPx { x: 9000, y: 0, w: 10, h: 10 }, &[main], 1200.0), None);
    }

    #[test]
    fn a_missing_permission_has_a_button_that_asks_or_opens_settings() {
        let all = Grants { screen: true, screen_at_start: true, screen_asked: false, mic: 3 };
        assert_eq!(access(all), Access::default(), "nothing missing, nothing shown");
        let none = Grants { screen: false, screen_at_start: false, screen_asked: false, mic: 0 };
        assert_eq!(access(none), Access { screen: Some(Ask::ScreenPrompt), mic: Some(Ask::MicPrompt), notes: vec![] });
        // the system asks only once: after that the button opens the pane, and the restart is announced
        assert_eq!(access(Grants { screen_asked: true, mic: 3, ..none }), Access { screen: Some(Ask::ScreenSettings), mic: None, notes: vec![AFTER_ALLOWING] });
        for mic in [1, 2] {
            assert_eq!(access(Grants { mic, ..all }), Access { screen: None, mic: Some(Ask::MicSettings), notes: vec![MIC_DENIED] });
        }
    }

    #[test]
    fn a_screen_grant_made_while_running_asks_for_a_restart() {
        let g = Grants { screen: true, screen_at_start: false, screen_asked: true, mic: 3 };
        assert_eq!(access(g), Access { screen: None, mic: None, notes: vec![ALLOWED_RESTART] });
    }

    fn table(pid: u32) -> Option<Proc> {
        let chrome = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
        let helper = "/Applications/Google Chrome.app/Contents/Frameworks/F.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";
        let webkit = "/System/Library/Frameworks/WebKit.framework/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU";
        let p = |ppid, responsible, path: &str| Some(Proc { ppid, responsible, path: path.into() });
        match pid {
            10 => p(1, 10, chrome),
            11 => p(10, 10, helper),
            12 => p(11, 10, helper),
            20 => p(1, 20, "/Applications/Safari.app/Contents/MacOS/Safari"),
            21 => p(1, 20, webkit),
            // a shell in Terminal: Terminal is responsible for everything below it
            30 => p(1, 30, "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"),
            31 => p(30, 30, "/bin/sh"),
            32 => p(31, 30, "/usr/bin/afplay"),
            33 => p(31, 30, "/usr/bin/afplay"),
            _ => None,
        }
    }

    #[test]
    fn a_helper_pid_stands_for_its_whole_app() {
        for pid in [10, 11, 12] {
            assert_eq!(app_root(pid, table), 10, "{pid}");
        }
        assert_eq!(app_root(21, table), 20, "a WebKit service belongs to Safari");
        assert_eq!(app_root(32, table), 32, "Terminal is responsible, but the tool is not part of it");
        assert_eq!(app_root(99, table), 99);
    }

    #[test]
    fn an_app_is_its_children_and_services_and_nothing_else() {
        let of = |root| [10, 11, 12, 20, 21, 30, 31, 32, 33].into_iter().filter(|&p| in_app(p, root, table)).collect::<Vec<u32>>();
        assert_eq!(of(10), [10, 11, 12]);
        assert_eq!(of(20), [20, 21]);
        assert_eq!(of(31), [31, 32, 33]);
        assert_eq!(of(32), [32], "the other tone's process is left out");
    }

    #[test]
    fn a_tap_at_48k_is_left_alone() {
        let mut r = Resampler::new(48_000.0, 48_000.0);
        assert_eq!(r.push(&[1., -1., 2., -2.]), [1., -1., 2., -2.]);
    }

    #[test]
    fn a_44k1_tap_comes_out_at_48k_without_seams() {
        let mut r = Resampler::new(44_100.0, 48_000.0);
        // one second of a ramp, in the small pieces a device delivers
        let input: Vec<f32> = (0..44_100).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let out: Vec<f32> = input.chunks(2 * 471).flat_map(|c| r.push(c)).collect();
        assert!((out.len() as i64 / 2 - 48_000).abs() <= 2, "{}", out.len() / 2);
        for (n, f) in out.chunks(2).enumerate() {
            let want = n as f64 * 44_100.0 / 48_000.0;
            assert!((f64::from(f[0]) - want).abs() < 0.01 && f[0] == -f[1], "frame {n}: {f:?} want {want}");
        }
    }
}
