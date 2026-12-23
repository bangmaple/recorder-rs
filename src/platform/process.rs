//! Child-process hygiene shared by every `Command` the app builds.
use std::process::{Child, Command};

/// Process creation flag: a spawned console program opens no window. The one definition for the whole crate.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// No console window for a child (Windows `CREATE_NO_WINDOW`); a no-op elsewhere.
pub fn no_window(c: &mut Command) -> &mut Command {
    imp::no_window(c)
}

/// WARNING: on Linux the child dies when the *thread* that spawns it exits, not when the process does
/// (`PR_SET_PDEATHSIG(SIGTERM)`, see prctl(2)). Spawning from a short-lived `std::thread::spawn` (as the recording start
/// does) kills the child as soon as that thread returns. Do not call this and then `Command::spawn` on such a thread:
/// use `spawn`, which starts the child from a thread that never exits. Windows: no-op here (the engine uses a job
/// object); macOS: no-op (there `spawn` and `spawn_tied` start a watcher instead).
pub fn kill_with_parent(c: &mut Command) -> &mut Command {
    imp::kill_with_parent(c)
}

/// Starts `cmd` so that it dies with this *process* (not with the calling thread). Windows: plain `cmd.spawn()`.
/// macOS: `cmd.spawn()`, then a watcher process for the child (see `spawn_tied`). Linux: the command is handed to one detached thread that lives until the process exits; it applies
/// `kill_with_parent` and spawns, so the signal fires only at process exit, whichever thread asked.
pub fn spawn(cmd: Command) -> std::io::Result<Child> {
    imp::spawn(cmd)
}

/// `Command::spawn` that ties the child to this *process*: `spawn_tied` is the drop-in for the `.spawn()` at the end of
/// a builder chain. Linux: via `spawn` (the child dies on SIGTERM when the process dies, even a SIGKILLed one). Windows:
/// a plain spawn; the caller then calls `assign_to_kill_on_close_job`. macOS has no `PDEATHSIG`: a small forked process
/// waits on a kqueue for this process or the child to exit, and sends the child SIGTERM in the first case (ffmpeg then
/// finishes its file, as on Linux).
///
/// On Linux the builder is consumed: `self` is left as an empty `Command` and must not be reused.
pub trait SpawnTied {
    fn spawn_tied(&mut self) -> std::io::Result<Child>;
}

impl SpawnTied for Command {
    fn spawn_tied(&mut self) -> std::io::Result<Child> {
        imp::spawn_tied(self)
    }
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

    pub fn spawn(mut cmd: Command) -> std::io::Result<std::process::Child> {
        cmd.spawn()
    }

    pub fn spawn_tied(c: &mut Command) -> std::io::Result<std::process::Child> {
        c.spawn()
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

    #[cfg(not(target_os = "linux"))]
    pub fn spawn(mut cmd: Command) -> std::io::Result<std::process::Child> {
        spawn_tied(&mut cmd)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn spawn_tied(c: &mut Command) -> std::io::Result<std::process::Child> {
        let child = c.spawn()?;
        #[cfg(target_os = "macos")]
        watch(child.id() as libc::pid_t);
        Ok(child)
    }

    /// Starts the watcher of `child`. It is forked twice so that launchd reaps it, not us. The pid cannot have been
    /// reused: nobody has waited for `child` yet. A failure leaves the child running without the tie.
    #[cfg(target_os = "macos")]
    fn watch(child: libc::pid_t) {
        // SAFETY: after fork only async-signal-safe system calls run (fork, close, setsid, kqueue, kevent, kill, _exit);
        // nothing allocates or takes a lock, and neither forked process returns.
        unsafe {
            let parent = libc::getpid();
            let descriptors = libc::getdtablesize().min(1 << 16);
            match libc::fork() {
                -1 => eprintln!("cannot watch child {child}: {}", std::io::Error::last_os_error()),
                0 => {
                    if libc::fork() == 0 {
                        wait_and_end(parent, child, descriptors);
                    }
                    libc::_exit(0);
                }
                middle => {
                    while libc::waitpid(middle, std::ptr::null_mut(), 0) == -1
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {}
                }
            }
        }
    }

    /// Body of the watcher process: SIGTERM to `child` once `parent` is gone, nothing if `child` ends first.
    ///
    /// # Safety
    /// Only for a freshly forked process: it closes every descriptor and never returns.
    #[cfg(target_os = "macos")]
    unsafe fn wait_and_end(parent: libc::pid_t, child: libc::pid_t, descriptors: libc::c_int) -> ! {
        // a copy of a pipe held here would keep its other end from ever seeing the end of it
        for fd in 0..descriptors {
            libc::close(fd);
        }
        // a Ctrl+C in the app's terminal is not for the watcher
        libc::setsid();
        let exit_of = |pid: libc::pid_t| libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let queue = libc::kqueue();
        let add = |event: libc::kevent| libc::kevent(queue, &event, 1, std::ptr::null_mut(), 0, std::ptr::null()) != -1;
        // the child first: if it is already gone there is nothing to do
        if queue == -1 || !add(exit_of(child)) {
            libc::_exit(0);
        }
        if !add(exit_of(parent)) {
            libc::kill(child, libc::SIGTERM);
            libc::_exit(0);
        }
        let mut seen = [exit_of(0), exit_of(0)];
        let n = loop {
            let n = libc::kevent(queue, std::ptr::null(), 0, seen.as_mut_ptr(), 2, std::ptr::null());
            if n != -1 || *libc::__error() != libc::EINTR {
                break n;
            }
        };
        if n > 0 && seen.iter().take(n as usize).all(|e| e.ident != child as libc::uintptr_t) {
            libc::kill(child, libc::SIGTERM);
        }
        libc::_exit(0);
    }

    #[cfg(target_os = "linux")]
    pub fn spawn_tied(c: &mut Command) -> std::io::Result<std::process::Child> {
        // the spawner thread needs an owned Command; leave an inert placeholder behind
        spawn(std::mem::replace(c, Command::new("")))
    }

    #[cfg(target_os = "linux")]
    type Job = (Command, std::sync::mpsc::Sender<std::io::Result<std::process::Child>>);

    /// The queue of the spawner thread, started on first use. The thread never exits: PR_SET_PDEATHSIG is tied to the
    /// thread that forked, so only a thread that lives as long as the process keeps the children alive until it ends.
    #[cfg(target_os = "linux")]
    static SPAWNER: std::sync::OnceLock<Result<std::sync::mpsc::Sender<Job>, String>> = std::sync::OnceLock::new();

    #[cfg(target_os = "linux")]
    fn spawner() -> std::io::Result<&'static std::sync::mpsc::Sender<Job>> {
        SPAWNER
            .get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<Job>();
                std::thread::Builder::new()
                    .name("child-spawner".into())
                    .spawn(move || {
                        for (mut cmd, reply) in rx {
                            kill_with_parent(&mut cmd);
                            let _ = reply.send(cmd.spawn());
                        }
                    })
                    .map(|_| tx)
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(|e| std::io::Error::other(format!("cannot start the child spawner thread: {e}")))
    }

    #[cfg(target_os = "linux")]
    pub fn spawn(cmd: Command) -> std::io::Result<std::process::Child> {
        let (reply, answer) = std::sync::mpsc::channel();
        let gone = || std::io::Error::other("the child spawner thread has stopped");
        spawner()?.send((cmd, reply)).map_err(|_| gone())?;
        answer.recv().map_err(|_| gone())?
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

    #[cfg(target_os = "linux")]
    #[test]
    fn child_outlives_a_short_lived_caller_thread() {
        let mut child = std::thread::spawn(|| {
            let mut c = Command::new("sleep");
            c.arg("5");
            spawn(c).unwrap()
        })
        .join()
        .unwrap();
        // the calling thread is gone; had the signal been tied to it the child would be dead well within this time
        std::thread::sleep(std::time::Duration::from_millis(300));
        let alive = child.try_wait().unwrap().is_none();
        child.kill().ok();
        child.wait().ok();
        assert!(alive, "the child must outlive the thread that asked for it");
        // Not testable in-process: that the child dies when the *process* exits (the spawner thread ends with it); the
        // control for the signal itself is `child_gets_sigterm_when_its_spawning_thread_dies` above.
    }

    /// Re-invoked by `a_sigkilled_parent_takes_its_spawn_tied_child_with_it` as the doomed parent; a no-op otherwise.
    /// Spawns from a short-lived thread on purpose: `spawn_tied` must not depend on the caller's thread.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn orphan_helper_spawns_a_tied_child() {
        let Some(pidfile) = std::env::var_os("PROCESS_ORPHAN_PIDFILE") else {
            return;
        };
        let child = std::thread::spawn(|| Command::new("sh").args(["-c", "sleep 60"]).spawn_tied().unwrap()).join().unwrap();
        std::fs::write(&pidfile, child.id().to_string()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(120));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn alive(pid: i32) -> bool {
        if cfg!(target_os = "macos") {
            // SAFETY: signal 0 only asks whether the pid exists; launchd reaps an orphan at once
            return unsafe { libc::kill(pid, 0) } == 0;
        }
        // a killed child waiting for init to reap it is a zombie: gone for our purposes
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.rsplit(')').next().is_some_and(|r| !r.trim_start().starts_with('Z')))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_sigkilled_parent_takes_its_spawn_tied_child_with_it() {
        let dir = std::env::temp_dir().join(format!("proc_orphan_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args(["platform::process::tests::orphan_helper_spawns_a_tied_child", "--exact", "--nocapture"])
            .env("PROCESS_ORPHAN_PIDFILE", &pidfile)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let pid: i32 = loop {
            if let Some(p) = std::fs::read_to_string(&pidfile).ok().and_then(|s| s.parse().ok()) {
                break p;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "helper never spawned its child");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(alive(pid), "control: the child runs while its parent lives");
        parent.kill().unwrap();
        parent.wait().unwrap();
        let killed = std::time::Instant::now();
        while alive(pid) {
            if killed.elapsed() > std::time::Duration::from_secs(3) {
                // SAFETY: signals only the pid this test recorded
                unsafe { libc::kill(pid, libc::SIGKILL) };
                panic!("the child survived its SIGKILLed parent");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The watcher that ties a child to us must hold none of our descriptors, or a later pipe never reports its end.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn tying_a_child_leaves_no_copy_of_an_open_pipe() {
        use std::io::Read;
        use std::process::Stdio;
        let mut cat = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn_tied().unwrap();
        let mut other = Command::new("sleep").arg("30").spawn_tied().unwrap();
        drop(cat.stdin.take());
        let (tx, rx) = std::sync::mpsc::channel();
        let mut out = cat.stdout.take().unwrap();
        std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
        let ended = rx.recv_timeout(std::time::Duration::from_secs(5));
        other.kill().ok();
        other.wait().ok();
        cat.kill().ok();
        cat.wait().ok();
        assert_eq!(ended, Ok(true), "a pipe of the first child is still open somewhere");
    }

    #[test]
    fn spawn_error_is_returned() {
        let e = spawn(Command::new("/definitely/not/a/program-rs")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
    }

    #[test]
    fn spawn_runs_the_command_as_built() {
        let mut c = Command::new("sh");
        c.args(["-c", "exit 3"]);
        assert_eq!(spawn(c).unwrap().wait().unwrap().code(), Some(3));
    }
}

/// First thing in both apps' `main`, before any thread exists.
/// Windows: later `LoadLibrary` calls search System32 only (full paths still load), never the exe's folder or `PATH`.
/// AppImage: `AppRun` put the bundled libraries on `LD_LIBRARY_PATH`, which this process has already read; children
/// (the host's `curl`, `pactl`) get the host's value back. Bundled helpers set it again in their own wrappers.
pub fn harden_startup() {
    #[cfg(windows)]
    {
        use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
        if let Err(e) = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } {
            eprintln!("cannot restrict the DLL search path: {e}");
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(host) = std::env::var_os("RECORDER_HOST_LD_LIBRARY_PATH") {
        if host.is_empty() {
            std::env::remove_var("LD_LIBRARY_PATH");
        } else {
            std::env::set_var("LD_LIBRARY_PATH", host);
        }
        std::env::remove_var("RECORDER_HOST_LD_LIBRARY_PATH");
    }
}
