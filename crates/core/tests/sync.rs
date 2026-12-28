//! End-to-end runs of jobs against real folders.

use std::fs;
use std::path::{Path, PathBuf};

use filetime::FileTime;
use tempfile::TempDir;
use twinkeep_core::{
    run_job, ArchivePolicy, CopyMode, Job, Report, RunOptions, SnapshotPolicy, SyncMode, Trigger,
};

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
            archived(&f.dst(".twinkeep/archive")),
            vec![
                ("doc.txt".to_string(), "v1".to_string()),
                ("old/gone.txt".to_string(), "bye".to_string()),
            ]
        );

        // The archive is not treated as content: nothing more to do, and it
        // is not deleted for being absent from the source.
        assert_eq!(f.run().planned, vec![]);
        assert_eq!(archived(&f.dst(".twinkeep/archive")).len(), 2);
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
    assert!(!f.dst(".twinkeep").exists());
}

#[test]
fn old_archive_runs_are_pruned() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.archive = ArchivePolicy {
        enabled: true,
        path: None,
        retention_days: Some(30),
    };
    let archive = f.dst(".twinkeep/archive");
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
    let block = twinkeep_core::exec::DELTA_BLOCK;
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
        archived(&f.dst(".twinkeep/archive")),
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
    assert!(!twinkeep_core::state::State::file(&f.state, &f.job.name).exists());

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
    let file = twinkeep_core::state::State::file(&f.state, &f.job.name);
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
    let setup = twinkeep_core::engine::check_two_way_setup(&f.job, &f.state);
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
    assert!(twinkeep_core::engine::check_two_way_setup(&f.job, &f.state).is_err());
    assert!(run_job(&f.job, &f.state, RunOptions::default()).is_err());
}

#[test]
fn two_way_setup_needs_one_empty_folder() {
    use twinkeep_core::engine::check_two_way_setup;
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
    let file = twinkeep_core::snapshot::file(&f.state, &f.job.name);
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

#[test]
fn a_run_reports_its_progress() {
    use std::cell::RefCell;
    use twinkeep_core::{run_job_with, Phase, Progress};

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
    use twinkeep_core::joblog::Entry;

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

// ------------------------------------------- interrupted and crowded runs

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// C1. The panic stands in for the process being killed part way.
#[test]
fn an_interrupted_delta_copy_reaches_neither_side() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use twinkeep_core::{run_job_with, Phase};

    let mut f = Fixture::new(SyncMode::TwoWay);
    f.job.copy = CopyMode::Delta;
    let len = twinkeep_core::exec::DELTA_BLOCK * 16;
    let (old, new) = (vec![b'A'; len], vec![b'B'; len]);
    write(f.src("big.bin"), &old, 1000);
    f.run();
    write(f.src("big.bin"), &new, 2000);

    // About a quarter of a second per block, so progress is reported.
    f.job.bandwidth_limit_kbps = Some(500);
    let died = catch_unwind(AssertUnwindSafe(|| {
        run_job_with(&f.job, &f.state, RunOptions::default(), &|p| {
            if p.phase == Phase::Syncing && p.percent > 0 {
                panic!("killed part way");
            }
        })
    }));
    assert!(died.is_err(), "the run was not interrupted");
    let left = fs::read(f.dst("big.bin")).unwrap();
    assert!(left == old, "the destination was left half updated");

    f.job.bandwidth_limit_kbps = None;
    let report = f.run();
    assert_eq!(report.conflicts, Vec::<String>::new());
    assert!(fs::read(f.src("big.bin")).unwrap() == new, "source damaged");
    assert!(fs::read(f.dst("big.bin")).unwrap() == new, "not updated");
}

/// H1.
#[test]
fn two_way_refuses_when_a_side_was_replaced() {
    for count in [3, 30] {
        let f = Fixture::new(SyncMode::TwoWay);
        for n in 0..count {
            write(f.src(&format!("f{n}.txt")), "x", 1000);
        }
        f.run();
        // Another drive turns up in the same place.
        fs::remove_dir_all(&f.job.destination).unwrap();
        write(f.dst("unrelated.txt"), "u", 1000);

        for dry_run in [true, false] {
            let options = RunOptions {
                dry_run,
                ..Default::default()
            };
            let error = run_job(&f.job, &f.state, options)
                .expect_err("ran against a different folder")
                .to_string();
            assert!(error.contains("the destination has only 0 of"), "{error}");
            assert!(error.ends_with("run with force to go ahead"), "{error}");
        }
        assert_eq!(names_in(&f.job.source).len(), count);
    }
}

/// Runs the job, calling `during` as it starts on `a.txt`, its first copy.
fn run_while(f: &Fixture, during: impl Fn()) -> Report {
    use twinkeep_core::run_job_with;
    let report = run_job_with(&f.job, &f.state, RunOptions::default(), &|p| {
        if p.current.as_deref() == Some("a.txt") {
            during();
        }
    })
    .unwrap();
    assert_eq!(report.errors, vec![]);
    report
}

/// H2.
#[test]
fn a_file_edited_during_the_run_is_not_overwritten() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("z.txt"), "base", 1000);
    f.run();
    write(f.src("a.txt"), "first in line", 2000);
    write(f.src("z.txt"), "source edit", 2000);
    let report = run_while(&f, || write(f.dst("z.txt"), "destination edit", 5000));
    assert_eq!(read(f.dst("z.txt")), "destination edit");
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
    assert_eq!(report.skipped[0].0, "z.txt");

    // The next run sees both edits, and keeps both.
    let report = f.run();
    assert_eq!(report.conflicts, vec!["z.txt".to_string()]);
    assert_eq!(read(f.src("z.txt")), "destination edit");
    let kept: Vec<_> = names_in(&f.job.source)
        .into_iter()
        .filter(|name| name.starts_with("z (conflict "))
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(read(f.src(&kept[0])), "source edit");
}

/// H2, deletions.
#[test]
fn a_file_edited_during_the_run_is_not_deleted() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("gone.txt"), "base", 1000);
    write(f.src("stay.txt"), "stay", 1000);
    f.run();
    write(f.src("a.txt"), "first in line", 2000);
    fs::remove_file(f.src("gone.txt")).unwrap();
    run_while(&f, || write(f.dst("gone.txt"), "edited since", 5000));
    assert!(f.dst("gone.txt").exists(), "the edit was deleted");
    f.run();
    assert_eq!(read(f.src("gone.txt")), "edited since");
}

/// H2, and how H6 finds two names that are one file on the target.
#[test]
fn a_file_that_appears_during_the_run_is_not_overwritten() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "first in line", 1000);
    write(f.src("b.txt"), "from source", 1000);
    let report = run_while(&f, || write(f.dst("b.txt"), "made meanwhile", 5000));
    assert_eq!(read(f.dst("b.txt")), "made meanwhile");
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
}

/// H3. A second handle conflicts just as another process would.
#[test]
fn a_run_holds_a_lock_other_processes_can_see() {
    use std::cell::Cell;
    use std::time::Duration;
    use twinkeep_core::{run_job_with, Phase};

    let f = Fixture::new(SyncMode::OneWay);
    let open = || {
        fs::create_dir_all(&f.state).unwrap();
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(f.state.join("test.lock"))
            .unwrap()
    };

    // Held while the run works, and let go afterwards.
    write(f.src("a.txt"), "a", 1000);
    let (looked, free) = (Cell::new(false), Cell::new(false));
    run_job_with(&f.job, &f.state, RunOptions::default(), &|p| {
        if p.phase == Phase::Syncing {
            looked.set(true);
            free.set(free.get() || open().try_lock().is_ok());
        }
    })
    .unwrap();
    assert!(looked.get());
    assert!(!free.get(), "another process could have run the job too");
    assert!(open().try_lock().is_ok(), "the lock was not let go");

    // A run waits while someone else holds it.
    write(f.src("b.txt"), "b", 1000);
    let held = open();
    held.lock().unwrap();
    let ran_early = std::thread::scope(|scope| {
        let run = scope.spawn(|| run_job(&f.job, &f.state, RunOptions::default()).unwrap());
        std::thread::sleep(Duration::from_millis(500));
        let ran_early = f.dst("b.txt").exists();
        drop(held);
        run.join().unwrap();
        ran_early
    });
    assert!(!ran_early, "the run did not wait");
    assert!(f.dst("b.txt").exists());
}

/// H3. The name every run used to share.
#[test]
fn a_temporary_file_of_another_run_is_left_alone() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.dst(".a.txt.tktmp"), "another run's", 1000);
    f.run();
    assert_eq!(read(f.dst("a.txt")), "a");
    assert_eq!(names_in(&f.job.destination), [".a.txt.tktmp", "a.txt"]);
    assert_eq!(read(f.dst(".a.txt.tktmp")), "another run's");
}

/// H4.
#[cfg(unix)]
#[test]
fn symlinks_in_a_target_are_not_followed() {
    use std::os::unix::fs::symlink;
    let outside = |f: &Fixture| f.job.source.parent().unwrap().join("outside");
    let skipped = |report: &Report, path: &str| report.skipped.iter().any(|(p, _)| p == path);

    // A linked folder in the destination.
    let f = Fixture::new(SyncMode::OneWay);
    write(outside(&f).join("f.txt"), "precious", 500);
    symlink(outside(&f), f.dst("d")).unwrap();
    write(f.src("d/f.txt"), "from source", 1000);
    write(f.src("d/new.txt"), "from source", 1000);
    let report = f.run();
    assert_eq!(read(outside(&f).join("f.txt")), "precious");
    assert!(!outside(&f).join("new.txt").exists());
    assert!(skipped(&report, "d/f.txt"), "{:?}", report.skipped);

    // A linked file, with delta copies.
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.copy = CopyMode::Delta;
    write(outside(&f).join("f.txt"), "precious", 500);
    symlink(outside(&f).join("f.txt"), f.dst("f.txt")).unwrap();
    write(f.src("f.txt"), "from source", 1000);
    let report = f.run();
    assert_eq!(read(outside(&f).join("f.txt")), "precious");
    assert!(skipped(&report, "f.txt"), "{:?}", report.skipped);

    // The source of a two-way job is a target too.
    let f = Fixture::new(SyncMode::TwoWay);
    write(outside(&f).join("f.txt"), "precious", 500);
    symlink(outside(&f), f.src("d")).unwrap();
    write(f.dst("d/f.txt"), "from destination", 1000);
    let report = f.run();
    assert_eq!(read(outside(&f).join("f.txt")), "precious");
    assert!(skipped(&report, "d/f.txt"), "{:?}", report.skipped);
}

/// H6. On a file system that ignores case the delete would remove the file
/// just written. No such file system is needed to see it in the plan.
#[test]
fn a_plan_never_writes_and_deletes_names_differing_only_by_case() {
    use twinkeep_core::plan::{one_way, Action};
    use twinkeep_core::scan::{Entry, Tree};

    let entry = |is_dir| Entry {
        is_dir,
        size: 1,
        mtime_ms: 1_000_000,
    };
    let tree = |dir: &str, file: &str| -> Tree {
        [
            (dir.to_string(), entry(true)),
            (format!("{dir}/{file}"), entry(false)),
        ]
        .into()
    };
    let plan = one_way(&tree("photos", "A.txt"), &tree("Photos", "a.txt"), true);
    let deletes: Vec<_> = plan
        .actions
        .iter()
        .filter(|a| matches!(a, Action::Delete { .. }))
        .collect();
    assert!(deletes.is_empty(), "{deletes:?}");
    assert_eq!(plan.skipped.len(), 2, "{:?}", plan.skipped);
}

/// H6.
#[test]
fn a_case_only_rename_is_carried_over_as_a_rename() {
    // One-way: a file, and a folder with a file also renamed inside it.
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.src("Photos/one.jpg"), "1", 1000);
    write(f.src("Photos/two.jpg"), "2", 1000);
    f.run();
    fs::rename(f.src("a.txt"), f.src("A.txt")).unwrap();
    fs::rename(f.src("Photos"), f.src("photos")).unwrap();
    fs::rename(f.src("photos/one.jpg"), f.src("photos/ONE.jpg")).unwrap();
    let report = f.run();
    assert_eq!(report.planned, vec![], "nothing to copy or delete");
    assert_eq!(names_in(&f.job.destination), ["A.txt", "photos"]);
    assert_eq!(names_in(&f.dst("photos")), ["ONE.jpg", "two.jpg"]);

    // Two-way, renamed on either side, one of them edited as well.
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src("a.txt"), "a", 1000);
    write(f.src("b.txt"), "b", 1000);
    f.run();
    fs::rename(f.src("a.txt"), f.src("A.txt")).unwrap();
    write(f.src("A.txt"), "a edited", 2000);
    fs::rename(f.dst("b.txt"), f.dst("B.txt")).unwrap();
    let report = f.run();
    assert_eq!((report.files_updated, report.files_deleted), (1, 0));
    assert_eq!(report.conflicts, Vec::<String>::new());
    for side in [&f.job.source, &f.job.destination] {
        assert_eq!(names_in(side), ["A.txt", "B.txt"]);
        assert_eq!(read(side.join("A.txt")), "a edited");
    }
    assert_eq!(f.run().planned, vec![], "the record has the new names");
}

/// H6. Where case is ignored, a run whose case rename was refused finds the
/// old files under the new names as well. The picture it leaves then lists
/// them twice, and the next run would delete "one" of the two.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_case_rename_leaves_no_trusted_snapshot() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.snapshot.enabled = true;
    write(f.src("data/Photos/one.jpg"), "1", 1000);
    f.run();
    fs::rename(f.src("data/Photos"), f.src("data/photos")).unwrap();
    // A folder the snapshot does not know of has the new name, so the
    // rename is refused without anything failing.
    fs::create_dir(f.dst("data/photos")).unwrap();
    assert!(f.run().used_snapshot);

    assert!(!f.run().used_snapshot, "the destination is walked");
    assert_eq!(read(f.dst("data/photos/one.jpg")), "1");
    assert!(f.run().used_snapshot, "and the walk renews the snapshot");
}

/// Guard for H6: two such names are two files where the system says so.
#[cfg(target_os = "linux")]
#[test]
fn names_differing_only_by_case_still_sync_where_they_can() {
    let f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "small", 1000);
    write(f.src("A.txt"), "capital", 1000);
    f.run();
    assert_eq!(read(f.dst("a.txt")), "small");
    assert_eq!(read(f.dst("A.txt")), "capital");
    fs::remove_file(f.src("a.txt")).unwrap();
    f.run();
    assert_eq!(names_in(&f.job.destination), ["A.txt"]);
}

/// A destination inside the source is refused however the path is written.
#[test]
fn a_destination_inside_the_source_is_refused_through_dots_and_links() {
    let mut f = Fixture::new(SyncMode::OneWay);
    let root = f.job.source.parent().unwrap().to_path_buf();
    f.job.destination = root.join("dst").join("..").join("src").join("inner");
    assert!(f.job.validate().is_err(), "a path through .. was accepted");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&f.job.source, root.join("link")).unwrap();
        f.job.destination = root.join("link").join("inner");
        assert!(
            f.job.validate().is_err(),
            "a path through a link was accepted"
        );
        // A link to a folder elsewhere is fine.
        std::os::unix::fs::symlink(root.join("dst"), root.join("other")).unwrap();
        f.job.destination = root.join("other");
        f.job.validate().unwrap();
    }
}

/// A name that is not valid text is passed over with a reason, instead of
/// failing every run. Only Linux allows such names.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_not_text_is_skipped_not_failed() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new(SyncMode::OneWay);
    let bad = OsStr::from_bytes(b"bad\xffname");
    write(f.job.source.join(bad), "x", 1000);
    write(
        f.job
            .source
            .join(bad)
            .with_extension("d")
            .join("inside.txt"),
        "x",
        1000,
    );
    write(f.src("good.txt"), "good", 1000);
    let report = f.run();
    assert_eq!(read(f.dst("good.txt")), "good");
    assert_eq!(report.skipped.len(), 2, "{:?}", report.skipped);
    assert!(report.skipped.iter().all(|(_, why)| why.contains("UTF-8")));
    assert_eq!(names_in(&f.job.destination), ["good.txt"]);
    // And again, without failing.
    f.run();
}

/// Temporary files the old version of the app wrote are not synced.
#[test]
fn temporary_files_from_before_the_rename_are_not_synced() {
    let f = Fixture::new(SyncMode::TwoWay);
    write(f.src(".a.txt.pstmp"), "half a copy", 1000);
    write(f.src("a.txt"), "a", 1000);
    f.run();
    assert_eq!(names_in(&f.job.destination), ["a.txt"]);
}

/// A failed copy with archiving on leaves the destination's file in place.
#[test]
fn a_failed_copy_does_not_leave_a_gap_in_the_destination() {
    let mut f = Fixture::new(SyncMode::OneWay);
    f.job.archive.enabled = true;
    f.job.verify = true;
    write(f.dst("a.txt"), "old", 1000);
    write(f.src("a.txt"), "new", 2000);
    // The source cannot be read, so the copy fails.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if is_root() {
            return; // root reads anything
        }
        fs::set_permissions(f.src("a.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let report = run_job(&f.job, &f.state, RunOptions::default()).unwrap();
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert_eq!(read(f.dst("a.txt")), "old");
        assert_eq!(report.archived, 0);
    }
}

#[cfg(unix)]
fn is_root() -> bool {
    std::env::var("USER").is_ok_and(|u| u == "root")
        || fs::read_to_string("/proc/self/status").is_ok_and(|s| {
            s.lines()
                .any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some("0"))
        })
}

/// Renaming a job keeps what it remembers, and deleting one forgets it all.
#[test]
fn a_renamed_job_keeps_its_records_and_a_deleted_one_forgets_them() {
    let mut f = Fixture::new(SyncMode::OneWay);
    write(f.src("a.txt"), "a", 1000);
    f.run();
    assert!(!twinkeep_core::compare::is_first_run(&f.state, &f.job));
    twinkeep_core::state::rename_job(&f.state, "test", "renamed");
    f.job.name = "renamed".into();
    assert!(!twinkeep_core::compare::is_first_run(&f.state, &f.job));
    twinkeep_core::state::forget_job(&f.state, "renamed");
    assert!(twinkeep_core::compare::is_first_run(&f.state, &f.job));
}

#[test]
fn a_stopped_run_leaves_the_rest_for_the_next_run() {
    let mut fx = Fixture::new(SyncMode::OneWay);
    // Runs of other tests share the stop requests, which go by job name.
    fx.job.name = "stop-test".into();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(fx.src(name), name).unwrap();
    }
    // Asked to stop as soon as the first file is under way.
    let report = twinkeep_core::run_job_with(&fx.job, &fx.state, RunOptions::default(), &|p| {
        if p.done >= 1 || p.current.is_some() {
            twinkeep_core::engine::request_stop("stop-test");
        }
    })
    .unwrap();
    assert!(report.stopped);
    assert!(report.files_created < 3, "{report:?}");
    assert!(report.summary().ends_with("stopped before the end"));

    // The request does not carry over: the next run finishes the job.
    let report = fx.run();
    assert!(!report.stopped);
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(fs::read_to_string(fx.dst(name)).unwrap(), name);
    }
}

#[test]
fn a_stop_asked_for_before_the_run_changes_nothing() {
    let mut fx = Fixture::new(SyncMode::OneWay);
    fx.job.name = "stop-early-test".into();
    fs::write(fx.src("a.txt"), "a").unwrap();
    twinkeep_core::engine::request_stop("stop-early-test");
    let report = fx.run();
    assert!(report.stopped && report.changes() == 0);
    assert!(!fx.dst("a.txt").exists());
    assert!(!fx.run().stopped);
    assert!(fx.dst("a.txt").exists());
}
