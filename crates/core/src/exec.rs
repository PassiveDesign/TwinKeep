//! Carries out a plan: creates folders, copies files, archives old
//! revisions, deletes. One file failing does not stop the rest.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use filetime::FileTime;

use crate::archive;
use crate::job::{CopyMode, Job};
use crate::plan::{Action, Plan, Side};
use crate::progress::Tracker;
use crate::scan::{Entry, Tree};

/// Block size for delta copies.
pub const DELTA_BLOCK: usize = 128 * 1024;

/// What the scan at the start of the run saw on each side.
#[derive(Clone, Copy)]
pub(crate) struct Seen<'a> {
    pub source: &'a Tree,
    pub destination: &'a Tree,
}

impl<'a> Seen<'a> {
    fn get(&self, side: Side, rel: &str) -> Option<&'a Entry> {
        match side {
            Side::Source => self.source.get(rel),
            Side::Destination => self.destination.get(rel),
        }
    }
}

/// Why a path was deliberately not touched. Travels inside an `io::Error`
/// and ends up in `Report::skipped` instead of `Report::errors`.
#[derive(Debug)]
struct LeftAlone(&'static str);

impl fmt::Display for LeftAlone {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for LeftAlone {}

fn left_alone(why: &'static str) -> io::Error {
    io::Error::other(LeftAlone(why))
}

const CHANGED: &str = "changed while the job was running, so it was left for the next run";
const LINKED: &str = "is a symlink or is inside one, and symlinks are not followed";

/// Fails if `rel`, or any folder above it below `root`, is a symlink. The
/// root itself may be one.
pub(crate) fn clear_of_links(root: &Path, rel: &str) -> io::Result<()> {
    let mut path = root.to_path_buf();
    for part in rel.split('/') {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(left_alone(LINKED)),
            Ok(_) => {}
            // Nothing there, or it cannot be read: the step itself will say.
            Err(_) => break,
        }
    }
    Ok(())
}

/// Fails if the file now at `file` is not the one the scan saw. Nothing
/// there is fine, as nothing can be lost. A folder there is let through:
/// putting a file in its place fails by itself, and is an error.
fn unchanged(file: &Path, seen: Option<&Entry>) -> io::Result<()> {
    let meta = match fs::symlink_metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let now = Entry::from_metadata(&meta);
    if now.is_dir || seen.is_some_and(|seen| seen.matches(&now, 0)) {
        return Ok(());
    }
    Err(left_alone(CHANGED))
}

/// A name for a temporary file beside `file` that no other run is using. It
/// is short, so a file with a very long name can have one too.
pub(crate) fn temp_name(file: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    file.with_file_name(format!(
        ".tk-{:x}-{nanos:x}-{:x}{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        crate::TEMP_SUFFIX
    ))
}

/// Creates an empty temporary file beside `file`, never reusing one.
fn reserve_temp(file: &Path) -> io::Result<PathBuf> {
    loop {
        let tmp = temp_name(file);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(_) => return Ok(tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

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
    /// Copies read back and found to match the source by checksum.
    pub verified: usize,
    /// The destination was taken from the job's snapshot, not walked.
    pub used_snapshot: bool,
    /// Files whose time differed but whose contents matched, so they were
    /// not copied. Only their time was set.
    pub matched_by_content: usize,
    /// Every file copied, with the size and time of the version copied.
    pub transfers: Vec<Transfer>,
    /// Total size of the files copied.
    pub bytes_copied: u64,
    /// Bytes taken from the source to do it. Lower than `bytes_copied` when
    /// delta copies found unchanged blocks.
    pub bytes_written: u64,
    /// Files changed on both sides, where the newer one won.
    pub conflicts: Vec<String>,
    /// Paths left alone, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Paths that failed, with the error.
    pub errors: Vec<(String, String)>,
    /// What happened in each top-level subfolder of the job, by name. Files
    /// directly in the job's folder are under "". Only folders where
    /// something changed or failed are listed.
    pub folders: BTreeMap<String, FolderTally>,
    /// The run was stopped on request before it finished. What it did up to
    /// then is counted above; the rest is left for the next run.
    pub stopped: bool,
}

/// What one run did inside one subfolder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderTally {
    /// Files and folders created, updated, deleted, and items that failed.
    pub created: usize,
    pub updated: usize,
    pub deleted: usize,
    pub failed: usize,
}

impl FolderTally {
    /// "3 created, 1 failed", leaving out what did not happen.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = [
            (self.created, "created"),
            (self.updated, "updated"),
            (self.deleted, "deleted"),
            (self.failed, "failed"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
        parts.join(", ")
    }
}

/// The top-level subfolder an action belongs to: the first part of its
/// path, or "" for a file directly in the job's folder.
fn top_folder(path: &str, is_dir: bool) -> &str {
    match path.split_once('/') {
        Some((first, _)) => first,
        None if is_dir => path,
        None => "",
    }
}

/// One successful copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub path: String,
    /// The side copied onto.
    pub to: Side,
    pub size: u64,
    pub mtime_ms: i64,
}

impl Report {
    /// How many files and folders were created, updated or deleted.
    pub fn changes(&self) -> usize {
        self.dirs_created
            + self.files_created
            + self.files_updated
            + self.files_deleted
            + self.dirs_deleted
    }

    pub fn changed_anything(&self) -> bool {
        self.changes() > 0
    }

    /// One line on what the run did.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} created, {} updated, {} deleted, {} archived",
            self.files_created, self.files_updated, self.files_deleted, self.archived
        );
        if self.verified > 0 {
            text.push_str(&format!(", {} verified", self.verified));
        }
        if self.matched_by_content > 0 {
            text.push_str(&format!(", {} already matched", self.matched_by_content));
        }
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
        if self.stopped {
            text.push_str("; stopped before the end");
        }
        text
    }
}

pub fn execute(job: &Job, plan: &Plan, stamp: &str, report: &mut Report) {
    run_plan(job, plan, stamp, None, report, &mut Tracker::none());
}

/// As `execute`, reporting how far along it is to `tracker`.
pub fn execute_tracked(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    report: &mut Report,
    tracker: &mut Tracker,
) {
    run_plan(job, plan, stamp, None, report, tracker);
}

/// As `execute_tracked`, leaving alone any target that is no longer what
/// the scan in `seen` found.
pub(crate) fn execute_seen(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    seen: Seen,
    report: &mut Report,
    tracker: &mut Tracker,
) {
    run_plan(job, plan, stamp, Some(seen), report, tracker);
}

fn run_plan(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    tracker: &mut Tracker,
) {
    for (index, action) in plan.actions.iter().enumerate() {
        if crate::engine::stop_requested(&job.name) {
            report.stopped = true;
            break;
        }
        let (Action::CreateDir { path, .. }
        | Action::Copy { path, .. }
        | Action::Delete { path, .. }) = action;
        tracker.begin(index, path);
        let is_dir = matches!(
            action,
            Action::CreateDir { .. } | Action::Delete { is_dir: true, .. }
        );
        let before = (
            report.files_created + report.dirs_created,
            report.files_updated,
            report.files_deleted + report.dirs_deleted,
            report.errors.len(),
        );
        run_action(job, action, stamp, seen, report, tracker);
        tracker.end();
        let tally = FolderTally {
            created: report.files_created + report.dirs_created - before.0,
            updated: report.files_updated - before.1,
            deleted: report.files_deleted + report.dirs_deleted - before.2,
            failed: report.errors.len() - before.3,
        };
        if tally != FolderTally::default() {
            let entry = report
                .folders
                .entry(top_folder(path, is_dir).to_string())
                .or_default();
            entry.created += tally.created;
            entry.updated += tally.updated;
            entry.deleted += tally.deleted;
            entry.failed += tally.failed;
        }
    }
    tracker.finish();
}

/// Carries out one action, recording what happened in `report`.
fn run_action(
    job: &Job,
    action: &Action,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    tracker: &mut Tracker,
) {
    let root = |side: Side| -> &Path {
        match side {
            Side::Source => &job.source,
            Side::Destination => &job.destination,
        }
    };
    let (path, result) = match action {
        Action::CreateDir { side, path } => (
            path,
            clear_of_links(root(*side), path)
                .and_then(|()| fs::create_dir_all(root(*side).join(path)))
                .map(|()| report.dirs_created += 1),
        ),
        Action::Copy { to, path, conflict } => (
            path,
            copy(job, *to, path, *conflict, stamp, seen, report, tracker),
        ),
        Action::Delete {
            side,
            path,
            is_dir: true,
        } => {
            if let Err(e) = clear_of_links(root(*side), path) {
                report.skipped.push((path.clone(), e.to_string()));
                return;
            }
            // Fails when something is still inside, which is right: the
            // folder holds files this run did not delete, such as ones the
            // job leaves out. Say so, so it is clear why it is still there.
            match fs::remove_dir(root(*side).join(path)) {
                Ok(()) => report.dirs_deleted += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => report.skipped.push((path.clone(), KEPT_FOLDER.to_string())),
            }
            return;
        }
        Action::Delete {
            side,
            path,
            is_dir: false,
        } => (
            path,
            delete(job, *side, root(*side), path, stamp, seen, report),
        ),
    };
    if let Err(e) = result {
        let item = (path.clone(), e.to_string());
        if e.get_ref().is_some_and(|inner| inner.is::<LeftAlone>()) {
            report.skipped.push(item);
        } else {
            report.errors.push(item);
        }
    }
}

const KEPT_FOLDER: &str =
    "was not deleted, as it still holds files this job does not sync or could not delete";

/// Copies `rel` from the other side into place on side `to`.
///
/// The new copy is written in full, flushed to disk and checked beside the
/// target first. Only then is the file it replaces moved to the archive or
/// renamed as a conflict copy, and the new one renamed into place. A copy
/// that fails part-way leaves the target as it was.
#[allow(clippy::too_many_arguments)]
fn copy(
    job: &Job,
    to: Side,
    rel: &str,
    conflict: bool,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    tracker: &mut Tracker,
) -> io::Result<()> {
    let (from_root, to_root) = match to {
        Side::Destination => (&job.source, &job.destination),
        Side::Source => (&job.destination, &job.source),
    };
    // A link is not read through either.
    clear_of_links(from_root, rel)?;
    let src = from_root.join(rel);
    let dst = to_root.join(rel);
    // Find out that the file cannot be read before anything is written.
    drop(File::open(&src)?);
    clear_of_links(to_root, rel)?;
    // What the scan saw at the target, when this run has a scan to go by.
    let scanned = seen.map(|seen| seen.get(to, rel));
    if let Some(entry) = scanned {
        unchanged(&dst, entry)?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let src_meta = fs::metadata(&src)?;
    let mtime = FileTime::from_last_modification_time(&src_meta);
    let existed = dst.is_file();

    // With verify on, a copy that does not match the source is an error.
    // A delta copy that is off is redone as a whole-file copy.
    let mismatch = Cell::new(false);
    let check = |copy: &Path| -> io::Result<()> {
        if job.verify && checksum(&src)? != checksum(copy)? {
            let now = fs::metadata(&src)?;
            let moved =
                now.len() != src_meta.len() || FileTime::from_last_modification_time(&now) != mtime;
            mismatch.set(true);
            return Err(io::Error::other(if moved {
                "the file changed while it was being copied; it will be copied again on the next run"
            } else {
                "checksum mismatch: the copy does not match the source"
            }));
        }
        Ok(())
    };
    let mut built = None;
    if existed && job.copy == CopyMode::Delta {
        match delta_temp(&src, &dst, mtime, &check, &mut |bytes| tracker.bytes(bytes)) {
            Ok(done) => built = Some(done),
            // It did not match the source: do it again as a whole file.
            Err(_) if mismatch.get() => {}
            Err(e) => return Err(e),
        }
    }
    let (tmp, written) = match built {
        Some(done) => done,
        None => whole_temp(&src, &dst, mtime, &check, &mut |bytes| tracker.bytes(bytes))?,
    };

    // The copy may have taken hours. Look again before replacing anything,
    // then move the old file aside and put the new one in its place.
    let replaced = clear_of_links(to_root, rel)
        .and_then(|()| match scanned {
            Some(entry) => unchanged(&dst, entry),
            None => Ok(()),
        })
        .and_then(|()| replace(job, &tmp, &dst, to_root, rel, conflict, stamp, report));
    if let Err(e) = replaced {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    if job.verify {
        report.verified += 1;
    }
    report.transfers.push(Transfer {
        path: rel.to_string(),
        to,
        size: src_meta.len(),
        mtime_ms: crate::scan::Entry::from_metadata(&src_meta).mtime_ms,
    });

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

/// Puts the finished copy at `tmp` in place of `dst`, first keeping the file
/// there in the archive (when the job archives) or as a conflict copy. If
/// the last step fails, the old file is put back.
#[allow(clippy::too_many_arguments)]
fn replace(
    job: &Job,
    tmp: &Path,
    dst: &Path,
    to_root: &Path,
    rel: &str,
    conflict: bool,
    stamp: &str,
    report: &mut Report,
) -> io::Result<()> {
    let existed = dst.is_file();
    let aside = if existed && job.archive.enabled {
        let slot = archive::slot(&job.archive_root(to_root), stamp, rel)?;
        archive::move_in(dst, &slot)?;
        report.archived += 1;
        Some(slot)
    } else if existed && conflict {
        let kept = conflict_name(dst, stamp);
        fs::rename(dst, &kept)?;
        Some(kept)
    } else {
        None
    };
    if let Err(e) = fs::rename(tmp, dst) {
        if let Some(aside) = &aside {
            if let Err(back) = archive::move_in(aside, dst) {
                log::error!(
                    "{} could not be put back from {}: {back}",
                    dst.display(),
                    aside.display()
                );
            } else if job.archive.enabled {
                report.archived -= 1;
            }
        }
        return Err(e);
    }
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

/// Has `fill` write a temporary file beside `dst`, flushes it to disk,
/// gives it `mtime` and has `check` look at it. Returns the temporary
/// file, ready to be renamed into place, and what `fill` returned. Nothing
/// is left behind when any step fails.
fn build_temp(
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    fill: &mut dyn FnMut(&Path) -> io::Result<u64>,
) -> io::Result<(PathBuf, u64)> {
    let tmp = reserve_temp(dst)?;
    let result = fill(&tmp).and_then(|bytes| {
        // So a power cut never leaves an empty file under the real name.
        OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
        // After the flush, not before: on an SMB share, opening the file for
        // writing and flushing it resets its time to now, and every later
        // run would take the file as changed and copy it again.
        filetime::set_file_mtime(&tmp, mtime)?;
        check(&tmp)?;
        Ok(bytes)
    });
    match result {
        Ok(bytes) => Ok((tmp, bytes)),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Copies `src` to a temporary file beside `dst`.
fn whole_temp(
    src: &Path,
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    copied: &mut dyn FnMut(u64),
) -> io::Result<(PathBuf, u64)> {
    build_temp(dst, mtime, check, &mut |tmp| {
        copy_contents(src, tmp, copied)
    })
}

/// Copies `src` to `dst` by way of a temporary file, so `dst` is never
/// seen half written.
#[cfg(test)]
fn whole_copy(
    src: &Path,
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    copied: &mut dyn FnMut(u64),
) -> io::Result<u64> {
    let (tmp, bytes) = whole_temp(src, dst, mtime, check, copied)?;
    fs::rename(&tmp, dst).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(bytes)
}

/// Copies `dst` to a temporary file beside it and brings that up to date
/// with `src` by rewriting only the blocks that differ.
///
/// The copy of `dst` is made by the system, which on file systems that can
/// clone a file (Btrfs, XFS, APFS) or copy on the server (NFS 4.2, SMB 3)
/// moves no data. There, only the changed blocks are written. Elsewhere it
/// is no cheaper than a whole-file copy.
fn delta_temp(
    src: &Path,
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    read: &mut dyn FnMut(u64),
) -> io::Result<(PathBuf, u64)> {
    // A target that may not be written fails here, before a copy is made.
    drop(OpenOptions::new().write(true).open(dst)?);
    build_temp(dst, mtime, check, &mut |tmp| {
        fs::copy(dst, tmp)?;
        delta_copy_with(src, tmp, read)
    })
}

/// Files up to this size are copied in one call to the system.
const ONE_CALL_COPY_MAX: u64 = 8 * 1024 * 1024;

/// Copies a file's contents and permissions, telling `copied` about the
/// bytes as they go. A small file goes in one call, which lets the system
/// use its fastest route. A large one is copied in pieces so there is
/// progress to report while it goes.
fn copy_contents(src: &Path, dst: &Path, copied: &mut dyn FnMut(u64)) -> io::Result<u64> {
    let mut source = File::open(src)?;
    let meta = source.metadata()?;
    if meta.len() <= ONE_CALL_COPY_MAX {
        drop(source);
        let bytes = fs::copy(src, dst)?;
        copied(bytes);
        return Ok(bytes);
    }
    let mut target = File::create(dst)?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = read_full(&mut source, &mut buf)?;
        if n == 0 {
            break;
        }
        target.write_all(&buf[..n])?;
        total += n as u64;
        copied(n as u64);
    }
    target.flush()?;
    drop(target);
    // As the one-call copy does. Failing to is not worth failing the copy.
    let _ = fs::set_permissions(dst, meta.permissions());
    Ok(total)
}

/// Makes `dst` identical to `src` by rewriting only the blocks that differ.
/// Returns the bytes written.
///
/// The update is in place, so an interruption leaves a torn file. A run
/// therefore only uses this on a temporary copy.
pub fn delta_copy(src: &Path, dst: &Path) -> io::Result<u64> {
    delta_copy_with(src, dst, &mut |_| {})
}

/// As `delta_copy`, telling `read` about the bytes compared as they go.
fn delta_copy_with(src: &Path, dst: &Path, read: &mut dyn FnMut(u64)) -> io::Result<u64> {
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
        read(n as u64);
    }
    target.set_len(offset)?;
    target.flush()?;
    Ok(written)
}

/// BLAKE3 checksum of a file's contents.
pub fn checksum(path: &Path) -> io::Result<blake3::Hash> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hasher.finalize())
}

pub(crate) fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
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

fn delete(
    job: &Job,
    side: Side,
    root: &Path,
    rel: &str,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
) -> io::Result<()> {
    let file = root.join(rel);
    clear_of_links(root, rel)?;
    if let Some(seen) = seen {
        if file.is_dir() {
            return Err(left_alone(CHANGED));
        }
        unchanged(&file, seen.get(side, rel))?;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn job(root: &Path) -> Job {
        Job {
            name: "t".into(),
            source: root.join("src"),
            destination: root.join("dst"),
            enabled: true,
            mode: Default::default(),
            trigger: Default::default(),
            copy: CopyMode::WholeFile,
            propagate_deletes: true,
            archive: Default::default(),
            verify: true,
            snapshot: Default::default(),
            compare_contents: false,
            max_delete_percent: None,
            bandwidth_limit_kbps: None,
            include: vec![],
            exclude: vec![],
        }
    }

    /// A copy that fails part-way leaves the file it was to replace where it
    /// was: it is only archived once the new copy is ready.
    #[test]
    fn a_failed_copy_leaves_the_old_file_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/report.txt")).unwrap(); // cannot be copied
        fs::create_dir_all(root.join("dst")).unwrap();
        fs::write(root.join("dst/report.txt"), "old and good").unwrap();
        let mut job = job(root);
        job.archive.enabled = true;
        let plan = Plan {
            actions: vec![Action::Copy {
                to: Side::Destination,
                path: "report.txt".into(),
                conflict: true,
            }],
            skipped: vec![],
        };
        let mut report = Report::default();
        execute(&job, &plan, "s", &mut report);
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert_eq!(report.archived, 0);
        assert_eq!(
            fs::read_to_string(root.join("dst/report.txt")).unwrap(),
            "old and good"
        );
        let left: Vec<_> = fs::read_dir(root.join("dst"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 1, "something was left behind: {left:?}");
    }

    /// With archiving on, the old file is kept only once the new one is in.
    #[test]
    fn a_good_copy_archives_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("dst")).unwrap();
        fs::write(root.join("src/a.txt"), "new").unwrap();
        fs::write(root.join("dst/a.txt"), "old").unwrap();
        for copy in [CopyMode::WholeFile, CopyMode::Delta] {
            let mut job = job(root);
            job.archive.enabled = true;
            job.copy = copy;
            fs::write(root.join("dst/a.txt"), "old").unwrap();
            let plan = Plan {
                actions: vec![Action::Copy {
                    to: Side::Destination,
                    path: "a.txt".into(),
                    conflict: false,
                }],
                skipped: vec![],
            };
            let mut report = Report::default();
            let stamp = format!("{copy:?}");
            execute(&job, &plan, &stamp, &mut report);
            assert!(report.errors.is_empty(), "{report:?}");
            assert_eq!(report.archived, 1);
            assert_eq!(fs::read_to_string(root.join("dst/a.txt")).unwrap(), "new");
            let kept = root
                .join("dst")
                .join(crate::INTERNAL_DIR)
                .join("archive")
                .join(&stamp)
                .join("a.txt");
            assert_eq!(fs::read_to_string(kept).unwrap(), "old");
        }
    }

    #[test]
    fn checksums_tell_contents_apart() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("c"),
        );
        fs::write(&a, vec![1u8; 3_000_000]).unwrap();
        fs::write(&b, vec![1u8; 3_000_000]).unwrap();
        let mut other = vec![1u8; 3_000_000];
        other[2_999_999] = 2;
        fs::write(&c, other).unwrap();
        assert_eq!(checksum(&a).unwrap(), checksum(&b).unwrap());
        assert_ne!(checksum(&a).unwrap(), checksum(&c).unwrap());
    }

    #[test]
    fn a_copy_that_fails_its_check_never_replaces_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        let dst = dir.path().join("dst.txt");
        fs::write(&src, "new").unwrap();
        fs::write(&dst, "old and good").unwrap();
        let mtime = FileTime::from_unix_time(1000, 0);

        let reject = |_: &Path| Err(io::Error::other("checksum mismatch"));
        let error = whole_copy(&src, &dst, mtime, &reject, &mut |_| {}).unwrap_err();
        assert_eq!(error.to_string(), "checksum mismatch");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "old and good");
        let left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "temporary file was left behind: {left:?}");

        let accept = |_: &Path| Ok(());
        whole_copy(&src, &dst, mtime, &accept, &mut |_| {}).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "new");
    }
}
