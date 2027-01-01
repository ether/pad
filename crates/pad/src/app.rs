use crate::buffer::Buffer;
use crate::buffer::sidecar::{PendingEntry, PendingLog, SidecarHandle};
use crate::cli::Mode;
use crate::config::paths;
use crate::keymap::KeyAction;
use crate::share::ShareState;
use crate::tui::Tui;
use std::path::PathBuf;
use std::time::Duration;

pub enum AppState {
    Editing,
    SaveAsPrompt(String),
    DirtyExitPrompt,
    SearchPrompt(String),
    ReplaceFromPrompt(String),
    ReplaceToPrompt {
        from: String,
        to: String,
    },
    GotoLinePrompt(String),
    /// Save As named a file that already exists.
    OverwritePrompt(PathBuf),
    InsertFilePrompt(String),
    HelpOverlay,
    FlashMessage(String),
    CollisionPrompt {
        remote_text: String,
        remote_base: String,
        pad_id: String,
    },
    SharePadNamePrompt(String),
    /// Asks before the first upload of a buffer to `remote`.
    ConsentPrompt {
        remote: String,
        message: String,
    },
    ShareOverlay {
        url: String,
        qr: String,
    },
}

/// Half-built share state — connect succeeded, but the remote had content and
/// we're waiting for the user's E/D/C choice.
pub struct PendingShare {
    pub remote_base: String,
    pub pad_id: String,
    pub handles: crate::share::network::NetworkHandles,
}

/// A share whose connection is being set up in the background, so the editor
/// keeps running (and the user can cancel) while the server answers.
pub struct Connecting {
    pub remote_base: String,
    pub pad_id: String,
    pub task: tokio::task::JoinHandle<
        Result<crate::share::network::NetworkHandles, crate::share::network::ConnectError>,
    >,
}

pub struct App {
    pub buffer: Buffer,
    pub sidecar: SidecarHandle,
    pub pending_log: PendingLog,
    pub file_path: Option<PathBuf>,
    pub file_label: String,
    pub state: AppState,
    pub share: Option<ShareState>,
    pub pending_share: Option<PendingShare>,
    pub connecting: Option<Connecting>,
    /// Where `config.json` lives. Tests point it at a temp dir.
    pub config_dir: PathBuf,
    pub show_authors: bool,
    quit_requested: bool,
}

impl App {
    pub fn from_mode(mode: Mode) -> anyhow::Result<Self> {
        Self::from_mode_in(mode, &paths::state_root())
    }

    /// [`Self::from_mode`] with the sidecar state kept under `state_root`.
    pub fn from_mode_in(mode: Mode, state_root: &std::path::Path) -> anyhow::Result<Self> {
        let state_root = state_root.to_path_buf();
        std::fs::create_dir_all(&state_root)?;
        crate::buffer::sidecar::prune_empty(&state_root);
        let (buffer, sidecar, file_path, file_label) = match mode {
            Mode::Untitled => {
                let sc = SidecarHandle::new_untitled(&state_root)?;
                (Buffer::empty(), sc, None, "New Buffer".to_string())
            }
            Mode::OpenFile(path) => {
                let sc = SidecarHandle::for_file(&state_root, &path)?;
                let buf = Buffer::load_from_file(&path)?;
                let label = path.display().to_string();
                (buf, sc, Some(path), label)
            }
            Mode::Recover | Mode::Restore | Mode::Setup | Mode::JoinUrl(_) => {
                unreachable!("dispatched by main()")
            }
        };
        let pending_log = PendingLog::open(&sidecar)?;
        Ok(Self {
            buffer,
            sidecar,
            pending_log,
            file_path,
            file_label,
            state: AppState::Editing,
            share: None,
            pending_share: None,
            connecting: None,
            config_dir: paths::config_root(),
            show_authors: false,
            quit_requested: false,
        })
    }

    pub async fn run(&mut self, tui: &mut Tui) -> anyhow::Result<()> {
        let mut keys = crate::input::spawn_event_task();
        let mut last_title = String::new();
        while !self.quit_requested {
            // Update window title if it changed (cheap; OSC 2 is small).
            let title = self.window_title();
            if title != last_title {
                let _ = tui.set_title(&title);
                last_title = title;
            }
            // Drain inbound + presence from share (non-blocking) before drawing.
            self.drain_share_channels()?;
            self.poll_connecting().await?;

            let prompt: Option<(&str, &str)> = match &self.state {
                AppState::SaveAsPrompt(input) => Some(("File Name to Write", input.as_str())),
                AppState::DirtyExitPrompt => Some(("Save modified buffer? (Y/N, ^C cancel)", "")),
                AppState::SearchPrompt(input) => Some(("Search", input.as_str())),
                AppState::ReplaceFromPrompt(input) => Some(("Search (to replace)", input.as_str())),
                AppState::ReplaceToPrompt { to, .. } => Some(("Replacement", to.as_str())),
                AppState::GotoLinePrompt(input) => Some(("Goto line", input.as_str())),
                AppState::OverwritePrompt(_) => Some(("File exists. Overwrite? (Y/N)", "")),
                AppState::InsertFilePrompt(input) => Some(("File to insert", input.as_str())),
                AppState::FlashMessage(msg) => Some(("", msg.as_str())),
                AppState::CollisionPrompt { .. } => Some((
                    "Pad already has content",
                    "[E]dit existing  [D]ifferent name  [C]ancel",
                )),
                AppState::SharePadNamePrompt(input) => Some(("Pad name", input.as_str())),
                AppState::ConsentPrompt { message, .. } => {
                    Some(("Share this buffer?", message.as_str()))
                }
                _ => None,
            };
            let show_help = matches!(self.state, AppState::HelpOverlay);
            let share_overlay = if let AppState::ShareOverlay { url, qr } = &self.state {
                Some((url.as_str(), qr.as_str()))
            } else {
                None
            };
            let share_badge = self
                .share
                .as_ref()
                .map(|s| crate::tui::status_bar::ShareBadge {
                    author_count: s.authors.len(),
                    url: s.share_url(),
                });
            let authors_vec: Vec<String>;
            let authors_arg = if self.show_authors {
                if let Some(s) = &self.share {
                    authors_vec = s.authors.iter().cloned().collect();
                    Some((authors_vec.as_slice(), s.author_id.as_str()))
                } else {
                    None
                }
            } else {
                None
            };
            tui.draw(crate::tui::DrawInputs {
                buffer: &self.buffer,
                file_label: &self.file_label,
                prompt,
                show_help,
                share: share_badge,
                share_overlay,
                authors: authors_arg,
            })?;

            let tick = tokio::time::sleep(Duration::from_millis(50));
            tokio::pin!(tick);
            tokio::select! {
                Some(action) = keys.recv() => { self.handle(action).await?; }
                _ = &mut tick => {}
            }
        }
        // Clean exit: nothing is left to recover, so remove the sidecar
        // unless it holds snapshots.
        let _ = self.sidecar.remove_if_empty();
        Ok(())
    }

    fn drain_share_channels(&mut self) -> anyhow::Result<()> {
        let Some(share) = self.share.as_mut() else {
            return Ok(());
        };
        if share.outbound.pending_len() > 50 && !share.events_rx.is_empty() {
            let _ = self.sidecar.pre_merge_snapshot(&self.buffer);
        }
        // When the local text and the pad can no longer be kept in step,
        // or the connection is gone, stop sharing instead of sending edits
        // that would land in the wrong place. The buffer keeps everything
        // typed so far.
        if let Some(reason) = share.drain(&mut self.buffer) {
            if let Some(share) = self.share.take() {
                share.unshare();
            }
            let _ = self.sidecar.pre_merge_snapshot(&self.buffer);
            self.state = AppState::FlashMessage(format!(
                "Sharing stopped: {reason}. Edits stay local; save to keep them."
            ));
        }
        Ok(())
    }

    async fn handle(&mut self, action: KeyAction) -> anyhow::Result<()> {
        match &self.state {
            AppState::Editing => self.handle_editing(action).await,
            AppState::SaveAsPrompt(_) => self.handle_save_prompt(action),
            AppState::DirtyExitPrompt => self.handle_dirty_prompt(action),
            AppState::SearchPrompt(_) => self.handle_search_prompt(action),
            AppState::ReplaceFromPrompt(_) => self.handle_replace_from(action),
            AppState::ReplaceToPrompt { .. } => self.handle_replace_to(action),
            AppState::GotoLinePrompt(_) => self.handle_goto_line(action),
            AppState::OverwritePrompt(_) => self.handle_overwrite_prompt(action),
            AppState::InsertFilePrompt(_) => self.handle_insert_file(action),
            AppState::CollisionPrompt { .. } => self.handle_collision(action).await,
            AppState::SharePadNamePrompt(_) => self.handle_share_pad_name(action).await,
            AppState::ConsentPrompt { .. } => self.handle_consent(action).await,
            AppState::ShareOverlay { .. } => {
                self.state = AppState::Editing;
                Box::pin(self.handle_editing(action)).await
            }
            AppState::HelpOverlay | AppState::FlashMessage(_) => {
                self.state = AppState::Editing;
                Box::pin(self.handle_editing(action)).await
            }
        }
    }

    async fn handle_editing(&mut self, action: KeyAction) -> anyhow::Result<()> {
        match action {
            KeyAction::InsertChar(c) => {
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                let (actual_pos, actual_text) = self.buffer.insert_char(c);
                self.pending_log.append(&PendingEntry::Insert {
                    offset: actual_pos,
                    text: actual_text.clone(),
                })?;
                if let Some(share) = self.share.as_mut() {
                    let pre_text = pre_text.unwrap();
                    let cs = crate::share::bridge::changeset_for_insert(
                        &pre_text,
                        actual_pos,
                        &actual_text,
                    );
                    share.outbound.send_edit(cs);
                }
            }
            KeyAction::InsertText(s) => {
                // Atomic paste — one snapshot, one buffer mutation, one
                // outbound Changeset. Bracketed paste from the terminal
                // arrives here as a single chunk.
                if s.is_empty() {
                    return Ok(());
                }
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                let (actual_pos, actual_text) = self.buffer.insert_str(&s);
                self.pending_log.append(&PendingEntry::Insert {
                    offset: actual_pos,
                    text: actual_text.clone(),
                })?;
                if let Some(share) = self.share.as_mut() {
                    let pre_text = pre_text.unwrap();
                    let cs = crate::share::bridge::changeset_for_insert(
                        &pre_text,
                        actual_pos,
                        &actual_text,
                    );
                    share.outbound.send_edit(cs);
                }
            }
            KeyAction::Backspace => {
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                if let Some((offset, deleted)) = self.buffer.backspace() {
                    self.pending_log
                        .append(&PendingEntry::Delete { offset, len: 1 })?;
                    if let Some(share) = self.share.as_mut() {
                        let cs = crate::share::bridge::changeset_for_delete(
                            &pre_text.unwrap(),
                            offset,
                            deleted,
                        );
                        share.outbound.send_edit(cs);
                    }
                }
            }
            KeyAction::DeleteForward => {
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                if let Some((offset, deleted)) = self.buffer.delete_char_forward() {
                    self.pending_log
                        .append(&PendingEntry::Delete { offset, len: 1 })?;
                    if let Some(share) = self.share.as_mut() {
                        let cs = crate::share::bridge::changeset_for_delete(
                            &pre_text.unwrap(),
                            offset,
                            deleted,
                        );
                        share.outbound.send_edit(cs);
                    }
                }
            }
            KeyAction::Left => self.buffer.move_left(),
            KeyAction::Right => self.buffer.move_right(),
            KeyAction::Up => self.buffer.move_up(),
            KeyAction::Down => self.buffer.move_down(),
            KeyAction::LineStart => self.buffer.move_to_line_start(),
            KeyAction::LineEnd => self.buffer.move_to_line_end(),
            KeyAction::DocumentStart => self.buffer.move_to_document_start(),
            KeyAction::DocumentEnd => self.buffer.move_to_document_end(),
            // App doesn't directly know the viewport row count — Tui owns
            // that. Until we wire the actual area height through, use a
            // sensible fixed-page (20 lines, ~80% of a typical terminal).
            // The editor_view auto-scroll keeps the cursor visible after
            // these moves regardless of viewport size.
            KeyAction::PageUp => self.buffer.page_up(20),
            KeyAction::PageDown => self.buffer.page_down(20),
            KeyAction::WriteOut => {
                if let Some(p) = self.file_path.clone() {
                    if self.save_or_flash(&p) {
                        self.pending_log.truncate()?;
                    }
                } else {
                    self.state = AppState::SaveAsPrompt(String::new());
                }
            }
            KeyAction::Exit => {
                if self.buffer.is_dirty() {
                    self.state = AppState::DirtyExitPrompt;
                } else {
                    self.quit_requested = true;
                }
            }
            KeyAction::Cut => {
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                if let Some((cut_start, cut_text)) = self.buffer.cut_line()
                    && let Some(share) = self.share.as_mut()
                {
                    let pre_text = pre_text.unwrap();
                    let cs =
                        crate::share::bridge::changeset_for_delete(&pre_text, cut_start, cut_text);
                    share.outbound.send_edit(cs);
                }
            }
            KeyAction::Uncut => {
                self.buffer.snapshot_for_undo();
                let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                if let Some((paste_start, paste_text)) = self.buffer.uncut()
                    && let Some(share) = self.share.as_mut()
                {
                    let pre_text = pre_text.unwrap();
                    let cs = crate::share::bridge::changeset_for_insert(
                        &pre_text,
                        paste_start,
                        &paste_text,
                    );
                    share.outbound.send_edit(cs);
                }
            }
            KeyAction::WhereIs => self.state = AppState::SearchPrompt(String::new()),
            KeyAction::Replace => self.state = AppState::ReplaceFromPrompt(String::new()),
            KeyAction::GotoLine => self.state = AppState::GotoLinePrompt(String::new()),
            KeyAction::InsertFile => self.state = AppState::InsertFilePrompt(String::new()),
            KeyAction::Undo => self.buffer.undo(),
            KeyAction::Redo => self.buffer.redo(),
            KeyAction::Help => self.state = AppState::HelpOverlay,
            KeyAction::CursorPos => {
                let pos = self.buffer.cursor();
                let total = self.buffer.line_count();
                self.state = AppState::FlashMessage(format!(
                    "line {}/{}, col {}",
                    pos.line + 1,
                    total,
                    pos.col + 1
                ));
            }
            KeyAction::Suspend => {
                #[cfg(unix)]
                {
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    unsafe {
                        libc::raise(libc::SIGTSTP);
                    }
                }
            }
            KeyAction::Share => {
                // M-S is the user's "show me the pad URL" shortcut. When
                // already connected, surface the share overlay (URL + QR)
                // so it can be copied or scanned. When NOT connected,
                // start a share with the persisted remote.
                //
                // Earlier behavior toggled connect/disconnect on M-S,
                // which was a footgun — pressing M-S once on a connected
                // pad disconnected the user (with no easy way back),
                // and pressing it a second time hit "No remote configured"
                // when they'd joined via URL (no `pad --setup` ever run).
                if let Some(share) = &self.share {
                    let url = share.share_url();
                    let qr = crate::share::qr::ansi(&url);
                    self.state = AppState::ShareOverlay { url, qr };
                } else if let Some(c) = self.connecting.take() {
                    c.task.abort();
                    self.state = AppState::FlashMessage("Share cancelled.".into());
                } else {
                    let remote = self.persisted_remote();
                    match remote {
                        Some(r) if !self.remote_consented(&r) => {
                            let plain = if r.starts_with("http://") {
                                " The connection is not encrypted."
                            } else {
                                ""
                            };
                            self.state = AppState::ConsentPrompt {
                                message: format!(
                                    "Uploads it to {}; anyone with the link can read it.{plain} \
                                     [Y]es  [N]o",
                                    crate::tui::sanitize::for_message(&r)
                                ),
                                remote: r,
                            };
                        }
                        Some(r) => self.start_share(&r).await?,
                        None => {
                            self.state = AppState::FlashMessage(
                                "No remote configured. Run 'pad --setup' first.".into(),
                            );
                        }
                    }
                }
            }
            KeyAction::ToggleAuthors => self.show_authors = !self.show_authors,
            KeyAction::CopyShareUrl => {
                if let Some(share) = &self.share {
                    let url = share.share_url();
                    let res = crate::share::osc52::copy_to_clipboard(&url);
                    self.state = AppState::FlashMessage(if res.is_ok() {
                        "URL copied (OSC 52)".into()
                    } else {
                        format!("URL: {url}")
                    });
                }
            }
            KeyAction::ReshowQr => {
                if let Some(share) = &self.share {
                    let url = share.share_url();
                    let qr = crate::share::qr::ansi(&url);
                    self.state = AppState::ShareOverlay { url, qr };
                }
            }
            KeyAction::Unbound => {}
        }
        Ok(())
    }

    fn persisted_remote(&self) -> Option<String> {
        crate::config::Config::load_from(&self.config_dir)
            .ok()
            .and_then(|c| c.remote)
    }

    fn remote_consented(&self, remote: &str) -> bool {
        crate::config::Config::load_from(&self.config_dir)
            .is_ok_and(|c| c.consented_remotes.iter().any(|r| r == remote))
    }

    async fn handle_consent(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let prev = std::mem::replace(&mut self.state, AppState::Editing);
        let AppState::ConsentPrompt { remote, .. } = prev else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('y') | KeyAction::InsertChar('Y') => {
                // Share even if the yes cannot be saved; the prompt then
                // comes back next time.
                let saved =
                    crate::config::Config::load_from(&self.config_dir).and_then(|mut cfg| {
                        if !cfg.consented_remotes.contains(&remote) {
                            cfg.consented_remotes.push(remote.clone());
                        }
                        cfg.save_to(&self.config_dir)
                    });
                self.start_share(&remote).await?;
                if let Err(e) = saved {
                    self.state = AppState::FlashMessage(format!(
                        "Sharing; could not save the consent to the config: {e}"
                    ));
                }
                Ok(())
            }
            _ => {
                self.state = AppState::FlashMessage("Not shared.".into());
                Ok(())
            }
        }
    }

    /// Compute the host terminal's window title. Format:
    ///   - shared:   `<pad-id> @ <host>`   e.g. `hello_world @ pad-dev.etherpad.org`
    ///   - file:     `pad — <basename>`    e.g. `pad — README.md`
    ///   - untitled: `pad — New Buffer`
    fn window_title(&self) -> String {
        crate::tui::sanitize::for_message(&self.raw_window_title())
    }

    fn raw_window_title(&self) -> String {
        if let Some(share) = &self.share {
            let host = url::Url::parse(&share.remote_base)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_string()))
                .unwrap_or_else(|| share.remote_base.clone());
            return format!("{} @ {}", share.pad_id, host);
        }
        let basename = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.file_label.clone());
        format!("pad — {}", basename)
    }

    /// The file's stem plus 128 random bits, so a shared pad cannot be
    /// found by guessing the file name.
    fn derive_pad_id(&self) -> anyhow::Result<String> {
        let stem = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string());
        crate::share::new_pad_id(stem.as_deref())
    }

    pub async fn start_share(&mut self, remote: &str) -> anyhow::Result<()> {
        let pad_id = self.derive_pad_id()?;
        self.start_share_with_pad_id(remote, &pad_id).await
    }

    /// Build an App that joins a remote pad. Buffer is seeded from remote's
    /// initial text. No collision check — joining means the remote IS the truth.
    pub async fn from_join_url(p: crate::share::url_parse::ParsedPadUrl) -> anyhow::Result<Self> {
        let handles = crate::share::network::connect(&p.remote_base, &p.pad_id)
            .await
            .map_err(|e| anyhow::anyhow!("connect: {}", e.message))?;
        Self::from_join_handles(&p, handles).await
    }

    /// [`Self::from_join_url`] for a connection made by the caller.
    pub async fn from_join_handles(
        p: &crate::share::url_parse::ParsedPadUrl,
        handles: crate::share::network::NetworkHandles,
    ) -> anyhow::Result<Self> {
        let mut app = Self::from_mode(Mode::Untitled)?;
        app.attach_share(
            &p.remote_base,
            &p.pad_id,
            handles,
            /*seed=*/ false,
            /*from_remote=*/ true,
        )
        .await?;
        Ok(app)
    }

    /// Start connecting to `pad_id` on `remote` in the background. The
    /// editor keeps running; [`Self::poll_connecting`] finishes the share
    /// when the connection is up, or shows why it failed.
    pub async fn start_share_with_pad_id(
        &mut self,
        remote: &str,
        pad_id: &str,
    ) -> anyhow::Result<()> {
        if let Some(old) = self.connecting.take() {
            old.task.abort();
        }
        let (r, p) = (remote.to_string(), pad_id.to_string());
        let task = tokio::spawn(async move { crate::share::network::connect(&r, &p).await });
        self.connecting = Some(Connecting {
            remote_base: remote.to_string(),
            pad_id: pad_id.to_string(),
            task,
        });
        self.state = AppState::FlashMessage(format!(
            "Connecting to {}... (Alt-S cancels)",
            remote.trim_end_matches('/')
        ));
        Ok(())
    }

    /// Finish a background connect started by
    /// [`Self::start_share_with_pad_id`] once it has ended.
    pub async fn poll_connecting(&mut self) -> anyhow::Result<()> {
        if !self
            .connecting
            .as_ref()
            .is_some_and(|c| c.task.is_finished())
        {
            return Ok(());
        }
        // Wait until the user is back at the editor, so the result does
        // not replace a prompt they are answering.
        if !matches!(self.state, AppState::Editing | AppState::FlashMessage(_)) {
            return Ok(());
        }
        let Some(c) = self.connecting.take() else {
            return Ok(());
        };
        match c.task.await {
            Ok(Ok(handles)) => self.finish_share(&c.remote_base, &c.pad_id, handles).await,
            Ok(Err(e)) => {
                self.state = AppState::FlashMessage(format!(
                    "Could not share: {}. Still editing locally.",
                    e.message
                ));
                Ok(())
            }
            Err(_) => {
                self.state = AppState::FlashMessage(
                    "Could not share: the connection attempt failed. Still editing locally.".into(),
                );
                Ok(())
            }
        }
    }

    async fn finish_share(
        &mut self,
        remote: &str,
        pad_id: &str,
        handles: crate::share::network::NetworkHandles,
    ) -> anyhow::Result<()> {
        if crate::share::collision::would_collide(&handles.initial_text)
            && !self.buffer.text().is_empty()
        {
            self.pending_share = Some(PendingShare {
                remote_base: remote.to_string(),
                pad_id: pad_id.to_string(),
                handles,
            });
            let pending = self.pending_share.as_ref().unwrap();
            self.state = AppState::CollisionPrompt {
                remote_text: pending.handles.initial_text.clone(),
                remote_base: remote.to_string(),
                pad_id: pad_id.to_string(),
            };
            return Ok(());
        }
        self.attach_share(
            remote, pad_id, handles, /*seed=*/ true, /*from_remote=*/ false,
        )
        .await
    }

    pub async fn attach_share(
        &mut self,
        remote_base: &str,
        pad_id: &str,
        handles: crate::share::network::NetworkHandles,
        seed_with_local: bool,
        seed_buffer_from_remote: bool,
    ) -> anyhow::Result<()> {
        let auto_show_overlay = !seed_buffer_from_remote;
        // Keep the local text from before the share. Joining has no local
        // text, and the collision "Edit existing" path took its snapshot
        // before it replaced the buffer.
        if seed_with_local {
            let _ = self.sidecar.pre_share_snapshot(&self.buffer);
        }

        if seed_buffer_from_remote {
            self.buffer.replace_all_text(&handles.initial_text);
            self.buffer.mark_clean();
            // Position cursor at end of MEANINGFUL content. Etherpad's pad
            // text always ends with a trailing '\n' (the "empty last line").
            // The cursor MUST sit BEFORE that trailing '\n' — otherwise every
            // insert lands past it and Etherpad's auto-trailing-newline check
            // fires repeatedly, smearing '\n's through the inserted text
            // (user-reported: typing "T7" appeared as "T\n7" in the browser).
            let pos = if handles.initial_text.ends_with('\n') && self.buffer.line_count() >= 2 {
                let line = self.buffer.line_count() - 2;
                crate::buffer::CursorPos {
                    line,
                    col: self.buffer.line(line).chars().count(),
                }
            } else {
                let line = self.buffer.line_count().saturating_sub(1);
                crate::buffer::CursorPos {
                    line,
                    col: self.buffer.line(line).chars().count(),
                }
            };
            self.buffer.move_cursor_to(pos);
        }

        let mut outbound = crate::share::outbound::OutboundQueue::new(handles.outbound_tx);
        if seed_with_local && !self.buffer.text().is_empty() && handles.initial_text.is_empty() {
            let cs = crate::share::bridge::changeset_for_insert("", 0, &self.buffer.text());
            outbound.send_edit(cs);
        }

        let mut authors = std::collections::HashSet::new();
        authors.insert(handles.author_id.clone());

        let url = crate::share::pad_url(remote_base, pad_id);
        let qr = crate::share::qr::ansi(&url);

        self.share = Some(ShareState {
            pad_id: pad_id.into(),
            remote_base: remote_base.into(),
            author_id: handles.author_id,
            outbound,
            events_rx: handles.events_rx,
            presence_rx: handles.presence_rx,
            net_task: handles.task,
            authors,
        });
        // When joining a URL the user already has the URL — don't slam a
        // full-screen QR at them. M-Q (Alt-Q) reshows it on demand.
        if auto_show_overlay {
            self.state = AppState::ShareOverlay { url, qr };
        } else {
            self.state = AppState::FlashMessage(format!("Joined {url}"));
            let _ = qr;
        }
        Ok(())
    }

    fn handle_save_prompt(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::SaveAsPrompt(input) = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                if input.is_empty() {
                    self.state = AppState::Editing;
                    return Ok(());
                }
                let path = PathBuf::from(input.clone());
                if path.exists() && self.file_path.as_ref() != Some(&path) {
                    self.state = AppState::OverwritePrompt(path);
                    return Ok(());
                }
                self.save_as(path)?;
            }
            KeyAction::InsertChar(c) => input.push(c),
            KeyAction::Backspace => {
                input.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    /// Save the buffer to `path`. A failure is shown as a message and the
    /// editor carries on with the buffer intact; it never ends `pad`.
    /// Returns whether the save worked.
    fn save_or_flash(&mut self, path: &std::path::Path) -> bool {
        match self.buffer.save_to_file(path) {
            Ok(()) => true,
            Err(e) => {
                self.state = AppState::FlashMessage(format!("Could not save: {e:#}"));
                false
            }
        }
    }

    fn save_as(&mut self, path: PathBuf) -> anyhow::Result<()> {
        if !self.save_or_flash(&path) {
            return Ok(());
        }
        self.pending_log.truncate()?;
        self.sidecar.set_file_path(path.clone())?;
        self.file_path = Some(path.clone());
        self.file_label = path.display().to_string();
        self.state = AppState::Editing;
        Ok(())
    }

    fn handle_overwrite_prompt(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let prev = std::mem::replace(&mut self.state, AppState::Editing);
        let AppState::OverwritePrompt(path) = prev else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('y') | KeyAction::InsertChar('Y') => self.save_as(path),
            _ => {
                self.state = AppState::SaveAsPrompt(path.display().to_string());
                Ok(())
            }
        }
    }

    fn handle_dirty_prompt(&mut self, action: KeyAction) -> anyhow::Result<()> {
        match action {
            KeyAction::InsertChar('y') | KeyAction::InsertChar('Y') => {
                if let Some(p) = self.file_path.clone() {
                    if self.save_or_flash(&p) {
                        self.pending_log.truncate()?;
                        self.quit_requested = true;
                    }
                } else {
                    self.state = AppState::SaveAsPrompt(String::new());
                }
            }
            KeyAction::InsertChar('n') | KeyAction::InsertChar('N') => {
                // The user chose to drop the changes: drop the keystroke log
                // that holds them too.
                self.pending_log.truncate()?;
                self.quit_requested = true;
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    fn handle_search_prompt(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::SearchPrompt(input) = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                let needle = input.clone();
                self.state = AppState::Editing;
                if let Some(pos) = self.buffer.search_forward(&needle) {
                    self.buffer.move_cursor_to(pos);
                }
            }
            KeyAction::InsertChar(c) => input.push(c),
            KeyAction::Backspace => {
                input.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    fn handle_replace_from(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::ReplaceFromPrompt(input) = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                let from = input.clone();
                self.state = AppState::ReplaceToPrompt {
                    from,
                    to: String::new(),
                };
            }
            KeyAction::InsertChar(c) => input.push(c),
            KeyAction::Backspace => {
                input.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    fn handle_replace_to(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::ReplaceToPrompt { from, to } = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                let (from, to) = (from.clone(), to.clone());
                if from.is_empty() {
                    self.state = AppState::Editing;
                    return Ok(());
                }
                self.buffer.snapshot_for_undo();
                // Drive the loop ourselves rather than calling
                // self.buffer.replace_all — for each replacement we need to
                // capture pre-mutation text and emit an outbound changeset
                // so the server stays in sync with our local view. Earlier
                // bug: handle_replace_to invoked replace_all silently, so
                // shared pads ended up with stale server text and the
                // browser-side display diverged from what the user typed.
                let saved_cursor = self.buffer.cursor();
                self.buffer
                    .move_cursor_to(crate::buffer::CursorPos { line: 0, col: 0 });
                loop {
                    let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                    let Some(start) = self.buffer.replace_one(&from, &to) else {
                        break;
                    };
                    let Some(share) = self.share.as_mut() else {
                        // Local-only mode: replace_one already mutated the
                        // rope; nothing to send.
                        continue;
                    };
                    let pre = pre_text.expect("captured when shared");
                    let cs = crate::share::bridge::changeset_for_replace(&pre, start, &from, &to);
                    share.outbound.send_edit(cs);
                }
                self.buffer.move_cursor_to(saved_cursor);
                self.state = AppState::Editing;
            }
            KeyAction::InsertChar(c) => to.push(c),
            KeyAction::Backspace => {
                to.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    fn handle_goto_line(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::GotoLinePrompt(input) = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                if let Ok(n) = input.trim().parse::<usize>() {
                    let target = n.saturating_sub(1);
                    self.buffer.move_cursor_to(crate::buffer::CursorPos {
                        line: target,
                        col: 0,
                    });
                }
                self.state = AppState::Editing;
            }
            KeyAction::InsertChar(c) if c.is_ascii_digit() => input.push(c),
            KeyAction::Backspace => {
                input.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    fn handle_insert_file(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let AppState::InsertFilePrompt(input) = &mut self.state else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('\n') => {
                let path = std::path::PathBuf::from(input.clone());
                self.state = AppState::Editing;
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok(text) = std::str::from_utf8(&bytes)
                {
                    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                    if normalized.is_empty() {
                        return Ok(());
                    }
                    self.buffer.snapshot_for_undo();
                    // Same shape as the InsertText (paste) path: capture pre-
                    // text BEFORE mutating, mutate via insert_str (which
                    // returns the offset + bytes that actually landed in the
                    // rope — may differ from `normalized` if we're on the
                    // trailing-empty line and need a synthesised '\n'), then
                    // emit a single changeset for the inserted bytes.
                    // Previous code mutated the rope but never sent anything,
                    // so on a shared pad the server-side text diverged
                    // silently.
                    let pre_text = self.share.as_ref().map(|_| self.buffer.text());
                    let (actual_pos, actual_text) = self.buffer.insert_str(&normalized);
                    if let Some(share) = self.share.as_mut() {
                        let pre = pre_text.expect("captured when shared");
                        let cs = crate::share::bridge::changeset_for_insert(
                            &pre,
                            actual_pos,
                            &actual_text,
                        );
                        share.outbound.send_edit(cs);
                    }
                }
            }
            KeyAction::InsertChar(c) => input.push(c),
            KeyAction::Backspace => {
                input.pop();
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }

    async fn handle_collision(&mut self, action: KeyAction) -> anyhow::Result<()> {
        let prev = std::mem::replace(&mut self.state, AppState::Editing);
        let AppState::CollisionPrompt {
            remote_text,
            remote_base,
            pad_id,
        } = prev
        else {
            return Ok(());
        };
        match action {
            KeyAction::InsertChar('e') | KeyAction::InsertChar('E') => {
                let _ = self.sidecar.pre_share_snapshot(&self.buffer);
                self.buffer.replace_all_text(&remote_text);
                let Some(pending) = self.pending_share.take() else {
                    return Ok(());
                };
                self.attach_share(
                    &pending.remote_base,
                    &pending.pad_id,
                    pending.handles,
                    /*seed=*/ false,
                    /*from_remote=*/ false,
                )
                .await?;
            }
            KeyAction::InsertChar('d') | KeyAction::InsertChar('D') => {
                if let Some(p) = self.pending_share.take() {
                    p.handles.task.abort();
                }
                self.state = AppState::SharePadNamePrompt(String::new());
            }
            _ => {
                if let Some(p) = self.pending_share.take() {
                    p.handles.task.abort();
                }
                let _ = (remote_base, pad_id);
            }
        }
        Ok(())
    }

    async fn handle_share_pad_name(&mut self, action: KeyAction) -> anyhow::Result<()> {
        match action {
            KeyAction::InsertChar('\n') => {
                let new_pad_id = match &self.state {
                    AppState::SharePadNamePrompt(s) => s.clone(),
                    _ => return Ok(()),
                };
                self.state = AppState::Editing;
                if !new_pad_id.is_empty()
                    && let Some(remote) = self.persisted_remote()
                {
                    Box::pin(self.start_share_with_pad_id(&remote, &new_pad_id)).await?;
                }
            }
            KeyAction::InsertChar(c) => {
                if let AppState::SharePadNamePrompt(input) = &mut self.state {
                    input.push(c);
                }
            }
            KeyAction::Backspace => {
                if let AppState::SharePadNamePrompt(input) = &mut self.state {
                    input.pop();
                }
            }
            KeyAction::Exit => self.state = AppState::Editing,
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod share_failure_tests {
    //! A share that fails to start, or whose connection goes away, leaves the
    //! editor running with the text intact.
    use super::*;
    use crate::share::outbound::OutboundQueue;

    fn app(dir: &std::path::Path) -> App {
        App::from_mode_in(Mode::Untitled, dir).unwrap()
    }

    #[tokio::test]
    async fn typing_after_the_connection_closed_keeps_editing() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let (_events, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_presence, presence_rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(async { Some("connection lost: reset".to_string()) });
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        app.share = Some(ShareState {
            pad_id: "p".into(),
            remote_base: "http://127.0.0.1:1".into(),
            author_id: "a.me".into(),
            outbound: OutboundQueue::new(tx),
            events_rx,
            presence_rx,
            net_task: task,
            authors: Default::default(),
        });

        app.handle(KeyAction::InsertChar('a'))
            .await
            .expect("typing must not end the editor");
        app.drain_share_channels().unwrap();
        app.handle(KeyAction::InsertChar('b')).await.unwrap();

        assert_eq!(app.buffer.text(), "ab");
        assert!(app.share.is_none(), "sharing stops");
    }

    #[tokio::test]
    async fn stopped_share_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_events, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_presence, presence_rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(async { Some("connection lost: reset".to_string()) });
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        app.share = Some(ShareState {
            pad_id: "p".into(),
            remote_base: "http://127.0.0.1:1".into(),
            author_id: "a.me".into(),
            outbound: OutboundQueue::new(tx),
            events_rx,
            presence_rx,
            net_task: task,
            authors: Default::default(),
        });
        app.drain_share_channels().unwrap();
        let AppState::FlashMessage(msg) = &app.state else {
            panic!("expected a message");
        };
        assert!(msg.contains("connection lost: reset"), "{msg}");
    }

    #[tokio::test]
    async fn share_to_an_unreachable_remote_keeps_editing() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.buffer.insert_str("keep me");
        app.start_share_with_pad_id("http://127.0.0.1:1", "x")
            .await
            .expect("starting a share must not fail the editor");
        // The editor keeps handling keys while the connect runs.
        app.handle(KeyAction::Right).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while app.connecting.is_some() {
                app.poll_connecting().await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("connect finishes");
        let AppState::FlashMessage(msg) = &app.state else {
            panic!("expected a message");
        };
        assert!(msg.starts_with("Could not share"), "{msg}");
        assert!(app.share.is_none());
        assert_eq!(app.buffer.text(), "keep me");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn window_title_drops_control_chars_from_the_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("a\u{7}\u{1b}]52;c;aGk=\u{7}\nb.txt");
        std::fs::write(&path, "x").unwrap();
        let app = App::from_mode_in(Mode::OpenFile(path), dir.path()).unwrap();
        let title = app.window_title();
        assert!(!title.chars().any(|c| c.is_control()), "{title:?}");
        assert!(title.ends_with("a]52;c;aGk=b.txt"), "{title:?}");
    }

    fn config_with_remote(dir: &std::path::Path, remote: &str, consented: bool) {
        let cfg = crate::config::Config {
            remote: Some(remote.into()),
            consented_remotes: if consented {
                vec![remote.into()]
            } else {
                vec![]
            },
            telemetry: false,
        };
        cfg.save_to(dir).unwrap();
    }

    #[tokio::test]
    async fn first_share_to_a_remote_asks_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.config_dir = dir.path().join("config");
        config_with_remote(&app.config_dir, "http://127.0.0.1:1", false);
        app.buffer.insert_str("private notes");

        app.handle(KeyAction::Share).await.unwrap();
        assert!(matches!(app.state, AppState::ConsentPrompt { .. }));
        assert!(app.connecting.is_none(), "nothing is sent before a yes");

        app.handle(KeyAction::InsertChar('n')).await.unwrap();
        assert!(app.connecting.is_none());
        let cfg = crate::config::Config::load_from(&app.config_dir).unwrap();
        assert!(cfg.consented_remotes.is_empty());

        app.handle(KeyAction::Share).await.unwrap();
        app.handle(KeyAction::InsertChar('y')).await.unwrap();
        let c = app.connecting.as_ref().expect("connecting after a yes");
        assert!(c.pad_id.len() >= 22, "{}", c.pad_id);
        let cfg = crate::config::Config::load_from(&app.config_dir).unwrap();
        assert_eq!(
            cfg.consented_remotes,
            vec!["http://127.0.0.1:1".to_string()]
        );
    }

    #[tokio::test]
    async fn consented_remote_shares_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.config_dir = dir.path().join("config");
        config_with_remote(&app.config_dir, "http://127.0.0.1:1", true);
        app.handle(KeyAction::Share).await.unwrap();
        assert!(app.connecting.is_some());
    }

    #[test]
    fn file_pad_ids_are_not_the_bare_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("notes.md");
        std::fs::write(&path, "x").unwrap();
        let app = App::from_mode_in(Mode::OpenFile(path), dir.path()).unwrap();
        let a = app.derive_pad_id().unwrap();
        let b = app.derive_pad_id().unwrap();
        assert_ne!(a, b);
        let suffix = a.strip_prefix("notes-").expect("keeps the stem");
        assert_eq!(suffix.len(), 22);
    }

    #[tokio::test]
    async fn save_as_over_an_existing_file_asks_first() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let other = work.path().join("other.txt");
        std::fs::write(&other, "keep").unwrap();
        let mut app = app(dir.path());
        app.buffer.insert_str("new");
        app.state = AppState::SaveAsPrompt(other.display().to_string());

        app.handle(KeyAction::InsertChar('\n')).await.unwrap();
        assert!(matches!(app.state, AppState::OverwritePrompt(_)));
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");

        app.handle(KeyAction::InsertChar('n')).await.unwrap();
        assert!(matches!(app.state, AppState::SaveAsPrompt(_)));
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");

        app.handle(KeyAction::InsertChar('\n')).await.unwrap();
        app.handle(KeyAction::InsertChar('y')).await.unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "new");
    }

    #[tokio::test]
    async fn finished_connect_waits_for_an_open_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let task = tokio::spawn(async {
            Err(crate::share::network::ConnectError {
                message: "refused".into(),
            })
        });
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        app.connecting = Some(Connecting {
            remote_base: "http://127.0.0.1:1".into(),
            pad_id: "p".into(),
            task,
        });
        app.state = AppState::SaveAsPrompt("half typed".into());
        app.poll_connecting().await.unwrap();
        assert!(matches!(&app.state, AppState::SaveAsPrompt(s) if s == "half typed"));
        assert!(app.connecting.is_some());

        app.state = AppState::Editing;
        app.poll_connecting().await.unwrap();
        assert!(matches!(&app.state, AppState::FlashMessage(m) if m.contains("refused")));
        assert!(app.connecting.is_none());
    }

    #[tokio::test]
    async fn consent_that_cannot_be_saved_still_shares() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.config_dir = dir.path().join("config");
        config_with_remote(&app.config_dir, "http://127.0.0.1:1", false);
        app.handle(KeyAction::Share).await.unwrap();
        // Make the config file unwritable by turning it into a directory.
        let cfg_file = app.config_dir.join("config.json");
        std::fs::remove_file(&cfg_file).unwrap();
        std::fs::create_dir(&cfg_file).unwrap();
        app.handle(KeyAction::InsertChar('y'))
            .await
            .expect("a config error must not end the editor");
        assert!(app.connecting.is_some());
    }

    fn unsavable_path() -> (tempfile::TempDir, PathBuf) {
        let work = tempfile::tempdir().unwrap();
        let p = work.path().join("gone").join("notes.txt");
        (work, p)
    }

    #[tokio::test]
    async fn failed_save_keeps_the_editor_and_the_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let (_work, path) = unsavable_path();
        let mut app = app(dir.path());
        app.file_path = Some(path);
        app.buffer.insert_str("do not lose me");

        app.handle(KeyAction::WriteOut)
            .await
            .expect("a failed save must not end the editor");
        assert!(
            matches!(&app.state, AppState::FlashMessage(m) if m.starts_with("Could not save")),
            "{:?}",
            std::mem::discriminant(&app.state)
        );
        assert_eq!(app.buffer.text(), "do not lose me");
        assert!(app.buffer.is_dirty());
        assert!(!app.quit_requested);
    }

    #[tokio::test]
    async fn failed_save_on_exit_does_not_quit() {
        let dir = tempfile::tempdir().unwrap();
        let (_work, path) = unsavable_path();
        let mut app = app(dir.path());
        app.file_path = Some(path);
        app.buffer.insert_str("do not lose me");
        app.state = AppState::DirtyExitPrompt;

        app.handle(KeyAction::InsertChar('y'))
            .await
            .expect("a failed save must not end the editor");
        assert!(!app.quit_requested);
        assert!(matches!(&app.state, AppState::FlashMessage(m) if m.starts_with("Could not save")));
        assert_eq!(app.buffer.text(), "do not lose me");
    }

    #[tokio::test]
    async fn failed_save_as_keeps_the_old_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let (_work, path) = unsavable_path();
        let mut app = app(dir.path());
        app.buffer.insert_str("do not lose me");
        app.state = AppState::SaveAsPrompt(path.display().to_string());

        app.handle(KeyAction::InsertChar('\n'))
            .await
            .expect("a failed save must not end the editor");
        assert!(matches!(&app.state, AppState::FlashMessage(m) if m.starts_with("Could not save")));
        assert!(app.file_path.is_none());
        assert_eq!(app.buffer.text(), "do not lose me");
    }
}
