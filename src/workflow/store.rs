//! `workflows.json`: the user's workflows and the defaults for screen and meeting recordings. Kept apart from
//! `settings.json`. A file that cannot be read is moved aside (`workflows.json.bad`) and the app starts empty.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Workflow;

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub version: u32,
    pub workflows: Vec<Workflow>,
    pub default_screen: Option<u32>,
    pub default_meeting: Option<u32>,
}

impl Default for Store {
    fn default() -> Self {
        Store { version: VERSION, workflows: Vec::new(), default_screen: None, default_meeting: None }
    }
}

impl Store {
    /// Missing file: empty store, no message. Unreadable file: empty store, a message, and the file moved to
    /// `workflows.json.bad` (see `settings::back_up`). Defaults that name no existing workflow are cleared.
    pub fn load(path: &Path) -> (Store, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Store::default(), None),
            Err(_) => return (Store::default(), Some(unreadable(path))),
        };
        match serde_json::from_str::<Store>(&text) {
            Ok(mut s) => {
                let ids: Vec<u32> = s.workflows.iter().map(|w| w.id).collect();
                if s.default_screen.is_some_and(|id| !ids.contains(&id)) {
                    s.default_screen = None;
                }
                if s.default_meeting.is_some_and(|id| !ids.contains(&id)) {
                    s.default_meeting = None;
                }
                (s, None)
            }
            Err(_) => (Store::default(), Some(unreadable(path))),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::settings::write_atomic(path, &bytes)
    }

    pub fn default_path() -> PathBuf {
        crate::platform::paths::config_file("workflows.json")
    }
}

fn unreadable(path: &Path) -> String {
    match crate::settings::back_up(path) {
        Ok(name) => format!("Workflows file was unreadable — no workflows loaded (backup: {name})"),
        Err(e) => format!("Workflows file was unreadable — no workflows loaded (could not back it up: {e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{Step, StepEntry};

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("recorder-test-{}-wf-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unknown_step_survives_a_round_trip() {
        let dir = temp_dir("unknown");
        let path = dir.join("workflows.json");
        let raw = r#"{"version":1,"workflows":[{"id":1,"name":"x","steps":[{"type":"write_up","x":1},{"type":"copy"}]}],"default_screen":1,"default_meeting":null}"#;
        std::fs::write(&path, raw).unwrap();
        let (s, msg) = Store::load(&path);
        assert_eq!(msg, None);
        assert_eq!(s.workflows[0].steps[0], StepEntry::Unknown(serde_json::json!({"type":"write_up","x":1})));
        assert_eq!(s.workflows[0].steps[1], StepEntry::Known(Step::Copy));
        s.save(&path).unwrap();
        let (again, _) = Store::load(&path);
        assert_eq!(again, s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_file_is_backed_up() {
        let dir = temp_dir("bad");
        let path = dir.join("workflows.json");
        std::fs::write(&path, "not json {").unwrap();
        let (s, msg) = Store::load(&path);
        assert!(s.workflows.is_empty());
        assert!(msg.is_some_and(|m| m.contains("workflows.json.bad")));
        assert!(dir.join("workflows.json.bad").exists());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_pointing_nowhere_are_cleared() {
        let dir = temp_dir("defaults");
        let path = dir.join("workflows.json");
        std::fs::write(&path, r#"{"version":1,"workflows":[{"id":2,"name":"a","steps":[]}],"default_screen":9,"default_meeting":2}"#).unwrap();
        let (s, msg) = Store::load(&path);
        assert_eq!(msg, None);
        assert_eq!((s.default_screen, s.default_meeting), (None, Some(2)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
