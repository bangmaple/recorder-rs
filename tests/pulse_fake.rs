//! ParecStream against a fake `parec`: this test exe re-runs itself with `RS_FAKE_PAREC` set to `ramp` or `exit`.
//! No real audio server or capture device is involved. harness=false: honours `--list`, `--help` and a name filter.
#[cfg(target_os = "linux")]
mod linux {
    use recorder::audio::pulse::{ParecStream, PAREC_MISSING};
    use std::io::Write;
    use std::time::{Duration, Instant};

    pub fn fake(mode: &str) {
        let argv: Vec<String> = std::env::args().collect();
        let want = ["--device=fake.monitor", "--format=float32le", "--rate=48000", "--channels=2", "--latency-msec=10", "--raw"];
        for w in want {
            assert!(argv.iter().any(|a| a == w), "missing {w} in {argv:?}");
        }
        let mut out = std::io::stdout();
        match mode {
            "ramp" => {
                // 2000 samples, written in odd-sized chunks so f32 boundaries split across pipe reads
                let bytes: Vec<u8> = (0..2000u32).flat_map(|i| (i as f32).to_le_bytes()).collect();
                for c in bytes.chunks(777) {
                    out.write_all(c).expect("stdout");
                    out.flush().expect("flush");
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_secs(60));
            }
            _ => {}
        }
    }

    fn exe() -> String {
        std::env::current_exe().expect("test exe").to_str().expect("utf-8 path").to_string()
    }

    pub fn parec_stream_reads_fake_samples_in_order() {
        std::env::set_var("RS_FAKE_PAREC", "ramp");
        let mut s = ParecStream::spawn(&exe(), "fake.monitor").expect("spawn");
        let (mut got, t) = (Vec::<f32>::new(), Instant::now());
        while got.len() < 2000 && t.elapsed() < Duration::from_secs(10) {
            got.extend(s.read().expect("stream alive"));
        }
        assert_eq!(got.len(), 2000, "all samples arrive");
        assert!(got.iter().enumerate().all(|(i, v)| *v == i as f32), "in order, no torn floats");
        let t = Instant::now();
        assert!(s.read().expect("alive").is_empty());
        assert!(t.elapsed() < Duration::from_millis(400), "an idle read returns after ~100 ms: {:?}", t.elapsed());
        drop(s); // kills the child (it would sleep 60 s); the test finishing quickly is the check
    }

    pub fn ended_child_is_a_read_error() {
        std::env::set_var("RS_FAKE_PAREC", "exit");
        let mut s = ParecStream::spawn(&exe(), "fake.monitor").expect("spawn");
        let t = Instant::now();
        while s.read().is_ok() {
            assert!(t.elapsed() < Duration::from_secs(5), "EOF must surface as Err");
        }
    }

    pub fn missing_parec_is_a_clear_error() {
        let e = ParecStream::spawn("/nonexistent/dir/parec", "x").err().expect("must fail");
        assert_eq!(e, PAREC_MISSING);
    }
}

#[cfg(target_os = "linux")]
fn main() {
    if let Ok(m) = std::env::var("RS_FAKE_PAREC") {
        return linux::fake(&m);
    }
    let cases: [(&str, fn()); 3] = [
        ("parec_stream_reads_fake_samples_in_order", linux::parec_stream_reads_fake_samples_in_order),
        ("ended_child_is_a_read_error", linux::ended_child_is_a_read_error),
        ("missing_parec_is_a_clear_error", linux::missing_parec_is_a_clear_error),
    ];
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        for (n, _) in cases {
            println!("{n}: test");
        }
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("pulse_fake: harness=false test; args: [--list] [--help] [FILTER...]");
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

#[cfg(not(target_os = "linux"))]
fn main() {}
