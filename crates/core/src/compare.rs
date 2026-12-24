//! Telling files that only look different from files that are different.
//!
//! Runs normally decide a file has changed from its size and modified time.
//! A destination filled by some other means (an earlier copy with another
//! tool, a restore, a copy that did not keep times) has the same files with
//! different times, and would all be copied again. Before planning, the
//! files whose size matches but whose time does not are compared byte by
//! byte. Where they match, the destination's time is set to the source's,
//! so this run and every later one sees them as the same.
//!
//! A job's first run always does this. Later runs do it when the job asks
//! for `compare_contents`. The first run is recorded in a small file per
//! job, which also notes the folders, so pointing a job somewhere new
//! counts as a first run again.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use filetime::FileTime;
use serde::{Deserialize, Serialize};

use crate::job::Job;
use crate::progress::{Phase, Progress};
use crate::scan::Tree;
use crate::state::CROSS_SIDE_TOLERANCE_MS;

/// What a job was set up with when its first run finished.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct SetUp {
    source: PathBuf,
    destination: PathBuf,
}

fn setup_file(state_dir: &Path, job_name: &str) -> PathBuf {
    state_dir.join(format!("{}.setup.json", job_name.to_lowercase()))
}

/// Whether this is the job's first run with its current folders.
pub fn is_first_run(state_dir: &Path, job: &Job) -> bool {
    let Ok(bytes) = fs::read(setup_file(state_dir, &job.name)) else {
        return true;
    };
    serde_json::from_slice::<SetUp>(&bytes).map_or(true, |setup| {
        setup.source != job.source || setup.destination != job.destination
    })
}

/// Records that the job's first run is done.
pub fn mark_set_up(state_dir: &Path, job: &Job) -> io::Result<()> {
    fs::create_dir_all(state_dir)?;
    let setup = SetUp {
        source: job.source.clone(),
        destination: job.destination.clone(),
    };
    fs::write(
        setup_file(state_dir, &job.name),
        serde_json::to_vec(&setup)?,
    )
}

/// Paths that are files of the same size on both sides with different
/// modified times: the only ones a comparison can save a copy of.
pub fn candidates(source: &Tree, destination: &Tree) -> Vec<String> {
    source
        .iter()
        .filter(|(path, s)| {
            destination.get(*path).is_some_and(|d| {
                !s.is_dir && !d.is_dir && s.size == d.size && !s.matches(d, CROSS_SIDE_TOLERANCE_MS)
            })
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// Compares each candidate's contents. For those that match, sets the
/// destination file's time to the source's (unless `dry_run`) and updates
/// `destination` to suit. Returns how many matched. A file that cannot be
/// read or touched is left as it is, so the plan copies it as before.
pub fn reconcile(
    job: &Job,
    source: &Tree,
    destination: &mut Tree,
    dry_run: bool,
    on_progress: &dyn Fn(&Progress),
) -> usize {
    let paths = candidates(source, destination);
    let total_bytes: u64 = paths.iter().map(|p| source[p].size).sum::<u64>().max(1);
    let mut done_bytes = 0u64;
    let mut matched = 0;
    for (index, path) in paths.iter().enumerate() {
        if !dry_run {
            on_progress(&Progress {
                phase: Phase::Comparing,
                percent: (done_bytes as u128 * 100 / total_bytes as u128) as u8,
                current: Some(path.clone()),
                done: index as u64,
                total: paths.len() as u64,
            });
        }
        let s = source[path];
        done_bytes += s.size;
        let src = job.source.join(path);
        let dst = job.destination.join(path);
        if crate::exec::clear_of_links(&job.destination, path).is_err() {
            continue;
        }
        if !same_contents(&src, &dst).unwrap_or(false) {
            continue;
        }
        if !dry_run {
            let time = FileTime::from_unix_time(
                s.mtime_ms.div_euclid(1000),
                (s.mtime_ms.rem_euclid(1000) * 1_000_000) as u32,
            );
            if let Err(e) = filetime::set_file_mtime(&dst, time) {
                log::warn!("could not set the time of {}: {e}", dst.display());
                continue;
            }
        }
        if let Some(d) = destination.get_mut(path) {
            d.mtime_ms = s.mtime_ms;
        }
        matched += 1;
    }
    matched
}

/// Whether two files hold the same bytes.
pub fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut left = vec![0u8; 256 * 1024];
    let mut right = vec![0u8; 256 * 1024];
    loop {
        let n = read_full(&mut a, &mut left)?;
        let m = read_full(&mut b, &mut right)?;
        if n != m || left[..n] != right[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}
