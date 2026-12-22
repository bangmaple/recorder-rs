//! Every string the GPUI app shows has a translation in every language: a literal that reads like UI text must go
//! through `tr`/`trf`/`trn` (or sit on a line ending in `// tr`), or be listed in `i18n/gpui-allow.txt`.
#[path = "common/i18n_scan.rs"]
mod i18n_scan;
use i18n_scan::{literals, read_po, scan_rust};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rs_files(dir: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(root().join(dir)).unwrap().flatten() {
        let name = e.file_name().into_string().unwrap();
        let path = format!("{dir}/{name}");
        if name.starts_with("tests") {
            continue;
        }
        if e.path().is_dir() {
            rs_files(&path, out);
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// The GPUI binary and the shared code whose text it shows. `agent`, `cli` and `errlog` speak protocol and log
/// English.
fn ui_sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rs_files("src/bin/recorder-gpui", &mut files);
    rs_files("src/app", &mut files);
    files.retain(|f| !["src/app/agent.rs", "src/app/cli.rs", "src/app/errlog.rs"].contains(&f.as_str()));
    for f in ["editor/adjust_ui", "editor/flow", "editor/output_ui", "editor/session", "games/record", "games/sync", "update/card", "update/flow", "videos", "videos_state"] {
        files.push(format!("src/{f}.rs"));
    }
    files
        .into_iter()
        .map(|f| {
            let src = std::fs::read_to_string(root().join(&f)).unwrap().replace("\r\n", "\n");
            // inline unit tests show nothing
            let end = ["\n#[cfg(test)]\nmod ", "\n#[cfg(all(test"].iter().filter_map(|m| src.find(m)).min().unwrap_or(src.len());
            (f, src[..end].to_string())
        })
        .collect()
}

/// Reads like text for a person: a capitalised word, or two words.
fn looks_visible(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    let capital = c.len() > 1 && c[0].is_ascii_uppercase() && c[1].is_ascii_lowercase();
    let word = |w: &[char]| w.len() > 1 && w.iter().all(char::is_ascii_alphabetic);
    capital || c.split(|c| *c == ' ').collect::<Vec<_>>().windows(2).any(|w| word(w[0]) && word(w[1]))
}

#[test]
fn every_visible_string_is_translated() {
    let allow = std::fs::read_to_string(root().join("i18n/gpui-allow.txt")).unwrap();
    let allow: BTreeSet<&str> = allow.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).collect();
    let mut wanted = BTreeSet::new();
    let mut gaps = BTreeSet::new();
    for (file, src) in ui_sources() {
        let msgs = scan_rust(&src, &file);
        let known: BTreeSet<&str> = msgs.iter().flat_map(|m| [Some(m.id.as_str()), m.plural.as_deref()]).flatten().collect();
        let chars: Vec<char> = src.chars().collect();
        for (at, lit) in literals(&src) {
            let before: String = chars[at.saturating_sub(80)..at].iter().collect();
            let line = before.rsplit('\n').next().unwrap_or("");
            let call = before.trim_end();
            let hidden = line.contains("debug_selector") || ["expect(", "eprintln!(", "panic!(", ".id("].iter().any(|c| call.ends_with(c));
            let shown = [".child(", ".label(", ".placeholder(", "page_title(", ".title("].iter().any(|c| call.ends_with(c))
                && lit.chars().any(|c| c.is_ascii_lowercase());
            if !hidden && (shown || looks_visible(&lit)) && !known.contains(lit.as_str()) && !allow.contains(lit.trim_end()) {
                let n = chars[..at].iter().filter(|c| **c == '\n').count() + 1;
                gaps.insert(format!("{file}:{n} not translated: {lit:?}"));
            }
        }
        wanted.extend(msgs.into_iter().filter(|m| !allow.contains(m.id.as_str())).map(|m| (m.id, m.plural.is_some())));
    }
    for lang in ["vi", "fr", "zh_CN", "ja"] {
        let po = read_po(&root().join(format!("i18n/{lang}/LC_MESSAGES/recorder-rs.po")));
        for (id, plural) in &wanted {
            let ok = po.iter().any(|e| {
                e.ctx == "rs" && &e.id == id && e.plural.is_some() == *plural && !e.fuzzy && e.msgstr.iter().all(|s| !s.is_empty())
            });
            if !ok {
                gaps.insert(format!("{lang}: no translation for {id:?}"));
            }
        }
    }
    assert!(gaps.is_empty(), "{} gap(s):\n{}", gaps.len(), gaps.into_iter().collect::<Vec<_>>().join("\n"));
}
