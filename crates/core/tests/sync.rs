//! End-to-end runs of jobs against real folders.

use std::fs;
use std::path::{Path, PathBuf};

use filetime::FileTime;
use passivesync_core::{
    run_job, ArchivePolicy, CopyMode, Job, Report, RunOptions, SnapshotPolicy, SyncMode, Trigger,
};
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    job: Job,
    state: PathBuf,
}

impl Fixture {
    fn new(mode: SyncMode) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let job = Job {
            name: "test".into(),
            source: root.join("src"),
            destination: root.join("dst"),
            enabled: true,
            mode,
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
        };
        fs::create_dir(&job.source).unwrap();
        fs::create_dir(&job.destination).unwrap();
        Fixture {
            state: root.join("state"),
            job,
            _tmp: tmp,
        }
    }

    fn src(&self, rel: &str) -> PathBuf {
        self.job.source.join(rel)
    }

    fn dst(&self, rel: &str) -> PathBuf {
        self.job.destination.join(rel)
    }

    fn run(&self) -> Report {
        self.run_with(RunOptions::default())
    }

    fn run_forced(&self) -> Report {
        self.run_with(RunOptions {
            force: true,
            ..Default::default()
        })
    }

    fn run_with(&self, options: RunOptions) -> Report {
        let report = run_job(&self.job, &self.state, options).unwrap();
        assert_eq!(report.errors, vec![], "run had failures");
        report
    }
}

/// Writes a file with a set modification time (seconds), so tests do not
/// depend on the clock moving between writes.
fn write(path: PathBuf, content: impl AsRef<[u8]>, mtime: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    filetime::set_file_mtime(&path, FileTime::from_unix_time(mtime, 0)).unwrap();
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}

/// Every archived revision under an archive root, as (relative path, content).
fn archived(archive_root: &Path) -> Vec<(String, String)> {
    let mut found = vec![];
    let Ok(runs) = fs::read_dir(archive_root) else {
        return found;
    };
    for run in runs {
        let run = run.unwrap().path();
        for item in walkdir::WalkDir::new(&run) {
            let item = item.unwrap();
            if item.file_type().is_file() {
                let rel = item.path().strip_prefix(&run).unwrap();
                found.push((
                    rel.to_string_lossy().replace('\\', "/"),
                    fs::read_to_string(item.path()).unwrap(),
                ));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn one_way_copies_updates_and_deletes() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "one", 1000);
    write(f.src("sub/b.txt"), "two", 1000);
    fs::create_dir(f.src("empty")).unwrap();

    let report = f.run();
    assert_eq!(report.files_created, 2);
    assert_eq!(read(f.dst("a.txt")), "one");
    assert_eq!(read(f.dst("sub/b.txt")), "two");
    assert!(f.dst("empty").is_dir());

    // A second run finds nothing to do.
    assert_eq!(f.run().planned, vec![]);

    write(f.src("a.txt"), "one changed", 2000);
    fs::remove_dir_all(f.src("sub")).unwrap();
    let report = f.run();
    assert_eq!((report.files_updated, report.files_deleted), (1, 1));
    assert_eq!(read(f.dst("a.txt")), "one changed");
    assert!(!f.dst("sub").exists());
}

#[test]
fn one_way_puts_back_the_source_version_of_a_file_edited_in_the_destination() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "source", 1000);
    f.run();
    // The destination copy is edited. A backup puts the source version back.
    write(f.dst("a.txt"), "edited in destination", 5000);
    f.run();
    assert_eq!(read(f.dst("a.txt")), "source");
    assert_eq!(read(f.src("a.txt")), "source");
}

#[test]
fn keep_deleted_leaves_extra_destination_files() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.propagate_deletes = false;
    write(f.src("a.txt"), "one", 1000);
    f.run();
    fs::remove_file(f.src("a.txt")).unwrap();
    f.run();
    assert_eq!(read(f.dst("a.txt")), "one");
}

#[test]
fn archive_keeps_overwritten_and_deleted_revisions() {
    for copy in [CopyMode::WholeFile, CopyMode::Delta] {
        let mut f = Fixture::new(SyncMode::OneWay);
        f.job.copy = copy;
        f.job.archive.enabled = true;
        write(f.src("doc.txt"), "v1", 1000);
        write(f.src("old/gone.txt"), "bye", 1000);
        f.run();

        write(f.src("doc.txt"), "v2 longer", 2000);
        fs::remove_file(f.src("old/gone.txt")).unwrap();
        let report = f.run();
        assert_eq!(report.archived, 2);
        assert_eq!(read(f.dst("doc.txt")), "v2 longer");
        assert!(!f.dst("old/gone.txt").exists());
        assert_eq!(
            archived(&f.dst(".passivesync/archive")),
            vec![
                ("doc.txt".to_string(), "v1".to_string()),
                ("old/gone.txt".to_string(), "bye".to_string()),
            ]
        );

        // The archive is not treated as content: nothing more to do, and it
        // is not deleted for being absent from the source.
        assert_eq!(f.run().planned, vec![]);
        assert_eq!(archived(&f.dst(".passivesync/archive")).len(), 2);
    }
}

#[test]
fn archive_can_live_in_its_own_folder() {
    let mut f = Fixture::new(SyncMode::OneWay);
    let archive = f.job.source.parent().unwrap().join("revisions");
    f.job.archive = ArchivePolicy {
        enabled: true,
        path: Some(archive.clone()),
        retention_days: None,
    };
    write(f.src("doc.txt"), "v1", 1000);
    f.run();
    write(f.src("doc.txt"), "v2", 2000);
    f.run();
    assert_eq!(archived(&archive), vec![("doc.txt".into(), "v1".into())]);
    assert!(!f.dst(".passivesync").exists());
}

#[test]
fn old_archive_runs_are_pruned() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.archive = ArchivePolicy {
        enabled: true,
        path: None,
        retention_days: Some(30),
    };
    let archive = f.dst(".passivesync/archive");
    write(archive.join("20200101-000000/old.txt"), "ancient", 1000);
    write(archive.join("not-a-run/keep.txt"), "not ours", 1000);
    write(f.src("a.txt"), "one", 1000);
    f.run();
    assert!(!archive.join("20200101-000000").exists());
    assert!(archive.join("not-a-run/keep.txt").exists());
}

#[test]
fn delta_rewrites_only_changed_blocks() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.copy = CopyMode::Delta;
    let block = passivesync_core::exec::DELTA_BLOCK;
    let mut data: Vec<u8> = (0..block * 8 + 1234).map(|i| (i % 251) as u8).collect();
    write(f.src("big.bin"), &data, 1000);
    let first = f.run();
    assert_eq!(first.bytes_written, data.len() as u64);

    // Change one byte in the third block.
    data[block * 2 + 7] ^= 0xff;
    write(f.src("big.bin"), &data, 2000);
    let report = f.run();
    assert_eq!(report.bytes_copied, data.len() as u64);
    assert_eq!(report.bytes_written, block as u64);
    assert_eq!(fs::read(f.dst("big.bin")).unwrap(), data);

    // Shrinking and growing both end up identical too.
    data.truncate(block * 3 + 10);
    write(f.src("big.bin"), &data, 3000);
    let report = f.run();
    assert_eq!(report.bytes_written, 0, "truncating needs no data written");
    assert_eq!(fs::read(f.dst("big.bin")).unwrap(), data);

    data.extend(std::iter::repeat_n(9u8, block));
    write(f.src("big.bin"), &data, 4000);
    f.run();
    assert_eq!(fs::read(f.dst("big.bin")).unwrap(), data);
}

#[test]
fn verify_checks_every_copy_in_both_copy_modes() {
    for copy in [CopyMode::WholeFile, CopyMode::Delta] {
        let mut f = Fixture::new(SyncMode::OneWay);
        f.job.copy = copy;
        f.job.verify = true;
        write(f.src("a.txt"), "first", 1000);
        write(f.src("b.bin"), vec![7u8; 300_000], 1000);
        let report = f.run();
        assert_eq!(report.verified, 2);

        write(f.src("b.bin"), vec![8u8; 300_000], 2000);
        let report = f.run();
        assert_eq!(report.verified, 1);
        assert!(
            report.summary().contains("1 verified"),
            "{}",
            report.summary()
        );
        assert_eq!(fs::read(f.dst("b.bin")).unwrap(), vec![8u8; 300_000]);
        assert_eq!(f.run().verified, 0, "nothing copied, nothing to verify");
    }

    // Off by default.
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "first", 1000);
    assert_eq!(f.run().verified, 0);
}

#[test]
fn every_copy_is_listed_with_the_version_copied() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "12345", 1000);
    write(f.dst("b.txt"), "123", 2000);
    let mut copies: Vec<_> = f
        .run_forced()
        .transfers
        .into_iter()
        .map(|t| (t.path, t.size, t.mtime_ms))
        .collect();
    copies.sort();
    assert_eq!(
        copies,
        vec![
            ("a.txt".to_string(), 5, 1_000_000),
            ("b.txt".to_string(), 3, 2_000_000)
        ]
    );
}

#[test]
fn excluded_paths_are_left_out() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.exclude = vec!["*.tmp".into(), "cache".into()];
    write(f.src("keep.txt"), "k", 1000);
    write(f.src("skip.tmp"), "s", 1000);
    write(f.src("cache/x.txt"), "x", 1000);
    write(f.dst("already.tmp"), "untouched", 1000);
    f.run();
    assert!(f.dst("keep.txt").exists());
    assert!(!f.dst("skip.tmp").exists());
    assert!(!f.dst("cache").exists());
    assert!(f.dst("already.tmp").exists());
}

#[test]
fn dry_run_changes_nothing() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "one", 1000);
    let options = RunOptions {
        dry_run: true,
        ..Default::default()
    };
    let report = run_job(&f.job, &f.state, options).unwrap();
    assert_eq!(report.planned.len(), 1);
    assert!(!f.dst("a.txt").exists());
}

#[test]
fn one_way_refuses_to_wipe_the_backup_when_the_source_is_empty() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "one", 1000);
    f.run();
    fs::remove_file(f.src("a.txt")).unwrap();

    let error = run_job(&f.job, &f.state, RunOptions::default()).unwrap_err();
    assert!(error.to_string().contains("source is empty"), "{error}");
    assert!(f.dst("a.txt").exists());

    let forced = RunOptions {
        force: true,
        ..Default::default()
    };
    run_job(&f.job, &f.state, forced).unwrap();
    assert!(!f.dst("a.txt").exists());
}

#[test]
fn unreachable_folders_fail_the_run() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.destination = f.job.destination.join("missing/deeper");
    assert!(run_job(&f.job, &f.state, RunOptions::default()).is_err());
    fs::remove_dir(&f.job.source).unwrap();
    assert!(run_job(&f.job, &f.state, RunOptions::default()).is_err());
}

#[test]
fn two_way_carries_changes_in_both_directions() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("from-src.txt"), "s", 1000);
    f.run();
    write(f.dst("from-dst.txt"), "d", 1000);
    write(f.dst("nested/deep.txt"), "deep", 1000);
    f.run();
    assert_eq!(read(f.dst("from-src.txt")), "s");
    assert_eq!(read(f.src("from-dst.txt")), "d");
    assert_eq!(read(f.src("nested/deep.txt")), "deep");
    assert_eq!(f.run().planned, vec![]);

    // An edit on each side to different files.
    write(f.src("from-dst.txt"), "edited at source", 2000);
    write(f.dst("from-src.txt"), "edited at destination", 2000);
    let report = f.run();
    assert_eq!(report.files_updated, 2);
    assert_eq!(report.conflicts, Vec::<String>::new());
    assert_eq!(read(f.dst("from-dst.txt")), "edited at source");
    assert_eq!(read(f.src("from-src.txt")), "edited at destination");

    // An older file replacing a newer one still counts as a change.
    write(f.dst("from-src.txt"), "restored old copy", 500);
    f.run();
    assert_eq!(read(f.src("from-src.txt")), "restored old copy");
}

#[test]
fn two_way_carries_deletes_and_an_edit_beats_a_delete() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.src("b.txt"), "b", 1000);
    write(f.src("dir/c.txt"), "c", 1000);
    write(f.src("stay.txt"), "stay", 1000);
    f.run();

    fs::remove_file(f.dst("a.txt")).unwrap(); // deleted at destination
    fs::remove_dir_all(f.src("dir")).unwrap(); // folder deleted at source
    fs::remove_file(f.src("b.txt")).unwrap(); // deleted at source...
    write(f.dst("b.txt"), "b edited", 2000); // ...but edited at destination
    let report = f.run();
    assert!(!f.src("a.txt").exists());
    assert!(!f.dst("dir").exists());
    assert_eq!(read(f.src("b.txt")), "b edited");
    assert_eq!(report.files_deleted, 2);
    assert_eq!(f.run().planned, vec![]);
}

#[test]
fn two_way_conflict_keeps_both_versions() {
    // Without the archive the losing version is saved beside the file.
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("doc.txt"), "base", 1000);
    f.run();
    write(f.src("doc.txt"), "source edit", 2000);
    write(f.dst("doc.txt"), "destination edit, newer", 3000);
    let report = f.run();
    assert_eq!(report.conflicts, vec!["doc.txt".to_string()]);
    assert_eq!(read(f.src("doc.txt")), "destination edit, newer");
    assert_eq!(read(f.dst("doc.txt")), "destination edit, newer");
    let saved: Vec<_> = fs::read_dir(&f.job.source)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("doc (conflict "))
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(read(f.src(&saved[0])), "source edit");
    // The saved copy then syncs like any new file, and things settle.
    f.run();
    assert_eq!(read(f.dst(&saved[0])), "source edit");
    assert_eq!(f.run().planned, vec![]);

    // With the archive on, the losing version goes there instead.
    let mut f = Fixture::new(SyncMode::TwoWay);
    f.job.archive.enabled = true;
    write(f.src("doc.txt"), "base", 1000);
    f.run();
    write(f.src("doc.txt"), "source edit, newer", 3000);
    write(f.dst("doc.txt"), "destination edit", 2000);
    f.run();
    assert_eq!(read(f.dst("doc.txt")), "source edit, newer");
    assert_eq!(
        archived(&f.dst(".passivesync/archive")),
        vec![("doc.txt".to_string(), "destination edit".to_string())]
    );
}

#[test]
fn a_new_two_way_job_refuses_to_start_when_both_folders_have_files() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.dst("b.txt"), "b", 1000);
    let error = run_job(&f.job, &f.state, RunOptions::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("both folders already have files"),
        "{error}"
    );
    assert!(
        error.to_string().ends_with("run with force to go ahead"),
        "{error}"
    );
    assert!(
        !f.src("b.txt").exists() && !f.dst("a.txt").exists(),
        "nothing copied"
    );
    assert!(!passivesync_core::state::State::file(&f.state, &f.job.name).exists());

    // Emptying one side lets it start.
    fs::remove_file(f.dst("b.txt")).unwrap();
    f.run();
    assert_eq!(read(f.dst("a.txt")), "a");
}

#[test]
fn a_new_two_way_job_counts_a_side_with_only_folders_as_empty() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    fs::create_dir_all(f.dst("empty/inside")).unwrap();
    f.run();
    assert!(f.dst("a.txt").exists());
    assert!(f.src("empty/inside").is_dir());
}

#[test]
fn a_two_way_job_pointed_at_other_folders_starts_over() {
    let mut f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.src("b.txt"), "b", 1000);
    f.run();

    // A new destination that already holds a file. The old record says
    // a.txt and b.txt were in the destination, so trusting it would
    // delete them from the source.
    f.job.destination = f.job.destination.with_file_name("dst2");
    write(f.dst("other.txt"), "other", 1000);
    let error = run_job(&f.job, &f.state, RunOptions::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("both folders already have files"),
        "{error}"
    );

    let report = f.run_forced();
    assert_eq!(report.files_deleted, 0);
    assert!(f.src("a.txt").exists() && f.src("b.txt").exists());
    assert!(f.src("other.txt").exists() && f.dst("a.txt").exists());
}

#[test]
fn a_two_way_record_from_before_folders_were_kept_is_still_trusted() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    f.run();
    let file = passivesync_core::state::State::file(&f.state, &f.job.name);
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(record.as_object_mut().unwrap().remove("folders").is_some());
    fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();

    write(f.dst("b.txt"), "b", 1000);
    f.run();
    assert!(f.src("b.txt").exists());
}

#[test]
fn a_one_way_job_switched_to_two_way_changes_over() {
    let mut f = Fixture::new(SyncMode::OneWay);
    write(f.src("same.txt"), "same", 1000);
    write(f.src("edited.txt"), "original", 1000);
    write(f.src("gone.txt"), "gone", 1000);
    write(f.src("dir/deep.txt"), "deep", 1000);
    f.run();

    // Switched over, after changes on both sides since that run.
    f.job.mode = SyncMode::TwoWay;
    let setup = passivesync_core::engine::check_two_way_setup(&f.job, &f.state);
    assert!(setup.is_ok(), "{setup:?}");
    write(f.dst("edited.txt"), "edited in destination", 2000);
    fs::remove_file(f.src("gone.txt")).unwrap();
    write(f.src("new-src.txt"), "s", 2000);
    write(f.dst("new-dst.txt"), "d", 2000);

    let report = f.run();
    // The source wins where they differ, and the other copy is kept.
    assert_eq!(read(f.dst("edited.txt")), "original");
    assert_eq!(report.conflicts, vec!["edited.txt".to_string()]);
    let kept: Vec<_> = fs::read_dir(&f.job.destination)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("edited (conflict "))
        .collect();
    assert_eq!(kept.len(), 1, "destination's copy kept beside the file");
    // Nothing is deleted. A file on one side only goes to the other.
    assert_eq!(report.files_deleted, 0);
    assert_eq!(read(f.src("gone.txt")), "gone");
    assert_eq!(read(f.src("new-dst.txt")), "d");
    assert_eq!(read(f.dst("new-src.txt")), "s");

    // From here on it is an ordinary two-way job, deletes included.
    assert_eq!(f.run().planned.len(), 1, "the kept copy goes across");
    assert_eq!(f.run().planned, vec![]);
    fs::remove_file(f.dst("same.txt")).unwrap();
    f.run();
    assert!(!f.src("same.txt").exists());
}

#[test]
fn a_one_way_job_that_never_ran_cannot_switch_with_both_folders_full() {
    let mut f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.dst("b.txt"), "b", 1000);
    f.job.mode = SyncMode::TwoWay;
    assert!(passivesync_core::engine::check_two_way_setup(&f.job, &f.state).is_err());
    assert!(run_job(&f.job, &f.state, RunOptions::default()).is_err());
}

#[test]
fn two_way_setup_needs_one_empty_folder() {
    use passivesync_core::engine::check_two_way_setup;
    let mut f = Fixture::new(SyncMode::TwoWay);
    assert!(check_two_way_setup(&f.job, &f.state).is_ok(), "both empty");
    write(f.src("a.txt"), "a", 1000);
    assert!(
        check_two_way_setup(&f.job, &f.state).is_ok(),
        "destination empty"
    );
    write(f.dst("b.txt"), "b", 1000);
    let error = check_two_way_setup(&f.job, &f.state).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("both folders already have files"),
        "{error}"
    );

    // Only files the job syncs count.
    f.job.exclude = vec!["b.txt".into()];
    assert!(
        check_two_way_setup(&f.job, &f.state).is_ok(),
        "excluded file"
    );
    f.job.exclude = vec![];

    // A folder that cannot be reached is left for the first run to check.
    let real = f.job.destination.clone();
    f.job.destination = real.with_file_name("not-there");
    assert!(
        check_two_way_setup(&f.job, &f.state).is_ok(),
        "missing folder"
    );
    f.job.destination = real;

    // One-way jobs, and two-way jobs that have synced these folders, are fine.
    f.job.mode = SyncMode::OneWay;
    assert!(check_two_way_setup(&f.job, &f.state).is_ok(), "one-way");
    f.job.mode = SyncMode::TwoWay;
    fs::remove_file(f.dst("b.txt")).unwrap();
    f.run();
    write(f.dst("b.txt"), "b", 1000);
    assert!(
        check_two_way_setup(&f.job, &f.state).is_ok(),
        "synced before"
    );
}

#[test]
fn two_way_first_run_with_different_files_is_a_conflict_not_a_loss() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("doc.txt"), "source version", 1000);
    write(f.dst("doc.txt"), "destination version", 2000);
    let report = f.run_forced();
    assert_eq!(report.conflicts.len(), 1);
    let names: Vec<_> = fs::read_dir(&f.job.source).unwrap().collect();
    assert_eq!(names.len(), 2, "winner and the saved loser");
}

#[test]
fn two_way_refuses_when_one_side_empties() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    f.run();
    // The destination share drops out and shows as an empty folder.
    fs::remove_file(f.dst("a.txt")).unwrap();
    let error = run_job(&f.job, &f.state, RunOptions::default()).unwrap_err();
    assert!(
        error.to_string().contains("one side is now empty"),
        "{error}"
    );
    assert!(f.src("a.txt").exists());
}

#[test]
fn two_way_without_deletes_restores_the_file() {
    let mut f = Fixture::new(SyncMode::TwoWay);
    f.job.propagate_deletes = false;
    write(f.src("a.txt"), "a", 1000);
    write(f.src("b.txt"), "b", 1000);
    f.run();
    fs::remove_file(f.dst("a.txt")).unwrap();
    f.run();
    assert_eq!(read(f.dst("a.txt")), "a");
    assert_eq!(read(f.src("a.txt")), "a");
}

#[test]
fn file_against_folder_is_skipped_and_reported() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("thing"), "a file", 1000);
    fs::create_dir(f.dst("thing")).unwrap();
    let report = f.run();
    assert_eq!(report.skipped.len(), 1);
    assert!(f.dst("thing").is_dir());
}

// ---------------------------------------------------- destination snapshot

fn snapshot_fixture() -> Fixture {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.snapshot.enabled = true;
    write(f.src("top.txt"), "top", 1000);
    write(f.src("deep/a.txt"), "a", 1000);
    write(f.src("deep/b.txt"), "b", 1000);
    let first = f.run();
    assert!(!first.used_snapshot, "the first run has nothing to go on");
    f
}

fn full_scan() -> RunOptions {
    RunOptions {
        full_scan: true,
        ..Default::default()
    }
}

#[test]
fn snapshot_stands_in_for_walking_the_destination() {
    let f = snapshot_fixture();

    // Changes in the source are carried over without a walk.
    write(f.src("deep/a.txt"), "a changed", 2000);
    write(f.src("deep/new/c.txt"), "c", 2000);
    fs::remove_file(f.src("deep/b.txt")).unwrap();
    let report = f.run();
    assert!(report.used_snapshot);
    assert_eq!(
        fs::read_to_string(f.dst("deep/a.txt")).unwrap(),
        "a changed"
    );
    assert_eq!(fs::read_to_string(f.dst("deep/new/c.txt")).unwrap(), "c");
    assert!(!f.dst("deep/b.txt").exists());

    // The snapshot took those changes in: nothing is left to do.
    let report = f.run();
    assert!(report.used_snapshot);
    assert_eq!(report.planned, vec![]);

    // The price: a change made to the destination behind the job's back,
    // below the top level, is not seen until the next full walk.
    fs::remove_file(f.dst("deep/a.txt")).unwrap();
    let report = f.run();
    assert!(report.used_snapshot);
    assert!(!f.dst("deep/a.txt").exists());

    // A run that asks for a full walk, as one started by hand does, sees it.
    let report = run_job(&f.job, &f.state, full_scan()).unwrap();
    assert!(!report.used_snapshot);
    assert_eq!(
        fs::read_to_string(f.dst("deep/a.txt")).unwrap(),
        "a changed"
    );
    assert!(f.run().used_snapshot, "and the walk renews the snapshot");
}

#[test]
fn snapshot_is_dropped_when_the_top_of_the_destination_changed() {
    let f = snapshot_fixture();
    assert!(f.run().used_snapshot);

    // Something removed at the top level, as when a drive is wiped.
    fs::remove_file(f.dst("top.txt")).unwrap();
    let report = f.run();
    assert!(!report.used_snapshot);
    assert!(f.dst("top.txt").exists());

    // Something added there.
    assert!(f.run().used_snapshot);
    write(f.dst("stray.txt"), "stray", 1000);
    let report = f.run();
    assert!(!report.used_snapshot);
    assert!(!f.dst("stray.txt").exists());
}

#[test]
fn snapshot_is_not_trusted_when_stale_or_made_for_other_settings() {
    let mut f = snapshot_fixture();
    let file = passivesync_core::snapshot::file(&f.state, &f.job.name);
    assert!(f.run().used_snapshot);

    // Older than the job allows.
    let text = fs::read_to_string(&file).unwrap();
    let start = text.find("\"scanned_at\":").expect("has a time") + 13;
    let end = start + text[start..].find(',').unwrap();
    fs::write(&file, format!("{}1000{}", &text[..start], &text[end..])).unwrap();
    assert!(!f.run().used_snapshot);
    assert!(f.run().used_snapshot, "the walk renewed it");

    // The job now leaves different things out.
    f.job.exclude = vec!["*.tmp".into()];
    assert!(!f.run().used_snapshot);
    assert!(f.run().used_snapshot);

    // A file that is not a snapshot at all.
    fs::write(&file, "not json").unwrap();
    assert!(!f.run().used_snapshot);

    // Turning the option off removes the file, so it cannot be picked up
    // out of date if the option is turned on again.
    f.job.snapshot.enabled = false;
    assert!(!f.run().used_snapshot);
    assert!(!file.exists());

    // Two-way jobs never use one.
    f.job.snapshot.enabled = true;
    f.job.mode = SyncMode::TwoWay;
    assert!(!f.run().used_snapshot);
    assert!(!f.run().used_snapshot);
}

#[test]
fn a_run_with_failures_walks_the_destination_next_time() {
    let f = snapshot_fixture();
    // Put a folder where the job expects a file, so the copy cannot land.
    fs::remove_file(f.dst("deep/a.txt")).unwrap();
    write(f.dst("deep/a.txt/in-the-way.txt"), "x", 1000);
    write(f.src("deep/a.txt"), "a changed", 2000);

    let report = run_job(&f.job, &f.state, RunOptions::default()).unwrap();
    assert!(report.used_snapshot);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);

    let report = run_job(&f.job, &f.state, RunOptions::default()).unwrap();
    assert!(
        !report.used_snapshot,
        "after a failure the destination is walked"
    );
}

// ------------------------------------------------------------ shadow copy

/// A file another program holds open for itself alone is copied through a
/// shadow copy. This needs administrator rights, so it only insists on a
/// result where `PASSIVESYNC_REQUIRE_VSS` says the rights are there.
#[cfg(windows)]
#[test]
fn a_file_locked_by_another_program_is_copied_through_a_shadow_copy() {
    use std::os::windows::fs::OpenOptionsExt;

    let mut f = Fixture::new(SyncMode::OneWay);
    write(f.src("free.txt"), "free", 1000);
    write(f.src("locked.db"), "held by another program", 1000);
    // Share mode 0: nobody else may open the file while this handle lives.
    let _held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(f.src("locked.db"))
        .unwrap();

    // Without the option the file fails, and says why.
    let report = run_job(&f.job, &f.state, RunOptions::default()).unwrap();
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(f.dst("free.txt").exists());
    assert!(!f.dst("locked.db").exists());

    f.job.shadow_copy = true;
    let report = run_job(&f.job, &f.state, RunOptions::default()).unwrap();
    if std::env::var_os("PASSIVESYNC_REQUIRE_VSS").is_none() && !report.errors.is_empty() {
        let why = &report.errors[0].1;
        assert!(why.contains("shadow copy could not be used"), "{why}");
        eprintln!("skipping the rest: {why}");
        return;
    }
    assert_eq!(report.errors, vec![], "the shadow copy should have worked");
    assert_eq!(report.shadow_copied, 1);
    assert_eq!(
        fs::read_to_string(f.dst("locked.db")).unwrap(),
        "held by another program"
    );
}

#[test]
fn a_run_reports_its_progress() {
    use passivesync_core::{run_job_with, Phase, Progress};
    use std::cell::RefCell;

    let f = Fixture::new(SyncMode::OneWay);
    // Large enough to be copied in pieces, so progress moves within the file.
    write(f.src("big.bin"), vec![7u8; 20 * 1024 * 1024], 1_000);
    write(f.src("notes/a.txt"), "a", 1_000);
    write(f.dst("gone.txt"), "old", 1_000);

    let seen: RefCell<Vec<Progress>> = RefCell::default();
    let report = run_job_with(&f.job, &f.state, RunOptions::default(), &|p| {
        seen.borrow_mut().push(p.clone())
    })
    .unwrap();
    assert_eq!(report.errors, vec![]);
    assert_eq!(fs::read(f.dst("big.bin")).unwrap().len(), 20 * 1024 * 1024);

    let seen = seen.into_inner();
    assert_eq!(seen[0], Progress::scanning());
    let last = seen.last().unwrap();
    assert_eq!(
        (last.phase, last.percent, &last.current),
        (Phase::Syncing, 100, &None)
    );
    assert_eq!(last.done, last.total);
    assert!(last.total >= 3, "{last:?}");
    // It never goes backwards, and names what it is working on. Which
    // steps in between get reported depends on how fast the disk is.
    assert!(seen
        .windows(2)
        .all(|pair| pair[0].percent <= pair[1].percent));
    assert!(seen.iter().any(|p| p.current.is_some()), "{seen:?}");

    // A preview changes nothing and reports nothing.
    write(f.src("more.txt"), "m", 2_000);
    let quiet = RefCell::new(0);
    let dry = RunOptions {
        dry_run: true,
        ..RunOptions::default()
    };
    run_job_with(&f.job, &f.state, dry, &|_| *quiet.borrow_mut() += 1).unwrap();
    assert_eq!(*quiet.borrow(), 0);
}

#[test]
fn a_run_is_broken_down_by_subfolder() {
    use passivesync_core::joblog::Entry;

    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("top.txt"), "t", 1_000);
    write(f.src("Photos/2024/a.jpg"), "a", 1_000);
    write(f.src("Photos/b.jpg"), "b", 1_000);
    write(f.src("Music/c.mp3"), "c", 1_000);
    write(f.dst("Old/gone.txt"), "x", 1_000);
    write(f.dst("Music/stale.mp3"), "s", 1_000);
    write(f.dst("Photos/b.jpg"), "old", 900);
    let report = f.run();

    let (entry, _) = Entry::from_run("test", &Ok(report));
    assert_eq!(
        entry.folders,
        vec![
            "(top folder): 1 created",
            "Music: 1 created, 1 deleted",
            "Old: 2 deleted",
            "Photos: 2 created, 1 updated",
        ]
    );

    // A run with nothing to do lists no folders.
    let (quiet, _) = Entry::from_run("test", &Ok(f.run()));
    assert!(quiet.folders.is_empty());
}

#[test]
fn files_already_in_place_are_not_copied_on_the_first_run() {
    let f = Fixture::new(SyncMode::OneWay);
    // Copied earlier by some other means that did not keep the times.
    write(f.src("same.txt"), "same contents", 1_000);
    write(f.dst("same.txt"), "same contents", 50_000);
    // Same size, different contents: must still be copied.
    write(f.src("edited.txt"), "version two", 1_000);
    write(f.dst("edited.txt"), "version one", 50_000);

    let report = f.run();
    assert_eq!(report.matched_by_content, 1);
    assert_eq!(report.files_updated, 1);
    assert_eq!(read(f.dst("edited.txt")), "version two");
    // The matching copy now carries the source's time, so it stays matched.
    let mtime = |p: PathBuf| FileTime::from_last_modification_time(&fs::metadata(p).unwrap());
    assert_eq!(mtime(f.dst("same.txt")), mtime(f.src("same.txt")));
    assert!(report.summary().contains("1 already matched"));

    // Later runs trust times again, unless the job compares contents.
    write(f.dst("same.txt"), "same contents", 90_000);
    assert_eq!(f.run().files_updated, 1);
}

#[test]
fn a_new_two_way_job_does_not_call_matching_files_conflicts() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "same", 1_000);
    write(f.dst("a.txt"), "same", 9_000);
    let report = f.run_forced();
    assert_eq!(report.matched_by_content, 1);
    assert!(report.conflicts.is_empty());
    assert_eq!(report.changes(), 0);
}

#[test]
fn compare_contents_keeps_checking_after_the_first_run() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.compare_contents = true;
    write(f.src("a.txt"), "abc", 1_000);
    f.run();
    write(f.dst("a.txt"), "abc", 70_000);
    let report = f.run();
    assert_eq!((report.matched_by_content, report.files_updated), (1, 0));
}

#[test]
fn include_patterns_sync_only_matching_files() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.include = vec!["*.pdf".into()];
    write(f.src("Invoices/2024/jan.pdf"), "pdf", 1_000);
    write(f.src("Invoices/2024/notes.txt"), "txt", 1_000);
    write(f.src("Photos/a.jpg"), "jpg", 1_000);
    write(f.src("top.pdf"), "pdf", 1_000);
    f.run();
    assert!(f.dst("Invoices/2024/jan.pdf").exists());
    assert!(f.dst("top.pdf").exists());
    assert!(!f.dst("Invoices/2024/notes.txt").exists());
    // No bare folders for files that were left out.
    assert!(!f.dst("Photos").exists());
}

#[test]
fn the_deletion_limit_stops_a_run_that_would_delete_too_much() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.max_delete_percent = Some(50);
    for n in 0..20 {
        write(f.src(&format!("f{n}.txt")), "x", 1_000);
    }
    f.run();
    for n in 0..15 {
        fs::remove_file(f.src(&format!("f{n}.txt"))).unwrap();
    }
    let error = run_job(&f.job, &f.state, RunOptions::default()).unwrap_err();
    assert!(
        format!("{error}").contains("delete 15 of the 20 files in the destination"),
        "{error}"
    );
    assert!(f.dst("f0.txt").exists());
    // Forcing goes ahead.
    let forced = RunOptions {
        force: true,
        ..RunOptions::default()
    };
    assert_eq!(run_job(&f.job, &f.state, forced).unwrap().files_deleted, 15);
}
