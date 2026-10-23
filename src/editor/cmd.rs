use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// `Command::new(program)` that opens no console window on Windows.
pub(crate) fn command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut c = Command::new(program);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}
