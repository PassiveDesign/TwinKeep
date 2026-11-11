//! Walks a folder and records what is in it.

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::path::Path;
use std::time::UNIX_EPOCH;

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

/// Whether a path belongs to PassiveSync itself and must never be synced.
pub fn is_internal(rel: &Path) -> bool {
    rel.components()
        .next()
        .is_some_and(|c| c.as_os_str() == crate::INTERNAL_DIR)
        || rel
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(crate::TEMP_SUFFIX))
}

/// Scans `root`. Symlinks are skipped. Any read error fails the whole scan,
/// because a partial view of a folder would look like deleted files.
pub fn scan(root: &Path, excludes: &GlobSet) -> Result<Tree> {
    let mut tree = Tree::new();
    let walker = WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            !is_internal(rel) && !excludes.is_match(rel)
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
        let key = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        tree.insert(key, Entry::from_metadata(&meta));
    }
    Ok(tree)
}
