//! Keeps jobs running: in real time as files change, at an interval, or on
//! a cron schedule. Each job gets its own thread, so a job never overlaps
//! with itself and a slow job does not hold up the others.
//!
//! # Failsafes for real-time jobs
//!
//! A real-time job runs whenever something changes, and a run that goes
//! wrong can itself change things: a half-written file, or a copy the
//! destination will not keep. Left alone that is a loop. So:
//!
//! - **Back off after a failed run.** The job waits before it runs again:
//!   30 seconds, then double each time, up to 15 minutes. Changes seen
//!   while waiting are not lost; they are picked up by the retry. One clean
//!   run resets the wait.
//! - **Catch copies that do not stick.** If a run copies a file that the
//!   run before also copied, and the file has not changed in between, the
//!   copy is not taking. That is reported as an error, which backs the job
//!   off like any other failure.
//! - **Recover the watcher.** If the folder cannot be watched (say the
//!   source is not connected yet), setting it up is retried on the same
//!   schedule instead of the job stopping for good. The watch is also renewed
//!   when a watched folder is replaced.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::Local;
use notify::event::ModifyKind;
use notify::{EventKind, RecursiveMode, Watcher};

use crate::config::Config;
use crate::engine::{run_job_with, Report, RunOptions};
use crate::exec::Transfer;
use crate::job::{Job, SyncMode, Trigger};
use crate::plan::{Action, Side};
use crate::progress::Progress;
use crate::scan::is_internal;

const TICK: Duration = Duration::from_millis(200);

/// How long after a run the file watcher's reports of the run's own
/// changes are still expected to arrive.
const ECHO_WINDOW: Duration = Duration::from_secs(3);

/// Most stuck files named in one run's errors.
const STUCK_NAMED: usize = 10;

/// What the runner reports as it works.
pub enum Event<'a> {
    /// A run of the job is starting.
    Started(&'a Job),
    /// How far along the run under way is.
    Progress(&'a Job, &'a Progress),
    /// A run finished, or the job's trigger could not be set up.
    Finished(&'a Job, &'a Result<Report>),
    /// A real-time job failed and is waiting before it tries again.
    Retrying {
        job: &'a Job,
        /// Failed runs in a row so far.
        failures: u32,
        /// How long until the next try.
        after: Duration,
    },
}

pub type OnEvent<'a> = &'a (dyn Fn(Event) + Sync);

/// How long a failing real-time job waits before trying again.
#[derive(Clone, Copy, Debug)]
pub struct Backoff {
    /// Wait after the first failure. Doubles with each failure after.
    pub first: Duration,
    /// The longest wait.
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff {
            first: Duration::from_secs(30),
            max: Duration::from_secs(15 * 60),
        }
    }
}

impl Backoff {
    /// The wait after `failures` failed runs in a row.
    pub fn delay(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(20);
        self.first.saturating_mul(1 << doublings).min(self.max)
    }
}

/// Runs every enabled job that has a trigger until `stop` is set.
pub fn run_all(
    config: &Config,
    state_dir: &Path,
    stop: &AtomicBool,
    on_event: OnEvent,
) -> Result<()> {
    run_all_with(config, state_dir, stop, on_event, Backoff::default())
}

/// `run_all` with a chosen retry schedule.
pub fn run_all_with(
    config: &Config,
    state_dir: &Path,
    stop: &AtomicBool,
    on_event: OnEvent,
    backoff: Backoff,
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
            scope.spawn(move || run_job_trigger(job, state_dir, stop, on_event, backoff));
        }
    });
    Ok(())
}

/// Keeps one job running on its trigger until `stop` is set. A job with a
/// manual trigger returns at once. Front ends that start and stop jobs one
/// at a time call this on a thread of its own per job.
pub fn run_job_trigger(
    job: &Job,
    state_dir: &Path,
    stop: &AtomicBool,
    on_event: OnEvent,
    backoff: Backoff,
) {
    // Runs the job once. `before` is what the run before copied.
    let run = |before: &[Transfer]| -> Outcome {
        on_event(Event::Started(job));
        let mut result = run_job_with(job, state_dir, RunOptions::default(), &|progress| {
            on_event(Event::Progress(job, progress))
        });
        if let Ok(report) = &mut result {
            flag_stuck(report, before);
        }
        on_event(Event::Finished(job, &result));
        match result {
            Ok(report) => Outcome {
                failed: !report.errors.is_empty(),
                touched: touched(job, &report),
                copied: report.transfers,
            },
            Err(_) => Outcome {
                failed: true,
                touched: HashSet::new(),
                copied: Vec::new(),
            },
        }
    };
    match &job.trigger {
        Trigger::Manual => {}
        Trigger::Interval { every_secs } => interval(Duration::from_secs(*every_secs), stop, &run),
        Trigger::Cron { expression } => {
            if let Err(e) = cron(expression, stop, &run) {
                on_event(Event::Finished(job, &Err(e)));
            }
        }
        Trigger::Realtime {
            debounce_ms,
            rescan_secs,
        } => {
            let mut health = Health {
                job,
                backoff,
                on_event,
                failures: 0,
            };
            // `realtime` only returns an error when the watcher cannot be
            // set up or dies. Wait, then set it up again.
            while let Err(e) = realtime(
                job,
                Duration::from_millis(*debounce_ms),
                rescan_secs.map(Duration::from_secs),
                stop,
                &run,
                &mut health,
            ) {
                on_event(Event::Finished(job, &Err(e)));
                let retry_at = Instant::now() + health.failed();
                while Instant::now() < retry_at && !stopped(stop) {
                    thread::sleep(TICK);
                }
                if stopped(stop) {
                    break;
                }
            }
        }
    }
}

/// What one run of a job did, as the trigger loops need it.
struct Outcome {
    failed: bool,
    /// Every file copied, for spotting copies that do not stick.
    copied: Vec<Transfer>,
    /// The paths the run wrote to or deleted, and the folders above them.
    touched: HashSet<PathBuf>,
}

/// The paths a run changed, as the file watcher reports them.
fn touched(job: &Job, report: &Report) -> HashSet<PathBuf> {
    let mut paths = HashSet::new();
    for action in &report.planned {
        let (side, path) = match action {
            Action::CreateDir { side, path } | Action::Delete { side, path, .. } => (*side, path),
            Action::Copy { to, path, .. } => (*to, path),
        };
        let root = match side {
            Side::Source => &job.source,
            Side::Destination => &job.destination,
        };
        let mut path = root.join(path);
        while path != *root && paths.insert(path.clone()) {
            if !path.pop() {
                break;
            }
        }
    }
    paths
}

/// A file copied in two runs in a row, unchanged in between, means the first
/// copy did not take. Report those as errors so they are seen and so the
/// job backs off instead of copying the same file forever.
fn flag_stuck(report: &mut Report, before: &[Transfer]) {
    let stuck: Vec<&Transfer> = report
        .transfers
        .iter()
        .filter(|now| before.contains(now))
        .collect();
    let more = stuck.len().saturating_sub(STUCK_NAMED);
    let mut errors: Vec<(String, String)> = stuck
        .iter()
        .take(STUCK_NAMED)
        .map(|t| {
            (
                t.path.clone(),
                "was copied again although it has not changed since the last run. \
                 If this keeps happening, the other folder is not keeping the file's size or time"
                    .to_string(),
            )
        })
        .collect();
    if more > 0 {
        errors.push((
            format!("{more} more file(s)"),
            "were also copied again without having changed".to_string(),
        ));
    }
    report.errors.extend(errors);
}

/// Tracks a real-time job's run of failures and announces each wait.
struct Health<'a> {
    job: &'a Job,
    backoff: Backoff,
    on_event: OnEvent<'a>,
    failures: u32,
}

impl Health<'_> {
    /// Counts a failure and returns how long to wait before trying again.
    fn failed(&mut self) -> Duration {
        self.failures += 1;
        let after = self.backoff.delay(self.failures);
        (self.on_event)(Event::Retrying {
            job: self.job,
            failures: self.failures,
            after,
        });
        after
    }
}

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed)
}

type Run<'a> = &'a dyn Fn(&[Transfer]) -> Outcome;

fn interval(every: Duration, stop: &AtomicBool, run: Run) {
    while !stopped(stop) {
        run(&[]);
        let next = Instant::now() + every;
        while Instant::now() < next && !stopped(stop) {
            thread::sleep(TICK);
        }
    }
}

/// Runs the job at each time on its schedule.
fn cron(expression: &str, stop: &AtomicBool, run: Run) -> Result<()> {
    let schedule = cron::Schedule::from_str(expression)
        .with_context(|| format!("bad cron expression \"{expression}\""))?;
    while !stopped(stop) {
        let Some(next) = schedule.upcoming(Local).next() else {
            return Ok(()); // The schedule has no more times.
        };
        // The clock is checked each tick, so a run that came due while the
        // computer slept starts as soon as it wakes.
        while Local::now() < next {
            if stopped(stop) {
                return Ok(());
            }
            thread::sleep(TICK);
        }
        run(&[]);
    }
    Ok(())
}

/// How often a real-time job checks that the folders it watches are still
/// the ones at those paths.
const ROOT_CHECK: Duration = Duration::from_secs(1);

/// Least time between two renewals of the watch, in case a file system
/// gives a folder a new identity every time it is asked.
const REWATCH_EVERY: Duration = Duration::from_secs(30);

/// Tells one folder from another later put at the same path.
#[cfg(unix)]
type RootId = (u64, u64, Option<std::time::SystemTime>);
#[cfg(not(unix))]
type RootId = Option<std::time::SystemTime>;

fn root_id(root: &Path) -> Option<RootId> {
    let meta = std::fs::metadata(root).ok().filter(|m| m.is_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino(), meta.created().ok()))
    }
    #[cfg(not(unix))]
    {
        Some(meta.created().ok())
    }
}

/// A watch on a job's folders, and which folders they were.
struct Watch {
    events: mpsc::Receiver<notify::Result<notify::Event>>,
    _watcher: notify::RecommendedWatcher,
    roots: Vec<(PathBuf, Option<RootId>)>,
}

impl Watch {
    fn start(job: &Job) -> Result<Watch> {
        let mut roots = vec![job.source.clone()];
        if job.mode == SyncMode::TwoWay {
            roots.push(job.destination.clone());
        }
        // Noted before watching, so a swap in between is seen as one.
        let roots = roots
            .into_iter()
            .map(|root| {
                let id = root_id(&root);
                (root, id)
            })
            .collect();
        let (tx, events) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        })?;
        watcher
            .watch(&job.source, RecursiveMode::Recursive)
            .with_context(|| format!("cannot watch {} for changes", job.source.display()))?;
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
        Ok(Watch {
            events,
            _watcher: watcher,
            roots,
        })
    }

    /// Whether the event says a watched folder itself was moved or removed.
    fn lost_root(&self, event: &notify::Event) -> bool {
        matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        ) && event
            .paths
            .iter()
            .any(|path| self.roots.iter().any(|(root, _)| root == path))
    }

    /// Whether a different folder, or none, is now at a watched path.
    fn replaced(&self) -> bool {
        self.roots.iter().any(|(root, id)| root_id(root) != *id)
    }
}

fn realtime(
    job: &Job,
    debounce: Duration,
    rescan: Option<Duration>,
    stop: &AtomicBool,
    run: Run,
    health: &mut Health,
) -> Result<()> {
    let mut watch = Watch::start(job)?;

    // Longest a steady stream of changes can put a run off.
    let max_wait = (debounce * 10).max(Duration::from_secs(30));
    // When the first and the latest change since the last run arrived.
    let mut pending: Option<(Instant, Instant)> = None;
    // After a failed run: no run of any kind before this time, then a retry.
    let mut hold: Option<Instant> = None;
    let mut copied_last: Vec<Transfer> = Vec::new();
    let mut last_run;
    // What the last run changed. The watcher reports those changes too, and
    // they are not a reason to run again.
    let mut echo: (HashSet<PathBuf>, Instant) = (HashSet::new(), Instant::now());

    let mut run_once = |hold: &mut Option<Instant>,
                        health: &mut Health,
                        echo: &mut (HashSet<PathBuf>, Instant)| {
        let outcome = run(&copied_last);
        copied_last = outcome.copied;
        *echo = (outcome.touched, Instant::now() + ECHO_WINDOW);
        *hold = if outcome.failed {
            Some(Instant::now() + health.failed())
        } else {
            health.failures = 0;
            None
        };
        Instant::now()
    };
    last_run = run_once(&mut hold, health, &mut echo);

    let mut lost = false;
    let mut next_check = Instant::now() + ROOT_CHECK;
    let mut may_rewatch = Instant::now();

    while !stopped(stop) {
        let changed = match watch.events.recv_timeout(TICK) {
            Ok(Ok(event)) => {
                if watch.lost_root(&event) {
                    lost = true;
                    next_check = Instant::now();
                }
                is_relevant(job, &event) && !is_echo(job, &event, &echo)
            }
            Ok(Err(e)) => {
                // Usually an overflow: changes were missed, so run to catch up.
                log::warn!("[{}] watcher: {e}", job.name);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => bail!("the file watcher stopped"),
        };
        let now = Instant::now();
        if changed {
            pending = Some((pending.map_or(now, |(first, _)| first), now));
        }
        // A watch follows the folder, not the path. If another folder is now
        // at the path, watch that one and run to catch up.
        if now >= next_check {
            next_check = now + ROOT_CHECK;
            lost = lost || watch.replaced();
            if lost && now >= may_rewatch && job.source.is_dir() {
                log::info!(
                    "[{}] a watched folder was replaced; watching it again",
                    job.name
                );
                watch = Watch::start(job)?;
                lost = false;
                may_rewatch = now + REWATCH_EVERY;
                pending = Some((now, now));
            }
        }
        let due = match hold {
            // Backing off: nothing runs until the wait is over, then retry.
            Some(until) => now >= until,
            None => {
                pending.is_some_and(|(first, latest)| {
                    now - latest >= debounce || now - first >= max_wait
                }) || rescan.is_some_and(|every| now - last_run >= every)
            }
        };
        if due {
            pending = None;
            last_run = run_once(&mut hold, health, &mut echo);
        }
    }
    Ok(())
}

/// Whether an event only reports what the last run changed itself.
/// The run's own temporary files and archive count as its changes too.
fn is_echo(job: &Job, event: &notify::Event, echo: &(HashSet<PathBuf>, Instant)) -> bool {
    let (paths, until) = echo;
    Instant::now() < *until
        && !event.paths.is_empty()
        && event
            .paths
            .iter()
            .all(|path| paths.contains(path) || is_internal_path(job, path))
}

/// Whether `path`, under one of the job's folders, belongs to TwinKeep.
fn is_internal_path(job: &Job, path: &Path) -> bool {
    path.strip_prefix(&job.source)
        .or_else(|_| path.strip_prefix(&job.destination))
        .is_ok_and(is_internal)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Side;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let backoff = Backoff::default();
        let secs: Vec<u64> = (1..=8).map(|n| backoff.delay(n).as_secs()).collect();
        assert_eq!(secs, [30, 60, 120, 240, 480, 900, 900, 900]);
        assert_eq!(backoff.delay(u32::MAX).as_secs(), 900);
    }

    #[test]
    fn a_file_copied_twice_unchanged_is_flagged() {
        let copy = |path: &str, mtime_ms| Transfer {
            path: path.into(),
            to: Side::Destination,
            size: 5,
            mtime_ms,
        };
        let before = vec![copy("same.txt", 1000), copy("edited.txt", 1000)];
        let mut report = Report {
            transfers: vec![
                copy("same.txt", 1000),
                copy("edited.txt", 2000),
                copy("new.txt", 1000),
            ],
            ..Default::default()
        };
        flag_stuck(&mut report, &before);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].0, "same.txt");
    }
}
