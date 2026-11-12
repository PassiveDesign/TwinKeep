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

/// Whether this process has administrator rights. Always false off Windows.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY: the token handle is checked before use and closed after, and
    // the buffer passed is a TOKEN_ELEVATION of the size given.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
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

#[cfg(windows)]
mod imp {
    use std::io;
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_SUPPORTED, HANDLE};
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    use windows_sys::Win32::System::Threading::{
        CancelWaitableTimer, CreateWaitableTimerW, GetCurrentThread, SetThreadPriority,
        SetWaitableTimer, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    };

    /// Background mode lowers the thread's CPU, disk and memory priority
    /// together, and only for this thread, so the window stays responsive.
    pub fn low_priority(on: bool) -> io::Result<()> {
        let mode = if on {
            THREAD_MODE_BACKGROUND_BEGIN
        } else {
            THREAD_MODE_BACKGROUND_END
        };
        // SAFETY: the pseudo-handle for the current thread is always valid.
        if unsafe { SetThreadPriority(GetCurrentThread(), mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn keep_awake(on: bool) -> io::Result<()> {
        let state = if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: takes flags only.
        if unsafe { SetThreadExecutionState(state) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub struct Timer(HANDLE);

    impl Timer {
        pub fn at(when: SystemTime) -> io::Result<Self> {
            // Windows counts 100 ns ticks from 1601. A positive due time is
            // an absolute time.
            const TICKS_1601_TO_1970: i64 = 116_444_736_000_000_000;
            let since_1970 = when
                .duration_since(UNIX_EPOCH)
                .map_err(|_| io::Error::other("wake time is before 1970"))?;
            let due = TICKS_1601_TO_1970 + (since_1970.as_nanos() / 100) as i64;
            // SAFETY: null attributes and name are allowed. The handle is
            // owned by the returned value and closed when it is dropped.
            unsafe {
                let handle = CreateWaitableTimerW(std::ptr::null(), 1, std::ptr::null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let timer = Timer(handle);
                // The last argument asks Windows to wake the system.
                if SetWaitableTimer(handle, &due, 0, None, std::ptr::null(), 1) == 0 {
                    return Err(io::Error::last_os_error());
                }
                if GetLastError() == ERROR_NOT_SUPPORTED {
                    return Err(io::Error::other(
                        "this computer does not support waking from sleep on a timer",
                    ));
                }
                Ok(timer)
            }
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateWaitableTimerW and is ours.
            unsafe {
                CancelWaitableTimer(self.0);
                CloseHandle(self.0);
            }
        }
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

#[cfg(not(any(windows, target_os = "linux")))]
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
    #[cfg(any(windows, target_os = "linux"))]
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
    #[cfg(not(windows))]
    fn waking_is_refused_with_a_reason_off_windows() {
        let refused = WakeTimer::at(SystemTime::now())
            .err()
            .expect("no wake timers here");
        assert!(refused.to_string().contains("only supported on Windows"));
        assert!(KeepAwake::enter().is_err());
    }

    #[test]
    #[cfg(windows)]
    fn windows_can_set_a_wake_timer_and_hold_the_system_awake() {
        let hour = std::time::Duration::from_secs(3600);
        // Machines without wake support refuse with a clear error. Either
        // outcome is fine; it must not fail any other way.
        match WakeTimer::at(SystemTime::now() + hour) {
            Ok(timer) => drop(timer),
            Err(e) => assert!(e.to_string().contains("does not support"), "{e}"),
        }
        drop(KeepAwake::enter().expect("holding the system awake"));
    }
}
