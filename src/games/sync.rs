//! Game database freshness: when to ask, when to hint, and the Steam poster sync itself. Nothing here touches the
//! network except through the injected `Fetch`, and the UI never calls it until the user chose "Sync now".
use super::art::{sniff, ImageKind, HEAD_BYTES};
use super::net::{Fetch, NetError, API_HOSTS, IMAGE_HOSTS, MAX_IMAGE, MAX_JSON};
use super::steam_art::{get_items_url, legacy_poster_url, parse_get_items, BATCH};
use crate::settings::GameDbChoice;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const STALE_SECS: i64 = 30 * 86_400;
pub const SNOOZE_SECS: i64 = 7 * 86_400;
/// Per sync: more games without art wait for the next one.
pub const MAX_PER_SYNC: usize = 500;
pub const ART_CAP: u64 = 300 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRun {
    ShowDialog,
    Nothing,
}

fn snoozed(until: Option<i64>, now: i64) -> bool {
    // a stamp further ahead than one snooze means the clock was set ahead and corrected: expired
    until.is_some_and(|u| now < u && u - now <= SNOOZE_SECS)
}

pub fn first_run_action(choice: GameDbChoice, dismissed_until: Option<i64>, now: i64) -> FirstRun {
    if choice == GameDbChoice::Ask && !snoozed(dismissed_until, now) { FirstRun::ShowDialog } else { FirstRun::Nothing }
}

#[derive(Debug, Clone, Copy)]
pub struct HintInput {
    pub choice: GameDbChoice,
    pub last_synced: Option<i64>,
    pub dismissed_until: Option<i64>,
    pub missing_art: usize,
    pub game_running: bool,
    pub recording: bool,
    pub window_visible: bool,
    pub now: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Hidden,
    /// `days` is -1 when art was never synced.
    Stale { days: i64 },
    MissingArt { n: usize },
}

pub fn hint_state(h: &HintInput) -> Hint {
    if h.choice != GameDbChoice::Yes || h.game_running || h.recording || !h.window_visible || snoozed(h.dismissed_until, h.now) {
        return Hint::Hidden;
    }
    match h.last_synced {
        None => Hint::Stale { days: -1 },
        // a date in the future (clock moved back) counts as fresh: no stale hint
        Some(t) if t <= h.now && h.now - t >= STALE_SECS => Hint::Stale { days: (h.now - t) / 86_400 },
        _ if h.missing_art > 0 => Hint::MissingArt { n: h.missing_art },
        _ => Hint::Hidden,
    }
}

pub fn hint_text(h: &Hint) -> String {
    match *h {
        Hint::Hidden => String::new(),
        Hint::Stale { days } if days < 0 => crate::i18n::tr("Game art has not been updated yet.").into_owned(),
        Hint::Stale { days } => crate::i18n::trf("Game art was last updated {0} days ago.", &[&days]),
        Hint::MissingArt { n } => crate::i18n::trf("{0} games have no poster art.", &[&n]),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub fetched: usize,
    pub missing: usize,
    pub offline: bool,
    pub rate_limited: bool,
    pub cancelled: bool,
}

pub fn status_text(r: &SyncReport) -> String {
    if r.cancelled {
        crate::i18n::tr("Art update paused while recording").into_owned()
    } else if r.offline {
        crate::i18n::tr("You're offline. Using games and art found on this computer.").into_owned()
    } else if r.rate_limited {
        crate::i18n::tr("Steam asked us to slow down. Try again later.").into_owned()
    } else if r.missing > 0 {
        crate::i18n::trf("Updated art for {0} games · {1} still without art", &[&r.fetched, &r.missing])
    } else {
        crate::i18n::trf("Updated art for {0} games", &[&r.fetched])
    }
}

/// What a failed worker start reports: nothing was fetched, so it must look like an offline run.
pub fn spawn_failed() -> SyncReport {
    SyncReport { offline: true, ..SyncReport::default() }
}

/// Settings changes after a run: `(last_synced, dismissed_until)`. An offline, throttled or paused run keeps the old
/// date; an offline run also snoozes the hint for a day so it does not come back on every page visit.
pub fn db_after_sync(r: &SyncReport, now: i64) -> (Option<i64>, Option<i64>) {
    if r.offline {
        (None, Some(now + 86_400))
    } else if r.rate_limited || r.cancelled {
        (None, None)
    } else {
        (Some(now), None)
    }
}

pub fn dialog_text(n: usize) -> String {
    let tenths = 3 * n;
    crate::i18n::trf(
        "Sync game database & artwork now?\n\
         Recorder can look up your games online to get poster art.\n\
         • Sent: the Steam app ids of your games (up to 50 per request). Never file paths, your user name or your computer's name.\n\
         • From: Steam's public store service (api.steampowered.com) and its image servers (steamstatic.com).\n\
         • Size: about 0.3 MB per game without art on this computer ({0} games: about {1}.{2} MB).\n\
         Epic games keep their icon posters for now.\n\
         You can change this later on the Games page.",
        &[&n, &(tenths / 10), &(tenths % 10)],
    )
}

/// `%LOCALAPPDATA%\<app name>\art`.
pub fn default_art_dir() -> Option<PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(art_dir_in(PathBuf::from(root), crate::platform::paths::app_name()))
}

pub(crate) fn art_dir_in(root: PathBuf, app: &str) -> PathBuf {
    root.join(app).join("art")
}

/// The stored poster of `appid` when there is one (`.jpg` or `.png`), else the `.jpg` name.
pub fn art_path(art_dir: &Path, appid: u32) -> PathBuf {
    let png = art_dir.join(format!("steam-{appid}-poster.png"));
    if png.is_file() { png } else { art_dir.join(format!("steam-{appid}-poster.jpg")) }
}

pub fn has_art(art_dir: &Path, appid: u32) -> bool {
    art_path(art_dir, appid).is_file()
}

/// Deletes the oldest `steam-*` files until the folder holds at most `cap` bytes.
/// Caveat: the library may keep pointing at an evicted poster until its next rescan, and the folder may briefly exceed
/// `ART_CAP` within one run (it is trimmed every 50 downloads and at the end).
pub fn evict(art_dir: &Path, cap: u64) {
    let Ok(rd) = std::fs::read_dir(art_dir) else { return };
    let mut files: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("steam-"))
        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| (m.modified().ok(), m.len(), e.path())))
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    for (_, len, p) in files {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
        }
    }
}

enum Stop {
    Offline,
    RateLimited,
    Cancelled,
}

fn stop_of(e: &NetError) -> Option<Stop> {
    match e {
        NetError::Offline => Some(Stop::Offline),
        NetError::RateLimited => Some(Stop::RateLimited),
        NetError::Cancelled => Some(Stop::Cancelled),
        _ => None,
    }
}

fn items(fetch: &dyn Fetch, ids: &[u32], country: Option<&str>, tmp: &Path, cancel: &AtomicBool) -> Result<HashMap<u32, String>, Stop> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(BATCH) {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        let r = fetch.get(&get_items_url(chunk, country), API_HOSTS, MAX_JSON, tmp, cancel);
        let body = r.as_ref().ok().and_then(|()| std::fs::read(tmp).ok());
        let _ = std::fs::remove_file(tmp);
        if let Err(e) = &r {
            if let Some(s) = stop_of(e) {
                return Err(s);
            }
        }
        // any other failure leaves this batch without assets: the legacy poster URL is tried per id
        for a in body.and_then(|b| parse_get_items(&b).ok()).unwrap_or_default() {
            if chunk.contains(&a.appid) {
                if let Some(p) = a.poster {
                    out.insert(a.appid, p);
                }
            }
        }
    }
    Ok(out)
}

/// Downloads to `tmp`, accepts only a JPEG or PNG, then renames it to its final name.
fn poster(fetch: &dyn Fetch, url: &str, art_dir: &Path, appid: u32, cancel: &AtomicBool) -> Result<(), NetError> {
    let tmp = art_dir.join(format!("steam-{appid}-poster.dl"));
    fetch.get(url, IMAGE_HOSTS, MAX_IMAGE, &tmp, cancel)?;
    let mut head = Vec::new();
    let kind = std::fs::File::open(&tmp).and_then(|f| f.take(HEAD_BYTES as u64).read_to_end(&mut head)).ok().and_then(|_| sniff(&head));
    let ext = match kind {
        Some(ImageKind::Jpeg) => "jpg",
        Some(ImageKind::Png) => "png",
        None => {
            let _ = std::fs::remove_file(&tmp);
            return Err(NetError::Other("not an image".into()));
        }
    };
    std::fs::rename(&tmp, art_dir.join(format!("steam-{appid}-poster.{ext}"))).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        NetError::Other("cannot store poster".into())
    })?;
    // only after the new one is in place: a failed rename must not lose the old poster
    let _ = std::fs::remove_file(art_dir.join(format!("steam-{appid}-poster.{}", if ext == "jpg" { "png" } else { "jpg" })));
    Ok(())
}

/// Fetches posters for `appids` (first `MAX_PER_SYNC`). Offline, rate limited or cancelled ends the run at once.
pub fn sync_art(appids: &[u32], fetch: &dyn Fetch, art_dir: &Path, cancel: &AtomicBool) -> SyncReport {
    let ids: Vec<u32> = appids.iter().copied().take(MAX_PER_SYNC).collect();
    let mut r = SyncReport::default();
    if ids.is_empty() {
        return r;
    }
    if std::fs::create_dir_all(art_dir).is_err() {
        r.missing = ids.len();
        return r;
    }
    let tmp = art_dir.join("getitems.json.dl");
    let mut run = || -> Result<(), Stop> {
        let mut urls = items(fetch, &ids, None, &tmp, cancel)?;
        let retry: Vec<u32> = ids.iter().copied().filter(|i| !urls.contains_key(i)).collect();
        urls.extend(items(fetch, &retry, Some("US"), &tmp, cancel)?);
        for &id in &ids {
            if cancel.load(Ordering::SeqCst) {
                return Err(Stop::Cancelled);
            }
            let legacy = legacy_poster_url(id);
            let mut tries = vec![urls.get(&id).cloned().unwrap_or_else(|| legacy.clone())];
            if tries[0] != legacy {
                tries.push(legacy);
            }
            for u in tries {
                match poster(fetch, &u, art_dir, id, cancel) {
                    Ok(()) => {
                        r.fetched += 1;
                        if r.fetched % 50 == 0 {
                            evict(art_dir, ART_CAP);
                        }
                        break;
                    }
                    Err(e) => {
                        if let Some(s) = stop_of(&e) {
                            return Err(s);
                        }
                    }
                }
            }
        }
        Ok(())
    };
    match run() {
        Err(Stop::Offline) => r.offline = true,
        Err(Stop::RateLimited) => r.rate_limited = true,
        Err(Stop::Cancelled) => r.cancelled = true,
        Ok(()) => {}
    }
    r.missing = ids.len() - r.fetched;
    evict(art_dir, ART_CAP);
    r
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
