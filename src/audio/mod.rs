pub mod meter;
pub mod capture;
pub mod mixer;
// Compiled everywhere so its test runs on every OS; only non-Windows builds use it outside tests.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) mod unsupported;
#[cfg(windows)]
pub(crate) mod wasapi;

#[cfg(windows)]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    Box::new(wasapi::WasapiOpener)
}

#[cfg(not(windows))]
pub(crate) fn real_opener() -> Box<dyn capture::Opener> {
    Box::new(unsupported::UnsupportedOpener)
}
