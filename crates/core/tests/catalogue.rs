//! Cataloguing a job's source folder.

use std::fs;
use std::path::Path;

use passivesync_core::catalogue;
use passivesync_core::{ArchivePolicy, CopyMode, Job, SnapshotPolicy, SyncMode, Trigger};
use tempfile::TempDir;

fn job(root: &Path) -> Job {
    Job {
        name: "Docs".into(),
        source: root.join("src"),
        destination: root.join("dst"),
        enabled: true,
        mode: SyncMode::OneWay,
        trigger: Trigger::Manual,
        copy: CopyMode::WholeFile,
        propagate_deletes: true,
        archive: ArchivePolicy::default(),
        exclude: vec!["*.tmp".into()],
        verify: false,
        snapshot: SnapshotPolicy::default(),
        shadow_copy: false,
        compare_contents: false,
        max_delete_percent: None,
        bandwidth_limit_kbps: None,
        include: vec![],
    }
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn a_catalogue_counts_types_sizes_duplicates_and_problems() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let job = job(&root);
    let src = &job.source;
    write(src, "Invoices/jan.pdf", &[1; 5000]);
    write(src, "Invoices/feb.PDF", &[2; 7000]);
    write(src, "Invoices/copy of jan.pdf", &[1; 5000]);
    write(src, "Photos/a.jpg", &[3; 20000]);
    write(src, "Photos/b.jpg", &[4; 10]);
    write(src, "notes", b"");
    write(src, "scratch.tmp", &[9; 99999]);
    fs::create_dir_all(src.join("Empty")).unwrap();

    let cat = catalogue::build(&job, &|_| {}).unwrap();
    let s = &cat.summary;
    assert_eq!(
        (s.files, s.bytes),
        (6, 37010),
        "excluded files are left out"
    );
    assert_eq!((s.folders, s.empty_folders, s.empty_files), (3, 1, 1));
    assert_eq!(s.deepest, 1);

    let kind = |name: &str| s.kinds.iter().find(|g| g.name == name).cloned().unwrap();
    assert_eq!(
        (kind("Documents").files, kind("Documents").bytes),
        (3, 17000)
    );
    assert_eq!(kind("Images").files, 2);
    assert_eq!(s.kinds[0].name, "Images", "biggest kind first");
    assert_eq!(
        s.extensions.iter().find(|g| g.name == "pdf").unwrap().files,
        3
    );
    assert_eq!(
        s.extensions
            .iter()
            .find(|g| g.name.is_empty())
            .unwrap()
            .files,
        1
    );
    assert_eq!(s.folders_by_size[0].name, "Photos");
    assert_eq!(s.sizes[0].files, 6);
    assert_eq!(s.largest[0].path, "Photos/a.jpg");

    assert_eq!(s.duplicates.len(), 1);
    assert_eq!(
        s.duplicates[0].paths,
        vec!["Invoices/copy of jan.pdf", "Invoices/jan.pdf"]
    );
    assert_eq!(s.duplicate_bytes, 5000);
    assert_eq!(s.problems.case_clashes, 0);

    // Saved and searched later.
    let state = root.join("state");
    catalogue::save(&state, &cat).unwrap();
    let loaded = catalogue::load(&state, "Docs").unwrap();
    assert_eq!(loaded, cat);
    let (rows, found) = loaded.search(".pdf JAN", 10);
    assert_eq!(found, 2);
    assert_eq!(rows[0].path, "Invoices/copy of jan.pdf");
    assert_eq!(loaded.search("invoices", 1), (vec![rows[0].clone()], 3));

    // Names that differ only by case can only exist where case matters.
    if cfg!(target_os = "linux") {
        write(src, "Photos/A.JPG", &[5; 10]);
        let s = catalogue::build(&job, &|_| {}).unwrap().summary;
        assert_eq!(s.problems.case_clashes, 1);
        assert!(s.problems.case_clash_examples[0].contains("Photos/A.JPG"));
    }
}
