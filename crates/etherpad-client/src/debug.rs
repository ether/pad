//! Helpers for the opt-in debug output (`PAD_SOCKET_DEBUG`, `PAD_DIAG_LOG`).
//! That output carries pad text and server frames, so it is escaped before
//! it reaches a terminal and the log file is private to the user.

use std::fs::File;
use std::path::Path;

/// The first 200 chars of `s` with control chars escaped, for stderr.
/// Cuts on a char boundary, so multi-byte text cannot cause a panic.
pub fn excerpt(s: &str) -> String {
    const MAX: usize = 200;
    let mut out: String = s.chars().take(MAX).flat_map(char::escape_debug).collect();
    if s.chars().nth(MAX).is_some() {
        out.push_str("...");
    }
    out
}

/// Open `path` for appending debug lines. Refuses a symlink, and creates
/// the file readable by the user only.
pub fn open_diag_log(path: impl AsRef<Path>) -> Option<File> {
    let path = path.as_ref();
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).ok()
}
