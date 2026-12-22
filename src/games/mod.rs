//! Game library: discovery of installed Steam and Epic games from their local manifests. Every manifest is
//! untrusted input (any local process can write it): ids are validated before they become keys or launch URIs.
pub mod art;
pub mod dataset;
pub mod epic;
pub mod launch;
pub mod net;
pub mod record;
pub mod run;
pub mod steam;
pub mod steam_art;
pub mod sync;
pub mod sys;
pub mod vdf;

#[cfg(test)]
mod tests;

use dataset::Dataset;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use sys::Sys;

pub const MAX_LIBRARY: u64 = 4 << 20;
const MAX_GAMES: usize = 20_000;
const MAX_TITLE: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Steam,
    Epic,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GameKey {
    pub source: Source,
    pub id: String,
}

/// Steam app id: canonical decimal (no sign, no leading zero), fits `u32`, nonzero.
pub(crate) fn steam_appid(s: &str) -> Option<u32> {
    let n: u32 = if s.bytes().all(|b| b.is_ascii_digit()) { s.parse().ok()? } else { return None };
    (n != 0 && n.to_string() == s).then_some(n)
}

/// Epic ids (namespace, catalog item, app name): `[A-Za-z0-9_-]{1,64}`.
pub(crate) fn epic_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl std::fmt::Display for GameKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self.source {
            Source::Steam => "steam",
            Source::Epic => "epic",
        };
        write!(f, "{s}:{}", self.id)
    }
}

impl GameKey {
    pub fn parse(s: &str) -> Option<GameKey> {
        let (src, id) = s.split_once(':')?;
        match src {
            "steam" => steam_appid(id).map(|_| GameKey { source: Source::Steam, id: id.into() }),
            "epic" => epic_id_ok(id).then(|| GameKey { source: Source::Epic, id: id.into() }),
            _ => None,
        }
    }
}

impl Serialize for GameKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for GameKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        GameKey::parse(&s).ok_or_else(|| serde::de::Error::custom("bad game key"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpicIds {
    pub namespace: String,
    pub catalog_item_id: String,
    pub app_name: String,
}

impl EpicIds {
    pub fn valid(&self) -> bool {
        epic_id_ok(&self.namespace) && epic_id_ok(&self.catalog_item_id) && epic_id_ok(&self.app_name)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Game {
    pub key: GameKey,
    pub title: String,
    pub install_dir: PathBuf,
    #[serde(default)]
    pub exe_names: Vec<String>,
    #[serde(default)]
    pub last_played: i64,
    #[serde(default)]
    pub epic: Option<EpicIds>,
    #[serde(default)]
    pub art_poster: Option<PathBuf>,
    #[serde(default)]
    pub art_hero: Option<PathBuf>,
}

impl Game {
    /// The only launch descriptors there are: `steam://rungameid/<digits>` and the Epic launcher URI, rebuilt from
    /// ids that are validated again here. Never a path, never a string copied from a file.
    pub fn launch_uri(&self) -> Option<String> {
        match self.key.source {
            Source::Steam => Some(format!("steam://rungameid/{}", steam_appid(&self.key.id)?)),
            Source::Epic => {
                let e = self.epic.as_ref().filter(|e| e.valid() && e.app_name == self.key.id)?;
                Some(format!("com.epicgames.launcher://apps/{}%3A{}%3A{}?action=launch&silent=true", e.namespace, e.catalog_item_id, e.app_name))
            }
        }
    }

    /// Re-check of a game read back from the cache file (also writable by other local processes).
    fn sanitised(mut self) -> Option<Game> {
        match (&self.key.source, &self.epic) {
            (Source::Steam, None) => {}
            (Source::Epic, Some(e)) if e.valid() && e.app_name == self.key.id => {}
            _ => return None,
        }
        self.install_dir = safe_dir(&self.install_dir.to_string_lossy())?;
        self.title = display_title(&self.title);
        self.art_poster = self.art_poster.and_then(|p| safe_dir(&p.to_string_lossy()));
        self.art_hero = self.art_hero.and_then(|p| safe_dir(&p.to_string_lossy()));
        self.exe_names.retain(|n| exe_name_ok(n));
        self.exe_names.truncate(64);
        Some(self)
    }
}

/// A bare `*.exe` file name: no separators, stream colon, wildcards, `..`, control or invisible characters.
pub(crate) fn exe_name_ok(n: &str) -> bool {
    n.len() <= 255
        && n.to_ascii_lowercase().ends_with(".exe")
        && !n.contains("..")
        && !n.chars().any(|c| "\\/:<>\"|?*".contains(c) || crate::control::names::is_invisible(c))
}

/// An absolute drive path (`X:\...`), normalised to backslashes with `.` and empty parts dropped. Rejects `\\?\`,
/// `\\.\`, UNC, relative paths, `..`, stream colons, wildcard and control characters. Purely lexical (no file access).
pub fn safe_dir(raw: &str) -> Option<PathBuf> {
    let p = raw.replace('/', "\\");
    let b = p.as_bytes();
    if raw.len() > 1024 || b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return None;
    }
    let mut out = format!("{}:", (b[0] as char).to_ascii_uppercase());
    for part in p[3..].split('\\') {
        if part.is_empty() || part == "." {
            continue;
        }
        // Win32 strips trailing dots and spaces, so `System32 ` or `...` would name another folder than they spell
        if part == ".." || part.ends_with(['.', ' ']) || part.chars().any(|c| c == ':' || "<>\"|?*".contains(c) || crate::control::names::is_invisible(c)) {
            return None;
        }
        out.push('\\');
        out.push_str(part);
    }
    if out.len() == 2 {
        out.push('\\');
    }
    Some(PathBuf::from(out))
}

/// Printable, single-line title of at most 100 chars; control, bidi and zero-width characters are dropped.
pub fn display_title(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| c.is_whitespace() || !crate::control::names::is_invisible(*c)).collect();
    let t = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.chars().take(MAX_TITLE).collect();
    let t = t.trim().to_string();
    if t.is_empty() {
        "Untitled game".into()
    } else {
        t
    }
}

/// Search/match form of a title: lowercase, no `™®©`, `:–—-_.` as spaces, one trailing edition suffix dropped.
pub fn norm(title: &str, ds: &Dataset) -> String {
    let lower: String = title
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '™' | '®' | '©'))
        .map(|c| if matches!(c, ':' | '–' | '—' | '-' | '_' | '.') { ' ' } else { c })
        .collect();
    let s = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut best: Option<&str> = None;
    for suf in &ds.edition_suffixes {
        let hit = s == *suf || s.ends_with(&format!(" {suf}"));
        if hit && best.map_or(true, |b| suf.len() > b.len()) {
            best = Some(suf);
        }
    }
    match best {
        Some(suf) if s.len() > suf.len() => s[..s.len() - suf.len()].trim_end().to_string(),
        _ => s,
    }
}

/// Steam and Epic games; a game found by both is listed once, as Steam (dedupe by lowercase install dir).
pub fn discover(sys: &dyn Sys, ds: &Dataset) -> Vec<Game> {
    scan(sys, ds).games
}

/// What a scan found plus what it could not read. Games of an unread part must not be wiped from the cache.
pub struct Scan {
    pub games: Vec<Game>,
    pub steam_unread: bool,
    /// Steam library roots whose `steamapps` folder could not be listed (offline drive).
    pub steam_libs_unread: Vec<PathBuf>,
    pub epic_unread: bool,
}

pub fn scan(sys: &dyn Sys, ds: &Dataset) -> Scan {
    let st = steam::scan(sys, ds);
    let ep = epic::scan(sys, ds);
    let mut seen = BTreeSet::new();
    let mut games = Vec::new();
    for g in st.games.into_iter().chain(ep.games) {
        if seen.insert(g.install_dir.to_string_lossy().to_lowercase()) {
            games.push(g);
        }
    }
    Scan { games, steam_unread: st.unread, steam_libs_unread: st.libs_unread, epic_unread: ep.unread }
}

/// `merge` for a `Scan`: cached games of a source (or Steam library) that could not be read are kept as they were.
pub fn merge_scan(s: Scan, cached: &Library) -> Library {
    let under = |g: &Game, lib: &Path| {
        let (d, l) = (g.install_dir.to_string_lossy().to_lowercase(), format!("{}\\steamapps\\common\\", lib.to_string_lossy().trim_end_matches('\\')).to_lowercase());
        d.starts_with(&l)
    };
    let mut found = s.games;
    for old in &cached.games {
        let keep = match old.key.source {
            Source::Steam => s.steam_unread || s.steam_libs_unread.iter().any(|l| under(old, l)),
            Source::Epic => s.epic_unread,
        };
        if keep && !found.iter().any(|g| g.key == old.key) {
            found.push(old.clone());
        }
    }
    merge(found, cached)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub schema: u32,
    pub games: Vec<Game>,
    #[serde(deserialize_with = "de_hidden")]
    pub hidden: BTreeSet<GameKey>,
}

/// Keys are read as plain strings and unknown ones (a newer version's sources) skipped, so they cannot make the
/// whole file unreadable.
fn de_hidden<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeSet<GameKey>, D::Error> {
    let v = Vec::<String>::deserialize(d)?;
    Ok(v.iter().filter_map(|s| GameKey::parse(s)).collect())
}

impl Default for Library {
    fn default() -> Library {
        Library { schema: 1, games: Vec::new(), hidden: BTreeSet::new() }
    }
}

fn library_path_in(root: PathBuf, app: &str) -> PathBuf {
    root.join(app).join("library.json")
}

impl Library {
    pub fn default_path() -> PathBuf {
        library_path_in(std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default(), crate::platform::paths::app_name())
    }

    /// Never panics. Missing file: empty. Oversize, unparsable or foreign-schema file: moved to `.bad`, empty.
    /// Entries that fail re-validation are dropped.
    pub fn load(path: &Path) -> Library {
        use std::io::Read;
        let Ok(f) = std::fs::File::open(path) else { return Library::default() };
        let mut buf = Vec::new();
        let read_ok = f.metadata().map(|m| m.len() <= MAX_LIBRARY).unwrap_or(false)
            && f.take(MAX_LIBRARY + 1).read_to_end(&mut buf).is_ok()
            && buf.len() as u64 <= MAX_LIBRARY;
        let parsed = if read_ok { serde_json::from_slice::<Library>(&buf).ok().filter(|l| l.schema == 1) } else { None };
        match parsed {
            Some(mut l) => {
                l.games.truncate(MAX_GAMES);
                l.games = l.games.into_iter().filter_map(Game::sanitised).collect();
                while l.hidden.len() > MAX_GAMES {
                    l.hidden.pop_last();
                }
                l
            }
            None => {
                let _ = crate::settings::back_up(path);
                Library::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        if json.len() as u64 > MAX_LIBRARY {
            return Err("library too large to save".into());
        }
        crate::settings::write_atomic(path, &json)
    }

    pub fn set_hidden(&mut self, key: &GameKey, hidden: bool) {
        if hidden {
            self.hidden.insert(key.clone());
        } else {
            self.hidden.remove(key);
        }
    }

    pub fn is_hidden(&self, key: &GameKey) -> bool {
        self.hidden.contains(key)
    }
}

/// The fresh scan wins; what a scan cannot know (art paths, play time) and the hidden flags carry over for games
/// that are still installed. Games of uninstalled games are dropped, but hidden keys are all kept (a game that is
/// briefly missing, e.g. mid-update, must come back hidden), up to the same cap as on load.
pub fn merge(found: Vec<Game>, cached: &Library) -> Library {
    let mut games: Vec<Game> = found
        .into_iter()
        .map(|mut g| {
            if let Some(old) = cached.games.iter().find(|o| o.key == g.key) {
                g.art_poster = g.art_poster.or_else(|| old.art_poster.clone());
                g.art_hero = g.art_hero.or_else(|| old.art_hero.clone());
                if g.last_played == 0 {
                    g.last_played = old.last_played;
                }
            }
            g
        })
        .collect();
    games.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then_with(|| a.key.cmp(&b.key)));
    let hidden = cached.hidden.iter().take(MAX_GAMES).cloned().collect();
    Library { schema: 1, games, hidden }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn library_and_art_paths_follow_the_app_name() {
        let root = PathBuf::from("root");
        for app in ["recorder-rs", "recorder-gpui"] {
            assert_eq!(library_path_in(root.clone(), app), root.join(app).join("library.json"));
            assert_eq!(sync::art_dir_in(root.clone(), app), root.join(app).join("art"));
        }
    }
}
