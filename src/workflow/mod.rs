//! After-recording workflows: an ordered list of steps the user picks for a finished recording. The steps are stored
//! as data (`store`), turned into jobs by `plan`, and run one at a time by `runner` (the work itself is in `steps`).

pub mod fonts;
pub mod narrate;
pub mod runner;
pub mod shrink;
pub mod steps;
pub mod store;
pub mod title;
pub mod trim;

use serde::{Deserialize, Serialize};

/// One step as the user set it up. Unknown step types survive a save as `StepEntry::Unknown`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    TrimIdle {
        #[serde(default = "default_keep_s")]
        keep_s: f64,
    },
    Transcribe,
    TitleCaptions {
        #[serde(default = "yes")]
        intro: bool,
        #[serde(default = "burned")]
        captions: Captions,
    },
    Shrink {
        limit_mb: u32,
    },
    /// Speaks the note into a copy of the video.
    Narrate {
        #[serde(default)]
        voice: Voice,
        /// The program of `Voice::Command`.
        #[serde(default)]
        command: String,
    },
    Copy,
    Open {
        target: OpenTarget,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Captions {
    Off,
    Burned,
    Selectable,
}

/// Who speaks a Narrate step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Voice {
    #[default]
    Off,
    /// Windows speech, macOS `say`, Linux espeak-ng.
    System,
    /// The user's program: text on stdin, the WAV path to write as its argument.
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenTarget {
    Editor,
    Player,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepEntry {
    Known(Step),
    Unknown(serde_json::Value),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workflow {
    pub id: u32,
    pub name: String,
    pub steps: Vec<StepEntry>,
}

/// What the user typed about a finished recording. Write up and upload plans extend it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub ticket: String,
    pub build: String,
    pub verdict: Option<Verdict>,
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
}

/// One unit of work the runner executes, in the fixed order `plan` returns.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    TrimIdle { keep_s: f64 },
    Transcribe,
    /// One ffmpeg pass for the title card, the captions and the size limit.
    Encode { limit_mb: Option<u32>, title: Option<TitleOpts> },
    /// After the encode: the narration is a track of its own.
    Narrate { voice: Voice, command: String, limit_mb: Option<u32> },
    Copy,
    Open(OpenTarget),
    /// A step this version does not know: the run fails with "This step needs a newer version".
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleOpts {
    pub intro: bool,
    pub captions: Captions,
}

/// Size presets offered in the set-up dialog: (name, limit in MB).
pub const PRESETS: [(&str, u32); 3] = [("Jira", 10), ("Azure DevOps", 60), ("Plane", 5)];

fn default_keep_s() -> f64 {
    3.0
}

fn yes() -> bool {
    true
}

fn burned() -> Captions {
    Captions::Burned
}

/// Jobs for a finished recording. Order is fixed whatever the list order: trim, transcribe, one encode, narrate, then
/// Copy and Open in list order (shrinking before trimming would lose the size limit). Audio-only recordings drop trim,
/// encode and narrate.
pub fn plan(steps: &[StepEntry], audio_only: bool) -> Vec<Job> {
    let mut trim = None;
    let mut transcribe = false;
    let mut limit: Option<u32> = None;
    let mut title: Option<TitleOpts> = None;
    let mut narrate = None;
    for entry in steps {
        let StepEntry::Known(step) = entry else { continue };
        match *step {
            Step::Narrate { voice, ref command } => {
                if voice != Voice::Off {
                    narrate = Some((voice, command.clone()));
                }
            }
            Step::TrimIdle { keep_s } => {
                trim.get_or_insert(keep_s.clamp(1.0, 30.0));
            }
            Step::Transcribe => transcribe = true,
            Step::TitleCaptions { intro, captions } => {
                title = Some(TitleOpts { intro, captions });
                transcribe |= captions != Captions::Off;
            }
            Step::Shrink { limit_mb } => {
                let mb = limit_mb.max(1);
                limit = Some(limit.map_or(mb, |l| l.min(mb)));
            }
            Step::Copy | Step::Open { .. } => {}
        }
    }
    let mut jobs = Vec::new();
    if let (false, Some(keep_s)) = (audio_only, trim) {
        jobs.push(Job::TrimIdle { keep_s });
    }
    if transcribe {
        jobs.push(Job::Transcribe);
    }
    if !audio_only && (limit.is_some() || title.is_some()) {
        jobs.push(Job::Encode { limit_mb: limit, title });
    }
    if let (false, Some((voice, command))) = (audio_only, narrate) {
        jobs.push(Job::Narrate { voice, command, limit_mb: limit });
    }
    for entry in steps {
        match entry {
            StepEntry::Known(Step::Copy) => jobs.push(Job::Copy),
            StepEntry::Known(Step::Open { target }) => jobs.push(Job::Open(*target)),
            StepEntry::Unknown(_) => jobs.push(Job::Unsupported),
            StepEntry::Known(_) => {}
        }
    }
    jobs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(s: Step) -> StepEntry {
        StepEntry::Known(s)
    }

    #[test]
    fn plan_orders_and_merges() {
        let list = [
            known(Step::Shrink { limit_mb: 10 }),
            known(Step::Copy),
            known(Step::TrimIdle { keep_s: 3.0 }),
            known(Step::TitleCaptions { intro: true, captions: Captions::Burned }),
            known(Step::Open { target: OpenTarget::Folder }),
        ];
        assert_eq!(
            plan(&list, false),
            vec![
                Job::TrimIdle { keep_s: 3.0 },
                Job::Transcribe,
                Job::Encode { limit_mb: Some(10), title: Some(TitleOpts { intro: true, captions: Captions::Burned }) },
                Job::Copy,
                Job::Open(OpenTarget::Folder),
            ]
        );
        let no_captions = [known(Step::TitleCaptions { intro: false, captions: Captions::Off })];
        assert_eq!(plan(&no_captions, false), vec![Job::Encode { limit_mb: None, title: Some(TitleOpts { intro: false, captions: Captions::Off }) }]);
        let audio = [known(Step::TrimIdle { keep_s: 3.0 }), known(Step::Shrink { limit_mb: 5 }), known(Step::Copy)];
        assert_eq!(plan(&audio, true), vec![Job::Copy]);
        assert_eq!(plan(&[StepEntry::Unknown(serde_json::json!({"type": "write_up"}))], false), vec![Job::Unsupported]);
    }
}
