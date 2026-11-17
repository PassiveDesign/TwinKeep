//! How far along a run is, for showing to a person while it goes.
//!
//! The percentage is rough by design. It is worked out from the size of the
//! files to copy, plus a small fixed amount for every action so that a run
//! of many tiny files or deletions still moves. Time spent reading the
//! folders beforehand, or checking copies afterwards, is not counted.

use std::time::{Duration, Instant};

use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// Reading the folders to work out what has changed.
    Scanning,
    /// Comparing the contents of files that only differ by time.
    Comparing,
    /// Carrying out the changes.
    Syncing,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    /// 0 to 100. Stays at 0 while scanning.
    pub percent: u8,
    /// The path being worked on, relative to the job's folders.
    pub current: Option<String>,
    /// Actions finished, and how many the run has in all.
    pub done: u64,
    pub total: u64,
}

impl Progress {
    pub fn scanning() -> Progress {
        Progress {
            phase: Phase::Scanning,
            percent: 0,
            current: None,
            done: 0,
            total: 0,
        }
    }
}

/// What each action counts for on top of any bytes it copies.
pub const ACTION_COST: u64 = 64 * 1024;

/// Least time between two reports, so a run of thousands of small files
/// does not flood whoever is listening.
const REPORT_EVERY: Duration = Duration::from_millis(100);

/// Follows a run through its actions and reports as it goes.
pub struct Tracker<'a> {
    sink: &'a dyn Fn(&Progress),
    /// What each action counts for, in plan order.
    weights: Vec<u64>,
    total: u64,
    /// Weight of the actions finished so far.
    finished: u64,
    actions_done: u64,
    /// The action under way: its weight, how much of that is done, its path.
    weight: u64,
    within: u64,
    current: Option<String>,
    last_report: Option<Instant>,
    /// Bandwidth limit: most bytes per second, when and since the run's
    /// first copy began, and bytes copied since.
    rate_limit: Option<u64>,
    paced_from: Option<Instant>,
    paced_bytes: u64,
}

impl<'a> Tracker<'a> {
    pub fn new(sink: &'a dyn Fn(&Progress), weights: Vec<u64>) -> Tracker<'a> {
        Tracker {
            sink,
            total: weights.iter().sum(),
            weights,
            finished: 0,
            actions_done: 0,
            weight: 0,
            within: 0,
            current: None,
            last_report: None,
            rate_limit: None,
            paced_from: None,
            paced_bytes: 0,
        }
    }

    /// Holds copying to at most `bytes_per_sec` on average, by pausing
    /// whenever the run gets ahead of that rate.
    pub fn limit_rate(mut self, bytes_per_sec: Option<u64>) -> Self {
        self.rate_limit = bytes_per_sec.filter(|&limit| limit > 0);
        self
    }

    /// A tracker that reports to nobody.
    pub fn none() -> Tracker<'static> {
        Tracker::new(&|_| {}, Vec::new())
    }

    /// The action at `index` in the plan is starting on `path`.
    pub fn begin(&mut self, index: usize, path: &str) {
        self.weight = self.weights.get(index).copied().unwrap_or(0);
        self.within = 0;
        self.current = Some(path.to_string());
        self.report(false);
    }

    /// `bytes` more of the current file have been copied.
    pub fn bytes(&mut self, bytes: u64) {
        self.within = (self.within + bytes).min(self.weight);
        self.report(false);
        self.pace(bytes);
    }

    fn pace(&mut self, bytes: u64) {
        let Some(limit) = self.rate_limit else {
            return;
        };
        let from = *self.paced_from.get_or_insert_with(Instant::now);
        self.paced_bytes += bytes;
        let due = Duration::from_secs_f64(self.paced_bytes as f64 / limit as f64);
        if let Some(wait) = due.checked_sub(from.elapsed()) {
            std::thread::sleep(wait);
        }
    }

    /// The current action is over, whether or not it worked.
    pub fn end(&mut self) {
        self.finished += self.weight;
        self.actions_done += 1;
        self.weight = 0;
        self.within = 0;
    }

    /// Every action is over.
    pub fn finish(&mut self) {
        self.current = None;
        self.report(true);
    }

    fn report(&mut self, force: bool) {
        let now = Instant::now();
        let too_soon = self
            .last_report
            .is_some_and(|last| now.duration_since(last) < REPORT_EVERY);
        if too_soon && !force {
            return;
        }
        self.last_report = Some(now);
        let percent = if self.total == 0 {
            100
        } else {
            ((self.finished + self.within) as u128 * 100 / self.total as u128).min(100) as u8
        };
        (self.sink)(&Progress {
            phase: Phase::Syncing,
            percent,
            current: self.current.clone(),
            done: self.actions_done,
            total: self.weights.len() as u64,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn percentage_follows_bytes_and_actions() {
        let seen = RefCell::new(Vec::new());
        let sink = |p: &Progress| seen.borrow_mut().push(p.clone());
        // A 300 KiB copy, then a deletion: 364 + 64 KiB in all.
        let big = 300 * 1024 + ACTION_COST;
        let mut tracker = Tracker::new(&sink, vec![big, ACTION_COST]);
        let latest = |tracker: &mut Tracker| {
            tracker.last_report = None; // as if time had passed
            tracker.report(false);
            seen.borrow().last().unwrap().clone()
        };

        tracker.begin(0, "big.bin");
        let p = latest(&mut tracker);
        assert_eq!((p.percent, p.done, p.total), (0, 0, 2));
        assert_eq!(p.current.as_deref(), Some("big.bin"));

        tracker.bytes(182 * 1024);
        assert_eq!(latest(&mut tracker).percent, 42);
        // More bytes than expected never push past the file's share.
        tracker.bytes(10_000_000);
        assert_eq!(latest(&mut tracker).percent, 85);
        tracker.end();

        tracker.begin(1, "old.txt");
        let p = latest(&mut tracker);
        assert_eq!((p.percent, p.done), (85, 1));
        tracker.end();
        tracker.finish();
        let p = seen.borrow().last().unwrap().clone();
        assert_eq!((p.percent, p.done, p.current), (100, 2, None));
    }

    #[test]
    fn a_rate_limit_slows_copying_down() {
        let sink = |_: &Progress| {};
        let mut tracker =
            Tracker::new(&sink, vec![ACTION_COST + 300_000]).limit_rate(Some(1_000_000));
        let start = Instant::now();
        tracker.begin(0, "f");
        for _ in 0..3 {
            tracker.bytes(100_000);
        }
        // 300 KB at 1 MB/s takes about 0.3 s.
        assert!(
            start.elapsed() >= Duration::from_millis(280),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn reports_are_spaced_out() {
        let seen = RefCell::new(0);
        let sink = |_: &Progress| *seen.borrow_mut() += 1;
        let mut tracker = Tracker::new(&sink, vec![ACTION_COST; 10_000]);
        for index in 0..10_000 {
            tracker.begin(index, "f");
            tracker.end();
        }
        tracker.finish();
        assert!(*seen.borrow() < 200, "{} reports", seen.borrow());
        assert!(*seen.borrow() >= 2);
    }
}
