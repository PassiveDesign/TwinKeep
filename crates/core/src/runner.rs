//! Keeps jobs running: in real time as files change, at an interval, or on
//! a cron schedule. Each job gets its own thread, so a job never overlaps
//! with itself and a slow job does not hold up the others.

use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::Local;
use notify::{EventKind, RecursiveMode, Watcher};

use crate::config::Config;
use crate::engine::{run_job, Report, RunOptions};
use crate::job::{Job, SyncMode, Trigger};
use crate::scan::is_internal;

const TICK: Duration = Duration::from_millis(200);

/// What the runner reports as it works.
pub enum Event<'a> {
    /// A run of the job is starting.
    Started(&'a Job),
    /// A run finished, or the job's trigger could not be set up.
    Finished(&'a Job, &'a Result<Report>),
}

pub type OnEvent<'a> = &'a (dyn Fn(Event) + Sync);

/// Runs every enabled job that has a trigger until `stop` is set.
pub fn run_all(
    config: &Config,
    state_dir: &Path,
    stop: &AtomicBool,
    on_event: OnEvent,
) -> Result<()> {
    let jobs: Vec<&Job> = config
        .jobs
        .iter()
        .filter(|j| j.enabled && j.trigger != Trigger::Manual)
        .collect();
    if jobs.is_empty() {
        bail!("no enabled jobs have a real-time or scheduled trigger");
    }
    thread::scope(|scope| {
        for job in jobs {
            scope.spawn(move || {
                let run = || {
                    on_event(Event::Started(job));
                    let result = run_job(job, state_dir, RunOptions::default());
                    on_event(Event::Finished(job, &result));
                };
                let result = match &job.trigger {
                    Trigger::Manual => Ok(()),
                    Trigger::Interval { every_secs } => {
                        interval(Duration::from_secs(*every_secs), stop, &run);
                        Ok(())
                    }
                    Trigger::Cron { expression } => cron(expression, stop, &run),
                    Trigger::Realtime {
                        debounce_ms,
                        rescan_secs,
                    } => realtime(
                        job,
                        Duration::from_millis(*debounce_ms),
                        rescan_secs.map(Duration::from_secs),
                        stop,
                        &run,
                    ),
                };
                if let Err(e) = result {
                    on_event(Event::Finished(job, &Err(e)));
                }
            });
        }
    });
    Ok(())
}

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed)
}

fn interval(every: Duration, stop: &AtomicBool, run: &dyn Fn()) {
    while !stopped(stop) {
        run();
        let next = Instant::now() + every;
        while Instant::now() < next && !stopped(stop) {
            thread::sleep(TICK);
        }
    }
}

fn cron(expression: &str, stop: &AtomicBool, run: &dyn Fn()) -> Result<()> {
    let schedule = cron::Schedule::from_str(expression)
        .with_context(|| format!("bad cron expression \"{expression}\""))?;
    while !stopped(stop) {
        let Some(next) = schedule.upcoming(Local).next() else {
            return Ok(()); // The schedule has no more times.
        };
        while Local::now() < next {
            if stopped(stop) {
                return Ok(());
            }
            thread::sleep(TICK);
        }
        run();
    }
    Ok(())
}

fn realtime(
    job: &Job,
    debounce: Duration,
    rescan: Option<Duration>,
    stop: &AtomicBool,
    run: &dyn Fn(),
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = tx.send(event);
    })?;
    watcher
        .watch(&job.source, RecursiveMode::Recursive)
        .with_context(|| format!("watching {}", job.source.display()))?;
    if job.mode == SyncMode::TwoWay {
        // Shares often cannot be watched. The rescan covers for that.
        if let Err(e) = watcher.watch(&job.destination, RecursiveMode::Recursive) {
            log::warn!(
                "[{}] cannot watch {} ({e}); relying on rescan_secs for changes there",
                job.name,
                job.destination.display()
            );
        }
    }

    // Longest a steady stream of changes can put a run off.
    let max_wait = (debounce * 10).max(Duration::from_secs(30));
    // When the first and the latest change since the last run arrived.
    let mut pending: Option<(Instant, Instant)> = None;
    run();
    let mut last_run = Instant::now();

    while !stopped(stop) {
        let changed = match rx.recv_timeout(TICK) {
            Ok(Ok(event)) => is_relevant(job, &event),
            Ok(Err(e)) => {
                // Usually an overflow: changes were missed, so run to catch up.
                log::warn!("[{}] watcher: {e}", job.name);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => bail!("file watcher stopped"),
        };
        let now = Instant::now();
        if changed {
            pending = Some((pending.map_or(now, |(first, _)| first), now));
        }
        let due = pending
            .is_some_and(|(first, latest)| now - latest >= debounce || now - first >= max_wait)
            || rescan.is_some_and(|every| now - last_run >= every);
        if due {
            pending = None;
            run();
            last_run = Instant::now();
        }
    }
    Ok(())
}

/// Whether a watcher event is a change to synced content.
fn is_relevant(job: &Job, event: &notify::Event) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    event.paths.is_empty()
        || event.paths.iter().any(|path| {
            let rel = path
                .strip_prefix(&job.source)
                .or_else(|_| path.strip_prefix(&job.destination));
            // A path under neither root is unexpected, so err towards running.
            !rel.is_ok_and(is_internal)
        })
}
