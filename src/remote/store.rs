//! `remote.json`: the switches, the paired devices (token hashes only) and the one live pairing code.

use crate::control::names::is_invisible;
use crate::control::wire::{fill_random, new_token, read_private, token_eq, write_private};
use crate::update::verify::sha256_hex;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

pub const DEFAULT_PORT: u16 = 8765;
const UNUSED_SECS: i64 = 30 * 86_400;
const CODE_LIFE: Duration = Duration::from_secs(120);
const MAX_NAME: usize = 40;
const MAX_FILE: u64 = 1 << 20;

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut b = [0u8; N];
    fill_random(&mut b)?;
    Ok(b)
}

fn hash(token: &str) -> Result<String, String> {
    sha256_hex(token.as_bytes()).map_err(|_| "SHA-256 failed".to_string())
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Phone,
    Mcp,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: u64,
    pub kind: Kind,
    pub name: String,
    pub token_sha256: String,
    pub created_unix: i64,
    pub last_used_unix: i64,
    pub may_start: bool,
    pub login: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct Store {
    pub web_on: bool,
    pub mcp_on: bool,
    pub port: u16,
    pub public_host: Option<String>,
    pub owner_login: Option<String>,
    pub devices: Vec<Device>,
}

impl Default for Store {
    fn default() -> Self {
        Store { web_on: false, mcp_on: false, port: DEFAULT_PORT, public_host: None, owner_login: None, devices: Vec::new() }
    }
}

impl Store {
    /// Missing, unreadable or corrupt = everything off, no devices. On unix also a link, another owner or a mode wider
    /// than 0600; Windows does not check the file's owner or DACL (it relies on the private state folder).
    pub fn load(path: &Path) -> Store {
        read_private(path, MAX_FILE).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Blocking file I/O. A private file (0600 / current-user DACL), written beside the old one and renamed over it.
    /// Call it while holding the lock that guards the store, or an older state can land after a newer one (and bring
    /// back a removed device). An error means the file on disk is the old one: tell the user.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        // the app's own folder, which an older version may have left wider than the private write accepts
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            crate::control::unix_token::tighten_own_dir(dir);
        }
        write_private(path, &json)
    }

    /// The new token, returned only here; the store keeps its SHA-256. A phone needs the login it paired with.
    pub fn issue(&mut self, kind: Kind, name: &str, login: Option<String>, now_unix: i64) -> Result<String, String> {
        let login = login.filter(|l| !l.is_empty());
        if kind == Kind::Phone && login.is_none() {
            return Err("a phone can be paired only through Tailscale".into());
        }
        let token = new_token()?;
        let name = clean_name(name);
        // random, so a removed device's id is not handed to the next one while its request is still in flight
        let id = u64::from_le_bytes(random()?) >> 11;
        self.devices.push(Device { id, kind, name, token_sha256: hash(&token)?, created_unix: now_unix, last_used_unix: now_unix, may_start: false, login });
        Ok(token)
    }

    /// Matches kind, token and login; a device unused for 30 days never matches. Only a successful call drops the
    /// expired ones, so a stranger's request cannot change the store. `last_used_unix` never goes back.
    pub fn authenticate(&mut self, kind: Kind, token: &str, login: Option<&str>, now_unix: i64) -> Option<Device> {
        let live = |d: &Device| now_unix.saturating_sub(d.last_used_unix) < UNUSED_SECS;
        let hash = hash(token).ok()?;
        let d = self.devices.iter_mut().find(|d| d.kind == kind && token_eq(&d.token_sha256, &hash) && live(d))?;
        match &d.login {
            Some(saved) if login == Some(saved.as_str()) => {}
            None if kind == Kind::Mcp => {}
            _ => return None,
        }
        d.last_used_unix = d.last_used_unix.max(now_unix);
        let found = d.clone();
        self.devices.retain(live);
        Some(found)
    }

    pub fn remove(&mut self, id: u64) {
        self.devices.retain(|d| d.id != id);
    }

    pub fn remove_all(&mut self) {
        self.devices.clear();
    }

    pub fn set_may_start(&mut self, id: u64, on: bool) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.id == id) {
            d.may_start = on;
        }
    }
}

/// A code a phone has sent, waiting for the owner's answer on the PC.
struct Asked {
    code: String,
    name: String,
    login: String,
    code4: String,
    at: Instant,
    wall: SystemTime,
    /// The dialog has been asked for.
    claimed: bool,
}

fn expired(at: Instant, wall: SystemTime, now: Instant, now_wall: SystemTime) -> bool {
    now.saturating_duration_since(at) >= CODE_LIFE || now_wall.duration_since(wall).unwrap_or_default() >= CODE_LIFE
}

/// A device name fit for a dialog and a log line.
fn clean_name(name: &str) -> String {
    let clean: String = name.chars().filter(|&c| !is_invisible(c)).collect();
    let name: String = clean.trim().chars().take(MAX_NAME).collect();
    if name.is_empty() {
        "Unnamed".into()
    } else {
        name
    }
}

/// One live code. It dies after two minutes by `Instant` (a clock set back cannot lengthen its life) or by the wall
/// clock (`Instant` stands still while the PC sleeps).
#[derive(Default)]
pub struct Pairing {
    live: Option<(String, Instant, SystemTime)>,
    asked: Option<Asked>,
}

impl Pairing {
    /// Drops the live code and the request waiting for the owner: nothing pairs with either afterwards. On "Remove all"
    /// call it before removing the devices, and never while holding the store's lock.
    pub fn cancel(&mut self) {
        self.live = None;
        self.asked = None;
    }

    /// A new code replaces the old one.
    pub fn begin(&mut self, now: Instant) -> Result<String, String> {
        self.begin_at(now, SystemTime::now())
    }

    fn begin_at(&mut self, now: Instant, wall: SystemTime) -> Result<String, String> {
        let code = new_token()?;
        self.asked = None;
        self.live = Some((code.clone(), now, wall));
        Ok(code)
    }

    /// The right code, in time and once, gives the 4 digits both screens show. A wrong code leaves the live one.
    pub fn take(&mut self, code: &str, now: Instant) -> Option<String> {
        self.take_at(code, now, SystemTime::now())
    }

    fn take_at(&mut self, code: &str, now: Instant, wall: SystemTime) -> Option<String> {
        let (live, at, at_wall) = self.live.as_ref()?;
        if expired(*at, *at_wall, now, wall) {
            self.live = None;
            return None;
        }
        if !token_eq(live, code) {
            return None;
        }
        self.live = None;
        let n = u32::from_le_bytes(random().ok()?);
        Some(format!("{:04}", n % 10_000))
    }

    /// `take`, keeping who asked until the owner answers: the 4 digits.
    pub(super) fn offer(&mut self, code: &str, name: &str, login: &str, now: Instant) -> Option<String> {
        let (_, at, wall) = *self.live.as_ref()?;
        let code4 = self.take(code, now)?;
        self.asked = Some(Asked { code: code.into(), name: clean_name(name), login: login.into(), code4: code4.clone(), at, wall, claimed: false });
        Some(code4)
    }

    /// Once per offered code, in time and from the same login: the name and digits to ask the owner about.
    pub(super) fn claim(&mut self, code: &str, login: &str, now: Instant) -> Option<(String, String)> {
        let a = self.asked.as_mut()?;
        if a.claimed || !token_eq(&a.code, code) || a.login != login || expired(a.at, a.wall, now, SystemTime::now()) {
            return None;
        }
        a.claimed = true;
        Some((a.name.clone(), a.code4.clone()))
    }

    /// Nobody has cancelled the request made with `code`.
    pub(super) fn open(&self, code: &str) -> bool {
        self.asked.as_ref().is_some_and(|a| token_eq(&a.code, code))
    }

    /// Ends the request made with `code`; false if it was cancelled.
    pub(super) fn finish(&mut self, code: &str) -> bool {
        let open = self.open(code);
        if open {
            self.asked = None;
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_800_000_000;
    const ME: Option<&str> = Some("me@x");

    fn me() -> Option<String> {
        ME.map(String::from)
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rr-remote-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_token_is_256_bit_hex_and_the_device_may_not_start() {
        let mut s = Store::default();
        let a = s.issue(Kind::Phone, "Pixel", me(), NOW).unwrap();
        let b = s.issue(Kind::Phone, "Pixel", me(), NOW).unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert_ne!(s.devices[0].id, s.devices[1].id);
        let d = s.authenticate(Kind::Phone, &a, ME, NOW).unwrap();
        assert_eq!((d.name.as_str(), d.may_start), ("Pixel", false));
    }

    #[test]
    fn a_token_works_only_for_its_kind() {
        let mut s = Store::default();
        let phone = s.issue(Kind::Phone, "Pixel", me(), NOW).unwrap();
        let mcp = s.issue(Kind::Mcp, "Claude", None, NOW).unwrap();
        assert!(s.authenticate(Kind::Mcp, &phone, ME, NOW).is_none());
        assert!(s.authenticate(Kind::Phone, &mcp, ME, NOW).is_none());
        assert!(s.authenticate(Kind::Mcp, &mcp, None, NOW).is_some());
        assert!(s.authenticate(Kind::Phone, &phone, ME, NOW).is_some());
        for bad in ["", "x", &"0".repeat(64), &phone[..63], &format!("{phone}0"), &s.devices[0].token_sha256.clone()] {
            assert!(s.authenticate(Kind::Phone, bad, ME, NOW).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_wrong_or_missing_login_fails() {
        let mut s = Store::default();
        let t = s.issue(Kind::Phone, "Pixel", me(), NOW).unwrap();
        assert!(s.authenticate(Kind::Phone, &t, Some("other@x"), NOW).is_none());
        assert!(s.authenticate(Kind::Phone, &t, None, NOW).is_none());
        assert!(s.issue(Kind::Phone, "Pixel", None, NOW).is_err(), "a phone is paired to a login");
        assert!(s.issue(Kind::Phone, "Pixel", Some(String::new()), NOW).is_err());
        s.devices[0].login = None;
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW).is_none(), "a phone entry without a login is dead");
        let m = s.issue(Kind::Mcp, "Claude", me(), NOW).unwrap();
        assert!(s.authenticate(Kind::Mcp, &m, Some("other@x"), NOW).is_none());
    }

    #[test]
    fn device_names_are_cleaned_and_capped() {
        let mut s = Store::default();
        s.issue(Kind::Mcp, &format!(" a\u{202e}b\n\u{200b}c{}", "é".repeat(60)), None, NOW).unwrap();
        assert_eq!(s.devices[0].name, format!("abc{}", "é".repeat(37)));
        s.issue(Kind::Mcp, "\u{200b} \n", None, NOW).unwrap();
        assert_eq!(s.devices[1].name, "Unnamed");
    }

    #[test]
    fn remove_and_rights() {
        let mut s = Store::default();
        let a = s.issue(Kind::Phone, "A", me(), NOW).unwrap();
        let b = s.issue(Kind::Phone, "B", me(), NOW).unwrap();
        let (ida, idb) = (s.devices[0].id, s.devices[1].id);
        s.set_may_start(idb, true);
        assert!(!s.authenticate(Kind::Phone, &a, ME, NOW).unwrap().may_start);
        assert!(s.authenticate(Kind::Phone, &b, ME, NOW).unwrap().may_start);
        s.remove(ida);
        assert!(s.authenticate(Kind::Phone, &a, ME, NOW).is_none());
        s.remove_all();
        assert!(s.authenticate(Kind::Phone, &b, ME, NOW).is_none());
    }

    #[test]
    fn unused_for_thirty_days_is_removed() {
        let mut s = Store::default();
        let t = s.issue(Kind::Phone, "A", me(), NOW).unwrap();
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW + 29 * DAY).is_some(), "29 days kept");
        // use moved the clock of this device
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW + 58 * DAY).is_some());
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW + 88 * DAY).is_none(), "30 days refused");
        let fresh = s.issue(Kind::Phone, "B", me(), NOW + 88 * DAY).unwrap();
        assert!(s.authenticate(Kind::Phone, &fresh, ME, NOW + 88 * DAY).is_some());
        assert_eq!(s.devices.len(), 1, "removed by the next successful auth");
    }

    #[test]
    fn a_refused_request_removes_nothing() {
        let mut s = Store::default();
        let t = s.issue(Kind::Phone, "A", me(), NOW).unwrap();
        let before = s.clone();
        assert!(s.authenticate(Kind::Phone, "junk", ME, NOW + 400 * DAY).is_none());
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW + 400 * DAY).is_none(), "expired");
        assert_eq!(s, before);
    }

    #[test]
    fn saves_at_the_same_time_all_succeed() {
        let d = dir("race");
        let p = d.join("remote.json");
        let mut s = Store::default();
        s.issue(Kind::Mcp, "A", None, NOW).unwrap();
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(|| (0..50).try_for_each(|_| s.save(&p)))).collect();
            for t in threads {
                t.join().unwrap().unwrap();
            }
        });
        assert_eq!(Store::load(&p), s);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temp file left");
        std::fs::create_dir(d.join("taken")).unwrap();
        assert!(s.save(&d.join("taken")).is_err(), "a failed save is reported");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "and leaves no temp file");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cancelled_code_is_dead() {
        let (mut p, t) = (Pairing::default(), Instant::now());
        let code = p.begin(t).unwrap();
        p.cancel();
        assert!(p.take(&code, t).is_none());
    }

    #[test]
    fn a_code_also_expires_by_the_wall_clock() {
        let (mut p, t, w) = (Pairing::default(), Instant::now(), SystemTime::now());
        let secs = Duration::from_secs;
        // the PC slept: Instant stood still, the wall clock did not
        let code = p.begin_at(t, w).unwrap();
        assert!(p.take_at(&code, t, w + secs(120)).is_none());
        let code = p.begin_at(t, w).unwrap();
        assert!(p.take_at(&code, t, w + secs(119)).is_some());
        // a clock set back does not lengthen the life
        let code = p.begin_at(t, w).unwrap();
        assert!(p.take_at(&code, t + secs(120), w - secs(3600)).is_none());
    }

    #[test]
    fn a_backwards_clock_removes_no_device() {
        let mut s = Store::default();
        let t = s.issue(Kind::Phone, "A", me(), NOW).unwrap();
        s.issue(Kind::Mcp, "B", None, NOW).unwrap();
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW - 400 * DAY).is_some());
        assert_eq!(s.devices.len(), 2);
        // and the skewed use does not age the device once the clock is right again
        assert!(s.authenticate(Kind::Phone, &t, ME, NOW + DAY).is_some());
        assert_eq!(s.devices.len(), 2);
    }

    #[test]
    fn save_and_load_keep_the_devices_and_never_the_token() {
        let d = dir("save");
        let p = d.join("remote.json");
        let mut s = Store { web_on: true, mcp_on: true, port: 9000, public_host: Some("pc.ts.net".into()), owner_login: me(), ..Store::default() };
        let t = s.issue(Kind::Phone, "Pixel", me(), NOW).unwrap();
        s.save(&p).unwrap();
        s.save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains(&t), "the token is in the file");
        let mut back = Store::load(&p);
        assert_eq!(back, s);
        assert!(back.authenticate(Kind::Phone, &t, ME, NOW).is_some());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temp file left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_or_corrupt_file_loads_as_off() {
        let d = dir("corrupt");
        let p = d.join("remote.json");
        let off = Store::default();
        assert!(!off.web_on && !off.mcp_on && off.devices.is_empty() && off.port == 8765);
        assert_eq!(Store::load(&p), off);
        let mut s = Store { web_on: true, ..Store::default() };
        s.issue(Kind::Mcp, "A", None, NOW).unwrap();
        s.save(&p).unwrap();
        let good = std::fs::read_to_string(&p).unwrap();
        for bad in ["", "not json", &good[..good.len() / 2], r#"{"web_on":true,"port":"x"}"#] {
            std::fs::write(&p, bad).unwrap();
            assert_eq!(Store::load(&p), off, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_others_could_write_is_not_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("mode");
        let p = d.join("remote.json");
        Store { web_on: true, ..Store::default() }.save(&p).unwrap();
        assert!(Store::load(&p).web_on);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(!Store::load(&p).web_on);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&p, d.join("link.json")).unwrap();
        assert!(!Store::load(&d.join("link.json")).web_on);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pairing_code_works_once() {
        let (mut p, t) = (Pairing::default(), Instant::now());
        assert!(p.take("", t).is_none(), "nothing live");
        let code = p.begin(t).unwrap();
        assert_eq!(code.len(), 64);
        assert!(p.take("0", t).is_none(), "a wrong code does not burn the live one");
        let confirm = p.take(&code, t + Duration::from_secs(119)).unwrap();
        assert!(confirm.len() == 4 && confirm.bytes().all(|c| c.is_ascii_digit()), "{confirm}");
        assert!(p.take(&code, t + Duration::from_secs(119)).is_none());
    }

    #[test]
    fn a_pairing_code_dies_at_two_minutes_and_a_new_one_replaces_it() {
        let (mut p, t) = (Pairing::default(), Instant::now());
        let code = p.begin(t).unwrap();
        assert!(p.take(&code, t + Duration::from_secs(120)).is_none());
        let old = p.begin(t).unwrap();
        let new = p.begin(t).unwrap();
        assert!(p.take(&old, t).is_none());
        assert!(p.take(&new, t).is_some());
    }
}
