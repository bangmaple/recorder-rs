use recorder::audio::capture::AudioPipeline;
use recorder::settings::AudioSource;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[test]
#[ignore = "needs a default render device"]
fn system_audio_rate_is_48k() {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let p = AudioPipeline::start(
        AudioSource::System,
        None,
        Box::new(move |s| {
            c.fetch_add(s.len(), Ordering::Relaxed);
        }),
    )
    .expect("start");
    std::thread::sleep(Duration::from_secs(2));
    p.stop();
    let n = count.load(Ordering::Relaxed);
    assert!((182_400..=201_600).contains(&n), "got {n} samples");
}
