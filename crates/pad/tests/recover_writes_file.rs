//! `pad --recover` writes the replayed text to a new file instead of only
//! counting it, and never overwrites anything.

use pad::buffer::sidecar::{PendingEntry, PendingLog, SidecarHandle};
use pad::recover::write_recovered;
use tempfile::tempdir;

#[test]
fn recovered_text_is_written_next_to_the_file() {
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    let file = work.path().join("notes.txt");
    std::fs::write(&file, "saved\n").unwrap();
    let sc = SidecarHandle::for_file(state.path(), &file).unwrap();
    let mut log = PendingLog::open(&sc).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 5,
        text: " and unsaved".into(),
    })
    .unwrap();

    let out = write_recovered(&sc, work.path()).unwrap();
    // Compare canonical forms: temp dirs can sit behind a symlink (macOS
    // /var -> /private/var).
    let real_dir = std::fs::canonicalize(work.path()).unwrap();
    assert_eq!(
        std::fs::canonicalize(&out).unwrap(),
        real_dir.join("notes.txt.recovered")
    );
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "saved and unsaved\n"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved\n");

    // A second recovery does not overwrite the first.
    let out2 = write_recovered(&sc, work.path()).unwrap();
    assert_eq!(
        std::fs::canonicalize(&out2).unwrap(),
        real_dir.join("notes.txt.recovered-1")
    );
}

#[test]
fn untitled_buffer_is_written_to_the_given_dir() {
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    let sc = SidecarHandle::new_untitled(state.path()).unwrap();
    let mut log = PendingLog::open(&sc).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 0,
        text: "draft".into(),
    })
    .unwrap();
    let out = write_recovered(&sc, work.path()).unwrap();
    assert_eq!(out.parent().unwrap(), work.path());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "draft");
}

#[cfg(unix)]
#[test]
fn recovered_file_keeps_the_original_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    let file = work.path().join("private.txt");
    std::fs::write(&file, "secret\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let sc = SidecarHandle::for_file(state.path(), &file).unwrap();
    let mut log = PendingLog::open(&sc).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 0,
        text: "more ".into(),
    })
    .unwrap();
    let out = write_recovered(&sc, work.path()).unwrap();
    let mode = std::fs::metadata(&out).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn recovered_file_uses_the_absolute_path_and_line_endings() {
    let state = tempdir().unwrap();
    let work = tempdir().unwrap();
    std::fs::create_dir(work.path().join("sub")).unwrap();
    let file = work.path().join("crlf.txt");
    std::fs::write(&file, "a\r\nb\r\n").unwrap();
    // Opened through a path with `..`; recovery must still land next to
    // the real file.
    let opened = work.path().join("sub").join("..").join("crlf.txt");
    let sc = SidecarHandle::for_file(state.path(), &opened).unwrap();
    let mut log = PendingLog::open(&sc).unwrap();
    log.append(&PendingEntry::Insert {
        offset: 1,
        text: "!".into(),
    })
    .unwrap();
    let out = write_recovered(&sc, state.path()).unwrap();
    assert_eq!(out.file_name().unwrap(), "crlf.txt.recovered");
    assert_eq!(
        std::fs::canonicalize(out.parent().unwrap()).unwrap(),
        std::fs::canonicalize(work.path()).unwrap()
    );
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "a!\r\nb\r\n");
}

#[test]
fn restore_copy_is_exact() {
    let work = tempdir().unwrap();
    let snap = work.path().join("s.snapshot");
    std::fs::write(&snap, "text\u{1b}[1mbold\n").unwrap();
    let out = pad::recover::copy_snapshot(&snap, work.path()).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&snap).unwrap());
    let out2 = pad::recover::copy_snapshot(&snap, work.path()).unwrap();
    assert_ne!(out, out2);
}
