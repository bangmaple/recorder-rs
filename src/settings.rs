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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub engine: Engine,
    pub audio: AudioSource,
    pub codec: Codec,
    pub quality: Quality,
    pub fps: u32,
    pub output_dir: PathBuf,
    pub auto_play: bool,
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
            auto_play: true,
        }
    }
}

impl Settings {
    /// Any read or parse failure yields defaults so the app always starts.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Write beside the target (name unique per process, so two instances cannot clobber each other's
        // temp file), flush it to disk, then rename over the target: a crash mid-write leaves the old file intact.
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let res = write_synced(&tmp, json.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))
            .and_then(|_| std::fs::rename(&tmp, path).map_err(|e| format!("cannot write {}: {e}", path.display())));
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp); // no partial or orphaned temp file after a failure
        }
        res
    }

    pub fn default_path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("recorder-rs")
            .join("settings.json")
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
            auto_play: false,
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let _ = std::fs::remove_dir_all(&dir);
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
        let b = Settings { fps: 60, auto_play: false, ..Settings::default() };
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
        assert!(err.contains("settings.json"), "{err}");
        let tmp = dir.join(format!("settings.json.{}.tmp", std::process::id()));
        assert!(!tmp.exists(), "temp file left after a failed rename");
        assert!(path.is_dir());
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
