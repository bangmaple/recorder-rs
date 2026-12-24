//! xdg-desktop-portal ScreenCast client.
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::PersistMode;
use std::os::fd::OwnedFd;
use crate::platform::linux::token_store;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Monitor,
    Window,
}

/// The portal `types` bit a kind asks the picker for (1 monitor, 2 window).
pub fn source_type(kind: SourceKind) -> SourceType {
    match kind {
        SourceKind::Monitor => SourceType::MONITOR,
        SourceKind::Window => SourceType::WINDOW,
    }
}

#[derive(Debug)]
pub struct ScreenSession {
    pub node_id: u32,
    pub fd: OwnedFd,
    pub size: (u32, u32),
    pub new_token: Option<String>,
}

const R_CANCELLED: &str = "The screen share was cancelled"; // tr
const R_TOKEN: &str = "The saved screen share permission is no longer valid"; // tr
const R_UNAVAILABLE: &str = "The screen sharing service is not available"; // tr
const R_OTHER: &str = "The screen sharing request failed"; // tr

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalError {
    Cancelled,
    TokenRejected,
    Unavailable(String),
    Other(String),
}

impl std::fmt::Display for PortalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::i18n::tr;
        match self {
            Self::Cancelled => f.write_str(&tr(R_CANCELLED)),
            Self::TokenRejected => f.write_str(&tr(R_TOKEN)),
            Self::Unavailable(d) => write!(f, "{}: {d}", tr(R_UNAVAILABLE)),
            Self::Other(d) => write!(f, "{}: {d}", tr(R_OTHER)),
        }
    }
}

impl std::error::Error for PortalError {}

pub trait PortalClient: Send {
    fn start_screen(&mut self, want: SourceKind, token: Option<String>) -> Result<ScreenSession, PortalError>;
}

#[derive(Debug)]
pub enum Acquired {
    Session { session: ScreenSession, token_rejected: bool },
    Cancelled,
    Failed(PortalError),
}

/// One screen request with the saved token. A rejected token is deleted and the request repeated once without it (the
/// picker shows again; `token_rejected` lets the caller say so); a second rejection is an error, never a loop. A
/// cancelled picker is its own outcome, not a failure. A new token replaces the saved one.
pub fn acquire_screen(client: &mut dyn PortalClient, dir: &Path, want: SourceKind) -> Acquired {
    let mut token = token_store::load(dir, want);
    let mut token_rejected = false;
    loop {
        match client.start_screen(want, token.clone()) {
            Ok(session) => {
                if let Some(t) = &session.new_token {
                    if let Err(e) = token_store::save(dir, want, t) {
                        eprintln!("recorder-rs: could not save the portal token: {e}");
                    }
                }
                return Acquired::Session { session, token_rejected };
            }
            Err(PortalError::Cancelled) => return Acquired::Cancelled,
            Err(PortalError::TokenRejected) => {
                token_store::forget(dir, want);
                if token.take().is_none() {
                    return Acquired::Failed(PortalError::TokenRejected);
                }
                token_rejected = true;
            }
            Err(e) => return Acquired::Failed(e),
        }
    }
}

/// What the portal offers, read without opening a picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalInfo {
    pub version: u32,
    /// Bit flags: 1 monitor, 2 window, 4 virtual.
    pub source_types: u32,
    /// Bit flags: 1 hidden, 2 embedded, 4 metadata.
    pub cursor_modes: u32,
}

/// The real client: blocking calls over ashpd (async-io runtime, driven by `pollster`; no tokio). Keeps the portal
/// session open until the next `start_screen` or until it is dropped, because closing it ends the PipeWire stream.
#[derive(Default)]
pub struct AshpdClient {
    session: Option<ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>>,
}

impl AshpdClient {
    pub fn new() -> Self {
        Self::default()
    }

    /// Portal version, source types and cursor modes (no picker).
    pub fn probe(&self) -> Result<PortalInfo, PortalError> {
        pollster::block_on(async {
            let sc = Screencast::new().await.map_err(map_err)?;
            let source_types = sc.available_source_types().await.map_err(map_err)?.bits();
            let cursor_modes = sc.available_cursor_modes().await.map_err(map_err)?.bits();
            Ok(PortalInfo { version: sc.version(), source_types, cursor_modes })
        })
    }

    /// Ends the portal session (and with it the stream).
    pub fn close(&mut self) {
        if let Some(s) = self.session.take() {
            let _ = pollster::block_on(s.close());
        }
    }
}

impl Drop for AshpdClient {
    fn drop(&mut self) {
        self.close();
    }
}

fn map_err(e: ashpd::Error) -> PortalError {
    use ashpd::desktop::ResponseError;
    match e {
        ashpd::Error::Response(ResponseError::Cancelled) => PortalError::Cancelled,
        ashpd::Error::PortalNotFound(_) | ashpd::Error::RequiresVersion(..) => PortalError::Unavailable(e.to_string()),
        ashpd::Error::Zbus(_) => PortalError::Unavailable(e.to_string()),
        other => PortalError::Other(other.to_string()),
    }
}

impl PortalClient for AshpdClient {
    fn start_screen(&mut self, want: SourceKind, token: Option<String>) -> Result<ScreenSession, PortalError> {
        self.close();
        let (session, out) = pollster::block_on(async {
            let sc = Screencast::new().await.map_err(map_err)?;
            let cursors = sc.available_cursor_modes().await.unwrap_or_default();
            let session = sc.create_session(Default::default()).await.map_err(map_err)?;
            let kind = source_type(want);
            let mut opts = SelectSourcesOptions::default().set_sources(kind).set_multiple(false);
            if cursors.contains(CursorMode::EMBEDDED) {
                opts = opts.set_cursor_mode(CursorMode::EMBEDDED);
            }
            if sc.version() >= 4 {
                opts = opts.set_persist_mode(PersistMode::ExplicitlyRevoked).set_restore_token(token.as_deref());
            }
            sc.select_sources(&session, opts).await.map_err(map_err)?.response().map_err(map_err)?;
            let streams = sc.start(&session, None, Default::default()).await.map_err(map_err)?.response().map_err(map_err)?;
            let stream = streams
                .streams()
                .first()
                .ok_or_else(|| PortalError::Other("the portal returned no stream".to_string()))?;
            let node_id = stream.pipe_wire_node_id();
            let size = stream.size().map(|(w, h)| (w.max(0) as u32, h.max(0) as u32)).unwrap_or((0, 0));
            let new_token = streams.restore_token().map(str::to_string);
            let fd = sc.open_pipe_wire_remote(&session, Default::default()).await.map_err(map_err)?;
            Ok::<_, PortalError>((session, ScreenSession { node_id, fd, size, new_token }))
        })?;
        self.session = Some(session);
        Ok(out)
    }
}

/// A shot through the portal; the URI is the file the desktop wrote. `true`: the desktop's own picker (region,
/// window or screen); `false`: the whole screen, with no dialog when the desktop allows it.
pub struct InteractiveShot(pub bool);

impl crate::capture::screenshot::ScreenshotPortal for InteractiveShot {
    fn screenshot(&mut self) -> Result<String, String> {
        let res = pollster::block_on(async {
            ashpd::desktop::screenshot::Screenshot::request().interactive(self.0).modal(false).send().await?.response()
        });
        match res {
            Ok(s) => Ok(s.uri().to_string()),
            Err(e) => Err(shot_error(self.0, e)),
        }
    }
}

/// The translated reason of a failed shot. With the desktop's picker up, "other" is how GNOME reports Esc.
fn shot_error(interactive: bool, e: ashpd::Error) -> String {
    use crate::capture::screenshot::{SHOT_CANCELLED, SHOT_NO_IMAGE};
    use crate::i18n::tr;
    // only the bare response: `map_err` folds real failures into `Other` too
    if interactive && matches!(e, ashpd::Error::Response(ashpd::desktop::ResponseError::Other)) {
        return tr(SHOT_CANCELLED).into_owned();
    }
    match map_err(e) {
        PortalError::Cancelled => tr(SHOT_CANCELLED).into_owned(),
        PortalError::Other(_) => tr(SHOT_NO_IMAGE).into_owned(),
        e => e.to_string(),
    }
}

#[cfg(test)]
mod shot_tests {
    use super::*;
    use crate::capture::screenshot::{SHOT_CANCELLED, SHOT_NO_IMAGE};
    use crate::i18n::tr;

    #[test]
    fn esc_in_the_desktops_picker_reads_as_a_cancel() {
        // GNOME answers Esc with response code 2 ("other"), not 1 ("cancelled")
        use ashpd::desktop::ResponseError;
        let response = ashpd::Error::Response;
        assert_eq!(shot_error(true, response(ResponseError::Other)), tr(SHOT_CANCELLED));
        assert_eq!(shot_error(true, response(ResponseError::Cancelled)), tr(SHOT_CANCELLED));
        assert_eq!(shot_error(false, response(ResponseError::Other)), tr(SHOT_NO_IMAGE));
    }

    #[test]
    fn a_real_failure_with_the_picker_up_is_not_a_cancel() {
        let failures = [
            ashpd::Error::Portal(ashpd::PortalError::NotAllowed("no".into())),
            ashpd::Error::Portal(ashpd::PortalError::Failed("broke".into())),
            ashpd::Error::IO(std::io::Error::other("io")),
            ashpd::Error::NoResponse,
            ashpd::Error::ParseError("bad"),
        ];
        for e in failures {
            let shown = format!("{e:?}");
            assert_eq!(shot_error(true, e), tr(SHOT_NO_IMAGE), "{shown}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_kind_requests_type_2() {
        assert_eq!(source_type(SourceKind::Window).bits(), 2);
        assert_eq!(source_type(SourceKind::Monitor).bits(), 1);
    }

    use crate::platform::linux::token_store;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    struct Fake {
        replies: VecDeque<Result<(u32, Option<String>), PortalError>>,
        seen: Vec<Option<String>>,
    }

    impl Fake {
        fn new(r: Vec<Result<(u32, Option<String>), PortalError>>) -> Self {
            Fake { replies: r.into(), seen: vec![] }
        }
    }

    impl PortalClient for Fake {
        fn start_screen(&mut self, _w: SourceKind, token: Option<String>) -> Result<ScreenSession, PortalError> {
            self.seen.push(token);
            let (node_id, new_token) = self.replies.pop_front().expect("unexpected extra call")?;
            let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
            Ok(ScreenSession { node_id, fd, size: (1920, 1080), new_token })
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rrs-portal-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn cancelled_is_not_an_error_state() {
        let d = scratch("cancel");
        let mut c = Fake::new(vec![Err(PortalError::Cancelled)]);
        assert!(matches!(acquire_screen(&mut c, &d, SourceKind::Monitor), Acquired::Cancelled));
        assert_eq!(token_store::load(&d, SourceKind::Monitor), None, "cancel stores nothing");
    }

    #[test]
    fn rejected_token_is_dropped_and_picker_shown() {
        let d = scratch("reject");
        token_store::save(&d, SourceKind::Monitor, "stale").unwrap();
        let mut c = Fake::new(vec![Err(PortalError::TokenRejected), Ok((7, Some("fresh".into())))]);
        match acquire_screen(&mut c, &d, SourceKind::Monitor) {
            Acquired::Session { session, token_rejected } => {
                assert_eq!(session.node_id, 7);
                assert!(token_rejected, "caller can say the picker reappeared");
            }
            other => panic!("expected a session, got {other:?}"),
        }
        assert_eq!(c.seen, vec![Some("stale".to_string()), None], "second try has no token");
        assert_eq!(token_store::load(&d, SourceKind::Monitor).as_deref(), Some("fresh"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rejection_twice_fails_without_a_loop() {
        let d = scratch("twice");
        token_store::save(&d, SourceKind::Monitor, "stale").unwrap();
        let mut c = Fake::new(vec![Err(PortalError::TokenRejected), Err(PortalError::TokenRejected)]);
        assert!(matches!(
            acquire_screen(&mut c, &d, SourceKind::Monitor),
            Acquired::Failed(PortalError::TokenRejected)
        ));
        assert_eq!(c.seen.len(), 2);
        assert_eq!(token_store::load(&d, SourceKind::Monitor), None, "the stale token is gone");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn new_token_replaces_old() {
        let d = scratch("replace");
        token_store::save(&d, SourceKind::Monitor, "old").unwrap();
        let mut c = Fake::new(vec![Ok((3, Some("new".into())))]);
        assert!(matches!(
            acquire_screen(&mut c, &d, SourceKind::Monitor),
            Acquired::Session { token_rejected: false, .. }
        ));
        assert_eq!(c.seen, vec![Some("old".to_string())]);
        assert_eq!(token_store::load(&d, SourceKind::Monitor).as_deref(), Some("new"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unavailable_portal_is_reported_and_keeps_token() {
        let d = scratch("unavail");
        token_store::save(&d, SourceKind::Monitor, "keep").unwrap();
        let mut c = Fake::new(vec![Err(PortalError::Unavailable("no portal".into()))]);
        assert!(matches!(
            acquire_screen(&mut c, &d, SourceKind::Window),
            Acquired::Failed(PortalError::Unavailable(_))
        ));
        assert_eq!(token_store::load(&d, SourceKind::Monitor).as_deref(), Some("keep"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Real-desktop spike (L2.1 step 2): `RECORDER_PORTAL=1 cargo test --lib portal_spike -- --ignored --nocapture`.
    /// Opens the GNOME picker (up to two sessions: no token, then the saved token). Reads only ids and sizes, never
    /// pixels, and uses a temp token dir that is removed at the end.
    #[test]
    #[ignore = "opens the real portal picker; set RECORDER_PORTAL=1"]
    fn portal_spike() {
        if std::env::var("RECORDER_PORTAL").as_deref() != Ok("1") {
            return;
        }
        let d = scratch("spike");
        let mut c = AshpdClient::new();
        eprintln!("probe: {:?}", c.probe());
        for round in 1..=2 {
            let t = std::time::Instant::now();
            match acquire_screen(&mut c, &d, SourceKind::Monitor) {
                Acquired::Session { session, token_rejected } => eprintln!(
                    "round {round}: node={} size={:?} new_token={} rejected={token_rejected} after {:?}",
                    session.node_id,
                    session.size,
                    session.new_token.is_some(),
                    t.elapsed()
                ),
                Acquired::Cancelled => {
                    eprintln!("round {round}: cancelled after {:?}", t.elapsed());
                    break;
                }
                Acquired::Failed(e) => {
                    eprintln!("round {round}: failed after {:?}: {e}", t.elapsed());
                    break;
                }
            }
            c.close();
        }
        eprintln!("token saved: {}", token_store::load(&d, SourceKind::Monitor).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }
}
