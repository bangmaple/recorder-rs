//! i18n checks: bundled Slint translations, catalog completeness and safety, extraction, the Language row renders.
mod common;
#[path = "common/i18n_scan.rs"]
mod i18n_scan;
use common::ui::{capture, install_platform, window};
use i18n_scan::{literal_bindings, read_po, scan_rust, scan_slint, Msg};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

slint::slint! {
    import { Palette } from "std-widgets.slint";
    import { App, Pt, Lang, DeviceState } from "../ui/app.slint";
    export { App, Pt, Palette, Lang, DeviceState }
}

const LANGS: [&str; 4] = ["vi", "fr", "zh_CN", "ja"];
/// Flipped to true in T16 (C28): until then gaps are printed, not failed.
const STRICT_TRANSLATIONS: bool = false;
/// T15 flips this; T14 flips the phrase check.
const STRICT_LITERALS: bool = false;
const STRICT_PHRASES: bool = false;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

fn rel(p: &Path) -> String {
    p.strip_prefix(root()).unwrap().to_string_lossy().replace('\\', "/")
}

/// Every message the sources use (`.slint` @tr and Rust tr/trf/trn/`// tr` consts).
fn source_msgs() -> Vec<Msg> {
    let (mut sl, mut rs) = (Vec::new(), Vec::new());
    files(&root().join("ui"), "slint", &mut sl);
    files(&root().join("src"), "rs", &mut rs);
    let mut v = Vec::new();
    for p in sl {
        v.extend(scan_slint(&std::fs::read_to_string(&p).unwrap(), &rel(&p)));
    }
    for p in rs {
        // the catalog module's own unit tests use sample ids
        if rel(&p) != "src/i18n.rs" {
            v.extend(scan_rust(&std::fs::read_to_string(&p).unwrap(), &rel(&p)));
        }
    }
    v
}

fn po(lang: &str) -> Vec<i18n_scan::PoEntry> {
    read_po(&root().join(format!("i18n/{lang}/LC_MESSAGES/recorder-rs.po")))
}

fn report(name: &str, strict: bool, gaps: &[String]) {
    for g in gaps {
        eprintln!("{name}: {g}");
    }
    assert!(!strict || gaps.is_empty(), "{name}: {} gap(s)", gaps.len());
}

fn placeholders(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut rest = s;
    while let Some(o) = rest.find('{') {
        let Some(c) = rest[o..].find('}') else { break };
        v.push(rest[o..o + c + 1].to_string());
        rest = &rest[o + c + 1..];
    }
    v.sort();
    v
}

fn app(lang: &str, dark: bool, w: u32, h: u32) -> (App, std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>) {
    install_platform();
    let ui = App::new().expect("app");
    ui.show().expect("show");
    let win = window(w, h);
    ui.global::<Palette>().set_color_scheme(if dark { slint::language::ColorScheme::Dark } else { slint::language::ColorScheme::Light });
    slint::select_bundled_translation(lang).expect("bundled translation");
    let font = match lang {
        "zh_CN" => "Microsoft YaHei UI",
        "ja" => "Yu Gothic UI",
        _ => "",
    };
    ui.global::<Lang>().set_font(font.into());
    ui.set_page(1);
    (ui, win)
}

#[test]
fn select_fr_translates_a_label() {
    let (ui, _win) = app("fr", false, 720, 520);
    assert_eq!(ui.get_language_label(), "Langue");
    slint::select_bundled_translation("").unwrap();
    assert_eq!(ui.get_language_label(), "Language");
    slint::select_bundled_translation("ja").unwrap();
    assert_eq!(ui.get_language_label(), "言語");
}

/// PNGs of the General page (Language row first) for review: target/tmp/ui-renders/i18n-<lang>-<scheme>-<w>x<h>.png.
#[test]
fn language_row_renders() {
    for lang in ["", "fr", "vi", "zh_CN", "ja"] {
        for dark in [false, true] {
            for (w, h) in [(640, 480), (720, 520)] {
                let (ui, win) = app(lang, dark, w, h);
                let shot = capture(ui.window(), &win, w, h);
                let at = ui.get_language_at();
                assert!(at.x > 0.0 && at.x < w as f32 && at.y > 0.0 && at.y < h as f32, "{lang}: row on screen");
                let name = if lang.is_empty() { "en" } else { lang };
                shot.save_png(&format!("i18n-{name}-{}-{w}x{h}", if dark { "dark" } else { "light" }));
            }
        }
    }
    let fonts = Path::new("C:/Windows/Fonts");
    if !fonts.join("msyh.ttc").exists() || !fonts.join("YuGothM.ttc").exists() {
        eprintln!("CJK fonts missing: render PNGs not representative");
    }
}

/// PNGs of the Home page (tiles + Screen/HDMI/Game segment): target/tmp/ui-renders/home-<lang>-<scheme>-<w>x<h>.png.
#[test]
fn home_renders() {
    for lang in ["", "fr"] {
        for dark in [false, true] {
            for (w, h) in [(640, 480), (1280, 720)] {
                let (ui, win) = app(lang, dark, w, h);
                ui.set_page(0);
                let shot = capture(ui.window(), &win, w, h);
                let name = if lang.is_empty() { "en" } else { lang };
                shot.save_png(&format!("home-{name}-{}-{w}x{h}", if dark { "dark" } else { "light" }));
            }
        }
    }
}

#[test]
fn every_key_translated_in_all_languages() {
    let keys: BTreeSet<(String, String)> = source_msgs().into_iter().map(|m| (m.ctx, m.id)).collect();
    let mut gaps = Vec::new();
    for lang in LANGS {
        let entries = po(lang);
        for (ctx, id) in &keys {
            let ok = entries.iter().any(|e| &e.ctx == ctx && &e.id == id && !e.fuzzy && e.msgstr.iter().all(|s| !s.is_empty()));
            if !ok {
                gaps.push(format!("{lang}: missing [{ctx}] {id:?}"));
            }
        }
    }
    report("every_key_translated_in_all_languages", STRICT_TRANSLATIONS, &gaps);
}

/// fr has two plural forms (n > 1): a plural entry with another count would index out of the catalog.
fn plural_forms_ok(lang: &str, e: &i18n_scan::PoEntry) -> bool {
    e.plural.is_none() || lang != "fr" || e.msgstr.len() == 2
}

#[test]
fn fr_plurals_need_two_forms() {
    // the catalog has no plurals yet, so the rule is also checked over a fixture
    let mut e = i18n_scan::PoEntry { ctx: "rs".into(), id: "{0} file".into(), plural: Some("{0} files".into()), msgstr: vec!["{0} fichier".into()], fuzzy: false };
    assert!(!plural_forms_ok("fr", &e));
    e.msgstr.push("{0} fichiers".into());
    assert!(plural_forms_ok("fr", &e));
}

#[test]
fn placeholders_match() {
    for lang in LANGS {
        for e in po(lang) {
            assert!(plural_forms_ok(lang, &e), "{lang}: plural {:?} needs 2 forms", e.id);
            for s in e.msgstr.iter().filter(|s| !s.is_empty()) {
                let mut want = placeholders(&e.id);
                if let Some(p) = &e.plural {
                    // a one-form language may drop the count placeholder only if neither English form lacks it
                    want = placeholders(p).max(want);
                }
                assert_eq!(placeholders(s), want, "{lang}: [{}] {:?} -> {s:?}", e.ctx, e.id);
            }
        }
    }
}

#[test]
fn no_invisible_chars_in_catalog() {
    for lang in LANGS {
        for e in po(lang) {
            for s in &e.msgstr {
                // a line break is layout, when the source text has one too
                assert!(!s.chars().any(|c| recorder::control::names::is_invisible(c) && !(c == '\n' && e.id.contains('\n'))), "{lang}: invisible char in {:?}", e.id);
            }
        }
    }
}

#[test]
fn no_placeholder_phrases() {
    let bad = ["not available yet", "coming soon", "available soon", "not yet", "later", "planned"];
    let gaps: Vec<String> = source_msgs()
        .into_iter()
        .filter(|m| bad.iter().any(|b| m.id.to_lowercase().contains(b)))
        .map(|m| format!("{}:{} {:?}", m.file, m.line, m.id))
        .collect();
    report("no_placeholder_phrases", STRICT_PHRASES, &gaps);
}

#[test]
fn no_hardcoded_ui_literals() {
    let allow = std::fs::read_to_string(root().join("i18n/allow.txt")).unwrap();
    let allow: BTreeSet<&str> = allow.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).collect();
    let mut sl = Vec::new();
    files(&root().join("ui"), "slint", &mut sl);
    let mut gaps = Vec::new();
    for p in sl {
        let f = rel(&p);
        if allow.contains(format!("file:{f}").as_str()) {
            continue;
        }
        for (line, prop, lit) in literal_bindings(&std::fs::read_to_string(&p).unwrap(), &f) {
            if lit.chars().any(char::is_alphabetic) && !allow.contains(lit.as_str()) {
                gaps.push(format!("{f}:{line} {prop}: {lit:?}"));
            }
        }
    }
    report("no_hardcoded_ui_literals", STRICT_LITERALS, &gaps);
}

#[test]
fn no_stale_entries() {
    let keys: BTreeSet<(String, String)> = source_msgs().into_iter().map(|m| (m.ctx, m.id)).collect();
    for lang in LANGS {
        for e in po(lang) {
            if !keys.contains(&(e.ctx.clone(), e.id.clone())) && e.ctx != "rs" {
                eprintln!("no_stale_entries (warning): {lang} [{}] {:?}", e.ctx, e.id);
            }
        }
    }
}

fn cells(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) >= 0x1100 { 2 } else { 1 }).sum()
}

#[test]
fn width_budgets() {
    let text = std::fs::read_to_string(root().join("i18n/budgets.txt")).unwrap();
    let mut gaps = Vec::new();
    for l in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let (id, max) = l.split_once('\t').expect("msgid<TAB>max");
        let max: usize = max.trim().parse().unwrap();
        for lang in LANGS {
            for e in po(lang).into_iter().filter(|e| e.id == id) {
                for s in e.msgstr.iter().filter(|s| cells(s) > max) {
                    gaps.push(format!("{lang}: {id:?} -> {s:?} ({} > {max})", cells(s)));
                }
            }
        }
    }
    report("width_budgets", STRICT_TRANSLATIONS, &gaps);
}

#[test]
fn extractor_finds_all_forms() {
    let slint = r#"
        // @tr("in a comment")
        export component Foo inherits Rectangle {
            Text { text: @tr("Plain"); }
            Text { text: @tr("Menu" => "Open"); }
            Text { text: @tr("{n} file" | "{n} files" % count); }
            Text { text: "say @tr(\"no\")"; }
        }
        global G { out property <string> s: @tr("In global"); }
    "#;
    let got: Vec<(String, String, Option<String>)> = scan_slint(slint, "x.slint").into_iter().map(|m| (m.ctx, m.id, m.plural)).collect();
    assert_eq!(
        got,
        vec![
            ("Foo".into(), "Plain".into(), None),
            ("Menu".into(), "Open".into(), None),
            ("Foo".into(), "{n} file".into(), Some("{n} files".into())),
            ("G".into(), "In global".into(), None),
        ]
    );
    let rust = r#"
        const SHOWN: &str = "Shown const"; // tr
        const HIDDEN: &str = "Not shown";
        fn f() { tr("One"); trf("Two {0}", &[&1]); trn("{0} cat", "{0} cats", 2, &[&2]); let _ = "tr(\"no\")"; // tr("no")
        }
    "#;
    let got: Vec<(String, Option<String>)> = scan_rust(rust, "x.rs").into_iter().map(|m| (m.id, m.plural)).collect();
    assert_eq!(
        got,
        vec![("One".into(), None), ("Two {0}".into(), None), ("{0} cat".into(), Some("{0} cats".into())), ("Shown const".into(), None)]
    );
    let lits = literal_bindings("Text { text: \"Hi\"; } Text { text: @tr(\"Ok\"); } X { message-title: \"T\"; }", "x");
    assert_eq!(lits.iter().map(|l| (l.1.as_str(), l.2.as_str())).collect::<Vec<_>>(), vec![("text", "Hi"), ("message-title", "T")]);
}

fn po_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}

/// `cargo test --test i18n -- --ignored regenerate_pot`: writes i18n/recorder-rs.pot and appends new msgids to each .po.
#[test]
#[ignore]
fn regenerate_pot() {
    let mut seen = BTreeSet::new();
    let mut pot = String::from("msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n");
    let mut msgs = source_msgs();
    msgs.retain(|m| seen.insert((m.ctx.clone(), m.id.clone())));
    let entry = |m: &Msg| {
        let mut s = format!("\n#: {}:{}\nmsgctxt {}\nmsgid {}\n", m.file, m.line, po_str(&m.ctx), po_str(&m.id));
        match &m.plural {
            Some(p) => s += &format!("msgid_plural {}\nmsgstr[0] \"\"\nmsgstr[1] \"\"\n", po_str(p)),
            None => s += "msgstr \"\"\n",
        }
        s
    };
    for m in &msgs {
        pot += &entry(m);
    }
    std::fs::write(root().join("i18n/recorder-rs.pot"), pot).unwrap();
    for lang in LANGS {
        let path = root().join(format!("i18n/{lang}/LC_MESSAGES/recorder-rs.po"));
        let have: BTreeSet<(String, String)> = po(lang).into_iter().map(|e| (e.ctx, e.id)).collect();
        let mut add = String::new();
        for m in msgs.iter().filter(|m| !have.contains(&(m.ctx.clone(), m.id.clone()))) {
            add += &entry(m);
        }
        if !add.is_empty() {
            let mut s = std::fs::read_to_string(&path).unwrap();
            s += &add;
            std::fs::write(&path, s).unwrap();
        }
    }
}

#[test]
fn device_dialog_renders_fr() {
    for dark in [false, true] {
        let (ui, win) = app("fr", dark, 640, 480);
        ui.set_page(0);
        ui.global::<DeviceState>().set_open(true);
        let shot = capture(ui.window(), &win, 640, 480);
        shot.save_png(&format!("device-fr-{}-640x480", if dark { "dark" } else { "light" }));
    }
}

/// PNGs of the General page scrolled to the Screenshots row: target/tmp/ui-renders/shots-<lang>-<scheme>-<w>x<h>-<n>.png.
#[test]
fn screenshots_row_renders() {
    use slint::platform::WindowEvent;
    for lang in ["", "fr"] {
        for dark in [false, true] {
            for (w, h) in [(640, 480), (1280, 720)] {
                let (ui, win) = app(lang, dark, w, h);
                ui.set_page(1);
                for step in 0..3 {
                    win.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(w as f32 / 2.0, h as f32 / 2.0), delta_x: 0.0, delta_y: if step == 0 { 0.0 } else { -260.0 } });
                    let shot = capture(ui.window(), &win, w, h);
                    let name = if lang.is_empty() { "en" } else { lang };
                    shot.save_png(&format!("shots-{name}-{}-{w}x{h}-{step}", if dark { "dark" } else { "light" }));
                }
            }
        }
    }
}

/// `trf`/`trn` fill `{0}`, `{1}`… only: a bare `{}` is shown as is.
#[test]
fn filled_messages_use_numbered_slots() {
    fn walk(dir: &std::path::Path, bad: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, bad);
            } else if p.extension().is_some_and(|x| x == "rs") {
                for (n, line) in std::fs::read_to_string(&p).unwrap().lines().enumerate() {
                    let call = line.find("trf(\"").or_else(|| line.find("trn(\""));
                    if call.is_some_and(|at| line[at..].split('"').nth(1).is_some_and(|id| id.contains("{}"))) {
                        bad.push(format!("{}:{}", p.display(), n + 1));
                    }
                }
            }
        }
    }
    let mut bad = Vec::new();
    walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut bad);
    assert!(bad.is_empty(), "{bad:?}");
}

/// The GPUI app reads context `rs` only (build.rs): an empty `rs` entry hides a translation another context has.
#[test]
fn an_rs_entry_is_not_empty_while_another_context_translates_it() {
    let mut gaps = Vec::new();
    for lang in LANGS {
        // blocks of the file: (context is rs, msgid, has a translation)
        let text = std::fs::read_to_string(root().join(format!("i18n/{lang}/LC_MESSAGES/recorder-rs.po"))).unwrap();
        let entries: Vec<(bool, &str, bool)> = text
            .split("\n\n")
            .filter(|b| !b.contains("msgid_plural"))
            .filter_map(|b| {
                let msgid = b.lines().find_map(|l| l.strip_prefix("msgid "))?;
                let msgstr = b.lines().find_map(|l| l.strip_prefix("msgstr "))?;
                Some((b.contains("msgctxt \"rs\""), msgid, msgstr != "\"\""))
            })
            .collect();
        let done: std::collections::HashSet<&str> = entries.iter().filter(|e| e.2).map(|e| e.1).collect();
        gaps.extend(entries.iter().filter(|e| e.0 && !e.2 && done.contains(e.1)).map(|e| format!("{lang}: {}", e.1)));
    }
    assert!(gaps.is_empty(), "{} hidden translations, first: {:?}", gaps.len(), &gaps[..gaps.len().min(3)]);
}
