//! Carries out a plan: creates folders, copies files, archives old
//! revisions, deletes. One file failing does not stop the rest.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use filetime::FileTime;

use crate::archive;
use crate::job::{CopyMode, Job};
use crate::plan::{Action, Plan, Side};

/// Block size for delta copies.
pub const DELTA_BLOCK: usize = 128 * 1024;

/// What a run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The actions planned. On a dry run this is all that is filled in.
    pub planned: Vec<Action>,
    pub dirs_created: usize,
    pub files_created: usize,
    pub files_updated: usize,
    pub files_deleted: usize,
    pub dirs_deleted: usize,
    /// Old revisions kept in the archive.
    pub archived: usize,
    /// Total size of the files copied.
    pub bytes_copied: u64,
    /// Bytes actually written to do it. Lower than `bytes_copied` when delta
    /// copies found unchanged blocks.
    pub bytes_written: u64,
    /// Files changed on both sides, where the newer one won.
    pub conflicts: Vec<String>,
    /// Paths left alone, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Paths that failed, with the error.
    pub errors: Vec<(String, String)>,
}

impl Report {
    pub fn changed_anything(&self) -> bool {
        self.dirs_created
            + self.files_created
            + self.files_updated
            + self.files_deleted
            + self.dirs_deleted
            > 0
    }

    /// One line on what the run did.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} created, {} updated, {} deleted, {} archived",
            self.files_created, self.files_updated, self.files_deleted, self.archived
        );
        if self.bytes_copied > 0 {
            text.push_str(&format!(
                "; wrote {} of {} bytes",
                self.bytes_written, self.bytes_copied
            ));
        }
        if !self.conflicts.is_empty() {
            text.push_str(&format!("; {} conflict(s)", self.conflicts.len()));
        }
        if !self.errors.is_empty() {
            text.push_str(&format!("; {} failed", self.errors.len()));
        }
        text
    }
}

pub fn execute(job: &Job, plan: &Plan, stamp: &str, report: &mut Report) {
    let root = |side: Side| -> &Path {
        match side {
            Side::Source => &job.source,
            Side::Destination => &job.destination,
        }
    };
    for action in &plan.actions {
        let (path, result) = match action {
            Action::CreateDir { side, path } => (
                path,
                fs::create_dir_all(root(*side).join(path)).map(|()| report.dirs_created += 1),
            ),
            Action::Copy { to, path, conflict } => (
                path,
                copy(
                    job,
                    root(to.other()),
                    root(*to),
                    path,
                    *conflict,
                    stamp,
                    report,
                ),
            ),
            Action::Delete {
                side,
                path,
                is_dir: true,
            } => {
                // Fails when something is still inside, which is right: the
                // folder holds files this run did not delete.
                if fs::remove_dir(root(*side).join(path)).is_ok() {
                    report.dirs_deleted += 1;
                }
                continue;
            }
            Action::Delete {
                side,
                path,
                is_dir: false,
            } => (path, delete(job, root(*side), path, stamp, report)),
        };
        if let Err(e) = result {
            report.errors.push((path.clone(), e.to_string()));
        }
    }
}

fn copy(
    job: &Job,
    from_root: &Path,
    to_root: &Path,
    rel: &str,
    conflict: bool,
    stamp: &str,
    report: &mut Report,
) -> io::Result<()> {
    let src = from_root.join(rel);
    let dst = to_root.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let src_meta = fs::metadata(&src)?;
    let mtime = FileTime::from_last_modification_time(&src_meta);
    let delta = job.copy == CopyMode::Delta;
    let existed = dst.is_file();

    // Deal with the copy being replaced. `base` says whether it is still in
    // place afterwards for a delta copy to build on.
    let mut base = existed;
    if existed && job.archive.enabled {
        let slot = archive::slot(&job.archive_root(to_root), stamp, rel)?;
        if delta {
            let old_mtime = FileTime::from_last_modification_time(&fs::metadata(&dst)?);
            fs::copy(&dst, &slot)?;
            filetime::set_file_mtime(&slot, old_mtime)?;
        } else {
            archive::move_in(&dst, &slot)?;
            base = false;
        }
        report.archived += 1;
    } else if existed && conflict {
        fs::rename(&dst, conflict_name(&dst, stamp))?;
        base = false;
    }

    let written = if base && delta {
        delta_copy(&src, &dst)?
    } else {
        whole_copy(&src, &dst, mtime)?
    };
    filetime::set_file_mtime(&dst, mtime)?;

    if existed {
        report.files_updated += 1;
    } else {
        report.files_created += 1;
    }
    if conflict {
        report.conflicts.push(rel.to_string());
    }
    report.bytes_copied += src_meta.len();
    report.bytes_written += written;
    Ok(())
}

/// `report.txt` becomes `report (conflict 20261111-160500).txt`.
fn conflict_name(file: &Path, stamp: &str) -> PathBuf {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = match file.extension() {
        Some(ext) => format!("{stem} (conflict {stamp}).{}", ext.to_string_lossy()),
        None => format!("{stem} (conflict {stamp})"),
    };
    file.with_file_name(name)
}

/// Copies to a temporary file beside the target, then renames it into place,
/// so the target is never seen half written.
fn whole_copy(src: &Path, dst: &Path, mtime: FileTime) -> io::Result<u64> {
    let mut name = std::ffi::OsString::from(".");
    name.push(dst.file_name().unwrap_or_default());
    name.push(crate::TEMP_SUFFIX);
    let tmp = dst.with_file_name(name);
    let result = fs::copy(src, &tmp).and_then(|bytes| {
        filetime::set_file_mtime(&tmp, mtime)?;
        fs::rename(&tmp, dst)?;
        Ok(bytes)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Makes `dst` identical to `src` by rewriting only the blocks that differ.
/// Returns the bytes written.
///
/// The update is in place. If it is interrupted the file is left with a
/// fresh modification time, so the next run sees it as different and
/// finishes the job.
pub fn delta_copy(src: &Path, dst: &Path) -> io::Result<u64> {
    let mut source = File::open(src)?;
    let mut target = OpenOptions::new().read(true).write(true).open(dst)?;
    let target_len = target.metadata()?.len();
    let mut new_block = vec![0u8; DELTA_BLOCK];
    let mut old_block = vec![0u8; DELTA_BLOCK];
    let mut offset = 0u64;
    let mut written = 0u64;
    loop {
        let n = read_full(&mut source, &mut new_block)?;
        if n == 0 {
            break;
        }
        let old = if offset < target_len {
            target.seek(SeekFrom::Start(offset))?;
            read_full(&mut target, &mut old_block[..n])?
        } else {
            0
        };
        if old != n || new_block[..n] != old_block[..n] {
            target.seek(SeekFrom::Start(offset))?;
            target.write_all(&new_block[..n])?;
            written += n as u64;
        }
        offset += n as u64;
    }
    target.set_len(offset)?;
    target.flush()?;
    Ok(written)
}

fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn delete(job: &Job, root: &Path, rel: &str, stamp: &str, report: &mut Report) -> io::Result<()> {
    let file = root.join(rel);
    let result = if job.archive.enabled {
        let slot = archive::slot(&job.archive_root(root), stamp, rel)?;
        archive::move_in(&file, &slot).map(|()| report.archived += 1)
    } else {
        fs::remove_file(&file)
    };
    match result {
        Ok(()) => {
            report.files_deleted += 1;
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
