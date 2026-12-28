//! The job definition: what to sync, in which direction, when, and how.

use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, TimeDelta};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Job {
    /// Unique name. Also names the job's state file.
    pub name: String,
    pub source: PathBuf,
    /// A local folder or a network share path (a mounted share or a UNC path
    /// such as `\\nas\backups\docs`).
    pub destination: PathBuf,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: SyncMode,
    #[serde(default)]
    pub trigger: Trigger,
    #[serde(default)]
    pub copy: CopyMode,
    /// When a file is deleted on one side, delete it on the other. When off,
    /// a one-way job leaves extra destination files alone and a two-way job
    /// restores the deleted file from the other side.
    #[serde(default = "yes")]
    pub propagate_deletes: bool,
    #[serde(default)]
    pub archive: ArchivePolicy,
    /// After each copy, read the copy back and compare its checksum with the
    /// source. A copy that does not match is reported and never kept.
    #[serde(default)]
    pub verify: bool,
    /// One-way jobs only: remember what is in the destination between runs
    /// instead of walking it every time. See the `snapshot` module.
    #[serde(default)]
    pub snapshot: SnapshotPolicy,
    /// When a file has the same size on both sides but a different time,
    /// compare the contents before copying it, and only fix the time when
    /// they match. A job's first run always does this, so files already in
    /// place are not copied again. See the `compare` module.
    #[serde(default)]
    pub compare_contents: bool,
    /// Stop instead of deleting more than this share of the files on a side
    /// in one run, unless the run is forced. Off when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delete_percent: Option<u8>,
    /// Most kilobytes per second the job copies, across all its files. No
    /// limit when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_limit_kbps: Option<u32>,
    /// Glob patterns for the files to sync. When set, only matching files
    /// are synced, along with the folders that hold them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Glob patterns, matched against the path relative to the job root,
    /// for files and folders to leave out (for example `*.tmp`, `node_modules`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

fn globs(patterns: &[String], what: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder
            .add(Glob::new(pattern).with_context(|| format!("bad {what} pattern \"{pattern}\""))?);
    }
    Ok(builder.build()?)
}

/// `path` as the system would resolve it: symlinks followed and `..`
/// taken out. The part that does not exist yet is tidied as written.
pub fn resolved(path: &Path) -> PathBuf {
    let mut base = path.to_path_buf();
    let mut rest = Vec::new();
    let real = loop {
        if let Ok(real) = std::fs::canonicalize(&base) {
            break real;
        }
        match (base.file_name(), base.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_os_string());
                base = parent.to_path_buf();
            }
            _ => break PathBuf::new(),
        }
    };
    let mut out = PathBuf::new();
    let tail = rest.iter().rev().map(|part| Component::Normal(part));
    let whole: Vec<Component> = if real.as_os_str().is_empty() {
        path.components().collect()
    } else {
        real.components().chain(tail).collect()
    };
    for part in whole {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    /// Backup: the destination is made to match the source.
    #[default]
    OneWay,
    /// Sync: changes on either side are carried to the other.
    TwoWay,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Trigger {
    /// Runs only when asked.
    #[default]
    Manual,
    /// Runs when the file system reports a change.
    Realtime {
        /// How long the folder must be quiet before the run starts.
        #[serde(default = "default_debounce_ms")]
        debounce_ms: u64,
        /// Also run every this many seconds whether or not a change was
        /// reported. Network shares often do not report changes, so two-way
        /// jobs to a share should set this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rescan_secs: Option<u64>,
    },
    /// Runs at a fixed interval.
    Interval { every_secs: u64 },
    /// Runs on a cron schedule in local time. The expression has a leading
    /// seconds field: `sec min hour day-of-month month day-of-week`.
    Cron { expression: String },
}

fn default_debounce_ms() -> u64 {
    2000
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CopyMode {
    /// Replace the whole file when it changes.
    #[default]
    WholeFile,
    /// Compare the changed file with the existing copy block by block and
    /// rewrite only the blocks that differ.
    Delta,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct ArchivePolicy {
    /// Keep the old revision of a file that is overwritten or deleted.
    #[serde(default)]
    pub enabled: bool,
    /// Where revisions go. Defaults to `.twinkeep/archive` inside the
    /// folder the old revision came from. A folder from the earlier name is
    /// still used when only that one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Delete archived revisions older than this many days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPolicy {
    /// Trust a remembered picture of the destination between full walks.
    #[serde(default)]
    pub enabled: bool,
    /// Walk the destination in full at least this often, to notice anything
    /// that changed it behind the job's back.
    #[serde(default = "default_full_scan_hours")]
    pub full_scan_hours: u32,
}

fn default_full_scan_hours() -> u32 {
    24
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        SnapshotPolicy {
            enabled: false,
            full_scan_hours: default_full_scan_hours(),
        }
    }
}

impl Job {
    /// Whether runs of this job may use a remembered destination. A two-way
    /// job cannot: it has to see what changed on the destination.
    pub fn uses_snapshot(&self) -> bool {
        self.snapshot.enabled && self.mode == SyncMode::OneWay
    }

    pub fn validate(&self) -> Result<()> {
        let ctx = || format!("job \"{}\"", self.name);
        if self.name.is_empty()
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        {
            bail!(
                "job name \"{}\" must be letters, digits, spaces, '-' or '_'",
                self.name
            );
        }
        if !self.source.is_absolute() || !self.destination.is_absolute() {
            bail!("{}: source and destination must be absolute paths", ctx());
        }
        // Compared as the system resolves them, so `..` and symlinks cannot
        // hide one folder inside the other.
        let (source, destination) = (resolved(&self.source), resolved(&self.destination));
        if source.starts_with(&destination) || destination.starts_with(&source) {
            bail!(
                "{}: source and destination must not be the same folder or inside one another",
                ctx()
            );
        }
        if let Some(path) = &self.archive.path {
            if !path.is_absolute() {
                bail!("{}: archive path must be absolute", ctx());
            }
            let path = resolved(path);
            if path.starts_with(&source) || path.starts_with(&destination) {
                bail!(
                    "{}: archive path must be outside the source and destination",
                    ctx()
                );
            }
        }
        if self.snapshot.full_scan_hours == 0 {
            bail!("{}: snapshot full_scan_hours must be above zero", ctx());
        }
        match &self.trigger {
            Trigger::Interval { every_secs: 0 } => bail!("{}: interval must be above zero", ctx()),
            Trigger::Realtime {
                rescan_secs: Some(0),
                ..
            } => bail!("{}: rescan_secs must be above zero", ctx()),
            Trigger::Cron { expression } => {
                cron::Schedule::from_str(expression)
                    .with_context(|| format!("{}: bad cron expression \"{expression}\"", ctx()))?;
            }
            _ => {}
        }
        self.exclude_set().with_context(ctx)?;
        self.include_set().with_context(ctx)?;
        if matches!(self.max_delete_percent, Some(0) | Some(101..)) {
            bail!("{}: max_delete_percent must be from 1 to 100", ctx());
        }
        if self.bandwidth_limit_kbps == Some(0) {
            bail!("{}: bandwidth_limit_kbps must be above zero", ctx());
        }
        Ok(())
    }

    pub fn exclude_set(&self) -> Result<GlobSet> {
        globs(&self.exclude, "exclude")
    }

    /// The include patterns, or `None` when every file is included.
    pub fn include_set(&self) -> Result<Option<GlobSet>> {
        if self.include.is_empty() {
            return Ok(None);
        }
        globs(&self.include, "include").map(Some)
    }

    /// What this job syncs and what it leaves out.
    pub fn filter(&self) -> Result<crate::scan::Filter> {
        Ok(crate::scan::Filter {
            exclude: self.exclude_set()?,
            include: self.include_set()?,
        })
    }

    /// The archive folder for old revisions taken from under `root`.
    ///
    /// A folder from the earlier name is used when only that one exists, so
    /// revisions already stored there keep being read and appended to in
    /// place instead of being copied or deleted.
    pub fn archive_root(&self, root: &Path) -> PathBuf {
        match &self.archive.path {
            Some(path) => path.clone(),
            None => {
                let current = root.join(crate::INTERNAL_DIR).join("archive");
                if current.exists() {
                    return current;
                }
                let earlier = root
                    .join(crate::migrate::LEGACY_INTERNAL_DIR)
                    .join("archive");
                if earlier.exists() {
                    return earlier;
                }
                current
            }
        }
    }
}

impl Trigger {
    /// Checks the trigger's own settings, as `Job::validate` does, for a
    /// trigger that is not part of a saved job yet.
    pub fn check(&self) -> Result<()> {
        match self {
            Trigger::Interval { every_secs: 0 } => bail!("the timer must be above zero"),
            Trigger::Realtime {
                rescan_secs: Some(0),
                ..
            } => bail!("the check time must be above zero"),
            Trigger::Cron { expression } => {
                cron::Schedule::from_str(expression)
                    .with_context(|| format!("bad cron expression \"{expression}\""))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// When the job is next due to run on its own, after `now` and up to
    /// `until`, at most `limit` times. `last` is when it last finished.
    ///
    /// A timer counts from the end of the run before, and so does a
    /// real-time job's regular check; the runs a real-time job makes when
    /// files change cannot be foreseen and are not listed. The times are a
    /// forecast for display: a long run or a computer asleep moves them.
    pub fn upcoming(
        &self,
        last: Option<DateTime<Local>>,
        now: DateTime<Local>,
        until: DateTime<Local>,
        limit: usize,
    ) -> Vec<DateTime<Local>> {
        let every = match self {
            Trigger::Manual => return Vec::new(),
            Trigger::Cron { expression } => {
                let Ok(schedule) = cron::Schedule::from_str(expression) else {
                    return Vec::new();
                };
                return schedule
                    .after(&now)
                    .take_while(|t| *t <= until)
                    .take(limit)
                    .collect();
            }
            Trigger::Interval { every_secs } => *every_secs,
            Trigger::Realtime {
                rescan_secs: Some(secs),
                ..
            } => *secs,
            Trigger::Realtime { .. } => return Vec::new(),
        };
        let Some(step) = TimeDelta::try_seconds(every as i64).filter(|s| *s > TimeDelta::zero())
        else {
            return Vec::new();
        };
        let mut next = last.map_or(now + step, |last| last + step);
        if next <= now {
            // Overdue: it runs at the next tick, then counts from there.
            let behind = (now - next).num_seconds() / step.num_seconds() + 1;
            next += step * behind as i32;
        }
        let mut times = Vec::new();
        while next <= until && times.len() < limit {
            times.push(next);
            next += step;
        }
        times
    }
}
