pub mod meter;
pub mod capture;
pub mod mixer;
pub mod devices;
pub mod preview;
// Compiled everywhere so its test runs on every OS; only non-Windows builds use it outside tests.
#[cfg_attr(any(windows, target_os = "linux", target_os = "macos"), allow(dead_code))]
pub(crate) mod unsupported;
#[cfg(target_os = "linux")]
pub mod pulse;
#[cfg(target_os = "linux")]
mod pulse_app;
#[cfg(windows)]
pub(crate) mod wasapi;

#[cfg(windows)]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    Box::new(wasapi::WasapiOpener)
}

#[cfg(target_os = "linux")]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    pulse::real_opener()
}

#[cfg(target_os = "macos")]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    Box::new(crate::platform::macos::audio::MacOpener)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    Box::new(unsupported::UnsupportedOpener)
}
