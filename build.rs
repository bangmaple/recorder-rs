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

    // the exe's own static imports are resolved from System32 only, so a system-named DLL beside it (Downloads) is not
    // loaded. MSVC linker only; `platform::process::harden_startup` covers later loads on every Windows build.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }

    embed_ffmpeg();
    embed_notices();
    embed_web();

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

/// Feature `remote`: `$OUT_DIR/web_assets.rs` includes every file of the committed phone page, `web/dist`.
fn embed_web() {
    if std::env::var_os("CARGO_FEATURE_REMOTE").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=web/dist");
    let root = std::path::Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("web").join("dist");
    let mut files = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut out = String::from("static FILES: &[(&str, &[u8])] = &[\n");
    for path in &files {
        let parts: Vec<_> = path.strip_prefix(&root).unwrap().iter().map(|p| p.to_str().expect("web/dist names must be UTF-8")).collect();
        writeln!(out, "    ({:?}, include_bytes!({path:?})),", format!("/{}", parts.join("/"))).unwrap();
    }
    out.push_str("];\n");
    std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("web_assets.rs"), out).unwrap();
}

/// The names that may be embedded (the same list as `packaging/windows/build.sh`).
fn allowed_payload(name: &str) -> bool {
    const LIBS: [&str; 8] = ["avcodec", "avdevice", "avfilter", "avformat", "avutil", "swresample", "swscale", "postproc"];
    name == "ffmpeg.exe"
        || name == "ffprobe.exe"
        || name.strip_suffix(".dll").and_then(|s| s.split_once('-')).is_some_and(|(lib, v)| {
            LIBS.contains(&lib) && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Feature `embed-ffmpeg` for Windows: `$OUT_DIR/payload.rs` includes every file (names: `allowed_payload`) of the folder
/// `RECORDER_FFMPEG_PAYLOAD` (ffmpeg.exe, ffprobe.exe and, for a shared build, their DLLs) with its SHA-256.
/// `$OUT_DIR/notices.txt` for `app::about`: a copy of `$RECORDER_NOTICES`, empty when unset.
fn embed_notices() {
    println!("cargo:rerun-if-env-changed=RECORDER_NOTICES");
    let text = match std::env::var_os("RECORDER_NOTICES") {
        Some(f) => {
            println!("cargo:rerun-if-changed={}", std::path::Path::new(&f).display());
            std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("RECORDER_NOTICES {f:?}: {e}"))
        }
        None => String::new(),
    };
    std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("notices.txt"), text).unwrap();
}

fn embed_ffmpeg() {
    use sha2::{Digest, Sha256};
    println!("cargo:rerun-if-env-changed=RECORDER_FFMPEG_PAYLOAD");
    let on = |v: &str| std::env::var(v).ok();
    if on("CARGO_FEATURE_EMBED_FFMPEG").is_none() || on("CARGO_CFG_TARGET_OS").as_deref() != Some("windows") {
        return;
    }
    let dir = std::env::var_os("RECORDER_FFMPEG_PAYLOAD").expect("feature embed-ffmpeg: set RECORDER_FFMPEG_PAYLOAD to the folder holding ffmpeg.exe and ffprobe.exe");
    let dir = std::fs::canonicalize(&dir).unwrap_or_else(|e| panic!("RECORDER_FFMPEG_PAYLOAD {dir:?}: {e}"));
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect();
    files.sort();
    let mut all = Sha256::new();
    let mut body = String::new();
    let mut names = Vec::new();
    for path in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let name = path.file_name().unwrap().to_str().expect("payload file names must be UTF-8");
        assert!(allowed_payload(name), "{name} is not a file an ffmpeg build ships: remove it from {}", dir.display());
        let sha: String = Sha256::digest(std::fs::read(path).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        all.update(format!("{name}\0{sha}\n"));
        writeln!(body, "    Payload {{ name: {name:?}, bytes: include_bytes!({path:?}), sha256: {sha:?} }},").unwrap();
        names.push(name.to_string());
    }
    for need in ["ffmpeg.exe", "ffprobe.exe"] {
        assert!(names.iter().any(|n| n == need), "{need} is missing from {}", dir.display());
    }
    // one folder per payload, so an upgraded app never overwrites files an older one is running
    let id: String = all.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    let out = format!("pub const ID: &str = {id:?};\npub static FILES: &[Payload] = &[\n{body}];\n");
    std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("payload.rs"), out).unwrap();
}
