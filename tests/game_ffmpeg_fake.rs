//! The game recording reaches ffmpeg with the pinned gfxcapture arguments and the parent's priority. This test
//! exe is its own fake ffmpeg: re-run with `RS_FAKE_FFMPEG`, it records argv and its priority class and exits when
//! its stdin closes. No real ffmpeg, window or game is involved.
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]
use recorder::engine::ffmpeg::start_with;
use recorder::engine::ffmpeg_args::Encoder;
use recorder::engine::Recorder;
use recorder::settings::{AudioSource, Codec, GameCapture, Settings};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
}

/// The Windows priority class; on Unix the nice value (recorded for the record, asserted only on Windows).
fn priority_class() -> u32 {
    #[cfg(windows)]
    return unsafe { GetPriorityClass(GetCurrentProcess()) };
    #[cfg(not(windows))]
    return unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } as u32;
}

fn fake_ffmpeg(out: &Path) {
    let class = priority_class();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::fs::write(out, format!("{class:#x}\n{}", argv.join("\n"))).expect("write argv");
    eprintln!("Stream mapping:");
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

#[cfg(windows)]
fn main() {
    if let Some(out) = std::env::var_os("RS_FAKE_FFMPEG") {
        return fake_ffmpeg(Path::new(&out));
    }
    fake_ffmpeg_receives_game_args_below_normal();
    println!("test fake_ffmpeg_receives_game_args_below_normal ... ok");
}

fn fake_ffmpeg_receives_game_args_below_normal() {
    let out = std::env::temp_dir().join(format!("rs-fake-ffmpeg-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&out);
    std::env::set_var("RS_FAKE_FFMPEG", &out);
    let exe = std::env::current_exe().expect("test exe");
    let s = Settings {
        audio: AudioSource::None,
        codec: Codec::H264,
        game: Some(GameCapture { hwnd: 4242, window: true, monitor_idx: 0, out_size: None }),
        ..Settings::default()
    };
    let rec: Box<dyn Recorder> = Box::new(start_with(exe.to_str().expect("utf-8 path"), Encoder::Nvenc, &s, Path::new("x.mp4")).expect("start"));
    let t = Instant::now();
    while !out.exists() || std::fs::metadata(&out).map_or(0, |m| m.len()) == 0 {
        assert!(t.elapsed() < Duration::from_secs(10), "the fake ffmpeg never reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    rec.stop().expect("stop");
    let text = std::fs::read_to_string(&out).expect("argv file");
    let _ = std::fs::remove_file(&out);
    let mut lines = text.lines();
    let class = lines.next();
    #[cfg(windows)]
    // the parent's class: no lowering flag (a CI runner itself runs below normal)
    assert_eq!(class, Some(format!("{:#x}", priority_class()).as_str()), "game ffmpeg keeps normal priority (see docs/features.md)");
    #[cfg(not(windows))]
    let _ = class;
    let argv: Vec<&str> = lines.collect();
    let joined = format!(" {} ", argv.join(" "));
    for want in ["-f lavfi -i gfxcapture=hwnd=4242:max_framerate=60,fps=60", "-fps_mode cfr", "-c:v h264_nvenc", "-preset p1", "-bf 0"] {
        assert!(joined.contains(&format!(" {want} ")), "{want}: {argv:?}");
    }
}

/// gfxcapture (Windows Graphics Capture) game recording exists only on Windows: nothing to run elsewhere.
#[cfg(not(windows))]
fn main() {
    println!("skipped: Windows-only feature");
}
