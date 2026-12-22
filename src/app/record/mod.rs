//! The recording rules and workflow, shared by the front ends.

pub mod game;

use crate::app::settings::effective_dir;
use crate::control::policy::Origin;
use crate::settings::{AfterRecord, Settings};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const NOT_RECORDING: &str = "Not recording";

/// Recorded time: wall time minus finished pauses minus the pause still running.
pub fn elapsed_excluding(wall: Duration, (since, total): (Option<Instant>, Duration), now: Instant) -> Duration {
    wall.saturating_sub(total).saturating_sub(since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t)))
}

/// The configured folder and the default Videos folder. shortcut: a recording paused into a folder that is no longer
/// configured is not swept (its parts stay hidden `.part` files); upgrade to a remembered folder list if that bites.
pub fn sweep_dirs(configured: PathBuf) -> Vec<PathBuf> {
    let mut d = vec![effective_dir(configured)];
    let def = Settings::default().output_dir;
    if !d.contains(&def) {
        d.push(def);
    }
    d
}

/// `file_len` is None when the file is missing. A failed stop with a non-empty file is still a usable recording.
pub fn stop_status(res: &Result<(), String>, path: &std::path::Path, file_len: Option<u64>) -> String {
    let mb = file_len.unwrap_or(0) as f64 / 1e6;
    match (res, file_len) {
        (Ok(()), _) => format!("Saved {} ({mb:.1} MB)", path.display()),
        (Err(e), Some(n)) if n > 0 => format!("Saved {} (ended early: {e})", path.display()),
        (Err(e), _) => e.clone(),
    }
}

/// Which setting rules a finished recording: an agent's own, or the user's `after_record` for REC, F12, meetings.
pub fn after_action(origin: Option<Origin>, s: &Settings) -> AfterRecord {
    match origin {
        Some(Origin::Agent) => s.after_record_agent,
        _ => s.after_record,
    }
}

/// The editor opens video only: audio goes to the player.
pub fn effective_after(action: AfterRecord, path: &Path) -> AfterRecord {
    if action == AfterRecord::Editor && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a")) { AfterRecord::Play } else { action }
}

/// A game session that goes on in a new file saves the finished one without opening or playing it.
pub fn opens_after_record(saved_ok: bool, continuing: bool) -> bool {
    saved_ok && !continuing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_excludes_pauses() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(elapsed_excluding(s(100), (None, s(30)), now), s(70));
        assert_eq!(elapsed_excluding(s(100), (Some(now - s(20)), s(30)), now), s(50));
        assert_eq!(elapsed_excluding(s(10), (None, s(30)), now), Duration::ZERO);
    }

    #[test]
    fn sweep_dirs_are_the_configured_and_the_default_folder_once() {
        let def = Settings::default().output_dir;
        assert_eq!(sweep_dirs(PathBuf::from(r"D:\Clips")), [PathBuf::from(r"D:\Clips"), def.clone()]);
        assert_eq!(sweep_dirs(def.clone()), [def.clone()]);
        assert_eq!(sweep_dirs(PathBuf::new()), [def]);
    }

    #[test]
    fn after_action_picks_the_setting_by_origin() {
        let all = [AfterRecord::Editor, AfterRecord::Play, AfterRecord::Nothing];
        for user in all {
            for agent in all {
                let s = Settings { after_record: user, after_record_agent: agent, ..Settings::default() };
                for (origin, want) in [(Some(Origin::User), user), (Some(Origin::Meeting), user), (Some(Origin::Game), user), (None, user), (Some(Origin::Agent), agent)] {
                    assert_eq!(after_action(origin, &s), want, "{origin:?} user={user:?} agent={agent:?}");
                }
            }
        }
    }

    #[test]
    fn stop_status_cases() {
        let p = Path::new("a.mp4");
        assert_eq!(stop_status(&Ok(()), p, Some(2_000_000)), "Saved a.mp4 (2.0 MB)");
        let err: Result<(), String> = Err("ffmpeg exited with 1".into());
        assert_eq!(stop_status(&err, p, Some(10)), "Saved a.mp4 (ended early: ffmpeg exited with 1)");
        assert_eq!(stop_status(&err, p, Some(0)), "ffmpeg exited with 1");
        assert_eq!(stop_status(&err, p, None), "ffmpeg exited with 1");
    }

    #[test]
    fn the_editor_opens_only_after_the_last_file() {
        assert!(opens_after_record(true, false));
        assert!(!opens_after_record(true, true), "a part that continues");
        assert!(!opens_after_record(false, false), "a failed save");
    }

    #[test]
    fn audio_has_no_editor() {
        assert_eq!(effective_after(AfterRecord::Editor, Path::new("a.M4A")), AfterRecord::Play);
        assert_eq!(effective_after(AfterRecord::Editor, Path::new("a.mp4")), AfterRecord::Editor);
        assert_eq!(effective_after(AfterRecord::Nothing, Path::new("a.m4a")), AfterRecord::Nothing);
    }
}
