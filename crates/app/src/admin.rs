//! Administrator rights on Windows: telling whether the app has them, and
//! starting it again with them. Other systems have no equivalent here.

/// Whether "run as administrator" means anything on this system.
pub const SUPPORTED: bool = cfg!(windows);

/// Passed to the copy of the app that replaces this one, so it waits for
/// this one to exit before it checks whether the app is already running.
pub const RELAUNCHED_FLAG: &str = "--relaunched";

/// Whether this process has administrator rights.
pub fn is_elevated() -> bool {
    twinkeep_core::platform::is_elevated()
}

/// Would start a second copy of the app with administrator rights. No
/// supported system offers that, so it always says why not.
pub fn relaunch_elevated() -> Result<(), String> {
    Err("Running as administrator is only available on Windows.".into())
}
