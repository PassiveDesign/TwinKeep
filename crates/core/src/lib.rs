//! TwinKeep core: the sync engine behind every front end.
//!
//! The flow for one run of a job is `scan` both folders, `plan` the actions
//! needed, then `exec` them. `engine::run_job` ties those together, and
//! `runner` keeps jobs running in real time or on a schedule.

pub mod archive;
pub mod catalogue;
pub mod compare;
pub mod config;
pub mod engine;
pub mod exec;
pub mod job;
pub mod joblog;
pub mod migrate;
pub mod plan;
pub mod platform;
pub mod progress;
mod respell;
pub mod runner;
pub mod scan;
pub mod settings;
pub mod snapshot;
pub mod state;

pub use config::Config;
pub use engine::{run_job, run_job_with, Report, RunOptions};
pub use job::{ArchivePolicy, CopyMode, Job, SnapshotPolicy, SyncMode, Trigger};
pub use progress::{Phase, Progress};
pub use settings::{Colourway, Settings, Theme};

/// Writes `bytes` to `path` by way of `tmp`, flushed to disk before it is
/// renamed into place, so a crash or power cut leaves the old file or the
/// new one, never a part of either.
pub(crate) fn write_atomically(
    path: &std::path::Path,
    tmp: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)
}

/// Folder TwinKeep keeps inside a synced root for its own files
/// (archived revisions). It is never synced.
pub const INTERNAL_DIR: &str = ".twinkeep";

/// Suffix of the temporary file a whole-file copy writes before renaming it
/// into place. Files with this suffix are never synced.
pub const TEMP_SUFFIX: &str = ".tktmp";
