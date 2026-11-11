//! One run of a job from start to finish.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{bail, Context, Result};

use crate::archive;
use crate::exec;
use crate::job::{Job, SyncMode};
use crate::plan;
use crate::scan::scan;
use crate::state::State;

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

#[derive(Clone, Copy, Debug, Default)]
pub struct RunOptions {
    /// Plan only. Nothing is changed.
    pub dry_run: bool,
    /// Run even when a side looks unexpectedly empty.
    pub force: bool,
}

/// Runs `job` once. `state_dir` holds what two-way jobs remember between runs.
///
/// An `Err` means the run could not start or finish as a whole. Individual
/// files that failed are listed in `Report::errors`.
///
/// Two runs of the same job never overlap within one process: the second
/// waits for the first. So a manual run and a triggered run cannot collide.
pub fn run_job(job: &Job, state_dir: &Path, options: RunOptions) -> Result<Report> {
    job.validate()?;
    let lock = job_lock(&job.name);
    let _running = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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

    let excludes = job.exclude_set()?;
    let scan_both = || -> Result<_> {
        let source = scan(&job.source, &excludes)?;
        let destination = if job.destination.is_dir() {
            scan(&job.destination, &excludes)?
        } else {
            Default::default()
        };
        Ok((source, destination))
    };
    let (source, destination) = scan_both()?;

    let two_way = job.mode == SyncMode::TwoWay;
    let state_file = State::file(state_dir, &job.name);
    let state = if two_way {
        State::load(&state_file)?
    } else {
        State::default()
    };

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
        } else if !two_way && emptied(&source, &destination) {
            bail!(
                "the source is empty, so the backup would delete everything in the destination. \
                 Check the source is connected, or run with force to go ahead"
            );
        }
    }

    let plan = if two_way {
        plan::two_way(&source, &destination, &state, job.propagate_deletes)
    } else {
        plan::one_way(&source, &destination, job.propagate_deletes)
    };

    let mut report = Report {
        planned: plan.actions.clone(),
        skipped: plan.skipped.clone(),
        ..Default::default()
    };
    if options.dry_run {
        return Ok(report);
    }

    exec::execute(job, &plan, &archive::new_stamp(), &mut report);

    if two_way {
        let (source, destination) = if plan.actions.is_empty() {
            (source, destination)
        } else {
            scan_both()?
        };
        state.next(&source, &destination).save(&state_file)?;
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
