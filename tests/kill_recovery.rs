//! Crash-safety check: record ~4 s, hard-kill, leave the partial file for ffprobe.
//! Run: KILL_ENGINE=ffmpeg|native KILL_CODEC=hevc|h264 [KILL_AUDIO=none] KILL_OUT=<path> cargo test --test kill_recovery -- --ignored
use recorder::engine;
use recorder::settings::{AudioSource, Codec, Engine, Settings};
use std::process::Command;
use std::time::Duration;

#[test]
#[ignore = "hard-kills the process; run by hand, see module doc"]
fn kill_mid_recording() {
    let native = std::env::var("KILL_ENGINE").map(|e| e == "native").unwrap_or(false);
    let codec = if std::env::var("KILL_CODEC").map(|c| c == "h264").unwrap_or(false) { Codec::H264 } else { Codec::Hevc };
    let out = std::path::PathBuf::from(std::env::var("KILL_OUT").expect("KILL_OUT"));
    let _ = std::fs::remove_file(&out);
    let audio = if std::env::var("KILL_AUDIO").map(|a| a == "none").unwrap_or(false) { AudioSource::None } else { AudioSource::System };
    let s = Settings { codec, audio, engine: if native { Engine::Native } else { Engine::Ffmpeg }, ..Settings::default() };
    let rec = engine::start(&s, &out).expect("start");
    std::thread::sleep(Duration::from_secs(4));
    if native {
        std::process::abort();
    }
    // Kill only our own ffmpeg child, never other ffmpeg processes.
    let ps = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='ffmpeg.exe' AND ParentProcessId={}\" | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}",
        std::process::id()
    );
    Command::new("powershell").args(["-NoProfile", "-Command", &ps]).status().expect("kill child");
    std::thread::sleep(Duration::from_millis(500));
    std::mem::forget(rec);
}
