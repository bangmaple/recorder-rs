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

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Hevc,
    H264,
    /// Offered only where a trial encode succeeds (recording: GPU only).
    Av1,
}

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Small,
    Balanced,
    High,
}

/// Which video encoder to use; Auto probes the hardware encoders of the OS (Windows NVENC, AMF; Linux NVENC, VAAPI;
/// macOS VideoToolbox), then software. A choice this OS lacks reads as unavailable and falls back to Auto at record time.
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderPref {
    #[default]
    Auto,
    Nvenc,
    Amf,
    Software,
    Vaapi,
    Videotoolbox,
}

/// What happens when a recording has finished successfully.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterRecord {
    Editor,
    Play,
    Nothing,
    /// Shows the finished card with what can run on the recording; opens and plays nothing by itself.
    Guide,
}

/// Which view opens: Simple is the one-button view, Advanced the full settings. An unknown value reads as Simple.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiMode {
    #[default]
    Simple,
    Advanced,
}

/// The Simple view's mode. The discriminant is the index into `Settings::simple_toggles`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SimpleMode {
    #[default]
    Test,
    Meeting,
    Audio,
}

/// What a Simple mode records. Default: microphone and system sound on, webcam off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Toggles {
    pub mic: bool,
    pub sound: bool,
    pub webcam: bool,
}

impl Default for Toggles {
    fn default() -> Self {
        Toggles { mic: true, sound: true, webcam: false }
    }
}

/// The microphone the user picked; `None` in `Settings::mic` means the system default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicChoice {
    pub id: String,
    pub name: String,
}

// `default`: a settings file from an older version (missing keys) keeps every key it has; unknown keys are ignored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub engine: Engine,
    pub audio: AudioSource,
    pub codec: Codec,
    /// The codec was never chosen: without a GPU HEVC encoder the recording uses H.264. A file that already has a
    /// `codec` but not this key reads false (`migrate`), so a saved choice is kept.
    pub codec_auto: bool,
    /// Unknown values read as Auto.
    #[serde(deserialize_with = "lenient_default")]
    pub encoder: EncoderPref,
    pub quality: Quality,
    pub fps: u32,
    /// Nobody chose `fps`: the software encoder may record at 30 and cap its threads. Files from before this key count a
    /// stored 60 as not chosen (60 was the default) and any other stored rate as chosen.
    pub fps_auto: bool,
    pub output_dir: PathBuf,
    pub after_record: AfterRecord,
    /// The same choice for a recording an agent started; an unknown value reads as Nothing.
    #[serde(deserialize_with = "lenient_after")]
    pub after_record_agent: AfterRecord,
    /// Files from before the guide (no `guide_version` key) move once to `Guide` (`migrate`).
    pub guide_version: u32,
    /// Set when the upgrade moved the user to `Guide`: the card offers to go back to the editor. Cleared by that offer.
    pub guide_undo_offer: bool,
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
    /// Which view opens. Unknown values read as Simple.
    #[serde(deserialize_with = "lenient_default")]
    pub ui_mode: UiMode,
    #[serde(deserialize_with = "lenient_default")]
    pub simple_mode: SimpleMode,
    /// One entry per Simple mode, indexed by `SimpleMode`.
    #[serde(deserialize_with = "lenient_default")]
    pub simple_toggles: [Toggles; 3],
    /// What Simple records when it is not a meeting or audio-only: Fullscreen, Window or Area (see `sanitize_loaded`).
    #[serde(deserialize_with = "lenient_default")]
    pub simple_target: RecordMode,
    /// The Advanced view's first-run hint was shown.
    pub advanced_hint_seen: bool,
    /// The microphone to record from; `None` is the system default.
    #[serde(deserialize_with = "lenient_default")]
    pub mic: Option<MicChoice>,
    /// Set on the per-recording clone only, never saved.
    #[serde(skip)]
    pub loopback_pid: Option<u32>,
    /// Set on the per-recording clone only, never saved: capture one game window instead of the desktop.
    #[serde(skip)]
    pub game: Option<GameCapture>,
    /// What REC records (`Origin::User`); agents and meetings always record Fullscreen.
    #[serde(deserialize_with = "lenient_default")]
    pub record_mode: RecordMode,
    #[serde(deserialize_with = "lenient_default")]
    pub area: Option<AreaSel>,
    /// Exe file name only (preselects the picker); window titles are never stored.
    pub window_exe: Option<String>,
    /// dshow alternative names (`@device_pnp_...`).
    pub device_video: Option<String>,
    pub device_audio: Option<String>,
    pub device_format: Option<DevFmt>,
    pub webcam: bool,
    pub webcam_device: Option<String>,
    #[serde(deserialize_with = "lenient_default")]
    pub webcam_corner: Corner,
    #[serde(deserialize_with = "lenient_default")]
    pub webcam_size: WebcamSize,
    #[serde(deserialize_with = "lenient_default")]
    pub webcam_shape: WebcamShape,
    #[serde(deserialize_with = "lenient_true")]
    pub webcam_mirror: bool,
    pub clicks: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub click_highlight: bool,
    pub text_overlay: bool,
    pub overlay_text: String,
    #[serde(deserialize_with = "lenient_tl")]
    pub overlay_corner: Corner,
    pub overlay_clock: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub screenshot_copy: bool,
    /// The whisper model the editor, the auto transcript and MCP use; an unknown value reads as tiny.en.
    #[serde(deserialize_with = "lenient_model")]
    pub transcript_model: crate::editor::subtitles::ModelChoice,
    /// `auto` or one of the offered language codes; anything else reads as `auto`.
    #[serde(deserialize_with = "lenient_language_code")]
    pub transcript_language: String,
    /// Set on the per-recording clone only, never saved: what this recording captures.
    #[serde(skip)]
    pub source: crate::engine::CaptureSource,
    /// Size of the captured picture when it is known before ffmpeg starts. Set per recording like `source`, never saved.
    #[serde(skip)]
    pub capture_size: Option<(u32, u32)>,
    /// A smaller output size for an encoder that cannot keep up with the captured one. Per recording, never saved.
    #[serde(skip)]
    pub scale_to: Option<(u32, u32)>,
    /// QSV may take the Windows capture's GPU frames as they are (a trial passed). Per recording, never saved.
    #[serde(skip)]
    pub qsv_zero_copy: bool,
    /// Record through GDI: Direct3D 11 capture does not work here. Per recording, never saved.
    #[serde(skip)]
    pub gdi: Option<crate::engine::ffmpeg_args::Gdi>,
}

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordMode {
    #[default]
    Fullscreen,
    Area,
    Window,
    Device,
    Game,
    Audio,
}

/// A screen region: `monitor` is the GDI device name (`\\.\DISPLAYn`), the rest physical px relative to that monitor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AreaSel {
    pub monitor: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// The monitor's pixel size when chosen; 0 = unknown (older files), which any monitor of that name satisfies.
    #[serde(default)]
    pub mon_w: i32,
    #[serde(default)]
    pub mon_h: i32,
}

/// A dshow capture format from `-list_options`; `codec` is `mjpeg`, `rawvideo` or empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevFmt {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub codec: String,
}

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Corner {
    Tl,
    Tr,
    Bl,
    #[default]
    Br,
}

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebcamSize {
    S,
    #[default]
    M,
    L,
}

#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebcamShape {
    #[default]
    Circle,
    Rect,
}

/// An unknown or wrong-typed value falls back to the type's default instead of resetting the whole file.
fn lenient_default<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

fn lenient_tl<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Corner, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or(Corner::Tl))
}

const MAX_EXE_LEN: usize = 64;
const MAX_DEVICE_LEN: usize = 512;
/// Cap on overlay text in grapheme clusters (user-visible characters), not chars or bytes.
pub const MAX_OVERLAY_CHARS: usize = 120;

fn bad_device(v: &str) -> bool {
    v.is_empty() || v.len() > MAX_DEVICE_LEN || v.chars().any(|c| c == '"' || c == ':' || c.is_control())
}

/// Not a plain exe file name: empty, too long, a path, an ADS (`a.exe:s`), trailing dot/space, or a reserved device name.
pub fn bad_exe(e: &str) -> bool {
    // Windows drops trailing spaces of the stem too: `con .txt` is CON
    let stem = e.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(|d| d.len() == 1 && matches!(d.as_bytes()[0], b'1'..=b'9')));
    e.is_empty()
        || e.chars().count() > MAX_EXE_LEN
        || e.contains(['\\', '/', ':'])
        || e.ends_with(['.', ' '])
        || e.chars().any(char::is_control)
        || reserved
}

/// Modes whose UI exists. Until a mode's task ships, a hand-edited file naming another mode loads as Fullscreen,
/// so REC never starts a wrong recording or shows an empty status. Each mode task adds its mode here.
pub const REACHABLE_MODES: [RecordMode; 6] = [RecordMode::Fullscreen, RecordMode::Area, RecordMode::Window, RecordMode::Device, RecordMode::Game, RecordMode::Audio];

fn bad_area(a: &AreaSel) -> bool {
    // x/y stay signed: a monitor left of or above the primary one has negative desktop coordinates
    const LIM: i32 = 100_000;
    a.monitor.is_empty() || a.monitor.len() > 64 || a.monitor.chars().any(char::is_control)
        || a.w < 160 || a.h < 120 || a.w > LIM || a.h > LIM || a.w % 2 != 0 || a.h % 2 != 0
        || !(-LIM..=LIM).contains(&a.x) || !(-LIM..=LIM).contains(&a.y)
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
    /// The capture keys come from a file anyone can edit: drop what cannot be used as is.
    pub fn sanitize_loaded(&mut self) {
        if !REACHABLE_MODES.contains(&self.record_mode) {
            self.record_mode = RecordMode::Fullscreen;
        }
        if !matches!(self.simple_target, RecordMode::Fullscreen | RecordMode::Window | RecordMode::Area) {
            self.simple_target = RecordMode::Fullscreen;
        }
        if self.area.as_ref().is_some_and(bad_area) {
            self.area = None;
        }
        if self.window_exe.as_ref().is_some_and(|e| bad_exe(e)) {
            self.window_exe = None;
        }
        for d in [&mut self.device_video, &mut self.device_audio, &mut self.webcam_device] {
            if d.as_deref().is_some_and(bad_device) {
                *d = None;
            }
        }
        self.overlay_text = crate::capture::text::sanitize_overlay(&self.overlay_text);
    }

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
#[cfg_attr(any(feature = "mcp", feature = "remote"), derive(schemars::JsonSchema))]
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

fn lenient_model<'de, D: serde::Deserializer<'de>>(d: D) -> Result<crate::editor::subtitles::ModelChoice, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

fn lenient_language_code<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_str().filter(|l| crate::editor::output_ui::LANGUAGES.contains(l)).unwrap_or("auto").to_string())
}

fn lenient_after<'de, D: serde::Deserializer<'de>>(d: D) -> Result<AfterRecord, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    // Guide is for the user's own recordings; an agent's recording never shows the card
    Ok(match serde_json::from_value(v) {
        Ok(AfterRecord::Guide) | Err(_) => AfterRecord::Nothing,
        Ok(a) => a,
    })
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            engine: Engine::Ffmpeg,
            audio: AudioSource::System,
            codec: Codec::Hevc,
            codec_auto: true,
            encoder: EncoderPref::Auto,
            quality: Quality::Balanced,
            fps: 60,
            fps_auto: true,
            output_dir: crate::platform::paths::video_dir(),
            after_record: AfterRecord::Guide,
            after_record_agent: AfterRecord::Nothing,
            guide_version: 1,
            guide_undo_offer: false,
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
            ui_mode: UiMode::Simple,
            simple_mode: SimpleMode::Test,
            simple_toggles: [Toggles::default(), Toggles::default(), Toggles::default()],
            simple_target: RecordMode::Fullscreen,
            advanced_hint_seen: false,
            mic: None,
            loopback_pid: None,
            game: None,
            record_mode: RecordMode::Fullscreen,
            area: None,
            window_exe: None,
            device_video: None,
            device_audio: None,
            device_format: None,
            webcam: false,
            webcam_device: None,
            webcam_corner: Corner::Br,
            webcam_size: WebcamSize::M,
            webcam_shape: WebcamShape::Circle,
            webcam_mirror: true,
            clicks: false,
            click_highlight: true,
            text_overlay: false,
            overlay_text: String::new(),
            overlay_corner: Corner::Tl,
            overlay_clock: false,
            screenshot_copy: true,
            transcript_model: crate::editor::subtitles::ModelChoice::TinyEn,
            transcript_language: "auto".into(),
            source: crate::engine::CaptureSource::Fullscreen,
            capture_size: None,
            scale_to: None,
            qsv_zero_copy: false,
            gdi: None,
        }
    }
}

impl Settings {
    /// Any read or parse failure yields defaults so the app always starts.
    pub fn load(path: &Path) -> Settings {
        Settings::load_with_report(path).0
    }

    /// Read-only `load` for other processes: an unreadable file yields defaults and is left where it is (no `.bad` move).
    /// Used by `recorder-mcp` and the remote server, so a build without them does not carry it.
    #[cfg(any(feature = "mcp", feature = "remote"))]
    pub fn peek(path: &Path) -> Settings {
        use std::io::Read;
        let mut t = String::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(1 << 20).read_to_string(&mut t))
            .ok()
            .and_then(|_| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| serde_json::from_value::<Settings>(migrate(v)).ok())
            .map_or_else(Settings::default, |s| {
                let mut s = s.clamp_update_keys(unix_now());
                s.sanitize_loaded();
                s
            })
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
            Ok(s) => {
                let mut s = s.clamp_update_keys(unix_now());
                s.sanitize_loaded();
                (s, None)
            }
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
        crate::platform::paths::config_file("settings.json")
    }
}

/// Older files have `auto_play: bool` instead of `after_record`: true -> editor (then moved to guide), false -> nothing.
fn migrate(mut v: serde_json::Value) -> serde_json::Value {
    if let Some(o) = v.as_object_mut() {
        if o.contains_key("codec") {
            o.entry("codec_auto").or_insert(false.into());
        }
        if o.contains_key("fps") {
            // 60 was the written default, so a stored 60 is not known to be a choice; any other stored rate is
            let default = o.get("fps").and_then(|f| f.as_u64()) == Some(60);
            o.entry("fps_auto").or_insert(default.into());
        }
        let old = o.remove("auto_play");
        if !o.contains_key("after_record") {
            if let Some(b) = old.and_then(|b| b.as_bool()) {
                o.insert("after_record".into(), if b { "editor" } else { "nothing" }.into());
            }
        }
        // the guide is the new default: a file from before it (no `guide_version`) that says editor, or nothing at all, moves once
        if !o.contains_key("guide_version") {
            o.insert("guide_version".into(), 1.into());
            if o.get("after_record").is_none_or(|v| v == "editor") {
                o.insert("after_record".into(), "guide".into());
                o.insert("guide_undo_offer".into(), true.into());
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

/// The output file name of a recording in `mode`: `rec_...mp4`, or `audio_...m4a` for Audio only.
pub fn file_name_for(mode: RecordMode, t: SystemTime) -> String {
    if mode != RecordMode::Audio {
        return file_name(t);
    }
    chrono::DateTime::<chrono::Local>::from(t).format("audio_%Y-%m-%d_%H-%M-%S.m4a").to_string()
}

pub fn ensure_output_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create output folder {}: {e}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn old_file_gets_simple_defaults() {
        let s = json(serde_json::json!({}));
        assert_eq!(s.ui_mode, UiMode::Simple);
        assert_eq!(s.simple_mode, SimpleMode::Test);
        assert_eq!(s.simple_toggles, [Toggles::default(), Toggles::default(), Toggles::default()]);
        assert_eq!(s.simple_target, RecordMode::Fullscreen);
        assert!(!s.advanced_hint_seen);
        assert_eq!(s.mic, None);
    }

    #[test]
    fn bad_simple_values_fall_back() {
        let dir = temp_dir("simple-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let load = |v: serde_json::Value| {
            std::fs::write(&path, v.to_string()).unwrap();
            Settings::load(&path)
        };
        let s = load(serde_json::json!({
            "ui_mode": "x", "simple_mode": 9, "simple_toggles": 3, "mic": {}, "simple_target": "game", "audio": "mic",
        }));
        assert_eq!((s.ui_mode, s.simple_mode, s.mic, s.simple_target), (UiMode::Simple, SimpleMode::Test, None, RecordMode::Fullscreen));
        assert_eq!(s.simple_toggles, [Toggles::default(), Toggles::default(), Toggles::default()]);
        assert_eq!(s.audio, AudioSource::Mic, "other keys stay");
        let s = load(serde_json::json!({ "simple_target": "device" }));
        assert_eq!(s.simple_target, RecordMode::Fullscreen, "a mode Simple cannot record falls back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_transcript_keys_round_trip() {
        use crate::editor::subtitles::ModelChoice;
        let s = Settings { transcript_model: ModelChoice::Small, transcript_language: "vi".into(), ..Settings::default() };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!((v["transcript_model"].as_str(), v["transcript_language"].as_str()), (Some("small"), Some("vi")));
        assert_eq!(json(v), s);
    }

    #[test]
    fn unknown_transcript_model_falls_back() {
        let s = json(serde_json::json!({ "transcript_model": "hologram", "transcript_language": "ja" }));
        assert_eq!((s.transcript_model, s.transcript_language.as_str()), (crate::editor::subtitles::ModelChoice::TinyEn, "ja"));
        assert_eq!(json(serde_json::json!({ "transcript_model": 7 })).transcript_model, crate::editor::subtitles::ModelChoice::TinyEn);
    }

    #[test]
    fn invalid_language_falls_back() {
        for bad in [serde_json::json!("xx-evil"), serde_json::json!("en:destination=x"), serde_json::json!(3), serde_json::json!("")] {
            assert_eq!(json(serde_json::json!({ "transcript_language": bad })).transcript_language, "auto", "{bad}");
        }
    }

    #[test]
    fn old_file_without_transcript_keys_loads_tiny_en_auto() {
        let s = json(serde_json::json!({ "auto_transcript": true }));
        assert_eq!((s.transcript_model, s.transcript_language.as_str()), (crate::editor::subtitles::ModelChoice::TinyEn, "auto"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn json(v: serde_json::Value) -> Settings {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn capture_keys_round_trip_one_by_one() {
        use serde_json::json as j;
        type Check = Box<dyn Fn(&Settings) -> bool>;
        let cases: Vec<(serde_json::Value, Check)> = vec![
            (j!({"record_mode": "audio"}), Box::new(|s| s.record_mode == RecordMode::Audio)),
            (j!({"record_mode": "device"}), Box::new(|s| s.record_mode == RecordMode::Device)),
            (j!({"area": {"monitor": "D2", "x": 1, "y": 2, "w": 320, "h": 240}}), Box::new(|s| s.area.as_ref().is_some_and(|a| a.w == 320 && a.x == 1))),
            (j!({"window_exe": "a.exe"}), Box::new(|s| s.window_exe.as_deref() == Some("a.exe"))),
            (j!({"device_video": "@v"}), Box::new(|s| s.device_video.as_deref() == Some("@v"))),
            (j!({"device_audio": "@a"}), Box::new(|s| s.device_audio.as_deref() == Some("@a"))),
            (j!({"device_format": {"w": 640, "h": 480, "fps": 30, "codec": ""}}), Box::new(|s| s.device_format.as_ref().is_some_and(|f| f.fps == 30))),
            (j!({"webcam": true}), Box::new(|s| s.webcam)),
            (j!({"webcam_device": "@c"}), Box::new(|s| s.webcam_device.as_deref() == Some("@c"))),
            (j!({"webcam_corner": "tr"}), Box::new(|s| s.webcam_corner == Corner::Tr)),
            (j!({"webcam_size": "s"}), Box::new(|s| s.webcam_size == WebcamSize::S)),
            (j!({"webcam_shape": "rect"}), Box::new(|s| s.webcam_shape == WebcamShape::Rect)),
            (j!({"webcam_mirror": false}), Box::new(|s| !s.webcam_mirror)),
            (j!({"clicks": true}), Box::new(|s| s.clicks)),
            (j!({"click_highlight": false}), Box::new(|s| !s.click_highlight)),
            (j!({"text_overlay": true}), Box::new(|s| s.text_overlay)),
            (j!({"overlay_text": "hi"}), Box::new(|s| s.overlay_text == "hi")),
            (j!({"overlay_corner": "bl"}), Box::new(|s| s.overlay_corner == Corner::Bl)),
            (j!({"overlay_clock": true}), Box::new(|s| s.overlay_clock)),
            (j!({"screenshot_copy": false}), Box::new(|s| !s.screenshot_copy)),
        ];
        for (v, ok) in cases {
            let s = json(v.clone());
            assert!(ok(&s), "{v}");
            let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert!(ok(&back) && back == s, "{v}");
        }
    }

    #[test]
    fn unknown_enum_values_fall_back() {
        let s = json(serde_json::json!({"record_mode": "hologram", "webcam_corner": "middle", "overlay_corner": 3, "webcam_size": "xl", "webcam_shape": null, "fps": 30}));
        assert_eq!((s.record_mode, s.webcam_corner, s.overlay_corner, s.webcam_size, s.webcam_shape), (RecordMode::Fullscreen, Corner::Br, Corner::Tl, WebcamSize::M, WebcamShape::Circle));
        assert_eq!(s.fps, 30);
    }

    #[test]
    fn encoder_round_trip() {
        for e in [EncoderPref::Auto, EncoderPref::Nvenc, EncoderPref::Amf, EncoderPref::Software] {
            let s = Settings { encoder: e, ..Settings::default() };
            assert_eq!(json(serde_json::to_value(&s).unwrap()).encoder, e);
        }
        assert_eq!(json(serde_json::json!({"encoder": "nvenc"})).encoder, EncoderPref::Nvenc);
        assert_eq!(json(serde_json::json!({})).encoder, EncoderPref::Auto);
    }

    #[test]
    fn new_hardware_encoders_round_trip() {
        for (e, name) in [(EncoderPref::Vaapi, "vaapi"), (EncoderPref::Videotoolbox, "videotoolbox")] {
            let s = Settings { encoder: e, ..Settings::default() };
            assert_eq!(serde_json::to_value(&s).unwrap()["encoder"], name);
            assert_eq!(json(serde_json::json!({"encoder": name})).encoder, e);
        }
    }

    #[test]
    fn unknown_encoder_pref_loads_as_auto() {
        // a settings file written by a newer build (or hand-edited) never stops the app from starting
        for v in ["qsv", "VAAPI ", "vulkan"] {
            assert_eq!(json(serde_json::json!({"encoder": v, "fps": 30})).encoder, EncoderPref::Auto, "{v}");
        }
    }

    #[test]
    fn unknown_encoder_falls_back_to_auto() {
        for v in [serde_json::json!("quantum"), serde_json::json!(3), serde_json::json!(null)] {
            assert_eq!(json(serde_json::json!({"encoder": v, "fps": 30})).encoder, EncoderPref::Auto);
        }
    }

    #[test]
    fn old_file_without_new_keys_loads_defaults() {
        let s = json(serde_json::json!({"fps": 30, "engine": "native"}));
        assert_eq!(s.record_mode, RecordMode::Fullscreen);
        assert!(!s.webcam && !s.clicks && !s.text_overlay && !s.overlay_clock, "every new toggle is off");
        assert!(s.area.is_none() && s.window_exe.is_none() && s.device_video.is_none() && s.webcam_device.is_none());
        assert_eq!(s.source, crate::engine::CaptureSource::Fullscreen);
        assert!(!serde_json::to_string(&s).unwrap().contains("\"source\""), "source is never saved");
    }

    #[test]
    fn sanitize_loaded_drops_bad_values() {
        let dir = temp_dir("sanitize");
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        let v = serde_json::json!({
            "area": {"monitor": "D1", "x": 0, "y": 0, "w": 321, "h": 240},
            "window_exe": format!("{}.exe", "a".repeat(61)),
            "device_video": "bad\"name", "device_audio": "@ok", "webcam_device": "a\u{7}b",
            "overlay_text": format!("\u{202E}{}", "x".repeat(300)),
        });
        std::fs::write(&path, v.to_string()).unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.area, None);
        assert_eq!(s.window_exe, None);
        assert_eq!((s.device_video, s.device_audio.as_deref(), s.webcam_device), (None, Some("@ok"), None));
        assert_eq!(s.overlay_text, "x".repeat(120), "bidi stripped, capped");
        let a = |w, h| Some(AreaSel { monitor: "D".into(), x: 0, y: 0, w, h, mon_w: 0, mon_h: 0 });
        let mut s = Settings { window_exe: Some(r"C:\a.exe".into()), area: a(158, 120), ..Settings::default() };
        s.sanitize_loaded();
        assert_eq!((s.window_exe, s.area), (None, None));
        let mut s = Settings { device_video: Some("y".repeat(513)), area: a(160, 120), window_exe: Some("ok.exe".into()), ..Settings::default() };
        s.sanitize_loaded();
        assert_eq!(s.device_video, None);
        assert!(s.area.is_some() && s.window_exe.is_some(), "valid values stay");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_file_name() {
        let n = file_name_for(RecordMode::Audio, SystemTime::now());
        assert!(n.starts_with("audio_") && n.ends_with(".m4a"), "{n}");
    }

    #[test]
    fn file_name_for_every_other_mode_is_rec_mp4() {
        let t = SystemTime::now();
        for m in [RecordMode::Fullscreen, RecordMode::Area, RecordMode::Window, RecordMode::Device, RecordMode::Game] {
            let n = file_name_for(m, t);
            assert!(n.starts_with("rec_") && n.ends_with(".mp4"), "{n}");
        }
    }

    #[test]
    fn window_exe_hardening() {
        let long = format!("{}.exe", "a".repeat(61));
        for bad in ["", "a.exe:s", "a.exe.", "a.exe ", "con", "CON.exe", "nul.txt", "Aux.EXE", "com1.exe", "LPT9", "con .txt", "NUL  .exe", "a/b.exe", long.as_str(), "a\u{7}.exe"] {
            let mut s = Settings { window_exe: Some(bad.into()), ..Settings::default() };
            s.sanitize_loaded();
            assert_eq!(s.window_exe, None, "{bad:?}");
        }
        let max = format!("{}.exe", "a".repeat(60));
        for ok in ["game.exe", "com0.exe", "com10.exe", "console.exe", max.as_str()] {
            let mut s = Settings { window_exe: Some(ok.into()), ..Settings::default() };
            s.sanitize_loaded();
            assert!(s.window_exe.is_some(), "{ok:?}");
        }
    }

    #[test]
    fn area_from_an_old_file_has_unknown_monitor_size() {
        let a: AreaSel = serde_json::from_str(r#"{"monitor":"D","x":0,"y":0,"w":320,"h":240}"#).unwrap();
        assert_eq!((a.mon_w, a.mon_h), (0, 0));
    }

    #[test]
    fn area_validation_and_device_colon() {
        let a = |m: &str, x, y, w, h| Some(AreaSel { monitor: m.into(), x, y, w, h, mon_w: 0, mon_h: 0 });
        for bad in [a("", 0, 0, 320, 240), a("D", 0, 0, -320, 240), a("D", 0, 0, 320, -2), a("D", 0, 0, 200_000, 240), a("D", 200_000, 0, 320, 240)] {
            let mut s = Settings { area: bad.clone(), ..Settings::default() };
            s.sanitize_loaded();
            assert_eq!(s.area, None, "{bad:?}");
        }
        let mut s = Settings { area: a("D", -1920, -50, 320, 240), device_video: Some("cam:1".into()), ..Settings::default() };
        s.sanitize_loaded();
        assert!(s.area.is_some(), "negative x/y are valid");
        assert_eq!(s.device_video, None);
        // an out-of-range int must not make the whole file unreadable
        let s = load_json("area-huge", r#"{"fps":30,"area":{"monitor":"D","x":0,"y":0,"w":99999999999,"h":240}}"#);
        assert_eq!((s.fps, s.area), (30, None));
    }

    #[test]
    fn unreachable_record_modes_load_as_fullscreen() {
        for m in ["bogus"] {
            let s = load_json("mode", &format!(r#"{{"record_mode":"{m}"}}"#));
            assert_eq!(s.record_mode, RecordMode::Fullscreen, "{m}");
        }
        for (j, m) in [("fullscreen", RecordMode::Fullscreen), ("area", RecordMode::Area), ("window", RecordMode::Window), ("device", RecordMode::Device), ("game", RecordMode::Game), ("audio", RecordMode::Audio)] {
            assert_eq!(load_json("mode-ok", &format!(r#"{{"record_mode":"{j}"}}"#)).record_mode, m, "{j}");
        }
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
            codec_auto: false,
            encoder: EncoderPref::Amf,
            quality: Quality::High,
            fps: 30,
            fps_auto: false,
            output_dir: PathBuf::from("D:\\Clips"),
            after_record: AfterRecord::Play,
            after_record_agent: AfterRecord::Editor,
            guide_version: 1,
            guide_undo_offer: true,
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
            record_mode: RecordMode::Area, // a non-default reachable mode round-trips
            area: Some(AreaSel { monitor: r"\\.\DISPLAY2".into(), x: 10, y: 20, w: 1280, h: 720, mon_w: 0, mon_h: 0 }),
            window_exe: Some("notepad.exe".into()),
            device_video: Some("@device_pnp_x".into()),
            device_audio: Some("@device_cm_y".into()),
            device_format: Some(DevFmt { w: 1920, h: 1080, fps: 60, codec: "mjpeg".into() }),
            webcam: true,
            webcam_device: Some("@device_pnp_cam".into()),
            webcam_corner: Corner::Tl,
            webcam_size: WebcamSize::L,
            webcam_shape: WebcamShape::Rect,
            webcam_mirror: false,
            clicks: true,
            click_highlight: false,
            text_overlay: true,
            overlay_text: "Hello".into(),
            overlay_corner: Corner::Br,
            overlay_clock: true,
            screenshot_copy: false,
            transcript_model: crate::editor::subtitles::ModelChoice::TurboQ5,
            transcript_language: "fr".into(),
            source: crate::engine::CaptureSource::Fullscreen,
            capture_size: None,
            scale_to: None,
            qsv_zero_copy: false,
            ui_mode: UiMode::Advanced,
            simple_mode: SimpleMode::Audio,
            simple_toggles: [Toggles { mic: false, sound: true, webcam: true }, Toggles::default(), Toggles::default()],
            simple_target: RecordMode::Window,
            advanced_hint_seen: true,
            mic: Some(MicChoice { id: "{abc}".into(), name: "Desk mic".into() }),
            gdi: None,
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
    fn guide_is_the_default_and_upgraders_move_once() {
        let d = Settings::default();
        assert_eq!((d.after_record, d.guide_undo_offer, d.guide_version), (AfterRecord::Guide, false, 1));
        let dir = temp_dir("guide");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let got = |raw: &str| {
            std::fs::write(&path, raw).unwrap();
            let s = Settings::load(&path);
            (s.after_record, s.guide_undo_offer)
        };
        assert_eq!(got(r#"{"after_record":"editor"}"#), (AfterRecord::Guide, true));
        assert_eq!(got(r#"{"fps":30}"#), (AfterRecord::Guide, true));
        assert_eq!(got(r#"{"after_record":"play"}"#), (AfterRecord::Play, false));
        assert_eq!(got(r#"{"after_record":"nothing"}"#), (AfterRecord::Nothing, false));
        assert_eq!(got(r#"{"auto_play":false}"#), (AfterRecord::Nothing, false));
        assert_eq!(got(r#"{"guide_version":1,"after_record":"editor"}"#), (AfterRecord::Editor, false));
        assert_eq!(Settings::load(&path).after_record_agent, AfterRecord::Nothing);
        std::fs::write(&path, r#"{"after_record_agent":"guide"}"#).unwrap();
        assert_eq!(Settings::load(&path).after_record_agent, AfterRecord::Nothing);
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
        for (b, want) in [("true", AfterRecord::Guide), ("false", AfterRecord::Nothing)] {
            std::fs::write(&path, old(b)).unwrap();
            let (s, msg) = Settings::load_with_report(&path);
            assert_eq!((s.after_record, s.engine, s.fps, msg), (want, Engine::Native, 30, None), "auto_play {b}");
        }
        // an explicit new key wins over a stale old one; a file with neither gets the default
        std::fs::write(&path, r#"{"auto_play":false,"after_record":"play"}"#).unwrap();
        assert_eq!(Settings::load(&path).after_record, AfterRecord::Play);
        std::fs::write(&path, r#"{"fps":30}"#).unwrap();
        assert_eq!((Settings::load(&path).after_record, Settings::load(&path).fps), (AfterRecord::Guide, 30));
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

    #[test]
    fn a_saved_codec_is_kept_and_only_new_settings_are_automatic() {
        assert!(Settings::default().codec_auto);
        let load = |v: serde_json::Value| serde_json::from_value::<Settings>(migrate(v)).unwrap();
        let old = load(serde_json::json!({"codec": "hevc"}));
        assert_eq!((old.codec, old.codec_auto), (Codec::Hevc, false));
        assert!(load(serde_json::json!({"fps": 30})).codec_auto);
        assert!(load(serde_json::json!({"codec": "hevc", "codec_auto": true})).codec_auto);
        assert_eq!(load(serde_json::json!({"codec": "av1"})).codec, Codec::Av1);
    }

    #[test]
    fn a_saved_fps_counts_as_chosen_and_a_missing_one_does_not() {
        let load = |j: &str| serde_json::from_value::<Settings>(migrate(serde_json::from_str(j).unwrap())).unwrap();
        assert!(Settings::default().fps_auto);
        assert!(load("{}").fps_auto);
        assert!(load(r#"{"fps":60}"#).fps_auto, "a stored 60 was the written default: it counts as not chosen");
        assert!(!load(r#"{"fps":30}"#).fps_auto, "a stored 30 is a choice");
        assert!(!load(r#"{"fps":60,"fps_auto":false}"#).fps_auto, "a later explicit pick is kept");
        assert!(load(r#"{"fps":60,"fps_auto":true}"#).fps_auto);
    }
}
