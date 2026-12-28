//! A catalogue of what a job holds: every file in its source folder, with
//! figures on file types, sizes, ages, the biggest folders and files,
//! duplicates, and names likely to cause trouble on another system.
//!
//! A catalogue is built on request, since reading a large folder takes a
//! while, and kept beside the job's other state so it can be looked at and
//! searched later without reading the folder again.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::job::Job;
use crate::progress::{Phase, Progress};
use crate::scan::Entry;

const VERSION: u32 = 1;
/// How many rows the "largest" and "duplicates" lists keep.
const TOP: usize = 25;
/// Files smaller than this are not checked for duplicates: copies of tiny
/// files waste little and are often meant (empty placeholders, icons).
const DUPLICATE_MIN_BYTES: u64 = 4096;
/// Windows cannot always handle a full path longer than this.
const WINDOWS_PATH_LIMIT: usize = 260;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Catalogue {
    version: u32,
    pub job: String,
    /// The folder catalogued: the job's source.
    pub root: PathBuf,
    /// Local time the catalogue was built, `YYYY-MM-DD HH:MM:SS`.
    pub built_at: String,
    pub took_ms: u64,
    pub summary: Summary,
    /// Every file, as (path, size, modified ms), sorted by path.
    pub files: Vec<(String, u64, i64)>,
}

/// The figures, without the file list.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// Files and folders that could not be read.
    pub unreadable: u64,
    pub empty_files: u64,
    pub empty_folders: u64,
    /// Most folders deep any file sits.
    pub deepest: u32,
    /// By broad kind (Documents, Images, ...), biggest first.
    pub kinds: Vec<Group>,
    /// By file extension, biggest first. Files without one are under "".
    pub extensions: Vec<Group>,
    /// By size range, smallest range first.
    pub sizes: Vec<Group>,
    /// By when the file was last modified, newest range first.
    pub ages: Vec<Group>,
    /// By top-level subfolder, biggest first. Files directly in the job's
    /// folder are under "".
    pub folders_by_size: Vec<Group>,
    pub largest: Vec<FileRow>,
    pub oldest: Option<FileRow>,
    pub newest: Option<FileRow>,
    /// Sets of files with the same contents, most space wasted first.
    pub duplicates: Vec<Duplicate>,
    /// Space that would be freed by keeping one copy of each duplicate.
    pub duplicate_bytes: u64,
    pub problems: Problems,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub files: u64,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub path: String,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Duplicate {
    pub size: u64,
    pub paths: Vec<String>,
}

/// Names that work here but may fail on another system. Each list holds
/// up to `TOP` examples; the counts are complete.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Problems {
    /// Full destination path longer than Windows always allows.
    pub long_paths: u64,
    pub long_path_examples: Vec<String>,
    /// Names Windows does not allow (characters such as `:` or `?`, a
    /// trailing dot or space, or reserved names such as `CON`).
    pub bad_names: u64,
    pub bad_name_examples: Vec<String>,
    /// Names in one folder that differ only by case, which clash on Windows
    /// and macOS drives.
    pub case_clashes: u64,
    pub case_clash_examples: Vec<String>,
}

pub fn file(state_dir: &Path, job_name: &str) -> PathBuf {
    state_dir.join(format!("{}.catalogue.json", job_name.to_lowercase()))
}

/// The saved catalogue of a job, if there is one that can be read.
pub fn load(state_dir: &Path, job_name: &str) -> Option<Catalogue> {
    let bytes = fs::read(file(state_dir, job_name)).ok()?;
    let catalogue: Catalogue = serde_json::from_slice(&bytes).ok()?;
    (catalogue.version == VERSION).then_some(catalogue)
}

pub fn save(state_dir: &Path, catalogue: &Catalogue) -> Result<()> {
    fs::create_dir_all(state_dir)?;
    let path = file(state_dir, &catalogue.job);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(catalogue)?)?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Keeps a job's catalogue under the job's new name.
pub fn rename(state_dir: &Path, old: &str, new: &str) {
    if let Some(mut catalogue) = load(state_dir, old) {
        catalogue.job = new.to_string();
        if save(state_dir, &catalogue).is_ok() && file(state_dir, old) != file(state_dir, new) {
            forget(state_dir, old);
        }
    }
}

pub fn forget(state_dir: &Path, job_name: &str) {
    let _ = fs::remove_file(file(state_dir, job_name));
}

/// The broad kind of a file, from its extension (lower case, no dot).
pub fn kind_of(extension: &str) -> &'static str {
    match extension {
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "pages" | "tex" | "epub"
        | "wpd" => "Documents",
        "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" | "numbers" => "Spreadsheets",
        "ppt" | "pptx" | "odp" | "key" => "Presentations",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif" | "webp"
        | "svg" | "ico" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "psd"
        | "ai" | "eps" => "Images",
        "mp4" | "mov" | "avi" | "mkv" | "wmv" | "m4v" | "webm" | "mpg" | "mpeg" | "mts"
        | "m2ts" | "3gp" => "Video",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" | "aif" | "aiff"
        | "mid" | "midi" => "Audio",
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "dmg"
        | "cab" => "Archives",
        "rs" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "py" | "c" | "h" | "cpp" | "hpp" | "cc"
        | "java" | "kt" | "cs" | "go" | "rb" | "php" | "swift" | "html" | "htm" | "css"
        | "scss" | "json" | "xml" | "yml" | "yaml" | "toml" | "ini" | "sh" | "ps1" | "bat"
        | "cmd" | "sql" | "lua" | "r" | "ipynb" => "Code and data",
        "eml" | "msg" | "pst" | "ost" | "mbox" => "Email",
        "exe" | "msi" | "dll" | "app" | "apk" | "deb" | "rpm" | "pkg" | "so" | "dylib" => {
            "Programs"
        }
        "ttf" | "otf" | "woff" | "woff2" => "Fonts",
        "dwg" | "dxf" | "skp" | "rvt" | "ifc" | "3dm" | "step" | "stp" | "stl" | "obj" | "fbx"
        | "blend" => "Drawings and models",
        "db" | "sqlite" | "mdb" | "accdb" | "bak" => "Databases",
        _ => "Other",
    }
}

/// The extension of a path, lower case and without the dot.
pub fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_lowercase(),
        _ => String::new(),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Reads the job's source folder and works out the catalogue. Folders and
/// files the job leaves out are left out here too. Anything that cannot be
/// read is counted and passed over.
pub fn build(job: &Job, on_progress: &dyn Fn(&Progress)) -> Result<Catalogue> {
    let started = Instant::now();
    let root = &job.source;
    let filter = job.filter()?;
    fs::read_dir(root).with_context(|| format!("reading {}", root.display()))?;

    let mut files: Vec<(String, u64, i64)> = Vec::new();
    let mut summary = Summary::default();
    // Folders seen, and whether anything was found in each.
    let mut folder_used: BTreeMap<String, bool> = BTreeMap::new();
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
            summary.unreadable += 1;
            continue;
        };
        if item.file_type().is_symlink() {
            continue;
        }
        let rel = item.path().strip_prefix(root).expect("walked under root");
        let key = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let Ok(meta) = item.metadata() else {
            summary.unreadable += 1;
            continue;
        };
        if let Some((parent, _)) = key.rsplit_once('/') {
            folder_used.insert(parent.to_string(), true);
        }
        if meta.is_dir() {
            folder_used.entry(key).or_insert(false);
        } else if meta.is_file() {
            let entry = Entry::from_metadata(&meta);
            files.push((key, entry.size, entry.mtime_ms));
            if files.len().is_multiple_of(2000) {
                on_progress(&Progress {
                    phase: Phase::Scanning,
                    percent: 0,
                    current: files.last().map(|f| f.0.clone()),
                    done: files.len() as u64,
                    total: 0,
                });
            }
        }
    }
    files.sort();
    summary.folders = folder_used.len() as u64;
    summary.empty_folders = folder_used.values().filter(|used| !**used).count() as u64;

    let now = now_ms();
    let mut kinds: HashMap<&'static str, Group> = HashMap::new();
    let mut extensions: HashMap<String, Group> = HashMap::new();
    let mut top_folders: HashMap<String, Group> = HashMap::new();
    let size_ranges: [(&str, u64); 6] = [
        ("Under 100 KB", 100_000),
        ("100 KB to 1 MB", 1_000_000),
        ("1 to 10 MB", 10_000_000),
        ("10 to 100 MB", 100_000_000),
        ("100 MB to 1 GB", 1_000_000_000),
        ("Over 1 GB", u64::MAX),
    ];
    let mut sizes: Vec<Group> = size_ranges
        .iter()
        .map(|(name, _)| Group {
            name: name.to_string(),
            ..Default::default()
        })
        .collect();
    const DAY: i64 = 86_400_000;
    let age_ranges: [(&str, i64); 6] = [
        ("This week", 7 * DAY),
        ("This month", 30 * DAY),
        ("This year", 365 * DAY),
        ("1 to 3 years", 3 * 365 * DAY),
        ("3 to 10 years", 10 * 365 * DAY),
        ("Over 10 years", i64::MAX),
    ];
    let mut ages: Vec<Group> = age_ranges
        .iter()
        .map(|(name, _)| Group {
            name: name.to_string(),
            ..Default::default()
        })
        .collect();
    let add = |group: &mut Group, size: u64| {
        group.files += 1;
        group.bytes += size;
    };
    let destination_len = job.destination.as_os_str().len();
    let mut lowered: HashMap<String, Vec<&str>> = HashMap::new();
    let mut problems = Problems::default();
    for (path, size, mtime_ms) in &files {
        let (path, size, mtime_ms) = (path.as_str(), *size, *mtime_ms);
        summary.files += 1;
        summary.bytes += size;
        if size == 0 {
            summary.empty_files += 1;
        }
        summary.deepest = summary.deepest.max(path.matches('/').count() as u32);
        let ext = extension_of(path);
        let kind = kind_of(&ext);
        add(
            kinds.entry(kind).or_insert_with(|| Group {
                name: kind.to_string(),
                ..Default::default()
            }),
            size,
        );
        add(
            extensions.entry(ext.clone()).or_insert_with(|| Group {
                name: ext.clone(),
                ..Default::default()
            }),
            size,
        );
        let top = path.split_once('/').map_or("", |(first, _)| first);
        add(
            top_folders.entry(top.to_string()).or_insert_with(|| Group {
                name: top.to_string(),
                ..Default::default()
            }),
            size,
        );
        let range = size_ranges
            .iter()
            .position(|(_, below)| size < *below)
            .unwrap_or(5);
        add(&mut sizes[range], size);
        let age = now.saturating_sub(mtime_ms).max(0);
        let range = age_ranges
            .iter()
            .position(|(_, below)| age < *below)
            .unwrap_or(5);
        add(&mut ages[range], size);

        if destination_len + 1 + path.len() >= WINDOWS_PATH_LIMIT {
            problems.long_paths += 1;
            if problems.long_path_examples.len() < TOP {
                problems.long_path_examples.push(path.to_string());
            }
        }
        lowered.entry(path.to_lowercase()).or_default().push(path);
    }
    // Folder names count for bad names and case clashes too.
    for folder in folder_used.keys() {
        lowered
            .entry(folder.to_lowercase())
            .or_default()
            .push(folder);
    }
    for path in files
        .iter()
        .map(|f| f.0.as_str())
        .chain(folder_used.keys().map(String::as_str))
    {
        let name = path.rsplit('/').next().unwrap_or(path);
        if bad_windows_name(name) {
            problems.bad_names += 1;
            if problems.bad_name_examples.len() < TOP {
                problems.bad_name_examples.push(path.to_string());
            }
        }
    }
    let mut clashes: Vec<String> = lowered
        .into_values()
        .filter(|same| same.len() > 1)
        .map(|same| same.join("  |  "))
        .collect();
    clashes.sort();
    problems.case_clashes = clashes.len() as u64;
    clashes.truncate(TOP);
    problems.case_clash_examples = clashes;
    summary.problems = problems;

    let by_size = |mut groups: Vec<Group>| {
        groups.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(b.files.cmp(&a.files)));
        groups
    };
    summary.kinds = by_size(kinds.into_values().collect());
    summary.extensions = by_size(extensions.into_values().collect());
    summary.folders_by_size = by_size(top_folders.into_values().collect());
    summary.sizes = sizes;
    summary.ages = ages;

    let row = |f: &(String, u64, i64)| FileRow {
        path: f.0.clone(),
        size: f.1,
        mtime_ms: f.2,
    };
    let mut largest: Vec<&(String, u64, i64)> = files.iter().collect();
    largest.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    summary.largest = largest.into_iter().take(TOP).map(row).collect();
    summary.oldest = files.iter().min_by_key(|f| f.2).map(row);
    summary.newest = files.iter().max_by_key(|f| f.2).map(row);

    let (duplicates, wasted) = find_duplicates(root, &files, on_progress);
    summary.duplicates = duplicates;
    summary.duplicate_bytes = wasted;

    Ok(Catalogue {
        version: VERSION,
        job: job.name.clone(),
        root: root.clone(),
        built_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        took_ms: started.elapsed().as_millis() as u64,
        summary,
        files,
    })
}

/// Names Windows refuses or mangles.
fn bad_windows_name(name: &str) -> bool {
    if name.ends_with('.') || name.ends_with(' ') {
        return true;
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || (c as u32) < 32)
    {
        return true;
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// Finds files with the same contents. Only files that share a size can
/// match, so only those are read.
fn find_duplicates(
    root: &Path,
    files: &[(String, u64, i64)],
    on_progress: &dyn Fn(&Progress),
) -> (Vec<Duplicate>, u64) {
    let mut by_size: HashMap<u64, Vec<&str>> = HashMap::new();
    for (path, size, _) in files {
        if *size >= DUPLICATE_MIN_BYTES {
            by_size.entry(*size).or_default().push(path);
        }
    }
    let to_read: Vec<(u64, Vec<&str>)> = by_size.into_iter().filter(|(_, p)| p.len() > 1).collect();
    let total: u64 = to_read
        .iter()
        .map(|(size, p)| size * p.len() as u64)
        .sum::<u64>()
        .max(1);
    let mut done = 0u64;
    let mut groups = Vec::new();
    let mut wasted = 0;
    for (index, (size, paths)) in to_read.iter().enumerate() {
        let mut by_hash: HashMap<blake3::Hash, Vec<String>> = HashMap::new();
        for path in paths {
            on_progress(&Progress {
                phase: Phase::Comparing,
                percent: (done as u128 * 100 / total as u128) as u8,
                current: Some(path.to_string()),
                done: index as u64,
                total: to_read.len() as u64,
            });
            done += size;
            if let Ok(hash) = crate::exec::checksum(&root.join(path)) {
                by_hash.entry(hash).or_default().push(path.to_string());
            }
        }
        for (_, mut same) in by_hash {
            if same.len() > 1 {
                same.sort();
                wasted += size * (same.len() as u64 - 1);
                groups.push(Duplicate {
                    size: *size,
                    paths: same,
                });
            }
        }
    }
    groups.sort_by(|a, b| {
        let waste = |d: &Duplicate| d.size * (d.paths.len() as u64 - 1);
        waste(b).cmp(&waste(a)).then(a.paths.cmp(&b.paths))
    });
    groups.truncate(TOP);
    (groups, wasted)
}

impl Catalogue {
    /// Files whose path contains every word of `query`, ignoring case. A
    /// word starting with a dot matches the extension, so `.pdf invoice`
    /// finds PDFs with "invoice" in the path.
    pub fn search(&self, query: &str, limit: usize) -> (Vec<FileRow>, usize) {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut found = 0;
        let mut rows = Vec::new();
        for (path, size, mtime_ms) in &self.files {
            let lower = path.to_lowercase();
            let hit = words.iter().all(|word| match word.strip_prefix('.') {
                Some(ext) if !ext.is_empty() => extension_of(path) == ext,
                _ => lower.contains(word.as_str()),
            });
            if hit {
                found += 1;
                if rows.len() < limit {
                    rows.push(FileRow {
                        path: path.clone(),
                        size: *size,
                        mtime_ms: *mtime_ms,
                    });
                }
            }
        }
        (rows, found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_and_kinds() {
        assert_eq!(extension_of("a/b/Report.PDF"), "pdf");
        assert_eq!(extension_of("a/.gitignore"), "");
        assert_eq!(extension_of("Makefile"), "");
        assert_eq!(kind_of("pdf"), "Documents");
        assert_eq!(kind_of("nef"), "Images");
        assert_eq!(kind_of("weird"), "Other");
    }

    #[test]
    fn names_windows_refuses() {
        for bad in [
            "a:b.txt",
            "what?",
            "trailing.",
            "space ",
            "CON",
            "con.txt",
            "COM1.log",
        ] {
            assert!(bad_windows_name(bad), "{bad}");
        }
        for good in [
            "report.pdf",
            "CONTRACT.docx",
            "COM0",
            "COMET.txt",
            "a b.txt",
        ] {
            assert!(!bad_windows_name(good), "{good}");
        }
    }
}
