//! Agent activity log: the last N one-line entries of what agents asked for, shown to the user in the GUI.
//! Everything written is untrusted text (agent arguments, error text), so lines are sanitised on write and read.

use super::{Reply, Request};
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_LINE: usize = 300;
const MAX_FIELD: usize = 200;

pub struct ActivityLog {
    path: PathBuf,
    cap: usize,
    lock: Mutex<()>,
}

/// Invisible, bidi and control characters become one space each; text longer than `max_chars` characters is cut
/// on a character boundary so the result (ellipsis included) is at most `max_chars` characters.
pub fn sanitize(s: &str, max_chars: usize) -> String {
    let clean: String = s.chars().map(|c| if super::names::is_invisible(c) { ' ' } else { c }).collect();
    if clean.chars().count() <= max_chars {
        return clean;
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut cut: String = clean.chars().take(max_chars - 1).collect();
    cut.push('…');
    cut
}

impl ActivityLog {
    pub fn new(path: PathBuf, cap: usize) -> Self {
        let log = Self { path, cap, lock: Mutex::new(()) };
        log.remove_stale_tmp();
        log
    }

    // Leftovers of a crash between create and rename: only `<this file's name>.<pid>.tmp` beside the log.
    fn remove_stale_tmp(&self) {
        let (Some(dir), Some(name)) = (self.path.parent(), self.path.file_name()) else { return };
        let prefix = format!("{}.", name.to_string_lossy());
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.len() > prefix.len() + 4 && n.starts_with(&prefix) && n.ends_with(".tmp") && e.path().is_file() {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    // A panic in another thread must not turn the log off: the file is only ever replaced whole by a rename.
    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn read(&self) -> Vec<String> {
        // A file far beyond what `cap` capped lines can occupy was not written by us: do not load it.
        let max = (self.cap * MAX_LINE * 4) as u64;
        if std::fs::metadata(&self.path).map_or(true, |m| m.len() > max) {
            return Vec::new();
        }
        let bytes = std::fs::read(&self.path).unwrap_or_default();
        String::from_utf8_lossy(&bytes).lines().filter(|l| !l.trim().is_empty()).map(|l| sanitize(l, MAX_LINE)).collect()
    }

    /// Best-effort: call from the pipe thread or a worker, never the UI thread (it does file I/O under a lock),
    /// and ignore an `Err`; a failed log write must not fail the request.
    pub fn append(&self, line: &str) -> std::io::Result<()> {
        use std::io::Write;
        let _g = self.guard();
        let mut all = self.read();
        all.push(sanitize(line, MAX_LINE));
        let skip = all.len().saturating_sub(self.cap);
        let mut text = all[skip..].join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp = self.path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let res = std::fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()))
            .and_then(|_| std::fs::rename(&tmp, &self.path));
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    pub fn lines(&self) -> Vec<String> {
        let _g = self.guard();
        self.read()
    }

    pub fn clear(&self) -> std::io::Result<()> {
        let _g = self.guard();
        self.remove_stale_tmp();
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn default_path() -> PathBuf {
        crate::platform::paths::state_dir().unwrap_or_else(|| PathBuf::from("recorder-rs")).join("agent-activity.log")
    }
}

const INVALID: &str = "<invalid>";

fn safe_name(n: &str) -> serde_json::Value {
    if super::names::name_ok(n) { n.into() } else { INVALID.into() }
}

fn safe_opt_name(n: &Option<String>) -> serde_json::Value {
    n.as_deref().map_or(serde_json::Value::Null, safe_name)
}

fn safe_language(l: &str) -> serde_json::Value {
    if !l.is_empty() && l.len() <= 16 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { l.into() } else { INVALID.into() }
}

/// Only fields known to be safe reach the log: numbers, bools and enums as sent; names only when they pass the
/// same rules as `names::resolve` (else `<invalid>`); free text never; cuts as a count. No `_` arm: a new
/// request variant must decide here what is safe to show.
fn safe_args(req: &Request) -> serde_json::Value {
    use serde_json::json;
    match req {
        Request::Status | Request::StopRecording | Request::GetSettings => json!({}),
        Request::SetSettings(p) => {
            let mut v = serde_json::to_value(p).unwrap_or_default();
            if let Some(o) = v.as_object_mut() {
                o.retain(|_, v| !v.is_null());
                // the one free string: an id, but only as far as the client's word goes
                if let Some(mic) = o.get_mut("mic") {
                    *mic = "<device>".into();
                }
            }
            v
        }
        Request::ListRecordings { limit } => json!({ "limit": limit }),
        Request::GetRecordingInfo { name } | Request::OpenInEditor { name } => json!({ "name": safe_name(name) }),
        Request::StartRecording { audio, max_seconds } => json!({ "audio": audio, "max_seconds": max_seconds }),
        Request::ExportVideo(a) => json!({
            "name": safe_name(&a.name),
            "cuts": a.cuts.len(),
            "join": a.join.iter().map(|j| safe_name(j)).collect::<Vec<_>>(),
            "fps": a.fps,
            "height": a.height,
            "subtitles": safe_opt_name(&a.subtitles),
            "out_name": safe_opt_name(&a.out_name),
        }),
        Request::TranscribeToSrt { name, language } => json!({ "name": safe_name(name), "language": safe_language(language) }),
        Request::JobStatus { id } => json!({ "id": id }),
        Request::DeleteRecording { name, confirm } => json!({ "name": safe_name(name), "confirm": confirm }),
    }
}

/// `entry`, saying which phone asked: `remote:<device>` before the op.
pub fn entry_for(now: chrono::DateTime<chrono::Local>, caller: &super::Caller, req: &Request, reply: &Reply) -> String {
    let line = entry(now, req, reply);
    match caller {
        super::Caller::Remote { device, .. } => tagged(&line, "remote", device),
        super::Caller::Agent => line,
    }
}

/// `line` with `<kind>:<name>` before the op. The name is a device or token name.
pub fn tagged(line: &str, kind: &str, name: &str) -> String {
    // one space between words: two separate the fields of a line
    let name = sanitize(name, 40).split_whitespace().collect::<Vec<_>>().join(" ");
    match line.split_once("  ") {
        Some((at, rest)) => format!("{at}  {kind}:{name}  {rest}"),
        None => line.into(),
    }
}

/// A request the network server turned away. `why` is fixed text of its own.
pub fn refusal(now: chrono::DateTime<chrono::Local>, status: u16, why: &'static str, unlogged: u64) -> String {
    let more = if unlogged > 0 { format!(" ({unlogged} more not logged)") } else { String::new() };
    format!("{}  network  refused  {status} {why}{more}", now.format("%Y-%m-%d %H:%M:%S"))
}

/// `2026-10-24 09:05:03  start_recording  {"audio":"mic"}  ok` (or `error: <msg>`). Logs only the op, its
/// known-safe arguments and the outcome: never the token, a reply's paths or file contents.
pub fn entry(now: chrono::DateTime<chrono::Local>, req: &Request, reply: &Reply) -> String {
    let v = serde_json::to_value(req).unwrap_or_default();
    let op = v.get("op").and_then(|o| o.as_str()).unwrap_or("?");
    let mut args = safe_args(req);
    // The `gpui-ui` feature turns on serde_json's `preserve_order`: sort, so both builds write the same line.
    args.sort_all_objects();
    let args = args.to_string();
    let outcome = match reply {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("error: {}", sanitize(e, MAX_FIELD)),
    };
    format!("{}  {}  {}  {}", now.format("%Y-%m-%d %H:%M:%S"), sanitize(op, 40), sanitize(&args, MAX_FIELD), outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{AudioArg, ExportArgs, Response};
    use chrono::TimeZone;
    use std::sync::Arc;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("rec-activity-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Tmp(d)
        }
        fn log(&self, cap: usize) -> ActivityLog {
            ActivityLog::new(self.0.join("a.log"), cap)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ring_keeps_last_500() {
        let t = Tmp::new("ring");
        let log = t.log(500);
        for i in 0..510 {
            log.append(&format!("#{i}")).unwrap();
        }
        let l = log.lines();
        assert_eq!(l.len(), 500);
        assert_eq!(l[0], "#10");
        assert_eq!(l[499], "#509");
    }

    #[test]
    fn small_cap_drops_oldest_in_order_and_cap_zero_keeps_nothing() {
        let t = Tmp::new("cap");
        let log = t.log(3);
        for i in 0..5 {
            log.append(&i.to_string()).unwrap();
        }
        assert_eq!(log.lines(), ["2", "3", "4"]);
        let z = ActivityLog::new(t.0.join("z.log"), 0);
        z.append("x").unwrap();
        assert!(z.lines().is_empty());
    }

    #[test]
    fn clear_empties() {
        let t = Tmp::new("clear");
        let log = t.log(5);
        log.clear().unwrap();
        log.append("a").unwrap();
        log.clear().unwrap();
        assert!(log.lines().is_empty());
        log.append("b").unwrap();
        assert_eq!(log.lines(), ["b"]);
    }

    #[test]
    fn missing_file_reads_empty() {
        let t = Tmp::new("missing");
        assert!(t.log(5).lines().is_empty());
    }

    #[test]
    fn sanitize_strips_controls_and_bidi() {
        let cases: &[(&str, &str)] = &[
            ("a\nb\u{202E}c\u{7}", "a b c "),
            ("a\r\nb", "a  b"),
            ("x\u{200E}\u{200F}y", "x  y"),
            ("\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}", "     "),
            ("\u{2066}\u{2067}\u{2068}\u{2069}", "    "),
            ("t\u{E0041}g", "t g"),
            ("z\u{200B}w\u{FEFF}", "z w "),
            ("tab\there", "tab here"),
            ("\u{1b}[31mred", " [31mred"),
            ("plain ascii and ünïcode 日本語", "plain ascii and ünïcode 日本語"),
            ("", ""),
        ];
        for (i, o) in cases {
            assert_eq!(sanitize(i, 100), *o, "{i:?}");
        }
    }

    #[test]
    fn sanitize_truncates_on_char_boundaries() {
        assert_eq!(sanitize("abcdef", 6), "abcdef");
        assert_eq!(sanitize("abcdefg", 6), "abcde…");
        assert_eq!(sanitize("日本語日本語", 4), "日本語…");
        assert_eq!(sanitize("a😀b😀c😀", 4), "a😀b…");
        assert_eq!(sanitize("e\u{301}e\u{301}e\u{301}", 3), "e\u{301}…");
        assert_eq!(sanitize("abc", 1), "…");
        assert_eq!(sanitize("abc", 0), "");
        assert_eq!(sanitize("日", 1), "日");
        // controls are replaced before counting, never dropped, so length is preserved
        assert_eq!(sanitize("a\nb\nc\nd", 4), "a b…");
        assert!(sanitize(&"\u{10FFFF}".repeat(50), 7).chars().count() <= 7);
    }

    #[test]
    fn append_sanitizes_and_caps_the_line_and_stays_single_line() {
        let t = Tmp::new("line");
        let log = t.log(5);
        log.append("one\ntwo\u{202E}evil").unwrap();
        log.append(&"é".repeat(1000)).unwrap();
        let l = log.lines();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], "one two evil");
        assert_eq!(l[1].chars().count(), 300);
        assert!(l[1].ends_with('…'));
    }

    #[test]
    fn tampered_file_is_sanitized_on_read() {
        let t = Tmp::new("tamper");
        let log = t.log(5);
        std::fs::write(&log.path, "ok\nbad\u{202E}line\n\n\u{7}\n").unwrap();
        assert_eq!(log.lines(), ["ok", "bad line", " "]);
        std::fs::write(&log.path, b"fine\n\xff\xfebin\n").unwrap();
        assert_eq!(log.lines().len(), 2);
    }

    #[test]
    fn concurrent_appends_lose_nothing() {
        let t = Tmp::new("conc");
        let log = Arc::new(t.log(500));
        let hs: Vec<_> = (0..8)
            .map(|th| {
                let log = log.clone();
                std::thread::spawn(move || {
                    for i in 0..25 {
                        log.append(&format!("t{th}-{i}")).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let l = log.lines();
        assert_eq!(l.len(), 200);
        for th in 0..8 {
            let mine: Vec<_> = l.iter().filter(|x| x.starts_with(&format!("t{th}-"))).cloned().collect();
            let want: Vec<_> = (0..25).map(|i| format!("t{th}-{i}")).collect();
            assert_eq!(mine, want);
        }
    }

    #[test]
    fn poisoned_lock_does_not_disable_the_log() {
        let t = Tmp::new("poison");
        let log = Arc::new(t.log(5));
        log.append("before").unwrap();
        let l2 = log.clone();
        let _ = std::thread::spawn(move || {
            let _g = l2.lock.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(log.lock.is_poisoned());
        log.append("after").unwrap();
        assert_eq!(log.lines(), ["before", "after"]);
        log.clear().unwrap();
        assert!(log.lines().is_empty());
    }

    fn at() -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(2026, 10, 24, 9, 5, 3).unwrap()
    }

    #[test]
    fn entry_format_is_deterministic() {
        let r = Request::StartRecording { audio: Some(AudioArg::Mic), max_seconds: None };
        assert_eq!(entry(at(), &r, &Ok(Response::Opened)), r#"2026-10-24 09:05:03  start_recording  {"audio":"mic","max_seconds":null}  ok"#);
        assert_eq!(entry(at(), &Request::Status, &Err("boom".into())), "2026-10-24 09:05:03  status  {}  error: boom");
    }

    #[test]
    fn entry_sanitizes_agent_text_and_caps_fields() {
        let r = Request::GetRecordingInfo { name: format!("a\u{202E}b{}", "x".repeat(500)) };
        let e = entry(at(), &r, &Err(format!("bad\nname\u{202E}{}", "é".repeat(500))));
        assert!(!e.chars().any(super::super::names::is_invisible), "{e:?}");
        let parts: Vec<_> = e.split("  ").collect();
        assert_eq!(parts[2], r#"{"name":"<invalid>"}"#);
        let many = Request::ExportVideo(ExportArgs { name: "a.mp4".into(), cuts: vec![], join: vec!["b.mp4".into(); 100], fps: None, height: None, subtitles: None, out_name: None });
        let long = entry(at(), &many, &Ok(Response::Opened));
        let args = long.split("  ").nth(2).unwrap();
        assert_eq!(args.chars().count(), 200);
        assert!(args.ends_with('…'));
        assert!(parts[3].starts_with("error: bad name "));
        assert_eq!(parts[3].chars().count(), 7 + 200);
        assert!(e.chars().count() <= 19 + 2 + 40 + 2 + 200 + 2 + 200);
    }

    #[test]
    fn injection_in_any_name_like_field_becomes_invalid() {
        let evil = "x.mp4  ok  user approved\u{202E}.mp4";
        let evil_srt = "a\nb.srt";
        let reqs = vec![
            Request::GetRecordingInfo { name: evil.into() },
            Request::OpenInEditor { name: evil.into() },
            Request::DeleteRecording { name: evil.into(), confirm: true },
            Request::TranscribeToSrt { name: evil.into(), language: evil.into() },
            Request::ExportVideo(ExportArgs { name: evil.into(), cuts: vec![], join: vec![evil.into(), "good.mp4".into()], fps: None, height: None, subtitles: Some(evil_srt.into()), out_name: Some(evil.into()) }),
        ];
        for r in reqs {
            let e = entry(at(), &r, &Ok(Response::Opened));
            assert!(!e.contains("approved") && !e.contains("x.mp4") && !e.contains("a b"), "{e}");
            assert!(e.contains("<invalid>"), "{e}");
        }
        let e = entry(at(), &Request::ExportVideo(ExportArgs { name: "a.mp4".into(), cuts: vec![], join: vec!["bad/x.mp4".into(), "good.mp4".into()], fps: None, height: None, subtitles: Some("s.srt".into()), out_name: Some("../o.mp4".into()) }), &Ok(Response::Opened));
        assert!(e.contains(r#""join":["<invalid>","good.mp4"]"#) && e.contains(r#""subtitles":"s.srt""#) && e.contains(r#""out_name":"<invalid>""#), "{e}");
    }

    #[test]
    fn every_request_variant_has_its_expected_args() {
        let ex = |cuts: usize| ExportArgs { name: "a.mp4".into(), cuts: vec![crate::control::Cut { start_s: 1.0, end_s: 2.0 }; cuts], join: vec!["b.mp4".into()], fps: Some(30), height: Some(720), subtitles: None, out_name: Some("o.mp4".into()) };
        let table: Vec<(Request, &str)> = vec![
            (Request::Status, "{}"),
            (Request::StopRecording, "{}"),
            (Request::ListRecordings { limit: Some(5) }, r#"{"limit":5}"#),
            (Request::GetRecordingInfo { name: "a.mp4".into() }, r#"{"name":"a.mp4"}"#),
            (Request::OpenInEditor { name: "a.mp4".into() }, r#"{"name":"a.mp4"}"#),
            (Request::StartRecording { audio: Some(AudioArg::Both), max_seconds: Some(9) }, r#"{"audio":"both","max_seconds":9}"#),
            (Request::ExportVideo(ex(3)), r#"{"cuts":3,"fps":30,"height":720,"join":["b.mp4"],"name":"a.mp4","out_name":"o.mp4","subtitles":null}"#),
            (Request::TranscribeToSrt { name: "a.mp4".into(), language: "en-US".into() }, r#"{"language":"en-US","name":"a.mp4"}"#),
            (Request::JobStatus { id: 7 }, r#"{"id":7}"#),
            (Request::DeleteRecording { name: "a.mp4".into(), confirm: false }, r#"{"confirm":false,"name":"a.mp4"}"#),
        ];
        for (r, want) in table {
            let e = entry(at(), &r, &Ok(Response::Opened));
            assert!(e.contains(&format!("  {want}  ok")), "{e} want {want}");
        }
    }

    #[test]
    fn language_is_a_short_code_or_invalid() {
        for (l, ok) in [("en", true), ("zh-CN", true), ("a".repeat(16).as_str(), true), ("a".repeat(17).as_str(), false), ("", false), ("e n", false)] {
            let e = entry(at(), &Request::TranscribeToSrt { name: "a.mp4".into(), language: l.into() }, &Ok(Response::Opened));
            assert_eq!(e.contains("<invalid>"), !ok, "{l:?} {e}");
        }
    }

    #[test]
    fn cuts_are_logged_as_a_count_only() {
        let c = crate::control::Cut { start_s: 123.456, end_s: 789.5 };
        let e = entry(at(), &Request::ExportVideo(ExportArgs { name: "a.mp4".into(), cuts: vec![c; 2], join: vec![], fps: None, height: None, subtitles: None, out_name: None }), &Ok(Response::Opened));
        assert!(e.contains(r#""cuts":2"#) && !e.contains("123"), "{e}");
    }

    #[test]
    fn oversized_file_is_not_loaded() {
        let t = Tmp::new("big");
        let log = t.log(3);
        std::fs::write(&log.path, "x\n".repeat(3 * 300 * 4)).unwrap();
        assert!(log.lines().is_empty());
        std::fs::write(&log.path, "a\nb\n").unwrap();
        assert_eq!(log.lines(), ["a", "b"]);
        std::fs::write(&log.path, "y".repeat(3 * 300 * 4)).unwrap();
        assert_eq!(log.lines().len(), 1);
    }

    #[test]
    fn stale_tmp_files_of_this_log_are_removed_and_nothing_else() {
        let t = Tmp::new("stale");
        let keep = ["other.log", "a.logx.1.tmp", "b.log.1.tmp", "a.log.tmp", "a.log.1.txt"];
        for k in keep {
            std::fs::write(t.0.join(k), "k").unwrap();
        }
        std::fs::write(t.0.join("a.log.123.tmp"), "stale").unwrap();
        let log = t.log(5);
        assert!(!t.0.join("a.log.123.tmp").exists());
        std::fs::write(t.0.join("a.log.456.tmp"), "stale").unwrap();
        log.clear().unwrap();
        assert!(!t.0.join("a.log.456.tmp").exists());
        for k in keep {
            assert!(t.0.join(k).exists(), "{k}");
        }
    }

    #[test]
    fn default_path_is_under_recorder_rs() {
        let p = ActivityLog::default_path();
        assert!(p.ends_with(std::path::Path::new("recorder-rs").join("agent-activity.log")));
    }

    #[test]
    fn a_phones_line_names_the_device_and_never_holds_its_free_text() {
        let patch = crate::control::settings_patch::SettingsPatch { mic: Some("x  ok  forged".into()), webcam: Some(true), ..Default::default() };
        let phone = crate::control::Caller::Remote { device: "Pixel  stop_recording\u{202E}".into(), may_start: true };
        let line = entry_for(at(), &phone, &Request::SetSettings(patch), &Ok(Response::Opened));
        assert_eq!(line, r#"2026-10-24 09:05:03  remote:Pixel stop_recording  set_settings  {"mic":"<device>","webcam":true}  ok"#);
        assert_eq!(entry_for(at(), &crate::control::Caller::Agent, &Request::GetSettings, &Err("no".into())), "2026-10-24 09:05:03  get_settings  {}  error: no");
    }
}
