//! Child-process hygiene shared by every `Command` the app builds.
use std::process::Command;

/// Process creation flag: a spawned console program opens no window. The one definition for the whole crate.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// No console window for a child (Windows `CREATE_NO_WINDOW`); a no-op elsewhere.
pub fn no_window(c: &mut Command) -> &mut Command {
    imp::no_window(c)
}

/// The child dies with this process. Linux: `PR_SET_PDEATHSIG(SIGTERM)` in the child between fork and exec. The kernel
/// ties the signal to the *thread* that spawned the child, so spawn from a thread that lives as long as the child
/// (the main or a long-lived worker thread). Windows: no-op here (the engine uses a job object); macOS: no-op for now.
pub fn kill_with_parent(c: &mut Command) -> &mut Command {
    imp::kill_with_parent(c)
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use super::CREATE_NO_WINDOW;
    use std::process::Command;

    pub fn no_window(c: &mut Command) -> &mut Command {
        c.creation_flags(CREATE_NO_WINDOW)
    }

    pub fn kill_with_parent(c: &mut Command) -> &mut Command {
        c
    }
}

#[cfg(not(windows))]
mod imp {
    use std::process::Command;

    pub fn no_window(c: &mut Command) -> &mut Command {
        c
    }

    #[cfg(target_os = "linux")]
    pub fn kill_with_parent(c: &mut Command) -> &mut Command {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: the closure runs between fork and exec and only calls async-signal-safe functions (prctl, getppid);
        // it allocates nothing.
        unsafe {
            c.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                // the parent may have died before the prctl took effect: then the signal will never come
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        c
    }

    #[cfg(not(target_os = "linux"))]
    pub fn kill_with_parent(c: &mut Command) -> &mut Command {
        c
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn no_window_returns_the_same_command() {
        let mut c = Command::new("true");
        let p = no_window(&mut c) as *mut Command;
        assert!(std::ptr::eq(p, &c));
        assert!(c.status().unwrap().success());
    }

    #[test]
    fn kill_with_parent_still_spawns_and_runs() {
        let mut c = Command::new("sh");
        c.args(["-c", "exit 7"]);
        kill_with_parent(&mut c);
        assert_eq!(c.status().unwrap().code(), Some(7));
    }

    /// PR_SET_PDEATHSIG fires when the *thread* that spawned the child exits (man prctl(2)), which lets the test
    /// observe it without killing the test process.
    #[cfg(target_os = "linux")]
    #[test]
    fn child_gets_sigterm_when_its_spawning_thread_dies() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::thread::spawn(|| {
            let mut c = Command::new("sleep");
            c.arg("30");
            kill_with_parent(&mut c);
            c.spawn().unwrap()
        })
        .join()
        .unwrap();
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > std::time::Duration::from_secs(5) {
                child.kill().ok();
                child.wait().ok();
                panic!("the child outlived its parent thread");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_the_facade_the_child_outlives_the_thread() {
        let mut child = std::thread::spawn(|| Command::new("sleep").arg("30").spawn().unwrap()).join().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "control: plain spawn keeps running");
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
