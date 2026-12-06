//! dshow listing and still preview through a fake ffmpeg: this test exe re-runs itself with `RS_FAKE_DSHOW` set to
//! `list`, `raw`, `hang` or `spew`. No real ffmpeg or capture device is involved. harness=false: honours `--list`,
//! `--help` and a name filter like the libtest harness.
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]
use recorder::capture::dshow::{list_devices, list_options, preview_rgba, DevKind, PREVIEW_H, PREVIEW_W};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

const DEVICES: &str = "[dshow @ 1] \"Cam Link 4K\" (video)\n[dshow @ 1]   Alternative name \"@device_pnp_cam\"\n[dshow @ 1] \"Mic (Cam Link 4K)\" (audio)\n[dshow @ 1]   Alternative name \"@device_cm_mic\"\n";

fn fake(mode: &str) {
    match mode {
        "list" => {
            eprint!("{DEVICES}[dshow @ 1]   vcodec=mjpeg  min s=1280x720 fps=5 max s=1920x1080 fps=60\n");
            std::process::exit(1); // like ffmpeg: listing ends with "Immediate exit requested"
        }
        "raw" => {
            let argv: Vec<String> = std::env::args().collect();
            assert!(argv.iter().any(|a| a == "video=@device_pnp_cam"), "{argv:?}");
            let vf = argv.iter().position(|a| a == "-vf").map(|i| argv[i + 1].clone()).unwrap_or_default();
            assert!(vf.starts_with("scale=640:360"), "{vf}");
            assert!(argv.windows(2).any(|w| w == ["-pix_fmt", "rgba"]) && argv.windows(2).any(|w| w == ["-f", "rawvideo"]), "{argv:?}");
            std::io::stdout().write_all(&vec![7u8; (PREVIEW_W * PREVIEW_H * 4) as usize]).expect("stdout");
        }
        "spew" => {
            // far more than any cap on both pipes; a reader that stops draining would block us forever
            let chunk = vec![b'x'; 1 << 16];
            let (mut o, mut e) = (std::io::stdout(), std::io::stderr());
            for _ in 0..320 {
                let _ = o.write_all(&chunk);
                let _ = e.write_all(&chunk);
            }
            let _ = e.write_all(b"the end tail\n");
        }
        _ => std::thread::sleep(Duration::from_secs(60)),
    }
}

fn exe() -> String {
    std::env::current_exe().expect("test exe").to_str().expect("utf-8 path").to_string()
}

fn list_and_preview() {
    let exe = exe();
    let no = AtomicBool::new(false);
    std::env::set_var("RS_FAKE_DSHOW", "list");
    let d = list_devices(&exe, &no).expect("list");
    assert_eq!(d.iter().map(|e| (e.alt.as_str(), e.kind)).collect::<Vec<_>>(), [("@device_pnp_cam", DevKind::Video), ("@device_cm_mic", DevKind::Audio)]);
    assert_eq!(list_options(&exe, "@device_pnp_cam", &no).expect("options").len(), 1);
    assert!(list_options(&exe, "bad:name", &no).is_err(), "a name dshow_input refuses never reaches the child");
    std::env::set_var("RS_FAKE_DSHOW", "raw");
    let px = preview_rgba(&exe, "@device_pnp_cam", None, &no).expect("preview");
    assert_eq!((px.len(), px[0]), ((PREVIEW_W * PREVIEW_H * 4) as usize, 7));
}

fn hang_times_out() {
    std::env::set_var("RS_FAKE_DSHOW", "hang");
    let t = Instant::now();
    let e = list_devices(&exe(), &AtomicBool::new(false)).expect_err("a hanging child is killed");
    let took = t.elapsed();
    assert!(took >= Duration::from_secs(9) && took < Duration::from_secs(20), "{took:?} {e}");
}

fn cancel_kills_child_quickly() {
    std::env::set_var("RS_FAKE_DSHOW", "hang");
    let kill = AtomicBool::new(false);
    let exe = exe();
    let t = Instant::now();
    let r = std::thread::scope(|s| {
        let h = s.spawn(|| list_devices(&exe, &kill));
        std::thread::sleep(Duration::from_millis(500));
        kill.store(true, SeqCst);
        h.join().expect("worker")
    });
    assert_eq!(r.err().as_deref(), Some("cancelled"));
    assert!(t.elapsed() < Duration::from_millis(1800), "{:?}", t.elapsed());
}

fn output_is_bounded_and_drained() {
    std::env::set_var("RS_FAKE_DSHOW", "spew");
    let t = Instant::now();
    let no = AtomicBool::new(false);
    let e = preview_rgba(&exe(), "@device_pnp_cam", None, &no).expect_err("20 MiB is not a frame");
    assert!(e.contains("the end tail"), "stderr tail is kept: {e}");
    assert!(list_devices(&exe(), &no).is_ok(), "stdout is dropped, never blocks the child");
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
}

#[cfg(windows)]
fn main() {
    if let Ok(m) = std::env::var("RS_FAKE_DSHOW") {
        return fake(&m);
    }
    let cases: [(&str, fn()); 4] = [
        ("list_and_preview", list_and_preview),
        ("hang_times_out", hang_times_out),
        ("cancel_kills_child_quickly", cancel_kills_child_quickly),
        ("output_is_bounded_and_drained", output_is_bounded_and_drained),
    ];
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        for (n, _) in cases {
            println!("{n}: test");
        }
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("fake_ffmpeg: harness=false test; args: [--list] [--help] [FILTER...]");
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    for (n, f) in cases {
        if filters.is_empty() || filters.iter().any(|x| n.contains(x.as_str())) {
            f();
            println!("test {n} ... ok");
        }
    }
}

/// the DirectShow (dshow) capture-device listing and preview exists only on Windows: nothing to run elsewhere.
#[cfg(not(windows))]
fn main() {
    println!("skipped: Windows-only feature");
}
