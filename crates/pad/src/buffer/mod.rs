pub mod clipboard;
pub mod line_endings;
pub mod search;
pub mod sidecar;
pub mod undo;
pub use line_endings::LineEnding;

use clipboard::LineClipboard;
use ropey::Rope;
use std::path::Path;
use undo::{Snapshot, UndoStack};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPos {
    pub line: usize,
    pub col: usize,
}

pub struct Buffer {
    rope: Rope,
    cursor: CursorPos,
    dirty: bool,
    pref_col: usize,
    line_ending: LineEnding,
    clipboard: LineClipboard,
    undo: UndoStack,
}

impl Buffer {
    pub fn empty() -> Self {
        Self {
            rope: Rope::new(),
            cursor: CursorPos { line: 0, col: 0 },
            dirty: false,
            pref_col: 0,
            line_ending: LineEnding::Lf,
            clipboard: LineClipboard::default(),
            undo: UndoStack::new(),
        }
    }

    pub fn from_text(s: &str) -> Self {
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        Self {
            rope: Rope::from_str(&normalized),
            cursor: CursorPos { line: 0, col: 0 },
            dirty: false,
            pref_col: 0,
            line_ending: LineEnding::Lf,
            clipboard: LineClipboard::default(),
            undo: UndoStack::new(),
        }
    }

    pub fn from_text_with_ending(s: &str) -> Self {
        let ending = LineEnding::detect(s);
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        Self {
            rope: Rope::from_str(&normalized),
            cursor: CursorPos { line: 0, col: 0 },
            dirty: false,
            pref_col: 0,
            line_ending: ending,
            clipboard: LineClipboard::default(),
            undo: UndoStack::new(),
        }
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn cursor(&self) -> CursorPos {
        self.cursor
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    pub fn line(&self, idx: usize) -> String {
        if idx >= self.rope.len_lines() {
            return String::new();
        }
        let l = self.rope.line(idx);
        let s = l.to_string();
        s.strip_suffix('\n').map(|x| x.to_string()).unwrap_or(s)
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn serialize_for_save(&self) -> String {
        let text = self.rope.to_string();
        match self.line_ending {
            LineEnding::Lf => text,
            LineEnding::Crlf => text.replace('\n', "\r\n"),
            LineEnding::Cr => text.replace('\n', "\r"),
        }
    }

    pub fn move_cursor_to(&mut self, pos: CursorPos) {
        self.cursor = self.clamp(pos);
        self.pref_col = self.cursor.col;
    }

    pub fn move_left(&mut self) {
        if self.cursor.col > 0 {
            self.cursor.col -= 1;
        } else if self.cursor.line > 0 {
            self.cursor.line -= 1;
            self.cursor.col = self.line(self.cursor.line).chars().count();
        }
        self.pref_col = self.cursor.col;
    }

    pub fn move_right(&mut self) {
        let line_len = self.line(self.cursor.line).chars().count();
        if self.cursor.col < line_len {
            self.cursor.col += 1;
        } else if self.cursor.line + 1 < self.line_count() {
            self.cursor.line += 1;
            self.cursor.col = 0;
        }
        self.pref_col = self.cursor.col;
    }

    pub fn move_up(&mut self) {
        if self.cursor.line == 0 {
            return;
        }
        self.cursor.line -= 1;
        let line_len = self.line(self.cursor.line).chars().count();
        self.cursor.col = self.pref_col.min(line_len);
    }

    pub fn move_down(&mut self) {
        if self.cursor.line + 1 >= self.line_count() {
            return;
        }
        self.cursor.line += 1;
        let line_len = self.line(self.cursor.line).chars().count();
        self.cursor.col = self.pref_col.min(line_len);
    }

    /// Nano's Ctrl-A / Home — jump to column 0 of the current line.
    pub fn move_to_line_start(&mut self) {
        self.cursor.col = 0;
        self.pref_col = 0;
    }

    /// Nano's Ctrl-E / End — jump to end of the current line (just BEFORE
    /// any trailing '\n', so subsequent typing stays on the same line).
    pub fn move_to_line_end(&mut self) {
        let len = self.line(self.cursor.line).chars().count();
        self.cursor.col = len;
        self.pref_col = len;
    }

    /// Nano's M-\\ or M-< — jump to the very top.
    pub fn move_to_document_start(&mut self) {
        self.cursor.line = 0;
        self.cursor.col = 0;
        self.pref_col = 0;
    }

    /// PageDown — move cursor down by `n` lines, clamped so it stays off
    /// the trailing-empty line of a doc that ends with '\n'. The caller
    /// (typically the TUI handler) picks `n` based on the editor pane's
    /// visible row count; the viewport then auto-scrolls in
    /// `editor_view::render` so the cursor stays visible.
    pub fn page_down(&mut self, n: usize) {
        let total = self.rope.len_chars();
        let last_is_nl = total > 0 && self.rope.char(total - 1) == '\n';
        let max_line = if last_is_nl && self.line_count() >= 2 {
            self.line_count() - 2
        } else {
            self.line_count() - 1
        };
        let target = (self.cursor.line + n).min(max_line);
        self.cursor.line = target;
        let line_len = self.line(target).chars().count();
        self.cursor.col = self.pref_col.min(line_len);
    }

    /// PageUp — move cursor up by `n` lines, clamped at line 0.
    pub fn page_up(&mut self, n: usize) {
        let target = self.cursor.line.saturating_sub(n);
        self.cursor.line = target;
        let line_len = self.line(target).chars().count();
        self.cursor.col = self.pref_col.min(line_len);
    }

    /// Nano's M-/ or M-> — jump to end of meaningful content. For docs that
    /// end with '\n' (Etherpad's invariant when shared) this is the end of
    /// the last NON-EMPTY line, not the trailing-empty line — typing there
    /// would otherwise need the trailing-'\n' synthesis path in
    /// `insert_char` and the UX is "land where the content actually ends".
    pub fn move_to_document_end(&mut self) {
        let total = self.rope.len_chars();
        if total == 0 {
            self.cursor = CursorPos { line: 0, col: 0 };
            self.pref_col = 0;
            return;
        }
        let last_is_nl = self.rope.char(total - 1) == '\n';
        let target_line = if last_is_nl && self.line_count() >= 2 {
            self.line_count() - 2
        } else {
            self.line_count() - 1
        };
        let target_col = self.line(target_line).chars().count();
        self.cursor = CursorPos {
            line: target_line,
            col: target_col,
        };
        self.pref_col = target_col;
    }

    /// Insert a single char at the cursor and advance. Returns
    /// `(rope_offset_of_insert, text_actually_inserted)` so callers building
    /// outbound changesets can use the SAME bytes that landed in the rope —
    /// not the user's raw keystroke. Most of the time `text_actually_inserted`
    /// equals `c.to_string()`, but on the trailing-empty line we insert
    /// `c` followed by `\n` to preserve Etherpad's "doc always ends with \n"
    /// invariant (without that extra `\n`, the typed char strands the
    /// existing trailing `\n` mid-document and the browser's line assembler
    /// asserts "line assembler not finished").
    pub fn insert_char(&mut self, c: char) -> (u32, String) {
        let char_idx = self.cursor_char_idx();
        let total = self.rope.len_chars();
        let on_trailing_empty =
            c != '\n' && total > 0 && char_idx == total && self.rope.char(total - 1) == '\n';
        if on_trailing_empty {
            // Synthesize the missing line terminator so the new content
            // becomes a proper line. The user typed `c`; we durably insert
            // `c\n` so the line carrying `c` ends with a newline AND a fresh
            // trailing-empty line still exists past it.
            self.rope.insert_char(char_idx, c);
            self.rope.insert_char(char_idx + 1, '\n');
            self.dirty = true;
            self.cursor.col = 1;
            self.pref_col = 1;
            let mut text = String::with_capacity(2);
            text.push(c);
            text.push('\n');
            return (char_idx as u32, text);
        }
        self.rope.insert_char(char_idx, c);
        self.dirty = true;
        if c == '\n' {
            self.cursor.line += 1;
            self.cursor.col = 0;
        } else {
            self.cursor.col += 1;
        }
        self.pref_col = self.cursor.col;
        (char_idx as u32, c.to_string())
    }

    /// Insert `s` at the cursor in one shot. Returns
    /// `(rope_offset_of_insert, text_actually_inserted)` — see
    /// [`insert_char`] for why the inserted text can differ from `s`.
    pub fn insert_str(&mut self, s: &str) -> (u32, String) {
        // Normalize line terminators. Many terminals deliver bracketed
        // paste with '\r' (lone CR, classic Mac) or '\r\n' (Windows
        // clipboard / many web pages copied via xclip), and crossterm
        // hands those through to us verbatim. Etherpad's pad text is
        // strictly '\n'-terminated; '\r' bytes don't split lines on the
        // server but render as "cursor to col 0" in the terminal — so
        // without normalization the user saw the paste appear correct
        // in the terminal but the server-side pad ended up as one long
        // line. Replace CRLF first so we don't double-convert a CR
        // that's part of a CRLF pair.
        let normalized: String;
        let s = if s.contains('\r') {
            normalized = s.replace("\r\n", "\n").replace('\r', "\n");
            normalized.as_str()
        } else {
            s
        };
        if s.is_empty() {
            return (self.cursor_char_idx() as u32, String::new());
        }
        let char_idx = self.cursor_char_idx();
        let total = self.rope.len_chars();
        // Same trailing-empty detection as `insert_char`. When the cursor
        // sits at the implicit trailing-empty line (one past the last
        // '\n'), inserting raw bytes would push past the doc's trailing
        // '\n' and break Etherpad's invariant. Synthesize a single
        // trailing '\n' at the END of the whole pasted block — NOT
        // after the first char.
        //
        // The earlier per-char loop synthesized "c\n" via the first
        // insert_char and then appended the rest after the synth-\n in
        // the rope (correctly), but the accumulator captured "c\n" +
        // rest with the '\n' BETWEEN them — so the outbound changeset's
        // bank didn't match what landed in the rope and the server
        // ended up with content split across two lines while the local
        // buffer had it on one (visible to the user as "pasting big
        // content goes backwards", since the divergence accumulated
        // strangely under sustained inserts). Doing one rope.insert
        // with one synth-\n keeps the rope and the returned text
        // byte-identical.
        let on_trailing_empty = total > 0 && char_idx == total && self.rope.char(total - 1) == '\n';
        let needs_synth_nl = on_trailing_empty && !s.ends_with('\n');
        let actual_text: String = if needs_synth_nl {
            let mut owned = String::with_capacity(s.len() + 1);
            owned.push_str(s);
            owned.push('\n');
            owned
        } else {
            s.to_string()
        };
        self.rope.insert(char_idx, &actual_text);
        self.dirty = true;
        // Cursor lands at the end of the USER-typed content. The synth
        // '\n' (if any) is implementation detail — cursor should NOT
        // sit on the new trailing-empty line.
        let user_nl_count = s.matches('\n').count();
        let last_line_chars = s
            .rsplit('\n')
            .next()
            .map(|t| t.chars().count())
            .unwrap_or(0);
        if user_nl_count > 0 {
            self.cursor.line += user_nl_count;
            self.cursor.col = last_line_chars;
        } else {
            self.cursor.col += s.chars().count();
        }
        self.pref_col = self.cursor.col;
        (char_idx as u32, actual_text)
    }

    /// Backspace. Returns `Some((offset_of_deleted_char, deleted_string))`
    /// if a char was actually removed; `None` when the buffer refused
    /// (cursor at start-of-doc, OR removing the only trailing '\n' would
    /// strand the doc without one — Etherpad needs every pad to end with
    /// '\n' or the browser-side applyToAttribution / setDocAText crashes).
    /// Callers that emit outbound changesets MUST gate the send on `Some`
    /// — sending a wire that strands the trailing '\n' kicks the watching
    /// browser session off the pad.
    pub fn backspace(&mut self) -> Option<(u32, String)> {
        let char_idx = self.cursor_char_idx();
        if char_idx == 0 {
            return None;
        }
        let prev = self.rope.char(char_idx - 1);
        let total = self.rope.len_chars();
        let would_strand_trailing_nl =
            prev == '\n' && char_idx == total && (total < 2 || self.rope.char(total - 2) != '\n');
        if would_strand_trailing_nl {
            return None;
        }
        // Capture previous line's length BEFORE mutation when we'll need it.
        let prev_line_len = if prev == '\n' && self.cursor.line > 0 {
            self.line(self.cursor.line - 1).chars().count()
        } else {
            0
        };
        self.rope.remove(char_idx - 1..char_idx);
        self.dirty = true;
        if prev == '\n' {
            self.cursor.line -= 1;
            self.cursor.col = prev_line_len;
        } else {
            self.cursor.col -= 1;
        }
        self.pref_col = self.cursor.col;
        Some((char_idx as u32 - 1, prev.to_string()))
    }

    /// Delete the char at the cursor (Delete-forward / Ctrl-D). Returns
    /// `Some((offset_of_deleted_char, deleted_string))` if a char was
    /// actually removed; `None` when nothing-to-delete OR removing would
    /// strand the trailing '\n'. Callers MUST gate outbound changesets on
    /// `Some` — see [`backspace`] for the same trailing-'\n' rationale.
    pub fn delete_char_forward(&mut self) -> Option<(u32, String)> {
        let char_idx = self.cursor_char_idx();
        if char_idx >= self.rope.len_chars() {
            return None;
        }
        let total = self.rope.len_chars();
        // Mirror backspace's invariant guard, in the symmetric direction:
        // if the char-at-cursor is the only '\n' AND it sits at the doc
        // end, removing it would leave the pad without a trailing '\n'.
        if char_idx + 1 == total
            && self.rope.char(char_idx) == '\n'
            && !self.rope.slice(0..char_idx).chars().any(|c| c == '\n')
        {
            return None;
        }
        let deleted = self.rope.char(char_idx).to_string();
        self.rope.remove(char_idx..char_idx + 1);
        self.dirty = true;
        Some((char_idx as u32, deleted))
    }

    pub(crate) fn cursor_char_idx(&self) -> usize {
        let line_start = self.rope.line_to_char(self.cursor.line);
        let line = self.line(self.cursor.line);
        let col_chars = line.chars().take(self.cursor.col).count();
        line_start + col_chars
    }

    fn clamp(&self, pos: CursorPos) -> CursorPos {
        let line = pos.line.min(self.line_count().saturating_sub(1));
        let max_col = self.line(line).chars().count();
        CursorPos {
            line,
            col: pos.col.min(max_col),
        }
    }

    pub fn cursor_offset(&self) -> u32 {
        self.cursor_char_idx() as u32
    }

    pub fn load_from_file(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|e| anyhow::anyhow!("file is not valid UTF-8: {e}"))?;
                Ok(Self::from_text_with_ending(text))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::empty()),
            Err(e) => Err(anyhow::anyhow!("read failed: {e}")),
        }
    }

    /// Save to `path` without a window where the file is half written: the
    /// text goes to a temp file in the same directory, is synced, and then
    /// renamed over the target. A symlink is followed (the target is
    /// replaced, not the link), and an existing file keeps its permissions.
    /// Where a temp file or the rename is not possible the file is written
    /// in place instead.
    pub fn save_to_file(&mut self, path: &Path) -> anyhow::Result<()> {
        let text = self.serialize_for_save();
        write_atomic(path, text.as_bytes()).map_err(|e| anyhow::anyhow!("write failed: {e}"))?;
        self.mark_clean();
        Ok(())
    }

    /// Length of the rope in chars (Etherpad changeset units).
    pub fn text_len(&self) -> u32 {
        self.rope.len_chars() as u32
    }

    /// Wipe and replace the rope content. Used by the share layer when
    /// applying a remote changeset whose effect was already computed against
    /// `text()`. Marks the buffer dirty.
    pub fn replace_all_text(&mut self, new_text: &str) {
        self.rope = Rope::from_str(new_text);
        self.dirty = true;
    }

    /// Cut the line under the cursor. Returns `(char_offset_of_cut_start,
    /// cut_text)` so the caller can emit a matching outbound Changeset when
    /// shared. Returns None if there was nothing to cut.
    ///
    /// **Invariant:** if cutting would empty the rope AND the final char is
    /// a `\n`, the trailing `\n` is preserved. Etherpad's pad text invariant
    /// is "always ends with `\n`"; an empty pad makes downstream browser
    /// clients crash in `applyChangesetToDocument:offsetOfEntry` trying to
    /// walk an empty `rep.lines`.
    pub fn cut_line(&mut self) -> Option<(u32, String)> {
        let line_idx = self.cursor.line;
        if line_idx >= self.rope.len_lines() {
            return None;
        }
        let line_start = self.rope.line_to_char(line_idx);
        let raw_end = if line_idx + 1 < self.rope.len_lines() {
            self.rope.line_to_char(line_idx + 1)
        } else {
            self.rope.len_chars()
        };
        if line_start == raw_end {
            return None;
        }
        let would_empty = line_start == 0 && raw_end == self.rope.len_chars();
        let last_is_nl = raw_end > 0 && self.rope.char(raw_end - 1) == '\n';
        let line_end = if would_empty && last_is_nl {
            raw_end - 1
        } else {
            raw_end
        };
        if line_start == line_end {
            return None;
        }
        let cut: String = self.rope.slice(line_start..line_end).into();
        self.clipboard.last_cut = Some(cut.clone());
        self.rope.remove(line_start..line_end);
        self.dirty = true;
        if self.cursor.line >= self.line_count() && self.cursor.line > 0 {
            self.cursor.line -= 1;
        }
        self.cursor.col = 0;
        self.pref_col = 0;
        Some((line_start as u32, cut))
    }

    /// Paste the most recent cut at the start of the current line. Returns
    /// `(char_offset_of_paste_start, pasted_text)` so the caller can emit a
    /// matching outbound Changeset when shared. Returns None if nothing to
    /// paste.
    pub fn uncut(&mut self) -> Option<(u32, String)> {
        let text = self.clipboard.last_cut.clone()?;
        let line_start = self.rope.line_to_char(self.cursor.line);
        self.rope.insert(line_start, &text);
        self.dirty = true;
        let lines_in_paste = text.matches('\n').count();
        if lines_in_paste > 0 {
            self.cursor.line += lines_in_paste;
            self.cursor.col = 0;
        } else {
            self.cursor.col = text.chars().count();
        }
        self.pref_col = self.cursor.col;
        Some((line_start as u32, text))
    }

    pub fn search_forward(&self, needle: &str) -> Option<CursorPos> {
        let start = self.cursor_char_idx();
        search::search_forward(&self.rope, needle, start)
    }

    /// Replace the first occurrence of `needle` at-or-after the cursor with
    /// `replacement`. Returns `Some(rope_offset_where_needle_started)` on
    /// success — the caller needs this offset to construct an outbound
    /// changeset when shared. Returns `None` if `needle` isn't found.
    /// Also advances the cursor to just after the replacement so a
    /// follow-up `replace_one` makes forward progress (without this, a
    /// replacement that contains the needle — e.g. replace "a" → "aa" —
    /// would loop on the same position forever).
    pub fn replace_one(&mut self, needle: &str, replacement: &str) -> Option<u32> {
        let pos = self.search_forward(needle)?;
        let start_char = self.rope.line_to_char(pos.line) + pos.col;
        let needle_chars = needle.chars().count();
        self.rope.remove(start_char..start_char + needle_chars);
        self.rope.insert(start_char, replacement);
        self.dirty = true;
        // Advance cursor past the replacement so the next search starts
        // beyond it.
        let after = start_char + replacement.chars().count();
        self.cursor = self.clamp_offset_to_cursor_pos(after);
        self.pref_col = self.cursor.col;
        Some(start_char as u32)
    }

    /// Bulk replace — finds every occurrence of `needle` from the start of
    /// the document and replaces it with `replacement`. Returns the count
    /// of replacements made. Callers that need to emit changesets per
    /// replacement (e.g. the shared-pad replace path in app.rs) MUST drive
    /// the loop themselves with `replace_one` so they can capture the
    /// pre-mutation text for each step.
    pub fn replace_all(&mut self, needle: &str, replacement: &str) -> usize {
        if needle.is_empty() {
            return 0;
        }
        let saved = self.cursor;
        self.move_cursor_to(CursorPos { line: 0, col: 0 });
        let mut count = 0;
        while self.replace_one(needle, replacement).is_some() {
            count += 1;
        }
        self.move_cursor_to(saved);
        count
    }

    fn clamp_offset_to_cursor_pos(&self, offset: usize) -> CursorPos {
        let total = self.rope.len_chars();
        let off = offset.min(total);
        let line = self.rope.char_to_line(off);
        let line_start = self.rope.line_to_char(line);
        CursorPos {
            line,
            col: off - line_start,
        }
    }

    pub fn snapshot_for_undo(&mut self) {
        self.undo.push(Snapshot {
            rope: self.rope.clone(),
            cursor: self.cursor,
        });
    }

    pub fn undo(&mut self) {
        let Some(prev) = self.undo.past.pop() else {
            return;
        };
        let now = Snapshot {
            rope: self.rope.clone(),
            cursor: self.cursor,
        };
        self.undo.future.push(now);
        self.rope = prev.rope;
        self.cursor = prev.cursor;
        self.pref_col = self.cursor.col;
        self.dirty = true;
    }

    pub fn redo(&mut self) {
        let Some(next) = self.undo.future.pop() else {
            return;
        };
        let now = Snapshot {
            rope: self.rope.clone(),
            cursor: self.cursor,
        };
        self.undo.past.push(now);
        self.rope = next.rope;
        self.cursor = next.cursor;
        self.pref_col = self.cursor.col;
        self.dirty = true;
    }
}

/// Save `data` to `path`, atomically where the file system allows it. When
/// the temp-file-and-rename route is not available (a directory the user
/// cannot write to, a dangling symlink, a single bind-mounted file), fall
/// back to writing the file in place, as `pad` did before.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    match try_write_atomic(path, data) {
        Ok(()) => Ok(()),
        Err(AtomicError::Unavailable) => std::fs::write(path, data),
        Err(AtomicError::Write(e)) => Err(e),
    }
}

enum AtomicError {
    /// The temp file or the rename could not be done. The target is
    /// untouched, so an in-place write is still worth trying.
    Unavailable,
    /// Writing the data itself failed (for example a full disk). An
    /// in-place write would truncate the file and most likely fail too.
    Write(std::io::Error),
}

fn try_write_atomic(path: &Path, data: &[u8]) -> Result<(), AtomicError> {
    use std::io::Write;
    let target = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::canonicalize(path).map_err(|_| AtomicError::Unavailable)?
    } else {
        path.to_path_buf()
    };
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let perms = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let (mut f, tmp) =
        open_temp(&dir, &name, perms.as_ref()).map_err(|_| AtomicError::Unavailable)?;
    let res = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        // On Unix the mode was set on the fd before any data went in. On
        // other platforms this is only the read-only flag; set it last so
        // the write above is not refused.
        #[cfg(not(unix))]
        if let Some(p) = &perms {
            f.set_permissions(p.clone())?;
        }
        Ok(())
    })()
    .map_err(AtomicError::Write);
    drop(f);
    let res =
        res.and_then(|()| std::fs::rename(&tmp, &target).map_err(|_| AtomicError::Unavailable));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Create a fresh, empty temp file next to the target. On Unix it is
/// created 0600, and when the target exists its mode is copied onto the
/// open fd before anything is written, so the contents of a private file
/// are never readable by others, even for a moment.
fn open_temp(
    dir: &Path,
    name: &str,
    perms: Option<&std::fs::Permissions>,
) -> std::io::Result<(std::fs::File, std::path::PathBuf)> {
    for n in 0..100u32 {
        let tmp = dir.join(format!(".{name}.pad-save-{}-{n}", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if perms.is_some() {
                opts.mode(0o600);
            }
        }
        let f = match opts.open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        #[cfg(unix)]
        if let Some(p) = perms
            && let Err(e) = f.set_permissions(p.clone())
        {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        #[cfg(not(unix))]
        let _ = perms;
        return Ok((f, tmp));
    }
    Err(std::io::Error::other("no free temp file name"))
}

#[cfg(all(test, unix))]
mod save_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn temp_file_for_a_private_target_is_private_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let perms = std::fs::Permissions::from_mode(0o600);
        let (f, tmp) = open_temp(dir.path(), "secret.txt", Some(&perms)).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 0);
        assert_eq!(mode(&tmp), 0o600);
    }

    #[test]
    fn temp_file_takes_the_target_mode_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let perms = std::fs::Permissions::from_mode(0o640);
        let (f, tmp) = open_temp(dir.path(), "shared.txt", Some(&perms)).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 0);
        assert_eq!(mode(&tmp), 0o640);
    }
}
