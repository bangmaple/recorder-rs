use std::f64::consts::{FRAC_PI_2, PI};

/// Slider values, all 0 = neutral. Exposure through tint are -100..=100;
/// sharpness, definition, noise_reduction and vignette are 0..=100. Out-of-range values are clamped.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Adjustments {
    pub exposure: i32,
    pub highlights: i32,
    pub shadows: i32,
    pub contrast: i32,
    pub brightness: i32,
    pub black_point: i32,
    pub saturation: i32,
    pub vibrance: i32,
    pub warmth: i32,
    pub tint: i32,
    pub sharpness: i32,
    pub definition: i32,
    pub noise_reduction: i32,
    pub vignette: i32,
}

/// ffmpeg `-vf` chain for the adjustments, or `None` when every slider is neutral.
pub fn filter_chain(adj: &Adjustments, frame_width: u32, for_preview: bool) -> Option<String> {
    let a = clamped(adj);
    let parts: Vec<String> = [
        exposure_filter(&a),
        eq_filter(&a),
        curves_filter(&a),
        colortemperature_filter(&a),
        colorbalance_filter(&a),
        vibrance_filter(&a),
        noise_filter(&a, for_preview, frame_width),
        cas_filter(&a),
        unsharp_filter(&a, frame_width),
        vignette_filter(&a),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

/// `adj` with every slider inside its range.
pub fn clamped(adj: &Adjustments) -> Adjustments {
    let bi = |v: i32| v.clamp(-100, 100);
    let uni = |v: i32| v.clamp(0, 100);
    Adjustments {
        exposure: bi(adj.exposure),
        highlights: bi(adj.highlights),
        shadows: bi(adj.shadows),
        contrast: bi(adj.contrast),
        brightness: bi(adj.brightness),
        black_point: bi(adj.black_point),
        saturation: bi(adj.saturation),
        vibrance: bi(adj.vibrance),
        warmth: bi(adj.warmth),
        tint: bi(adj.tint),
        sharpness: uni(adj.sharpness),
        definition: uni(adj.definition),
        noise_reduction: uni(adj.noise_reduction),
        vignette: uni(adj.vignette),
    }
}

fn exposure_filter(a: &Adjustments) -> Option<String> {
    let mut params = Vec::new();
    if a.exposure != 0 {
        params.push(format!(
            "exposure={:.3}",
            f64::from(a.exposure) / 100.0 * 2.0
        ));
    }
    if a.black_point != 0 {
        params.push(format!(
            "black={:.3}",
            f64::from(a.black_point) / 100.0 * 0.1
        ));
    }
    (!params.is_empty()).then(|| format!("exposure={}", params.join(":")))
}

fn eq_filter(a: &Adjustments) -> Option<String> {
    let mut params = Vec::new();
    if a.brightness != 0 {
        params.push(format!(
            "brightness={:.3}",
            f64::from(a.brightness) / 100.0 * 0.2
        ));
    }
    if a.contrast != 0 {
        params.push(format!(
            "contrast={:.3}",
            1.0 + f64::from(a.contrast) / 100.0 * 0.5
        ));
    }
    if a.saturation != 0 {
        params.push(format!(
            "saturation={:.3}",
            1.0 + f64::from(a.saturation) / 100.0
        ));
    }
    (!params.is_empty()).then(|| format!("eq={}", params.join(":")))
}

fn curves_filter(a: &Adjustments) -> Option<String> {
    if a.shadows == 0 && a.highlights == 0 {
        return None;
    }
    let mut points = vec!["0/0".to_string()];
    if a.shadows != 0 {
        points.push(format!(
            "0.25/{:.3}",
            0.25 + f64::from(a.shadows) / 100.0 * 0.15
        ));
    }
    if a.highlights != 0 {
        points.push(format!(
            "0.75/{:.3}",
            0.75 + f64::from(a.highlights) / 100.0 * 0.15
        ));
    }
    points.push("1/1".to_string());
    Some(format!("curves=all='{}'", points.join(" ")))
}

fn colortemperature_filter(a: &Adjustments) -> Option<String> {
    (a.warmth != 0).then(|| {
        format!(
            "colortemperature=temperature={:.0}",
            6500.0 - f64::from(a.warmth) * 30.0
        )
    })
}

fn colorbalance_filter(a: &Adjustments) -> Option<String> {
    // ffmpeg weights `gm` toward dark pixels (no effect above ~50% brightness), so set shadows, mids and highlights together.
    (a.tint != 0).then(|| {
        let v = f64::from(a.tint) / 100.0 * 0.2;
        format!("colorbalance=gs={v:.3}:gm={v:.3}:gh={v:.3}")
    })
}

fn vibrance_filter(a: &Adjustments) -> Option<String> {
    (a.vibrance != 0).then(|| format!("vibrance=intensity={:.3}", f64::from(a.vibrance) / 100.0))
}

fn noise_filter(a: &Adjustments, for_preview: bool, frame_width: u32) -> Option<String> {
    if a.noise_reduction == 0 {
        return None;
    }
    if a.noise_reduction >= 80 && !for_preview {
        return Some("nlmeans=s=3.0:p=5:r=15".to_string());
    }
    let luma = f64::from(a.noise_reduction) / 10.0 * hqdn3d_width_scale(frame_width);
    Some(format!(
        "hqdn3d=luma_spatial={luma:.2}:chroma_spatial={:.2}",
        luma * 0.75
    ))
}

/// hqdn3d strengths are in pixel levels, and a downscaled preview frame has already lost most of its noise amplitude,
/// so full strength at 960 px removed ~2.3x what the 3840 px export does (measured on white noise). `(w/3840)^0.3`
/// makes both remove about the same share there (ratio 1.00 in tests/editor_behavior.rs); 1.0 at 3840, floored at 0.25.
/// The exponent was tuned on white noise ONLY and sits on a steep part of the response. Spatially correlated noise keeps its
/// amplitude when downscaled, and there the preview understates (about 0 % vs 12 % removed in the export, whose hqdn3d
/// also filters over time). The UI should say so: "Noise reduction is not shown accurately in the preview. Export a
/// short section to judge it."
fn hqdn3d_width_scale(frame_width: u32) -> f64 {
    (f64::from(frame_width) / 3840.0).powf(0.3).clamp(0.25, 2.0)
}

fn cas_filter(a: &Adjustments) -> Option<String> {
    (a.sharpness != 0).then(|| format!("cas=strength={:.3}", f64::from(a.sharpness) / 100.0))
}

fn unsharp_filter(a: &Adjustments, frame_width: u32) -> Option<String> {
    if a.definition == 0 {
        return None;
    }
    // ffmpeg 9 rejects (lx/2+ly/2)*2 > 25, so a square matrix tops out at 13.
    let mut m = (13.0 * f64::from(frame_width) / 3840.0).round() as u32;
    if m.is_multiple_of(2) {
        m += 1;
    }
    let m = m.clamp(3, 13);
    Some(format!(
        "unsharp=luma_msize_x={m}:luma_msize_y={m}:luma_amount={:.3}:chroma_amount=0",
        f64::from(a.definition) / 100.0
    ))
}

fn vignette_filter(a: &Adjustments) -> Option<String> {
    (a.vignette != 0).then(|| {
        let angle = FRAC_PI_2 - f64::from(a.vignette) / 100.0 * (FRAC_PI_2 - PI / 5.0);
        format!("vignette=angle={angle:.4}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(adj: &Adjustments) -> Option<String> {
        filter_chain(adj, 3840, false)
    }

    #[test]
    fn neutral_is_none() {
        assert_eq!(filter_chain(&Adjustments::default(), 3840, false), None);
    }

    #[test]
    fn exposure_and_black() {
        let a = Adjustments {
            exposure: 50,
            black_point: 50,
            ..Default::default()
        };
        assert_eq!(
            w(&a).as_deref(),
            Some("exposure=exposure=1.000:black=0.050")
        );
    }

    #[test]
    fn black_only_exposure() {
        let a = Adjustments {
            black_point: 100,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("exposure=black=0.100"));
    }

    #[test]
    fn eq_only_non_neutral() {
        let a = Adjustments {
            brightness: 50,
            saturation: -100,
            ..Default::default()
        };
        assert_eq!(
            w(&a).as_deref(),
            Some("eq=brightness=0.100:saturation=0.000")
        );
    }

    #[test]
    fn curves_points() {
        let a = Adjustments {
            shadows: 100,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("curves=all='0/0 0.25/0.400 1/1'"));
        let b = Adjustments {
            highlights: -100,
            shadows: 100,
            ..Default::default()
        };
        assert_eq!(
            w(&b).as_deref(),
            Some("curves=all='0/0 0.25/0.400 0.75/0.600 1/1'")
        );
    }

    #[test]
    fn highlights_only_curves() {
        let a = Adjustments {
            highlights: 100,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("curves=all='0/0 0.75/0.900 1/1'"));
    }

    #[test]
    fn warmth_kelvin() {
        let a = Adjustments {
            warmth: 50,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("colortemperature=temperature=5000"));
    }

    #[test]
    fn tint_gm() {
        let a = Adjustments {
            tint: 100,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("colorbalance=gs=0.200:gm=0.200:gh=0.200"));
    }

    #[test]
    fn vibrance_value() {
        let a = Adjustments {
            vibrance: 50,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("vibrance=intensity=0.500"));
    }

    #[test]
    fn noise_hq_vs_preview() {
        let a = Adjustments {
            noise_reduction: 100,
            ..Default::default()
        };
        assert_eq!(
            filter_chain(&a, 3840, true).as_deref(),
            Some("hqdn3d=luma_spatial=10.00:chroma_spatial=7.50")
        );
        assert_eq!(
            filter_chain(&a, 3840, false).as_deref(),
            Some("nlmeans=s=3.0:p=5:r=15")
        );
        let b = Adjustments {
            noise_reduction: 50,
            ..Default::default()
        };
        assert_eq!(
            filter_chain(&b, 3840, true).as_deref(),
            Some("hqdn3d=luma_spatial=5.00:chroma_spatial=3.75")
        );
        assert_eq!(
            filter_chain(&b, 3840, false).as_deref(),
            Some("hqdn3d=luma_spatial=5.00:chroma_spatial=3.75")
        );
    }

    #[test]
    fn noise_strength_scales_with_width() {
        let a = Adjustments {
            noise_reduction: 50,
            ..Default::default()
        };
        let hq = |width| filter_chain(&a, width, true);
        assert_eq!(hq(3840).as_deref(), Some("hqdn3d=luma_spatial=5.00:chroma_spatial=3.75"));
        assert_eq!(hq(1920).as_deref(), Some("hqdn3d=luma_spatial=4.06:chroma_spatial=3.05"));
        assert_eq!(hq(960).as_deref(), Some("hqdn3d=luma_spatial=3.30:chroma_spatial=2.47"));
        assert_eq!(hq(7680).as_deref(), Some("hqdn3d=luma_spatial=6.16:chroma_spatial=4.62"));
    }

    #[test]
    fn noise_scale_has_a_floor_and_is_never_negative() {
        let a = Adjustments {
            noise_reduction: 50,
            ..Default::default()
        };
        // Width 0 and a tiny width stop at the 0.25 floor instead of switching the filter off.
        for width in [0, 1, 16] {
            assert_eq!(
                filter_chain(&a, width, true).as_deref(),
                Some("hqdn3d=luma_spatial=1.25:chroma_spatial=0.94"),
                "width {width}"
            );
        }
        for width in [0, 1, 960, 3840, 100_000] {
            let scale = hqdn3d_width_scale(width);
            assert!((0.25..=2.0).contains(&scale), "width {width}: {scale}");
        }
        // Strongest and weakest slider at the narrowest width: still a valid, non-negative strength.
        let weak = Adjustments {
            noise_reduction: 1,
            ..Default::default()
        };
        assert_eq!(filter_chain(&weak, 0, true).as_deref(), Some("hqdn3d=luma_spatial=0.03:chroma_spatial=0.02"));
    }

    #[test]
    fn noise_nlmeans_export_ignores_width() {
        let a = Adjustments {
            noise_reduction: 100,
            ..Default::default()
        };
        assert_eq!(filter_chain(&a, 960, false), filter_chain(&a, 3840, false));
    }

    #[test]
    fn cas_value() {
        let a = Adjustments {
            sharpness: 50,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("cas=strength=0.500"));
    }

    #[test]
    fn definition_matrix_scales_with_width() {
        let a = Adjustments {
            definition: 100,
            ..Default::default()
        };
        assert_eq!(
            filter_chain(&a, 3840, false).as_deref(),
            Some("unsharp=luma_msize_x=13:luma_msize_y=13:luma_amount=1.000:chroma_amount=0")
        );
        assert_eq!(
            filter_chain(&a, 1920, false).as_deref(),
            Some("unsharp=luma_msize_x=7:luma_msize_y=7:luma_amount=1.000:chroma_amount=0")
        );
        assert_eq!(
            filter_chain(&a, 960, false).as_deref(),
            Some("unsharp=luma_msize_x=3:luma_msize_y=3:luma_amount=1.000:chroma_amount=0")
        );
    }

    #[test]
    fn vignette_angle() {
        let a = Adjustments {
            vignette: 100,
            ..Default::default()
        };
        assert_eq!(w(&a).as_deref(), Some("vignette=angle=0.6283"));
    }

    #[test]
    fn order_is_fixed() {
        let a = Adjustments {
            exposure: 50,
            saturation: -100,
            warmth: 50,
            vignette: 100,
            ..Default::default()
        };
        assert_eq!(
            w(&a).as_deref(),
            Some(
                "exposure=exposure=1.000,eq=saturation=0.000,colortemperature=temperature=5000,vignette=angle=0.6283"
            )
        );
    }

    #[test]
    fn out_of_range_is_clamped() {
        let over = Adjustments {
            exposure: 500,
            ..Default::default()
        };
        let max = Adjustments {
            exposure: 100,
            ..Default::default()
        };
        assert_eq!(w(&over), w(&max));
        assert_eq!(w(&max).as_deref(), Some("exposure=exposure=2.000"));
        let neg = Adjustments {
            sharpness: -20,
            ..Default::default()
        };
        assert_eq!(w(&neg), None);
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn full_chain_is_accepted_by_ffmpeg() {
        let adj = Adjustments {
            exposure: 40,
            highlights: 40,
            shadows: 40,
            contrast: 40,
            brightness: 40,
            black_point: 40,
            saturation: 40,
            vibrance: 40,
            warmth: 40,
            tint: 40,
            sharpness: 100,
            definition: 100,
            noise_reduction: 100,
            vignette: 100,
        };
        for frame_width in [3840, 1920, 960] {
            for for_preview in [true, false] {
                let Some(chain) = filter_chain(&adj, frame_width, for_preview) else {
                    panic!("full adjustments produced no filter chain");
                };
                let mut cmd = crate::editor::cmd::command("ffmpeg");
                cmd.args([
                    "-hide_banner",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=640x360:d=0.2:r=10",
                    "-vf",
                ])
                .arg(&chain)
                .args(["-frames:v", "2", "-f", "null", "-"]);
                let out = match cmd.output() {
                    Ok(out) => out,
                    Err(e) => panic!("ffmpeg not found on PATH or failed to start: {e}"),
                };
                assert!(
                    out.status.success(),
                    "ffmpeg rejected chain (width {frame_width}, for_preview {for_preview}): {chain}\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}
