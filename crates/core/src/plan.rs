//! Works out what a run has to do, without touching any files.

use std::collections::BTreeSet;

use crate::scan::{fold_case, Entry, Tree};
use crate::state::{State, CROSS_SIDE_TOLERANCE_MS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Source,
    Destination,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Source => Side::Destination,
            Side::Destination => Side::Source,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    CreateDir {
        side: Side,
        path: String,
    },
    /// Copy the file from the other side onto `to`.
    Copy {
        to: Side,
        path: String,
        /// Both sides changed since the last run. The copy being replaced is
        /// always kept, in the archive or as a conflict copy beside the file.
        conflict: bool,
    },
    Delete {
        side: Side,
        path: String,
        is_dir: bool,
    },
}

impl Action {
    /// One line saying what the action does, for previews.
    pub fn describe(&self) -> String {
        let on = |side: &Side| match side {
            Side::Source => "source",
            Side::Destination => "destination",
        };
        match self {
            Action::CreateDir { side, path } => format!("create folder  {path}  (on {})", on(side)),
            Action::Copy { to, path, conflict } => format!(
                "copy  {path}  ({} -> {}{})",
                on(&to.other()),
                on(to),
                if *conflict { ", conflict" } else { "" }
            ),
            Action::Delete { side, path, .. } => format!("delete  {path}  (on {})", on(side)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// In the order they must run: folders created, files copied, files
    /// deleted, then folders deleted deepest first.
    pub actions: Vec<Action>,
    /// Paths left alone, with the reason.
    pub skipped: Vec<(String, String)>,
}

#[derive(Default)]
struct Builder {
    create_dirs: Vec<Action>,
    copies: Vec<Action>,
    delete_files: Vec<Action>,
    delete_dirs: Vec<Action>,
    skipped: Vec<(String, String)>,
}

impl Builder {
    /// Bring `path`, which exists on the other side as `entry`, onto `to`.
    fn bring(&mut self, to: Side, path: &str, entry: &Entry, conflict: bool) {
        let path = path.to_string();
        if entry.is_dir {
            self.create_dirs.push(Action::CreateDir { side: to, path });
        } else {
            self.copies.push(Action::Copy { to, path, conflict });
        }
    }

    fn delete(&mut self, side: Side, path: &str, entry: &Entry) {
        let action = Action::Delete {
            side,
            path: path.to_string(),
            is_dir: entry.is_dir,
        };
        if entry.is_dir {
            self.delete_dirs.push(action);
        } else {
            self.delete_files.push(action);
        }
    }

    fn skip_type_mismatch(&mut self, path: &str) {
        self.skipped.push((
            path.to_string(),
            "is a file on one side and a folder on the other".to_string(),
        ));
    }

    fn finish(mut self) -> Plan {
        // On a file system that ignores case, `A.txt` and `a.txt` are one
        // file, and deleting one after writing the other destroys it. Where
        // they really are two, the next run deletes the old one.
        let written: BTreeSet<(bool, String)> = self
            .create_dirs
            .iter()
            .chain(&self.copies)
            .filter_map(|action| match action {
                Action::CreateDir { side, path } | Action::Copy { to: side, path, .. } => {
                    Some((*side == Side::Source, fold_case(path)))
                }
                Action::Delete { .. } => None,
            })
            .collect();
        let mut held = Vec::new();
        for deletes in [&mut self.delete_files, &mut self.delete_dirs] {
            deletes.retain(|action| {
                let Action::Delete { side, path, .. } = action else {
                    return true;
                };
                let clash = written.contains(&(*side == Side::Source, fold_case(path)));
                if clash {
                    held.push((
                        path.clone(),
                        "was not deleted, as its name differs only by case from one being written"
                            .to_string(),
                    ));
                }
                !clash
            });
        }
        self.skipped.append(&mut held);
        self.delete_dirs.reverse();
        let mut actions = self.create_dirs;
        actions.append(&mut self.copies);
        actions.append(&mut self.delete_files);
        actions.append(&mut self.delete_dirs);
        Plan {
            actions,
            skipped: self.skipped,
        }
    }
}

/// Backup: make the destination match the source.
pub fn one_way(source: &Tree, destination: &Tree, propagate_deletes: bool) -> Plan {
    let mut b = Builder::default();
    for (path, s) in source {
        match destination.get(path) {
            None => b.bring(Side::Destination, path, s, false),
            Some(d) if s.is_dir != d.is_dir => b.skip_type_mismatch(path),
            Some(d) if !s.matches(d, CROSS_SIDE_TOLERANCE_MS) => {
                b.bring(Side::Destination, path, s, false)
            }
            Some(_) => {}
        }
    }
    if propagate_deletes {
        for (path, d) in destination {
            if !source.contains_key(path) {
                b.delete(Side::Destination, path, d);
            }
        }
    }
    b.finish()
}

/// The first two-way run of a job that has synced these folders one way
/// before. The destination should already match the source, so the source
/// wins wherever they differ, with the destination's copy kept as for a
/// conflict. Nothing is deleted: with no two-way record yet, a file on one
/// side only is taken to be new, and goes to the other.
pub fn changeover(source: &Tree, destination: &Tree) -> Plan {
    let mut b = Builder::default();
    for (path, s) in source {
        match destination.get(path) {
            None => b.bring(Side::Destination, path, s, false),
            Some(d) if s.is_dir != d.is_dir => b.skip_type_mismatch(path),
            Some(d) if !s.matches(d, CROSS_SIDE_TOLERANCE_MS) => {
                b.bring(Side::Destination, path, s, true)
            }
            Some(_) => {}
        }
    }
    for (path, d) in destination {
        if !source.contains_key(path) {
            b.bring(Side::Source, path, d, false);
        }
    }
    b.finish()
}

/// Sync: carry each side's changes since the last run to the other side.
pub fn two_way(source: &Tree, destination: &Tree, state: &State, propagate_deletes: bool) -> Plan {
    let mut b = Builder::default();
    let paths: BTreeSet<&String> = source.keys().chain(destination.keys()).collect();
    for path in paths {
        let last = state.entries.get(path);
        // A side has changed when it no longer matches what the last run saw.
        let changed = |now: &Entry, then: Option<Entry>| !then.is_some_and(|t| now.matches(&t, 0));
        match (source.get(path), destination.get(path)) {
            (Some(s), Some(d)) => {
                if s.is_dir != d.is_dir {
                    b.skip_type_mismatch(path);
                } else if s.matches(d, CROSS_SIDE_TOLERANCE_MS) {
                    // Already the same.
                } else {
                    let s_changed = changed(s, last.map(|l| l.source));
                    let d_changed = changed(d, last.map(|l| l.destination));
                    match (s_changed, d_changed) {
                        (true, false) => b.bring(Side::Destination, path, s, false),
                        (false, true) => b.bring(Side::Source, path, d, false),
                        // Both changed: the newer file wins, the source on a tie.
                        _ if d.mtime_ms > s.mtime_ms => b.bring(Side::Source, path, d, true),
                        _ => b.bring(Side::Destination, path, s, true),
                    }
                }
            }
            (Some(present), None) | (None, Some(present)) => {
                let side = if source.contains_key(path) {
                    Side::Source
                } else {
                    Side::Destination
                };
                let seen = last.map(|l| match side {
                    Side::Source => l.source,
                    Side::Destination => l.destination,
                });
                // With no record it is new here. With a record it was deleted
                // on the other side, and an edit made since beats the delete.
                let deleted_elsewhere = last.is_some() && !changed(present, seen);
                if deleted_elsewhere && propagate_deletes {
                    b.delete(side, path, present);
                } else {
                    b.bring(side.other(), path, present, false);
                }
            }
            (None, None) => unreachable!("path came from one of the trees"),
        }
    }
    b.finish()
}
