use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::cmd::{command, export_command};
use super::project::escape_filter_path;
use crate::engine::ffmpeg::assign_to_kill_on_close_job;

const CANCEL_POLL: Duration = Duration::from_millis(100);
const MODEL_URL_BASE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelChoice {
    TinyEn,
    BaseEn,
}

impl ModelChoice {
    pub fn file_name(self) -> &'static str {
        match self {
            ModelChoice::TinyEn => "ggml-tiny.en.bin",
            ModelChoice::BaseEn => "ggml-base.en.bin",
        }
    }

    pub fn url(self) -> String {
        format!("{MODEL_URL_BASE}/{}", self.file_name())
    }

    /// Nominal download size (the real files are a little larger); used only for the completeness check.
    pub fn approx_bytes(self) -> u64 {
        match self {
            ModelChoice::TinyEn => 75_000_000,
            ModelChoice::BaseEn => 142_000_000,
        }
    }
}

/// Where downloaded models live; falls back to a relative `recorder-rs/models` when the needed env var is missing.
pub fn model_dir() -> PathBuf {
    model_dir_from(std::env::consts::OS, &|k| std::env::var(k).ok())
}

/// Pure core of `model_dir` so every OS branch is testable on one machine.
fn model_dir_from(os: &str, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let get = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = match os {
        "windows" => get("APPDATA"),
        "macos" => get("HOME").map(|h| h.join("Library").join("Application Support")),
        _ => get("XDG_DATA_HOME").or_else(|| get("HOME").map(|h| h.join(".local").join("share"))),
    };
    base.unwrap_or_default().join("recorder-rs").join("models")
}

/// ffmpeg arguments (no program name) that transcribe `src` into an SRT at `out_srt`.
/// Paths use the quoted, drive-colon-escaped form from the whisper trial (a bare `C:/...` breaks on the option `:`).
pub fn whisper_args(src: &Path, model: &Path, language: &str, use_gpu: bool, out_srt: &Path) -> Vec<String> {
    let filter = format!(
        "aformat=sample_rates=16000:channel_layouts=mono,whisper=model='{}':language={language}:queue=30:use_gpu={use_gpu}:destination='{}':format=srt",
        escape_filter_path(model),
        escape_filter_path(out_srt),
    );
    ["-hide_banner", "-i"]
        .map(String::from)
        .into_iter()
        .chain([src.to_string_lossy().into_owned()])
        .chain(["-vn", "-af"].map(String::from))
        .chain([filter])
        .chain(["-f", "null", "-"].map(String::from))
        .collect()
}

enum Outcome {
    Cancelled,
    Finished(ExitStatus, String),
}

/// Spawns `cmd`, drains stderr on a thread and polls `cancel` every 100 ms; cancel kills the child.
fn run_polled(mut cmd: Command, name: &str, cancel: &AtomicBool) -> Result<Outcome, String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("{name} not found on PATH")
        } else {
            format!("failed to start {name}: {e}")
        }
    })?;
    assign_to_kill_on_close_job(&child);
    let stderr = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = e.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });
    let text = |t: Option<std::thread::JoinHandle<String>>| t.and_then(|t| t.join().ok()).unwrap_or_default();
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            text(stderr);
            return Ok(Outcome::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Outcome::Finished(status, text(stderr))),
            Ok(None) => std::thread::sleep(CANCEL_POLL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                text(stderr);
                return Err(format!("waiting for {name}: {e}"));
            }
        }
    }
}

/// Last ~300 characters of `s`, flattened to one line.
fn tail(s: &str) -> String {
    let flat = s.trim().replace(['\r', '\n'], " | ");
    let skip = flat.chars().count().saturating_sub(300);
    flat.chars().skip(skip).collect()
}

/// `auto`, or a language tag: 2-3 letters then `-` groups of 2-8 letters/digits (`en`, `pt-BR`, `zh-Hans-CN`).
/// The value goes into the filtergraph unquoted, so anything with `:`, `=`, `,`, quotes or spaces must not pass.
pub fn valid_language(l: &str) -> bool {
    if l == "auto" {
        return true;
    }
    let mut parts = l.split('-');
    let head = parts.next().unwrap_or_default();
    (2..=3).contains(&head.len())
        && head.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Deletes a leftover `out_srt` so a stale non-empty file cannot pass the success check.
fn remove_stale(out_srt: &Path) -> Result<(), String> {
    match std::fs::remove_file(out_srt) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove old {}: {e}", out_srt.display())),
    }
}

/// Blocks until ffmpeg has written the SRT (the filter reports no progress); polls `cancel` every 100 ms.
/// Cancel and failure delete `out_srt`.
pub fn transcribe(
    src: &Path,
    model: &Path,
    language: &str,
    use_gpu: bool,
    out_srt: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !valid_language(language) {
        return Err("invalid language code".into());
    }
    if !model.is_file() {
        return Err(format!("whisper model not found: {} \u{2014} download it first", model.display()));
    }
    remove_stale(out_srt)?;
    let mut cmd = export_command("ffmpeg");
    cmd.args(whisper_args(src, model, language, use_gpu, out_srt));
    match run_polled(cmd, "ffmpeg", cancel)? {
        Outcome::Cancelled => {
            let _ = std::fs::remove_file(out_srt);
            Err("transcription cancelled".into())
        }
        Outcome::Finished(status, err) => {
            if err.contains("No such filter: 'whisper'") {
                return Err("this ffmpeg build has no whisper filter".into());
            }
            if !status.success() {
                let _ = std::fs::remove_file(out_srt);
                return Err(format!("ffmpeg exited with {status}: {}", tail(&err)));
            }
            if !std::fs::metadata(out_srt).is_ok_and(|m| m.len() > 0) {
                let _ = std::fs::remove_file(out_srt);
                return Err("ffmpeg finished but produced no subtitles".into());
            }
            Ok(())
        }
    }
}

/// curl arguments (no program name); HTTPS only, including after redirects, and a stalled transfer (under 1 KiB/s for
/// 30 s) is aborted by curl itself instead of hanging until the user cancels.
fn curl_args(part: &Path, url: &str) -> Vec<OsString> {
    ["-L", "--fail", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https", "--speed-limit", "1024", "--speed-time", "30", "-o"]
        .map(OsString::from)
        .into_iter()
        .chain([part.as_os_str().to_owned(), OsString::from(url)])
        .collect()
}

/// Downloads `choice` into `model_dir()` (or returns the complete file already there).
pub fn download_model(choice: ModelChoice, cancel: &AtomicBool) -> Result<PathBuf, String> {
    download_model_to(&model_dir(), choice, cancel)
}

fn download_model_to(dir: &Path, choice: ModelChoice, cancel: &AtomicBool) -> Result<PathBuf, String> {
    let complete = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() >= choice.approx_bytes() / 10 * 9);
    let dest = dir.join(choice.file_name());
    if complete(&dest) {
        return Ok(dest);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let part = dir.join(format!("{}.part", choice.file_name()));
    // shortcut: shells out to curl (present on Windows 10+, macOS, most Linux); swap for an HTTP crate if curl is missing
    let mut cmd = command("curl");
    cmd.args(curl_args(&part, &choice.url()));
    match run_polled(cmd, "curl", cancel) {
        Ok(Outcome::Finished(status, _)) if status.success() => {}
        Ok(Outcome::Finished(status, err)) => {
            let _ = std::fs::remove_file(&part);
            return Err(format!("download failed ({status}): {}", tail(&err)));
        }
        Ok(Outcome::Cancelled) => {
            let _ = std::fs::remove_file(&part);
            return Err("download cancelled".into());
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    if !complete(&part) {
        let _ = std::fs::remove_file(&part);
        return Err("download incomplete".into());
    }
    std::fs::rename(&part, &dest).map_err(|e| format!("cannot move model into place: {e}"))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn language_codes_are_validated() {
        for ok in ["auto", "en", "eng", "EN", "en-US", "pt-BR", "zh-Hans-CN", "en-12345678"] {
            assert!(valid_language(ok), "{ok}");
        }
        for bad in [
            "", "e", "engl", "english", "Auto", "en-", "-en", "en--US", "en-U", "en-123456789", "en:destination=x", "en,x", "en x",
            "en'", "en\n", "\u{e9}n",
        ] {
            assert!(!valid_language(bad), "{bad:?}");
        }
    }

    #[test]
    fn language_injection_is_rejected_before_anything_runs() {
        let e = transcribe(Path::new("in.mp4"), Path::new("m.bin"), "en:destination=x", false, Path::new("o.srt"), &AtomicBool::new(false));
        assert_eq!(e, Err("invalid language code".to_string()));
    }

    #[test]
    fn curl_is_https_only() {
        let a = curl_args(Path::new("m.part"), "https://example.com/m.bin");
        let a: Vec<&str> = a.iter().filter_map(|x| x.to_str()).collect();
        assert!(a.windows(2).any(|w| w == ["--proto", "=https"]), "{a:?}");
        assert!(a.windows(2).any(|w| w == ["--proto-redir", "=https"]), "{a:?}");
        assert!(a.windows(2).any(|w| w == ["--speed-limit", "1024"]) && a.windows(2).any(|w| w == ["--speed-time", "30"]), "{a:?}");
        assert_eq!(&a[a.len() - 3..], ["-o", "m.part", "https://example.com/m.bin"]);
    }

    #[test]
    fn stale_output_is_removed_and_missing_is_fine() {
        let d = std::env::temp_dir().join(format!("editor_sub_stale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        let f = d.join("old.srt");
        assert!(std::fs::write(&f, "1\n00:00:00,000 --> 00:00:01,000\nstale\n").is_ok());
        assert_eq!(remove_stale(&f), Ok(()));
        assert!(!f.exists());
        assert_eq!(remove_stale(&f), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn sleeper() -> Command {
        let mut c = if cfg!(windows) { command("ping") } else { command("sleep") };
        if cfg!(windows) {
            c.args(["-n", "30", "127.0.0.1"]);
        } else {
            c.arg("30");
        }
        c
    }

    #[test]
    fn run_polled_cancel_kills_the_child_quickly() {
        let t = std::time::Instant::now();
        let r = run_polled(sleeper(), "sleeper", &AtomicBool::new(true));
        assert!(matches!(r, Ok(Outcome::Cancelled)));
        assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    }

    #[test]
    fn run_polled_failure_reports_status_and_stderr() {
        let mut c = if cfg!(windows) { command("cmd") } else { command("sh") };
        if cfg!(windows) {
            c.args(["/C", "echo oops 1>&2 & exit 3"]);
        } else {
            c.args(["-c", "echo oops >&2; exit 3"]);
        }
        match run_polled(c, "failer", &AtomicBool::new(false)) {
            Ok(Outcome::Finished(status, err)) => {
                assert_eq!(status.code(), Some(3));
                assert_eq!(tail(&err), "oops");
            }
            _ => panic!("expected Finished"),
        }
    }

    #[test]
    fn run_polled_missing_program_is_clear() {
        let r = run_polled(command("no-such-program-xyz"), "no-such-program-xyz", &AtomicBool::new(false));
        assert!(matches!(r, Err(e) if e == "no-such-program-xyz not found on PATH"));
    }

    #[test]
    fn tail_keeps_the_last_300_chars_on_one_line() {
        let t = tail(&format!("{}\nend", "x".repeat(500)));
        assert_eq!(t.chars().count(), 300);
        assert!(t.ends_with(" | end"), "{t}");
    }

    #[test]
    fn whisper_args_shape() {
        let a = whisper_args(Path::new("in.mp4"), Path::new("m.bin"), "en", false, Path::new("o.srt"));
        let want = [
            "-hide_banner",
            "-i",
            "in.mp4",
            "-vn",
            "-af",
            "aformat=sample_rates=16000:channel_layouts=mono,whisper=model='m.bin':language=en:queue=30:use_gpu=false:destination='o.srt':format=srt",
            "-f",
            "null",
            "-",
        ];
        assert_eq!(a, want.map(String::from));
        let t = whisper_args(Path::new("in.mp4"), Path::new("m.bin"), "en", true, Path::new("o.srt"));
        assert!(t[5].contains(":use_gpu=true:"));
    }

    #[test]
    fn whisper_args_escape_windows_path() {
        let a = whisper_args(
            Path::new("in.mp4"),
            Path::new(r"C:\Users\Bang Ngo\m.bin"),
            "en",
            true,
            Path::new(r"C:\Users\Bang Ngo\it's.srt"),
        );
        assert!(a[5].contains(r"model='C\:/Users/Bang Ngo/m.bin':"), "{}", a[5]);
        assert!(a[5].contains(r"destination='C\:/Users/Bang Ngo/it\'\''s.srt':"), "{}", a[5]);
    }

    #[test]
    fn model_choice_names_and_urls() {
        assert_eq!(ModelChoice::TinyEn.file_name(), "ggml-tiny.en.bin");
        assert_eq!(ModelChoice::BaseEn.file_name(), "ggml-base.en.bin");
        assert_eq!(
            ModelChoice::BaseEn.url(),
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin"
        );
        assert_eq!(
            ModelChoice::TinyEn.url(),
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en.bin"
        );
        assert_eq!(ModelChoice::TinyEn.approx_bytes(), 75_000_000);
        assert_eq!(ModelChoice::BaseEn.approx_bytes(), 142_000_000);
    }

    #[test]
    fn missing_model_is_clear_error() {
        let cancel = AtomicBool::new(false);
        let m = Path::new("no_such_dir/ggml-none.bin");
        let e = transcribe(Path::new("in.mp4"), m, "en", false, Path::new("o.srt"), &cancel).unwrap_err();
        assert_eq!(e, "whisper model not found: no_such_dir/ggml-none.bin \u{2014} download it first");
    }

    #[test]
    fn model_dir_ends_with_recorder_rs_models() {
        assert!(model_dir().ends_with(Path::new("recorder-rs").join("models")));
    }

    #[test]
    fn model_dir_windows_uses_appdata() {
        let d = model_dir_from("windows", &env_of(&[("APPDATA", r"C:\Users\x\AppData\Roaming")]));
        assert_eq!(d, PathBuf::from(r"C:\Users\x\AppData\Roaming").join("recorder-rs").join("models"));
    }

    #[test]
    fn model_dir_macos_uses_application_support() {
        let d = model_dir_from("macos", &env_of(&[("HOME", "/Users/x")]));
        let want = PathBuf::from("/Users/x").join("Library").join("Application Support").join("recorder-rs").join("models");
        assert_eq!(d, want);
    }

    #[test]
    fn model_dir_linux_prefers_xdg_then_home() {
        let d = model_dir_from("linux", &env_of(&[("XDG_DATA_HOME", "/xdg"), ("HOME", "/h")]));
        assert_eq!(d, PathBuf::from("/xdg").join("recorder-rs").join("models"));
        let d = model_dir_from("linux", &env_of(&[("XDG_DATA_HOME", ""), ("HOME", "/h")]));
        assert_eq!(d, PathBuf::from("/h").join(".local").join("share").join("recorder-rs").join("models"));
    }

    #[test]
    fn model_dir_without_env_is_relative() {
        for os in ["windows", "macos", "linux"] {
            assert_eq!(model_dir_from(os, &env_of(&[])), PathBuf::from("recorder-rs").join("models"), "{os}");
        }
    }

    #[test]
    fn existing_complete_model_is_returned_without_download() {
        let d = std::env::temp_dir().join(format!("editor_sub_unit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        let f = d.join(ModelChoice::TinyEn.file_name());
        let ok = std::fs::File::create(&f).and_then(|h| h.set_len(ModelChoice::TinyEn.approx_bytes()));
        assert!(ok.is_ok());
        let got = download_model_to(&d, ModelChoice::TinyEn, &AtomicBool::new(true));
        assert_eq!(got, Ok(f));
        let _ = std::fs::remove_dir_all(&d);
    }
}
