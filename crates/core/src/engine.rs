//! One run of a job from start to finish.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::archive;
use crate::compare;
use crate::exec;
use crate::job::{Job, SyncMode};
use crate::plan;
use crate::platform::LowPriority;
use crate::progress::{Progress, Tracker, ACTION_COST};
use crate::respell;
use crate::scan::{self, fold_case, scan};
use crate::settings::Settings;
use crate::snapshot;
use crate::state::{Folders, State};

pub use crate::exec::Report;

fn job_lock(name: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(name.to_lowercase())
        .or_default()
        .clone()
}

/// Holds a job for this process until the returned file is dropped, waiting
/// for another process to finish with it first. The system lets go of the
/// lock if the process dies. The file is never deleted: two processes could
/// then each hold a lock on a different file of the same name.
fn lock_across_processes(state_dir: &Path, name: &str) -> Result<File> {
    fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let path = state_dir.join(format!("{}.lock", name.to_lowercase()));
    let context = || format!("locking {}", path.display());
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(context)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            log::info!("[{name}] another TwinKeep is running this job; waiting for it");
            file.lock().with_context(context)?;
        }
        Err(TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
            log::warn!("[{name}] {} cannot be locked: {e}", path.display());
        }
        Err(TryLockError::Error(e)) => return Err(e).with_context(context),
    }
    Ok(file)
}

fn stop_requests() -> &'static Mutex<HashSet<String>> {
    static STOPS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    STOPS.get_or_init(Default::default)
}

/// Asks the run of the job named `name` that is under way, or waiting for
/// its turn, to stop. It finishes the file it is on and leaves the rest for
/// the next run. Meant for a job that is running: a request made when none
/// is stops the next run before it changes anything.
pub fn request_stop(name: &str) {
    stop_requests()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(name.to_lowercase());
}

/// Whether the job named `name` has been asked to stop.
pub fn stop_requested(name: &str) -> bool {
    stop_requests()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&name.to_lowercase())
}

/// Forgets a request to stop once the run it was for has ended, so the next
/// run goes ahead.
struct StopRequest<'a>(&'a str);

impl Drop for StopRequest<'_> {
    fn drop(&mut self) {
        stop_requests()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0.to_lowercase());
    }
}

static MAX_PARALLEL: AtomicUsize = AtomicUsize::new(2);
static LOW_PRIORITY: AtomicBool = AtomicBool::new(false);

/// Applies the preferences that govern how runs behave: how many may go at
/// once, and whether they run at low priority. Call it when settings are
/// loaded or changed. It takes effect from the next run to start.
pub fn configure(settings: &Settings) {
    MAX_PARALLEL.store(
        settings.max_parallel_jobs.max(1) as usize,
        Ordering::Relaxed,
    );
    LOW_PRIORITY.store(settings.low_priority, Ordering::Relaxed);
}

/// A place among the runs allowed to go at once. Waits for one if all are
/// taken, and gives it back when dropped.
struct Slot;

fn slots() -> &'static (Mutex<usize>, Condvar) {
    static SLOTS: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}

impl Slot {
    fn take() -> Slot {
        let (running, freed) = slots();
        let mut running = running.lock().unwrap_or_else(|p| p.into_inner());
        while *running >= MAX_PARALLEL.load(Ordering::Relaxed) {
            // The timeout is there to notice the limit being raised.
            running = freed
                .wait_timeout(running, Duration::from_millis(200))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        *running += 1;
        Slot
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (running, freed) = slots();
        *running.lock().unwrap_or_else(|p| p.into_inner()) -= 1;
        freed.notify_one();
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RunOptions {
    /// Plan only. Nothing is changed.
    pub dry_run: bool,
    /// Run even when a side looks unexpectedly empty.
    pub force: bool,
    /// Walk the destination even if the job keeps a snapshot of it. Runs a
    /// person starts by hand ask for this, to be sure of what is there.
    pub full_scan: bool,
}

/// Runs `job` once. `state_dir` holds what two-way jobs remember between runs.
///
/// An `Err` means the run could not start or finish as a whole. Individual
/// files that failed are listed in `Report::errors`.
///
/// Two runs of the same job never overlap, in one process or in several
/// sharing a state folder: the second waits for the first. So a manual run
/// and a triggered run cannot collide.
pub fn run_job(job: &Job, state_dir: &Path, options: RunOptions) -> Result<Report> {
    run_job_with(job, state_dir, options, &|_| {})
}

/// As `run_job`, telling `on_progress` how far along the run is: once when
/// it starts reading the folders, then as it works through the changes.
/// A dry run reports nothing.
pub fn run_job_with(
    job: &Job,
    state_dir: &Path,
    options: RunOptions,
    on_progress: &dyn Fn(&Progress),
) -> Result<Report> {
    job.validate()?;
    let lock = job_lock(&job.name);
    let _running = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // A preview changes nothing, so it neither waits nor leaves a file.
    let _held = (!options.dry_run)
        .then(|| lock_across_processes(state_dir, &job.name))
        .transpose()?;
    // A preview changes nothing and is quick, so it does not queue.
    let _slot = (!options.dry_run).then(Slot::take);
    // A stop asked for while the run waited for its turn still counts.
    let _stop = (!options.dry_run).then(|| StopRequest(&job.name));
    let _low = if LOW_PRIORITY.load(Ordering::Relaxed) && !options.dry_run {
        LowPriority::enter()
            .inspect_err(|e| log::warn!("could not lower priority: {e}"))
            .ok()
    } else {
        None
    };
    if !job.source.is_dir() {
        bail!("source folder {} is not reachable", job.source.display());
    }
    if !job.destination.is_dir() {
        // Create the last folder only. A missing parent more likely means a
        // drive or share that is not connected.
        let parent_ok = job.destination.parent().is_some_and(Path::is_dir);
        if !parent_ok {
            bail!(
                "destination folder {} is not reachable",
                job.destination.display()
            );
        }
        if !options.dry_run {
            fs::create_dir(&job.destination)
                .with_context(|| format!("creating {}", job.destination.display()))?;
        }
    }

    if !options.dry_run {
        on_progress(&Progress::scanning());
    }
    let filter = job.filter()?;
    let scan_destination = || -> Result<_> {
        if job.destination.is_dir() {
            scan::scan_noting(&job.destination, &filter)
        } else {
            Ok(Default::default())
        }
    };
    let scan_both = || -> Result<_> { Ok((scan(&job.source, &filter)?, scan_destination()?.0)) };

    // A one-way job may know what is in its destination without walking it.
    let snapshot_file = snapshot::file(state_dir, &job.name);
    let remembered = if job.uses_snapshot() && !options.full_scan {
        snapshot::load(&snapshot_file, job, &filter)
    } else {
        None
    };
    let (mut source, mut passed) = scan::scan_noting(&job.source, &filter)?;
    let used_snapshot = remembered.is_some();
    let (mut destination, scanned_at) = match remembered {
        Some((tree, scanned_at)) => (tree, scanned_at),
        None => {
            let (tree, on_destination) = scan_destination()?;
            passed.bad_names.extend(on_destination.bad_names);
            passed.stale_temps.extend(on_destination.stale_temps);
            (tree, snapshot::walked_now())
        }
    };

    let two_way = job.mode == SyncMode::TwoWay;
    let state_file = State::file(state_dir, &job.name);
    let mut state = if two_way {
        State::load_for(&state_file, job)?
    } else {
        State::default()
    };

    // Whether the job has finished a run with these folders before, in
    // either direction.
    let first_run = compare::is_first_run(state_dir, job);

    // A two-way job with no record cannot tell which side changed a file.
    // If it has synced these folders one way before, the destination is a
    // known copy of the source and the run is a changeover. Otherwise every
    // file that differs would be a conflict, so it starts with one side
    // empty instead.
    let changeover = two_way && state.is_new() && !first_run;
    if two_way && !options.force && state.is_new() && first_run {
        let has_files = |tree: &crate::scan::Tree| tree.values().any(|e| !e.is_dir);
        if has_files(&source) && has_files(&destination) {
            bail!("{BOTH_HAVE_FILES}. Empty one of them, or run with force to go ahead");
        }
    }

    // A drive that is not mounted shows up as an empty folder. Acting on
    // that would delete everything on the other side.
    if !options.force && job.propagate_deletes {
        let emptied = |tree: &crate::scan::Tree, other: &crate::scan::Tree| {
            tree.is_empty() && !other.is_empty()
        };
        if two_way && !state.entries.is_empty() {
            if emptied(&source, &destination) || emptied(&destination, &source) {
                bail!(
                    "one side is now empty, so syncing would delete everything on the other. \
                     Check both folders are connected, or run with force to go ahead"
                );
            }
            check_folders_are_the_same(&state, &source, &destination)?;
        } else if !two_way && emptied(&source, &destination) {
            bail!(
                "the source is empty, so the backup would delete everything in the destination. \
                 Check the source is connected, or run with force to go ahead"
            );
        }
    }

    respell::respell(
        job,
        &mut source,
        &mut destination,
        &mut state,
        options.dry_run,
    );

    // Files already in place with only a different time are not copied
    // again: always on a job's first run and a changeover to two-way, and
    // on every run when asked.
    let matched_by_content = if first_run || changeover || job.compare_contents {
        compare::reconcile(job, &source, &mut destination, options.dry_run, on_progress)
    } else {
        0
    };

    let plan = if changeover {
        plan::changeover(&source, &destination)
    } else if two_way {
        plan::two_way(&source, &destination, &state, job.propagate_deletes)
    } else {
        plan::one_way(&source, &destination, job.propagate_deletes)
    };

    if let (false, Some(limit)) = (options.force, job.max_delete_percent) {
        check_deletions(&plan, &source, &destination, limit)?;
    }

    let mut report = Report {
        planned: plan.actions.clone(),
        skipped: plan
            .skipped
            .iter()
            .cloned()
            .chain(passed.skipped())
            .collect(),
        used_snapshot,
        matched_by_content,
        ..Default::default()
    };
    if options.dry_run {
        return Ok(report);
    }
    if stop_requested(&job.name) {
        report.stopped = true;
        return Ok(report);
    }
    passed.clean_up();

    // A copy counts for the size of the file it reads, on top of the
    // fixed amount every action counts for.
    let weights = plan
        .actions
        .iter()
        .map(|action| match action {
            plan::Action::Copy { to, path, .. } => {
                let from = match to {
                    plan::Side::Destination => &source,
                    plan::Side::Source => &destination,
                };
                ACTION_COST + from.get(path).map_or(0, |entry| entry.size)
            }
            _ => ACTION_COST,
        })
        .collect();
    let mut tracker = Tracker::new(on_progress, weights)
        .limit_rate(job.bandwidth_limit_kbps.map(|kb| u64::from(kb) * 1000));
    let seen = exec::Seen {
        source: &source,
        destination: &destination,
    };
    let stamp = archive::new_stamp();
    exec::execute_seen(job, &plan, &stamp, seen, &mut report, &mut tracker);

    if !job.uses_snapshot() {
        // A picture left from when the option was on would be out of date
        // by the time it was turned on again.
        snapshot::forget(state_dir, &job.name);
    } else {
        // Look again at just the paths this run touched, then remember the
        // result. After any failure, or a clash of names that differ only by
        // case, the next run walks the destination.
        snapshot::refresh(&mut destination, &job.destination, &plan);
        let trusted = (report.errors.is_empty()
            && !report.stopped
            && !snapshot::has_case_clash(&destination, &plan))
        .then_some(scanned_at);
        if let Err(e) = snapshot::save(&snapshot_file, job, &destination, trusted) {
            log::warn!("could not save the destination snapshot: {e:#}");
            snapshot::forget(state_dir, &job.name);
        }
    }

    if two_way {
        let (source, destination) = if plan.actions.is_empty() {
            (source, destination)
        } else {
            scan_both()?
        };
        let mut next = state.next(&source, &destination);
        next.folders = Some(Folders::of(job));
        next.save(&state_file)?;
    }

    if first_run && report.errors.is_empty() && !report.stopped {
        if let Err(e) = compare::mark_set_up(state_dir, job) {
            log::warn!("could not record the job's first run: {e}");
        }
    }

    if let (true, Some(days)) = (job.archive.enabled, job.archive.retention_days) {
        for root in [&job.source, &job.destination] {
            if let Err(e) = archive::prune(&job.archive_root(root), days) {
                report
                    .errors
                    .push(("archive".to_string(), format!("pruning failed: {e}")));
            }
        }
    }
    Ok(report)
}

/// Stops a two-way run when a side has lost all, or nearly all, of the files
/// the job synced before while the other side still has them. That is what
/// another drive in the same place looks like, and carrying it across as
/// deletions would wipe the good side.
fn check_folders_are_the_same(
    state: &State,
    source: &crate::scan::Tree,
    destination: &crate::scan::Tree,
) -> Result<()> {
    let files = |tree: &crate::scan::Tree| -> HashSet<String> {
        tree.iter()
            .filter(|(_, e)| !e.is_dir)
            .map(|(path, _)| fold_case(path))
            .collect()
    };
    let (on_source, on_destination) = (files(source), files(destination));
    let recorded: Vec<String> = state
        .entries
        .iter()
        .filter(|(_, e)| !e.source.is_dir)
        .map(|(path, _)| fold_case(path))
        .collect();
    for (name, here, there) in [
        ("source", &on_source, &on_destination),
        ("destination", &on_destination, &on_source),
    ] {
        let kept = recorded.iter().filter(|p| here.contains(*p)).count();
        let lost = recorded
            .iter()
            .filter(|p| !here.contains(*p) && there.contains(*p))
            .count();
        let nearly_all = lost >= DELETE_LIMIT_FLOOR && kept * 20 < kept + lost;
        if (kept == 0 && lost > 0) || nearly_all {
            bail!(
                "the {name} has only {kept} of the {} files this job synced before, so syncing \
                 would delete the others from the other side. Check both folders are the ones \
                 you expect, or run with force to go ahead",
                kept + lost
            );
        }
    }
    Ok(())
}

const BOTH_HAVE_FILES: &str = "both folders already have files in them, and a new two-way job \
     has to start with one of them empty so it cannot mistake every difference for a conflict";

/// Checks a two-way job can be set up as it is: unless it has synced these
/// folders before (either way), at least one of them must be empty. A
/// folder that cannot be reached yet is let through, and the job's first
/// run checks again.
pub fn check_two_way_setup(job: &Job, state_dir: &Path) -> Result<()> {
    if job.mode != SyncMode::TwoWay || !compare::is_first_run(state_dir, job) {
        return Ok(());
    }
    if !State::load_for(&State::file(state_dir, &job.name), job)?.is_new() {
        return Ok(());
    }
    let filter = job.filter()?;
    let has_files = |root: &Path| root.is_dir() && scan::has_files(root, &filter).unwrap_or(false);
    if has_files(&job.source) && has_files(&job.destination) {
        bail!("{BOTH_HAVE_FILES}");
    }
    Ok(())
}

/// Fewest file deletions the limit applies to, so tidying a small folder
/// is never stopped.
const DELETE_LIMIT_FLOOR: usize = 10;

/// Stops a run that would delete more of a side's files than the job
/// allows, which more often means a folder went missing than that someone
/// meant to delete most of it.
fn check_deletions(
    plan: &plan::Plan,
    source: &crate::scan::Tree,
    destination: &crate::scan::Tree,
    limit_percent: u8,
) -> Result<()> {
    for (side, tree, name) in [
        (plan::Side::Source, source, "source"),
        (plan::Side::Destination, destination, "destination"),
    ] {
        let deletes = plan
            .actions
            .iter()
            .filter(
                |a| matches!(a, plan::Action::Delete { side: s, is_dir: false, .. } if *s == side),
            )
            .count();
        let files = tree.values().filter(|e| !e.is_dir).count();
        if deletes >= DELETE_LIMIT_FLOOR && deletes * 100 > files * usize::from(limit_percent) {
            bail!(
                "this run would delete {deletes} of the {files} files in the {name} ({}%), \
                 more than the {limit_percent}% this job allows. Check both folders are as \
                 you expect, or run with force to go ahead",
                deletes * 100 / files.max(1)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Instant;

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out: {what}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// One test, because the limit is shared by the whole process.
    #[test]
    fn runs_beyond_the_limit_wait_for_a_free_place() {
        let settings = |max| Settings {
            max_parallel_jobs: max,
            ..Default::default()
        };
        configure(&settings(2));
        let first = Slot::take();
        let _second = Slot::take();

        let third_running = Arc::new(AtomicBool::new(false));
        let fourth_running = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let spawn = |flag: &Arc<AtomicBool>| {
            let (flag, release) = (flag.clone(), release.clone());
            thread::spawn(move || {
                let _slot = Slot::take();
                flag.store(true, Ordering::SeqCst);
                while !release.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
            })
        };
        let third = spawn(&third_running);
        thread::sleep(Duration::from_millis(400));
        assert!(!third_running.load(Ordering::SeqCst), "ran past the limit");

        // A place coming free lets the waiting run start.
        drop(first);
        wait_until("third run starts", || third_running.load(Ordering::SeqCst));

        // So does raising the limit while a run is waiting.
        let fourth = spawn(&fourth_running);
        thread::sleep(Duration::from_millis(400));
        assert!(!fourth_running.load(Ordering::SeqCst), "ran past the limit");
        configure(&settings(3));
        wait_until("fourth run starts", || {
            fourth_running.load(Ordering::SeqCst)
        });

        release.store(true, Ordering::SeqCst);
        third.join().unwrap();
        fourth.join().unwrap();
        configure(&Settings::default());
    }
}
