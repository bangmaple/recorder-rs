use super::Ver;
use chrono::{DateTime, Utc};

pub fn parse_version(tag: &str) -> Option<Ver> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let mut next = || {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        p.parse::<u64>().ok()
    };
    let v = (next()?, next()?, next()?);
    parts.next().is_none().then_some(v)
}

pub fn is_newer(candidate: Ver, current: Ver) -> bool {
    candidate > current
}

pub fn current() -> Ver {
    parse_version(concat!("v", env!("CARGO_PKG_VERSION"))).unwrap_or((0, 0, 0))
}

pub fn due(last_check: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match last_check {
        None => true,
        Some(last) => last > now || now - last >= chrono::Duration::hours(24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_strict_tags() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("v0.0.0"), Some((0, 0, 0)));
        assert_eq!(parse_version("v10.0.100"), Some((10, 0, 100)));
        assert_eq!(parse_version("v0.1.1"), Some((0, 1, 1)));
        assert_eq!(parse_version("v10.20.30"), Some((10, 20, 30)));
        assert_eq!(parse_version("v18446744073709551615.0.0"), Some((u64::MAX, 0, 0)));
        for bad in [
            "0.2.0", "v0.2", "v0.2.0-beta", "v0.2.0+build", "v0.2.0.1", "V0.2.0", "v+1.2.3", "v1..2",
            "v1.2.3 ", " v1.2.3", "v1.2.3\n", "v 1.2.3", "", "v", "v01.2.3x", "v01.2.3", "v1.02.3", "v1.2.03", "v00.1.2", "v1.2.00", "v-1.2.3", "vx.y.z",
            "v1.2.99999999999999999999", "v18446744073709551616.0.0", "v١.٢.٣",
        ] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn newer_is_strict() {
        assert!(is_newer((0, 2, 0), (0, 1, 9)));
        assert!(is_newer((1, 0, 0), (0, 99, 99)));
        assert!(is_newer((0, 1, 1), (0, 1, 0)));
        assert!(is_newer((0, 10, 0), (0, 9, 0)));
        assert!(!is_newer((0, 1, 0), (0, 1, 0)));
        assert!(!is_newer((0, 0, 9), (0, 1, 0)));
    }

    #[test]
    fn compare_on_parsed_tags() {
        let p = |t| parse_version(t).unwrap();
        assert!(is_newer(p("v0.1.1"), p("v0.1.0")));
        assert!(!is_newer(p("v0.1.0"), p("v0.1.1")));
        assert!(is_newer(p("v0.10.0"), p("v0.9.0")));
        assert!(!is_newer(p("v0.9.0"), p("v0.10.0")), "numeric not lexical");
        assert!(is_newer(p("v1.0.0"), p("v0.99.99")));
        assert!(!is_newer(p("v1.2.3"), p("v1.2.3")));
        assert!(!is_newer(p("v0.9.9"), p("v1.0.0")), "downgrade");
        assert_eq!(parse_version("v1.2.3-rc1").map(|v| is_newer(v, (0, 0, 0))), None);
    }

    #[test]
    fn due_after_24h() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap();
        assert!(due(None, now));
        assert!(!due(Some(now - chrono::Duration::hours(23) - chrono::Duration::minutes(59)), now));
        assert!(due(Some(now - chrono::Duration::hours(24)), now));
        assert!(due(Some(now + chrono::Duration::hours(2)), now), "clock moved back: check");
    }

    #[test]
    fn current_matches_cargo() {
        assert_eq!(
            current(),
            parse_version(&format!("v{}", env!("CARGO_PKG_VERSION"))).unwrap()
        );
    }
}
