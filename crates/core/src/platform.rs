//! The few things that need the operating system directly: low priority for
//! a syncing thread, and waking the computer for a scheduled run.
//!
//! Everything here is best effort. Where a platform cannot do something the
//! call returns an error saying so, and syncing carries on without it.

use std::io;
use std::time::SystemTime;

/// While this is alive the current thread runs at low CPU and disk priority.
pub struct LowPriority(());

/// While this is alive the computer will not go to sleep on its own.
pub struct KeepAwake(());

/// Wakes the computer from sleep at a set time, for as long as it is alive.
pub struct WakeTimer(#[allow(dead_code)] imp::Timer);

/// Whether this process has administrator rights. Nothing here can tell, so
/// it is always false.
pub fn is_elevated() -> bool {
    false
}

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

impl KeepAwake {
    pub fn enter() -> io::Result<Self> {
        imp::keep_awake(true).map(|()| KeepAwake(()))
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let _ = imp::keep_awake(false);
    }
}

impl WakeTimer {
    /// Whether this platform can wake the computer at all.
    pub const SUPPORTED: bool = cfg!(windows);

    pub fn at(when: SystemTime) -> io::Result<Self> {
        imp::Timer::at(when).map(WakeTimer)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io;
    use std::time::SystemTime;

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

    pub fn keep_awake(_on: bool) -> io::Result<()> {
        Err(io::Error::other(
            "keeping the computer awake is only supported on Windows",
        ))
    }

    pub struct Timer;

    impl Timer {
        pub fn at(_when: SystemTime) -> io::Result<Self> {
            Err(io::Error::other(
                "waking the computer is only supported on Windows",
            ))
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::io;
    use std::time::SystemTime;

    pub fn low_priority(_on: bool) -> io::Result<()> {
        Err(io::Error::other(
            "low priority is not supported on this system",
        ))
    }

    pub fn keep_awake(_on: bool) -> io::Result<()> {
        Err(io::Error::other(
            "keeping the computer awake is only supported on Windows",
        ))
    }

    pub struct Timer;

    impl Timer {
        pub fn at(_when: SystemTime) -> io::Result<Self> {
            Err(io::Error::other(
                "waking the computer is only supported on Windows",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn low_priority_can_be_entered_and_left() {
        // On its own thread, so the test runner's thread is left alone.
        std::thread::spawn(|| {
            let guard = LowPriority::enter().expect("entering low priority");
            drop(guard);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn waking_is_refused_with_a_reason_off_windows() {
        let refused = WakeTimer::at(SystemTime::now())
            .err()
            .expect("no wake timers here");
        assert!(refused.to_string().contains("only supported on Windows"));
        assert!(KeepAwake::enter().is_err());
    }
}
