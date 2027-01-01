//! Sidecar state is private to the user and not written next to the edited
//! file; saves replace the file in one step and keep its permissions.

use pad::buffer::Buffer;
use pad::buffer::sidecar::{PendingEntry, PendingLog, SidecarHandle, prune_empty};
use tempfile::tempdir;

#[test]
fn nothing_is_written_next_to_the_file() {
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    let file = work.path().join("notes.txt");
    std::fs::write(&file, "x").unwrap();
    let sc = SidecarHandle::for_file(state.path(), &file).unwrap();
    let names: Vec<_> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("notes.txt")]);
    // Opening the same file again finds the same sidecar.
    let again = SidecarHandle::for_file(state.path(), &file).unwrap();
    assert_eq!(again.buffer_id(), sc.buffer_id());
}

#[cfg(unix)]
#[test]
fn planted_pointer_next_to_the_file_is_ignored() {
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    let file = work.path().join("notes.txt");
    std::fs::write(&file, "x").unwrap();
    // An old-style pointer that someone else planted, pointing elsewhere.
    let target = work.path().join("victim");
    std::os::unix::fs::symlink(&target, work.path().join(".pad.notes.txt.meta")).unwrap();
    SidecarHandle::for_file(state.path(), &file).expect("opens");
    assert!(!target.exists(), "must not write through the pointer");
}

#[cfg(unix)]
#[test]
fn state_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempdir().unwrap();
    let sc = SidecarHandle::new_untitled(state.path()).unwrap();
    let mut log = PendingLog::open(&sc).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 0,
        text: "secret".into(),
    })
    .unwrap();
    let mut buf = Buffer::empty();
    buf.insert_str("secret");
    sc.pre_share_snapshot(&buf).unwrap();
    sc.pre_merge_snapshot(&buf).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&sc.dir()), 0o700);
    assert_eq!(mode(state.path()), 0o700);
    for e in std::fs::read_dir(sc.dir()).unwrap() {
        let p = e.unwrap().path();
        assert_eq!(mode(&p), 0o600, "{}", p.display());
    }
}

#[test]
fn empty_sidecar_is_removed_and_one_with_content_is_kept() {
    let state = tempdir().unwrap();
    let empty = SidecarHandle::new_untitled(state.path()).unwrap();
    empty.remove_if_empty().unwrap();
    assert!(!empty.dir().exists());

    let kept = SidecarHandle::new_untitled(state.path()).unwrap();
    let mut log = PendingLog::open(&kept).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 0,
        text: "unsaved".into(),
    })
    .unwrap();
    kept.remove_if_empty().unwrap();
    assert!(kept.dir().exists());
    // A fresh empty sidecar (another session running now) is not pruned.
    let fresh = SidecarHandle::new_untitled(state.path()).unwrap();
    prune_empty(state.path());
    assert!(fresh.dir().exists());
    assert!(kept.dir().exists());
}

#[cfg(unix)]
#[test]
fn save_keeps_permissions_and_follows_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let work = tempdir().unwrap();
    let real = work.path().join("real.txt");
    std::fs::write(&real, "old").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    let link = work.path().join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let mut buf = Buffer::from_text("new text\n");
    buf.save_to_file(&link).unwrap();

    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "new text\n");
    let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    // No temp files left behind.
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 2);
}
