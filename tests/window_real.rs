//! Manual check M-2 (needs a real desktop window and ffmpeg): never run by default.
#[test]
#[ignore = "manual M-2: records a real helper window for 3 s with ffmpeg; ffprobe duration 3 ± 0.3 s"]
fn window_real_records_helper_3s() {
    // Run by hand on a desktop session only: open a helper window, choose it in the picker, record 3 s,
    // then `ffprobe -show_entries format=duration` on the file and log the value in the ledger.
}
