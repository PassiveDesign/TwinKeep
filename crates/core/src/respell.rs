//! Carrying over a change to only the case of a name.
//!
//! `a.txt` renamed to `A.txt` looks like one file gone and another new. Some
//! file systems see those as one file, so copying the new and deleting the
//! old would destroy it. Before planning, a name spelled one way on one side
//! and another way on the other is given the new spelling on both.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::Path;

use crate::exec::{clear_of_links, temp_name};
use crate::job::{Job, SyncMode};
use crate::plan::Side;
use crate::scan::{fold_case, Tree};
use crate::state::State;

/// Gives names that differ only by case one spelling, on disk (unless
/// `dry_run`), in the trees and in the record. A name that cannot be renamed
/// is left as it is, and the plan then keeps both.
pub(crate) fn respell(
    job: &Job,
    source: &mut Tree,
    destination: &mut Tree,
    state: &mut State,
    dry_run: bool,
) {
    // A renamed folder takes its contents along, so what is inside it is
    // looked at again on the next pass.
    while pass(job, source, destination, state, dry_run) > 0 {}
}

fn pass(
    job: &Job,
    source: &mut Tree,
    destination: &mut Tree,
    state: &mut State,
    dry_run: bool,
) -> usize {
    if destination.keys().all(|path| source.contains_key(path)) {
        return 0;
    }
    let mut renamed = 0;
    for (s, d) in pairs(source, destination) {
        let (Some(a), Some(b)) = (source.get(&s), destination.get(&d)) else {
            continue; // Moved along with its folder.
        };
        if a.is_dir != b.is_dir {
            continue;
        }
        // The side still using the recorded spelling follows the other.
        let follower = match job.mode {
            SyncMode::OneWay => Side::Destination,
            SyncMode::TwoWay => {
                match (
                    state.entries.contains_key(&s),
                    state.entries.contains_key(&d),
                ) {
                    (false, true) => Side::Destination,
                    (true, false) => Side::Source,
                    _ => continue,
                }
            }
        };
        let (root, tree, old, new) = match follower {
            Side::Destination => (&job.destination, &mut *destination, &d, &s),
            Side::Source => (&job.source, &mut *source, &s, &d),
        };
        // A job that keeps deleted files keeps the old name too, unless both
        // names are the same file there.
        if !job.propagate_deletes && fs::symlink_metadata(root.join(new)).is_err() {
            continue;
        }
        if !dry_run {
            if let Err(e) = rename(root, old, new) {
                log::warn!("[{}] could not rename {old} to {new}: {e}", job.name);
                continue;
            }
            log::info!("[{}] renamed {old} to {new}", job.name);
        }
        rekey(tree, old, new);
        rekey(&mut state.entries, old, new);
        renamed += 1;
    }
    renamed
}

/// Names in the same folder that differ only by case, as (source name,
/// destination name), where each side has just the one spelling.
fn pairs(source: &Tree, destination: &Tree) -> Vec<(String, String)> {
    let spellings = |tree: &Tree| {
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for path in tree.keys() {
            by_name
                .entry(fold_case(path))
                .or_default()
                .push(path.clone());
        }
        by_name
    };
    let parent = |path: &str| path.rsplit_once('/').map(|(parent, _)| parent.to_string());
    let on_destination = spellings(destination);
    let mut found = Vec::new();
    for (name, on_source) in spellings(source) {
        let Some(on_destination) = on_destination.get(&name) else {
            continue;
        };
        let ([s], [d]) = (on_source.as_slice(), on_destination.as_slice()) else {
            continue;
        };
        if s != d && parent(s) == parent(d) {
            found.push((s.clone(), d.clone()));
        }
    }
    found.sort();
    found
}

/// Renames by way of a temporary name. With the old name out of the way,
/// anything still at the new one is a different file, and is not replaced.
fn rename(root: &Path, old: &str, new: &str) -> io::Result<()> {
    clear_of_links(root, old)?;
    let (from, to) = (root.join(old), root.join(new));
    let aside = temp_name(&to);
    fs::rename(&from, &aside)?;
    let result = match fs::symlink_metadata(&to) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(&aside, &to),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "there is another file with the new name",
        )),
    };
    if result.is_err() {
        if let Err(e) = fs::rename(&aside, &from) {
            log::error!("{} was left as {}: {e}", from.display(), aside.display());
        }
    }
    result
}

/// Moves `old`, and everything under it, to `new`.
fn rekey<T>(map: &mut BTreeMap<String, T>, old: &str, new: &str) {
    let inside = format!("{old}/");
    let mut keys: Vec<String> = map
        .range(inside.clone()..)
        .take_while(|(key, _)| key.starts_with(&inside))
        .map(|(key, _)| key.clone())
        .collect();
    keys.push(old.to_string());
    for key in keys {
        if let Some(value) = map.remove(&key) {
            map.insert(format!("{new}{}", &key[old.len()..]), value);
        }
    }
}
