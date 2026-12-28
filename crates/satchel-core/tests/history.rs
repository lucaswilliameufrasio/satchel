//! Old versions and removed files come back from the history, through the folder.

use std::fs;

use satchel_core::{
    DeviceId, Location, file_versions, init, read_version, removed_files, restore_version,
    sync_folder,
};
use tempfile::tempdir;

const PASSWORD: &str = "recovery-password";

#[test]
fn a_removed_file_and_an_old_version_come_back_without_touching_the_current_one() {
    let workspace = tempdir().expect("temp dir");
    let repository = workspace.path().join("repository");
    fs::create_dir_all(&repository).expect("repository");
    let location = Location::Directory(repository);
    let device_a = DeviceId::generate();
    let device_b = DeviceId::generate();
    init(&location, PASSWORD, &device_a).expect("init");
    let work_a = workspace.path().join("a");
    let work_b = workspace.path().join("b");
    fs::create_dir_all(work_a.join("notes")).expect("a");
    fs::create_dir_all(&work_b).expect("b");

    fs::write(work_a.join("notes/plan.txt"), b"first").expect("v1");
    fs::write(work_a.join("keep.txt"), b"stays").expect("keep");
    sync_folder(&location, PASSWORD, &device_a, &work_a).expect("a sends v1");
    sync_folder(&location, PASSWORD, &device_b, &work_b).expect("b gets v1");
    fs::write(work_a.join("notes/plan.txt"), b"second, longer").expect("v2");
    sync_folder(&location, PASSWORD, &device_a, &work_a).expect("a sends v2");
    sync_folder(&location, PASSWORD, &device_b, &work_b).expect("b gets v2");
    assert_eq!(
        fs::read(work_b.join("notes/plan.txt")).expect("b copy"),
        b"second, longer"
    );

    // The deletion on one device reaches the other: this is what the history guards.
    // A deletes, because A wrote the last version (see the ignored test in sync_rules).
    fs::remove_file(work_a.join("notes/plan.txt")).expect("a deletes");
    sync_folder(&location, PASSWORD, &device_a, &work_a).expect("a sends the deletion");
    sync_folder(&location, PASSWORD, &device_b, &work_b).expect("b takes the deletion");
    assert!(!work_b.join("notes/plan.txt").exists());

    let versions = file_versions(&location, PASSWORD, None, "notes/plan.txt").expect("versions");
    assert_eq!(
        versions.len(),
        2,
        "one row per distinct content: {versions:?}"
    );
    assert!(
        versions[0].time_unix > versions[1].time_unix,
        "newest first"
    );
    assert_eq!(versions[0].size, 14);
    assert_eq!(versions[1].size, 5);
    assert_eq!(versions[0].device_id, device_a.as_str());
    assert_eq!(
        read_version(
            &location,
            PASSWORD,
            &versions[1].snapshot_id,
            "notes/plan.txt"
        )
        .expect("old bytes"),
        b"first"
    );

    let removed = removed_files(&location, PASSWORD, None).expect("removed");
    assert_eq!(removed.len(), 1, "only the deleted file: {removed:?}");
    assert_eq!(removed[0].path, "notes/plan.txt");
    assert_eq!(removed[0].size, 14, "the last version before the deletion");
    assert_eq!(
        read_version(
            &location,
            PASSWORD,
            &removed[0].snapshot_id,
            "notes/plan.txt"
        )
        .expect("removed bytes"),
        b"second, longer"
    );

    // Bringing a removed file back writes it where it was, and the next sync spreads it.
    let written = restore_version(
        &location,
        PASSWORD,
        None,
        &removed[0].snapshot_id,
        "notes/plan.txt",
        &work_a,
    )
    .expect("restore removed");
    assert_eq!(written, "notes/plan.txt");
    assert_eq!(
        fs::read(work_a.join("notes/plan.txt")).expect("back"),
        b"second, longer"
    );
    sync_folder(&location, PASSWORD, &device_a, &work_a).expect("a sends it again");
    sync_folder(&location, PASSWORD, &device_b, &work_b).expect("b gets it again");
    assert_eq!(
        fs::read(work_b.join("notes/plan.txt")).expect("b has it again"),
        b"second, longer"
    );
    assert!(
        removed_files(&location, PASSWORD, None)
            .expect("removed after")
            .is_empty()
    );

    // An old version of a file that exists lands beside it; the current one is untouched.
    let beside = restore_version(
        &location,
        PASSWORD,
        None,
        &versions[1].snapshot_id,
        "notes/plan.txt",
        &work_a,
    )
    .expect("restore beside");
    assert_ne!(beside, "notes/plan.txt");
    assert!(beside.starts_with("notes/plan ("), "{beside}");
    assert!(beside.ends_with(").txt"), "{beside}");
    assert_eq!(
        fs::read(work_a.join(&beside)).expect("old beside"),
        b"first"
    );
    assert_eq!(
        fs::read(work_a.join("notes/plan.txt")).expect("current"),
        b"second, longer"
    );
    let again = restore_version(
        &location,
        PASSWORD,
        None,
        &versions[1].snapshot_id,
        "notes/plan.txt",
        &work_a,
    )
    .expect("restore beside again");
    assert_ne!(again, beside, "a second copy never overwrites the first");
    assert_eq!(
        fs::read(work_a.join(&again)).expect("second copy"),
        b"first"
    );

    // Nothing escapes the folder.
    assert!(
        restore_version(
            &location,
            PASSWORD,
            None,
            &versions[1].snapshot_id,
            "../plan.txt",
            &work_a
        )
        .is_err()
    );
    assert!(
        file_versions(&location, PASSWORD, None, "missing.txt")
            .expect("none")
            .is_empty()
    );
}

#[test]
fn content_that_comes_back_is_listed_as_the_newest_version() {
    let workspace = tempdir().expect("temp dir");
    let repository = workspace.path().join("repository");
    fs::create_dir_all(&repository).expect("repository");
    let location = Location::Directory(repository);
    let device = DeviceId::generate();
    init(&location, PASSWORD, &device).expect("init");
    let work = workspace.path().join("work");
    fs::create_dir_all(&work).expect("work");

    for content in [&b"alpha"[..], b"beta, longer", b"alpha"] {
        fs::write(work.join("note.txt"), content).expect("write");
        sync_folder(&location, PASSWORD, &device, &work).expect("sync");
    }
    let versions = file_versions(&location, PASSWORD, None, "note.txt").expect("versions");
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert!(
        versions[0].time_unix > versions[1].time_unix,
        "newest first"
    );
    assert_eq!(
        read_version(&location, PASSWORD, &versions[0].snapshot_id, "note.txt").expect("newest"),
        b"alpha",
        "the content in the folder now is the newest row"
    );
    assert_eq!(
        read_version(&location, PASSWORD, &versions[1].snapshot_id, "note.txt").expect("older"),
        b"beta, longer"
    );
}
