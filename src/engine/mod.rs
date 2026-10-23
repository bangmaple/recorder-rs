pub mod ffmpeg;
pub mod ffmpeg_args;
pub mod native;

use crate::settings::{Engine, Settings};
use std::path::Path;

pub trait Recorder: Send {
    fn stop(self: Box<Self>) -> Result<(), String>;
}

pub fn start(s: &Settings, out: &Path) -> Result<Box<dyn Recorder>, String> {
    match s.engine {
        Engine::Ffmpeg => Ok(Box::new(ffmpeg::start(s, out)?)),
        Engine::Native => Ok(Box::new(native::start_native(s, out)?)),
    }
}
