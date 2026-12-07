//! The X11 capture input (`x11grab`) as a pure string builder; compiled on every OS so its argv tests run everywhere.

/// `x11grab` input argv. `rect` = x, y, width, height of the region in screen px (None = the whole screen). Sizes are
/// forced even (4:2:0 encoders need it) and never below 2; a negative origin is clamped to 0. `display` must already be
/// validated by `video_input` (no `+`, no control characters).
pub fn input(display: &str, fps: u32, rect: Option<(i32, i32, u32, u32)>, cursor: bool) -> Vec<String> {
    // `:0` -> `:0.0`; a display that already names its screen (`:1.1`) is kept
    let display = if display.rsplit(':').next().is_some_and(|d| d.contains('.')) { display.to_string() } else { format!("{display}.0") };
    let mut a: Vec<String> = ["-f", "x11grab", "-framerate"].map(String::from).to_vec();
    a.extend([fps.to_string(), "-draw_mouse".into(), u8::from(cursor).to_string()]);
    match rect {
        None => a.extend(["-i".into(), display]),
        Some((x, y, w, h)) => a.extend([
            "-video_size".into(),
            format!("{}x{}", (w & !1).max(2), (h & !1).max(2)),
            "-i".into(),
            format!("{display}+{},{}", x.max(0), y.max(0)),
        ]),
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(a: Vec<String>) -> String {
        a.join(" ")
    }

    #[test]
    fn x11_args_full_screen() {
        assert_eq!(joined(input(":0", 60, None, true)), "-f x11grab -framerate 60 -draw_mouse 1 -i :0.0");
        assert_eq!(joined(input(":1.1", 30, None, false)), "-f x11grab -framerate 30 -draw_mouse 0 -i :1.1");
    }

    #[test]
    fn x11_args_region_even_sizes() {
        assert_eq!(joined(input(":0", 30, Some((10, 20, 641, 361)), true)), "-f x11grab -framerate 30 -draw_mouse 1 -video_size 640x360 -i :0.0+10,20");
        assert_eq!(joined(input(":0", 30, Some((-5, -7, 1, 0)), true)), "-f x11grab -framerate 30 -draw_mouse 1 -video_size 2x2 -i :0.0+0,0");
    }
}
