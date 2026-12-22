use super::*;
use crate::games::net::{Fetch, NetError};
use std::sync::Mutex;

const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
const PNG: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 9];

fn hint(f: impl FnOnce(&mut HintInput)) -> Hint {
    let mut h = HintInput { choice: GameDbChoice::Yes, last_synced: Some(1_000_000), dismissed_until: None, missing_art: 0, game_running: false, recording: false, window_visible: true, now: 1_000_100 };
    f(&mut h);
    hint_state(&h)
}

#[test]
fn first_run_table() {
    use GameDbChoice::*;
    assert_eq!(first_run_action(Ask, None, 10), FirstRun::ShowDialog);
    assert_eq!(first_run_action(Ask, Some(10), 10), FirstRun::ShowDialog, "snooze ends at the stamp");
    assert_eq!(first_run_action(Ask, Some(11), 10), FirstRun::Nothing);
    assert_eq!(first_run_action(Yes, None, 10), FirstRun::Nothing);
    assert_eq!(first_run_action(Never, None, 10), FirstRun::Nothing);
}

#[test]
fn hint_state_table() {
    use GameDbChoice::*;
    assert_eq!(hint(|h| h.missing_art = 3), Hint::MissingArt { n: 3 });
    assert_eq!(hint(|_| {}), Hint::Hidden);
    assert_eq!(hint(|h| h.choice = Ask), Hint::Hidden);
    assert_eq!(hint(|h| h.choice = Never), Hint::Hidden);
    for gate in 0..4 {
        let r = hint(|h| {
            h.last_synced = None;
            match gate {
                0 => h.game_running = true,
                1 => h.recording = true,
                2 => h.window_visible = false,
                _ => h.dismissed_until = Some(h.now + 1),
            }
        });
        assert_eq!(r, Hint::Hidden, "gate {gate}");
    }
    assert_eq!(hint(|h| h.dismissed_until = Some(h.now)), Hint::Hidden, "snooze over, nothing to say");
    assert_eq!(hint(|h| h.last_synced = Some(h.now - STALE_SECS + 1)), Hint::Hidden);
    assert_eq!(hint(|h| h.last_synced = Some(h.now - STALE_SECS)), Hint::Stale { days: 30 });
    assert_eq!(hint(|h| h.last_synced = Some(h.now + 5)), Hint::Hidden, "clock moved back");
    assert_eq!(hint(|h| h.last_synced = None), Hint::Stale { days: -1 });
}

#[test]
fn hint_text_and_status_text_pins() {
    assert_eq!(hint_text(&Hint::Stale { days: 41 }), "Game art was last updated 41 days ago.");
    assert_eq!(hint_text(&Hint::Stale { days: -1 }), "Game art has not been updated yet.");
    assert_eq!(hint_text(&Hint::MissingArt { n: 3 }), "3 games have no poster art.");
    let r = SyncReport::default();
    assert_eq!(status_text(&SyncReport { offline: true, ..r }), "You're offline. Using games and art found on this computer.");
    assert_eq!(status_text(&SyncReport { rate_limited: true, ..r }), "Steam asked us to slow down. Try again later.");
    assert_eq!(status_text(&SyncReport { fetched: 4, ..r }), "Updated art for 4 games");
    assert_eq!(status_text(&SyncReport { fetched: 4, missing: 1, ..r }), "Updated art for 4 games · 1 still without art");
    assert_eq!(status_text(&SyncReport { cancelled: true, ..r }), "Art update paused while recording");
}

#[test]
fn dialog_text_pins_size() {
    assert!(dialog_text(0).contains("(0 games: about 0.0 MB)"));
    assert!(dialog_text(7).contains("(7 games: about 2.1 MB)"));
    let t = dialog_text(7);
    assert!(t.starts_with("Sync game database & artwork now?\n"));
    assert!(t.contains("Never file paths, your user name or your computer's name."));
    assert!(t.ends_with("You can change this later on the Games page."));
}

struct Fake {
    seen: Mutex<Vec<String>>,
    offline_at: Option<usize>,
    limited_at: Option<usize>,
    cancel_after: Option<(usize, &'static AtomicBool)>,
}

impl Fake {
    fn new() -> Fake {
        Fake { seen: Mutex::new(vec![]), offline_at: None, limited_at: None, cancel_after: None }
    }
    fn urls(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn fx(n: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/games/steam/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

impl Fetch for Fake {
    fn get(&self, url: &str, hosts: &[&str], _max: u64, dest: &Path, _cancel: &AtomicBool) -> Result<(), NetError> {
        let n = {
            let mut s = self.seen.lock().unwrap();
            s.push(url.to_string());
            s.len()
        };
        assert!(crate::games::net::host_allowed(url, hosts), "{url}");
        if self.offline_at == Some(n) {
            return Err(NetError::Offline);
        }
        if self.limited_at == Some(n) {
            return Err(NetError::RateLimited);
        }
        if let Some((k, flag)) = self.cancel_after {
            if n > k {
                flag.store(true, Ordering::SeqCst);
            }
        }
        let body = if url.contains("GetItems") {
            fx(if url.contains("%22US%22") { "getitems_620_70.json" } else { "getitems_restricted.json" })
        } else if url.contains("/apps/620/library_600x900.jpg") {
            JPEG.to_vec()
        } else if url.contains("/apps/70/library_600x900_2x.jpg") {
            PNG.to_vec()
        } else if url.contains("/apps/55/") {
            b"<html>not an image</html>".to_vec()
        } else {
            return Err(NetError::Http(404));
        };
        std::fs::write(dest, body).unwrap();
        Ok(())
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("recorder-test-{}-sync-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn leftovers(d: &Path) -> Vec<String> {
    std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.ends_with(".jpg") && !n.ends_with(".png")).collect()
}

#[test]
fn sync_art_with_fake_fetch() {
    let d = dir("fake");
    let f = Fake::new();
    let r = sync_art(&[620, 70, 999], &f, &d, &AtomicBool::new(false));
    assert_eq!(r, SyncReport { fetched: 2, missing: 1, ..Default::default() });
    assert_eq!(std::fs::read(d.join("steam-620-poster.jpg")).unwrap(), JPEG);
    assert_eq!(std::fs::read(d.join("steam-70-poster.png")).unwrap(), PNG, "70 only after the US retry, extension from the sniff");
    assert!(!d.join("steam-999-poster.jpg").exists());
    assert_eq!(art_path(&d, 70), d.join("steam-70-poster.png"));
    assert!(has_art(&d, 620) && !has_art(&d, 999));
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    let u = f.urls();
    assert_eq!(u.iter().filter(|u| u.contains("GetItems")).count(), 2);
    assert!(u.iter().any(|u| u.ends_with("/steam/apps/999/library_600x900_2x.jpg")), "legacy fallback: {u:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn non_image_bytes_are_deleted() {
    let d = dir("nonimg");
    let r = sync_art(&[55], &Fake::new(), &d, &AtomicBool::new(false));
    assert_eq!((r.fetched, r.missing), (0, 1));
    assert!(std::fs::read_dir(&d).unwrap().next().is_none(), "{:?}", leftovers(&d));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn offline_stops_at_once_and_keeps_last_synced() {
    let d = dir("offline");
    let f = Fake { offline_at: Some(1), ..Fake::new() };
    let r = sync_art(&[620, 70], &f, &d, &AtomicBool::new(false));
    assert!(r.offline && !r.rate_limited && r.fetched == 0);
    assert_eq!(f.urls().len(), 1, "no retry loop");
    assert!(leftovers(&d).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rate_limited_stops_at_once() {
    let d = dir("limited");
    let f = Fake { limited_at: Some(3), ..Fake::new() };
    let r = sync_art(&[620, 70], &f, &d, &AtomicBool::new(false));
    assert!(r.rate_limited && !r.offline);
    assert_eq!(f.urls().len(), 3);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancel_between_requests() {
    static FLAG: AtomicBool = AtomicBool::new(false);
    let d = dir("cancel");
    let f = Fake { cancel_after: Some((2, &FLAG)), ..Fake::new() };
    let r = sync_art(&[620, 70, 999], &f, &d, &FLAG);
    assert!(r.cancelled);
    assert!(f.urls().len() <= 4, "{:?}", f.urls());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn evict_removes_oldest_until_under_cap() {
    let d = dir("evict");
    std::fs::create_dir_all(&d).unwrap();
    let now = std::time::SystemTime::now();
    for (i, age) in [(1, 300u64), (2, 200), (3, 100)] {
        let p = d.join(format!("steam-{i}-poster.jpg"));
        std::fs::write(&p, [0u8; 10]).unwrap();
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(now - std::time::Duration::from_secs(age)).unwrap();
    }
    std::fs::write(d.join("other.txt"), [0u8; 50]).unwrap();
    evict(&d, 20);
    assert!(!d.join("steam-1-poster.jpg").exists() && d.join("steam-2-poster.jpg").exists() && d.join("steam-3-poster.jpg").exists());
    assert!(d.join("other.txt").exists(), "only art files are evicted");
    evict(&d, 0);
    assert!(!d.join("steam-3-poster.jpg").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn requests_carry_only_ids() {
    let d = dir("ids");
    let f = Fake::new();
    sync_art(&[620, 70, 999], &f, &d, &AtomicBool::new(false));
    let user = std::env::var("USERNAME").unwrap_or_default().to_lowercase();
    for u in f.urls() {
        assert!(!u.contains('\\') && !u.contains("%5C"), "{u}");
        assert!(user.len() < 4 || !u.to_lowercase().contains(&user), "{u}");
        assert!(!u.contains("Portal") && !u.contains("Half-Life"), "{u}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn at_most_500_ids_per_sync() {
    let d = dir("cap");
    let ids: Vec<u32> = (1..=600).collect();
    // every id lacks assets: 10 batches without country, then 10 with US (500 ids), then posters
    let f = Fake { limited_at: Some(21), ..Fake::new() };
    let r = sync_art(&ids, &f, &d, &AtomicBool::new(false));
    assert!(r.rate_limited);
    assert_eq!(f.urls().iter().filter(|u| u.contains("GetItems")).count(), 20);
    assert_eq!(r.missing, 500);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn snooze_stamp_too_far_ahead_is_expired() {
    assert!(snoozed(Some(10 + SNOOZE_SECS), 10));
    assert!(!snoozed(Some(11 + SNOOZE_SECS), 10));
}

#[test]
fn failed_start_is_offline_and_saves_nothing() {
    let r = spawn_failed();
    assert!(r.offline && r.fetched == 0);
    assert_eq!(db_after_sync(&r, 100), (None, Some(100 + 86_400)));
    assert_eq!(db_after_sync(&SyncReport { rate_limited: true, ..Default::default() }, 100), (None, None));
    assert_eq!(db_after_sync(&SyncReport::default(), 100), (Some(100), None));
}

#[test]
fn failed_rename_keeps_old_poster() {
    let d = dir("rename_keep");
    std::fs::create_dir_all(d.join("steam-70-poster.png")).unwrap(); // a directory blocks the rename
    std::fs::write(d.join("steam-70-poster.jpg"), JPEG).unwrap();
    let f = Fake::new();
    let r = poster(&f, &legacy_poster_url(70), &d, 70, &AtomicBool::new(false));
    assert!(r.is_err());
    assert!(d.join("steam-70-poster.jpg").is_file());
}
