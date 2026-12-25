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
use crate::shadow::Session;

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
    /// Files that were locked and so were read from a shadow copy.
    pub shadow_copied: usize,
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
        if self.shadow_copied > 0 {
            text.push_str(&format!(", {} from a shadow copy", self.shadow_copied));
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
        text
    }
}

pub fn execute(job: &Job, plan: &Plan, stamp: &str, report: &mut Report) {
    // Any shadow copies made along the way are deleted when this is dropped.
    let mut shadows = Session::new(job.shadow_copy);
    execute_with(job, plan, stamp, report, &mut shadows);
}

/// As `execute`, reporting how far along it is to `tracker`.
pub fn execute_tracked(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    report: &mut Report,
    tracker: &mut Tracker,
) {
    let mut shadows = Session::new(job.shadow_copy);
    run_plan(job, plan, stamp, None, report, &mut shadows, tracker);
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
    let mut shadows = Session::new(job.shadow_copy);
    run_plan(job, plan, stamp, Some(seen), report, &mut shadows, tracker);
}

/// As `execute`, with the shadow copies to use supplied by the caller.
pub fn execute_with(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    report: &mut Report,
    shadows: &mut Session,
) {
    run_plan(
        job,
        plan,
        stamp,
        None,
        report,
        shadows,
        &mut Tracker::none(),
    );
}

fn run_plan(
    job: &Job,
    plan: &Plan,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    shadows: &mut Session,
    tracker: &mut Tracker,
) {
    for (index, action) in plan.actions.iter().enumerate() {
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
        run_action(job, action, stamp, seen, report, shadows, tracker);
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
#[allow(clippy::too_many_arguments)]
fn run_action(
    job: &Job,
    action: &Action,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    shadows: &mut Session,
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
            copy(
                job, *to, path, *conflict, stamp, seen, report, shadows, tracker,
            ),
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
            // folder holds files this run did not delete.
            if fs::remove_dir(root(*side).join(path)).is_ok() {
                report.dirs_deleted += 1;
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

#[allow(clippy::too_many_arguments)]
fn copy(
    job: &Job,
    to: Side,
    rel: &str,
    conflict: bool,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    shadows: &mut Session,
    tracker: &mut Tracker,
) -> io::Result<()> {
    let from_root = match to {
        Side::Destination => &job.source,
        Side::Source => &job.destination,
    };
    // A link is not read through either.
    clear_of_links(from_root, rel)?;
    let src = from_root.join(rel);
    match copy_from(job, to, rel, &src, conflict, stamp, seen, report, tracker) {
        // The file is locked by another program. Read it from a shadow copy
        // of its volume instead, if the job allows and one can be made.
        Err(error) if shadows.wants(&error) => {
            let frozen = shadows.path_for(&src).map_err(|why| {
                io::Error::other(format!(
                    "the file is in use by another program ({error}), and a shadow copy could not be used: {why}"
                ))
            })?;
            copy_from(
                job, to, rel, &frozen, conflict, stamp, seen, report, tracker,
            )?;
            report.shadow_copied += 1;
            Ok(())
        }
        other => other,
    }
}

/// Copies the file at `src`, which is `rel` on the other side or a frozen
/// picture of it, into place as `rel` on side `to`.
#[allow(clippy::too_many_arguments)]
fn copy_from(
    job: &Job,
    to: Side,
    rel: &str,
    src: &Path,
    conflict: bool,
    stamp: &str,
    seen: Option<Seen>,
    report: &mut Report,
    tracker: &mut Tracker,
) -> io::Result<()> {
    let to_root = match to {
        Side::Destination => &job.destination,
        Side::Source => &job.source,
    };
    let dst = to_root.join(rel);
    // Find out that the file cannot be read before anything is moved aside
    // to make room for it.
    drop(File::open(src)?);
    clear_of_links(to_root, rel)?;
    // What the scan saw at the target, when this run has a scan to go by.
    let scanned = seen.map(|seen| seen.get(to, rel));
    if let Some(entry) = scanned {
        unchanged(&dst, entry)?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let src_meta = fs::metadata(src)?;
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

    // With verify on, a copy that does not match the source is an error.
    // Either kind of copy is checked before it replaces the target, and a
    // delta copy that is off is redone as a whole-file copy.
    let mismatch = Cell::new(false);
    let check = |copy: &Path| -> io::Result<()> {
        if job.verify && checksum(src)? != checksum(copy)? {
            let now = fs::metadata(src)?;
            let moved =
                now.len() != src_meta.len() || FileTime::from_last_modification_time(&now) != mtime;
            mismatch.set(true);
            return Err(io::Error::other(if moved {
                "the file changed while it was being copied; it will be copied again on the next run"
            } else {
                "checksum mismatch: the copy does not match the source"
            }));
        }
        // The copy may have taken hours. Look again before replacing.
        clear_of_links(to_root, rel)?;
        match scanned {
            // If the old file was moved aside, nothing should be there now.
            Some(entry) => unchanged(&dst, entry.filter(|_| base)),
            None => Ok(()),
        }
    };
    let mut written = 0;
    let mut done = false;
    if base && delta {
        match delta_beside(src, &dst, mtime, &check, &mut |bytes| tracker.bytes(bytes)) {
            Ok(bytes) => {
                written = bytes;
                done = true;
            }
            // It did not match the source: do it again as a whole file.
            Err(_) if mismatch.get() => {}
            Err(e) => return Err(e),
        }
    }
    if !done {
        written = whole_copy(src, &dst, mtime, &check, &mut |bytes| tracker.bytes(bytes))?;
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

/// `report.txt` becomes `report (conflict 20261111-160500).txt`.
fn conflict_name(file: &Path, stamp: &str) -> PathBuf {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = match file.extension() {
        Some(ext) => format!("{stem} (conflict {stamp}).{}", ext.to_string_lossy()),
        None => format!("{stem} (conflict {stamp})"),
    };
    file.with_file_name(name)
}

/// Has `fill` write a temporary file beside `dst`, then renames it into
/// place, so `dst` is never seen half written, whenever the run stops.
/// `check` sees the temporary file just before it replaces anything.
fn build_beside(
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    fill: &mut dyn FnMut(&Path) -> io::Result<u64>,
) -> io::Result<u64> {
    let tmp = reserve_temp(dst)?;
    let result = fill(&tmp).and_then(|bytes| {
        filetime::set_file_mtime(&tmp, mtime)?;
        check(&tmp)?;
        fs::rename(&tmp, dst)?;
        Ok(bytes)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn whole_copy(
    src: &Path,
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    copied: &mut dyn FnMut(u64),
) -> io::Result<u64> {
    build_beside(dst, mtime, check, &mut |tmp| {
        copy_contents(src, tmp, copied)
    })
}

/// Copies `dst` to a temporary file, brings that up to date with `src` by
/// rewriting only the blocks that differ, and renames it into place.
fn delta_beside(
    src: &Path,
    dst: &Path,
    mtime: FileTime,
    check: &dyn Fn(&Path) -> io::Result<()>,
    read: &mut dyn FnMut(u64),
) -> io::Result<u64> {
    // A target that may not be written fails here, before a copy is made.
    drop(OpenOptions::new().write(true).open(dst)?);
    build_beside(dst, mtime, check, &mut |tmp| {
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
    use crate::shadow::tests::Fake;
    use std::sync::{Arc, Mutex};

    fn job(root: &Path, shadow_copy: bool) -> Job {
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
            shadow_copy,
            compare_contents: false,
            max_delete_percent: None,
            bandwidth_limit_kbps: None,
            include: vec![],
            exclude: vec![],
        }
    }

    /// A file that cannot be read where it lives is read from the shadow
    /// copy instead. The stand-in treats "not found" as "locked".
    #[test]
    fn a_locked_file_is_copied_from_a_shadow_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for folder in ["src", "dst", "frozen"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        fs::write(root.join("src/free.txt"), "free").unwrap();
        fs::write(root.join("frozen/locked.db"), "frozen contents").unwrap();
        fs::write(root.join("dst/locked.db"), "old").unwrap();
        let plan = Plan {
            actions: ["free.txt", "locked.db", "gone.txt"]
                .map(|path| Action::Copy {
                    to: Side::Destination,
                    path: path.into(),
                    conflict: false,
                })
                .to_vec(),
            skipped: vec![],
        };
        let log = Arc::new(Mutex::new(Vec::new()));
        let session = |enabled| {
            Session::with(
                enabled,
                Box::new(Fake {
                    live: root.join("src"),
                    frozen: root.join("frozen"),
                    log: log.clone(),
                    fail: false,
                }),
                |e| e.kind() == io::ErrorKind::NotFound,
            )
        };

        // Without the option the locked file simply fails.
        let mut report = Report::default();
        let mut off = session(false);
        execute_with(&job(root, false), &plan, "s", &mut report, &mut off);
        drop(off);
        assert_eq!(report.errors.len(), 2);
        assert_eq!(
            fs::read_to_string(root.join("dst/locked.db")).unwrap(),
            "old"
        );
        assert!(log.lock().unwrap().is_empty());

        // With it, the file comes from the shadow copy, which is then deleted.
        let mut report = Report::default();
        let mut on = session(true);
        execute_with(&job(root, true), &plan, "s", &mut report, &mut on);
        drop(on);
        assert_eq!(
            fs::read_to_string(root.join("dst/locked.db")).unwrap(),
            "frozen contents"
        );
        assert_eq!(report.shadow_copied, 1);
        assert_eq!(report.files_updated, 2);
        assert_eq!(report.verified, 2);
        // A file missing from the shadow copy too is still reported.
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].0, "gone.txt");
        assert!(report.summary().contains("1 from a shadow copy"));
        assert_eq!(*log.lock().unwrap(), ["create", "delete one"]);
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
