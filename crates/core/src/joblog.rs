//! A log per job, kept on disk so errors can be traced after the fact.
//!
//! Each job has `<log dir>/<job name>.log`, one JSON object per line, oldest
//! first. Runs that changed files, runs that failed, and runs started by
//! hand are logged. Background runs that found nothing to do are not.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::exec::Report;

/// A log file past this size is trimmed.
const TRIM_AT_BYTES: u64 = 512 * 1024;
/// Most entries kept when a log is trimmed.
const TRIM_TO_ENTRIES: usize = 500;
/// Most detail lines kept for one run.
const MAX_DETAILS: usize = 50;

/// How one run went.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Local time the run finished, `YYYY-MM-DD HH:MM:SS`.
    pub at: String,
    pub job: String,
    pub ok: bool,
    /// One line: what the run did, or why it could not run.
    pub text: String,
    /// One line per file that failed, was skipped, or was in conflict.
    #[serde(default)]
    pub details: Vec<String>,
    /// Files and folders created, updated or deleted.
    #[serde(default)]
    pub changes: u64,
    /// Files that failed, or 1 when the run could not start at all.
    #[serde(default)]
    pub errors: u64,
    /// One line per top-level subfolder where something changed or failed,
    /// such as "Photos: 3 created, 1 updated".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// Name shown for files directly in the job's folder.
const TOP_FOLDER: &str = "(top folder)";

impl Entry {
    /// Describes a finished run. The flag says whether the run is worth
    /// logging on its own account: it changed something or had a problem.
    pub fn from_run(job: &str, result: &Result<Report, String>) -> (Entry, bool) {
        let (changes, errors) = match result {
            Ok(report) => (report.changes() as u64, report.errors.len() as u64),
            Err(_) => (0, 1),
        };
        let mut folders: Vec<String> = match result {
            Ok(report) => report
                .folders
                .iter()
                .map(|(name, tally)| {
                    let name = if name.is_empty() { TOP_FOLDER } else { name };
                    format!("{name}: {}", tally.summary())
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        cap(&mut folders);
        let (ok, text, mut details, notable) = match result {
            Ok(report) => {
                let mut details: Vec<String> = Vec::new();
                for (path, error) in &report.errors {
                    details.push(format!("Failed: {path}: {error}"));
                }
                for path in &report.conflicts {
                    details.push(format!(
                        "Conflict: {path} changed on both sides. Kept the newer, saved the other."
                    ));
                }
                for (path, reason) in &report.skipped {
                    details.push(format!("Skipped: {path} {reason}"));
                }
                let text = if report.changed_anything() || !report.errors.is_empty() {
                    report.summary()
                } else if report.stopped {
                    "Stopped before any change was made".to_string()
                } else {
                    "Up to date".to_string()
                };
                let notable = report.changed_anything() || report.stopped || !details.is_empty();
                (report.errors.is_empty(), text, details, notable)
            }
            Err(error) => (false, error.clone(), Vec::new(), true),
        };
        cap(&mut details);
        let entry = Entry {
            at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            job: job.to_string(),
            ok,
            text,
            details,
            changes,
            errors,
            folders,
        };
        (entry, notable)
    }

    /// Whether this is the same failure as `earlier`, happening again.
    pub fn repeats(&self, earlier: &Entry) -> bool {
        !self.ok
            && !earlier.ok
            && self.text == earlier.text
            && self.details == earlier.details
            && self.folders == earlier.folders
    }
}

/// Keeps a list of lines for one run to a readable length.
fn cap(lines: &mut Vec<String>) {
    if lines.len() > MAX_DETAILS {
        let more = lines.len() - MAX_DETAILS;
        lines.truncate(MAX_DETAILS);
        lines.push(format!("…and {more} more"));
    }
}

/// Where logs live: beside the config file.
pub fn log_dir(config_path: &Path) -> PathBuf {
    config_path.parent().unwrap_or(Path::new(".")).join("logs")
}

pub fn file(log_dir: &Path, job: &str) -> PathBuf {
    log_dir.join(format!("{}.log", job.to_lowercase()))
}

/// Adds an entry to its job's log.
pub fn append(log_dir: &Path, entry: &Entry) -> io::Result<()> {
    fs::create_dir_all(log_dir)?;
    let path = file(log_dir, &entry.job);
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?
        .write_all(line.as_bytes())?;
    if fs::metadata(&path)?.len() > TRIM_AT_BYTES {
        let text = fs::read_to_string(&path)?;
        // Keep the newest entries that fit in half the size limit, so the
        // next trim is a good while off.
        let mut budget = TRIM_AT_BYTES as usize / 2;
        let mut keep: Vec<&str> = text
            .lines()
            .rev()
            .take(TRIM_TO_ENTRIES)
            .take_while(|line| match budget.checked_sub(line.len() + 1) {
                Some(left) => {
                    budget = left;
                    true
                }
                None => false,
            })
            .collect();
        keep.reverse();
        let tmp = path.with_extension("log.tmp");
        fs::write(&tmp, keep.join("\n") + "\n")?;
        fs::rename(&tmp, &path)?;
    }
    Ok(())
}

/// The job's most recent entries, newest first. A missing log is empty, and
/// lines that cannot be read are skipped.
pub fn read(log_dir: &Path, job: &str, limit: usize) -> io::Result<Vec<Entry>> {
    let text = match fs::read_to_string(file(log_dir, job)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(text
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str(line).ok())
        .take(limit)
        .collect())
}

/// Deletes the job's log. A missing log is fine.
pub fn clear(log_dir: &Path, job: &str) -> io::Result<()> {
    match fs::remove_file(file(log_dir, job)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: usize, ok: bool) -> Entry {
        Entry {
            at: format!("2026-11-11 10:00:{:02}", n % 60),
            job: "Docs".into(),
            ok,
            text: format!("run {n}"),
            details: vec!["Failed: a.txt: locked".into()],
            changes: n as u64,
            errors: 1,
            folders: vec![],
        }
    }

    #[test]
    fn entries_come_back_newest_first_and_survive_bad_lines() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            append(dir.path(), &entry(n, n % 2 == 0)).unwrap();
        }
        let mut log = OpenOptions::new()
            .append(true)
            .open(file(dir.path(), "Docs"))
            .unwrap();
        log.write_all(b"not json\n").unwrap();

        let entries = read(dir.path(), "docs", 3).unwrap();
        let texts: Vec<_> = entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["run 4", "run 3", "run 2"]);
        assert_eq!(entries[0], entry(4, true));

        clear(dir.path(), "Docs").unwrap();
        clear(dir.path(), "Docs").unwrap();
        assert!(read(dir.path(), "Docs", 10).unwrap().is_empty());
    }

    #[test]
    fn a_large_log_is_trimmed_to_the_newest_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut big = entry(0, false);
        big.details = vec!["x".repeat(2000)];
        for n in 0..600 {
            big.text = format!("run {n}");
            append(dir.path(), &big).unwrap();
        }
        let size = fs::metadata(file(dir.path(), "Docs")).unwrap().len();
        assert!(size <= TRIM_AT_BYTES, "log is {size} bytes");
        let entries = read(dir.path(), "Docs", usize::MAX).unwrap();
        assert_eq!(entries[0].text, "run 599");
        assert!(entries.len() < 600);
    }

    #[test]
    fn a_run_with_many_failures_keeps_a_bounded_number_of_lines() {
        let report = Report {
            errors: (0..200)
                .map(|n| (format!("f{n}"), "denied".into()))
                .collect(),
            ..Default::default()
        };
        let (entry, notable) = Entry::from_run("Docs", &Ok(report));
        assert!(notable && !entry.ok);
        assert_eq!((entry.changes, entry.errors), (0, 200));
        assert_eq!(entry.details.len(), MAX_DETAILS + 1);
        assert_eq!(entry.details.last().unwrap(), "…and 150 more");

        let (quiet, notable) = Entry::from_run("Docs", &Ok(Report::default()));
        assert!(!notable && quiet.ok);
        assert_eq!(quiet.text, "Up to date");

        let (failed, _) = Entry::from_run("Docs", &Err("no such folder".into()));
        assert_eq!((failed.changes, failed.errors), (0, 1));
        let old: Entry =
            serde_json::from_str(r#"{"at":"x","job":"Docs","ok":true,"text":"t"}"#).unwrap();
        assert_eq!((old.changes, old.errors), (0, 0));
    }
}
