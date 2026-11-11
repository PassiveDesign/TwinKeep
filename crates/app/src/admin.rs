//! Administrator rights on Windows: telling whether the app has them, and
//! starting it again with them. Other systems have no equivalent here.

/// Whether "run as administrator" means anything on this system.
pub const SUPPORTED: bool = cfg!(windows);

/// Passed to the copy of the app that replaces this one, so it waits for
/// this one to exit before it checks whether the app is already running.
pub const RELAUNCHED_FLAG: &str = "--relaunched";

/// Whether this process has administrator rights.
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

/// Starts a second copy of the app with administrator rights. Windows asks
/// the user to allow it. On success the caller should exit so the new copy
/// takes over.
#[cfg(windows)]
pub fn relaunch_elevated() -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = wide(exe.as_os_str());
    let verb = wide("runas".as_ref());
    // Carry this copy's own arguments over, such as starting in the tray.
    let mut args = RELAUNCHED_FLAG.to_string();
    for arg in std::env::args()
        .skip(1)
        .filter(|arg| arg != RELAUNCHED_FLAG)
    {
        args.push(' ');
        args.push_str(&arg);
    }
    let args = wide(args.as_ref());
    // SAFETY: every string is null-terminated and outlives the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            exe.as_ptr(),
            args.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean it started. Anything else is a failure, most
    // often the user answering No to the Windows prompt.
    if result as usize > 32 {
        Ok(())
    } else {
        Err(
            "Windows did not start the app as administrator. The prompt may have been declined."
                .into(),
        )
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

#[cfg(not(windows))]
pub fn relaunch_elevated() -> Result<(), String> {
    Err("Running as administrator is only available on Windows.".into())
}
