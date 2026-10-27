pub mod ffmpeg;
pub mod ffmpeg_args;
pub mod native;

use crate::settings::{Engine, Settings};
use std::path::Path;

/// Process creation flag: a spawned console program opens no window. The one definition for the whole crate and the binary.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub trait Recorder: Send {
    fn stop(self: Box<Self>) -> Result<(), String>;
    /// False once capture has ended on its own (ffmpeg exited, native worker finished); `stop` then reports why.
    fn alive(&self) -> bool;
    /// One-line description of what is recording (engine, encoder, fps, caveats) for the status line.
    fn info(&self) -> String;
}

pub fn start(s: &Settings, out: &Path) -> Result<Box<dyn Recorder>, String> {
    // a game recording needs window capture, which only the ffmpeg engine has
    let r = match if s.game.is_some() { Engine::Ffmpeg } else { s.engine } {
        Engine::Ffmpeg => ffmpeg::start(s, out).map(|r| Box::new(r) as Box<dyn Recorder>),
        Engine::Native => native::start_native(s, out).map(|r| Box::new(r) as Box<dyn Recorder>),
    };
    if r.is_err() {
        // A failed start must not leave a junk (empty or header-only) file behind.
        let _ = std::fs::remove_file(out);
    }
    r
}
