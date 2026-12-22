//! A recorder that captures nothing, for tests of any front end that drive start/stop without GPU or devices.
//! Compiled always (other crates' tests use it), hidden from the docs.

use super::{Host, Rec, StartFn};
use crate::engine::Recorder;
use crate::settings::Settings;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

static N: AtomicUsize = AtomicUsize::new(0);

/// A unique temp folder, removed on drop.
pub struct TempDir(pub PathBuf);
impl TempDir {
    pub fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("rec-{tag}-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Start/stop counters; the last clone also removes the App's recording folder.
#[derive(Clone, Default)]
pub struct Counts {
    starts: Arc<AtomicUsize>,
    stops: Arc<AtomicUsize>,
    pub dir: Option<Arc<TempDir>>,
    last: Arc<Mutex<Option<Settings>>>,
}
impl Counts {
    pub fn last_settings(&self) -> Option<Settings> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn starts(&self) -> usize {
        self.starts.load(SeqCst)
    }
    pub fn stops(&self) -> usize {
        self.stops.load(SeqCst)
    }
}

struct Fake(Arc<AtomicUsize>, Option<&'static str>);
impl Recorder for Fake {
    fn stop(self: Box<Self>) -> Result<(), String> {
        self.0.fetch_add(1, SeqCst);
        self.1.map_or(Ok(()), |e| Err(e.to_string()))
    }
    fn alive(&self) -> bool {
        true
    }
    fn info(&self) -> String {
        "fake".into()
    }
    fn pause(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Never writes settings.json.
pub fn no_persist(_: &dyn Host) -> Result<bool, String> {
    Ok(false)
}

pub fn engine() -> (StartFn, Counts) {
    let c = Counts::default();
    let cc = c.clone();
    let start: StartFn = Arc::new(move |s, _| {
        cc.starts.fetch_add(1, SeqCst);
        *cc.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
        Ok(Box::new(Fake(cc.stops.clone(), None)) as Rec)
    });
    (start, c)
}

/// An engine that fails to start (`start_err`) or whose stop fails (`stop_err`) with the given message.
pub fn failing_engine(start_err: Option<&'static str>, stop_err: Option<&'static str>) -> StartFn {
    Arc::new(move |_, _| match start_err {
        Some(e) => Err(e.to_string()),
        None => Ok(Box::new(Fake(Arc::default(), stop_err)) as Rec),
    })
}
