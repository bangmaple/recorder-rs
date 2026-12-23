//! Global rate limits (behind Tailscale Serve every peer is 127.0.0.1, so there is nothing to key on).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const REQUESTS: usize = 30;
const SECOND: Duration = Duration::from_secs(1);
const FAILURES: usize = 10;
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Limits {
    /// Requests without and with a valid token, counted apart.
    requests: [VecDeque<Instant>; 2],
    failures: VecDeque<Instant>,
}

fn prune(q: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while q.front().is_some_and(|&t| now.saturating_duration_since(t) >= window) {
        q.pop_front();
    }
}

impl Limits {
    /// False = over 30 requests of this sort in the last second (refused ones are not counted). Ask after
    /// authentication: a flood without a token then never takes the budget of the owner's requests.
    pub fn request(&mut self, now: Instant, authed: bool) -> bool {
        let q = &mut self.requests[usize::from(authed)];
        prune(q, now, SECOND);
        let ok = q.len() < REQUESTS;
        if ok {
            q.push_back(now);
        }
        ok
    }

    pub fn auth_failed(&mut self, now: Instant) {
        if self.failures.len() == FAILURES {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
    }

    /// Ten failures in the last minute. Answer 429 only to requests that did not authenticate, so nobody can lock out
    /// a valid token.
    pub fn auth_blocked(&mut self, now: Instant) -> bool {
        prune(&mut self.failures, now, MINUTE);
        self.failures.len() >= FAILURES
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_eleventh_failed_auth_inside_a_minute_is_blocked() {
        let (mut l, t) = (Limits::default(), Instant::now());
        for i in 0..10 {
            let at = t + Duration::from_secs(i);
            assert!(!l.auth_blocked(at), "attempt {i}");
            l.auth_failed(at);
        }
        assert!(l.auth_blocked(t + Duration::from_secs(10)));
        assert!(l.auth_blocked(t + Duration::from_secs(59)));
        assert!(!l.auth_blocked(t + Duration::from_secs(60)), "the first failure is a minute old");
    }

    #[test]
    fn at_most_thirty_requests_a_second() {
        let (mut l, t) = (Limits::default(), Instant::now());
        for i in 0..30 {
            assert!(l.request(t, false), "request {i}");
        }
        assert!(!l.request(t, false));
        assert!(!l.request(t + Duration::from_millis(999), false));
        assert!(l.request(t + Duration::from_secs(1), false), "refused requests do not count");
    }

    #[test]
    fn a_flood_without_a_token_leaves_the_owner_alone() {
        let (mut l, t) = (Limits::default(), Instant::now());
        while l.request(t, false) {}
        for i in 0..30 {
            assert!(l.request(t, true), "authenticated request {i}");
        }
        assert!(!l.request(t, true), "authenticated requests have their own 30 a second");
    }
}
