//! A save that cannot go through a temp file and a rename (a directory the
//! user cannot write to, a dangling symlink, a bind-mounted file) still
//! writes the file in place, as `pad` did before saves became atomic.

use pad::buffer::Buffer;
use tempfile::tempdir;

#[cfg(unix)]
#[test]
fn save_into_a_read_only_directory_writes_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let ro = dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    let p = ro.join("notes.txt");
    std::fs::write(&p, "old").unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root ignores directory permissions, so there is nothing to test.
    if std::fs::write(ro.join("probe"), "").is_ok() {
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }

    let mut b = Buffer::empty();
    b.insert_str("new");
    let res = b.save_to_file(&p);
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    res.expect("save falls back to writing in place");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
    assert!(!b.is_dirty());
    let left: Vec<_> = std::fs::read_dir(&ro).unwrap().collect();
    assert_eq!(left.len(), 1, "no temp file left behind");
}

#[cfg(unix)]
#[test]
fn save_through_a_dangling_symlink_creates_the_target() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("target.txt");
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let mut b = Buffer::empty();
    b.insert_str("hello");
    b.save_to_file(&link)
        .expect("save through a dangling symlink");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link stays a link"
    );
}

#[test]
fn save_into_a_missing_directory_still_errors() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("nope").join("x.txt");
    let mut b = Buffer::empty();
    b.insert_str("x");
    assert!(b.save_to_file(&p).is_err());
    assert!(b.is_dirty());
}

#[cfg(unix)]
#[test]
fn save_keeps_a_private_file_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let p = dir.path().join("secret.txt");
    std::fs::write(&p, "old").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut b = Buffer::empty();
    b.insert_str("new");
    b.save_to_file(&p).unwrap();
    let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}
