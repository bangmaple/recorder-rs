use super::*;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("recorder-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn game(id: &str, title: &str) -> Game {
    Game {
        key: GameKey { source: Source::Steam, id: id.into() },
        title: title.into(),
        install_dir: PathBuf::from(format!(r"C:\Games\{title}")),
        exe_names: vec![],
        last_played: 0,
        epic: None,
        art_poster: None,
        art_hero: None,
    }
}

fn epic_game(app: &str) -> Game {
    let mut g = game("1", "E");
    g.key = GameKey { source: Source::Epic, id: app.into() };
    g.epic = Some(EpicIds { namespace: "ns".into(), catalog_item_id: "cat".into(), app_name: app.into() });
    g
}

#[test]
fn library_round_trip_and_atomic_save() {
    let d = tmp("lib-rt");
    let p = d.join("sub").join("library.json");
    let mut lib = Library::default();
    lib.games = vec![game("620", "Portal 2"), epic_game("Ginger")];
    lib.set_hidden(&lib.games[0].key.clone(), true);
    lib.save(&p).unwrap();
    lib.save(&p).unwrap();
    assert_eq!(Library::load(&p), lib);
    let left: Vec<String> = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["library.json"], "no temp file left");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn library_corrupt_file_is_backed_up_and_empty_returned() {
    let d = tmp("lib-bad");
    let p = d.join("library.json");
    let bad_key = b"{\"schema\":1,\"games\":[{\"key\":\"steam:0\"}],\"hidden\":[]}";
    for bad in [&b"{ not json"[..], b"", b"{\"schema\":2,\"games\":[],\"hidden\":[]}", &bad_key[..], b"\xff\xfe\x00"] {
        std::fs::write(&p, bad).unwrap();
        assert_eq!(Library::load(&p), Library::default());
        assert!(!p.exists(), "moved away");
        assert!(d.join("library.json.bad").exists());
        let _ = std::fs::remove_file(d.join("library.json.bad"));
    }
    assert_eq!(Library::load(&d.join("missing.json")), Library::default());
    assert!(!d.join("missing.json.bad").exists(), "missing file is normal: no backup");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn library_over_4_mib_is_not_read() {
    let d = tmp("lib-big");
    let p = d.join("library.json");
    let mut s = String::from("{\"schema\":1,\"games\":[],\"hidden\":[]}");
    s.push_str(&" ".repeat(MAX_LIBRARY as usize));
    std::fs::write(&p, &s).unwrap();
    assert_eq!(Library::load(&p), Library::default());
    assert!(d.join("library.json.bad").exists(), "oversize file kept as .bad");
    let mut lib = Library::default();
    for i in 1..40_000 {
        lib.games.push(game(&i.to_string(), "x"));
    }
    assert!(lib.save(&d.join("out.json")).is_err(), "too large to save");
    assert!(!d.join("out.json").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn library_load_revalidates_what_the_file_says() {
    let d = tmp("lib-val");
    let p = d.join("library.json");
    let mut bad_epic = epic_game("Ginger");
    bad_epic.epic.as_mut().unwrap().namespace = "a&b".into();
    let mut unc = game("2", "Unc");
    unc.install_dir = PathBuf::from(r"\\srv\share\x");
    let mut dotdot = game("3", "Dd");
    dotdot.install_dir = PathBuf::from(r"C:\a\..\b");
    let mut mismatch = epic_game("A");
    mismatch.key.id = "B".into();
    let mut exes = game("7", "Exes");
    exes.exe_names = vec!["ok.exe".into(), r"..\evil.exe".into(), "a/b.exe".into(), "c:x.exe".into(), "z".repeat(256), "noext".into(), "a.txt".into(), "wild*.exe".into(), "q?.exe".into(), "bidi\u{202e}.exe".into(), "a..b.exe".into(), "trail .exe ".into(), "OK2.EXE".into()];
    let mut many_exes = game("8", "Many");
    many_exes.exe_names = (0..100).map(|i| format!("e{i}.exe")).collect();
    let mut steam_with_epic = game("4", "S");
    steam_with_epic.epic = epic_game("A").epic;
    let mut titled = game("5", "T\u{202e}x");
    titled.install_dir = PathBuf::from(r"C:\Games\T");
    titled.art_poster = Some(PathBuf::from(r"\\srv\a.jpg"));
    titled.art_hero = Some(PathBuf::from(r"C:\ok\h.jpg"));
    let mut bad_hero = game("9", "Hero");
    bad_hero.art_hero = Some(PathBuf::from(r"..\h.jpg"));
    bad_hero.art_poster = Some(PathBuf::from(r"C:\ok\p.jpg"));
    let lib = Library { schema: 1, games: vec![bad_epic, unc, dotdot, mismatch, steam_with_epic, titled, game("6", "Fine"), exes, many_exes, bad_hero], hidden: BTreeSet::new() };
    std::fs::write(&p, serde_json::to_vec(&lib).unwrap()).unwrap();
    let got = Library::load(&p);
    let ids: Vec<&str> = got.games.iter().map(|g| g.key.id.as_str()).collect();
    assert_eq!(ids, ["5", "6", "7", "8", "9"]);
    assert_eq!(got.games[4].art_hero, None);
    assert_eq!(got.games[4].art_poster, Some(PathBuf::from(r"C:\ok\p.jpg")));
    assert_eq!(got.games[2].exe_names, ["ok.exe", "OK2.EXE"]);
    assert_eq!(got.games[3].exe_names.len(), 64);
    assert_eq!(got.games[0].title, "Tx");
    assert_eq!(got.games[0].art_poster, None);
    assert_eq!(got.games[0].art_hero, Some(PathBuf::from(r"C:\ok\h.jpg")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn merge_keeps_hidden_and_drops_uninstalled() {
    let mut cached = Library::default();
    cached.games = vec![game("620", "Portal 2"), game("999", "Gone")];
    cached.hidden = [cached.games[0].key.clone(), cached.games[1].key.clone()].into();
    let merged = merge(vec![game("70", "Half-Life"), game("620", "Portal 2")], &cached);
    assert!(merged.is_hidden(&GameKey::parse("steam:620").unwrap()));
    assert!(!merged.is_hidden(&GameKey::parse("steam:70").unwrap()));
    assert_eq!(merged.games.iter().map(|g| g.key.id.as_str()).collect::<Vec<_>>(), ["70", "620"], "sorted by title");
    assert!(merged.games.iter().all(|g| g.key.id != "999"));
    assert!(merged.hidden.contains(&GameKey::parse("steam:999").unwrap()), "hidden keys outlive a missing game (update in progress, offline drive)");
}

#[test]
fn merge_keeps_art_paths_when_found_has_none() {
    let mut old = game("620", "Portal 2");
    old.art_poster = Some(PathBuf::from(r"C:\p.jpg"));
    old.art_hero = Some(PathBuf::from(r"C:\h.jpg"));
    old.last_played = 77;
    let mut other = game("1", "Other");
    other.art_poster = Some(PathBuf::from(r"C:\o\p.jpg"));
    other.art_hero = Some(PathBuf::from(r"C:\o\h.jpg"));
    other.last_played = 5;
    let cached = Library { schema: 1, games: vec![other, old], hidden: BTreeSet::new() };
    let m = merge(vec![game("620", "Portal 2")], &cached);
    assert_eq!(m.games[0].art_poster, Some(PathBuf::from(r"C:\p.jpg")));
    assert_eq!(m.games[0].art_hero, Some(PathBuf::from(r"C:\h.jpg")));
    assert_eq!(m.games[0].last_played, 77, "matched by key, not by position");
    let mut fresh = game("620", "Portal 2");
    fresh.art_poster = Some(PathBuf::from(r"C:\p.jpg"));
    fresh.art_hero = Some(PathBuf::from(r"C:\h.jpg"));
    let m = merge(vec![fresh], &cached);
    assert_eq!(m.games[0].art_poster, Some(PathBuf::from(r"C:\p.jpg")), "fresh art wins");
    assert_eq!(m.games[0].art_hero, Some(PathBuf::from(r"C:\h.jpg")), "fresh art wins");
    let mut played = game("620", "Portal 2");
    played.last_played = 99;
    assert_eq!(merge(vec![played], &cached).games[0].last_played, 99);
    assert_eq!(merge(vec![game("2", "New")], &cached).games[0].art_poster, None, "no carry-over between different games");
}

#[test]
fn set_hidden_round_trips() {
    let mut lib = Library::default();
    let k = GameKey::parse("epic:Ginger").unwrap();
    lib.set_hidden(&k, true);
    assert!(lib.is_hidden(&k));
    let d = tmp("lib-hide");
    let p = d.join("library.json");
    lib.save(&p).unwrap();
    let mut back = Library::load(&p);
    assert!(back.is_hidden(&k));
    back.set_hidden(&k, false);
    assert!(!back.is_hidden(&k));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn game_key_parse_validates_ids() {
    for ok in ["steam:620", "epic:App_1-x"] {
        assert_eq!(GameKey::parse(ok).unwrap().to_string(), ok);
    }
    for bad in ["steam:0", "steam:", "steam:620 ", "steam:0620", "steam:-1", "steam:4294967296", "epic:", "epic:a/b", "epic:a b", "gog:1", "620", "", "steam:epic:1"] {
        assert!(GameKey::parse(bad).is_none(), "{bad:?}");
    }
    assert!(GameKey::parse(&format!("epic:{}", "a".repeat(65))).is_none());
}

#[test]
fn launch_uri_is_rebuilt_from_validated_ids_only() {
    assert_eq!(game("620", "P").launch_uri().as_deref(), Some("steam://rungameid/620"));
    assert_eq!(epic_game("App_1").launch_uri().as_deref(), Some("com.epicgames.launcher://apps/ns%3Acat%3AApp_1?action=launch&silent=true"));
    let mut t = game("620 ", "P");
    assert_eq!(t.launch_uri(), None);
    t.key.id = "620&calc".into();
    assert_eq!(t.launch_uri(), None);
    for field in 0..3 {
        let mut e = epic_game("App_1");
        let ids = e.epic.as_mut().unwrap();
        [&mut ids.namespace, &mut ids.catalog_item_id, &mut ids.app_name][field].push_str("&x");
        assert_eq!(e.launch_uri(), None, "field {field}");
    }
    let mut e = epic_game("App_1");
    e.epic.as_mut().unwrap().app_name = "Other".into();
    assert_eq!(e.launch_uri(), None, "ids must match the key");
    let mut e = epic_game("App_1");
    e.epic = None;
    assert_eq!(e.launch_uri(), None);
}

#[test]
fn library_load_caps_game_and_hidden_counts() {
    let d = tmp("lib-count");
    let p = d.join("library.json");
    let games: Vec<String> = (1..=MAX_GAMES + 5).map(|i| format!(r#"{{"key":"steam:{i}","title":"x","install_dir":"C:/g"}}"#)).collect();
    let hidden: Vec<String> = (1..=MAX_GAMES + 5).map(|i| format!("\"steam:{i}\"")).collect();
    let text = format!(r#"{{"schema":1,"games":[{}],"hidden":[{}]}}"#, games.join(","), hidden.join(","));
    assert!((text.len() as u64) < MAX_LIBRARY, "{}", text.len());
    std::fs::write(&p, text).unwrap();
    let l = Library::load(&p);
    assert_eq!(l.games.len(), MAX_GAMES);
    assert_eq!(l.hidden.len(), MAX_GAMES);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn unhide_survives_a_rescan_and_hide_survives_a_missing_game() {
    let mut cached = Library::default();
    cached.games = vec![game("70", "Half-Life"), game("620", "Portal 2")];
    let (k70, k620) = (cached.games[0].key.clone(), cached.games[1].key.clone());
    cached.set_hidden(&k70, true);
    // update in progress: 70 is missing from this scan
    let m = merge(vec![game("620", "Portal 2")], &cached);
    assert!(m.is_hidden(&k70), "hidden flag kept although the game was not found");
    let mut m2 = merge(vec![game("70", "Half-Life"), game("620", "Portal 2")], &m);
    assert!(m2.is_hidden(&k70), "comes back hidden");
    m2.set_hidden(&k70, false);
    let m3 = merge(vec![game("70", "Half-Life"), game("620", "Portal 2")], &m2);
    assert!(!m3.is_hidden(&k70) && !m3.is_hidden(&k620), "unhide survives the rescan");
}

#[test]
fn hidden_keys_are_capped_on_merge() {
    let mut cached = Library::default();
    for i in 1..=(MAX_GAMES as u32 + 10) {
        cached.hidden.insert(GameKey { source: Source::Steam, id: i.to_string() });
    }
    assert_eq!(merge(vec![], &cached).hidden.len(), MAX_GAMES);
}

fn scan_of(games: Vec<Game>) -> Scan {
    Scan { games, steam_unread: false, steam_libs_unread: vec![], epic_unread: false }
}

#[test]
fn unreadable_source_keeps_its_cached_games_and_art() {
    let mut s70 = game("70", "Half-Life");
    s70.art_poster = Some(PathBuf::from(r"C:\a\p.jpg"));
    let mut e = epic_game("Ginger");
    e.install_dir = PathBuf::from(r"D:\Epic\Ginger");
    let cached = Library { schema: 1, games: vec![s70.clone(), e.clone()], hidden: BTreeSet::new() };
    let m = merge_scan(Scan { steam_unread: true, epic_unread: true, ..scan_of(vec![]) }, &cached);
    assert_eq!(m.games.len(), 2);
    assert_eq!(m.games.iter().find(|g| g.key.id == "70").unwrap().art_poster, s70.art_poster);
    assert!(merge_scan(scan_of(vec![]), &cached).games.is_empty(), "readable and empty: both go");
    let m = merge_scan(Scan { epic_unread: true, ..scan_of(vec![]) }, &cached);
    assert_eq!(m.games.iter().map(|g| g.key.id.as_str()).collect::<Vec<_>>(), ["Ginger"]);
    let m = merge_scan(Scan { steam_unread: true, ..scan_of(vec![]) }, &cached);
    assert_eq!(m.games.iter().map(|g| g.key.id.as_str()).collect::<Vec<_>>(), ["70"]);
    let mut fresh = game("70", "Half-Life 1");
    fresh.install_dir = PathBuf::from(r"C:\Games\Half-Life 1");
    let m = merge_scan(Scan { steam_unread: true, ..scan_of(vec![fresh]) }, &cached);
    assert_eq!(m.games.iter().filter(|g| g.key.id == "70").count(), 1);
    assert_eq!(m.games.iter().find(|g| g.key.id == "70").unwrap().title, "Half-Life 1", "fresh data wins");
}

#[test]
fn offline_steam_library_keeps_only_its_own_games() {
    let mut on_d = game("70", "OnD");
    on_d.install_dir = PathBuf::from(r"D:\SteamLibrary\steamapps\common\OnD");
    let mut on_c = game("620", "OnC");
    on_c.install_dir = PathBuf::from(r"C:\Steam\steamapps\common\OnC");
    let cached = Library { schema: 1, games: vec![on_d, on_c], hidden: BTreeSet::new() };
    let m = merge_scan(Scan { steam_libs_unread: vec![PathBuf::from(r"d:\steamlibrary")], ..scan_of(vec![]) }, &cached);
    assert_eq!(m.games.iter().map(|g| g.key.id.as_str()).collect::<Vec<_>>(), ["70"]);
    let m = merge_scan(Scan { steam_libs_unread: vec![PathBuf::from(r"D:\SteamLib")], ..scan_of(vec![]) }, &cached);
    assert!(m.games.is_empty(), "prefix must be a whole folder");
}

#[test]
fn hidden_keys_of_unknown_sources_do_not_poison_the_file() {
    let d = tmp("lib-futurekey");
    let p = d.join("library.json");
    std::fs::write(&p, br#"{"schema":1,"games":[],"hidden":["steam:620","gog:99","epic:a/b","steam:0",""]}"#).unwrap();
    let l = Library::load(&p);
    assert!(!d.join("library.json.bad").exists(), "must not be moved to .bad");
    assert_eq!(l.hidden.iter().map(|k| k.to_string()).collect::<Vec<_>>(), ["steam:620"]);
    std::fs::write(&p, br#"{"schema":1,"games":[],"hidden":[5]}"#).unwrap();
    let _ = Library::load(&p);
    assert!(d.join("library.json.bad").exists(), "wrong type is still corrupt");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn write_errors_carry_no_absolute_paths() {
    let d = tmp("lib-errtext");
    let target = d.join("secret-name.json");
    std::fs::create_dir_all(&target).unwrap();
    let e = Library::default().save(&target).unwrap_err();
    assert!(!e.contains("secret-name") && !e.contains(&*d.to_string_lossy()), "{e}");
    let blocker = d.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let e = Library::default().save(&blocker.join("sub").join("lib.json")).unwrap_err();
    assert!(e.starts_with("cannot create the settings folder") && !e.contains("blocker"), "{e}");
    let bad = d.join("bad.json");
    std::fs::write(&bad, b"x").unwrap();
    assert!(crate::settings::back_up(&bad).unwrap().ends_with(".bad"), "name only, no path");
    let _ = std::fs::remove_dir_all(&d);
}
