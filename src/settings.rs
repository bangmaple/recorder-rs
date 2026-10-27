use crate::meeting::MeetingApp;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Ffmpeg,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioSource {
    None,
    System,
    Mic,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Hevc,
    H264,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Small,
    Balanced,
    High,
}

/// What happens when a recording has finished successfully.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterRecord {
    Editor,
    Play,
    Nothing,
}

// `default`: a settings file from an older version (missing keys) keeps every key it has; unknown keys are ignored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub engine: Engine,
    pub audio: AudioSource,
    pub codec: Codec,
    pub quality: Quality,
    pub fps: u32,
    pub output_dir: PathBuf,
    pub after_record: AfterRecord,
    /// The same choice for a recording an agent started; an unknown value reads as Nothing.
    #[serde(deserialize_with = "lenient_after")]
    pub after_record_agent: AfterRecord,
    /// Write `<recording>.srt` in the background after each recording (local whisper model, never downloaded here).
    pub auto_transcript: bool,
    pub meeting_detect: bool,
    #[serde(deserialize_with = "lenient_apps")]
    pub meeting_auto: Vec<MeetingApp>,
    pub meeting_app_audio_only: bool,
    #[serde(deserialize_with = "lenient_apps")]
    pub meeting_never: Vec<MeetingApp>,
    pub meeting_notice_seen: bool,
    /// Opt-in to look games up online (Steam art). Unknown value reads as Ask.
    #[serde(deserialize_with = "lenient_choice")]
    pub game_db_sync_choice: GameDbChoice,
    pub game_db_last_synced: Option<i64>,
    pub game_db_hint_dismissed_until: Option<i64>,
    pub mcp_enabled: bool,
    pub mcp_can_stop_user_recordings: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub auto_check_updates: bool,
    /// Unix seconds of the last update check; `load` clamps it to at most now.
    #[serde(deserialize_with = "lenient_secs")]
    pub last_update_check: i64,
    /// Unix seconds before which no update check runs (rate limit); `load` clamps it to at most now + 24 h.
    #[serde(deserialize_with = "lenient_secs")]
    pub update_backoff_until: i64,
    /// The release version the user answered Later to; `load` empties anything that is not a short version string.
    #[serde(deserialize_with = "lenient_version")]
    pub update_dismissed_version: String,
    /// UI language; `system` follows the Windows display language. Unknown values read as `system`.
    #[serde(deserialize_with = "lenient_language")]
    pub language: LanguagePref,
    /// Set on the per-recording clone only, never saved.
    #[serde(skip)]
    pub loopback_pid: Option<u32>,
    /// Set on the per-recording clone only, never saved: capture one game window instead of the desktop.
    #[serde(skip)]
    pub game: Option<GameCapture>,
}

/// What a game recording captures. `window`: use gfxcapture by `hwnd` (else the monitor `monitor_idx` via ddagrab).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameCapture {
    pub hwnd: isize,
    pub window: bool,
    pub monitor_idx: u32,
    pub out_size: Option<(u32, u32)>,
}

/// An app name from a newer version must not reset the whole file: keep the entries that parse.
fn lenient_apps<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<MeetingApp>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(raw.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

const MAX_BACKOFF_SECS: i64 = 24 * 3600;
const MAX_VERSION_LEN: usize = 32;

/// A wrong-typed update key must not reset the whole file: it falls back to its default.
fn lenient_true<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_bool().unwrap_or(true))
}

fn lenient_secs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_i64().unwrap_or(0))
}

fn lenient_version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_str().unwrap_or_default().to_string())
}

impl Settings {
    /// The update keys come from a file anyone can edit: never trust them as written.
    fn clamp_update_keys(mut self, now: i64) -> Settings {
        self.last_update_check = self.last_update_check.clamp(0, now.max(0));
        self.update_backoff_until = self.update_backoff_until.clamp(0, now.max(0).saturating_add(MAX_BACKOFF_SECS));
        let v = &self.update_dismissed_version;
        if v.len() > MAX_VERSION_LEN || !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')) {
            self.update_dismissed_version.clear();
        }
        self
    }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GameDbChoice {
    #[default]
    Ask,
    Yes,
    Never,
}

/// The UI language setting (`settings.json` key `language`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanguagePref {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "vi")]
    Vi,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "ja")]
    Ja,
}

fn lenient_language<'de, D: serde::Deserializer<'de>>(d: D) -> Result<LanguagePref, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

fn lenient_choice<'de, D: serde::Deserializer<'de>>(d: D) -> Result<GameDbChoice, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

fn lenient_after<'de, D: serde::Deserializer<'de>>(d: D) -> Result<AfterRecord, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or(AfterRecord::Nothing))
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            engine: Engine::Ffmpeg,
            audio: AudioSource::System,
            codec: Codec::Hevc,
            quality: Quality::Balanced,
            fps: 60,
            output_dir: std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Videos"),
            after_record: AfterRecord::Editor,
            after_record_agent: AfterRecord::Nothing,
            auto_transcript: true,
            meeting_detect: false,
            meeting_auto: Vec::new(),
            meeting_app_audio_only: true,
            meeting_never: Vec::new(),
            meeting_notice_seen: false,
            game_db_sync_choice: GameDbChoice::Ask,
            game_db_last_synced: None,
            game_db_hint_dismissed_until: None,
            mcp_enabled: false,
            mcp_can_stop_user_recordings: false,
            auto_check_updates: true,
            last_update_check: 0,
            update_backoff_until: 0,
            update_dismissed_version: String::new(),
            language: LanguagePref::System,
            loopback_pid: None,
            game: None,
        }
    }
}

impl Settings {
    /// Any read or parse failure yields defaults so the app always starts.
    pub fn load(path: &Path) -> Settings {
        Settings::load_with_report(path).0
    }

    /// Read-only `load` for other processes: an unreadable file yields defaults and is left where it is (no `.bad` move).
    /// Only the `recorder-mcp` binary uses it, so the GUI build does not carry it.
    #[cfg(feature = "mcp")]
    pub fn peek(path: &Path) -> Settings {
        use std::io::Read;
        let mut t = String::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(1 << 20).read_to_string(&mut t))
            .ok()
            .and_then(|_| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| serde_json::from_value::<Settings>(migrate(v)).ok())
            .map_or_else(Settings::default, |s| s.clamp_update_keys(unix_now()))
    }

    /// Like `load`, plus a status message when an existing file could not be used. The unreadable file is moved
    /// to `settings.json.bad` (`.bad.1`, `.bad.2`, ... if one exists: earlier backups are never overwritten, the
    /// last slot is reused when all are taken) so the next save does not destroy it. A missing file is normal: no message.
    pub fn load_with_report(path: &Path) -> (Settings, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Settings::default(), None),
            Err(_) => return (Settings::default(), Some(unreadable_message(back_up(path)))),
        };
        match serde_json::from_str::<serde_json::Value>(&text).map(migrate).and_then(serde_json::from_value::<Settings>) {
            Ok(s) => (s.clamp_update_keys(unix_now()), None),
            Err(_) => (Settings::default(), Some(unreadable_message(back_up(path)))),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, json.as_bytes())
    }

    /// Saves only when `self` differs from `last` (what is on disk, as far as this process knows); on success
    /// `last` becomes `self`. Ok(true) when a file was written. A failed save leaves `last` alone, so it is retried.
    pub fn save_if_changed(&self, path: &Path, last: &mut Settings) -> Result<bool, String> {
        if self == last {
            return Ok(false);
        }
        self.save(path)?;
        *last = self.clone();
        Ok(true)
    }

    pub fn default_path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("recorder-rs")
            .join("settings.json")
    }
}

/// Older files have `auto_play: bool` instead of `after_record`: true -> editor (the new default), false -> nothing.
fn migrate(mut v: serde_json::Value) -> serde_json::Value {
    if let Some(o) = v.as_object_mut() {
        let old = o.remove("auto_play");
        if !o.contains_key("after_record") {
            if let Some(b) = old.and_then(|b| b.as_bool()) {
                o.insert("after_record".into(), if b { "editor" } else { "nothing" }.into());
            }
        }
    }
    v
}

/// Error texts are fixed wording plus the io error kind: they reach the UI and must not carry absolute paths.
/// Creates the parent folder, writes beside the target (name unique per process, so two instances cannot clobber each
/// other's temp file), flushes it to disk, then renames over the target: a crash mid-write leaves the old file intact.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create the settings folder: {}", e.kind()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let res = write_synced(&tmp, bytes)
        .map_err(|e| format!("cannot write the file: {}", e.kind()))
        .and_then(|_| std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace the file: {}", e.kind())));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp); // no partial or orphaned temp file after a failure
    }
    res
}

const BACKUP_SLOTS: u32 = 5;

/// Moves `path` to the first free `<path>.bad`, `.bad.1`, ...; Ok(file name of the backup).
pub(crate) fn back_up(path: &Path) -> Result<String, String> {
    let name = |n: u32| {
        let mut s = path.as_os_str().to_owned();
        s.push(if n == 0 { ".bad".to_string() } else { format!(".bad.{n}") });
        PathBuf::from(s)
    };
    let slot = (0..BACKUP_SLOTS).find(|n| !name(*n).exists()).unwrap_or(BACKUP_SLOTS - 1);
    let to = name(slot);
    std::fs::rename(path, &to).map_err(|e| e.kind().to_string())?;
    Ok(to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

fn unreadable_message(backup: Result<String, String>) -> String {
    match backup {
        Ok(name) => format!("Settings file was unreadable — defaults loaded (backup: {name})"),
        Err(e) => format!("Settings file was unreadable — defaults loaded (could not back it up: {e})"),
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

pub fn file_name(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t)
        .format("rec_%Y-%m-%d_%H-%M-%S.mp4")
        .to_string()
}

pub fn ensure_output_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create output folder {}: {e}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn language_round_trip() {
        for (l, j) in [(LanguagePref::System, "system"), (LanguagePref::En, "en"), (LanguagePref::Vi, "vi"), (LanguagePref::Fr, "fr"), (LanguagePref::ZhCn, "zh-CN"), (LanguagePref::Ja, "ja")] {
            let s = Settings { language: l, ..Settings::default() };
            let text = serde_json::to_string(&s).unwrap();
            assert!(text.contains(&format!("\"language\":\"{j}\"")), "{text}");
            assert_eq!(serde_json::from_str::<Settings>(&text).unwrap().language, l);
        }
    }

    #[test]
    fn unknown_language_reads_system() {
        for j in [r#"{"language":"de"}"#, r#"{"language":5}"#, r#"{"language":null}"#, "{}"] {
            assert_eq!(serde_json::from_str::<Settings>(j).unwrap().language, LanguagePref::System, "{j}");
        }
        assert_eq!(serde_json::from_str::<Settings>(r#"{"language":"de","fps":30}"#).unwrap().fps, 30);
    }

    #[test]
    fn settings_round_trip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested").join("settings.json");
        let s = Settings {
            engine: Engine::Native,
            audio: AudioSource::Both,
            codec: Codec::H264,
            quality: Quality::High,
            fps: 30,
            output_dir: PathBuf::from("D:\\Clips"),
            after_record: AfterRecord::Play,
            after_record_agent: AfterRecord::Editor,
            auto_transcript: false,
            meeting_detect: true,
            meeting_auto: vec![MeetingApp::Zoom],
            meeting_app_audio_only: false,
            meeting_never: vec![MeetingApp::Meet, MeetingApp::Teams],
            meeting_notice_seen: true,
            game_db_sync_choice: GameDbChoice::Yes,
            game_db_last_synced: Some(1_700_000_000),
            game_db_hint_dismissed_until: Some(1_700_600_000),
            mcp_enabled: true,
            mcp_can_stop_user_recordings: true,
            auto_check_updates: false,
            last_update_check: 1_700_000_000,
            update_backoff_until: 1_700_003_600,
            update_dismissed_version: "1.2.3".into(),
            language: LanguagePref::Fr,
            loopback_pid: None,
            game: None,
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_db_keys_default_and_old_files_load() {
        let d = Settings::default();
        assert_eq!((d.game_db_sync_choice, d.game_db_last_synced, d.game_db_hint_dismissed_until), (GameDbChoice::Ask, None, None));
        let dir = temp_dir("gamedb-keys");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        let s = Settings::load(&path);
        assert_eq!((s.fps, s.game_db_sync_choice, s.game_db_last_synced), (30, GameDbChoice::Ask, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_db_choice_lenient() {
        let dir = temp_dir("gamedb-choice");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        for (raw, want) in [("\"yes\"", GameDbChoice::Yes), ("\"never\"", GameDbChoice::Never), ("\"bogus\"", GameDbChoice::Ask), ("7", GameDbChoice::Ask)] {
            std::fs::write(&path, format!(r#"{{"fps":30,"game_db_sync_choice":{raw}}}"#)).unwrap();
            let s = Settings::load(&path);
            assert_eq!((s.game_db_sync_choice, s.fps), (want, 30), "{raw}");
            assert!(!dir.join("settings.json.bad").exists(), "{raw}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_db_keys_round_trip() {
        let dir = temp_dir("gamedb-rt");
        let path = dir.join("settings.json");
        let s = Settings {
            game_db_sync_choice: GameDbChoice::Never,
            game_db_last_synced: Some(5),
            game_db_hint_dismissed_until: Some(9),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn meeting_keys_default_and_old_files_load() {
        let d = Settings::default();
        assert_eq!((d.meeting_detect, d.meeting_app_audio_only, d.meeting_notice_seen), (false, true, false));
        assert!(d.meeting_auto.is_empty() && d.meeting_never.is_empty());
        let dir = temp_dir("meeting-keys");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        let s = Settings::load(&path);
        assert_eq!((s.fps, s.meeting_detect, s.meeting_app_audio_only, s.meeting_auto, s.meeting_never), (30, false, true, vec![], vec![]));
        std::fs::write(&path, r#"{"fps":30,"meeting_auto":["zoom","bogus"],"meeting_never":["nope","teams"]}"#).unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!((s.meeting_auto, s.meeting_never, s.fps, msg), (vec![MeetingApp::Zoom], vec![MeetingApp::Teams], 30, None));
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn after_record_agent_defaults_to_nothing_round_trips_and_tolerates_junk() {
        assert_eq!(Settings::default().after_record_agent, AfterRecord::Nothing);
        let dir = temp_dir("after-agent");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"fps":30,"after_record":"play"}"#).unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!((s.after_record_agent, s.after_record, s.fps, msg), (AfterRecord::Nothing, AfterRecord::Play, 30, None));
        for (raw, want) in [(r#""editor""#, AfterRecord::Editor), (r#""play""#, AfterRecord::Play), (r#""bogus""#, AfterRecord::Nothing), ("7", AfterRecord::Nothing)] {
            std::fs::write(&path, format!(r#"{{"fps":30,"after_record_agent":{raw}}}"#)).unwrap();
            let (s, msg) = Settings::load_with_report(&path);
            assert_eq!((s.after_record_agent, s.fps, msg), (want, 30, None), "{raw}");
        }
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_transcript_defaults_on_for_new_and_old_files_and_round_trips() {
        assert!(Settings::default().auto_transcript);
        let dir = temp_dir("auto-transcript");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!((s.auto_transcript, s.fps, msg), (true, 30, None), "an old file gets the default");
        std::fs::write(&path, r#"{"auto_transcript":false}"#).unwrap();
        assert!(!Settings::load(&path).auto_transcript);
        Settings { auto_transcript: false, ..Settings::default() }.save(&path).unwrap();
        assert!(!Settings::load(&path).auto_transcript);
        Settings::default().save(&path).unwrap();
        assert!(Settings::load(&path).auto_transcript);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_pid_is_never_saved() {
        let dir = temp_dir("loopback-pid");
        let path = dir.join("settings.json");
        Settings { loopback_pid: Some(7), ..Settings::default() }.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("loopback_pid"));
        assert_eq!(Settings::load(&path).loopback_pid, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_keys_default_off_and_old_files_load() {
        let s = Settings::default();
        assert!(!s.mcp_enabled && !s.mcp_can_stop_user_recordings);
        let dir = temp_dir("mcpkeys"); std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!((s.mcp_enabled, s.fps, msg), (false, 30, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn load_json(name: &str, json: &str) -> Settings {
        let dir = temp_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, json).unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!(msg, None, "{json}");
        let _ = std::fs::remove_dir_all(&dir);
        s
    }

    #[test]
    fn update_keys_default_and_old_files_load() {
        let d = Settings::default();
        assert_eq!((d.auto_check_updates, d.last_update_check, d.update_backoff_until, d.update_dismissed_version.as_str()), (true, 0, 0, ""));
        let s = load_json("upd-old", r#"{"fps":30}"#);
        assert_eq!((s.fps, s.auto_check_updates, s.last_update_check, s.update_backoff_until, s.update_dismissed_version.as_str()), (30, true, 0, 0, ""));
    }

    #[test]
    fn update_keys_wrong_types_fall_back_without_resetting_the_file() {
        let s = load_json(
            "upd-types",
            r#"{"fps":30,"auto_check_updates":"no","last_update_check":"x","update_backoff_until":null,"update_dismissed_version":7}"#,
        );
        assert_eq!((s.fps, s.auto_check_updates, s.last_update_check, s.update_backoff_until, s.update_dismissed_version.as_str()), (30, true, 0, 0, ""));
    }

    #[test]
    fn update_keys_are_clamped_on_load() {
        let now = unix_now();
        let s = load_json("upd-future", &format!(r#"{{"last_update_check":{},"update_backoff_until":{}}}"#, now + 10_000_000, now + 10_000_000));
        assert!((now..=now + 5).contains(&s.last_update_check), "future last check kept: {}", s.last_update_check);
        let cap = now + MAX_BACKOFF_SECS;
        assert!((cap..=cap + 5).contains(&s.update_backoff_until), "absurd backoff kept: {}", s.update_backoff_until);
        let s = load_json("upd-huge", &format!(r#"{{"last_update_check":{0},"update_backoff_until":{0}}}"#, i64::MAX));
        assert!(s.last_update_check <= now + 5 && s.update_backoff_until <= cap + 5);
        let s = load_json("upd-neg", r#"{"last_update_check":-5,"update_backoff_until":-1}"#);
        assert_eq!((s.last_update_check, s.update_backoff_until), (0, 0));
        let ok = (now - 100, now + 3600);
        let s = load_json("upd-ok", &format!(r#"{{"last_update_check":{},"update_backoff_until":{}}}"#, ok.0, ok.1));
        assert_eq!((s.last_update_check, s.update_backoff_until), ok, "valid values must survive");
    }

    #[test]
    fn dismissed_version_is_sanitised_on_load() {
        for (raw, want) in [("1.2.3", "1.2.3"), ("1.2.3-rc.1+b5", "1.2.3-rc.1+b5"), ("1.2\\u000a3", ""), ("a b", ""), ("<b>", ""), ("é", "")] {
            let s = load_json("upd-ver", &format!(r#"{{"update_dismissed_version":"{raw}"}}"#));
            assert_eq!(s.update_dismissed_version, want, "{raw}");
        }
        let long = "1".repeat(MAX_VERSION_LEN);
        assert_eq!(load_json("upd-ver32", &format!(r#"{{"update_dismissed_version":"{long}"}}"#)).update_dismissed_version, long);
        let long = "1".repeat(MAX_VERSION_LEN + 1);
        assert_eq!(load_json("upd-ver33", &format!(r#"{{"update_dismissed_version":"{long}"}}"#)).update_dismissed_version, "");
    }

    #[test]
    fn save_is_atomic_and_overwrites() {
        let dir = temp_dir("atomic");
        let path = dir.join("settings.json");
        let tmp = dir.join(format!("settings.json.{}.tmp", std::process::id()));
        let mut s = Settings { fps: 30, ..Settings::default() };
        s.save(&path).unwrap();
        // a stale temp file from an earlier crash must not break the next save
        std::fs::write(&tmp, "half written").unwrap();
        s.fps = 60;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert!(!tmp.exists(), "temp file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_sequential_saves_keep_the_last_and_leave_no_temp_files() {
        let dir = temp_dir("sequential");
        let path = dir.join("settings.json");
        let a = Settings { fps: 30, codec: Codec::H264, ..Settings::default() };
        let b = Settings { fps: 60, after_record: AfterRecord::Nothing, ..Settings::default() };
        a.save(&path).unwrap();
        assert_eq!(Settings::load(&path), a);
        b.save(&path).unwrap();
        assert_eq!(Settings::load(&path), b);
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["settings.json"], "temp file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_name_is_per_process_and_another_instances_temp_file_is_untouched() {
        let dir = temp_dir("pidtmp");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        // what a second running instance would be writing right now (the old fixed name, or another pid)
        let others = [dir.join("settings.json.tmp"), dir.join(format!("settings.json.{}.tmp", std::process::id().wrapping_add(1)))];
        for o in &others {
            std::fs::write(o, "other instance, half written").unwrap();
        }
        Settings::default().save(&path).unwrap();
        for o in &others {
            assert_eq!(std::fs::read_to_string(o).unwrap(), "other instance, half written", "{} was clobbered", o.display());
        }
        assert_eq!(Settings::load(&path), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_save_removes_its_temp_file_and_reports_the_error() {
        let dir = temp_dir("failsave");
        // the target is a directory: the temp file is written, the rename over it fails
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&path).unwrap();
        let err = Settings::default().save(&path).unwrap_err();
        assert!(err.starts_with("cannot replace the file") && !err.contains("settings.json") && !err.contains(&*dir.to_string_lossy()), "{err}");
        let tmp = dir.join(format!("settings.json.{}.tmp", std::process::id()));
        assert!(!tmp.exists(), "temp file left after a failed rename");
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_if_changed_writes_only_differences_and_retries_after_a_failure() {
        let dir = temp_dir("ifchanged");
        let path = dir.join("settings.json");
        let mut last = Settings::default();
        // unchanged (a typed folder that was never committed would differ; the same value must not rewrite the file)
        assert_eq!(Settings::default().save_if_changed(&path, &mut last), Ok(false));
        assert!(!path.exists());
        let typed = Settings { output_dir: PathBuf::from("D:\typed"), ..Settings::default() };
        assert_eq!(typed.save_if_changed(&path, &mut last), Ok(true));
        assert_eq!((Settings::load(&path), &last), (typed.clone(), &typed));
        assert_eq!(typed.save_if_changed(&path, &mut last), Ok(false), "saved twice");
        // a failing save (target is a directory) keeps `last`, so the next call tries again
        let blocked = dir.join("blocked.json");
        std::fs::create_dir_all(&blocked).unwrap();
        let newer = Settings { fps: 30, ..typed.clone() };
        assert!(newer.save_if_changed(&blocked, &mut last).is_err());
        assert_eq!(last, typed);
        assert!(newer.save_if_changed(&blocked, &mut last).is_err(), "must retry, not assume it was saved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_settings_fall_back_to_default() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_with_report_valid_and_missing_say_nothing() {
        let dir = temp_dir("report-ok");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!((s, msg), (Settings::default(), None), "missing file is normal");
        let want = Settings { fps: 30, ..Settings::default() };
        want.save(&path).unwrap();
        assert_eq!(Settings::load_with_report(&path), (want, None));
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn peek_reads_like_load_but_never_moves_a_bad_file() {
        let dir = temp_dir("peek");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        assert_eq!(Settings::peek(&path), Settings::default());
        let want = Settings { fps: 30, ..Settings::default() };
        want.save(&path).unwrap();
        assert_eq!(Settings::peek(&path), want);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::peek(&path), Settings::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        let pad = "a".repeat(2 << 20);
        std::fs::write(&path, format!(r#"{{"fps":30,"pad":"{pad}"}}"#)).unwrap();
        assert_eq!(Settings::peek(&path), Settings::default(), "a file over 1 MiB is not read");
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        assert_eq!(Settings::peek(&path).fps, 30);
        std::fs::write(&path, r#"{"last_update_check":99999999999999,"update_dismissed_version":"x y"}"#).unwrap();
        let p = Settings::peek(&path);
        assert!(p.last_update_check <= unix_now() && p.update_dismissed_version.is_empty(), "peek must clamp too");
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_settings_are_backed_up_and_reported() {
        let dir = temp_dir("report-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        let (s, msg) = Settings::load_with_report(&path);
        assert_eq!(s, Settings::default());
        assert_eq!(msg.as_deref(), Some("Settings file was unreadable — defaults loaded (backup: settings.json.bad)"));
        assert!(!path.exists(), "bad file must be moved away so the next save cannot overwrite it silently");
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "{not json");
        // a second corrupt file keeps the first backup and goes to .bad.1, then .bad.2
        for (i, want) in [("second", "settings.json.bad.1"), ("third", "settings.json.bad.2")] {
            std::fs::write(&path, i).unwrap();
            let msg = Settings::load_with_report(&path).1.unwrap();
            assert!(msg.ends_with(&format!("(backup: {want})")), "{msg}");
        }
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "{not json", "first backup was clobbered");
        // `load` stays compatible and also yields defaults
        std::fs::write(&path, "[]").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_auto_play_migrates_and_unknown_or_missing_keys_are_tolerated() {
        let dir = temp_dir("migrate");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let old = |b: &str| format!(r#"{{"engine":"native","audio":"mic","codec":"h264","quality":"high","fps":30,"output_dir":"D:/C","auto_play":{b},"future":1}}"#);
        for (b, want) in [("true", AfterRecord::Editor), ("false", AfterRecord::Nothing)] {
            std::fs::write(&path, old(b)).unwrap();
            let (s, msg) = Settings::load_with_report(&path);
            assert_eq!((s.after_record, s.engine, s.fps, msg), (want, Engine::Native, 30, None), "auto_play {b}");
        }
        // an explicit new key wins over a stale old one; a file with neither gets the default
        std::fs::write(&path, r#"{"auto_play":false,"after_record":"play"}"#).unwrap();
        assert_eq!(Settings::load(&path).after_record, AfterRecord::Play);
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        assert_eq!((Settings::load(&path).after_record, Settings::load(&path).fps), (AfterRecord::Editor, 30));
        assert!(!dir.join("settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_settings_fall_back_to_default() {
        let path = temp_dir("missing").join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn file_name_format() {
        let t: SystemTime = chrono::Local
            .with_ymd_and_hms(2026, 10, 24, 9, 5, 3)
            .unwrap()
            .into();
        assert_eq!(file_name(t), "rec_2026-10-24_09-05-03.mp4");
    }

    #[test]
    fn ensure_output_dir_creates_missing() {
        let base = temp_dir("mkdir");
        let dir = base.join("a").join("b");
        assert!(ensure_output_dir(&dir).is_ok());
        assert!(dir.is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_output_dir_error_names_path() {
        let base = temp_dir("blocked");
        std::fs::create_dir_all(&base).unwrap();
        let blocker = base.join("file");
        std::fs::write(&blocker, "x").unwrap();
        let dir = blocker.join("sub");
        let err = ensure_output_dir(&dir).unwrap_err();
        assert!(err.contains(&dir.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
