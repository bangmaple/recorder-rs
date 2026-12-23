//! Manual check M-2 (needs a real desktop window and ffmpeg): never run by default.
#[test]
#[ignore = "manual M-2: records a real helper window for 3 s with ffmpeg; ffprobe duration 3 ± 0.3 s"]
fn window_real_records_helper_3s() {
    // Run by hand on a desktop session only: open a helper window, choose it in the picker, record 3 s,
    // then `ffprobe -show_entries format=duration` on the file and log the value in the ledger.
}

/// Needs a desktop, ffmpeg on PATH and the handle of an open window in `RECORDER_TEST_HWND`; the file goes to
/// `RECORDER_TEST_OUT`. Without Direct3D in ffmpeg this goes through our own window capture.
#[cfg(windows)]
#[test]
#[ignore = "records a real window of the desktop"]
fn a_real_window_is_recorded() {
    use recorder::engine::{self, CaptureSource};
    use recorder::settings::{AudioSource, Settings};
    let hwnd = std::env::var("RECORDER_TEST_HWND").unwrap().parse().unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("RECORDER_TEST_OUT").unwrap());
    let s = Settings { source: CaptureSource::Window { hwnd }, audio: AudioSource::System, ..Settings::default() };
    let r = engine::start(&s, &out).unwrap();
    println!("info: {}", r.info());
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert!(r.alive());
    r.stop().unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() > 1000);
}
