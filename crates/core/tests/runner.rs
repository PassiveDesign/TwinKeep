//! The background runner's failsafes for real-time jobs, against real folders.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use twinkeep_core::runner::{run_all_with, Backoff, Event};
use twinkeep_core::{ArchivePolicy, Config, CopyMode, Job, SyncMode, Trigger};

/// What the runner reported, in order.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Finished { ok: bool },
    Retrying { failures: u32 },
}

fn realtime_job(root: &Path) -> Job {
    Job {
        name: "live".into(),
        source: root.join("src"),
        destination: root.join("dst"),
        enabled: true,
        mode: SyncMode::OneWay,
        trigger: Trigger::Realtime {
            debounce_ms: 50,
            rescan_secs: None,
        },
        copy: CopyMode::WholeFile,
        propagate_deletes: true,
        archive: ArchivePolicy::default(),
        exclude: vec![],
        verify: false,
        snapshot: Default::default(),
        compare_contents: false,
        max_delete_percent: None,
        bandwidth_limit_kbps: None,
        include: vec![],
    }
}

/// Runs the job in the background while `during` does its work, then stops
/// the runner and returns everything it reported.
fn with_runner(
    job: Job,
    backoff: Backoff,
    during: impl FnOnce(&dyn Fn() -> Vec<Seen>),
) -> Vec<Seen> {
    let state = job.source.parent().unwrap().join("state");
    let config = Config {
        jobs: vec![job],
        ..Default::default()
    };
    let stop = AtomicBool::new(false);
    let seen: Mutex<Vec<Seen>> = Mutex::new(Vec::new());
    let record = |event: Event| {
        let item = match event {
            Event::Started(_) | Event::Progress(..) => return,
            Event::Finished(_, result) => Seen::Finished {
                ok: result.as_ref().is_ok_and(|r| r.errors.is_empty()),
            },
            Event::Retrying { failures, .. } => Seen::Retrying { failures },
        };
        seen.lock().unwrap().push(item);
    };
    thread::scope(|scope| {
        scope.spawn(|| run_all_with(&config, &state, &stop, &record, backoff).unwrap());
        during(&|| seen.lock().unwrap().clone());
        stop.store(true, Ordering::Relaxed);
    });
    seen.into_inner().unwrap()
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_failing_realtime_job_backs_off_instead_of_looping() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let job = realtime_job(&root);
    fs::create_dir_all(job.source.join("sub")).unwrap();
    fs::create_dir(&job.destination).unwrap();
    fs::write(job.source.join("sub/a.txt"), "a").unwrap();
    // A file sits where the destination needs a folder, so the copy fails.
    fs::write(job.destination.join("sub"), "in the way").unwrap();

    let backoff = Backoff {
        first: Duration::from_secs(1),
        max: Duration::from_secs(1),
    };
    let source = job.source.clone();
    let destination = job.destination.clone();
    let seen = with_runner(job, backoff, |seen| {
        // Keep changing the source for a while. Each change would trigger a
        // run 50 ms later, and each run fails.
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(2500) {
            n += 1;
            fs::write(source.join("busy.txt"), format!("change {n}")).unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        let failed_runs = seen()
            .iter()
            .filter(|s| **s == Seen::Finished { ok: false })
            .count();
        // One run at the start, then one retry a second: 3 by now, give or
        // take one for timing. Without the back-off it would be over 15.
        assert!(
            (2..=4).contains(&failed_runs),
            "{failed_runs} failed runs: {:?}",
            seen()
        );

        // Clear the fault. The next retry succeeds without any new change.
        fs::remove_file(destination.join("sub")).unwrap();
        wait_for("a clean run", Duration::from_secs(10), || {
            seen().last() == Some(&Seen::Finished { ok: true })
        });
    });

    assert_eq!(
        fs::read_to_string(destination.join("sub/a.txt")).unwrap(),
        "a"
    );
    assert!(destination.join("busy.txt").exists());
    // Failures were counted up one at a time while it was failing.
    let counts: Vec<u32> = seen
        .iter()
        .filter_map(|s| match s {
            Seen::Retrying { failures } => Some(*failures),
            _ => None,
        })
        .collect();
    assert_eq!(counts, (1..=counts.len() as u32).collect::<Vec<_>>());
    assert!(counts.len() >= 2, "{seen:?}");
}

#[test]
fn a_realtime_job_recovers_when_its_source_appears_later() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let job = realtime_job(&root);
    fs::create_dir(&job.destination).unwrap();
    // The source folder does not exist yet, as with a drive not plugged in.

    let backoff = Backoff {
        first: Duration::from_millis(300),
        max: Duration::from_millis(300),
    };
    let source = job.source.clone();
    let destination = job.destination.clone();
    let seen = with_runner(job, backoff, |seen| {
        wait_for("the first failure", Duration::from_secs(10), || {
            seen().contains(&Seen::Retrying { failures: 1 })
        });
        fs::create_dir(&source).unwrap();
        fs::write(source.join("late.txt"), "here now").unwrap();
        wait_for("the copy", Duration::from_secs(10), || {
            destination.join("late.txt").exists()
        });
    });
    assert_eq!(seen[0], Seen::Finished { ok: false });
    assert!(seen.contains(&Seen::Finished { ok: true }));
}

/// H5. A watch follows the folder, not the path.
#[cfg(unix)]
#[test]
fn a_replaced_source_folder_is_watched_again() {
    for renamed_away in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let job = realtime_job(&root);
        fs::create_dir(&job.source).unwrap();
        fs::create_dir(&job.destination).unwrap();
        fs::write(job.source.join("one.txt"), "1").unwrap();

        let backoff = Backoff {
            first: Duration::from_millis(300),
            max: Duration::from_millis(300),
        };
        let (source, destination) = (job.source.clone(), job.destination.clone());
        with_runner(job, backoff, |_| {
            let arrives = |name: &str| {
                wait_for(name, Duration::from_secs(10), || {
                    destination.join(name).exists()
                })
            };
            arrives("one.txt");
            if renamed_away {
                fs::rename(&source, root.join("src-old")).unwrap();
            } else {
                fs::remove_dir_all(&source).unwrap();
            }
            fs::create_dir(&source).unwrap();
            fs::write(source.join("three.txt"), "3").unwrap();
            arrives("three.txt");
            // Let any run already due finish, so only a live watch can
            // bring the next file across.
            thread::sleep(Duration::from_secs(2));
            fs::write(source.join("four.txt"), "4").unwrap();
            arrives("four.txt");
        });
    }
}

/// A two-way job watches both folders, so it hears about its own copies.
/// Those must not set off another run.
#[test]
fn a_two_way_job_is_not_set_off_by_its_own_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut job = realtime_job(&root);
    job.mode = SyncMode::TwoWay;
    fs::create_dir(&job.source).unwrap();
    fs::create_dir(&job.destination).unwrap();
    let (source, destination) = (job.source.clone(), job.destination.clone());
    let seen = with_runner(job, Backoff::default(), |seen| {
        wait_for("the first run", Duration::from_secs(10), || {
            !seen().is_empty()
        });
        fs::create_dir(source.join("sub")).unwrap();
        fs::write(source.join("sub/a.txt"), "a").unwrap();
        wait_for("the copy", Duration::from_secs(10), || {
            destination.join("sub/a.txt").exists()
        });
        // Well past the debounce: a run set off by the copy would be done.
        thread::sleep(Duration::from_millis(1500));
    });
    let runs = seen
        .iter()
        .filter(|s| matches!(s, Seen::Finished { .. }))
        .count();
    assert_eq!(runs, 2, "the start, then the change: {seen:?}");
}
