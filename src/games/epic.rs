//! Epic: `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests\*.item` (JSON, one per install).
use super::sys::Sys;
use super::{dataset::Dataset, display_title, epic_id_ok, safe_dir, EpicIds, Game, GameKey, Source};
use serde::Deserialize;

/// One manifest is a few KiB; anything bigger is not one.
pub const MAX_ITEM: u64 = 64 * 1024;
/// Bytes read from manifests per scan.
pub const SCAN_BUDGET: u64 = 32 << 20;
pub const MAX_ITEMS: usize = 5000;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    display_name: Option<String>,
    app_name: Option<String>,
    install_location: Option<String>,
    catalog_namespace: Option<String>,
    catalog_item_id: Option<String>,
    #[serde(default, rename = "bIsIncompleteInstall")]
    incomplete: bool,
    /// Set on DLC and add-ons to the app name of the base game.
    main_game_app_name: Option<String>,
}

/// None for anything incomplete, ignored, missing a key, or carrying an id or path that fails validation.
pub fn from_item(bytes: &[u8], ds: &Dataset) -> Option<Game> {
    if bytes.len() as u64 > MAX_ITEM {
        return None;
    }
    let it: Item = serde_json::from_slice(bytes).ok()?;
    if it.incomplete {
        return None;
    }
    // DLC and add-ons name their base game; only the base game is a tile (empty or missing means it is a base game)
    if it.main_game_app_name.as_deref().is_some_and(|m| !m.is_empty() && Some(m) != it.app_name.as_deref()) {
        return None;
    }
    let ids = EpicIds { namespace: it.catalog_namespace?, catalog_item_id: it.catalog_item_id?, app_name: it.app_name? };
    if !(epic_id_ok(&ids.namespace) && epic_id_ok(&ids.catalog_item_id) && epic_id_ok(&ids.app_name)) {
        return None;
    }
    if ds.epic_ignore_prefix.iter().any(|p| ids.app_name.starts_with(p.as_str())) {
        return None;
    }
    let install_dir = safe_dir(&it.install_location?)?;
    Some(Game {
        key: GameKey { source: Source::Epic, id: ids.app_name.clone() },
        title: display_title(&it.display_name.unwrap_or_default()),
        install_dir,
        exe_names: Vec::new(),
        last_played: 0,
        epic: Some(ids),
        art_poster: None,
        art_hero: None,
    })
}

pub struct EpicScan {
    pub games: Vec<Game>,
    /// `%ProgramData%` could not be resolved: nothing can be said about any Epic game.
    pub unread: bool,
}

pub fn discover(sys: &dyn Sys, ds: &Dataset) -> Vec<Game> {
    scan(sys, ds).games
}

pub fn scan(sys: &dyn Sys, ds: &Dataset) -> EpicScan {
    let mut res = EpicScan { games: Vec::new(), unread: false };
    let Some(pd) = sys.env("ProgramData").and_then(|p| safe_dir(&p)) else {
        res.unread = true;
        return res;
    };
    let dir = pd.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
    let is_item = |n: &str, d: bool| !d && n.to_ascii_lowercase().ends_with(".item");
    let mut budget = SCAN_BUDGET;
    for (name, _) in sys.list_matching(&dir, &is_item, MAX_ITEMS) {
        let Some(bytes) = sys.read(&dir.join(&name), MAX_ITEM) else { continue };
        budget = budget.saturating_sub(bytes.len() as u64);
        if let Some(g) = from_item(&bytes, ds) {
            if !res.games.iter().any(|o| o.key == g.key) {
                res.games.push(g);
            }
        }
        if budget == 0 {
            break;
        }
    }
    res
}
