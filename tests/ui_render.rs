mod common;
use common::ui::{luma, render, Scheme};

#[test]
fn gallery_renders_light_and_dark() {
    for (name, scheme) in [("light", Scheme::Light), ("dark", Scheme::Dark)] {
        let shot = render(Some(scheme));
        assert_eq!((shot.width, shot.height), (common::ui::W, common::ui::H));
        let first = shot.pixel(0, 0);
        assert!(
            shot.rgba.chunks_exact(4).any(|p| [p[0], p[1], p[2]] != first),
            "{name} render is blank"
        );
        shot.save_png(&format!("gallery-{name}"));
    }
}

#[test]
fn theme_follows_color_scheme() {
    let dark = render(Some(Scheme::Dark)).mean_luma();
    let light = render(Some(Scheme::Light)).mean_luma();
    assert!(dark < 60.0, "dark mean luma {dark}");
    assert!(light > 190.0, "light mean luma {light}");
}

#[test]
fn rec_button_is_red() {
    for scheme in [Scheme::Light, Scheme::Dark] {
        let shot = render(Some(scheme));
        let [r, g, b] = shot.pixel(shot.rec.0, shot.rec.1 - 14); // above the label glyphs
        for (got, want) in [(r, 220i32), (g, 38), (b, 38)] {
            assert!((got as i32 - want).abs() <= 12, "REC pixel {r},{g},{b} not near 220,38,38");
        }
    }
}

#[test]
fn no_slint_file_assigns_palette_color_scheme() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).expect("read ui dir") {
            let p = e.expect("dir entry").path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "slint") {
                out.push(p);
            }
        }
    }
    // `name` assigned or bound: `name =` (not `==`), `name <=>`, `<=> name`, or (color-scheme only,
    // `colon`) a bare `name:` binding at the start of a statement. Reads like `c ? a.name : b` are fine.
    fn assigns(text: &str, name: &str, colon: bool) -> bool {
        text.match_indices(name).any(|(i, m)| {
            let before = text[..i].trim_end();
            // skip a `Palette.` style qualifier so `<=> StdPalette.color-scheme` is seen
            let qualified_before = text[..i].trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == '-').trim_end();
            let rest = text[i + m.len()..].trim_start();
            (rest.starts_with('=') && !rest.starts_with("=="))
                || rest.starts_with("<=>")
                || qualified_before.ends_with("<=>")
                || (colon
                    && rest.starts_with(':')
                    && !text[..i].ends_with('.')
                    && (before.is_empty() || before.ends_with(['{', '}', ';'])))
        })
    }
    // drop `//` and `/* */` comments (a comment line must not hide a binding); `//` or `/*` inside a
    // string literal (`@image-url("a//b.svg")`) is not a comment, so quote state is tracked
    fn strip_comments(t: &str) -> String {
        let (mut out, mut it) = (String::new(), t.chars().peekable());
        let mut in_str = false;
        while let Some(c) = it.next() {
            if in_str {
                out.push(c);
                match c {
                    '\\' => out.extend(it.next()),
                    '"' => in_str = false,
                    _ => {}
                }
                continue;
            }
            match (c, it.peek()) {
                ('"', _) => {
                    in_str = true;
                    out.push(c);
                }
                ('/', Some('/')) => while it.next_if(|n| *n != '\n').is_some() {},
                ('/', Some('*')) => {
                    it.next();
                    while let Some(n) = it.next() {
                        if n == '*' && it.next_if_eq(&'/').is_some() {
                            break;
                        }
                    }
                    out.push(' ');
                }
                _ => out.push(c),
            }
        }
        out
    }
    // a string literal keeps its `//` and `/*`; real comments (also right after a string) still go
    assert_eq!(strip_comments("@image-url(\"a//b.svg\") // gone"), "@image-url(\"a//b.svg\") ");
    assert_eq!(strip_comments("x: \"a/*b\"; /* c */ y"), "x: \"a/*b\";   y");
    assert_eq!(strip_comments("t: \"say \\\"//\\\" now\"; // c"), "t: \"say \\\"//\\\" now\"; ");
    let scheme = |t: &str| assigns(&strip_comments(t), "color-scheme", true);
    let mode = |t: &str| assigns(&strip_comments(t), "Theme.mode", false);
    assert!(scheme("Palette.color-scheme = x;") && scheme("StdPalette.color-scheme=ColorScheme.dark;"));
    assert!(scheme("property <ColorScheme> s <=> StdPalette.color-scheme;") && scheme("x { color-scheme: dark; }"));
    assert!(!scheme("a.color-scheme == b") && !scheme("c ? StdPalette.color-scheme : y"));
    assert!(!scheme("t: StdPalette.color-scheme == ColorScheme.light ? 1 : 2;"));
    assert!(scheme("x {\n    // a comment\n    color-scheme: dark;\n}") && scheme("/* c */ color-scheme: dark;"));
    assert!(!scheme("// Palette.color-scheme = x;\n/* color-scheme: dark; */") && !mode("// Theme.mode = x;"));
    assert!(mode("Theme.mode = ThemeMode.light;") && mode("current <=> Theme.mode;") && mode("Theme.mode <=> x;"));
    assert!(!mode("Theme.mode == ThemeMode.light ? a : b") && !mode("x: Theme.mode != ThemeMode.dark;"));
    let mut files = vec![];
    walk(std::path::Path::new("ui"), &mut files);
    // only the exact path ui/gallery.slint is exempt from the color-scheme rule
    for f in files.iter().filter(|f| **f != std::path::Path::new("ui").join("gallery.slint")) {
        let text = std::fs::read_to_string(f).expect("read slint");
        assert!(!scheme(&text), "{} assigns color-scheme", f.display());
        assert!(!mode(&text), "{} assigns Theme.mode", f.display());
    }
    // `<ThemeMode> mode:` declarations in `text` (comments stripped), each with what follows the colon
    fn mode_defaults(text: &str) -> Vec<String> {
        let t = strip_comments(text);
        t.match_indices("<ThemeMode>")
            .filter_map(|(i, m)| {
                let rest = t[i + m.len()..].trim_start().strip_prefix("mode")?.trim_start().strip_prefix(':')?;
                Some(rest.trim_start().to_string())
            })
            .collect()
    }
    assert_eq!(mode_defaults("in-out property <ThemeMode>  mode :  X;").len(), 1);
    assert!(mode_defaults("// in-out property <ThemeMode> mode: x;").is_empty() && mode_defaults("property <ThemeMode> other: x;").is_empty());
    // the default is declared in tokens.slint exactly once, bound to the platform color scheme, and nowhere else
    for f in &files {
        let defaults = mode_defaults(&std::fs::read_to_string(f).expect("read slint"));
        if *f == std::path::Path::new("ui").join("theme").join("tokens.slint") {
            assert_eq!(defaults.len(), 1, "tokens.slint must declare exactly one Theme.mode default");
            assert!(defaults[0].starts_with("Palette.color-scheme") || defaults[0].starts_with("StdPalette.color-scheme"));
        } else {
            assert!(defaults.is_empty(), "{} declares a <ThemeMode> mode: property; only tokens.slint may", f.display());
        }
    }
}

#[test]
fn icons_recolor() {
    let glyph = |scheme| {
        let s = render(Some(scheme));
        let (x, y, w, h) = s.icon_box;
        let bg = s.pixel(x + 1, y + 1);
        // glyph = pixel in the box farthest in luma from the box corner background
        let g = (y..y + h)
            .flat_map(|py| (x..x + w).map(move |px| (px, py)))
            .map(|(px, py)| s.pixel(px, py))
            .max_by(|a, b| (luma(a) - luma(&bg)).abs().total_cmp(&(luma(b) - luma(&bg)).abs()))
            .expect("icon box not empty");
        (g, bg)
    };
    let (gl, bl) = glyph(Scheme::Light);
    let (gd, bd) = glyph(Scheme::Dark);
    assert!((luma(&gl) - luma(&bl)).abs() > 60.0, "light glyph {gl:?} on {bl:?} has no contrast");
    assert!((luma(&gd) - luma(&bd)).abs() > 60.0, "dark glyph {gd:?} on {bd:?} has no contrast");
    assert!(luma(&gl) < luma(&gd), "glyph not recolored: light {gl:?} dark {gd:?}");
}

#[test]
fn unselected_seg_item_label_is_visible() {
    for (name, scheme) in [("light", Scheme::Light), ("dark", Scheme::Dark)] {
        let s = render(Some(scheme));
        let (x, y, w, h) = s.seg_box;
        let bg = s.pixel(x + 1, y + 1);
        let worst = (y..y + h)
            .flat_map(|py| (x..x + w).map(move |px| (px, py)))
            .map(|(px, py)| (luma(&s.pixel(px, py)) - luma(&bg)).abs())
            .fold(0.0, f64::max);
        assert!(worst > 60.0, "{name}: unselected SegItem label contrast {worst}");
    }
}
