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
    assert_eq!(out, work.path().join("notes.txt.recovered"));
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "saved and unsaved\n"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved\n");

    // A second recovery does not overwrite the first.
    let out2 = write_recovered(&sc, work.path()).unwrap();
    assert_eq!(out2, work.path().join("notes.txt.recovered-1"));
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
