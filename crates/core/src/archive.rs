//! Keeps old revisions of files that are overwritten or deleted.
//!
//! Revisions from one run sit together under a folder named for the time the
//! run started: `<archive root>/<YYYYMMDD-HHMMSS>/<path relative to job root>`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDateTime, TimeDelta};

pub const STAMP_FORMAT: &str = "%Y%m%d-%H%M%S";

pub fn new_stamp() -> String {
    Local::now().format(STAMP_FORMAT).to_string()
}

/// Where the revision of `rel` goes, avoiding anything already archived.
pub fn slot(archive_root: &Path, stamp: &str, rel: &str) -> io::Result<PathBuf> {
    let base = archive_root.join(stamp).join(rel);
    let mut target = base.clone();
    let mut n = 1;
    while target.try_exists()? {
        let mut name = base.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{n}"));
        target = base.with_file_name(name);
        n += 1;
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(target)
}

/// Moves a file into the archive. Falls back to copy and delete when the
/// archive is on another volume.
pub fn move_in(file: &Path, target: &Path) -> io::Result<()> {
    if fs::rename(file, target).is_ok() {
        return Ok(());
    }
    fs::copy(file, target)?;
    fs::remove_file(file)
}

/// Deletes run folders older than `retention_days`. Returns how many went.
pub fn prune(archive_root: &Path, retention_days: u32) -> io::Result<usize> {
    let cutoff = Local::now().naive_local() - TimeDelta::days(retention_days as i64);
    let dir = match fs::read_dir(archive_root) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for item in dir {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        // Only folders this module named are touched.
        let Ok(when) = NaiveDateTime::parse_from_str(name, STAMP_FORMAT) else {
            continue;
        };
        if when < cutoff && item.file_type()?.is_dir() {
            fs::remove_dir_all(item.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}
