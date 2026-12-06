use super::capture::{Device, Opener, Stream};

pub const NO_AUDIO_BACKEND: &str = "No sound capture backend on this system"; // tr

pub(crate) struct UnsupportedOpener;

impl Opener for UnsupportedOpener {
    fn open(&self, _d: Device) -> Result<Box<dyn Stream>, String> {
        Err(NO_AUDIO_BACKEND.to_string())
    }
}
