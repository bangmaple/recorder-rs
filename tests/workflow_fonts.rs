//! Real ffmpeg and libass with the fonts installed on this machine. Run with
//! `cargo test --locked --test workflow_fonts -- --ignored`.

use std::process::Command;

use recorder::editor::project::escape_filter_path;
use recorder::workflow::fonts::{fonts_dir, scripts_of, Script};
use recorder::workflow::title::{ass, AssStyle};

#[test]
#[ignore = "needs ffmpeg with libass and the six caption fonts"]
fn all_six_languages_render() {
    let cases = [
        ("vi", "Lỗi xảy ra khi đăng nhập {\\fs200}"),
        ("en", "The button does not respond"),
        ("ja", "録画の不具合を再現します。"),
        ("zh", "点击按钮后没有反应。"),
        ("ko", "버튼을 눌러도 반응이 없습니다"),
        ("th", "ปุ่มไม่ตอบสนองเมื่อคลิก ครั้งที่ 2"),
    ];
    // A folder name that needs filter escaping.
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("fonts a'b:c,[d] ทด");
    let _ = std::fs::remove_dir_all(&root);
    let fonts_path = root.join("fonts");
    let all = [Script::Latin, Script::Japanese, Script::Chinese, Script::Korean, Script::Thai];
    let fonts = fonts_dir(&all, &fonts_path).unwrap();
    for (language, text) in cases {
        for (_, script) in scripts_of(text, language) {
            assert!(fonts.iter().any(|(s, _)| *s == script), "{language}");
        }
        let file = root.join(format!("{language}.ass"));
        std::fs::write(&file, ass((1280, 720), &[(0.0, 1.0, text.into())], &fonts, language, AssStyle::Caption)).unwrap();
        let filter = format!("ass={}:fontsdir={}", quoted(&file), quoted(&fonts_path));
        let out = Command::new("ffmpeg")
            .args(["-v", "verbose", "-f", "lavfi", "-i", "color=c=black:s=1280x720:d=1", "-vf", &filter])
            .args(["-frames:v", "1", "-pix_fmt", "gray", "-f", "rawvideo", "-"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{log}");
        assert!(out.stdout.iter().any(|&p| p > 200), "{language}: nothing was drawn\n{log}");
        for bad in ["Glyph 0x", "not found", "failed to find any fallback"] {
            assert!(!log.contains(bad), "{language}: {log}");
        }
    }
}

fn quoted(p: &std::path::Path) -> String {
    format!("'{}'", escape_filter_path(p))
}
