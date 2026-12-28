//! Walks a folder and records what is in it.

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use globset::GlobSet;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub is_dir: bool,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub mtime_ms: i64,
}

impl Entry {
    pub fn from_metadata(meta: &Metadata) -> Self {
        let mtime_ms = match meta.modified() {
            Ok(time) => match time.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_millis() as i64,
                Err(e) => -(e.duration().as_millis() as i64),
            },
            Err(_) => 0,
        };
        Entry {
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime_ms,
        }
    }

    /// Whether two entries look like the same content: both folders, or files
    /// of the same size whose times are within `tolerance_ms`.
    pub fn matches(&self, other: &Entry, tolerance_ms: i64) -> bool {
        match (self.is_dir, other.is_dir) {
            (true, true) => true,
            (false, false) => {
                self.size == other.size && (self.mtime_ms - other.mtime_ms).abs() <= tolerance_ms
            }
            _ => false,
        }
    }
}

/// Folder contents keyed by path relative to the root, with `/` separators.
/// The ordering puts a folder before everything inside it.
pub type Tree = BTreeMap<String, Entry>;

/// A path as a file system that ignores case would compare it. This is
/// close to, not the same as, the rules of any one file system.
pub(crate) fn fold_case(path: &str) -> String {
    path.to_lowercase()
}

/// Whether a path belongs to TwinKeep itself and must never be synced.
///
/// A folder from the earlier name counts too, so an old one inside a synced
/// root never turns into syncable content.
pub fn is_internal(rel: &Path) -> bool {
    if let Some(first) = rel.components().next() {
        let name = first.as_os_str();
        if name == crate::INTERNAL_DIR || name == crate::migrate::LEGACY_INTERNAL_DIR {
            return true;
        }
    }
    rel.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_temp_name)
}

/// Whether a file name is one of the temporary files copies write.
fn is_temp_name(name: &str) -> bool {
    name.ends_with(crate::TEMP_SUFFIX) || name.ends_with(crate::migrate::LEGACY_TEMP_SUFFIX)
}

/// Temporary files older than this were left by a run that stopped, and
/// are deleted.
const STALE_TEMP: Duration = Duration::from_secs(24 * 3600);

/// Whether nothing about a file, its contents or its details, has changed
/// for `age`. Judged by its status-change time: a copy gives its temporary
/// file the source's modified time, and on some systems that moves its
/// creation time back too. Where there is no such time, the answer is no.
fn untouched_for(meta: &Metadata, age: Duration) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        now - meta.ctime() > age.as_secs() as i64
    }
    #[cfg(not(unix))]
    {
        let _ = (meta, age);
        false
    }
}

/// What a scan passed over that a run should know about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Passed {
    /// Paths whose names are not valid text, so they cannot be synced.
    /// Written with the bad parts replaced, for messages.
    pub bad_names: Vec<String>,
    /// Temporary files left by a run that stopped long ago.
    pub stale_temps: Vec<PathBuf>,
}

const BAD_NAME: &str = "was left alone, as its name is not valid UTF-8 text; rename it to sync it";

impl Passed {
    /// The bad names, as skipped paths with the reason.
    pub fn skipped(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.bad_names
            .iter()
            .map(|path| (path.clone(), BAD_NAME.to_string()))
    }

    /// Deletes the stale temporary files. Failing to is not worth a word.
    pub fn clean_up(&self) {
        for tmp in &self.stale_temps {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// What a job syncs: everything under its folders except what `exclude`
/// matches, and, when `include` is set, only the files it matches.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub exclude: GlobSet,
    pub include: Option<GlobSet>,
}

impl Filter {
    /// A filter that keeps everything but the given exclusions.
    pub fn excluding(exclude: GlobSet) -> Filter {
        Filter {
            exclude,
            include: None,
        }
    }

    /// Whether the walk should pass over `rel` (and, for a folder,
    /// everything in it).
    pub fn skips(&self, rel: &Path, is_dir: bool) -> bool {
        is_internal(rel)
            || self.exclude.is_match(rel)
            || (!is_dir && self.include.as_ref().is_some_and(|inc| !inc.is_match(rel)))
    }

    /// With include patterns set, drops the folders that hold no included
    /// file, so a job syncing only `*.pdf` does not copy a bare folder tree.
    pub fn prune(&self, tree: &mut Tree) {
        if self.include.is_none() {
            return;
        }
        let mut wanted = std::collections::BTreeSet::new();
        for (path, entry) in tree.iter() {
            if !entry.is_dir {
                let mut rest = path.as_str();
                while let Some((parent, _)) = rest.rsplit_once('/') {
                    if !wanted.insert(parent.to_string()) {
                        break;
                    }
                    rest = parent;
                }
            }
        }
        tree.retain(|path, entry| !entry.is_dir || wanted.contains(path));
    }
}

/// Scans `root`. Symlinks are skipped. Any read error fails the whole scan,
/// because a partial view of a folder would look like deleted files.
pub fn scan(root: &Path, filter: &Filter) -> Result<Tree> {
    scan_noting(root, filter).map(|(tree, _)| tree)
}

/// As `scan`, also saying what was passed over: names that are not valid
/// text (with everything inside them), and stale temporary files.
pub fn scan_noting(root: &Path, filter: &Filter) -> Result<(Tree, Passed)> {
    let mut tree = Tree::new();
    let mut passed = Passed::default();
    let walker = WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            let Some(name) = e.file_name().to_str() else {
                passed.bad_names.push(slash_path(rel));
                return false;
            };
            if e.file_type().is_file() && is_temp_name(name) {
                let old = e
                    .metadata()
                    .ok()
                    .is_some_and(|m| untouched_for(&m, STALE_TEMP));
                if old {
                    passed.stale_temps.push(e.path().to_path_buf());
                }
            }
            !filter.skips(rel, e.file_type().is_dir())
        });
    for item in walker {
        let item = item.with_context(|| format!("scanning {}", root.display()))?;
        if item.file_type().is_symlink() {
            continue;
        }
        let meta = item
            .metadata()
            .with_context(|| format!("reading {}", item.path().display()))?;
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        let rel = item.path().strip_prefix(root).expect("walked under root");
        tree.insert(slash_path(rel), Entry::from_metadata(&meta));
    }
    filter.prune(&mut tree);
    Ok((tree, passed))
}

/// A relative path with `/` between its parts.
fn slash_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether `root` holds any file the job syncs. Stops at the first one, so
/// it is quick on a large folder. Folders on their own do not count.
pub fn has_files(root: &Path, filter: &Filter) -> Result<bool> {
    let walker = WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            !filter.skips(rel, e.file_type().is_dir())
        });
    for item in walker {
        let item = item.with_context(|| format!("scanning {}", root.display()))?;
        if item.file_type().is_file() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How big a folder is.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderStats {
    /// Total size of the files, in bytes.
    pub bytes: u64,
    pub files: u64,
    pub folders: u64,
    /// Files and folders that could not be read, and so are not counted.
    pub unreadable: u64,
}

/// Measures what a job would sync under `root`: excluded and internal paths
/// are left out, as are symlinks. Unlike `scan`, anything that cannot be
/// read is counted and passed over, since a rough figure beats none. Only a
/// root that cannot be read at all is an error.
pub fn measure(root: &Path, filter: &Filter) -> Result<FolderStats> {
    std::fs::read_dir(root).with_context(|| format!("reading {}", root.display()))?;
    let mut stats = FolderStats::default();
    let walker = WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            !filter.skips(rel, e.file_type().is_dir())
        });
    for item in walker {
        let Ok(item) = item else {
            stats.unreadable += 1;
            continue;
        };
        if item.file_type().is_symlink() {
            continue;
        }
        match item.metadata() {
            Ok(meta) if meta.is_dir() => stats.folders += 1,
            Ok(meta) if meta.is_file() => {
                stats.files += 1;
                stats.bytes += meta.len();
            }
            Ok(_) => {}
            Err(_) => stats.unreadable += 1,
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use globset::{Glob, GlobSetBuilder};
    use std::fs;

    #[test]
    fn measure_counts_what_a_job_would_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join(crate::INTERNAL_DIR).join("archive")).unwrap();
        fs::write(root.join("one.txt"), b"12345").unwrap();
        fs::write(root.join("a/b/two.txt"), b"123").unwrap();
        fs::write(root.join("a/skip.tmp"), b"1234567").unwrap();
        fs::write(root.join(crate::INTERNAL_DIR).join("archive/old"), b"1").unwrap();

        let mut excludes = GlobSetBuilder::new();
        excludes.add(Glob::new("*.tmp").unwrap());
        let stats = measure(root, &Filter::excluding(excludes.build().unwrap())).unwrap();
        assert_eq!(
            stats,
            FolderStats {
                bytes: 8,
                files: 2,
                folders: 2,
                unreadable: 0
            }
        );

        assert!(measure(&root.join("missing"), &Filter::default()).is_err());
    }
}
