//! Gaming-performance rules (spec 7): no hooks, no injection, no PrintWindow, no EcoQoS anywhere in `src/`.
use std::path::{Path, PathBuf};

const BANNED: [&str; 7] = ["SetWindowsHookEx", "WH_MOUSE_LL", "WH_KEYBOARD_LL", "CreateRemoteThread", "WriteProcessMemory", "PrintWindow", "SetProcessInformation"];
/// `file:symbol` pairs allowed to use a banned name; empty by design.
const ALLOW: [&str; 0] = [];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The source with comments removed (line and block); string literals are kept as code.
fn strip_comments(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let (mut out, mut i, mut in_str) = (String::new(), 0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

#[test]
fn comment_stripper_keeps_code() {
    assert_eq!(strip_comments("a // PrintWindow\nb /* WH_MOUSE_LL */ c"), "a \nb  c");
    assert!(strip_comments("x(\"// not a comment\") PrintWindow").contains("PrintWindow"));
}

#[test]
fn no_hooks_injection_or_printwindow() {
    let mut files = Vec::new();
    rs_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    assert!(files.len() > 20, "scanned {} files", files.len());
    let mut hits = Vec::new();
    for f in files {
        let code = strip_comments(&std::fs::read_to_string(&f).unwrap());
        for name in BANNED {
            let key = format!("{}:{name}", f.file_name().unwrap().to_string_lossy());
            if code.contains(name) && !ALLOW.contains(&key.as_str()) {
                hits.push(format!("{} uses {name}", f.display()));
            }
        }
    }
    assert!(hits.is_empty(), "{hits:#?}");
}
