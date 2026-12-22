//! Message extraction for the i18n checks: `@tr(...)` in `.slint`, `tr`/`trf`/`trn` and `// tr` consts in Rust.
#![allow(dead_code)]
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub ctx: String,
    pub id: String,
    pub plural: Option<String>,
    pub file: String,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct PoEntry {
    pub ctx: String,
    pub id: String,
    pub plural: Option<String>,
    pub msgstr: Vec<String>,
    pub fuzzy: bool,
}

/// Reads a string literal starting at `b[i] == '"'`; returns (unescaped text, index after the closing quote).
fn string_at(b: &[char], mut i: usize) -> (String, usize) {
    let mut s = String::new();
    i += 1;
    while i < b.len() && b[i] != '"' {
        if b[i] == '\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                'n' => s.push('\n'),
                't' => s.push('\t'),
                // `\` at the end of a line: the newline and the next line's indent are not part of the text
                '\n' => i = skip_ws(b, i) - 1,
                'u' if b.get(i + 1) == Some(&'{') => {
                    let hex: String = b[i + 2..].iter().take_while(|c| **c != '}').collect();
                    i += 2 + hex.len();
                    s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                c => s.push(c),
            }
        } else {
            s.push(b[i]);
        }
        i += 1;
    }
    (s, i + 1)
}

fn skip_ws(b: &[char], mut i: usize) -> usize {
    while i < b.len() && b[i].is_whitespace() {
        i += 1;
    }
    i
}

fn line_of(b: &[char], i: usize) -> usize {
    b[..i.min(b.len())].iter().filter(|&&c| c == '\n').count() + 1
}

fn ident_before(b: &[char], end: usize) -> bool {
    end > 0 && (b[end - 1].is_alphanumeric() || b[end - 1] == '_' || b[end - 1] == '-' || b[end - 1] == '.')
}

/// Comment- and string-aware walk; `on_code(i)` is called at every code position.
fn walk(b: &[char], mut on_code: impl FnMut(usize) -> Option<usize>) {
    let mut i = 0;
    while i < b.len() {
        if b[i] == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if b[i] == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if let Some(next) = on_code(i) {
            i = next;
        } else if b[i] == '"' {
            i = string_at(b, i).1;
        } else if b[i] == '\'' && b.get(i + 2) == Some(&'\'') {
            i += 3; // char literal like '"'
        } else {
            i += 1;
        }
    }
}

fn starts(b: &[char], i: usize, word: &str) -> bool {
    word.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c))
}

pub fn scan_slint(src: &str, file: &str) -> Vec<Msg> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut ctx = String::new();
    walk(&b, |i| {
        for kw in ["component ", "global "] {
            if starts(&b, i, kw) && !ident_before(&b, i) {
                let j = skip_ws(&b, i + kw.len());
                let name: String = b[j..].iter().take_while(|c| c.is_alphanumeric() || **c == '_' || **c == '-').collect();
                ctx = name;
                return Some(j);
            }
        }
        if !starts(&b, i, "@tr(") {
            return None;
        }
        let mut j = skip_ws(&b, i + 4);
        if b.get(j) != Some(&'"') {
            return Some(j);
        }
        let (first, k) = string_at(&b, j);
        j = skip_ws(&b, k);
        let (mut c, mut id) = (ctx.clone(), first);
        if starts(&b, j, "=>") {
            j = skip_ws(&b, j + 2);
            let (s, k) = string_at(&b, j);
            c = id;
            id = s;
            j = skip_ws(&b, k);
        }
        let mut plural = None;
        if b.get(j) == Some(&'|') {
            j = skip_ws(&b, j + 1);
            let (s, k) = string_at(&b, j);
            plural = Some(s);
            j = k;
        }
        out.push(Msg { ctx: c, id, plural, file: file.into(), line: line_of(&b, i) });
        Some(j)
    });
    out
}

pub fn scan_rust(src: &str, file: &str) -> Vec<Msg> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    walk(&b, |i| {
        for f in ["trn(", "trf(", "tr("] {
            if starts(&b, i, f) && !ident_before(&b, i) {
                let j = skip_ws(&b, i + f.len());
                if b.get(j) != Some(&'"') {
                    return Some(j);
                }
                let (id, k) = string_at(&b, j);
                let mut end = k;
                let mut plural = None;
                if f == "trn(" {
                    let j2 = skip_ws(&b, k);
                    if b.get(j2) == Some(&',') {
                        let j3 = skip_ws(&b, j2 + 1);
                        if b.get(j3) == Some(&'"') {
                            let (p, k3) = string_at(&b, j3);
                            plural = Some(p);
                            end = k3;
                        }
                    }
                }
                out.push(Msg { ctx: "rs".into(), id, plural, file: file.into(), line: line_of(&b, i) });
                return Some(end);
            }
        }
        None
    });
    // a line ending in `// tr` (a const or a table): every literal on it is a message
    for (n, l) in src.lines().enumerate() {
        if l.trim_end().ends_with("// tr") {
            for (_, id) in literals(l) {
                out.push(Msg { ctx: "rs".into(), id, plural: None, file: file.into(), line: n + 1 });
            }
        }
    }
    out
}

/// Every string literal outside comments: (char index of the opening quote, unescaped text).
pub fn literals(src: &str) -> Vec<(usize, String)> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    walk(&b, |i| {
        if b[i] != '"' {
            return None;
        }
        let (s, end) = string_at(&b, i);
        out.push((i, s));
        Some(end)
    });
    out
}

/// (line, property, literal) for UI text properties bound to a plain string literal.
pub fn literal_bindings(src: &str, file: &str) -> Vec<(usize, String, String)> {
    let _ = file;
    const PROPS: [&str; 10] = ["text", "label", "title", "placeholder", "confirm-text", "cancel-text", "body", "badge", "message-title", "message-body"];
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    walk(&b, |i| {
        if ident_before(&b, i) {
            return None;
        }
        for p in PROPS.iter().copied().chain(["message-"]) {
            if !starts(&b, i, p) {
                continue;
            }
            let mut j = i + p.len();
            let mut name = p.to_string();
            if p == "message-" {
                while j < b.len() && (b[j].is_alphanumeric() || b[j] == '-') {
                    name.push(b[j]);
                    j += 1;
                }
            }
            if b.get(j) != Some(&':') {
                continue;
            }
            let k = skip_ws(&b, j + 1);
            if b.get(k) == Some(&'"') {
                let (s, end) = string_at(&b, k);
                let after = skip_ws(&b, end);
                if matches!(b.get(after), Some(';' | ',' | '}')) {
                    out.push((line_of(&b, i), name, s));
                }
                return Some(end);
            }
        }
        None
    });
    out
}

pub fn read_po(path: &Path) -> Vec<PoEntry> {
    let f = rspolib::pofile(path.to_str().unwrap()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    f.entries
        .into_iter()
        .filter(|e| !e.obsolete && !e.msgid.is_empty())
        .map(|e| {
            let fuzzy = e.fuzzy();
            let e = e.unescaped().unwrap();
            let msgstr = if e.msgid_plural.is_some() { e.msgstr_plural.clone() } else { vec![e.msgstr.clone().unwrap_or_default()] };
            PoEntry { ctx: e.msgctxt.unwrap_or_default(), id: e.msgid, plural: e.msgid_plural, msgstr, fuzzy }
        })
        .collect()
}
