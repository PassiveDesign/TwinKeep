//! The one thing that needs the operating system directly: low priority
//! for a syncing thread.
//!
//! It is best effort. Where a platform cannot do it the call returns an
//! error saying so, and syncing carries on without it.

use std::io;

/// While this is alive the current thread runs at low CPU and disk priority.
pub struct LowPriority(());

impl LowPriority {
    pub fn enter() -> io::Result<Self> {
        imp::low_priority(true).map(|()| LowPriority(()))
    }
}

impl Drop for LowPriority {
    fn drop(&mut self) {
        let _ = imp::low_priority(false);
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io;

    /// Lowers this thread's CPU niceness and puts its disk I/O in the
    /// lowest best-effort class. Raising them again needs a privilege most
    /// accounts lack, so turning it off is attempted and may not take; the
    /// threads that run jobs are short-lived, which bounds the effect.
    pub fn low_priority(on: bool) -> io::Result<()> {
        const IOPRIO_WHO_PROCESS: libc::c_int = 1;
        const IOPRIO_CLASS_BEST_EFFORT: libc::c_int = 2;
        const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
        let (nice, io_level) = if on { (10, 7) } else { (0, 4) };
        // SAFETY: plain syscalls on the calling thread (id 0), no pointers.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            if libc::setpriority(libc::PRIO_PROCESS, tid, nice) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::syscall(
                libc::SYS_ioprio_set,
                IOPRIO_WHO_PROCESS,
                0,
                (IOPRIO_CLASS_BEST_EFFORT << IOPRIO_CLASS_SHIFT) | io_level,
            );
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::io;

    pub fn low_priority(_on: bool) -> io::Result<()> {
        Err(io::Error::other(
            "low priority is not supported on this system",
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_os = "linux")]
    fn low_priority_can_be_entered_and_left() {
        // On its own thread, so the test runner's thread is left alone.
        std::thread::spawn(|| {
            let guard = super::LowPriority::enter().expect("entering low priority");
            drop(guard);
        })
        .join()
        .unwrap();
    }
}
