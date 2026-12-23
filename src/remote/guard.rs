//! Pure checks on request headers, run before authentication.

use hyper::HeaderMap;

/// The request headers the checks read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Headers<'a> {
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub login: Option<&'a str>,
    /// Something in front of the listener forwarded this request.
    pub proxied: bool,
}

/// None = refuse the request: a repeated or unreadable `Host`, `Origin` or login header.
pub fn read_headers(map: &HeaderMap) -> Option<Headers<'_>> {
    let one = |name: &str| {
        let mut all = map.get_all(name).iter();
        match (all.next(), all.next()) {
            (None, _) => Some(None),
            (Some(v), None) => v.to_str().ok().map(Some),
            _ => None,
        }
    };
    let proxied = map.keys().any(|n| n.as_str().starts_with("x-forwarded-") || n.as_str() == "tailscale-funnel-request");
    Some(Headers { host: one("host")?, origin: one("origin")?, login: one("tailscale-user-login")?, proxied })
}

const LOOPBACK: [&str; 2] = ["localhost", "127.0.0.1"];

fn split_port(host: &str) -> (&str, Option<&str>) {
    host.rsplit_once(':').map_or((host, None), |(n, p)| (n, Some(p)))
}

fn is_loopback(host: &str) -> bool {
    let name = split_port(host).0;
    LOOPBACK.iter().any(|l| name.eq_ignore_ascii_case(l))
}

/// DNS rebinding check: loopback names need our port, the public (Tailscale) name may carry it.
pub fn host_ok(host: Option<&str>, public: Option<&str>, port: u16) -> bool {
    let Some(host) = host else { return false };
    let port = port.to_string();
    let (name, given) = split_port(host);
    if is_loopback(host) {
        return given == Some(port.as_str());
    }
    public.is_some_and(|p| !p.is_empty() && name.eq_ignore_ascii_case(p)) && given.is_none_or(|g| g == port)
}

/// `host` has passed `host_ok`. The page is plain http on loopback and https behind Tailscale Serve.
pub fn origin_ok(origin: Option<&str>, host: &str) -> bool {
    let Some(origin) = origin else { return true };
    let (scheme, host) = if is_loopback(host) { ("http://", host) } else { ("https://", host.strip_suffix(":443").unwrap_or(host)) };
    origin.strip_prefix(scheme).is_some_and(|rest| rest.eq_ignore_ascii_case(host))
}

/// The `Tailscale-User-Login` rule. A header must match the saved login whatever the Host. Only `/mcp` may come
/// without it, on a loopback Host and not forwarded: a tagged node or Funnel sends no login but can claim that Host.
/// With nothing saved yet any non-empty header passes (pairing, the first MCP login).
pub fn login_ok(path_is_mcp: bool, host: &str, proxied: bool, header: Option<&str>, saved: Option<&str>) -> bool {
    match header {
        Some(h) => !h.is_empty() && saved.is_none_or(|s| s == h),
        None => path_is_mcp && !proxied && is_loopback(host),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: Option<&str> = Some("pc.tail1234.ts.net");

    #[test]
    fn host_accepts_loopback_with_the_port_and_the_public_name() {
        for h in ["localhost:8765", "127.0.0.1:8765", "pc.tail1234.ts.net", "pc.tail1234.ts.net:8765", "PC.Tail1234.ts.net"] {
            assert!(host_ok(Some(h), PUBLIC, 8765), "{h}");
        }
    }

    #[test]
    fn host_refuses_everything_else() {
        for h in [
            "evil.example", "127.0.0.1.evil.example", "127.0.0.1.evil.example:8765", "0.0.0.0:8765", "0.0.0.0", "localhost", "127.0.0.1",
            "localhost:80", "localhost:8765.evil.example", "evil.example:8765", "pc.tail1234.ts.net.evil.example", "pc.tail1234.ts.net:1", "",
        ] {
            assert!(!host_ok(Some(h), PUBLIC, 8765), "{h}");
        }
        assert!(!host_ok(None, PUBLIC, 8765), "missing Host");
        assert!(!host_ok(Some("pc.tail1234.ts.net"), None, 8765), "no public name set");
        assert!(!host_ok(Some(""), Some(""), 8765), "an empty public name matches nothing");
    }

    #[test]
    fn origin_accepts_none_and_the_pages_own() {
        assert!(origin_ok(None, "localhost:8765"));
        assert!(origin_ok(Some("http://localhost:8765"), "localhost:8765"));
        assert!(origin_ok(Some("http://127.0.0.1:8765"), "127.0.0.1:8765"));
        assert!(origin_ok(Some("https://pc.tail1234.ts.net"), "pc.tail1234.ts.net"));
        assert!(origin_ok(Some("https://pc.tail1234.ts.net"), "pc.tail1234.ts.net:443"));
    }

    #[test]
    fn origin_refuses_null_other_schemes_and_other_hosts() {
        for (o, h) in [
            ("null", "localhost:8765"),
            ("", "localhost:8765"),
            ("https://localhost:8765", "localhost:8765"),
            ("http://pc.tail1234.ts.net", "pc.tail1234.ts.net"),
            ("https://evil.example", "pc.tail1234.ts.net"),
            ("http://localhost:3000", "localhost:8765"),
            ("http://127.0.0.1:8765", "localhost:8765"),
            ("https://pc.tail1234.ts.net.evil.example", "pc.tail1234.ts.net"),
            ("https://pc.tail1234.ts.net/", "pc.tail1234.ts.net"),
            ("file://localhost:8765", "localhost:8765"),
        ] {
            assert!(!origin_ok(Some(o), h), "{o} on {h}");
        }
    }

    #[test]
    fn web_login_is_always_required_and_must_match() {
        for host in ["localhost:8765", "pc.tail1234.ts.net"] {
            assert!(login_ok(false, host, false, Some("me@x"), Some("me@x")));
            assert!(login_ok(false, host, false, Some("me@x"), None), "nothing saved yet: pairing");
            assert!(!login_ok(false, host, false, None, Some("me@x")), "missing");
            assert!(!login_ok(false, host, false, None, None));
            assert!(!login_ok(false, host, false, Some(""), None));
            assert!(!login_ok(false, host, false, Some("other@x"), Some("me@x")), "wrong");
        }
    }

    #[test]
    fn mcp_login_may_be_missing_on_loopback_only() {
        assert!(login_ok(true, "localhost:8765", false, None, None));
        assert!(login_ok(true, "127.0.0.1:8765", false, None, Some("me@x")));
        assert!(!login_ok(true, "pc.tail1234.ts.net", false, None, Some("me@x")));
        assert!(!login_ok(true, "pc.tail1234.ts.net", false, None, None));
        assert!(!login_ok(true, "localhost.evil.example", false, None, None));
        assert!(login_ok(true, "pc.tail1234.ts.net", false, Some("me@x"), None), "first login seen");
        assert!(login_ok(true, "pc.tail1234.ts.net", false, Some("me@x"), Some("me@x")));
        assert!(!login_ok(true, "pc.tail1234.ts.net", false, Some("other@x"), Some("me@x")));
        assert!(!login_ok(true, "localhost:8765", false, Some("other@x"), Some("me@x")), "a forwarded loopback Host is no bypass");
        assert!(!login_ok(true, "pc.tail1234.ts.net", false, Some(""), None));
    }

    fn map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (n, v) in pairs {
            m.append(hyper::header::HeaderName::from_bytes(n.as_bytes()).unwrap(), v.parse().unwrap());
        }
        m
    }

    #[test]
    fn a_forwarded_request_never_passes_without_a_login() {
        // a tagged node or Funnel sends no login header and may claim a loopback Host
        for name in ["X-Forwarded-For", "X-Forwarded-Host", "X-Forwarded-Proto", "X-Forwarded-Anything", "Tailscale-Funnel-Request"] {
            let m = map(&[("Host", "localhost:8765"), (name, "1")]);
            let h = read_headers(&m).unwrap();
            assert!(h.proxied, "{name}");
            assert!(!login_ok(true, "localhost:8765", h.proxied, h.login, None), "{name}");
            assert!(!login_ok(true, "127.0.0.1:8765", h.proxied, None, Some("me@x")), "{name}");
        }
        assert!(login_ok(true, "pc.tail1234.ts.net", true, Some("me@x"), Some("me@x")), "forwarded with the owner's login");
    }

    #[test]
    fn headers_are_read_once_each() {
        let m = map(&[("Host", "localhost:8765"), ("Origin", "http://localhost:8765"), ("Tailscale-User-Login", "me@x")]);
        assert_eq!(read_headers(&m), Some(Headers { host: Some("localhost:8765"), origin: Some("http://localhost:8765"), login: Some("me@x"), proxied: false }));
        assert_eq!(read_headers(&HeaderMap::new()), Some(Headers::default()));
        for name in ["Host", "Origin", "Tailscale-User-Login"] {
            assert_eq!(read_headers(&map(&[(name, "a"), (name, "a")])), None, "duplicate {name}");
            // a value that is not text must not read as absent
            let mut m = HeaderMap::new();
            m.insert(hyper::header::HeaderName::from_bytes(name.as_bytes()).unwrap(), hyper::header::HeaderValue::from_bytes(&[0xff]).unwrap());
            assert_eq!(read_headers(&m), None, "unreadable {name}");
        }
    }
}
