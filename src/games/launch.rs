//! Launching a game means asking its launcher through one of two URI shapes, rebuilt from validated ids
//! (`Game::launch_uri`) and checked again here right before `ShellExecuteW`. Never an exe, never a string copied
//! from a file.
use super::Game;

fn id_ok(s: &str) -> bool {
    super::epic_id_ok(s)
}

/// Exactly `steam://rungameid/<digits>` or `com.epicgames.launcher://apps/<id>%3A<id>%3A<id>?action=launch&silent=true`
/// (ids `[A-Za-z0-9_-]{1,64}`). Case-sensitive, no extra characters.
pub fn scheme_allowed(uri: &str) -> bool {
    if let Some(d) = uri.strip_prefix("steam://rungameid/") {
        return super::steam_appid(d).is_some();
    }
    let Some(rest) = uri.strip_prefix("com.epicgames.launcher://apps/").and_then(|r| r.strip_suffix("?action=launch&silent=true")) else {
        return false;
    };
    let parts: Vec<&str> = rest.split("%3A").collect();
    parts.len() == 3 && parts.iter().all(|p| id_ok(p))
}

/// The one way to start a game: the URI comes from the game's validated ids and must pass `scheme_allowed`; `shell`
/// is called once with it. A tampered game (bad ids) never reaches `shell`. Errors are fixed texts.
pub fn launch(g: &Game, shell: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    let uri = g.launch_uri().filter(|u| scheme_allowed(u)).ok_or("This game cannot be launched.")?;
    shell(&uri).map_err(|_| "The launcher could not be started.".to_string())
}

/// The only `ShellExecuteW` call in the app for games; refuses anything `scheme_allowed` does not accept.
#[cfg(windows)]
pub fn shell_open_uri(uri: &str) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !scheme_allowed(uri) {
        return Err("This game cannot be launched.".into());
    }
    let wide: Vec<u16> = uri.encode_utf16().chain(Some(0)).collect();
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    // values above 32 mean success
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err("The launcher could not be started.".into())
    }
}
/// Off Windows no launcher is started from here (the game library is Windows-only); the allow-list still applies first.
#[cfg(not(windows))]
pub fn shell_open_uri(uri: &str) -> Result<(), String> {
    if !scheme_allowed(uri) {
        return Err("This game cannot be launched.".into());
    }
    Err("The launcher could not be started.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::{EpicIds, GameKey, Source};
    use std::cell::RefCell;
    use std::path::PathBuf;

    fn steam(id: &str) -> Game {
        Game { key: GameKey { source: Source::Steam, id: id.into() }, title: "T".into(), install_dir: PathBuf::from(r"C:\G"), exe_names: vec![], last_played: 0, epic: None, art_poster: None, art_hero: None }
    }
    fn epic(app: &str) -> Game {
        let mut g = steam("1");
        g.key = GameKey { source: Source::Epic, id: app.into() };
        g.epic = Some(EpicIds { namespace: "ns".into(), catalog_item_id: "cat".into(), app_name: app.into() });
        g
    }
    fn run(g: &Game) -> (Result<(), String>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let r = launch(g, &|u| {
            calls.borrow_mut().push(u.to_string());
            Ok(())
        });
        (r, calls.into_inner())
    }

    #[test]
    fn launch_uri_is_rebuilt_from_validated_ids_only() {
        assert_eq!(run(&steam("620")).1, ["steam://rungameid/620"]);
        assert_eq!(run(&epic("App_1")).1, ["com.epicgames.launcher://apps/ns%3Acat%3AApp_1?action=launch&silent=true"]);
        // tampered after load: never reaches the shell
        for g in [steam("620 "), steam("0620"), steam("62a"), steam(""), epic("x&cmd"), epic("a/b"), epic("")] {
            let (r, calls) = run(&g);
            assert!(r.is_err() && calls.is_empty(), "{:?}", g.key);
        }
        let mut g = epic("App_1");
        g.epic.as_mut().unwrap().namespace = "n s".into();
        assert!(run(&g).0.is_err());
        let mut g = epic("App_1");
        g.key.id = "Other".into(); // ids no longer agree
        assert!(run(&g).0.is_err());
        let mut g = steam("620");
        g.epic = None;
        g.key.source = Source::Epic; // epic key without epic ids
        assert!(run(&g).0.is_err());
    }

    #[test]
    fn scheme_allowed_rejects_everything_else() {
        for u in [
            "file:///C:/Windows/System32/calc.exe",
            "http://steam://rungameid/620",
            "steam://install/620",
            "steam://rungameid/620&x",
            "steam://rungameid/620/",
            "steam://rungameid/",
            "steam://rungameid/0",
            "steam://rungameid/99999999999",
            "STEAM://rungameid/620",
            "steam://rungameid/620 ",
            "com.epicgames.launcher://store/x",
            "com.epicgames.launcher://apps/a%3Ab?action=launch&silent=true",
            "com.epicgames.launcher://apps/a%3Ab%3Ac%3Ad?action=launch&silent=true",
            "com.epicgames.launcher://apps/a%3Ab%3Ac?action=launch",
            "com.epicgames.launcher://apps/a%3Ab%3Ac?action=launch&silent=true&x=1",
            "com.epicgames.launcher://apps/a%3Ab%3A..?action=launch&silent=true",
            "com.epicgames.launcher://apps/a%3Ab%3Ac/d?action=launch&silent=true",
            r"C:\Windows\System32\cmd.exe",
            "",
        ] {
            assert!(!scheme_allowed(u), "{u}");
        }
        assert!(scheme_allowed("steam://rungameid/620"));
        assert!(scheme_allowed("com.epicgames.launcher://apps/a%3Ab%3Ac?action=launch&silent=true"));
    }

    #[test]
    fn launch_calls_shell_once_with_the_uri() {
        let (r, calls) = run(&steam("70"));
        assert!(r.is_ok());
        assert_eq!(calls, ["steam://rungameid/70"]);
        let r = launch(&steam("70"), &|u| Err(format!("boom {u} C:\\secret")));
        assert_eq!(r.unwrap_err(), "The launcher could not be started.", "shell errors never leak paths");
    }

    #[test]
    fn shell_open_uri_refuses_unlisted_uris_without_calling_the_shell() {
        // would open a program if it got through
        assert!(shell_open_uri(r"C:\Windows\System32\calc.exe").is_err());
        assert!(shell_open_uri("steam://install/620").is_err());
    }
}
