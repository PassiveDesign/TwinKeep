//! The one-time move from the pre-rename storage layout.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use twinkeep_core::migrate;
use twinkeep_core::{ArchivePolicy, Config, CopyMode, Job, SnapshotPolicy, SyncMode, Trigger};

fn job(name: &str, root: &Path) -> Job {
    Job {
        name: name.to_string(),
        source: root.join("src"),
        destination: root.join("dst"),
        enabled: true,
        mode: SyncMode::OneWay,
        trigger: Trigger::Manual,
        copy: CopyMode::WholeFile,
        propagate_deletes: true,
        archive: ArchivePolicy::default(),
        exclude: vec![],
        verify: false,
        snapshot: SnapshotPolicy::default(),
        shadow_copy: false,
        compare_contents: false,
        max_delete_percent: None,
        bandwidth_limit_kbps: None,
        include: vec![],
    }
}

/// Writes the three things a store holds: the config (with one job), a state
/// file and a log file. The job's own folders hang off `base`, not off `root`,
/// so two seeds can produce byte-identical configs.
fn seed(root: &Path, job_name: &str, base: &Path) {
    fs::create_dir_all(root.join("state")).unwrap();
    fs::create_dir_all(root.join("logs")).unwrap();
    let config = Config {
        jobs: vec![job(job_name, base)],
        ..Default::default()
    };
    config.save(&root.join("config.toml")).unwrap();
    fs::write(root.join("state/documents.json"), "{}").unwrap();
    fs::write(root.join("logs/documents.log"), "started\n").unwrap();
}

fn roots() -> (TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("old");
    let new = tmp.path().join("new");
    (tmp, old, new)
}

#[test]
fn moves_the_legacy_layout_so_jobs_load_from_the_new_location() {
    let (_tmp, old, new) = roots();
    seed(&old, "Documents", &old);

    let moved = migrate::migrate_storage(&old, &new).unwrap();

    assert_eq!(moved.files, 3);
    assert!(moved.conflicts.is_empty());
    assert!(moved.removed_legacy_root);
    assert!(!old.exists());

    let config = Config::load(&new.join("config.toml")).unwrap();
    assert_eq!(config.jobs.len(), 1);
    assert_eq!(config.jobs[0].name, "Documents");
    assert!(new.join("state/documents.json").exists());
    assert!(new.join("logs/documents.log").exists());
}

#[test]
fn is_a_no_op_when_the_new_location_already_has_data() {
    let (tmp, old, new) = roots();
    // The same base both times, so the two configs are byte-identical.
    seed(&old, "Documents", tmp.path());
    seed(&new, "Documents", tmp.path());
    let before = fs::read(new.join("config.toml")).unwrap();

    let moved = migrate::migrate_storage(&old, &new).unwrap();

    // Every file was already there, so nothing was overwritten; the copies in
    // the old folder are verified and dropped.
    assert_eq!(moved.files, 3);
    assert!(moved.conflicts.is_empty());
    assert!(moved.removed_legacy_root);
    assert_eq!(fs::read(new.join("config.toml")).unwrap(), before);

    // A second run has nothing left to do.
    let again = migrate::migrate_storage(&old, &new).unwrap();
    assert_eq!(again.files, 0);
    assert!(!again.removed_legacy_root);
    assert_eq!(fs::read(new.join("config.toml")).unwrap(), before);
}

#[test]
fn a_partial_move_resumes_without_losing_or_overwriting() {
    let (_tmp, old, new) = roots();
    seed(&old, "Documents", &old);
    // A run that stopped part-way had copied one file already.
    fs::create_dir_all(new.join("state")).unwrap();
    fs::write(new.join("state/documents.json"), "{}").unwrap();

    let moved = migrate::migrate_storage(&old, &new).unwrap();

    assert_eq!(moved.files, 3);
    assert!(moved.conflicts.is_empty());
    assert!(moved.removed_legacy_root);
    assert!(!old.exists());
    assert_eq!(
        fs::read_to_string(new.join("state/documents.json")).unwrap(),
        "{}"
    );
    let config = Config::load(&new.join("config.toml")).unwrap();
    assert_eq!(config.jobs[0].name, "Documents");
}

#[test]
fn a_conflicting_file_is_never_overwritten() {
    let (tmp, old, new) = roots();
    seed(&old, "Documents", &old);
    // The new location holds a different config already.
    fs::create_dir_all(&new).unwrap();
    let other = Config {
        jobs: vec![job("Other", tmp.path())],
        ..Default::default()
    };
    other.save(&new.join("config.toml")).unwrap();
    let before = fs::read(new.join("config.toml")).unwrap();

    let moved = migrate::migrate_storage(&old, &new).unwrap();

    assert_eq!(moved.conflicts, vec![old.join("config.toml")]);
    assert!(!moved.removed_legacy_root);
    assert_eq!(fs::read(new.join("config.toml")).unwrap(), before);
    assert!(old.join("config.toml").exists());
    let config = Config::load(&new.join("config.toml")).unwrap();
    assert_eq!(config.jobs[0].name, "Other");
}
