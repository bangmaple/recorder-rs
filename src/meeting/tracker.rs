use super::{Meeting, MeetingApp};
use std::time::{Duration, Instant};

const END_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Started(Meeting),
    Ended(MeetingApp),
}

pub struct Tracker {
    candidate: Option<(MeetingApp, u8)>,
    active: Option<Meeting>,
    last_seen: Option<Instant>,
}

impl Tracker {
    pub fn new() -> Self {
        Tracker { candidate: None, active: None, last_seen: None }
    }

    pub fn poll(&mut self, seen: Option<Meeting>, now: Instant) -> Option<Event> {
        if let Some(active) = &self.active {
            if seen.as_ref().is_some_and(|s| s.app == active.app) {
                self.last_seen = Some(now);
                self.active = seen;
                return None;
            }
            if now.duration_since(self.last_seen.unwrap_or(now)) > END_AFTER {
                let app = active.app;
                self.active = None;
                self.candidate = None;
                return Some(Event::Ended(app));
            }
            return None;
        }
        let Some(m) = seen else {
            self.candidate = None;
            return None;
        };
        let n = match self.candidate {
            Some((app, n)) if app == m.app => n + 1,
            _ => 1,
        };
        if n < 2 {
            self.candidate = Some((m.app, n));
            return None;
        }
        self.candidate = None;
        self.last_seen = Some(now);
        self.active = Some(m.clone());
        Some(Event::Started(m))
    }

    // An active meeting never re-emits Started, so "answered" needs no state: Ended resets everything.
    pub fn dismiss(&mut self) {}

    pub fn active(&self) -> Option<&Meeting> {
        self.active.as_ref()
    }
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(app: MeetingApp) -> Option<Meeting> {
        Some(Meeting { app, pid: 1, hwnd: None })
    }
    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }
    fn started(t: &mut Tracker, t0: Instant, app: MeetingApp) {
        assert_eq!(t.poll(m(app), at(t0, 0)), None);
        assert!(matches!(t.poll(m(app), at(t0, 2000)), Some(Event::Started(_))));
    }

    #[test]
    fn starts_after_two_polls() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 0)), None);
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 2000)), Some(Event::Started(m(MeetingApp::Zoom).unwrap())));
        assert_eq!(t.active().map(|a| a.app), Some(MeetingApp::Zoom));
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 4000)), None);
    }

    #[test]
    fn single_glitch_poll_does_not_start() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 0)), None);
        assert_eq!(t.poll(None, at(t0, 2000)), None);
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 4000)), None);
        assert_eq!(t.poll(None, at(t0, 6000)), None);
        assert!(t.active().is_none());
    }

    #[test]
    fn candidate_app_change_restarts_count() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 0)), None);
        assert_eq!(t.poll(m(MeetingApp::Teams), at(t0, 2000)), None);
        assert!(matches!(t.poll(m(MeetingApp::Teams), at(t0, 4000)), Some(Event::Started(x)) if x.app == MeetingApp::Teams));
    }

    #[test]
    fn short_release_is_ignored() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        assert_eq!(t.poll(None, at(t0, 4000)), None);
        assert_eq!(t.poll(None, at(t0, 10000)), None);
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 10000 + 2000)), None);
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 14000)), None);
    }

    #[test]
    fn repeated_flapping_never_reprompts_or_ends() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        for i in 2..60u64 {
            let seen = if i % 2 == 0 { None } else { m(MeetingApp::Zoom) };
            assert_eq!(t.poll(seen, at(t0, i * 2000)), None);
        }
    }

    #[test]
    fn ends_after_ten_seconds_of_absence() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        assert_eq!(t.poll(None, at(t0, 2000 + 10_000)), None);
        assert_eq!(t.poll(None, at(t0, 2000 + 10_100)), Some(Event::Ended(MeetingApp::Zoom)));
        assert!(t.active().is_none());
        assert_eq!(t.poll(None, at(t0, 30_000)), None);
    }

    #[test]
    fn end_counts_from_last_sighting_not_from_first_missing_poll() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, 20_000)), None);
        assert_eq!(t.poll(None, at(t0, 29_000)), None);
        assert_eq!(t.poll(None, at(t0, 30_100)), Some(Event::Ended(MeetingApp::Zoom)));
    }

    #[test]
    fn dismissed_meeting_is_not_reprompted_until_it_ends() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        t.dismiss();
        for i in 2..150u64 {
            assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, i * 2000)), None);
        }
        let end = 150 * 2000;
        assert_eq!(t.poll(None, at(t0, end + 10_100)), Some(Event::Ended(MeetingApp::Zoom)));
        let n = end + 12_000;
        assert_eq!(t.poll(m(MeetingApp::Zoom), at(t0, n)), None);
        assert!(matches!(t.poll(m(MeetingApp::Zoom), at(t0, n + 2000)), Some(Event::Started(_))));
    }

    #[test]
    fn dismiss_does_not_leak_into_next_meeting() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        t.dismiss();
        started(&mut t, t0, MeetingApp::Zoom);
    }

    #[test]
    fn restart_within_window_updates_pid_and_window_without_event() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        let new = Meeting { app: MeetingApp::Zoom, pid: 99, hwnd: Some(7) };
        assert_eq!(t.poll(Some(new.clone()), at(t0, 6000)), None);
        assert_eq!(t.active(), Some(&new));
    }

    #[test]
    fn second_app_waits_for_the_first() {
        let t0 = Instant::now();
        let mut t = Tracker::new();
        started(&mut t, t0, MeetingApp::Zoom);
        for i in 2..6u64 {
            assert_eq!(t.poll(m(MeetingApp::Teams), at(t0, i * 2000)), None);
        }
        assert_eq!(t.active().map(|a| a.app), Some(MeetingApp::Zoom));
        assert_eq!(t.poll(m(MeetingApp::Teams), at(t0, 12_000 + 10_100)), Some(Event::Ended(MeetingApp::Zoom)));
        assert_eq!(t.poll(m(MeetingApp::Teams), at(t0, 24_000)), None);
        assert!(matches!(t.poll(m(MeetingApp::Teams), at(t0, 26_000)), Some(Event::Started(x)) if x.app == MeetingApp::Teams));
    }
}
