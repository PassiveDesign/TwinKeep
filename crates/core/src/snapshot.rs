//! A remembered picture of a one-way job's destination, so a run need not
//! walk the whole destination to learn what is there.
//!
//! Walking a large folder, above all on a network share, can take far
//! longer than copying the few files that changed. A one-way job is the
//! only thing that should be writing to its destination, so what it found
//! there last time, plus what it has done since, is what is there now.
//!
//! That only holds while nothing else touches the destination, so the
//! picture is not trusted for ever:
//!
//! - it is thrown away and the destination walked in full once it is older
//!   than the job's `full_scan_hours`;
//! - before each use, the top level of the destination is listed (one cheap
//!   call) and must match, which catches a wiped or swapped drive;
//! - a run that had any failure walks the destination in full next time,
//!   as does one that wrote to a name the destination also has in another
//!   case;
//! - a run started by hand walks it in full.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::job::Job;
use crate::plan::{Action, Plan};
use crate::scan::{fold_case, Entry, Filter, Tree};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Snapshot {
    version: u32,
    /// What the picture is of. A job pointed elsewhere, or told to leave
    /// different things out, starts again.
    destination: PathBuf,
    exclude: Vec<String>,
    #[serde(default)]
    include: Vec<String>,
    /// When the destination was last walked in full, in seconds since the
    /// Unix epoch. Zero asks for a full walk on the next run.
    pub scanned_at: u64,
    /// One row per file or folder: path, is a folder, size, modified time.
    rows: Vec<(String, bool, u64, i64)>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn file(state_dir: &Path, job_name: &str) -> PathBuf {
    state_dir.join(format!("{}.snapshot.json", job_name.to_lowercase()))
}

/// Forgets a job's picture, so its next run walks the destination.
pub fn forget(state_dir: &Path, job_name: &str) {
    let _ = fs::remove_file(file(state_dir, job_name));
}

/// The remembered destination tree, if there is one that can be trusted for
/// this run. `None` means walk the destination.
pub fn load(path: &Path, job: &Job, filter: &Filter) -> Option<(Tree, u64)> {
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let max_age = u64::from(job.snapshot.full_scan_hours) * 3600;
    let fresh = snapshot.scanned_at != 0 && now().saturating_sub(snapshot.scanned_at) < max_age;
    if snapshot.version != VERSION
        || snapshot.destination != job.destination
        || snapshot.exclude != job.exclude
        || snapshot.include != job.include
        || !fresh
    {
        return None;
    }
    let tree: Tree = snapshot
        .rows
        .into_iter()
        .map(|(path, is_dir, size, mtime_ms)| {
            (
                path,
                Entry {
                    is_dir,
                    size,
                    mtime_ms,
                },
            )
        })
        .collect();
    top_level_matches(&job.destination, &tree, filter).then_some((tree, snapshot.scanned_at))
}

/// Whether the names at the top of `root` are the ones the tree expects.
fn top_level_matches(root: &Path, tree: &Tree, filter: &Filter) -> bool {
    let Ok(listing) = fs::read_dir(root) else {
        return false;
    };
    let mut found = BTreeSet::new();
    for item in listing {
        let Ok(item) = item else { return false };
        let name = item.file_name();
        let rel = Path::new(&name);
        let Ok(kind) = item.file_type() else {
            return false;
        };
        if !(kind.is_dir() || kind.is_file()) || filter.skips(rel, kind.is_dir()) {
            continue;
        }
        // With include patterns, a folder holding no included file is left
        // out of the tree, so only folders the tree has can be checked.
        let name = name.to_string_lossy().into_owned();
        if kind.is_dir() && filter.include.is_some() && !tree.contains_key(&name) {
            continue;
        }
        found.insert(name);
    }
    let expected: BTreeSet<&str> = tree
        .keys()
        .filter(|path| !path.contains('/'))
        .map(String::as_str)
        .collect();
    found.len() == expected.len() && found.iter().all(|name| expected.contains(name.as_str()))
}

/// Brings the tree up to date after a run by looking again at each path the
/// run meant to change, and only those. It reads what is really there, so
/// an action that failed leaves the tree truthful.
pub fn refresh(tree: &mut Tree, destination: &Path, plan: &Plan) {
    for action in &plan.actions {
        let path = match action {
            Action::CreateDir { path, .. }
            | Action::Copy { path, .. }
            | Action::Delete { path, .. } => path,
        };
        // A file behind a link is not recorded as being in the destination.
        let meta = crate::exec::clear_of_links(destination, path)
            .and_then(|()| fs::symlink_metadata(destination.join(path)));
        match meta {
            Ok(meta) if meta.is_dir() || meta.is_file() => {
                tree.insert(path.clone(), Entry::from_metadata(&meta));
            }
            _ => {
                tree.remove(path);
            }
        }
    }
}

/// Whether the plan wrote to a name the refreshed tree also has in another
/// spelling, as when a case rename was refused. Where case is ignored those
/// are one file, which `refresh` then finds under both, so the tree cannot
/// be trusted.
pub fn has_case_clash(tree: &Tree, plan: &Plan) -> bool {
    let written: HashMap<String, &str> = plan
        .actions
        .iter()
        .filter_map(|action| match action {
            Action::CreateDir { path, .. } | Action::Copy { path, .. } => {
                Some((fold_case(path), path.as_str()))
            }
            Action::Delete { .. } => None,
        })
        .collect();
    tree.keys().any(|path| {
        written
            .get(&fold_case(path))
            .is_some_and(|name| name != path)
    })
}

/// Saves the tree for the next run. `scanned_at` is when the destination
/// was last walked in full, or `None` to ask for a full walk next time.
pub fn save(path: &Path, job: &Job, tree: &Tree, scanned_at: Option<u64>) -> anyhow::Result<()> {
    let snapshot = Snapshot {
        version: VERSION,
        destination: job.destination.clone(),
        exclude: job.exclude.clone(),
        include: job.include.clone(),
        scanned_at: scanned_at.unwrap_or(0),
        rows: tree
            .iter()
            .map(|(path, e)| (path.clone(), e.is_dir, e.size, e.mtime_ms))
            .collect(),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(&snapshot)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// The time to record for a full walk done now.
pub fn walked_now() -> u64 {
    now()
}
