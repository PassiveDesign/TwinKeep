//! What a two-way job saw on each side at the end of its last run. Comparing
//! each side with this tells a new file from a deleted one, and tells which
//! side changed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::job::Job;
use crate::scan::{Entry, Tree};

/// Slack allowed between the two sides' modification times, since network
/// shares and FAT volumes store times more coarsely.
pub const CROSS_SIDE_TOLERANCE_MS: i64 = 2000;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Synced {
    pub source: Entry,
    pub destination: Entry,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The folders the record is for. A job pointed at other folders starts
    /// over, since what it saw in the old ones says nothing about the new.
    /// Missing from records written before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Folders>,
    pub entries: BTreeMap<String, Synced>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Folders {
    pub source: PathBuf,
    pub destination: PathBuf,
}

impl Folders {
    pub fn of(job: &Job) -> Folders {
        Folders {
            source: job.source.clone(),
            destination: job.destination.clone(),
        }
    }
}

/// The records a job keeps under its name beside the config: what a
/// two-way job remembers, the destination snapshot and the first-run
/// record. The catalogue and the log are kept apart.
fn records(state_dir: &Path, job_name: &str) -> [PathBuf; 3] {
    [
        State::file(state_dir, job_name),
        crate::snapshot::file(state_dir, job_name),
        crate::compare::setup_file(state_dir, job_name),
    ]
}

/// Deletes what a job remembered, so a later job of the same name starts
/// afresh.
pub fn forget_job(state_dir: &Path, job_name: &str) {
    for file in records(state_dir, job_name) {
        let _ = fs::remove_file(file);
    }
    crate::catalogue::forget(state_dir, job_name);
}

/// Carries what a job remembers over to its new name. Each record says
/// which folders it is for, so one that no longer fits is ignored when read.
pub fn rename_job(state_dir: &Path, old: &str, new: &str) {
    crate::catalogue::rename(state_dir, old, new);
    if old.to_lowercase() == new.to_lowercase() {
        return; // The files are named in lower case, so they stay as they are.
    }
    for (from, to) in records(state_dir, old)
        .into_iter()
        .zip(records(state_dir, new))
    {
        if from.exists() {
            let _ = fs::rename(from, to);
        }
    }
}

impl State {
    pub fn file(state_dir: &Path, job_name: &str) -> PathBuf {
        state_dir.join(format!("{}.json", job_name.to_lowercase()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing state file {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading state file {}", path.display())),
        }
    }

    /// What `job` remembers from its last run, or nothing if that was with
    /// other folders.
    pub fn load_for(path: &Path, job: &Job) -> Result<Self> {
        let state = Self::load(path)?;
        match &state.folders {
            Some(folders) if *folders != Folders::of(job) => Ok(Self::default()),
            _ => Ok(state),
        }
    }

    /// Whether the job has never had a file in place on both sides: a new
    /// job, or one whose folders have changed.
    pub fn is_new(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        crate::write_atomically(path, &tmp, &serde_json::to_vec(self)?)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// The state after a run. A path is recorded when both sides now match.
    /// A path gone from both sides is dropped. Anything else (an action that
    /// failed, a file that changed mid-run) keeps its old record so the next
    /// run still sees the difference correctly.
    pub fn next(&self, source: &Tree, destination: &Tree) -> State {
        let mut entries = BTreeMap::new();
        let paths = source.keys().chain(destination.keys());
        for path in paths.chain(self.entries.keys()) {
            if entries.contains_key(path) {
                continue;
            }
            match (source.get(path), destination.get(path)) {
                (Some(s), Some(d)) if s.matches(d, CROSS_SIDE_TOLERANCE_MS) => {
                    entries.insert(
                        path.clone(),
                        Synced {
                            source: *s,
                            destination: *d,
                        },
                    );
                }
                (None, None) => {}
                _ => {
                    if let Some(old) = self.entries.get(path) {
                        entries.insert(path.clone(), *old);
                    }
                }
            }
        }
        State {
            folders: self.folders.clone(),
            entries,
        }
    }
}
