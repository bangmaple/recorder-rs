//! Valve KeyValues text (libraryfolders.vdf, appmanifest_*.acf). Input is untrusted: any local process can write it.

pub const MAX_BYTES: usize = 1 << 20;
pub const MAX_DEPTH: usize = 32;
pub const MAX_ENTRIES: usize = 65_536;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Str(String),
    Map(Vec<(String, Node)>),
}

impl Node {
    /// Case-insensitive; with duplicate keys the last one wins (Steam rewrites files by appending).
    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Map(v) => v.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, n)| n),
            Node::Str(_) => None,
        }
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Node::Str(s) => Some(s),
            Node::Map(_) => None,
        }
    }
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() {
        if b[*i].is_ascii_whitespace() {
            *i += 1;
        } else if b[*i] == b'/' && b.get(*i + 1) == Some(&b'/') {
            while *i < b.len() && b[*i] != b'\n' {
                *i += 1;
            }
        } else {
            break;
        }
    }
}

/// `b[*i]` is the opening quote. Escapes `\\ \" \n \t`; any other `\x` is kept as written.
fn quoted(b: &[u8], i: &mut usize) -> Result<String, String> {
    let mut out = Vec::new();
    *i += 1;
    loop {
        match b.get(*i) {
            None => return Err("unterminated string".into()),
            Some(b'"') => {
                *i += 1;
                return String::from_utf8(out).map_err(|_| "invalid text".to_string());
            }
            Some(b'\\') => {
                match b.get(*i + 1) {
                    None => return Err("unterminated string".into()),
                    Some(b'n') => out.push(b'\n'),
                    Some(b't') => out.push(b'\t'),
                    Some(b'\\') => out.push(b'\\'),
                    Some(b'"') => out.push(b'"'),
                    Some(c) => out.extend([b'\\', *c]),
                }
                *i += 2;
            }
            Some(c) => {
                out.push(*c);
                *i += 1;
            }
        }
    }
}

/// The result is a `Map` of the top-level pairs. Caps are checked before any allocation that grows with the input.
/// Single pass with an explicit stack (no recursion); error texts are fixed and never echo the input.
pub fn parse(text: &str) -> Result<Node, String> {
    if text.len() > MAX_BYTES {
        return Err("file too large".into());
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\0') {
        return Err("NUL in text".into());
    }
    let b = text.as_bytes();
    let mut i = 0;
    let mut entries = 0usize;
    // (key of this map in its parent, pairs so far); element 0 is the root
    let mut stack: Vec<(String, Vec<(String, Node)>)> = vec![(String::new(), Vec::new())];
    loop {
        skip_ws(b, &mut i);
        match b.get(i) {
            None => break,
            Some(b'}') => {
                i += 1;
                if stack.len() == 1 {
                    return Err("unbalanced }".into());
                }
                let (key, pairs) = stack.pop().ok_or("unbalanced }")?;
                stack.last_mut().ok_or("unbalanced }")?.1.push((key, Node::Map(pairs)));
            }
            Some(b'"') => {
                let key = quoted(b, &mut i)?;
                skip_ws(b, &mut i);
                entries += 1;
                if entries > MAX_ENTRIES {
                    return Err("too many entries".into());
                }
                match b.get(i) {
                    Some(b'"') => {
                        let val = quoted(b, &mut i)?;
                        stack.last_mut().ok_or("bad state")?.1.push((key, Node::Str(val)));
                    }
                    Some(b'{') => {
                        i += 1;
                        if stack.len() > MAX_DEPTH {
                            return Err("nesting too deep".into());
                        }
                        stack.push((key, Vec::new()));
                    }
                    _ => return Err("missing value".into()),
                }
            }
            Some(_) => return Err("unexpected token".into()),
        }
    }
    if stack.len() != 1 {
        return Err("missing }".into());
    }
    Ok(Node::Map(stack.pop().ok_or("bad state")?.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "\u{feff}\"libraryfolders\"\r\n{\r\n\t\"0\"\r\n\t{\r\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\r\n\t\t\"apps\" { \"228980\" \"1\" }\r\n\t}\r\n}\r\n";

    #[test]
    fn vdf_parses_nested_maps_escapes_and_comments() {
        let n = parse("\"a\" { \"b\" \"x\\\\y\\\"z\\n\" // c\n }").unwrap();
        assert_eq!(n.get("A").unwrap().str("b"), Some("x\\y\"z\n"));
    }

    #[test]
    fn vdf_duplicate_key_last_wins() {
        let n = parse("\"a\" \"1\"\n\"A\" \"2\"").unwrap();
        assert_eq!(n.str("a"), Some("2"));
    }

    #[test]
    fn vdf_tolerates_bom_and_crlf() {
        let n = parse(GOOD).unwrap();
        let p = n.get("libraryfolders").unwrap().get("0").unwrap().str("path");
        assert_eq!(p, Some("C:\\Program Files (x86)\\Steam"));
    }

    fn nested(n: usize) -> String {
        format!("{}{}", "\"k\" {".repeat(n), "}".repeat(n))
    }

    #[test]
    fn vdf_rejects_oversize_deep_and_unterminated() {
        let big = format!("\"a\" \"{}\"", "x".repeat(MAX_BYTES));
        assert!(parse(&big).is_err());
        let at_cap = format!("\"a\" \"{}\"", "x".repeat(MAX_BYTES - 8));
        assert!(parse(&at_cap).is_ok());
        assert!(parse(&nested(MAX_DEPTH + 1)).is_err());
        assert!(parse(&nested(MAX_DEPTH)).is_ok());
        for bad in ["\"a\" \"b", "\"a", "}", "\"a\" { \"b\" \"c\" } }", "\"a\" { \"b\" \"c\"", "a \"b\"", "\"a\" b", "\"a\"", "{", "\"a\" \"b\0\""] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn vdf_error_text_never_echoes_input() {
        let e = parse("\"secret-token\" \"unterminated").unwrap_err();
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn vdf_entry_count_is_capped() {
        let many = "\"k\" \"v\"\n".repeat(MAX_ENTRIES + 1);
        assert!(many.len() < MAX_BYTES);
        assert!(parse(&many).is_err());
        assert!(parse(&"\"k\" \"v\"\n".repeat(10_000)).is_ok());
    }

    #[test]
    fn vdf_never_panics_on_garbage() {
        for i in 0..=GOOD.len() {
            if GOOD.is_char_boundary(i) {
                let _ = parse(&GOOD[..i]);
            }
        }
        let mut x: u32 = 12345;
        let bytes: Vec<u8> = (0..2000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let _ = parse(&String::from_utf8_lossy(&bytes));
        let _ = parse(&"\"\\".repeat(500));
    }
}
