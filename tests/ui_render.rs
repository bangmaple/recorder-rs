mod common;
use common::ui::{luma, render, Scheme};

const OUT: &str = "docs/research/ui-renders";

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
        shot.save_png(&format!("{OUT}/gallery-{name}.png"));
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
    // an assignment/binding to color-scheme: `=` (not `==`), `<=>` or `:` after the name
    fn assigns(text: &str) -> bool {
        text.match_indices("color-scheme").any(|(i, m)| {
            let rest = text[i + m.len()..].trim_start();
            (rest.starts_with('=') && !rest.starts_with("==")) || rest.starts_with("<=>") || rest.starts_with(':')
        })
    }
    assert!(assigns("Palette.color-scheme = x;") && !assigns("a.color-scheme == b"), "scanner self-check");
    let mut files = vec![];
    walk(std::path::Path::new("ui"), &mut files);
    for f in files.iter().filter(|f| f.file_name().is_some_and(|n| n != "gallery.slint")) {
        let text = std::fs::read_to_string(f).expect("read slint");
        assert!(!assigns(&text), "{} assigns color-scheme", f.display());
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
