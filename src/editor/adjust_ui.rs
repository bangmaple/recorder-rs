//! What the Adjustments panel needs to know about `Adjustments`: the 14 sliders in panel order (Slint name, label,
//! range, section) and the get / set / reset helpers the glue uses. The session stays the source of truth; the
//! ranges here must equal what `filter_chain` clamps to (tests compare them).

use super::adjust::Adjustments;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Light,
    Color,
    Detail,
}

impl Section {
    /// The id the Slint page passes to `reset-adjust`.
    pub fn id(self) -> &'static str {
        match self {
            Section::Light => "light",
            Section::Color => "color",
            Section::Detail => "detail",
        }
    }
    pub fn from_id(id: &str) -> Option<Section> {
        [Section::Light, Section::Color, Section::Detail].into_iter().find(|s| s.id() == id)
    }
}

/// (Slint name, label, min, max, section), in the order the panel shows them.
pub const ADJ_FIELDS: [(&str, &str, i32, i32, Section); 14] = [
    ("exposure", "Exposure", -100, 100, Section::Light), // tr
    ("highlights", "Highlights", -100, 100, Section::Light), // tr
    ("shadows", "Shadows", -100, 100, Section::Light), // tr
    ("contrast", "Contrast", -100, 100, Section::Light), // tr
    ("brightness", "Brightness", -100, 100, Section::Light), // tr
    ("black-point", "Black point", -100, 100, Section::Light), // tr
    ("saturation", "Saturation", -100, 100, Section::Color), // tr
    ("vibrance", "Vibrance", -100, 100, Section::Color), // tr
    ("warmth", "Warmth", -100, 100, Section::Color), // tr
    ("tint", "Tint", -100, 100, Section::Color), // tr
    ("sharpness", "Sharpness", 0, 100, Section::Detail), // tr
    ("definition", "Definition", 0, 100, Section::Detail), // tr
    ("noise-reduction", "Noise reduction", 0, 100, Section::Detail), // tr
    ("vignette", "Vignette", 0, 100, Section::Detail), // tr
];

/// Every field of `Adjustments` in table order. The destructure has no `..`: a new engine field stops compiling
/// here until it gets a slider row.
fn slots(adj: &mut Adjustments) -> [&mut i32; 14] {
    let Adjustments { exposure, highlights, shadows, contrast, brightness, black_point, saturation, vibrance, warmth, tint, sharpness, definition, noise_reduction, vignette } = adj;
    [exposure, highlights, shadows, contrast, brightness, black_point, saturation, vibrance, warmth, tint, sharpness, definition, noise_reduction, vignette]
}

fn row(name: &str) -> Option<usize> {
    ADJ_FIELDS.iter().position(|f| f.0 == name)
}

pub fn get(adj: &Adjustments, name: &str) -> Option<i32> {
    let i = row(name)?;
    Some(*slots(&mut adj.clone())[i])
}

/// Sets one slider, clamped to its range. False for a name that is not a slider.
pub fn set(adj: &mut Adjustments, name: &str, v: i32) -> bool {
    let Some(i) = row(name) else { return false };
    *slots(adj)[i] = v.clamp(ADJ_FIELDS[i].2, ADJ_FIELDS[i].3);
    true
}

/// Back to 0 (neutral): `"all"`, a section id or one slider's name. False for anything else.
pub fn reset(adj: &mut Adjustments, target: &str) -> bool {
    if target == "all" {
        *adj = Adjustments::default();
        return true;
    }
    let section = Section::from_id(target);
    let mut any = false;
    for (slot, f) in slots(adj).into_iter().zip(ADJ_FIELDS) {
        if f.0 == target || section == Some(f.4) {
            *slot = 0;
            any = true;
        }
    }
    any
}

/// Every slider at its neutral value.
pub fn is_neutral(adj: &Adjustments) -> bool {
    *adj == Adjustments::default()
}

pub fn section_is_neutral(adj: &Adjustments, section: Section) -> bool {
    slots(&mut adj.clone()).into_iter().zip(ADJ_FIELDS).all(|(v, f)| f.4 != section || *v == 0)
}

pub use super::adjust::clamped;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::adjust::filter_chain;

    /// Raw access to the engine field behind table row `i` (no clamping), so tests can go out of range.
    fn raw(adj: &mut Adjustments, i: usize) -> &mut i32 {
        super::slots(adj).into_iter().nth(i).expect("14 slots")
    }

    #[test]
    fn the_table_lists_each_engine_field_once_in_section_order() {
        let names: Vec<&str> = ADJ_FIELDS.iter().map(|f| f.0).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 14, "{names:?}");
        let sections: Vec<Section> = ADJ_FIELDS.iter().map(|f| f.4).collect();
        assert_eq!(sections.iter().filter(|s| **s == Section::Light).count(), 6);
        assert_eq!(sections.iter().filter(|s| **s == Section::Color).count(), 4);
        assert_eq!(sections.iter().filter(|s| **s == Section::Detail).count(), 4);
        // slot i is table row i: distinct values land in the named engine fields
        let mut adj = Adjustments::default();
        for (i, f) in ADJ_FIELDS.iter().enumerate() {
            assert!(set(&mut adj, f.0, i as i32 + 1), "{}", f.0);
        }
        assert_eq!(
            adj,
            Adjustments {
                exposure: 1,
                highlights: 2,
                shadows: 3,
                contrast: 4,
                brightness: 5,
                black_point: 6,
                saturation: 7,
                vibrance: 8,
                warmth: 9,
                tint: 10,
                sharpness: 11,
                definition: 12,
                noise_reduction: 13,
                vignette: 14,
            }
        );
    }

    #[test]
    fn ranges_equal_what_the_engine_clamps_to() {
        for (i, (name, _, min, max, _)) in ADJ_FIELDS.iter().enumerate() {
            let chain = |v: i32| {
                let mut a = Adjustments::default();
                *raw(&mut a, i) = v;
                filter_chain(&a, 1280, false)
            };
            // beyond the table's range the engine adds nothing
            assert_eq!(chain(max + 500), chain(*max), "{name}: the engine allows more than {max}");
            assert_eq!(chain(min - 500), chain(*min), "{name}: the engine allows less than {min}");
            // the engine's own clamp has exactly the table's ends
            let at = |v: i32| {
                let mut a = Adjustments::default();
                *raw(&mut a, i) = v;
                *raw(&mut clamped(&a), i)
            };
            assert_eq!((at(max + 500), at(min - 500), at(*max), at(*min)), (*max, *min, *max, *min), "{name}");
        }
    }

    #[test]
    fn set_clamps_to_the_slider_range_and_refuses_unknown_names() {
        let mut a = Adjustments::default();
        assert!(set(&mut a, "exposure", 500));
        assert!(set(&mut a, "tint", -500));
        assert!(set(&mut a, "sharpness", -20));
        assert!(set(&mut a, "vignette", 101));
        assert!(set(&mut a, "black-point", 37));
        assert_eq!((a.exposure, a.tint, a.sharpness, a.vignette, a.black_point), (100, -100, 0, 100, 37));
        let before = a.clone();
        assert!(!set(&mut a, "gamma", 5));
        assert!(!set(&mut a, "black_point", 5), "Slint names use a dash");
        assert!(!set(&mut a, "", 5));
        assert_eq!(a, before);
        for (name, _, min, max, _) in ADJ_FIELDS {
            set(&mut a, name, i32::MAX);
            assert_eq!(get(&a, name), Some(max), "{name}");
            set(&mut a, name, i32::MIN);
            assert_eq!(get(&a, name), Some(min), "{name}");
        }
        assert_eq!(get(&a, "nope"), None);
    }

    #[test]
    fn reset_handles_all_sections_and_single_sliders() {
        let busy = || {
            let mut a = Adjustments::default();
            for (name, ..) in ADJ_FIELDS {
                set(&mut a, name, 30);
            }
            a
        };
        let mut a = busy();
        assert!(reset(&mut a, "tint"));
        assert_eq!((a.tint, a.warmth), (0, 30));
        let mut a = busy();
        assert!(reset(&mut a, "light"));
        assert!(section_is_neutral(&a, Section::Light));
        assert!(!section_is_neutral(&a, Section::Color) && !section_is_neutral(&a, Section::Detail));
        assert_eq!((a.exposure, a.black_point, a.saturation, a.vignette), (0, 0, 30, 30));
        let mut a = busy();
        assert!(reset(&mut a, "color"));
        assert_eq!((a.saturation, a.vibrance, a.warmth, a.tint, a.brightness, a.sharpness), (0, 0, 0, 0, 30, 30));
        let mut a = busy();
        assert!(reset(&mut a, "detail"));
        assert_eq!((a.sharpness, a.definition, a.noise_reduction, a.vignette, a.tint), (0, 0, 0, 0, 30));
        let mut a = busy();
        assert!(!is_neutral(&a));
        assert!(reset(&mut a, "all"));
        assert!(is_neutral(&a));
        assert_eq!(a, Adjustments::default());
        let mut a = busy();
        assert!(!reset(&mut a, "Light"));
        assert!(!reset(&mut a, "everything"));
        assert!(!reset(&mut a, ""));
        assert_eq!(a, busy(), "an unknown target changes nothing");
    }

    #[test]
    fn reset_accepts_every_table_name_and_resets_only_that_field() {
        for (name, ..) in ADJ_FIELDS {
            let mut a = Adjustments::default();
            for (other, ..) in ADJ_FIELDS {
                set(&mut a, other, 40);
            }
            assert!(reset(&mut a, name), "{name} is a table name, reset must know it");
            assert_eq!(get(&a, name), Some(0), "{name}");
            for (other, ..) in ADJ_FIELDS.iter().filter(|f| f.0 != name) {
                assert_eq!(get(&a, other), Some(40), "resetting {name} touched {other}");
            }
        }
        // the Slint page spells names with a dash; a Rust-style or misspelled name is not a target
        for bad in ["black_point", "noise_reduction", "noisereduction", "Exposure", "exposure ", "lights", "ALL", " all"] {
            let mut a = Adjustments::default();
            set(&mut a, "exposure", 9);
            assert!(!reset(&mut a, bad), "{bad:?}");
            assert_eq!(get(&a, "exposure"), Some(9));
        }
    }

    #[test]
    fn section_ids_round_trip() {
        for s in [Section::Light, Section::Color, Section::Detail] {
            assert_eq!(Section::from_id(s.id()), Some(s));
        }
        assert_eq!((Section::Light.id(), Section::Color.id(), Section::Detail.id()), ("light", "color", "detail"));
        assert_eq!(Section::from_id("all"), None);
    }

    #[test]
    fn neutrality_is_per_section() {
        let mut a = Adjustments::default();
        assert!(is_neutral(&a));
        for s in [Section::Light, Section::Color, Section::Detail] {
            assert!(section_is_neutral(&a, s));
        }
        set(&mut a, "vibrance", -1);
        assert!(!is_neutral(&a));
        assert!(section_is_neutral(&a, Section::Light) && section_is_neutral(&a, Section::Detail));
        assert!(!section_is_neutral(&a, Section::Color));
    }

    #[test]
    fn clamped_matches_the_engine_clamp() {
        let wild = Adjustments {
            exposure: 900,
            highlights: -900,
            shadows: 101,
            contrast: -101,
            brightness: 100,
            black_point: -100,
            saturation: 5,
            vibrance: -5,
            warmth: i32::MAX,
            tint: i32::MIN,
            sharpness: -3,
            definition: 400,
            noise_reduction: 0,
            vignette: 55,
        };
        let c = clamped(&wild);
        assert_eq!((c.exposure, c.highlights, c.shadows, c.contrast, c.warmth, c.tint), (100, -100, 100, -100, 100, -100));
        assert_eq!((c.sharpness, c.definition, c.noise_reduction, c.vignette, c.saturation), (0, 100, 0, 55, 5));
        assert_eq!(filter_chain(&c, 1280, false), filter_chain(&wild, 1280, false));
        assert_eq!(clamped(&c), c);
    }
}
