//! Thread-level scheduling hints.

/// Below-normal CPU (and, on Windows, I/O and memory) priority for the calling worker thread only.
pub fn background_priority() {
    imp::background_priority()
}

#[cfg(windows)]
mod imp {
    pub fn background_priority() {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
}

#[cfg(target_os = "linux")]
mod imp {
    /// Nice value 10 for this thread (Linux nice is per thread); a thread that is already nicer keeps its value, and a
    /// refusal is ignored: a hint, never an error.
    pub fn background_priority() {
        // SAFETY: plain syscalls with scalar arguments; gettid cannot fail.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            if libc::getpriority(libc::PRIO_PROCESS, tid) < 10 {
                libc::setpriority(libc::PRIO_PROCESS, tid, 10);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    /// The utility QoS class for this thread; a refusal is ignored. Threads it starts do not inherit it for certain.
    pub fn background_priority() {
        // SAFETY: a plain call with scalar arguments, about the calling thread only
        unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    /// No backend.
    pub fn background_priority() {}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn nice_of_this_thread() -> i32 {
        // SAFETY: plain syscalls with no pointers; gettid cannot fail
        unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t) }
    }

    #[test]
    fn background_priority_lowers_only_the_calling_thread() {
        let main_before = nice_of_this_thread();
        if main_before >= 10 {
            // a worker would inherit nice >= 10 from this thread, so lowering could not be told from inheriting
            eprintln!("inconclusive: this thread's nice is already {main_before} (>= 10); run the test from a normal-priority process");
            return;
        }
        let in_worker = std::thread::spawn(|| {
            background_priority();
            nice_of_this_thread()
        })
        .join()
        .unwrap();
        assert!(in_worker >= 10, "worker nice {in_worker}");
        assert_eq!(nice_of_this_thread(), main_before, "other threads are untouched");
    }

    #[test]
    fn a_thread_that_is_already_nicer_is_left_alone() {
        let n = std::thread::spawn(|| {
            // SAFETY: as above; raising the nice value never needs privileges
            unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t, 15) };
            background_priority();
            nice_of_this_thread()
        })
        .join()
        .unwrap();
        assert_eq!(n, 15);
    }
}
