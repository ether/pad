use crate::buffer::Buffer;
use crate::buffer::sidecar::{BufferId, PendingEntry, PendingLog, SidecarHandle};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Recoverable {
    pub buffer_id: BufferId,
    pub entry_count: usize,
    pub file_path: Option<PathBuf>,
}

pub fn list_recoverable(state_root: &Path) -> anyhow::Result<Vec<Recoverable>> {
    let mut out = Vec::new();
    if !state_root.exists() {
        return Ok(out);
    }
    for entry in fs::read_dir(state_root)? {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(id) = uuid::Uuid::parse_str(name) else {
            continue;
        };
        let sc = match SidecarHandle::reattach(state_root, &id) {
            Ok(sc) => sc,
            Err(_) => continue,
        };
        let entries = PendingLog::read_all(&sc)?;
        if !entries.is_empty() {
            out.push(Recoverable {
                buffer_id: id,
                entry_count: entries.len(),
                file_path: sc.file_path().map(|p| p.to_path_buf()),
            });
        }
    }
    Ok(out)
}

pub fn replay_into_buffer(sc: &SidecarHandle) -> anyhow::Result<Buffer> {
    let mut buf = if let Some(p) = sc.resolved_file_path() {
        Buffer::load_from_file(p)?
    } else {
        Buffer::empty()
    };
    let entries = PendingLog::read_all(sc)?;
    for e in entries {
        match e {
            PendingEntry::Insert { offset, text } => {
                buf.move_cursor_to(offset_to_pos(&buf, offset as usize));
                buf.insert_str(&text);
            }
            PendingEntry::Delete { offset, len } => {
                buf.move_cursor_to(offset_to_pos(&buf, offset as usize));
                for _ in 0..len {
                    buf.delete_char_forward();
                }
            }
        }
    }
    Ok(buf)
}

fn offset_to_pos(buf: &Buffer, off: usize) -> crate::buffer::CursorPos {
    let mut remaining = off;
    for line_idx in 0..buf.line_count() {
        let line = buf.line(line_idx);
        let line_chars = line.chars().count() + 1;
        if remaining < line_chars {
            return crate::buffer::CursorPos {
                line: line_idx,
                col: remaining.min(line.chars().count()),
            };
        }
        remaining -= line_chars;
    }
    crate::buffer::CursorPos {
        line: buf.line_count() - 1,
        col: buf.line(buf.line_count() - 1).chars().count(),
    }
}

pub struct Snapshot {
    pub path: PathBuf,
    pub kind: SnapshotKind,
    pub buffer_id: BufferId,
}

pub enum SnapshotKind {
    PreShare(u64),
    PreMerge,
}

pub fn list_snapshots(state_root: &Path) -> anyhow::Result<Vec<Snapshot>> {
    let mut out = Vec::new();
    if !state_root.exists() {
        return Ok(out);
    }
    for entry in fs::read_dir(state_root)? {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(id) = uuid::Uuid::parse_str(name) else {
            continue;
        };
        for sub in fs::read_dir(&dir)? {
            let sub = sub?;
            let p = sub.path();
            let Some(n) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(ts_str) = n
                .strip_prefix("pre-share-")
                .and_then(|s| s.strip_suffix(".snapshot"))
            {
                let ts: u64 = ts_str.parse().unwrap_or(0);
                out.push(Snapshot {
                    path: p,
                    kind: SnapshotKind::PreShare(ts),
                    buffer_id: id,
                });
            } else if n == "pre-merge.snapshot" {
                out.push(Snapshot {
                    path: p,
                    kind: SnapshotKind::PreMerge,
                    buffer_id: id,
                });
            }
        }
    }
    Ok(out)
}

pub fn run_restore(state_root: &Path) -> anyhow::Result<()> {
    let snaps = list_snapshots(state_root)?;
    if snaps.is_empty() {
        println!("No snapshots found.");
        return Ok(());
    }
    println!("Available snapshots:");
    for (i, s) in snaps.iter().enumerate() {
        let label = match s.kind {
            SnapshotKind::PreShare(ts) => format!("pre-share @ {ts}"),
            SnapshotKind::PreMerge => "pre-merge".to_string(),
        };
        println!("  [{}] {} (buffer {})", i + 1, label, s.buffer_id);
    }
    println!("\nSelect a snapshot to view (or q to quit):");
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let input = input.trim();
    if input.eq_ignore_ascii_case("q") {
        return Ok(());
    }
    let chosen = pick(&snaps, input)?;
    let contents = snapshot_for_terminal(&chosen.path)?;
    // The printed copy has control chars removed; the file copy is exact.
    let copy = copy_snapshot(&chosen.path, &std::env::current_dir()?)?;
    println!("Snapshot content (control characters hidden):");
    println!("----------");
    println!("{contents}");
    println!("----------");
    println!(
        "Exact copy written to {}; open it with `pad <path>`.",
        crate::tui::sanitize::for_message(&copy.display().to_string())
    );
    Ok(())
}

/// A snapshot's text with control chars removed, for printing. Snapshots
/// can hold text co-editors typed, which must not drive the terminal.
pub fn snapshot_for_terminal(path: &Path) -> anyhow::Result<String> {
    let contents = fs::read_to_string(path)?;
    Ok(crate::tui::sanitize::for_terminal(&contents).into_owned())
}

/// Copy a snapshot byte for byte to `pad-restored-<n>.txt` in `dir`, as a
/// new file readable by the user only. Returns the path written.
pub fn copy_snapshot(snapshot: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    use std::io::Write;
    let data = fs::read(snapshot)?;
    for n in 1..1000 {
        let path = dir.join(format!("pad-restored-{n}.txt"));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                f.write_all(&data)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("no free pad-restored-<n>.txt name in {}", dir.display())
}

pub fn run(state_root: &Path) -> anyhow::Result<()> {
    let candidates = list_recoverable(state_root)?;
    if candidates.is_empty() {
        println!("No recoverable buffers found.");
        return Ok(());
    }
    println!("Recoverable buffers:");
    for (i, r) in candidates.iter().enumerate() {
        let label = r
            .file_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(untitled)".to_string());
        println!(
            "  [{}] {} — {} pending entries",
            i + 1,
            label,
            r.entry_count
        );
    }
    println!("\nSelect a buffer to resume (number, or q to quit):");
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let input = input.trim();
    if input.eq_ignore_ascii_case("q") {
        return Ok(());
    }
    let chosen = pick(&candidates, input)?;
    let sc = SidecarHandle::reattach(state_root, &chosen.buffer_id)?;
    let out = write_recovered(&sc, &std::env::current_dir()?)?;
    println!("Recovered text written to:");
    println!(
        "  {}",
        crate::tui::sanitize::for_message(&out.display().to_string())
    );
    println!("Open it with `pad <path>`; the original file is unchanged.");
    Ok(())
}

/// The entry the user picked by its 1-based number.
fn pick<'a, T>(items: &'a [T], input: &str) -> anyhow::Result<&'a T> {
    input
        .parse::<usize>()
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| items.get(i))
        .ok_or_else(|| anyhow::anyhow!("no entry {input:?}"))
}

/// Replay `sc`'s pending log and write the result to a new file: next to
/// the original as `<name>.recovered` (then `.recovered-1`, ...), or
/// `pad-recovered-<id>.txt` in `untitled_dir` for an untitled buffer. Never
/// overwrites an existing file. Returns the path written.
pub fn write_recovered(sc: &SidecarHandle, untitled_dir: &Path) -> anyhow::Result<PathBuf> {
    use std::io::Write;
    let buf = replay_into_buffer(sc)?;
    let base = match sc.resolved_file_path() {
        Some(p) => {
            let mut name = p.file_name().unwrap_or_default().to_os_string();
            name.push(".recovered");
            p.with_file_name(name)
        }
        None => {
            let id = sc.buffer_id().simple().to_string();
            untitled_dir.join(format!("pad-recovered-{}.txt", &id[..12]))
        }
    };
    for n in 0..100 {
        let path = if n == 0 {
            base.clone()
        } else {
            let mut name = base.file_name().unwrap_or_default().to_os_string();
            name.push(format!("-{n}"));
            base.with_file_name(name)
        };
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                // Keep the original's line endings, and its permissions
                // (private until then).
                f.write_all(buf.serialize_for_save().as_bytes())?;
                f.sync_all()?;
                if let Some(perms) = sc
                    .resolved_file_path()
                    .and_then(|p| fs::metadata(p).ok())
                    .map(|m| m.permissions())
                {
                    fs::set_permissions(&path, perms)?;
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("could not find a free name next to {}", base.display())
}
