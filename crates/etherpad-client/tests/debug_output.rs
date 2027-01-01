//! Debug output cuts text on a char boundary and escapes control chars.

use etherpad_client::debug::{excerpt, open_diag_log};

#[test]
fn excerpt_cuts_multibyte_text_without_panicking() {
    // 199 ASCII chars then a 4-byte emoji straddles byte 200.
    let s = format!("{}\u{1F600}{}", "a".repeat(199), "b".repeat(50));
    let out = excerpt(&s);
    assert!(out.starts_with(&"a".repeat(199)));
    assert!(out.contains('\u{1F600}'));
    assert!(out.ends_with("..."));
}

#[test]
fn excerpt_escapes_terminal_sequences() {
    let out = excerpt("x\u{1b}]52;c;aGk=\u{7}y");
    assert!(!out.contains('\u{1b}'));
    assert!(!out.contains('\u{7}'));
    assert!(out.contains("\\u{1b}"));
}

#[cfg(unix)]
#[test]
fn diag_log_is_private_and_refuses_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile_dir();
    let log = dir.join("diag.log");
    assert!(open_diag_log(&log).is_some());
    let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let target = dir.join("elsewhere");
    let link = dir.join("link.log");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(open_diag_log(&link).is_none());
    assert!(!target.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
fn tempfile_dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pad-debug-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(unix)]
#[test]
fn diag_log_that_already_exists_is_made_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("pad-debug-test2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("diag.log");
    std::fs::write(&log, "").unwrap();
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(open_diag_log(&log).is_some());
    let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    std::fs::remove_dir_all(&dir).unwrap();
}
