//! Steam and Epic discovery against fake machines built from synthetic fixtures. Nothing here reads the real
//! registry, Steam or Epic folders.
use recorder::games::dataset::{self, baseline};
use recorder::games::sys::{FakeSys, Hive, Sys};
use recorder::games::{discover, display_title, epic, norm, safe_dir, steam, GameKey, Source};
use std::path::Path;

const FX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/games/");

fn fx(rel: &str) -> Vec<u8> {
    std::fs::read(format!("{FX}{rel}")).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn acf(appid: &str, name: &str, flags: &str, dir: &str) -> String {
    format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{appid}\"\n\t\"name\"\t\t\"{name}\"\n\t\"StateFlags\"\t\t\"{flags}\"\n\t\"installdir\"\t\t\"{dir}\"\n}}\n")
}

fn item(app: &str, ns: &str, cat: &str, loc: &str) -> String {
    serde_json::json!({"DisplayName": "X", "AppName": app, "CatalogNamespace": ns, "CatalogItemId": cat, "InstallLocation": loc, "bIsIncompleteInstall": false}).to_string()
}

const ROOT: &str = r"C:\Program Files (x86)\Steam";

fn steam_machine() -> FakeSys {
    FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", "c:/Program Files (x86)/Steam")
        .file(&format!(r"{ROOT}\steamapps\libraryfolders.vdf"), &fx("steam/libraryfolders.vdf"))
        .file(&format!(r"{ROOT}\steamapps\appmanifest_620.acf"), &fx("steam/appmanifest_620.acf"))
        .file(&format!(r"{ROOT}\steamapps\appmanifest_228980.acf"), &fx("steam/appmanifest_228980.acf"))
        .file(r"D:\SteamLibrary\steamapps\appmanifest_70.acf", &fx("steam/appmanifest_70.acf"))
        .file(r"D:\SteamLibrary\steamapps\appmanifest_2358720.acf", acf("2358720", "Downloading", "2", "Dl").as_bytes())
        .file(r"D:\SteamLibrary\steamapps\appmanifest_1026.acf", acf("1026", "Half Updated", "1026", "Hu").as_bytes())
        .file(r"D:\SteamLibrary\steamapps\appmanifest_2805730.acf", acf("2805730", "Proton 9.0", "4", "Proton 9.0").as_bytes())
        .file(r"D:\SteamLibrary\steamapps\appmanifest_bad.acf", &fx("steam/appmanifest_bad.acf"))
}

#[test]
fn steam_two_libraries_lists_installed_games_only() {
    let games = steam::discover(&steam_machine(), baseline());
    let mut keys: Vec<String> = games.iter().map(|g| g.key.to_string()).collect();
    keys.sort();
    assert_eq!(keys, ["steam:620", "steam:70"], "{games:?}");
    let g620 = games.iter().find(|g| g.key.id == "620").unwrap();
    assert_eq!(g620.title, "Portal 2™: Game of the Year Edition");
    assert_eq!(g620.install_dir, Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Portal 2"));
    assert_eq!(g620.last_played, 1761602311);
    let g70 = games.iter().find(|g| g.key.id == "70").unwrap();
    assert_eq!(g70.install_dir, Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life"));
}

#[test]
fn steam_root_falls_back_to_hklm_and_normalises_slashes() {
    let s = FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", "d:/games/steam");
    assert_eq!(steam::steam_root(&s), Some(Path::new(r"D:\games\steam").to_path_buf()));
    let s = FakeSys::new().reg(Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath", r"C:\Program Files (x86)\Steam");
    assert_eq!(steam::steam_root(&s), Some(Path::new(ROOT).to_path_buf()));
    let s = FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"\\srv\share\steam");
    assert_eq!(steam::steam_root(&s), None, "UNC root rejected, no HKLM value");
    assert_eq!(steam::steam_root(&FakeSys::new()), None);
}

#[test]
fn steam_manifest_with_bad_appid_or_installdir_is_skipped() {
    let lib = Path::new(ROOT);
    let ds = baseline();
    assert!(steam::from_manifest(&acf("620", "Ok", "4", "Ok"), lib, ds).is_some());
    for (appid, dir) in [("62a", "x"), ("0", "x"), ("0620", "x"), ("+620", "x"), ("4294967296", "x"), ("", "x"), ("620", r"..\x"), ("620", "C:\\x"), ("620", ".."), ("620", "a/b"), ("620", ""), ("620", "x:y"), ("620", "x\\y")] {
        assert!(steam::from_manifest(&acf(appid, "N", "4", dir), lib, ds).is_none(), "{appid:?} {dir:?}");
    }
    assert!(steam::from_manifest(&acf("620", "N", "4", "x"), lib, ds).is_some());
    assert!(steam::from_manifest(&acf("4294967295", "N", "4", "x"), lib, ds).is_some());
}

#[test]
fn steam_state_flags_need_the_installed_bit() {
    let lib = Path::new(ROOT);
    for (flags, ok) in [("4", true), ("6", true), ("1030", true), ("2", false), ("1026", false), ("0", false), ("x", false), ("", false)] {
        assert_eq!(steam::from_manifest(&acf("620", "N", flags, "x"), lib, baseline()).is_some(), ok, "{flags}");
    }
}

#[test]
fn steam_ignore_lists_and_missing_keys_are_skipped() {
    let lib = Path::new(ROOT);
    assert!(steam::from_manifest(&acf("228980", "Anything", "4", "x"), lib, baseline()).is_none());
    for n in ["Proton 9.0", "Steam Linux Runtime 3.0", "Steamworks Common Redistributables", "SteamVR"] {
        assert!(steam::from_manifest(&acf("5", n, "4", "x"), lib, baseline()).is_none(), "{n}");
    }
    assert!(steam::from_manifest(&acf("5", "Proton Hall", "4", "x"), lib, baseline()).is_none(), "prefix, not word match");
    assert!(steam::from_manifest(&acf("5", "Not Proton", "4", "x"), lib, baseline()).is_some());
    assert!(steam::from_manifest("\"AppState\" { \"appid\" \"5\" }", lib, baseline()).is_none());
    assert!(steam::from_manifest("\"Other\" { \"appid\" \"5\" \"name\" \"n\" \"StateFlags\" \"4\" \"installdir\" \"x\" }", lib, baseline()).is_none());
}

#[test]
fn steam_library_count_capped_at_64() {
    let mut v = String::from("\"libraryfolders\"\n{\n");
    for i in 0..100 {
        v.push_str(&format!("\t\"{i}\" {{ \"path\" \"D:\\\\Lib{i}\" }}\n"));
    }
    v.push_str("}\n");
    let libs = steam::libraries(&v);
    assert_eq!(libs.len(), 64);
    assert_eq!(libs[63], Path::new(r"D:\Lib63"));
    // fixture: both formats, junk keys and hostile paths ignored
    let libs = steam::libraries(&String::from_utf8(fx("steam/libraryfolders.vdf")).unwrap());
    assert_eq!(libs, [Path::new(ROOT), Path::new(r"D:\SteamLibrary")]);
    let old = "\"LibraryFolders\" { \"TimeNextStatsReport\" \"1\" \"1\" \"E:\\\\Old\" \"2\" \"..\\\\x\" \"3\" { \"path\" \"\\\\\\\\srv\\\\s\" } }";
    assert_eq!(steam::libraries(old), [Path::new(r"E:\Old")]);
    assert!(steam::libraries("not vdf {").is_empty());
}

#[test]
fn steam_manifest_count_capped_and_name_must_match_id() {
    let mut s = FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S");
    for i in 1..=5000u32 {
        s = s.file(&format!(r"C:\S\steamapps\appmanifest_{i}.acf"), acf(&i.to_string(), "G", "4", "g").as_bytes());
    }
    // 4096 is the listing cap of `Sys::list`; the 5000 manifest cap is the second line of defence
    let n = steam::discover(&s, baseline()).len();
    assert!(n > 0 && n <= 5000, "{n}");
    let s = FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S")
        .file(r"C:\S\steamapps\appmanifest_5.acf", acf("6", "G", "4", "g").as_bytes());
    assert!(steam::discover(&s, baseline()).is_empty(), "file name says 5, content says 6");
}

#[test]
fn same_appid_in_two_libraries_is_listed_once_first_wins() {
    let s = FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S")
        .file(r"C:\S\steamapps\libraryfolders.vdf", b"\"libraryfolders\" { \"0\" { \"path\" \"C:\\S\" } \"1\" { \"path\" \"D:\\L\" } }")
        .file(r"C:\S\steamapps\appmanifest_5.acf", acf("5", "First", "4", "g").as_bytes())
        .file(r"D:\L\steamapps\appmanifest_5.acf", acf("5", "Second", "4", "g").as_bytes())
        .file(r"D:\L\steamapps\appmanifest_6.acf", acf("6", "Six", "4", "g").as_bytes())
        .file(r"D:\L\steamapps\appmanifest_7.dir\appmanifest_8.acf", acf("8", "Nested", "4", "g").as_bytes());
    let g = steam::discover(&s, baseline());
    let titles: Vec<&str> = g.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(titles, ["First", "Six"]);
}

#[test]
fn steam_hostile_files_are_skipped_without_panic() {
    let big = format!("\"AppState\" {{ \"appid\" \"7\" \"name\" \"{}\" \"StateFlags\" \"4\" \"installdir\" \"x\" }}", "a".repeat((1 << 20) + 10));
    let deep = format!("\"AppState\" {{{}{}", "\"k\" {".repeat(40), "}".repeat(41));
    let s = FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S")
        .file(r"C:\S\steamapps\appmanifest_1.acf", big.as_bytes())
        .file(r"C:\S\steamapps\appmanifest_2.acf", deep.as_bytes())
        .file(r"C:\S\steamapps\appmanifest_3.acf", b"\"AppState\" { \"appid\" \"3\" \"name\" \"nul\0\" }")
        .file(r"C:\S\steamapps\appmanifest_4.acf", b"\"AppState\" { \"appid\" \"4\" \"name\" \"unterminated")
        .file(r"C:\S\steamapps\appmanifest_5.acf", &[0xff, 0xfe, 0x00, 0x41])
        .file(r"C:\S\steamapps\appmanifest_6.acf", acf("6", "Fine", "4", "fine").as_bytes());
    let games = steam::discover(&s, baseline());
    assert_eq!(games.len(), 1, "{games:?}");
    assert_eq!(games[0].key.id, "6");
}

#[test]
fn steam_ten_thousand_entry_libraryfolders_is_bounded() {
    let mut v = String::from("\"libraryfolders\" {\n");
    for i in 0..10_000 {
        v.push_str(&format!("\"{i}\" {{ \"path\" \"D:\\\\L{i}\" }}\n"));
    }
    v.push('}');
    assert!(v.len() < 1 << 20);
    assert_eq!(steam::libraries(&v).len(), 64);
}

#[test]
fn epic_item_good_lists_game_with_ids() {
    let g = epic::from_item(&fx("epic/good.item"), baseline()).expect("good.item");
    assert_eq!(g.key, GameKey { source: Source::Epic, id: "Ginger".into() });
    assert_eq!(g.title, "Ginger: Beyond the Crown");
    assert_eq!(g.install_dir, Path::new(r"D:\Epic Games\Ginger"));
    let e = g.epic.unwrap();
    assert_eq!((e.namespace.as_str(), e.catalog_item_id.as_str()), ("3ea1c0f6a9b24d5f8e7d6c5b4a392817", "9f8e7d6c5b4a39281706f5e4d3c2b1a0"));
    // unknown fields only, missing optional keys (no DisplayName): still listed, with the placeholder title
    let min = item("A", "n", "c", r"D:\g");
    let min = min.replace("\"DisplayName\":\"X\",", "");
    assert_eq!(epic::from_item(min.as_bytes(), baseline()).unwrap().title, "Untitled game");
}

#[test]
fn epic_incomplete_and_ue_are_skipped() {
    assert!(epic::from_item(&fx("epic/incomplete.item"), baseline()).is_none());
    assert!(epic::from_item(&fx("epic/ue.item"), baseline()).is_none());
    assert!(epic::from_item(&fx("epic/badids.item"), baseline()).is_none());
    assert!(epic::from_item(item("UE_5", "n", "c", r"D:\x").as_bytes(), baseline()).is_none());
    assert!(epic::from_item(item("Pue_5", "n", "c", r"D:\x").as_bytes(), baseline()).is_some(), "prefix only");
}

#[test]
fn epic_item_with_bad_ids_is_skipped() {
    let ok = |a: &str, n: &str, c: &str, l: &str| epic::from_item(item(a, n, c, l).as_bytes(), baseline()).is_some();
    assert!(ok("App_1-x", "ns", "cat", r"D:\g"));
    assert!(!ok("a/b", "ns", "cat", r"D:\g"));
    assert!(!ok("a b", "ns", "cat", r"D:\g"));
    assert!(!ok("a&cmd", "ns", "cat", r"D:\g"));
    assert!(!ok("a%3Ab", "ns", "cat", r"D:\g"));
    assert!(!ok("", "ns", "cat", r"D:\g"));
    assert!(!ok("a", &"n".repeat(65), "cat", r"D:\g"));
    assert!(ok("a", &"n".repeat(64), "cat", r"D:\g"));
    assert!(!ok("a", "ns", &"c".repeat(65), r"D:\g"));
    assert!(!ok("a", "ns", "", r"D:\g"));
    assert!(!ok("a", "", "cat", r"D:\g"));
    assert!(!ok(&"a".repeat(65), "ns", "cat", r"D:\g"));
    assert!(!ok("a", "ns", "cat", r"\\srv\share\g"));
    assert!(!ok("a", "ns", "cat", r"C:\a\..\b"));
    assert!(!ok("a", "ns", "cat", "relative\\dir"));
    assert!(!ok("a", "ns", "cat", r"\\?\C:\g"));
    assert!(!ok("a", "ns", "cat", ""));
    assert!(!ok("a", "ns", "cat", r"C:\g\a.mp4:s"));
    for missing in ["AppName", "CatalogNamespace", "CatalogItemId", "InstallLocation"] {
        let mut v: serde_json::Value = serde_json::from_str(&item("a", "n", "c", r"D:\g")).unwrap();
        v.as_object_mut().unwrap().remove(missing);
        assert!(epic::from_item(v.to_string().as_bytes(), baseline()).is_none(), "{missing}");
    }
}

#[test]
fn epic_item_oversize_is_skipped() {
    let big = format!("{{\"AppName\":\"a\",\"CatalogNamespace\":\"n\",\"CatalogItemId\":\"c\",\"InstallLocation\":\"D:\\\\g\",\"Pad\":\"{}\"}}", "x".repeat(1 << 20));
    assert!(epic::from_item(big.as_bytes(), baseline()).is_none());
    let s = FakeSys::new().env("ProgramData", r"C:\ProgramData").file(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests\big.item", big.as_bytes());
    assert!(epic::discover(&s, baseline()).is_empty());
    let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
    let deep = format!("{{\"AppName\":\"a\",\"Deep\":{deep}}}");
    assert!(epic::from_item(deep.as_bytes(), baseline()).is_none(), "no recursion bomb");
    for junk in [&b""[..], b"null", b"[]", b"{", b"\xff\xfe", b"{\"AppName\":5}"] {
        assert!(epic::from_item(junk, baseline()).is_none());
    }
}

#[test]
fn epic_discover_reads_only_item_files_from_programdata() {
    let m = r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests";
    let s = FakeSys::new()
        .env("programdata", r"C:\ProgramData")
        .file(&format!(r"{m}\good.item"), &fx("epic/good.item"))
        .file(&format!(r"{m}\incomplete.item"), &fx("epic/incomplete.item"))
        .file(&format!(r"{m}\ue.item"), &fx("epic/ue.item"))
        .file(&format!(r"{m}\badids.item"), &fx("epic/badids.item"))
        .file(&format!(r"{m}\notes.txt"), &fx("epic/good.item"));
    let games = epic::discover(&s, baseline());
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].key.id, "Ginger");
    assert!(epic::discover(&FakeSys::new(), baseline()).is_empty());
    let s = FakeSys::new().env("ProgramData", r"\\srv\x").file(r"\\srv\x\Epic\EpicGamesLauncher\Data\Manifests\good.item", &fx("epic/good.item"));
    assert!(epic::discover(&s, baseline()).is_empty());
}

#[test]
fn dedupe_by_install_dir_prefers_steam() {
    let s = steam_machine()
        .env("ProgramData", r"C:\ProgramData")
        .file(
            r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests\dup.item",
            item("Dup", "n", "c", r"c:\program files (x86)\steam\steamapps\common\portal 2\").as_bytes(),
        )
        .file(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests\ok.item", &fx("epic/good.item"));
    let all = discover(&s, baseline());
    let mut keys: Vec<String> = all.iter().map(|g| g.key.to_string()).collect();
    keys.sort();
    assert_eq!(keys, ["epic:Ginger", "steam:620", "steam:70"]);
}

#[test]
fn safe_dir_rejects_unc_device_relative_and_dotdot() {
    for bad in [r"\\srv\share\g", r"\\?\C:\g", r"\\.\C:\g", r"//srv/share", "g", r"g\h", r"\g", "C:", "C:g", r"C:\a\..\b", r"C:\..", r"C:\a\..", "C:/a/../b", r"C:\a:b", r"C:\a\b.txt:ads", r"C:\a\b*", r"C:\a|b", r"C:\a?b", "C:\\a\u{202e}b", "C:\\a\0b", "C:\\a\nb", "", "1:\\a", r"CC:\a", "C:\\a\u{200b}b"] {
        assert_eq!(safe_dir(bad), None, "{bad:?}");
    }
    assert_eq!(safe_dir(r"c:\Games\.\X\\Y\"), Some(Path::new(r"C:\Games\X\Y").to_path_buf()));
    assert_eq!(safe_dir("d:/Games/X"), Some(Path::new(r"D:\Games\X").to_path_buf()));
    assert_eq!(safe_dir(r"C:\"), Some(Path::new(r"C:\").to_path_buf()));
    assert_eq!(safe_dir(r"C:\Spiel für Äpfel\日本"), Some(Path::new(r"C:\Spiel für Äpfel\日本").to_path_buf()));
    assert_eq!(safe_dir(&format!(r"C:\{}", "a".repeat(1100))), None);
}

#[test]
fn display_title_strips_invisible_and_caps() {
    assert_eq!(display_title("A\u{202e}B\u{200b}C\u{e0041}\u{0}\n\td"), "ABC d");
    assert_eq!(display_title("  a   b\u{a0}c  "), "a b c");
    assert_eq!(display_title(""), "Untitled game");
    assert_eq!(display_title("\u{202e}\u{200b} \n"), "Untitled game");
    assert_eq!(display_title(&"x".repeat(500)).chars().count(), 100);
    assert_eq!(display_title(&"é".repeat(150)).chars().count(), 100);
    assert_eq!(display_title("Portal 2™"), "Portal 2™");
}

#[test]
fn bidi_name_in_manifest_is_sanitised_in_the_listing() {
    let s = FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S")
        .file(r"C:\S\steamapps\appmanifest_9.acf", acf("9", "Good\u{202e}emag\u{e0001}", "4", "g").as_bytes());
    let g = steam::discover(&s, baseline());
    assert_eq!(g[0].title, "Goodemag");
}

#[test]
fn norm_drops_marks_punctuation_and_one_edition_suffix() {
    let ds = baseline();
    assert_eq!(norm("Portal 2™: Game of the Year Edition", ds), "portal 2");
    assert_eq!(norm("Half-Life: Alyx", ds), "half life alyx");
    assert_eq!(norm("  The_Witcher.3  ®©", ds), "the witcher 3");
    assert_eq!(norm("Game GOTY Edition", ds), "game");
    assert_eq!(norm("Game Complete Edition Definitive Edition", ds), "game complete edition", "only one suffix");
    assert_eq!(norm("Definitive Edition", ds), "definitive edition", "never empties the title");
    assert_eq!(norm("Foregoty", ds), "foregoty", "suffix must be a whole word");
}

#[test]
fn baseline_dataset_parses_and_denies_known_exes() {
    let ds = baseline();
    assert!(ds.version > 0, "compiled-in baseline must parse");
    assert!(ds.exe_denied("unins000.exe") && ds.exe_denied("UnityCrashHandler64.exe"));
    assert!(!ds.exe_denied("portal2.exe"));
}

#[test]
fn dataset_rejects_wrong_schema_and_long_strings() {
    assert!(dataset::parse(r#"{"schema":2}"#).is_err());
    assert!(dataset::parse(&format!(r#"{{"schema":1,"epic_ignore_prefix":["{}"]}}"#, "x".repeat(257))).is_err());
    assert!(dataset::parse(r#"{"schema":1,"unknown":true}"#).is_ok());
}

#[test]
fn fake_sys_is_not_the_real_machine() {
    let s = FakeSys::new();
    assert!(Sys::reg(&s, Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath").is_none());
    assert!(Sys::env(&s, "PATH").is_none() && Sys::env(&s, "ProgramData").is_none());
    assert!(s.read(Path::new(r"C:\Windows\System32\drivers\etc\hosts"), 1 << 20).is_none());
    assert!(s.list(Path::new(r"C:\Windows")).is_empty());
}

#[test]
fn installdir_rejects_wildcards_and_invisible_characters() {
    let lib = Path::new(ROOT);
    for dir in ["a*b", "a?b", "a|b", "a\"b", "a<b", "a\u{202e}b", "a\u{200b}b", "a\0b"] {
        assert!(steam::from_manifest(&acf("5", "N", "4", dir), lib, baseline()).is_none(), "{dir:?}");
    }
    assert!(steam::from_manifest(&acf("5", "N", "4", "Spiel für 日本 (2)"), lib, baseline()).is_some());
}

#[test]
fn libraries_ignore_non_numeric_keys_even_with_valid_paths() {
    let v = "\"libraryfolders\" { \"contentstatsid\" { \"path\" \"D:\\Evil\" } \"x1\" \"E:\\Evil\" \"\" \"F:\\Evil\" \"7\" { \"path\" \"D:\\Good\" } }";
    assert_eq!(steam::libraries(v), [Path::new(r"D:\Good")]);
}

#[test]
fn safe_dir_normalises_dot_parts_textually() {
    let s = |r: &str| safe_dir(r).map(|p| p.to_string_lossy().into_owned());
    assert_eq!(s(r"c:\Games\.\X\\Y\").as_deref(), Some(r"C:\Games\X\Y"));
    assert_eq!(s(r"C:\.").as_deref(), Some(r"C:\"));
    assert_eq!(s("C:/./a").as_deref(), Some(r"C:\a"));
    for bad in [r"Cx\a", r"C-\a", r"C\\a", r"CC\a"] {
        assert_eq!(s(bad), None, "{bad}");
    }
}

#[test]
fn norm_prefers_the_longest_matching_suffix() {
    let ds = dataset::Dataset { edition_suffixes: vec!["edition".into(), "deluxe edition".into()], ..Default::default() };
    assert_eq!(norm("Game Deluxe Edition", &ds), "game");
    let ds = dataset::Dataset { edition_suffixes: vec!["deluxe edition".into(), "edition".into()], ..Default::default() };
    assert_eq!(norm("Game Deluxe Edition", &ds), "game");
}

struct Big;

impl Sys for Big {
    fn read(&self, path: &Path, _max: u64) -> Option<Vec<u8>> {
        // `Path::join` adds `/` off Windows; this fake machine speaks `\`
        let p = path.to_string_lossy().replace('/', r"\");
        if p.to_lowercase().ends_with("libraryfolders.vdf") {
            let mut v = String::from("\"libraryfolders\" {\n");
            for i in 0..100 {
                v.push_str(&format!("\"{i}\" {{ \"path\" \"D:\\L{i}\" }}\n"));
            }
            v.push('}');
            return Some(v.into_bytes());
        }
        let name = p.rsplit('\\').next()?.to_string();
        if let Some(id) = name.strip_prefix("appmanifest_").and_then(|r| r.strip_suffix(".acf")) {
            return Some(acf(id, "G", "4", &format!("g{id}")).into_bytes());
        }
        let app = name.strip_suffix(".item")?;
        Some(item(app, "n", "c", &format!(r"D:\g\{app}")).into_bytes())
    }
    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        let d = dir.to_string_lossy().replace('/', r"\").to_lowercase();
        if d.ends_with("manifests") {
            (0..6000).map(|i| (format!("a{i}.item"), false)).collect()
        } else if d.starts_with(r"c:\s\steamapps") {
            (1..=6000).map(|i| (format!("appmanifest_{i}.acf"), false)).collect()
        } else if d.ends_with(r"\steamapps") {
            let n: u32 = d.trim_start_matches(r"d:\l").split('\\').next().unwrap().parse().unwrap();
            vec![(format!("appmanifest_{}.acf", n + 10_000), false)]
        } else {
            vec![]
        }
    }
    fn reg(&self, _h: Hive, _k: &str, _v: &str) -> Option<String> {
        Some(r"C:\S".into())
    }
    fn env(&self, _n: &str) -> Option<String> {
        Some(r"C:\ProgramData".into())
    }
}

#[test]
fn listing_caps_stop_manifest_floods() {
    let games = steam::discover(&Big, baseline());
    let root = games.iter().filter(|g| g.install_dir.to_string_lossy().starts_with(r"C:\S")).count();
    assert_eq!(root, 5000, "6000 manifests listed, 5000 read");
    // root + 64 listed libraries is 65 entries: the cap keeps 64, so library L63 (game 10063) is dropped
    let mut extra: Vec<u32> = games.iter().filter(|g| g.install_dir.to_string_lossy().starts_with(r"D:\L")).map(|g| g.key.id.parse().unwrap()).collect();
    extra.sort();
    assert_eq!(extra.len(), 63, "{extra:?}");
    assert!(!extra.contains(&10_063));
    assert_eq!(epic::discover(&Big, baseline()).len(), 5000);
}

#[test]
fn epic_duplicate_app_names_are_listed_once() {
    let m = r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests";
    let s = FakeSys::new()
        .env("ProgramData", r"C:\ProgramData")
        .file(&format!(r"{m}\a.item"), item("Same", "n", "c", r"D:\one").as_bytes())
        .file(&format!(r"{m}\b.item"), item("Same", "n", "c", r"D:\two").as_bytes())
        .file(&format!(r"{m}\notes.txt"), item("Other", "n", "c", r"D:\three").as_bytes())
        .file(&format!(r"{m}\sub\c.item"), item("Nested", "n", "c", r"D:\four").as_bytes());
    let g = epic::discover(&s, baseline());
    assert_eq!(g.len(), 1, "{g:?}");
    assert_eq!(g[0].install_dir, Path::new(r"D:\one"));
}

#[test]
fn trailing_dot_or_space_components_are_rejected() {
    for bad in [r"C:\Windows\System32 ", r"C:\Windows\System32.", r"C:\a\x.\b", r"C:\a\...\b", r"C:\a\ ", r"C:\a\x. ", r"C:\a\x ."] {
        assert_eq!(safe_dir(bad), None, "{bad:?}");
    }
    assert!(safe_dir(r"C:\a\x.y\b z").is_some());
    let lib = Path::new(ROOT);
    for dir in [" ", "...", "x. ", "x.", "x "] {
        assert!(steam::from_manifest(&acf("5", "N", "4", dir), lib, baseline()).is_none(), "{dir:?}");
    }
    assert!(epic::from_item(item("a", "n", "c", r"C:\Windows\System32 ").as_bytes(), baseline()).is_none());
    assert!(epic::from_item(item("a", "n", "c", r"C:\Windows\System32.").as_bytes(), baseline()).is_none());
}

#[test]
fn epic_dlc_is_not_a_tile_and_the_base_game_wins_over_an_earlier_sorting_dlc() {
    let m = r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests";
    let s = FakeSys::new()
        .env("ProgramData", r"C:\ProgramData")
        .file(&format!(r"{m}\0-dlc.item"), &fx("epic/dlc.item"))
        .file(&format!(r"{m}\good.item"), &fx("epic/good.item"));
    let all = discover(&s, baseline());
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].key.id, "Ginger");
    assert_eq!(all[0].title, "Ginger: Beyond the Crown");
    assert_eq!(
        all[0].launch_uri().as_deref(),
        Some("com.epicgames.launcher://apps/3ea1c0f6a9b24d5f8e7d6c5b4a392817%3A9f8e7d6c5b4a39281706f5e4d3c2b1a0%3AGinger?action=launch&silent=true")
    );
    assert!(epic::from_item(&fx("epic/dlc.item"), baseline()).is_none());
    // empty, missing and self-referencing MainGameAppName are base games
    for main in [serde_json::json!(""), serde_json::json!("A"), serde_json::Value::Null] {
        let mut v: serde_json::Value = serde_json::from_str(&item("A", "n", "c", r"D:\g")).unwrap();
        v["MainGameAppName"] = main;
        assert!(epic::from_item(v.to_string().as_bytes(), baseline()).is_some());
    }
}

fn padded_acf(i: u32, pad: usize) -> String {
    format!("\"AppState\" {{ \"appid\" \"{i}\" \"name\" \"G\" \"StateFlags\" \"4\" \"installdir\" \"g{i}\" \"pad\" \"{}\" }}", "x".repeat(pad))
}

#[test]
fn manifests_over_64_kib_and_a_total_budget_are_enforced() {
    let base = || FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S");
    let s = base().file(r"C:\S\steamapps\appmanifest_5.acf", padded_acf(5, 65 * 1024).as_bytes());
    assert!(steam::discover(&s, baseline()).is_empty(), "over 64 KiB");
    let s = base().file(r"C:\S\steamapps\appmanifest_5.acf", padded_acf(5, 60 * 1024).as_bytes());
    assert_eq!(steam::discover(&s, baseline()).len(), 1);
    // 1000 manifests of ~60 KiB: the 32 MiB budget stops the scan long before the end
    let mut s = base();
    for i in 1..=1000u32 {
        s = s.file(&format!(r"C:\S\steamapps\appmanifest_{i}.acf"), padded_acf(i, 60 * 1024).as_bytes());
    }
    let n = steam::discover(&s, baseline()).len();
    assert!(n > 400 && n < 700, "{n}");
    // Epic: same rules
    let big = serde_json::json!({"AppName": "a", "CatalogNamespace": "n", "CatalogItemId": "c", "InstallLocation": r"D:\g", "Pad": "x".repeat(65 * 1024)});
    assert!(epic::from_item(big.to_string().as_bytes(), baseline()).is_none());
    let mut s = FakeSys::new().env("ProgramData", r"C:\ProgramData");
    for i in 0..1000 {
        let v = serde_json::json!({"AppName": format!("a{i}"), "CatalogNamespace": "n", "CatalogItemId": "c", "InstallLocation": format!(r"D:\g{i}"), "Pad": "x".repeat(60 * 1024)});
        s = s.file(&format!(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests\{i}.item"), v.to_string().as_bytes());
    }
    let n = epic::discover(&s, baseline()).len();
    assert!(n > 400 && n < 700, "{n}");
}

#[test]
fn duplicate_library_spellings_are_one_library() {
    let v = r#""libraryfolders" { "0" { "path" "D:\\Lib" } "1" { "path" "d:/lib/" } "2" { "path" "D:\\Lib\\." } "3" { "path" "E:\\Other" } }"#;
    assert_eq!(steam::libraries(v), [Path::new(r"D:\Lib"), Path::new(r"E:\Other")]);
}

#[test]
fn junk_files_cannot_push_manifests_out_of_the_listing() {
    // 5000 junk names sort before the real manifest in the fake, and the filter runs before the limit
    let mut s = FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S");
    for i in 0..5000 {
        s = s.file(&format!(r"C:\S\steamapps\a-junk{i}.tmp"), b"");
    }
    s = s.file(r"C:\S\steamapps\appmanifest_5.acf", acf("5", "Real", "4", "g").as_bytes());
    assert_eq!(steam::discover(&s, baseline()).len(), 1);
    let d = std::env::temp_dir().join(format!("recorder-test-{}-junk", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for i in 0..300 {
        std::fs::write(d.join(format!("junk{i}.tmp")), b"").unwrap();
    }
    std::fs::write(d.join("appmanifest_5.acf"), b"x").unwrap();
    let got = recorder::games::sys::RealSys.list_matching(&d, &|n, dir| !dir && n.starts_with("appmanifest_"), 1);
    assert_eq!(got, [("appmanifest_5.acf".to_string(), false)]);
    assert_eq!(recorder::games::sys::RealSys.list_matching(&d, &|_, _| true, 7).len(), 7);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn unreadable_roots_are_reported_by_scan() {
    let sc = recorder::games::scan(&FakeSys::new(), baseline());
    assert!(sc.steam_unread && sc.epic_unread && sc.games.is_empty());
    // root known but its library list missing: Steam is unread (other libraries unknown)
    let s = FakeSys::new().reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S").file(r"C:\S\steamapps\appmanifest_5.acf", acf("5", "G", "4", "g").as_bytes());
    let sc = recorder::games::scan(&s, baseline());
    assert!(sc.steam_unread && sc.games.len() == 1);
    let sc = recorder::games::scan(&steam_machine(), baseline());
    assert!(!sc.steam_unread && sc.steam_libs_unread.is_empty());
    // a library whose steamapps folder is gone is reported by root
    let s = FakeSys::new()
        .reg(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath", r"C:\S")
        .file(r"C:\S\steamapps\libraryfolders.vdf", br#""libraryfolders" { "0" { "path" "C:\\S" } "1" { "path" "Z:\\Gone" } }"#)
        .file(r"C:\S\steamapps\appmanifest_5.acf", acf("5", "G", "4", "g").as_bytes());
    let sc = recorder::games::scan(&s, baseline());
    assert_eq!(sc.steam_libs_unread, [Path::new(r"Z:\Gone")]);
    assert!(!sc.steam_unread);
}
