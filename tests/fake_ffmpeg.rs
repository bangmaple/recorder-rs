//! dshow listing and still preview through a fake ffmpeg: this test exe re-runs itself with `RS_FAKE_DSHOW` set to
//! `list`, `png` or `hang`. No real ffmpeg or capture device is involved.
use recorder::capture::dshow::{list_devices, list_options, preview_png, DevKind};
use std::io::Write;
use std::time::{Duration, Instant};

const DEVICES: &str = "[dshow @ 1] \"Cam Link 4K\" (video)\n[dshow @ 1]   Alternative name \"@device_pnp_cam\"\n[dshow @ 1] \"Mic (Cam Link 4K)\" (audio)\n[dshow @ 1]   Alternative name \"@device_cm_mic\"\n";

fn one_pixel_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, 1, 1);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().and_then(|mut w| w.write_image_data(&[10, 20, 30])).expect("png");
    out
}

fn fake(mode: &str) {
    match mode {
        "list" => {
            eprint!("{DEVICES}[dshow @ 1]   vcodec=mjpeg  min s=1280x720 fps=5 max s=1920x1080 fps=60\n");
            std::process::exit(1); // like ffmpeg: listing ends with "Immediate exit requested"
        }
        "png" => {
            let argv: Vec<String> = std::env::args().collect();
            assert!(argv.iter().any(|a| a == "video=@device_pnp_cam"), "{argv:?}");
            std::io::stdout().write_all(&one_pixel_png()).expect("stdout");
        }
        _ => std::thread::sleep(Duration::from_secs(60)),
    }
}

fn main() {
    if let Ok(m) = std::env::var("RS_FAKE_DSHOW") {
        return fake(&m);
    }
    fake_ffmpeg_list_and_preview();
    println!("test fake_ffmpeg_list_and_preview ... ok");
}

fn fake_ffmpeg_list_and_preview() {
    let exe = std::env::current_exe().expect("test exe");
    let exe = exe.to_str().expect("utf-8 path");
    std::env::set_var("RS_FAKE_DSHOW", "list");
    let d = list_devices(exe).expect("list");
    assert_eq!(d.iter().map(|e| (e.alt.as_str(), e.kind)).collect::<Vec<_>>(), [("@device_pnp_cam", DevKind::Video), ("@device_cm_mic", DevKind::Audio)]);
    assert_eq!(list_options(exe, "@device_pnp_cam").expect("options").len(), 1);
    assert!(list_options(exe, "bad:name").is_err(), "a name dshow_input refuses never reaches the child");

    std::env::set_var("RS_FAKE_DSHOW", "png");
    let png = preview_png(exe, "@device_pnp_cam", None).expect("preview");
    let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().expect("decodable");
    let mut buf = vec![0; r.output_buffer_size().expect("size")];
    assert_eq!(r.next_frame(&mut buf).expect("frame").width, 1);

    std::env::set_var("RS_FAKE_DSHOW", "hang");
    let t = Instant::now();
    let e = list_devices(exe).expect_err("a hanging child is killed");
    let took = t.elapsed();
    assert!(took >= Duration::from_secs(9) && took < Duration::from_secs(20), "{took:?} {e}");
}
