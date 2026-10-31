//! Webcam capture child and frames for the bubble (T5).
//!
//! The camera runs as one windowless ffmpeg child in the kill-on-close job, only while a Screen/Area recording with
//! the webcam on runs or during the 10 s preview. Frames stay in memory: nothing is written to disk, nothing is sent.

use crate::editor::cmd::command;
use crate::engine::ffmpeg::assign_to_kill_on_close_job;
use crate::engine::ffmpeg_args::dshow_input;
use crate::settings::{RecordMode, Settings, WebcamSize};
use std::io::Read;
use std::process::{Child, Stdio};

pub const CAMERA_IN_USE_AS_SOURCE: &str = "Camera already used as the recording source"; // tr
pub const CAMERA_UNAVAILABLE: &str = "Camera unavailable: {0}"; // tr

/// ffmpeg argv (without the program) that streams `alt` as square `px`×`px` BGRA frames at 30 fps on stdout.
pub fn webcam_args(alt: &str, px: u32) -> Result<Vec<String>, String> {
    let input = dshow_input(alt, None)?;
    let vf = format!("scale={px}:{px}:force_original_aspect_ratio=increase,crop={px}:{px},format=bgra");
    Ok(["-hide_banner", "-f", "dshow", "-i", &input, "-vf", &vf, "-r", "30", "-f", "rawvideo", "pipe:1"].map(String::from).to_vec())
}

/// Bubble side in physical px: 160/240/320 × scale, rounded down to even.
pub fn bubble_px(size: WebcamSize, scale: f32) -> u32 {
    let base = match size {
        WebcamSize::S => 160.0,
        WebcamSize::M => 240.0,
        WebcamSize::L => 320.0,
    };
    ((base * scale.max(0.0)) as u32) & !1
}

/// The webcam is also the Device-mode video source: it cannot be opened twice.
pub fn conflicts(s: &Settings) -> bool {
    s.record_mode == RecordMode::Device && s.device_video.is_some() && s.device_video == s.webcam_device
}

/// Starts the camera child: windowless, in the kill-on-close job, frames on stdout, errors on stderr.
pub fn spawn(program: &str, alt: &str, px: u32) -> Result<Child, String> {
    let mut c = command(program);
    c.args(webcam_args(alt, px)?).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    if !assign_to_kill_on_close_job(&child) {
        // a camera outside the job could outlive a crash of the app: never run it
        let _ = child.kill();
        let _ = child.wait();
        return Err("camera not started: no kill-on-close job".into());
    }
    Ok(child)
}

/// Splits a raw BGRA stream into whole `px*px*4` frames.
pub struct FrameReader<R: Read> {
    r: R,
    len: usize,
}

impl<R: Read> FrameReader<R> {
    pub fn new(r: R, px: u32) -> Self {
        FrameReader { r, len: (px as usize) * (px as usize) * 4 }
    }

    /// The next whole frame; None at end of stream (a partial tail is dropped).
    pub fn next_frame(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut buf = Vec::new();
        Ok(self.read_into(&mut buf)?.then_some(buf))
    }

    /// Fills `buf` (resized to one frame) with the next whole frame, reusing its allocation; false at end of stream.
    pub fn read_into(&mut self, buf: &mut Vec<u8>) -> std::io::Result<bool> {
        buf.resize(self.len, 0);
        let mut got = 0;
        while got < self.len {
            match self.r.read(&mut buf[got..]) {
                Ok(0) => return Ok(false),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bubble_px_table() {
        assert_eq!(bubble_px(WebcamSize::S, 1.0), 160);
        assert_eq!(bubble_px(WebcamSize::M, 1.0), 240);
        assert_eq!(bubble_px(WebcamSize::L, 1.0), 320);
        assert_eq!(bubble_px(WebcamSize::M, 1.25), 300);
        assert_eq!(bubble_px(WebcamSize::S, 1.33), 212, "212.8 -> 212");
        assert_eq!(bubble_px(WebcamSize::L, 1.5), 480);
        assert_eq!(bubble_px(WebcamSize::S, 1.01), 160, "161.6 -> 161 -> even 160");
    }

    #[test]
    fn webcam_args_exact() {
        let a = webcam_args("@device_pnp_cam", 240).unwrap();
        assert_eq!(
            a.join(" "),
            "-hide_banner -f dshow -i video=@device_pnp_cam -vf scale=240:240:force_original_aspect_ratio=increase,crop=240:240,format=bgra -r 30 -f rawvideo pipe:1"
        );
        for bad in ["a\"b", "a:b", "a\nb", ""] {
            assert!(webcam_args(bad, 240).is_err(), "{bad:?}");
        }
        assert!(webcam_args(&"x".repeat(600), 240).is_err());
    }

    #[test]
    fn frame_reader_reads_n_frames_then_none() {
        let px = 4;
        let n = 4 * 4 * 4;
        let mut data = Vec::new();
        for v in [1u8, 2, 3] {
            data.extend(std::iter::repeat_n(v, n));
        }
        data.extend([9u8; 10]); // partial tail
        // a reader that hands out at most 7 bytes per call
        struct Slow(std::io::Cursor<Vec<u8>>);
        impl Read for Slow {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                let k = b.len().min(7);
                self.0.read(&mut b[..k])
            }
        }
        let mut r = FrameReader::new(Slow(std::io::Cursor::new(data)), px);
        for v in [1u8, 2, 3] {
            assert_eq!(r.next_frame().unwrap(), Some(vec![v; n]));
        }
        assert_eq!(r.next_frame().unwrap(), None);
    }

    #[test]
    fn conflict_with_device_mode() {
        let s = |m, d: Option<&str>, w: Option<&str>| Settings { record_mode: m, device_video: d.map(Into::into), webcam_device: w.map(Into::into), ..Settings::default() };
        assert!(conflicts(&s(RecordMode::Device, Some("@c"), Some("@c"))));
        assert!(!conflicts(&s(RecordMode::Device, Some("@c"), Some("@d"))));
        assert!(!conflicts(&s(RecordMode::Fullscreen, Some("@c"), Some("@c"))));
        assert!(!conflicts(&s(RecordMode::Device, None, None)));
    }
}
