//! Compiles the UI with bundled translations and generates `$OUT_DIR/catalog.rs` (the Rust-side strings,
//! `msgctxt "rs"`) from the same `.po` files, so the app needs no runtime translation crate.

use std::fmt::Write as _;

/// Column order of `CATALOG` / `PLURALS`; must match `recorder::i18n::Lang` (index - 1).
const LANGS: [&str; 4] = ["vi", "fr", "zh_CN", "ja"];

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_bundled_translations("i18n");
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
    // The generated `App` (~360 KiB) is built by value on the main thread's stack and needs ~1.5 MiB
    // there; the Windows default of 1 MiB overflows (0xc00000fd). Reserve 16 MiB, commit 1 MiB.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=recorder-rs=/STACK:16777216,1048576");
    }

    println!("cargo:rerun-if-changed=i18n");
    let mut singles: std::collections::BTreeMap<String, [String; 4]> = Default::default();
    let mut plurals: std::collections::BTreeMap<String, [[String; 2]; 4]> = Default::default();
    for (col, lang) in LANGS.iter().enumerate() {
        let path = format!("i18n/{lang}/LC_MESSAGES/recorder-rs.po");
        println!("cargo:rerun-if-changed={path}");
        let file = rspolib::pofile(path.as_str()).unwrap_or_else(|e| panic!("{path}: {e}"));
        for e in file.entries {
            if e.msgctxt.as_deref() != Some("rs") || e.obsolete || e.fuzzy() {
                continue;
            }
            let e = e.unescaped().unwrap_or_else(|err| panic!("{path}: {err}"));
            if e.msgid_plural.is_some() {
                let forms = plurals.entry(e.msgid.clone()).or_default();
                for (i, s) in e.msgstr_plural.iter().take(2).enumerate() {
                    forms[col][i] = s.clone();
                }
            } else {
                singles.entry(e.msgid.clone()).or_default()[col] = e.msgstr.clone().unwrap_or_default();
            }
        }
    }
    // BTreeMap: sorted by msgid, which `tr` binary-searches.
    let mut out = String::from("static CATALOG: &[(&str, [&str; 4])] = &[\n");
    for (id, cols) in &singles {
        writeln!(out, "    ({id:?}, [{:?}, {:?}, {:?}, {:?}]),", cols[0], cols[1], cols[2], cols[3]).unwrap();
    }
    out.push_str("];\nstatic PLURALS: &[(&str, [[&str; 2]; 4])] = &[\n");
    for (id, c) in &plurals {
        writeln!(out, "    ({id:?}, [{:?}, {:?}, {:?}, {:?}]),", c[0], c[1], c[2], c[3]).unwrap();
    }
    out.push_str("];\n");
    std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("catalog.rs"), out).unwrap();
}
