//! Pure request policy: who may do what in which GUI state. No I/O, no clock reads.

use super::{Request, BUSY, JOB_BUSY, NOT_AGENTS};
use std::time::{Duration, Instant};

pub const NEEDS_CONFIRM: &str = "confirm must be true";
const MIN_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Agent,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    AskConsent,
    Refuse(&'static str),
}

pub fn is_mutating(req: &Request) -> bool {
    match req {
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::JobStatus { .. } => false,
        Request::StartRecording { .. }
        | Request::StopRecording
        | Request::OpenInEditor { .. }
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::DeleteRecording { .. } => true,
    }
}

pub fn decide(req: &Request, s: &GuiState) -> Decision {
    let locked = s.recording || s.busy;
    match req {
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::JobStatus { .. } => Decision::Run,
        Request::StartRecording { .. } if locked => Decision::Refuse(BUSY),
        Request::StartRecording { .. } => Decision::AskConsent,
        Request::StopRecording if s.busy => Decision::Refuse(BUSY),
        // Unknown origin while recording fails closed, like a user recording.
        Request::StopRecording
            if s.recording && s.current_origin != Some(Origin::Agent) && !s.can_stop_user =>
        {
            Decision::Refuse(NOT_AGENTS)
        }
        Request::StopRecording => Decision::Run,
        Request::OpenInEditor { .. } if locked => Decision::Refuse(BUSY),
        Request::OpenInEditor { .. } => Decision::Run,
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } if s.agent_job => {
            Decision::Refuse(JOB_BUSY)
        }
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } if locked || s.exporting => {
            Decision::Refuse(BUSY)
        }
        Request::ExportVideo(_) | Request::TranscribeToSrt { .. } => Decision::Run,
        Request::DeleteRecording { confirm: false, .. } => Decision::Refuse(NEEDS_CONFIRM),
        Request::DeleteRecording { name, .. } => {
            let active = s
                .active_name
                .as_deref()
                .is_some_and(|a| a.to_lowercase() == name.to_lowercase());
            if locked || s.exporting || s.agent_job || active {
                Decision::Refuse(BUSY)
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
            for o in [None, Some(Origin::User), Some(Origin::Agent)] {
                for can in [false, true] {
                    for an in [None, Some("a.mp4"), Some("A.MP4"), Some("b.mp4")] {
                        v.push(GuiState {
                            recording: bits & 1 != 0,
                            busy: bits & 2 != 0,
                            exporting: bits & 4 != 0,
                            agent_job: bits & 8 != 0,
                            current_origin: o,
                            can_stop_user: can,
                            active_name: an.map(String::from),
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
        assert_eq!(
            decide(&start(), &GuiState { exporting: true, ..idle() }),
            Decision::AskConsent
        );
        assert_eq!(decide(&start(), &idle()), Decision::AskConsent);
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

    #[test]
    fn open_in_editor_refused_while_locked() {
        assert_eq!(decide(&open(), &idle()), Decision::Run);
        assert_eq!(decide(&open(), &GuiState { exporting: true, ..idle() }), Decision::Run);
        for s in [
            GuiState { recording: true, ..idle() },
            GuiState { busy: true, ..idle() },
        ] {
            assert_eq!(decide(&open(), &s), Decision::Refuse(BUSY));
        }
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
                    | Request::JobStatus { .. } => assert_eq!(d, Decision::Run, "{r:?} {s:?}"),
                    Request::StartRecording { .. } => assert_eq!(
                        d,
                        if locked { Decision::Refuse(BUSY) } else { Decision::AskConsent },
                        "{s:?}"
                    ),
                    Request::StopRecording => {
                        let want = if s.busy {
                            Decision::Refuse(BUSY)
                        } else if s.recording
                            && s.current_origin != Some(Origin::Agent)
                            && !s.can_stop_user
                        {
                            Decision::Refuse(NOT_AGENTS)
                        } else {
                            Decision::Run
                        };
                        assert_eq!(d, want, "{s:?}");
                    }
                    Request::OpenInEditor { .. } => assert_eq!(
                        d,
                        if locked { Decision::Refuse(BUSY) } else { Decision::Run },
                        "{s:?}"
                    ),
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
                        assert_eq!(
                            d == Decision::AskConsent,
                            !(locked || s.exporting || s.agent_job || active),
                            "{s:?}"
                        );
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
    fn rate_limit_instances_do_not_share_state() {
        let t = Instant::now();
        let (mut a, mut b) = (RateLimit::default(), RateLimit::default());
        assert!(a.allow(t));
        assert!(b.allow(t));
    }
}
