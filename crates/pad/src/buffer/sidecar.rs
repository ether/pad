use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub type BufferId = Uuid;

#[derive(Debug, Serialize, Deserialize, Default)]
struct Meta {
    file_path: Option<PathBuf>,
    /// `file_path` made absolute and canonical, to find this sidecar again.
    #[serde(default)]
    canonical_path: Option<PathBuf>,
    /// Filled in by Plan 3.
    last_share_remote: Option<String>,
    last_pad_id: Option<String>,
}

pub struct SidecarHandle {
    state_root: PathBuf,
    buffer_id: BufferId,
    meta: Meta,
}

impl SidecarHandle {
    pub fn new_untitled(state_root: &Path) -> anyhow::Result<Self> {
        let buffer_id = Uuid::now_v7();
        let sc = Self {
            state_root: state_root.to_path_buf(),
            buffer_id,
            meta: Meta::default(),
        };
        make_private_dir(state_root)?;
        make_private_dir(&sc.dir())?;
        sc.flush_meta()?;
        Ok(sc)
    }

    /// The sidecar for `file_path`: the one whose `meta.json` names the same
    /// file (by canonical path), or a new one. Nothing is written next to
    /// the file itself.
    pub fn for_file(state_root: &Path, file_path: &Path) -> anyhow::Result<Self> {
        let key = canonical(file_path);
        let buffer_id = find_by_file(state_root, &key).unwrap_or_else(Uuid::now_v7);
        let sc = Self {
            state_root: state_root.to_path_buf(),
            buffer_id,
            meta: Meta {
                file_path: Some(file_path.to_path_buf()),
                canonical_path: Some(key),
                ..Default::default()
            },
        };
        make_private_dir(state_root)?;
        make_private_dir(&sc.dir())?;
        sc.flush_meta()?;
        Ok(sc)
    }

    /// Delete this sidecar's directory if it holds nothing worth keeping:
    /// no pending edits and no snapshots. Called on a clean exit.
    pub fn remove_if_empty(&self) -> anyhow::Result<()> {
        if is_empty_sidecar(&self.dir()) {
            fs::remove_dir_all(self.dir())?;
        }
        Ok(())
    }

    pub fn reattach(state_root: &Path, buffer_id: &BufferId) -> anyhow::Result<Self> {
        let dir = state_root.join(buffer_id.to_string());
        if !dir.exists() {
            anyhow::bail!("no sidecar for buffer-id {}", buffer_id);
        }
        let meta_raw = fs::read_to_string(dir.join("meta.json"))?;
        let meta: Meta = serde_json::from_str(&meta_raw)?;
        Ok(Self {
            state_root: state_root.to_path_buf(),
            buffer_id: *buffer_id,
            meta,
        })
    }

    pub fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }

    pub fn dir(&self) -> PathBuf {
        self.state_root.join(self.buffer_id.to_string())
    }

    pub fn pending_log_path(&self) -> PathBuf {
        self.dir().join("pending.log")
    }

    pub fn file_path(&self) -> Option<&Path> {
        self.meta.file_path.as_deref()
    }

    /// The file's absolute path when it was recorded, else
    /// [`Self::file_path`]. Use this to find the file from another working
    /// directory.
    pub fn resolved_file_path(&self) -> Option<&Path> {
        self.meta
            .canonical_path
            .as_deref()
            .or(self.meta.file_path.as_deref())
    }

    pub fn set_file_path(&mut self, p: PathBuf) -> anyhow::Result<()> {
        self.meta.canonical_path = Some(canonical(&p));
        self.meta.file_path = Some(p);
        self.flush_meta()
    }

    fn flush_meta(&self) -> anyhow::Result<()> {
        let path = self.dir().join("meta.json");
        let raw = serde_json::to_string_pretty(&self.meta)?;
        write_private(&path, raw.as_bytes())?;
        Ok(())
    }

    /// Snapshot the buffer's current text to `pre-share-<ts>.snapshot`. Called
    /// just before an `M-S` share attaches to a remote so the user can always
    /// recover their pre-share content via `pad --restore`.
    ///
    /// Never replaces an earlier snapshot: when one already has this
    /// second's name, the next free second is used.
    pub fn pre_share_snapshot(&self, buf: &crate::buffer::Buffer) -> anyhow::Result<()> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        for n in 0..1000 {
            let path = self.dir().join(format!("pre-share-{}.snapshot", ts + n));
            match private_options().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    f.write_all(buf.text().as_bytes())?;
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("no free pre-share snapshot name")
    }

    /// Snapshot the buffer's current text to `pre-merge.snapshot`. Overwrites
    /// any previous one. Called when an inbound remote changeset would land on
    /// top of a long pending-outbound queue, as a safety net against bad OT
    /// rebases.
    pub fn pre_merge_snapshot(&self, buf: &crate::buffer::Buffer) -> anyhow::Result<()> {
        let path = self.dir().join("pre-merge.snapshot");
        write_private(&path, buf.text().as_bytes())?;
        Ok(())
    }
}

/// `p` made absolute, with symlinks resolved where the file exists. On
/// Windows, where `canonicalize` returns `\\?\` paths, the path is only made
/// absolute (which also resolves `..`).
fn canonical(p: &Path) -> PathBuf {
    if cfg!(windows) {
        return std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    }
    if let Ok(c) = fs::canonicalize(p) {
        return c;
    }
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    match (abs.parent(), abs.file_name()) {
        (Some(dir), Some(name)) => fs::canonicalize(dir)
            .map(|d| d.join(name))
            .unwrap_or(abs.clone()),
        _ => abs,
    }
}

/// The sidecar under `state_root` whose meta names `key`, newest first.
fn find_by_file(state_root: &Path, key: &Path) -> Option<Uuid> {
    let mut found: Vec<Uuid> = fs::read_dir(state_root)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let id = Uuid::parse_str(e.file_name().to_str()?).ok()?;
            let raw = fs::read_to_string(e.path().join("meta.json")).ok()?;
            let meta: Meta = serde_json::from_str(&raw).ok()?;
            (meta.canonical_path.as_deref() == Some(key)).then_some(id)
        })
        .collect();
    found.sort();
    found.pop()
}

fn is_empty_sidecar(dir: &Path) -> bool {
    let log_empty = fs::metadata(dir.join("pending.log")).map_or(true, |m| m.len() == 0);
    let has_snapshot = fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".snapshot"))
    });
    log_empty && !has_snapshot
}

/// Remove sidecars under `state_root` that hold nothing (no pending edits,
/// no snapshots) and have not changed for a day, left by sessions that
/// ended without cleaning up. Sidecars with content are kept for
/// `pad --recover` / `pad --restore`.
pub fn prune_empty(state_root: &Path) {
    let Ok(entries) = fs::read_dir(state_root) else {
        return;
    };
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        let is_sidecar = e
            .file_name()
            .to_str()
            .is_some_and(|n| Uuid::parse_str(n).is_ok());
        let old = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if is_sidecar && path.is_dir() && old && is_empty_sidecar(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Create `dir` (and parents) readable by the user only.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Open options that create files readable by the user only.
fn private_options() -> OpenOptions {
    #[allow(unused_mut)]
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut f = private_options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    f.write_all(data)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PendingEntry {
    Insert { offset: u32, text: String },
    Delete { offset: u32, len: u32 },
}

pub struct PendingLog {
    file: std::fs::File,
}

impl PendingLog {
    pub fn open(sc: &SidecarHandle) -> anyhow::Result<Self> {
        let path = sc.pending_log_path();
        // We deliberately do NOT use `.append(true)` here even though
        // this is an append-only log. On Windows, Rust's OpenOptions
        // strips FILE_WRITE_DATA from the access mask whenever append
        // is set, which makes `SetEndOfFile` (the syscall under
        // `set_len(0)` in `truncate()` below) fail with "Access is
        // denied (os error 5)". Instead we open plain `write` and seek
        // to EOF before each append — there's only one writer per
        // sidecar (one pad process owns one buffer), so the lack of
        // atomic O_APPEND semantics doesn't matter.
        // `.truncate(false)` makes clippy's `suspicious_open_options`
        // happy and codifies intent: existing log content survives the
        // open (we only zero it explicitly via `truncate()` below).
        let mut file = private_options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        file.seek(SeekFrom::End(0))?;
        Ok(Self { file })
    }

    pub fn append(&mut self, entry: &PendingEntry) -> anyhow::Result<()> {
        // Seek to end every time so a prior `truncate()` (which leaves
        // the cursor where it was, beyond the new len) doesn't write
        // into the middle of a now-shorter file.
        self.file.seek(SeekFrom::End(0))?;
        let mut line = serde_json::to_string(entry)?;
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.sync_data()?;
        Ok(())
    }

    pub fn truncate(&mut self) -> anyhow::Result<()> {
        self.file.set_len(0)?;
        self.file.sync_data()?;
        Ok(())
    }

    pub fn read_all(sc: &SidecarHandle) -> anyhow::Result<Vec<PendingEntry>> {
        let path = sc.pending_log_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let f = std::fs::File::open(path)?;
        let reader = BufReader::new(f);
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<PendingEntry>(&line) {
                Ok(e) => entries.push(e),
                Err(_) => break,
            }
        }
        Ok(entries)
    }
}
