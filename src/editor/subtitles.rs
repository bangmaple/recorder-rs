use std::ffi::OsString;
use crate::platform::process::SpawnTied;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::cmd::command;
#[cfg(not(all(feature = "whisper", not(windows))))]
use super::cmd::export_command;
use serde::{Deserialize, Serialize};
use super::project::escape_filter_path;
use crate::engine::ffmpeg::assign_to_kill_on_close_job;

const CANCEL_POLL: Duration = Duration::from_millis(100);
const MODEL_URL_BASE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ModelChoice {
    #[default]
    #[serde(rename = "tiny.en")]
    TinyEn,
    #[serde(rename = "base.en")]
    BaseEn,
    #[serde(rename = "base")]
    Base,
    #[serde(rename = "small")]
    Small,
    #[serde(rename = "large-v3-turbo-q5_0")]
    TurboQ5,
}

pub const ALL: [ModelChoice; 5] = [ModelChoice::TinyEn, ModelChoice::BaseEn, ModelChoice::Base, ModelChoice::Small, ModelChoice::TurboQ5];

/// Pinned from huggingface.co/ggerganov/whisper.cpp at commit 5359861c (LFS sha256 per file), in `ALL` order.
const PINS: [(&str, &str, u64, &str); 5] = [
    ("tiny.en", "ggml-tiny.en.bin", 77_704_715, "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f"),
    ("base.en", "ggml-base.en.bin", 147_964_211, "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002"),
    ("base", "ggml-base.bin", 147_951_465, "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"),
    ("small", "ggml-small.bin", 487_601_967, "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"),
    // quantised: whether ffmpeg's whisper filter loads it is UNVERIFIED until the manual check M-15
    ("large-v3-turbo-q5_0", "ggml-large-v3-turbo-q5_0.bin", 574_041_195, "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"),
];

impl ModelChoice {
    fn pin(self) -> (&'static str, &'static str, u64, &'static str) {
        PINS[self as usize]
    }
    /// The model's name as shown (never translated); also its settings value.
    pub fn name(self) -> &'static str {
        self.pin().0
    }
    pub fn file(self) -> &'static str {
        self.pin().1
    }
    /// Old name of `file`, kept for existing callers.
    pub fn file_name(self) -> &'static str {
        self.file()
    }
    /// The exact size of the file.
    pub fn bytes(self) -> u64 {
        self.pin().2
    }
    pub fn sha256(self) -> &'static str {
        self.pin().3
    }
    /// Whether ffmpeg's whisper filter is not known to load the model (the quantised one: manual check M-15).
    pub fn unverified(self) -> bool {
        self == ModelChoice::TurboQ5
    }
    pub fn english_only(self) -> bool {
        matches!(self, ModelChoice::TinyEn | ModelChoice::BaseEn)
    }
    pub fn tier(self) -> &'static str {
        match self {
            ModelChoice::TinyEn | ModelChoice::Base => "Fast", // tr
            ModelChoice::BaseEn | ModelChoice::Small => "Balanced", // tr
            ModelChoice::TurboQ5 => "Accurate", // tr
        }
    }
    pub fn url(self) -> String {
        format!("{MODEL_URL_BASE}/{}", self.file())
    }
}

/// The language the whisper filter gets: English-only models always `en`; `auto` detects once (`lock`: the filter's
/// own `auto` re-detects every chunk).
pub fn effective_language(m: ModelChoice, stored: &str) -> &str {
    if m.english_only() {
        "en"
    } else if stored == "auto" {
        "lock"
    } else {
        stored
    }
}

pub const NO_WHISPER: &str = "This ffmpeg build has no whisper filter (needs ffmpeg 8.0 or newer built with whisper)"; // tr
pub const CHECKSUM_MISMATCH: &str = "Download failed: checksum mismatch"; // tr

/// Whether `program` (ffmpeg) has the whisper filter: `-h filter=whisper` lists its options only when it does.
pub fn whisper_available(program: &str) -> Result<(), &'static str> {
    let mut c = command(program);
    c.args(["-hide_banner", "-h", "filter=whisper"]);
    whisper_probe(c, Duration::from_secs(5))
}

fn whisper_probe(c: Command, timeout: Duration) -> Result<(), &'static str> {
    match super::cmd::run_captured(c, None, timeout, "timed out") {
        Ok((_, out, _)) if String::from_utf8_lossy(&out).contains("destination") => Ok(()),
        _ => Err(NO_WHISPER),
    }
}

/// Whether this build can transcribe. With whisper.cpp inside it always can; otherwise it is
/// `whisper_available("ffmpeg")`, asked once per run (call it on a worker: it starts ffmpeg).
pub fn whisper_ready() -> Result<(), &'static str> {
    if cfg!(all(feature = "whisper", not(windows))) {
        return Ok(());
    }
    static ONCE: std::sync::OnceLock<Result<(), &'static str>> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| whisper_available("ffmpeg"))
}

/// Model downloads go only to `https://huggingface.co` and its CDN (`*.cdn.hf.co`, legacy `cdn-lfs.hf.co` / `cdn-lfs-<alnum labels>.hf.co`):
/// lowercase https, no userinfo, port absent or 443.
pub fn host_allowed(url: &str) -> bool {
    if !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains('\\') {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let auth = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if auth.contains('@') {
        return false;
    }
    let (host, port) = match auth.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (auth, None),
    };
    let labels_ok = |h: &str| h.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
    let cdn = host.strip_suffix(".cdn.hf.co").is_some_and(labels_ok);
    let lfs = host.strip_suffix(".hf.co").is_some_and(|p| {
        p == "cdn-lfs" || p.strip_prefix("cdn-lfs-").is_some_and(|r| r.split('-').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())))
    });
    port.is_none_or(|p| p == "443") && (host == "huggingface.co" || cdn || lfs)
}

/// Where downloaded models live, under the app folder; falls back to a relative `<app>/models` when the needed env var is missing.
/// Each app keeps its own models (model delete is destructive), so the GPUI binary never sees the Slint app's.
pub fn model_dir() -> PathBuf {
    model_dir_from(std::env::consts::OS, &|k| std::env::var(k).ok(), crate::platform::paths::app_name())
}

/// Pure core of `model_dir` so every OS branch is testable on one machine. `app` is the app folder name.
fn model_dir_from(os: &str, env: &dyn Fn(&str) -> Option<String>, app: &str) -> PathBuf {
    let get = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = match os {
        "windows" => get("APPDATA"),
        "macos" => get("HOME").map(|h| h.join("Library").join("Application Support")),
        _ => get("XDG_DATA_HOME").or_else(|| get("HOME").map(|h| h.join(".local").join("share"))),
    };
    base.unwrap_or_default().join(app).join("models")
}

/// ffmpeg arguments (no program name) that transcribe `src` into an SRT at `out_srt`.
/// Paths use the quoted, drive-colon-escaped form from the whisper trial (a bare `C:/...` breaks on the option `:`).
pub fn transcribe_args(src: &Path, model: &Path, language: &str, use_gpu: bool, out_srt: &Path) -> Result<Vec<String>, String> {
    if !valid_language(language) {
        return Err("invalid language code".into());
    }
    Ok(whisper_args(src, model, language, use_gpu, out_srt))
}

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

pub(super) enum Outcome {
    Cancelled,
    Finished(ExitStatus, String),
}

/// Spawns `cmd`, drains stderr on a thread and polls `cancel` every 100 ms; cancel kills the child.
pub(super) fn run_polled(mut cmd: Command, name: &str, cancel: &AtomicBool) -> Result<Outcome, String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn_tied().map_err(|e| {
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
pub(super) fn tail(s: &str) -> String {
    let flat = s.trim().replace(['\r', '\n'], " | ");
    let skip = flat.chars().count().saturating_sub(300);
    flat.chars().skip(skip).collect()
}

/// `auto`, `lock` (detect once, see `effective_language`), or a language tag: 2-3 letters then `-` groups of 2-8 letters/digits (`en`, `pt-BR`, `zh-Hans-CN`).
/// The value goes into the filtergraph unquoted, so anything with `:`, `=`, `,`, quotes or spaces must not pass.
pub fn valid_language(l: &str) -> bool {
    if l == "auto" || l == "lock" {
        return true;
    }
    let mut parts = l.split('-');
    let head = parts.next().unwrap_or_default();
    (2..=3).contains(&head.len())
        && head.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Deletes a leftover `out_srt` so a stale non-empty file cannot pass the success check.
pub(super) fn remove_stale(out_srt: &Path) -> Result<(), String> {
    match std::fs::remove_file(out_srt) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove old {}: {e}", out_srt.display())),
    }
}

static RECORDING: AtomicBool = AtomicBool::new(false);

/// Told on every UI tick: while true, the in-app whisper engine neither starts nor computes.
pub fn set_recording(on: bool) {
    RECORDING.store(on, Ordering::SeqCst);
}

/// Blocks until the SRT is written; cancel and failure delete `out_srt`.
/// Windows: ffmpeg's whisper filter. Elsewhere: whisper.cpp inside the app (feature `whisper`).
pub fn transcribe(
    src: &Path,
    model: &Path,
    language: &str,
    use_gpu: bool,
    out_srt: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    transcribe_with_progress(src, model, language, use_gpu, out_srt, cancel, &mut |_| {})
}

/// `transcribe` that reports `0..=1` on the calling thread (ffmpeg's filter has nothing to report).
pub fn transcribe_with_progress(
    src: &Path,
    model: &Path,
    language: &str,
    use_gpu: bool,
    out_srt: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<(), String> {
    if !valid_language(language) {
        return Err("invalid language code".into());
    }
    if !model.is_file() {
        return Err(format!("whisper model not found: {} \u{2014} download it first", model.display()));
    }
    #[cfg(all(feature = "whisper", not(windows)))]
    {
        let job = super::whisper_native::Job { src, model, language, use_gpu, out_srt };
        super::whisper_native::run(&job, cancel, &RECORDING, progress, &super::whisper_native::ffmpeg_decode, &super::whisper_native::whisper_cpp)
    }
    #[cfg(not(all(feature = "whisper", not(windows))))]
    {
        let _ = progress;
        transcribe_ffmpeg(src, model, language, use_gpu, out_srt, cancel)
    }
}

#[cfg(not(all(feature = "whisper", not(windows))))]
fn transcribe_ffmpeg(src: &Path, model: &Path, language: &str, use_gpu: bool, out_srt: &Path, cancel: &AtomicBool) -> Result<(), String> {
    remove_stale(out_srt)?;
    let mut cmd = export_command("ffmpeg");
    cmd.args(transcribe_args(src, model, language, use_gpu, out_srt)?);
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

const MAX_HOPS: usize = 5;

/// One response of a hop: its status and `location`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    pub status: u16,
    pub location: Option<String>,
}

/// One request of `url` into `part`, redirects not followed; the callback gets the bytes so far.
pub type HopFn<'a> = dyn Fn(&str, &Path, &AtomicBool, &dyn Fn(u64)) -> Result<Hop, String> + 'a;

/// curl arguments for one hop: https only, no redirect following (`--max-redirs 0`, no `-L`), at most `max` bytes, a
/// stalled transfer (under 1 KiB/s for 30 s) aborted by curl.
pub fn curl_args(url: &str, max: u64, hdr: &Path, part: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "-q", "-sS", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0", "--tlsv1.2", "--connect-timeout", "15", "--speed-limit", "1024", "--speed-time", "30", "--max-filesize",
    ]
    .map(OsString::from)
    .into();
    a.push(max.to_string().into());
    a.extend(["-D".into(), hdr.into(), "-o".into(), part.into(), "-H".into(), format!("User-Agent: recorder-rs/{}", env!("CARGO_PKG_VERSION")).into(), url.into()]);
    a
}

/// The real hop: System32 curl.exe (never one from PATH or the app folder), proxy/CA variables removed, killed with
/// the app, cancel polled every 100 ms, a body past `max` killed.
fn curl_hop(max: u64) -> impl Fn(&str, &Path, &AtomicBool, &dyn Fn(u64)) -> Result<Hop, String> {
    move |url, part, cancel, progress| {
        let hdr = part.with_extension("hdr");
        let _ = std::fs::remove_file(&hdr);
        let mut c = command(&crate::update::source::default_curl().to_string_lossy());
        for k in crate::games::net::SCRUBBED_ENV {
            c.env_remove(k);
        }
        let mut child = c
            .args(curl_args(url, max, &hdr, part))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_tied()
            .map_err(|_| "cannot start curl.exe".to_string())?;
        assign_to_kill_on_close_job(&child);
        let code = loop {
            let len = std::fs::metadata(part).map_or(0, |m| m.len());
            if cancel.load(Ordering::SeqCst) || len > max {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&hdr);
                return Err(if len > max { "file too large".into() } else { "download cancelled".into() });
            }
            progress(len);
            match child.try_wait() {
                Ok(Some(st)) => break st.code().unwrap_or(-1),
                Ok(None) => std::thread::sleep(CANCEL_POLL),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("waiting for curl.exe failed".into());
                }
            }
        };
        let mut dump = String::new();
        let read = std::fs::File::open(&hdr).and_then(|f| f.take(64 * 1024).read_to_string(&mut dump));
        let _ = std::fs::remove_file(&hdr);
        if code != 0 {
            return Err(match code {
                6 | 7 | 28 => "no connection".into(),
                63 => "file too large".into(),
                c => format!("curl exit {c}"),
            });
        }
        read.map_err(|_| "no headers".to_string())?;
        let h = crate::games::net::parse_head(&dump).ok_or_else(|| "bad headers".to_string())?;
        Ok(Hop { status: h.status, location: h.location })
    }
}

/// Downloads `m` into `model_dir()` (or returns the complete file already there). Called only after a user click.
pub fn download_model(m: ModelChoice, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Result<PathBuf, String> {
    download_model_to(&model_dir(), m, cancel, progress)
}

pub fn download_model_to(dir: &Path, m: ModelChoice, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Result<PathBuf, String> {
    download_with(dir, m, cancel, progress, &crate::control::volume::free_bytes, &curl_hop(m.bytes()))
}

fn remove_retrying(p: &Path) {
    // a killed child may hold the file a moment
    for _ in 0..10 {
        if std::fs::remove_file(p).is_ok() || !p.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The download with its seams: `free` answers the free bytes of a folder, `hop` makes one request. Every hop's URL
/// passes `host_allowed` first; the finished `.part` must have the exact size and the pinned sha256 before it is
/// renamed into place; on any failure the `.part` is deleted.
pub fn download_with(dir: &Path, m: ModelChoice, cancel: &AtomicBool, progress: &dyn Fn(u64), free: &dyn Fn(&Path) -> Option<u64>, hop: &HopFn) -> Result<PathBuf, String> {
    let dest = dir.join(m.file());
    if std::fs::metadata(&dest).is_ok_and(|f| f.is_file() && f.len() == m.bytes()) {
        return Ok(dest);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    if free(dir).is_some_and(|f| f < m.bytes() + m.bytes() / 10) {
        return Err("not enough free disk space".into()); // tr
    }
    let part = dir.join(format!("{}.part", m.file()));
    // curl truncates and follows links: never let it write through a planted link (same-user hardening)
    if is_link(dir) || dir.parent().is_some_and(is_link) || is_link(&part) {
        return Err("the model folder is a link; not downloading".into()); // tr
    }
    let r = fetch(m, &part, cancel, progress, hop).and_then(|()| {
        if !std::fs::metadata(&part).is_ok_and(|f| f.len() == m.bytes()) {
            return Err(CHECKSUM_MISMATCH.to_string());
        }
        let got = crate::update::verify::sha256_file(&part).map_err(|_| CHECKSUM_MISMATCH.to_string())?;
        if !crate::update::verify::hex_eq(&got, m.sha256()) {
            return Err(CHECKSUM_MISMATCH.to_string());
        }
        std::fs::rename(&part, &dest).map_err(|e| format!("cannot move model into place: {e}"))
    });
    match r {
        Ok(()) => Ok(dest),
        Err(e) => {
            remove_retrying(&part);
            Err(e)
        }
    }
}

fn fetch(m: ModelChoice, part: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64), hop: &HopFn) -> Result<(), String> {
    let mut url = m.url();
    for _ in 0..=MAX_HOPS {
        if !host_allowed(&url) {
            return Err("redirect to an unexpected host".into());
        }
        let _ = std::fs::remove_file(part);
        let h = hop(&url, part, cancel, progress)?;
        if cancel.load(Ordering::SeqCst) {
            return Err("download cancelled".into());
        }
        match h.status {
            200 => return Ok(()),
            301 | 302 | 303 | 307 | 308 => {
                let loc = h.location.filter(|l| !l.is_empty()).ok_or_else(|| "redirect without location".to_string())?;
                url = if loc.starts_with('/') && !loc.starts_with("//") {
                    let rest = &url[8..];
                    format!("{}{loc}", &url[..8 + rest.find(['/', '?', '#']).unwrap_or(rest.len())])
                } else {
                    loc
                };
            }
            s => return Err(format!("HTTP {s}")),
        }
    }
    Err("too many redirects".into())
}

/// Deletes the model file (a missing file is fine).
/// Also removes a leftover `.part` and a wrong-size partial file of that model (only ever on this user click).
pub fn delete_model(dir: &Path, m: ModelChoice) -> Result<(), String> {
    for f in [m.file().to_string(), format!("{}.part", m.file())] {
        match std::fs::remove_file(dir.join(f)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("cannot delete the model: {e}")),
            _ => {}
        }
    }
    Ok(())
}

/// A symlink or junction (Windows reparse point): `curl -o` would write through it.
fn is_link(p: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(p) else { return false };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    m.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    fn tmpd(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("c18a_sub_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn each_model_has_file_url_size_hash() {
        let want = [
            (ModelChoice::TinyEn, "ggml-tiny.en.bin", 77_704_715, "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f", true),
            (ModelChoice::BaseEn, "ggml-base.en.bin", 147_964_211, "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002", true),
            (ModelChoice::Base, "ggml-base.bin", 147_951_465, "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe", false),
            (ModelChoice::Small, "ggml-small.bin", 487_601_967, "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b", false),
            (ModelChoice::TurboQ5, "ggml-large-v3-turbo-q5_0.bin", 574_041_195, "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2", false),
        ];
        assert_eq!(ALL.len(), want.len());
        for (i, (m, f, b, h, en)) in want.into_iter().enumerate() {
            assert_eq!(ALL[i], m);
            assert_eq!((m.file(), m.bytes(), m.sha256(), m.english_only()), (f, b, h, en));
            assert!(h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()));
            assert_eq!(m.url(), format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{f}"));
            assert!(["Fast", "Balanced", "Accurate"].contains(&m.tier()));
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(json, format!("\"{}\"", m.name()));
            assert_eq!(serde_json::from_str::<ModelChoice>(&json).unwrap(), m);
        }
        assert_eq!(ModelChoice::default(), ModelChoice::TinyEn);
    }

    #[test]
    fn host_allow_list() {
        for ok in ["https://huggingface.co/x", "https://us.aws.cdn.hf.co/a?b", "https://cdn-lfs-us-1.hf.co/x", "https://cdn-lfs.hf.co/x", "https://huggingface.co:443/x"] {
            assert!(host_allowed(ok), "{ok}");
        }
        for bad in [
            "https://evil.com/x", "https://huggingface.co.evil.com/x", "http://huggingface.co/x", "https://user@huggingface.co/x",
            "https://cdn.hf.co.evil.com/x", "https://evilcdn.hf.co/x", "https://.cdn.hf.co/x", "https://huggingface.co:8443/x", "https://hf.co/x",
            "https://cdn-lfs.evil.hf.co/x", "https://cdn-lfsanything.hf.co/x", "https://evilhf.co/x", "https://cdn.hf.co.evil.com/x", "https://cdn-lfs-evil.com/x", "https://user@cdn.hf.co/x", "https://cdn.hf.co./x", "https://cdn-lfs.hf.co:444/x", "https://cdn-lfs-.hf.co/x", "https://cdn-lfs-a--b.hf.co/x", "https://cdn-lfs-A.hf.co/x", "HTTPS://huggingface.co/x", "https://huggingface.co\\@evil.com/",
        ] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }

    fn no_progress(_: u64) {}

    fn plenty(_: &Path) -> Option<u64> {
        Some(u64::MAX)
    }

    #[test]
    fn curl_hop_args_pin() {
        let a = curl_args("https://huggingface.co/m", 5, Path::new("h"), Path::new("p"));
        let a: Vec<&str> = a.iter().filter_map(|x| x.to_str()).collect();
        assert!(a.windows(2).any(|w| w == ["--proto", "=https"]) && a.windows(2).any(|w| w == ["--proto-redir", "=https"]), "{a:?}");
        assert!(a.windows(2).any(|w| w == ["--max-redirs", "0"]) && a.windows(2).any(|w| w == ["--max-filesize", "5"]), "{a:?}");
        assert!(a[0] == "-q" && !a.contains(&"-L"), "{a:?}");
        assert_eq!(a.last(), Some(&"https://huggingface.co/m"));
    }

    #[test]
    fn redirect_to_foreign_host_aborts() {
        let d = tmpd("foreign");
        let seen = std::cell::RefCell::new(Vec::new());
        let hop = |u: &str, part: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            seen.borrow_mut().push(u.to_string());
            std::fs::write(part, b"x").unwrap();
            Ok(Hop { status: 302, location: Some("https://evil.com/x".into()) })
        };
        let r = download_with(&d, ModelChoice::TinyEn, &AtomicBool::new(false), &no_progress, &plenty, &hop);
        assert!(r.is_err());
        assert_eq!(seen.borrow().len(), 1, "evil.com never requested");
        assert!(!d.join("ggml-tiny.en.bin.part").exists() && !d.join("ggml-tiny.en.bin").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn redirect_to_cdn_is_followed() {
        let d = tmpd("cdn");
        let seen = std::cell::RefCell::new(Vec::new());
        let hop = |u: &str, _: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            seen.borrow_mut().push(u.to_string());
            Ok(if u.contains("cdn") { Hop { status: 404, location: None } } else { Hop { status: 302, location: Some("https://us.aws.cdn.hf.co/x".into()) } })
        };
        let r = download_with(&d, ModelChoice::TinyEn, &AtomicBool::new(false), &no_progress, &plenty, &hop);
        assert_eq!(r, Err("HTTP 404".into()));
        assert_eq!(seen.borrow().as_slice(), ["https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en.bin", "https://us.aws.cdn.hf.co/x"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn checksum_mismatch_deletes_part() {
        let d = tmpd("sum");
        let m = ModelChoice::TinyEn;
        let hop = |_: &str, part: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            std::fs::File::create(part).and_then(|f| f.set_len(m.bytes())).unwrap();
            Ok(Hop { status: 200, location: None })
        };
        let r = download_with(&d, m, &AtomicBool::new(false), &no_progress, &plenty, &hop);
        assert_eq!(r, Err(CHECKSUM_MISMATCH.to_string()));
        assert!(!d.join("ggml-tiny.en.bin.part").exists() && !d.join("ggml-tiny.en.bin").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn size_mismatch_deletes_part() {
        let d = tmpd("size");
        let hop = |_: &str, part: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            std::fs::write(part, b"short").unwrap();
            Ok(Hop { status: 200, location: None })
        };
        let r = download_with(&d, ModelChoice::TinyEn, &AtomicBool::new(false), &no_progress, &plenty, &hop);
        assert!(r.is_err());
        assert!(!d.join("ggml-tiny.en.bin.part").exists() && !d.join("ggml-tiny.en.bin").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn low_disk_refuses_before_spawn() {
        let d = tmpd("disk");
        let m = ModelChoice::Small;
        let calls = std::cell::Cell::new(0);
        let hop = |_: &str, _: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            calls.set(calls.get() + 1);
            Ok(Hop { status: 404, location: None })
        };
        let low = move |_: &Path| Some(m.bytes() + m.bytes() / 10 - 1);
        assert!(download_with(&d, m, &AtomicBool::new(false), &no_progress, &low, &hop).is_err());
        assert_eq!(calls.get(), 0);
        let ok = move |_: &Path| Some(m.bytes() + m.bytes() / 10);
        let _ = download_with(&d, m, &AtomicBool::new(false), &no_progress, &ok, &hop);
        assert_eq!(calls.get(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn delete_model_removes_the_file() {
        let d = tmpd("del");
        std::fs::write(d.join("ggml-small.bin"), b"x").unwrap();
        assert_eq!(delete_model(&d, ModelChoice::Small), Ok(()));
        assert!(!d.join("ggml-small.bin").exists());
        assert_eq!(delete_model(&d, ModelChoice::Small), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn delete_model_also_removes_a_partial_download() {
        let d = tmpd("delpart");
        // wrong-size leftover of an old partial download, and the .part
        std::fs::write(d.join("ggml-small.bin"), b"half").unwrap();
        std::fs::write(d.join("ggml-small.bin.part"), b"x").unwrap();
        std::fs::write(d.join("ggml-base.bin.part"), b"other model").unwrap();
        assert_eq!(delete_model(&d, ModelChoice::Small), Ok(()));
        assert!(!d.join("ggml-small.bin").exists() && !d.join("ggml-small.bin.part").exists());
        assert!(d.join("ggml-base.bin.part").exists(), "another model is left alone");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_successful_download_replaces_a_wrong_size_leftover() {
        let d = tmpd("leftover");
        let m = ModelChoice::TinyEn;
        std::fs::write(d.join(m.file()), b"old partial").unwrap();
        // the sha cannot match a fake file: the leftover must survive a FAILED download untouched (only success replaces it)
        let hop = |_: &str, part: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            std::fs::File::create(part).and_then(|f| f.set_len(m.bytes())).unwrap();
            Ok(Hop { status: 200, location: None })
        };
        assert!(download_with(&d, m, &AtomicBool::new(false), &no_progress, &plenty, &hop).is_err());
        assert_eq!(std::fs::read(d.join(m.file())).unwrap(), b"old partial");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn a_linked_model_folder_is_refused_before_curl_runs() {
        let base = tmpd("junction");
        let (real, link) = (base.join("real"), base.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        let made = Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(&link).arg(&real).output().is_ok_and(|o| o.status.success());
        if !made {
            eprintln!("junction creation denied: test skipped");
            return;
        }
        let calls = std::cell::Cell::new(0);
        let hop = |_: &str, _: &Path, _: &AtomicBool, _: &dyn Fn(u64)| {
            calls.set(calls.get() + 1);
            Ok(Hop { status: 404, location: None })
        };
        let r = download_with(&link, ModelChoice::TinyEn, &AtomicBool::new(false), &no_progress, &plenty, &hop);
        assert!(r.is_err() && calls.get() == 0, "{r:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_hanging_whisper_probe_is_killed_after_the_timeout() {
        let t = std::time::Instant::now();
        assert_eq!(whisper_probe(sleeper(), Duration::from_millis(300)), Err(NO_WHISPER));
        assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    }

    #[test]
    fn en_model_forces_en_language() {
        assert_eq!(effective_language(ModelChoice::TinyEn, "vi"), "en");
        assert_eq!(effective_language(ModelChoice::BaseEn, "auto"), "en");
        assert_eq!(effective_language(ModelChoice::Small, "vi"), "vi");
    }

    #[test]
    fn auto_maps_to_lock() {
        assert_eq!(effective_language(ModelChoice::Base, "auto"), "lock");
        assert_eq!(effective_language(ModelChoice::TurboQ5, "auto"), "lock");
    }

    #[test]
    fn every_model_with_auto_passes_the_language_check() {
        for m in ALL {
            let l = effective_language(m, "auto");
            assert!(valid_language(l), "{m:?} -> {l}");
            assert!(transcribe_args(Path::new("in.mp4"), Path::new("m.bin"), l, false, Path::new("o.srt")).is_ok(), "{m:?}");
        }
        for l in ["en", "vi", "zh", "ja", "fr", "pt-BR"] {
            assert!(valid_language(l), "{l}");
        }
        for bad in ["lock;x", "", "LOCKX", "lock:x", "Lock", "lock ", "lock-", "lock,x", "lock'"] {
            assert!(!valid_language(bad), "{bad:?}");
        }
    }

    #[test]
    fn whisper_missing_reason() {
        // `cmd` exists everywhere on Windows and has no whisper filter
        assert_eq!(whisper_available("cmd"), Err(NO_WHISPER));
        assert_eq!(whisper_available("no-such-ffmpeg-xyz"), Err(NO_WHISPER));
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
    fn model_dir_follows_the_app_name() {
        let d = model_dir_from("linux", &env_of(&[("XDG_DATA_HOME", "/xdg")]), "recorder-gpui");
        assert_eq!(d, PathBuf::from("/xdg").join("recorder-gpui").join("models"));
        let d = model_dir_from("windows", &env_of(&[("APPDATA", r"C:\Users\x\AppData\Roaming")]), "recorder-gpui");
        assert_eq!(d, PathBuf::from(r"C:\Users\x\AppData\Roaming").join("recorder-gpui").join("models"));
    }

    #[test]
    fn model_dir_windows_uses_appdata() {
        let d = model_dir_from("windows", &env_of(&[("APPDATA", r"C:\Users\x\AppData\Roaming")]), "recorder-rs");
        assert_eq!(d, PathBuf::from(r"C:\Users\x\AppData\Roaming").join("recorder-rs").join("models"));
    }

    #[test]
    fn model_dir_macos_uses_application_support() {
        let d = model_dir_from("macos", &env_of(&[("HOME", "/Users/x")]), "recorder-rs");
        let want = PathBuf::from("/Users/x").join("Library").join("Application Support").join("recorder-rs").join("models");
        assert_eq!(d, want);
    }

    #[test]
    fn model_dir_linux_prefers_xdg_then_home() {
        let d = model_dir_from("linux", &env_of(&[("XDG_DATA_HOME", "/xdg"), ("HOME", "/h")]), "recorder-rs");
        assert_eq!(d, PathBuf::from("/xdg").join("recorder-rs").join("models"));
        let d = model_dir_from("linux", &env_of(&[("XDG_DATA_HOME", ""), ("HOME", "/h")]), "recorder-rs");
        assert_eq!(d, PathBuf::from("/h").join(".local").join("share").join("recorder-rs").join("models"));
    }

    #[test]
    fn model_dir_without_env_is_relative() {
        for os in ["windows", "macos", "linux"] {
            assert_eq!(model_dir_from(os, &env_of(&[]), "recorder-rs"), PathBuf::from("recorder-rs").join("models"), "{os}");
        }
    }

    #[test]
    fn existing_complete_model_is_returned_without_download() {
        let d = std::env::temp_dir().join(format!("editor_sub_unit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(std::fs::create_dir_all(&d).is_ok());
        let f = d.join(ModelChoice::TinyEn.file_name());
        let ok = std::fs::File::create(&f).and_then(|h| h.set_len(ModelChoice::TinyEn.bytes()));
        assert!(ok.is_ok());
        let got = download_model_to(&d, ModelChoice::TinyEn, &AtomicBool::new(true), &|_| {});
        assert_eq!(got, Ok(f));
        let _ = std::fs::remove_dir_all(&d);
    }
}
