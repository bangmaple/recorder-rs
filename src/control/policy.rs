//! Pure request policy: who may do what in which GUI state. No I/O, no clock reads.

use super::{Caller, Request, BAD_MAX_SECONDS, BUSY, JOB_BUSY, MAX_SECONDS, NOT_AGENTS};
use crate::settings::{AudioSource, Settings};
use std::time::{Duration, Instant};

pub const NEEDS_CONFIRM: &str = "confirm must be true";
pub const EDITOR_DIRTY: &str = "The recording has unsaved edits in the editor";
pub const IN_EDITOR: &str = "The recording is open in the editor";
const MIN_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Agent,
    /// Started from the meeting prompt (or auto-start); agents treat it like a user recording.
    Meeting,
    /// Started from the Games page; agents treat it like a user recording.
    Game,
    /// Started from a paired phone; agents treat it like a user recording.
    Remote,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuiState {
    pub recording: bool,
    pub busy: bool,
    pub exporting: bool,
    pub agent_job: bool,
    pub current_origin: Option<Origin>,
    pub can_stop_user: bool,
    pub active_name: Option<String>,
    pub editor_dirty: bool,
    pub editor_name: Option<String>,
    /// File name of EVERY clip the editor session holds (not only the selected one).
    pub editor_clips: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    AskConsent,
    Refuse(&'static str),
}

/// Same-file test for names that should already be `names::resolve` canonical file
/// names; this only absorbs Windows aliases (case, trailing dots/spaces, `\\?\`
/// prefix, directory part). Callers must still pass resolved names.
pub fn same_file_name(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let last = s.rsplit(['\\', '/']).next().unwrap_or("");
        last.trim_end_matches(['.', ' ']).to_lowercase()
    }
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

pub fn is_mutating(req: &Request) -> bool {
    match req {
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::JobStatus { .. }
        | Request::GetSettings => false,
        Request::StartRecording { .. }
        | Request::StopRecording
        | Request::OpenInEditor { .. }
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::DeleteRecording { .. }
        | Request::SetSettings(_) => true,
    }
}

pub const AGENT_NO_PAUSE: &str = "Recordings started by an agent cannot be paused"; // tr
pub const GAME_NO_PAUSE: &str = "Game recordings cannot be paused"; // tr
pub const UNKNOWN_NO_PAUSE: &str = "Who started this recording is unknown; it cannot be paused"; // tr

/// Agents asked for a continuous recording (`max_seconds` is wall clock); game continuation files would collide with parts.
pub fn can_pause(origin: Origin) -> Result<(), &'static str> {
    match origin {
        Origin::Agent => Err(AGENT_NO_PAUSE),
        Origin::Game => Err(GAME_NO_PAUSE),
        Origin::User | Origin::Meeting | Origin::Remote => Ok(()),
    }
}

pub const REMOTE_NO_START: &str = "This phone may not start recording; allow it on the PC";
pub const NOT_REMOTE: &str = "Not available from a phone";

/// What `caller` may do with `req`. `now` is the live settings (what a settings change is compared with).
pub fn decide_for(c: &Caller, req: &Request, s: &GuiState, now: &Settings) -> Decision {
    match c {
        Caller::Agent => agent(req, s, now),
        Caller::Remote { may_start, .. } => remote(*may_start, req, s, now),
    }
}

/// The agent's case without the settings at hand: any change that captures counts as new, so it is asked about.
pub fn decide(req: &Request, s: &GuiState) -> Decision {
    agent(req, s, &Settings { audio: AudioSource::None, webcam: false, ..Settings::default() })
}

/// The paired phone is the owner's own: no dialog, but starting (and turning capture on) needs the right given at the
/// PC, and nothing that reads, opens, exports or deletes a file is offered.
fn remote(may_start: bool, req: &Request, s: &GuiState, now: &Settings) -> Decision {
    let locked = s.recording || s.busy;
    match req {
        Request::Status | Request::ListRecordings { .. } | Request::GetSettings => Decision::Run,
        Request::StopRecording if s.busy => Decision::Refuse(BUSY),
        Request::StopRecording => Decision::Run,
        Request::StartRecording { .. } if !may_start => Decision::Refuse(REMOTE_NO_START),
        Request::StartRecording { max_seconds: Some(n), .. } if *n == 0 || *n > MAX_SECONDS => Decision::Refuse(BAD_MAX_SECONDS),
        Request::StartRecording { .. } if locked || s.exporting || s.agent_job => Decision::Refuse(BUSY),
        Request::StartRecording { .. } => Decision::Run,
        Request::SetSettings(_) if locked || s.exporting => Decision::Refuse(BUSY),
        Request::SetSettings(p) if p.enables_capture(now) && !may_start => Decision::Refuse(REMOTE_NO_START),
        Request::SetSettings(_) => Decision::Run,
        Request::GetRecordingInfo { .. }
        | Request::OpenInEditor { .. }
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::JobStatus { .. }
        | Request::DeleteRecording { .. } => Decision::Refuse(NOT_REMOTE),
    }
}

fn agent(req: &Request, s: &GuiState, now: &Settings) -> Decision {
    let locked = s.recording || s.busy;
    match req {
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::JobStatus { .. } => Decision::Run,
        // The pipe is the trust boundary: the client's schema check is not enough.
        Request::StartRecording { max_seconds: Some(n), .. } if *n == 0 || *n > MAX_SECONDS => {
            Decision::Refuse(BAD_MAX_SECONDS)
        }
        // an export (editor or agent) owns CPU/GPU: a capture started now would drop frames and the export would stall
        Request::StartRecording { .. } if locked || s.exporting || s.agent_job => Decision::Refuse(BUSY),
        Request::StartRecording { .. } => Decision::AskConsent,
        Request::StopRecording if s.busy => Decision::Refuse(BUSY),
        // Unknown origin while recording fails closed, like a user recording.
        Request::StopRecording
            if s.recording && s.current_origin != Some(Origin::Agent) && !s.can_stop_user =>
        {
            Decision::Refuse(NOT_AGENTS)
        }
        Request::StopRecording => Decision::Run,
        Request::OpenInEditor { .. } if locked || s.exporting || s.agent_job => {
            Decision::Refuse(BUSY)
        }
        Request::OpenInEditor { .. } if s.editor_dirty => Decision::AskConsent,
        Request::OpenInEditor { .. } => Decision::Run,
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } if s.agent_job => {
            Decision::Refuse(JOB_BUSY)
        }
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } if locked || s.exporting => {
            Decision::Refuse(BUSY)
        }
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } => Decision::Run,
        Request::GetSettings => Decision::Run,
        Request::SetSettings(_) if locked || s.exporting => Decision::Refuse(BUSY),
        Request::SetSettings(p) if p.enables_capture(now) => Decision::AskConsent,
        Request::SetSettings(_) => Decision::Run,
        Request::DeleteRecording { confirm: false, .. } => Decision::Refuse(NEEDS_CONFIRM),
        Request::DeleteRecording { name, .. } => {
            let same = |o: &Option<String>| o.as_deref().is_some_and(|a| same_file_name(a, name));
            if locked || s.exporting || s.agent_job || same(&s.active_name) {
                Decision::Refuse(BUSY)
            } else if s.editor_dirty && same(&s.editor_name) {
                Decision::Refuse(EDITOR_DIRTY)
            } else if same(&s.editor_name) || s.editor_clips.iter().any(|c| same_file_name(c, name)) {
                Decision::Refuse(IN_EDITOR)
            } else {
                Decision::AskConsent
            }
        }
    }
}

/// Global 1-per-second limiter for mutating calls. The caller decides which
/// calls count; only an allowed call moves the window.
#[derive(Debug, Default)]
pub struct RateLimit {
    last: Option<Instant>,
}

impl RateLimit {
    pub fn allow(&mut self, now: Instant) -> bool {
        match self.last {
            Some(last) if now < last => {
                // Clock went backwards: deny this call but restart the window here,
                // so there is no bypass and no lockout until the old time returns.
                self.last = Some(now);
                false
            }
            Some(last) if now.saturating_duration_since(last) < MIN_GAP => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn can_pause_by_origin() {
        use super::*;
        assert_eq!(can_pause(Origin::User), Ok(()));
        assert_eq!(can_pause(Origin::Meeting), Ok(()));
        assert_eq!(can_pause(Origin::Agent), Err("Recordings started by an agent cannot be paused"));
        assert_eq!(can_pause(Origin::Game), Err("Game recordings cannot be paused"));
    }

    use super::*;
    use crate::control::{AudioArg, Cut, ExportArgs};

    fn args(n: &str) -> ExportArgs {
        ExportArgs {
            name: n.into(),
            cuts: vec![Cut { start_s: 0.0, end_s: 1.0 }],
            join: vec![],
            fps: None,
            height: None,
            subtitles: None,
            out_name: None,
        }
    }
    fn idle() -> GuiState {
        GuiState::default()
    }
    fn start() -> Request {
        Request::StartRecording { audio: Some(AudioArg::Mic), max_seconds: None }
    }
    fn export() -> Request {
        Request::ExportVideo(args("a.mp4"))
    }
    fn transcribe() -> Request {
        Request::TranscribeToSrt { name: "a.mp4".into(), language: "en".into() }
    }
    fn del(name: &str, confirm: bool) -> Request {
        Request::DeleteRecording { name: name.into(), confirm }
    }
    fn open() -> Request {
        Request::OpenInEditor { name: "a.mp4".into() }
    }
    fn all_requests() -> Vec<Request> {
        vec![
            Request::Status,
            Request::ListRecordings { limit: None },
            Request::GetRecordingInfo { name: "a.mp4".into() },
            start(),
            Request::StopRecording,
            open(),
            export(),
            transcribe(),
            Request::JobStatus { id: 1 },
            del("a.mp4", true),
        ]
    }
    /// Every combination of the state fields, active_name in {none, same, other}.
    fn grid() -> Vec<GuiState> {
        let mut v = vec![];
        for bits in 0..16u8 {
            for o in [None, Some(Origin::User), Some(Origin::Agent), Some(Origin::Meeting), Some(Origin::Game)] {
                for can in [false, true] {
                    for (an, en, dirty, clips) in [
                        (None, None, false, &[][..]),
                        (Some("a.mp4"), None, false, &[][..]),
                        (Some("A.MP4"), Some("b.mp4"), true, &[][..]),
                        (Some("b.mp4"), Some("a.mp4"), false, &[][..]),
                        (None, Some("A.mp4"), true, &[][..]),
                        (None, Some("a.mp4"), false, &[][..]),
                        // the file is a clip that is not the selected one
                        (None, Some("b.mp4"), false, &["b.mp4", "A.mp4"][..]),
                        (None, Some("b.mp4"), true, &["b.mp4", "a.mp4."][..]),
                        (None, Some("b.mp4"), false, &["b.mp4", "c.mp4"][..]),
                    ] {
                        v.push(GuiState {
                            recording: bits & 1 != 0,
                            busy: bits & 2 != 0,
                            exporting: bits & 4 != 0,
                            agent_job: bits & 8 != 0,
                            current_origin: o,
                            can_stop_user: can,
                            active_name: an.map(String::from),
                            editor_dirty: dirty,
                            editor_name: en.map(String::from),
                            editor_clips: clips.iter().map(|c| c.to_string()).collect(),
                        });
                    }
                }
            }
        }
        v
    }

    #[test]
    fn policy_refuses_start_while_busy() {
        for s in [
            GuiState { recording: true, ..idle() },
            GuiState { busy: true, ..idle() },
        ] {
            assert_eq!(decide(&start(), &s), Decision::Refuse(BUSY));
        }
        for s in [
            GuiState { exporting: true, ..idle() },
            GuiState { agent_job: true, ..idle() },
        ] {
            assert_eq!(decide(&start(), &s), Decision::Refuse(BUSY));
        }
        assert_eq!(decide(&start(), &idle()), Decision::AskConsent);
    }

    #[test]
    fn max_seconds_bounds() {
        let with = |m| Request::StartRecording { audio: None, max_seconds: m };
        for m in [None, Some(1), Some(MAX_SECONDS)] {
            assert_eq!(decide(&with(m), &idle()), Decision::AskConsent, "{m:?}");
        }
        for m in [Some(0), Some(MAX_SECONDS + 1), Some(u32::MAX)] {
            assert_eq!(decide(&with(m), &idle()), Decision::Refuse(BAD_MAX_SECONDS), "{m:?}");
        }
        assert_eq!(MAX_SECONDS, 14_400);
    }

    #[test]
    fn stop_only_agent_recordings() {
        let user = GuiState {
            recording: true,
            current_origin: Some(Origin::User),
            ..idle()
        };
        assert_eq!(decide(&Request::StopRecording, &user), Decision::Refuse(NOT_AGENTS));
        let unknown = GuiState { current_origin: None, ..user.clone() };
        assert_eq!(decide(&Request::StopRecording, &unknown), Decision::Refuse(NOT_AGENTS));
        let allowed = GuiState { can_stop_user: true, ..user.clone() };
        assert_eq!(decide(&Request::StopRecording, &allowed), Decision::Run);
        let agent = GuiState { current_origin: Some(Origin::Agent), ..user.clone() };
        assert_eq!(decide(&Request::StopRecording, &agent), Decision::Run);
        let stopping = GuiState { busy: true, ..agent };
        assert_eq!(decide(&Request::StopRecording, &stopping), Decision::Refuse(BUSY));
    }

    #[test]
    fn jobs_need_idle_and_one_slot() {
        for ex in [export(), transcribe()] {
            assert_eq!(
                decide(&ex, &GuiState { agent_job: true, ..idle() }),
                Decision::Refuse(JOB_BUSY)
            );
            for s in [
                GuiState { exporting: true, ..idle() },
                GuiState { recording: true, ..idle() },
                GuiState { busy: true, ..idle() },
            ] {
                assert_eq!(decide(&ex, &s), Decision::Refuse(BUSY));
            }
            assert_eq!(decide(&ex, &idle()), Decision::Run);
        }
    }

    #[test]
    fn delete_rules() {
        assert_eq!(decide(&del("a.mp4", true), &idle()), Decision::AskConsent);
        assert_eq!(decide(&del("a.mp4", false), &idle()), Decision::Refuse(NEEDS_CONFIRM));
        let active = GuiState { active_name: Some("a.mp4".into()), ..idle() };
        assert_eq!(decide(&del("a.mp4", true), &active), Decision::Refuse(BUSY));
        assert_eq!(decide(&del("A.MP4", true), &active), Decision::Refuse(BUSY));
        assert_eq!(decide(&del("b.mp4", true), &active), Decision::AskConsent);
        for s in [
            GuiState { recording: true, ..idle() },
            GuiState { busy: true, ..idle() },
            GuiState { exporting: true, ..idle() },
            GuiState { agent_job: true, ..idle() },
        ] {
            assert_eq!(decide(&del("b.mp4", true), &s), Decision::Refuse(BUSY));
        }
    }

    fn st(flags: &str) -> GuiState {
        GuiState {
            recording: flags.contains('r'),
            busy: flags.contains('b'),
            exporting: flags.contains('x'),
            agent_job: flags.contains('j'),
            editor_dirty: flags.contains('d'),
            ..idle()
        }
    }

    #[test]
    fn open_in_editor_expected_table() {
        use Decision::*;
        let mut rows: Vec<(String, Decision)> = vec![
            ("".into(), Run),
            ("d".into(), AskConsent),
            ("x".into(), Refuse(BUSY)),
            ("xd".into(), Refuse(BUSY)),
            ("j".into(), Refuse(BUSY)),
            ("jd".into(), Refuse(BUSY)),
            ("xj".into(), Refuse(BUSY)),
            ("xjd".into(), Refuse(BUSY)),
        ];
        for pre in ["r", "b", "rb"] {
            for suf in ["", "d", "x", "xd", "j", "jd", "xj", "xjd"] {
                rows.push((format!("{pre}{suf}"), Refuse(BUSY)));
            }
        }
        assert_eq!(rows.len(), 32);
        for (f, want) in rows {
            assert_eq!(decide(&open(), &st(&f)), want, "flags {f:?}");
        }
    }

    #[test]
    fn start_expected_table() {
        use Decision::*;
        let rows = [
            ("", AskConsent),
            ("r", Refuse(BUSY)),
            ("b", Refuse(BUSY)),
            ("rb", Refuse(BUSY)),
            ("x", Refuse(BUSY)),
            ("j", Refuse(BUSY)),
            ("d", AskConsent),
            ("xjd", Refuse(BUSY)),
        ];
        for (f, want) in rows {
            assert_eq!(decide(&start(), &st(f)), want, "flags {f:?}");
        }
    }

    #[test]
    fn stop_expected_table() {
        use Decision::*;
        use Origin::*;
        // (recording, busy, origin, can_stop_user, expected)
        let rows: [(bool, bool, Option<Origin>, bool, Decision); 32] = [
            (false, false, None, false, Run),
            (false, false, None, true, Run),
            (false, false, Some(User), false, Run),
            (false, false, Some(User), true, Run),
            (false, false, Some(Agent), false, Run),
            (false, false, Some(Agent), true, Run),
            (true, false, None, false, Refuse(NOT_AGENTS)),
            (true, false, None, true, Run),
            (true, false, Some(User), false, Refuse(NOT_AGENTS)),
            (true, false, Some(User), true, Run),
            (true, false, Some(Agent), false, Run),
            (true, false, Some(Agent), true, Run),
            (false, true, None, false, Refuse(BUSY)),
            (false, true, None, true, Refuse(BUSY)),
            (false, true, Some(User), false, Refuse(BUSY)),
            (false, true, Some(User), true, Refuse(BUSY)),
            (false, true, Some(Agent), false, Refuse(BUSY)),
            (false, true, Some(Agent), true, Refuse(BUSY)),
            (true, true, None, false, Refuse(BUSY)),
            (true, true, None, true, Refuse(BUSY)),
            (true, true, Some(User), false, Refuse(BUSY)),
            (true, true, Some(User), true, Refuse(BUSY)),
            (true, true, Some(Agent), false, Refuse(BUSY)),
            (true, true, Some(Agent), true, Refuse(BUSY)),
            (false, false, Some(Game), false, Run),
            (false, false, Some(Game), true, Run),
            (true, false, Some(Game), false, Refuse(NOT_AGENTS)),
            (true, false, Some(Game), true, Run),
            (false, true, Some(Game), false, Refuse(BUSY)),
            (false, true, Some(Game), true, Refuse(BUSY)),
            (true, true, Some(Game), false, Refuse(BUSY)),
            (true, true, Some(Game), true, Refuse(BUSY)),
        ];
        for s in grid() {
            for (rec, busy, o, can, want) in rows {
                let s = GuiState {
                    recording: rec,
                    busy,
                    current_origin: o,
                    can_stop_user: can,
                    ..s.clone()
                };
                assert_eq!(decide(&Request::StopRecording, &s), want, "{s:?}");
            }
        }
    }

    #[test]
    fn agent_stops_a_meeting_recording_only_with_can_stop_user() {
        let s = GuiState { recording: true, current_origin: Some(Origin::Meeting), ..GuiState::default() };
        assert_eq!(decide(&Request::StopRecording, &s), Decision::Refuse(NOT_AGENTS));
        let s = GuiState { can_stop_user: true, ..s };
        assert_eq!(decide(&Request::StopRecording, &s), Decision::Run);
    }

    #[test]
    fn agent_stops_a_game_recording_only_with_can_stop_user() {
        let s = GuiState { recording: true, current_origin: Some(Origin::Game), ..GuiState::default() };
        assert_eq!(decide(&Request::StopRecording, &s), Decision::Refuse(NOT_AGENTS));
        let s = GuiState { can_stop_user: true, ..s };
        assert_eq!(decide(&Request::StopRecording, &s), Decision::Run);
    }

    #[test]
    fn same_file_name_aliases() {
        for (a, b) in [
            ("x.mp4", "X.MP4"),
            ("x.mp4.", "x.mp4"),
            ("x.mp4 ", "x.mp4"),
            ("x.mp4. . ", "x.mp4"),
            (r"\\?\C:\v\X.MP4", "x.mp4"),
            (r"C:\v\x.mp4", "x.mp4"),
            ("v/x.mp4", "x.mp4"),
            ("\u{c9}.mp4", "\u{e9}.mp4"),
        ] {
            assert!(same_file_name(a, b), "{a:?} {b:?}");
            assert!(same_file_name(b, a), "{b:?} {a:?}");
        }
        for (a, b) in [
            ("x.mp4", "y.mp4"),
            ("x.mp4", "x.mp4.bak"),
            ("", ""),
            ("..", ".."),
            (" ", "."),
            (r"v\", "x.mp4"),
            ("ax.mp4", "x.mp4"),
        ] {
            assert!(!same_file_name(a, b), "{a:?} {b:?}");
        }
    }

    #[test]
    fn delete_active_name_uses_aliases() {
        let s = GuiState { active_name: Some("x.mp4".into()), ..idle() };
        for n in ["X.MP4", "x.mp4.", "x.mp4 ", r"\\?\C:\v\X.MP4"] {
            assert_eq!(decide(&del(n, true), &s), Decision::Refuse(BUSY), "{n:?}");
        }
    }

    #[test]
    fn delete_of_editor_file() {
        let s = GuiState { editor_name: Some("x.mp4".into()), ..idle() };
        assert_eq!(decide(&del("X.mp4.", true), &s), Decision::Refuse(IN_EDITOR), "open in the editor, clean or not");
        assert_eq!(decide(&del("y.mp4", true), &s), Decision::AskConsent);
        let dirty = GuiState { editor_dirty: true, ..s.clone() };
        assert_eq!(decide(&del("X.mp4.", true), &dirty), Decision::Refuse(EDITOR_DIRTY));
        assert_eq!(decide(&del("y.mp4", true), &dirty), Decision::AskConsent);
        let busy = GuiState { recording: true, ..dirty };
        assert_eq!(decide(&del("x.mp4", true), &busy), Decision::Refuse(BUSY));
        let no_confirm = GuiState { editor_dirty: true, ..s };
        assert_eq!(decide(&del("x.mp4", false), &no_confirm), Decision::Refuse(NEEDS_CONFIRM));
    }

    #[test]
    fn matrix_invariants_over_every_state() {
        for s in grid() {
            for r in all_requests() {
                let d = decide(&r, &s);
                assert_eq!(d, decide(&r, &s), "pure");
                let locked = s.recording || s.busy;
                match &r {
                    Request::Status
                    | Request::ListRecordings { .. }
                    | Request::GetRecordingInfo { .. }
                    | Request::JobStatus { .. }
                    | Request::GetSettings => assert_eq!(d, Decision::Run, "{r:?} {s:?}"),
                    Request::SetSettings(_) => {}
                    // start/stop/open: hand-written *_expected_table tests
                    Request::StartRecording { .. }
                    | Request::StopRecording
                    | Request::OpenInEditor { .. } => {}
                    Request::ExportVideo(_) | Request::TranscribeToSrt { .. } => {
                        assert_ne!(d, Decision::AskConsent);
                        assert_eq!(
                            d == Decision::Run,
                            !(locked || s.exporting || s.agent_job),
                            "{s:?}"
                        );
                        if s.agent_job {
                            assert_eq!(d, Decision::Refuse(JOB_BUSY));
                        }
                    }
                    Request::DeleteRecording { .. } => {
                        let active = s
                            .active_name
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case("a.mp4"));
                        let editor = s
                            .editor_name
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case("a.mp4"));
                        let clip = s.editor_clips.iter().any(|c| c.trim_end_matches('.').eq_ignore_ascii_case("a.mp4"));
                        let want = if locked || s.exporting || s.agent_job || active {
                            Decision::Refuse(BUSY)
                        } else if editor && s.editor_dirty {
                            Decision::Refuse(EDITOR_DIRTY)
                        } else if editor || clip {
                            Decision::Refuse(IN_EDITOR)
                        } else {
                            Decision::AskConsent
                        };
                        assert_eq!(d, want, "{s:?}");
                        assert_ne!(d, Decision::Run, "delete never runs without consent");
                    }
                }
            }
        }
    }

    #[test]
    fn consent_is_always_required_for_start_and_delete() {
        for s in grid() {
            assert_ne!(decide(&start(), &s), Decision::Run);
            assert_ne!(decide(&del("a.mp4", true), &s), Decision::Run);
        }
    }

    #[test]
    fn can_stop_user_never_widens_anything_but_stop() {
        for s in grid() {
            let wide = GuiState { can_stop_user: true, ..s.clone() };
            for r in all_requests() {
                if r != Request::StopRecording {
                    assert_eq!(decide(&r, &s), decide(&r, &wide), "{r:?}");
                }
            }
        }
    }

    #[test]
    fn is_mutating_table() {
        let want = [false, false, false, true, true, true, true, true, false, true];
        for (r, w) in all_requests().iter().zip(want) {
            assert_eq!(is_mutating(r), w, "{r:?}");
        }
    }

    #[test]
    fn rate_limit_one_per_second() {
        let t = Instant::now();
        let mut r = RateLimit::default();
        assert!(r.allow(t));
        assert!(!r.allow(t));
        assert!(!r.allow(t + Duration::from_millis(999)));
        assert!(r.allow(t + Duration::from_secs(1)));
        assert!(!r.allow(t + Duration::from_millis(1999)));
        assert!(r.allow(t + Duration::from_secs(2)));
    }

    #[test]
    fn denied_calls_do_not_extend_the_window() {
        let t = Instant::now();
        let mut r = RateLimit::default();
        assert!(r.allow(t));
        for ms in [100, 400, 900] {
            assert!(!r.allow(t + Duration::from_millis(ms)));
        }
        assert!(r.allow(t + Duration::from_secs(1)));
    }

    #[test]
    fn rate_limit_clock_backwards_is_safe() {
        let t = Instant::now() + Duration::from_secs(100);
        let mut r = RateLimit::default();
        assert!(r.allow(t));
        let back = t - Duration::from_secs(50);
        assert!(!r.allow(back), "no bypass");
        assert!(!r.allow(back + Duration::from_millis(999)));
        assert!(r.allow(back + Duration::from_secs(1)), "no lockout until old time");
    }

    #[test]
    // A second RateLimit would silently reset the window; the GUI must own exactly one.
    fn separate_rate_limit_instances_are_independent_so_one_global_instance_is_required() {
        let t = Instant::now();
        let (mut a, mut b) = (RateLimit::default(), RateLimit::default());
        assert!(a.allow(t));
        assert!(b.allow(t));
    }

    fn patch(v: serde_json::Value) -> Request {
        Request::SetSettings(serde_json::from_value(v).unwrap())
    }

    fn quiet() -> Settings {
        Settings { audio: AudioSource::System, webcam: false, ..Settings::default() }
    }

    /// Every request, against every state, for an agent and for a phone with and without the right to start.
    #[test]
    fn decide_for_table() {
        use Decision::{AskConsent as Ask, Refuse as No, Run};
        let states = [
            ("idle", GuiState::default()),
            ("recording", GuiState { recording: true, current_origin: Some(Origin::User), ..GuiState::default() }),
            ("busy", GuiState { busy: true, ..GuiState::default() }),
            ("exporting", GuiState { exporting: true, ..GuiState::default() }),
        ];
        let (nr, ns) = (No(NOT_REMOTE), No(REMOTE_NO_START));
        let (b, run4) = (No(BUSY), [Run; 4]);
        // request, then per state: agent, phone that may start, phone that may not
        let rows: Vec<(Request, [Decision; 4], [Decision; 4], [Decision; 4])> = vec![
            (Request::Status, run4, run4, run4),
            (Request::ListRecordings { limit: None }, run4, run4, run4),
            (Request::GetSettings, run4, run4, run4),
            (Request::GetRecordingInfo { name: "a.mp4".into() }, run4, [nr; 4], [nr; 4]),
            (Request::JobStatus { id: 1 }, run4, [nr; 4], [nr; 4]),
            (start(), [Ask, b, b, b], [Run, b, b, b], [ns; 4]),
            (Request::StopRecording, [Run, No(NOT_AGENTS), b, Run], [Run, Run, b, Run], [Run, Run, b, Run]),
            (open(), [Run, b, b, b], [nr; 4], [nr; 4]),
            (export(), [Run, b, b, b], [nr; 4], [nr; 4]),
            (transcribe(), [Run, b, b, b], [nr; 4], [nr; 4]),
            (del("a.mp4", true), [Ask, b, b, b], [nr; 4], [nr; 4]),
            (patch(serde_json::json!({"fps": 30})), [Run, b, b, b], [Run, b, b, b], [Run, b, b, b]),
            (patch(serde_json::json!({"webcam": true})), [Ask, b, b, b], [Run, b, b, b], [ns, b, b, b]),
            (patch(serde_json::json!({"audio": "both"})), [Ask, b, b, b], [Run, b, b, b], [ns, b, b, b]),
        ];
        let phone = |may_start| Caller::Remote { device: "Pixel".into(), may_start };
        for (req, agent, may, may_not) in rows {
            for (i, (what, s)) in states.iter().enumerate() {
                assert_eq!(decide_for(&Caller::Agent, &req, s, &quiet()), agent[i], "agent {req:?} {what}");
                assert_eq!(decide_for(&phone(true), &req, s, &quiet()), may[i], "phone {req:?} {what}");
                assert_eq!(decide_for(&phone(false), &req, s, &quiet()), may_not[i], "phone without start {req:?} {what}");
            }
        }
    }

    #[test]
    fn a_phone_stops_any_recording_and_a_running_job_blocks_its_start() {
        let phone = Caller::Remote { device: "Pixel".into(), may_start: false };
        for o in [None, Some(Origin::User), Some(Origin::Agent), Some(Origin::Meeting), Some(Origin::Game), Some(Origin::Remote)] {
            let s = GuiState { recording: true, current_origin: o, ..GuiState::default() };
            assert_eq!(decide_for(&phone, &Request::StopRecording, &s, &quiet()), Decision::Run, "{o:?}");
        }
        let may = Caller::Remote { device: "Pixel".into(), may_start: true };
        let job = GuiState { agent_job: true, ..GuiState::default() };
        assert_eq!(decide_for(&may, &start(), &job, &quiet()), Decision::Refuse(BUSY));
        // an agent cannot stop a phone's recording unless the user allowed it
        let s = GuiState { recording: true, current_origin: Some(Origin::Remote), ..GuiState::default() };
        assert_eq!(decide(&Request::StopRecording, &s), Decision::Refuse(NOT_AGENTS));
        assert_eq!(can_pause(Origin::Remote), Ok(()));
        // without the settings at hand, anything that captures is treated as new
        assert_eq!(decide(&patch(serde_json::json!({"audio": "mic"})), &idle()), Decision::AskConsent);
    }
}
