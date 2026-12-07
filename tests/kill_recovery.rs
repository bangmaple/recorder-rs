//! Crash checks. The parent tests re-run this test exe as a child (`*_child` tests, driven by env vars) and
//! hard-kill it: a killed recording must stay playable, and no ffmpeg may outlive its parent.
//! Windows only (PowerShell, tasklist, the native engine): on Linux the same guarantee is the `SpawnTied` unit test and
//! `editor_export::hard_killed_*`, and `Settings::default()` there would open the screen picker.
#![cfg(windows)]
use recorder::engine;
use recorder::settings::{AudioSource, Codec, Engine, Settings};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

fn child_test(name: &str) -> Command {
    let mut c = Command::new(std::env::current_exe().expect("test exe"));
    c.args([name, "--exact", "--ignored", "--nocapture"]);
    c
}

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(name);
    let _ = std::fs::remove_file(&p);
    p
}

/// Records ~4 s, then dies without stopping: the ffmpeg engine loses its ffmpeg child, native aborts the process.
#[test]
#[ignore = "child of killed_recordings_stay_playable"]
fn kill_child() {
    let Ok(out) = std::env::var("KILL_OUT") else { return };
    let native = std::env::var("KILL_ENGINE").is_ok_and(|e| e == "native");
    let codec = if std::env::var("KILL_CODEC").is_ok_and(|c| c == "h264") { Codec::H264 } else { Codec::Hevc };
    let audio = if std::env::var("KILL_AUDIO").is_ok_and(|a| a == "none") { AudioSource::None } else { AudioSource::System };
    let s = Settings { codec, audio, engine: if native { Engine::Native } else { Engine::Ffmpeg }, ..Settings::default() };
    let rec = engine::start(&s, Path::new(&out)).expect("start");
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

fn duration(path: &Path) -> f64 {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(o.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0.0)
}

#[test]
#[ignore = "hard-kills child processes; needs a display, GPU encoder and render device"]
fn killed_recordings_stay_playable() {
    // Native HEVC is deliberately absent: the MF sink cannot write fragmented HEVC (see spec).
    for (engine, codec, audio) in [("ffmpeg", "hevc", "system"), ("ffmpeg", "h264", "none"), ("native", "h264", "system")] {
        let out = temp(&format!("recorder_kill_{engine}_{codec}_{audio}.mp4"));
        let st = child_test("kill_child")
            .env("KILL_OUT", &out)
            .env("KILL_ENGINE", engine)
            .env("KILL_CODEC", codec)
            .env("KILL_AUDIO", audio)
            .status()
            .expect("run child");
        println!("{engine}/{codec}/{audio}: child {st}");
        let d = duration(&out);
        println!("{engine}/{codec}/{audio}: duration {d}");
        assert!(d > 0.0, "{engine}/{codec}/{audio}: killed recording has no duration");
    }
}

/// Records with no audio (ffmpeg then only stops on `q`) and sleeps; the parent kills it.
#[test]
#[ignore = "child of no_orphan_ffmpeg_after_parent_dies"]
fn orphan_child() {
    if std::env::var("ORPHAN_CHILD").is_err() {
        return;
    }
    let s = Settings { audio: AudioSource::None, ..Settings::default() };
    let _rec = engine::start(&s, &temp("recorder_orphan.mp4")).expect("start");
    std::thread::sleep(Duration::from_secs(120));
}

fn ffmpeg_child_of(parent: u32) -> Option<u32> {
    let ps = format!("Get-CimInstance Win32_Process -Filter \"Name='ffmpeg.exe' AND ParentProcessId={parent}\" | Select-Object -First 1 -ExpandProperty ProcessId");
    let o = Command::new("powershell").args(["-NoProfile", "-Command", &ps]).output().expect("powershell");
    String::from_utf8_lossy(&o.stdout).trim().parse().ok()
}

fn running(pid: u32) -> bool {
    let o = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().expect("tasklist");
    String::from_utf8_lossy(&o.stdout).contains("ffmpeg.exe")
}

fn wait_for(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    cond()
}

#[test]
#[ignore = "hard-kills a child process; needs a display and GPU encoder"]
fn no_orphan_ffmpeg_after_parent_dies() {
    let mut parent: Child = child_test("orphan_child").env("ORPHAN_CHILD", "1").spawn().expect("spawn child");
    let mut ff = None;
    wait_for(Duration::from_secs(30), || {
        ff = ffmpeg_child_of(parent.id());
        ff.is_some()
    });
    let Some(ff) = ff else {
        let _ = parent.kill();
        panic!("child never started ffmpeg");
    };
    parent.kill().expect("kill parent");
    let _ = parent.wait();
    let gone = wait_for(Duration::from_secs(3), || !running(ff));
    if !gone {
        let _ = Command::new("taskkill").args(["/PID", &ff.to_string(), "/F"]).status(); // our own orphan
    }
    assert!(gone, "ffmpeg pid {ff} outlived its killed parent");
}
