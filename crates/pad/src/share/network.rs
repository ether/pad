use crate::share::outbound::AppMsg;
use etherpad_client::Socket;
use etherpad_client::changeset::{Changeset, OpCode};
use etherpad_client::ot;
use etherpad_client::socket::TungsteniteSocket;
use etherpad_client::{PadSession, SessionConfig};
use std::collections::VecDeque;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum PresenceEvent {
    Join {
        author_id: String,
        display_name: Option<String>,
    },
    Leave {
        author_id: String,
    },
}

/// Events from the network task to the App, in the order they happened.
/// Remote changesets and "edits received" marks share one channel so the App
/// never sees them out of order.
#[derive(Debug, Clone)]
pub enum NetEvent {
    /// A remote changeset, already rebased past the first `net_received`
    /// local edits (the ones the network task had received). The App still
    /// has to rebase it past any edits it sent after those.
    Remote { cs: Changeset, net_received: u64 },
    /// The network task has received `net_received` local edits. Sent on
    /// every ACCEPT_COMMIT so the App can drop them.
    Synced { net_received: u64 },
}

pub struct NetworkHandles {
    pub outbound_tx: mpsc::UnboundedSender<AppMsg>,
    pub events_rx: mpsc::UnboundedReceiver<NetEvent>,
    pub presence_rx: mpsc::UnboundedReceiver<PresenceEvent>,
    /// Ends with why the session stopped, or `None` when the App closed it.
    pub task: tokio::task::JoinHandle<Option<String>>,
    pub author_id: String,
    pub rev: u32,
    pub initial_text: String,
}

#[derive(Debug)]
pub struct ConnectError {
    pub message: String,
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}

/// True if `cs` is a "trivial typing keystroke" — a single Insert with no
/// newlines, no attribute decorations, on top of one leading Keep that may
/// have newlines (capturing the existing-pad-prefix). This is the ONLY shape
/// we batch together: it's safe to concatenate two such changesets into
/// "extended insert at the same position" without OT subtlety.
/// True when `cs` is a "leading-Keep + one-or-more Insert(s)" shape with no
/// Delete ops and no attribs. Both single-line and multi-line typing-style
/// changesets qualify; the multi-line case can have two Insert ops when a
/// prior compose split a `\n`-terminated prefix off a mid-line tail (see
/// [`concat_inserts`] / [`bridge::changeset_for_insert`]).
fn is_insert_only(cs: &Changeset) -> bool {
    let mut keep_done = false;
    let mut saw_insert = false;
    for op in &cs.ops {
        match op.opcode {
            OpCode::Keep => {
                if saw_insert {
                    return false;
                }
                if !op.attribs.is_empty() {
                    return false;
                }
                keep_done = true;
            }
            OpCode::Insert => {
                let _ = keep_done; // reserved for future shape checks
                if !op.attribs.is_empty() {
                    return false;
                }
                saw_insert = true;
            }
            OpCode::Delete => return false,
        }
    }
    saw_insert
}

/// Concatenate two insert-only changesets where `b` extends `a`'s insert at
/// the same logical end. Handles BOTH single-line typing (the original
/// concat_trivial case) AND multi-line bursts that cross `\n`s — so a full
/// "type → Enter → type → Enter → type" sequence collapses into ONE wire
/// changeset, and the receiving browser does ONE DOM apply instead of N.
///
/// The reason this matters: Etherpad's web client has a DOM-render
/// inconsistency under rapid remote NEW_CHANGES (verified via Node watcher
/// against `applyToAText` — the underlying rep is correct; only the
/// live-rendered DOM scrambles). Sending fewer, larger changesets keeps
/// that bug from triggering for our users.
///
/// Etherpad's `checkRep` requires any Insert op with `lines > 0` to have its
/// char_bank slice END with `\n`. When the merged bank has internal newlines
/// but a mid-line tail (e.g. `"\n\ntesting"`), we emit TWO Insert ops in the
/// returned changeset: a prefix Insert{lines=N, ends with \n} plus a single-
/// line Insert{lines=0} for the tail. Both ops in one changeset → still one
/// NEW_CHANGES on the wire.
fn concat_inserts(a: &Changeset, b: &Changeset) -> Option<Changeset> {
    if !is_insert_only(a) || !is_insert_only(b) {
        return None;
    }
    if a.new_len() != b.old_len {
        return None;
    }
    let a_keep_chars: u32 = a
        .ops
        .iter()
        .filter(|o| matches!(o.opcode, OpCode::Keep))
        .map(|o| o.chars)
        .sum();
    let a_insert_chars: u32 = a
        .ops
        .iter()
        .filter(|o| matches!(o.opcode, OpCode::Insert))
        .map(|o| o.chars)
        .sum();
    let b_keep_chars: u32 = b
        .ops
        .iter()
        .filter(|o| matches!(o.opcode, OpCode::Keep))
        .map(|o| o.chars)
        .sum();
    if b_keep_chars != a_keep_chars + a_insert_chars {
        return None; // b inserts somewhere other than right after a's insert
    }
    let merged_bank = format!("{}{}", a.char_bank, b.char_bank);
    let merged_chars = merged_bank.chars().count() as u32;
    let merged_lines = merged_bank.matches('\n').count() as u32;
    // Refuse to produce a multi-Insert-op changeset. Etherpad's web client
    // never emits that shape (its compose() flushes at line boundaries);
    // observed live: the receiving browser scrambles content in the live
    // DOM when it sees Keep + Insert(lines>0) + Insert(lines=0) in one
    // changeset, even though `applyToAText` produces the correct rep.
    // Keep is fine; multi-Insert is what trips the render path. So when a
    // merge would require splitting into prefix-with-\n + mid-line tail,
    // we DON'T merge — leave the two cs's separate, one wire message
    // each.
    if merged_lines > 0 && !merged_bank.ends_with('\n') {
        return None;
    }
    // Carry `a`'s Keep ops over as-is rather than summing them into one op:
    // the bridge splits a multi-line keep that ends mid-line into
    // `|N=<through last \n>` + `=<rest>` (ether/pad#3), and collapsing them
    // would re-create the non-canonical `|N=<mid-line>` form.
    let mut new_ops: Vec<_> = a
        .ops
        .iter()
        .filter(|o| matches!(o.opcode, OpCode::Keep))
        .cloned()
        .collect();
    new_ops.push(etherpad_client::changeset::Op {
        opcode: OpCode::Insert,
        chars: merged_chars,
        lines: merged_lines,
        attribs: vec![],
    });
    Some(Changeset {
        old_len: a.old_len,
        net_delta: a.net_delta + b.net_delta,
        ops: new_ops,
        char_bank: merged_bank,
    })
}

/// Rebase a remote changeset `x` and a local changeset `local` (both based on
/// the same text) past each other. Returns `(x after local, local after x)`.
///
/// When both insert at the same spot, `x`'s text goes first: that is what
/// the server does when it rebases `local` past `x` (see
/// `ot::follow_with_order`), so the text here matches the pad.
fn xform(
    x: &Changeset,
    local: &Changeset,
) -> etherpad_client::error::Result<(Changeset, Changeset)> {
    Ok((
        ot::follow_with_order(local, x, true)?,
        ot::follow_with_order(x, local, false)?,
    ))
}

/// How long each step of joining a pad (cookie fetch, websocket connect,
/// handshake) may take before [`connect`] gives up.
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub async fn connect(remote_base: &str, pad_id: &str) -> Result<NetworkHandles, ConnectError> {
    connect_within(remote_base, pad_id, CONNECT_TIMEOUT).await
}

/// [`connect`] with each step limited to `limit`, so a server that accepts
/// the connection and then stalls cannot hang the caller.
pub async fn connect_within(
    remote_base: &str,
    pad_id: &str,
    limit: std::time::Duration,
) -> Result<NetworkHandles, ConnectError> {
    async fn step<T, E: std::fmt::Display>(
        what: &str,
        limit: std::time::Duration,
        fut: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, ConnectError> {
        match tokio::time::timeout(limit, fut).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(ConnectError {
                message: format!("{what}: {e}"),
            }),
            Err(_) => Err(ConnectError {
                message: format!("{what}: no answer within {}s", limit.as_secs_f32()),
            }),
        }
    }
    let cookie = step(
        "cookie fetch",
        limit,
        TungsteniteSocket::fetch_pad_cookie(remote_base, pad_id),
    )
    .await?;
    let mut socket = TungsteniteSocket::new(remote_base, Some(cookie));
    step("ws connect", limit, socket.connect()).await?;

    let mut session = PadSession::new(
        Box::new(socket),
        SessionConfig {
            pad_id: pad_id.into(),
            token: "t.pad-client-legacy".into(),
            protocol_version: 2,
        },
    );
    step("handshake", limit, session.handshake()).await?;

    Ok(spawn(session))
}

/// Start the network task for a session that has finished its handshake.
fn spawn(session: PadSession) -> NetworkHandles {
    let author_id = session.author_id().as_str().to_string();
    let rev = session.rev();
    let initial_text = session.initial_text().to_string();
    let initial_text_for_task = initial_text.clone();

    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<AppMsg>();
    let (events_tx, events_rx) = mpsc::unbounded_channel::<NetEvent>();
    let (presence_tx, presence_rx) = mpsc::unbounded_channel::<PresenceEvent>();

    // Send-loop with NARROW batching:
    // - At most ONE changeset in flight awaiting ACK (Etherpad rejects back-
    //   to-back sends with stale baseRev).
    // - Pending FIFO of fully-formed changesets to send next.
    // - When a new outbound arrives:
    //     * If the queue's tail is a trivial-typing cs AND the new cs also
    //       is + chains off it (e.g. user typed two more chars), MERGE them
    //       into one extended Insert. This collapses streaks of typing into
    //       one send per ACK roundtrip.
    //     * Otherwise: push as a new entry.
    // Why narrow: full ot::compose has subtle correctness bugs around line
    // counts and a-delete interleaving. The trivial-typing batch handles the
    // 80% case (typing without newlines) without touching the complicated
    // compose paths.
    //
    // Rebasing: the in-flight changeset and the queue are always based on
    // the server text at `session.rev`. A NEW_CHANGES moves `session.rev`
    // forward, so the in-flight changeset, every queued changeset and the
    // remote changeset are rebased past each other before the remote goes to
    // the App. Without this the next send carries the new baseRev with an
    // old_len from before the remote edit and the server drops the session
    // with `badChangeset`.
    //
    // The App builds each edit against its own buffer. An edit it sent
    // before applying a remote changeset (tagged `seen` < that remote's
    // number) can reach this task after the remote was forwarded, so such
    // late edits are rebased past the remotes the App had not seen yet. The
    // App does the mirror image in `OutboundQueue::rebase_remote`.
    //
    // Idle-based commit batching (Etherpad-web-client style). The receiver
    // browser's DOM render path scrambles successive lines=0 inserts
    // appending to the same content line — verified via Playwright. We
    // need to batch a whole single-line typing burst into ONE wire
    // message so the receiver does ONE DOM splice.
    //
    // Strategy:
    //   - `idle_ms`: after each outbound enqueue, set the next-send
    //     deadline to `now + idle_ms`. While the user keeps typing the
    //     deadline keeps deferring → no send. When the user pauses for
    //     `idle_ms`, the deadline arm fires and we ship the merged
    //     batch.
    //   - `max_wait_ms`: cap the wait so a relentlessly-typing user
    //     still sees their edits propagate. The deadline is the MIN of
    //     `last_edit + idle_ms` and `oldest_queued + max_wait_ms`.
    let idle_ms = std::time::Duration::from_millis(250);
    let max_wait_ms = std::time::Duration::from_millis(1800);

    let task = tokio::spawn(async move {
        let mut session = session;
        // The server's text at `session.rev`, so rebased changesets can be
        // put back into canonical form before they are sent.
        let mut server_text = initial_text_for_task;
        let mut queue: VecDeque<Changeset> = VecDeque::new();
        // The changeset sent and not yet ACKed, kept so a NEW_CHANGES that
        // the server committed before it can be rebased past it.
        let mut in_flight: Option<Changeset> = None;
        // Local edits received from the App so far.
        let mut received: u64 = 0;
        // Remote changesets forwarded to the App so far.
        let mut forwarded: u64 = 0;
        // Remote changesets (numbered) the App may not have applied yet,
        // based on the text after everything received so far.
        let mut unseen: VecDeque<(u64, Changeset)> = VecDeque::new();
        // When the oldest cs in the queue first arrived. Used to cap the
        // idle-flush deadline so continuous typing still propagates.
        let mut oldest_queued_at: Option<tokio::time::Instant> = None;
        // Earliest moment we're allowed to start the next send. Defers
        // forward on each new outbound (idle batching) but is capped at
        // `oldest_queued_at + max_wait_ms`.
        let mut next_send_allowed = tokio::time::Instant::now();
        // Why the loop ended, for the App. `None` when the App closed the
        // session itself.
        let mut stop_reason: Option<String> = None;
        'run: loop {
            // Fold the queue first so the deadline-arm sees a single
            // entry and the outbound-arm's tail-merge has the chance to
            // catch every chain.
            while queue.len() >= 2 {
                let Some(a) = queue.pop_front() else {
                    break;
                };
                let Some(b) = queue.pop_front() else {
                    break;
                };
                match concat_inserts(&a, &b) {
                    Some(merged) => {
                        queue.push_front(merged);
                    }
                    None => {
                        queue.push_front(b);
                        queue.push_front(a);
                        break;
                    }
                }
            }

            // Deadline future — only "armed" when there's something to
            // send AND we're not blocked on an ACK. Otherwise sleep for a
            // long no-op so the select! still has 3 arms.
            let ready_to_send = in_flight.is_none() && !queue.is_empty();
            let deadline = if ready_to_send {
                next_send_allowed
            } else {
                tokio::time::Instant::now() + std::time::Duration::from_secs(3600)
            };

            tokio::select! {
                outbound = outbound_rx.recv() => {
                    let Some(msg) = outbound else { break };
                    let (mut cs, seen) = match msg {
                        AppMsg::Edit { cs, seen } => (cs, seen),
                        AppMsg::Seen(seen) => {
                            unseen.retain(|(n, _)| *n > seen);
                            continue;
                        }
                    };
                    unseen.retain(|(n, _)| *n > seen);
                    for (_, x) in unseen.iter_mut() {
                        match xform(x, &cs) {
                            Ok((x2, cs2)) => {
                                *x = x2;
                                cs = cs2;
                            }
                            Err(e) => {
                                stop_reason = Some(format!("could not rebase a local edit: {e}"));
                                break 'run;
                            }
                        }
                    }
                    received += 1;
                    // Try to merge into the queue tail.
                    let merged = if let Some(tail_cs) = queue.back_mut() {
                        if let Some(joined) = concat_inserts(tail_cs, &cs) {
                            *tail_cs = joined;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !merged {
                        queue.push_back(cs);
                    }
                    // Fixed-cadence batching: pin the deadline to
                    // `oldest_queued_at + max_wait_ms` on first enqueue
                    // and DON'T slide it forward on subsequent keystrokes.
                    // Empirically (Playwright + Chromium), sliding the
                    // deadline on every edit produced flaky pass/fail —
                    // one extra send under fast typing tripped the
                    // receiver-browser's DOM-render scramble. A
                    // deterministic fixed window keeps the batch shape
                    // consistent across runs.
                    let now = tokio::time::Instant::now();
                    if oldest_queued_at.is_none() {
                        oldest_queued_at = Some(now);
                        next_send_allowed = now + max_wait_ms;
                    }
                    let _ = idle_ms; // kept for future tuning
                }
                _ = tokio::time::sleep_until(deadline), if ready_to_send => {
                    if let Some(next) = queue.pop_front() {
                        // Etherpad counts UTF-16 units; `next` stays in
                        // chars for rebasing against `server_text`.
                        let canonical = crate::share::bridge::canonicalize(&next, &server_text)
                            .and_then(|next| {
                                let wire = etherpad_client::changeset::units::chars_to_utf16(&next, &server_text)?;
                                Ok((next, wire))
                            });
                        let (next, wire) = match canonical {
                            Ok(pair) => pair,
                            Err(e) => {
                                stop_reason = Some(format!("local edit does not fit the pad: {e}"));
                                break;
                            }
                        };
                        if let Err(e) = session.send_changeset(&wire).await {
                            stop_reason = Some(format!("send failed: {e}"));
                            break;
                        }
                        in_flight = Some(next);
                        // Reset for next batch: clear oldest_queued_at
                        // (will be re-set when next outbound arrives)
                        // and set next_send_allowed to "now" so as soon
                        // as the ACK clears and a new edit arrives, the
                        // deadline pattern resumes.
                        oldest_queued_at = None;
                        next_send_allowed = tokio::time::Instant::now();
                    }
                }
                pumped = session.pump_once_event() => {
                    match pumped {
                        Ok(etherpad_client::session::InboundEvent::Changeset(remote)) => {
                            // `remote` is based on the server text before our
                            // in-flight changeset; rebase it (and them) in
                            // send order. It counts UTF-16 units; convert to
                            // chars first.
                            let converted = etherpad_client::changeset::units::utf16_to_chars(&remote, &server_text)
                                .and_then(|r| Ok((ot::apply(&r, &server_text)?, r)));
                            let mut x = match converted {
                                Ok((text, r)) => {
                                    server_text = text;
                                    r
                                }
                                Err(e) => {
                                    stop_reason = Some(format!("remote change does not fit the pad: {e}"));
                                    break;
                                }
                            };
                            for f in in_flight.iter_mut().chain(queue.iter_mut()) {
                                match xform(&x, f) {
                                    Ok((x2, f2)) => {
                                        x = x2;
                                        *f = f2;
                                    }
                                    Err(e) => {
                                        stop_reason = Some(format!("could not rebase past a remote change: {e}"));
                                        break 'run;
                                    }
                                }
                            }
                            forwarded += 1;
                            unseen.push_back((forwarded, x.clone()));
                            let ev = NetEvent::Remote { cs: x, net_received: received };
                            if events_tx.send(ev).is_err() { break; }
                        }
                        Ok(etherpad_client::session::InboundEvent::AckCommit { .. }) => {
                            if let Some(f) = in_flight.take() {
                                match ot::apply(&f, &server_text) {
                                    Ok(text) => server_text = text,
                                    Err(e) => {
                                        stop_reason = Some(format!("accepted edit does not fit the pad: {e}"));
                                        break;
                                    }
                                }
                            }
                            let _ = events_tx.send(NetEvent::Synced { net_received: received });
                            // Don't send immediately — let the deadline
                            // arm fire so commit_delay is honored across
                            // ACK boundaries too. next_send_allowed is
                            // already set to (last_send_time + delay), so
                            // the deadline-arm will fire as soon as the
                            // delay window elapses.
                        }
                        Ok(etherpad_client::session::InboundEvent::UserJoin { author_id, display_name }) => {
                            let _ = presence_tx.send(PresenceEvent::Join { author_id, display_name });
                        }
                        Ok(etherpad_client::session::InboundEvent::UserLeave { author_id }) => {
                            let _ = presence_tx.send(PresenceEvent::Leave { author_id });
                        }
                        Ok(_) => {}
                        Err(e) => {
                            stop_reason = Some(format!("connection lost: {e}"));
                            break;
                        }
                    }
                }
            }
        }
        let _ = session.disconnect().await;
        stop_reason
    });

    NetworkHandles {
        outbound_tx,
        events_rx,
        presence_rx,
        task,
        author_id,
        rev,
        initial_text,
    }
}

#[cfg(test)]
mod concat_tests {
    use super::*;
    use etherpad_client::changeset::{Changeset, Op, OpCode};

    fn keep(chars: u32, lines: u32) -> Op {
        Op {
            opcode: OpCode::Keep,
            chars,
            lines,
            attribs: vec![],
        }
    }
    fn insert(chars: u32, lines: u32) -> Op {
        Op {
            opcode: OpCode::Insert,
            chars,
            lines,
            attribs: vec![],
        }
    }
    fn cs(old_len: u32, net: i64, ops: Vec<Op>, bank: &str) -> Changeset {
        Changeset {
            old_len,
            net_delta: net,
            ops,
            char_bank: bank.into(),
        }
    }

    #[test]
    fn merges_single_line_typing() {
        // "h" at pos 28 of 29-char doc, then "e" at pos 29 of 30-char doc.
        let a = cs(29, 1, vec![keep(28, 0), insert(1, 0)], "h");
        let b = cs(30, 1, vec![keep(29, 0), insert(1, 0)], "e");
        let m = concat_inserts(&a, &b).expect("should merge");
        assert_eq!(m.old_len, 29);
        assert_eq!(m.net_delta, 2);
        assert_eq!(m.char_bank, "he");
        assert_eq!(m.ops.len(), 2);
        assert!(matches!(m.ops[0].opcode, OpCode::Keep));
        assert_eq!(m.ops[0].chars, 28);
        assert!(matches!(m.ops[1].opcode, OpCode::Insert));
        assert_eq!(m.ops[1].chars, 2);
        assert_eq!(m.ops[1].lines, 0);
    }

    #[test]
    fn merges_two_enters_into_one_multiline_insert() {
        // Two single-\n inserts that chain — result is "\n\n" (multi-line,
        // ends with \n) and stays a single Insert op.
        let a = cs(29, 1, vec![keep(28, 0), insert(1, 1)], "\n");
        let b = cs(30, 1, vec![keep(29, 0), insert(1, 1)], "\n");
        let m = concat_inserts(&a, &b).expect("should merge");
        assert_eq!(m.char_bank, "\n\n");
        assert_eq!(m.ops.len(), 2);
        assert_eq!(m.ops[1].chars, 2);
        assert_eq!(m.ops[1].lines, 2);
    }

    #[test]
    fn refuses_to_merge_enter_then_mid_line_typing() {
        // "\n" then "t" → merged bank "\nt" is multi-line but doesn't end
        // with '\n'. Producing that as a single Insert violates Etherpad's
        // checkRep, and producing it as two Insert ops in one changeset
        // triggers a DOM-render scramble in Etherpad's web client (lives
        // in performDocumentApplyChangeset → DOM splice). Match the
        // browser's commit shape instead — leave the two cs's separate.
        let a = cs(29, 1, vec![keep(28, 0), insert(1, 1)], "\n");
        let b = cs(30, 1, vec![keep(29, 0), insert(1, 0)], "t");
        assert!(concat_inserts(&a, &b).is_none());
    }

    #[test]
    fn merges_typing_then_enter_into_single_multiline_insert() {
        // "hello" + "\n" → merged bank "hello\n" ends with '\n' → one
        // Insert op (lines=1) — this is the shape Etherpad's web client
        // also produces for a typing→Enter burst, and rendering handles
        // it correctly.
        let a = cs(29, 5, vec![keep(28, 0), insert(5, 0)], "hello");
        let b = cs(34, 1, vec![keep(33, 0), insert(1, 1)], "\n");
        let m = concat_inserts(&a, &b).expect("should merge");
        assert_eq!(m.char_bank, "hello\n");
        assert_eq!(m.ops.len(), 2); // Keep + single Insert
        assert!(matches!(m.ops[1].opcode, OpCode::Insert));
        assert_eq!(m.ops[1].chars, 6);
        assert_eq!(m.ops[1].lines, 1);
    }

    #[test]
    fn merge_preserves_split_leading_keep() {
        // ether/pad#3: "x" at offset 4 of "ab\ncd\n" has a split keep
        // (`|1=3=1`); a following "\n" merges into "x\n", which must not
        // collapse the keep back into `|1=4`.
        let a = crate::share::bridge::changeset_for_insert("ab\ncd\n", 4, "x");
        let b = crate::share::bridge::changeset_for_insert("ab\ncxd\n", 5, "\n");
        let m = concat_inserts(&a, &b).expect("should merge");
        assert_eq!(
            etherpad_client::changeset::serializer::serialize(&m),
            "Z:6>2|1=3=1|1+2$x\n"
        );
        assert_eq!(
            etherpad_client::ot::apply(&m, "ab\ncd\n").unwrap(),
            "ab\ncx\nd\n"
        );
    }

    #[test]
    fn refuses_to_merge_when_chain_broken() {
        // b's keep doesn't line up with end of a's insert — must refuse.
        let a = cs(29, 1, vec![keep(28, 0), insert(1, 0)], "h");
        let b = cs(30, 1, vec![keep(5, 0), insert(1, 0)], "x");
        assert!(concat_inserts(&a, &b).is_none());
    }

    #[test]
    fn refuses_to_merge_when_b_contains_delete() {
        let a = cs(29, 1, vec![keep(28, 0), insert(1, 0)], "h");
        let b = cs(
            30,
            -1,
            vec![
                keep(29, 0),
                Op {
                    opcode: OpCode::Delete,
                    chars: 1,
                    lines: 0,
                    attribs: vec![],
                },
            ],
            "",
        );
        assert!(concat_inserts(&a, &b).is_none());
    }
}

#[cfg(test)]
mod rebase_tests {
    //! Drives the network task over a mock socket, with an `OutboundQueue`
    //! standing in for the App, and checks that what goes on the wire applies
    //! to the server's text at the sent `baseRev` and matches the local
    //! buffer.
    use super::*;
    use crate::share::bridge::changeset_for_insert;
    use crate::share::outbound::OutboundQueue;
    use etherpad_client::changeset::parser::parse;
    use etherpad_client::socket::mock::MockSocket;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    const BASE: &str = "one\nhello\n";

    struct Harness {
        inject: mpsc::UnboundedSender<Value>,
        sent: Arc<Mutex<Vec<(String, Value)>>>,
        handles: NetworkHandles,
        app: OutboundQueue,
        buffer: String,
    }

    async fn start() -> Harness {
        let sock = MockSocket::new();
        let inject = sock.injector.clone();
        let sent = sock.sent.clone();
        inject
            .send(json!({
                "type": "CLIENT_VARS",
                "data": {
                    "userId": "a.local",
                    "collab_client_vars": {
                        "initialAttributedText": {"text": BASE},
                        "rev": 0,
                    },
                },
            }))
            .unwrap();
        let mut session = PadSession::new(
            Box::new(sock),
            SessionConfig {
                pad_id: "p".into(),
                token: "t.x".into(),
                protocol_version: 2,
            },
        );
        session.handshake().await.unwrap();
        let mut handles = spawn(session);
        let (dummy_tx, _) = mpsc::unbounded_channel();
        let outbound_tx = std::mem::replace(&mut handles.outbound_tx, dummy_tx);
        Harness {
            inject,
            sent,
            handles,
            app: OutboundQueue::new(outbound_tx),
            buffer: BASE.to_string(),
        }
    }

    impl Harness {
        /// Type `text` at char offset `pos` of the local buffer.
        fn type_at(&mut self, pos: u32, text: &str) {
            let cs = changeset_for_insert(&self.buffer, pos, text);
            self.buffer = ot::apply(&cs, &self.buffer).unwrap();
            self.app.send(cs).unwrap();
        }

        fn server_sends(&self, data: Value) {
            self.inject
                .send(json!({"type": "COLLABROOM", "data": data}))
                .unwrap();
        }

        /// Wait for the next event and apply it the way the App does.
        async fn app_handles_event(&mut self) {
            let ev = tokio::time::timeout(Duration::from_secs(5), self.handles.events_rx.recv())
                .await
                .expect("event")
                .expect("channel open");
            match ev {
                NetEvent::Remote { cs, net_received } => {
                    let x = self.app.rebase_remote(&cs, net_received).unwrap();
                    self.buffer = ot::apply(&x, &self.buffer).unwrap();
                    self.app.report_seen();
                }
                NetEvent::Synced { net_received } => self.app.drop_received(net_received),
            }
        }

        /// Let the batching deadline pass and return the USER_CHANGES sent
        /// so far as (baseRev, changeset, wire form).
        async fn user_changes(&self) -> Vec<(u64, Changeset, String)> {
            tokio::time::sleep(Duration::from_secs(3)).await;
            self.sent
                .lock()
                .await
                .iter()
                .filter(|(_, p)| p["data"]["type"] == "USER_CHANGES")
                .map(|(_, p)| {
                    let wire = p["data"]["changeset"].as_str().unwrap();
                    (
                        p["data"]["baseRev"].as_u64().unwrap(),
                        parse(wire).unwrap(),
                        wire.to_string(),
                    )
                })
                .collect()
        }
    }

    impl Harness {
        /// Delete `n` chars at char offset `pos` of the local buffer.
        fn delete_at(&mut self, pos: u32, n: usize) {
            let deleted: String = self.buffer.chars().skip(pos as usize).take(n).collect();
            let cs = crate::share::bridge::changeset_for_delete(&self.buffer, pos, deleted);
            self.buffer = ot::apply(&cs, &self.buffer).unwrap();
            self.app.send(cs).unwrap();
        }
    }

    fn new_changes(rev: u32, cs: &str) -> Value {
        json!({"type": "NEW_CHANGES", "newRev": rev, "changeset": cs})
    }

    #[tokio::test(start_paused = true)]
    async fn queued_edit_is_rebased_past_a_remote_edit() {
        let mut h = start().await;
        h.type_at(4, "AB");
        // Another author inserts "X" at the end of line 2 (rev 1).
        h.server_sends(new_changes(1, "Z:a>1|1=4=5+1$X"));
        h.app_handles_event().await;
        assert_eq!(h.buffer, "one\nABhelloX\n");

        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let (base_rev, cs, wire) = &sent[0];
        assert_eq!(*base_rev, 1);
        assert_eq!(wire, "Z:b>2|1=4*0+2$AB");
        assert_eq!(ot::apply(cs, "one\nhelloX\n").unwrap(), h.buffer);
    }

    #[tokio::test(start_paused = true)]
    async fn edit_sent_before_the_app_saw_a_remote_is_rebased() {
        let mut h = start().await;
        h.server_sends(new_changes(1, "Z:a>1|1=4=5+1$X"));
        // Let the network task forward the remote before the edit reaches
        // it, while the App has not applied the remote yet.
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.type_at(4, "AB");
        h.app_handles_event().await;
        assert_eq!(h.buffer, "one\nABhelloX\n");

        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let (base_rev, cs, wire) = &sent[0];
        assert_eq!(*base_rev, 1);
        assert_eq!(wire, "Z:b>2|1=4*0+2$AB");
        assert_eq!(ot::apply(cs, "one\nhelloX\n").unwrap(), h.buffer);
    }

    #[tokio::test(start_paused = true)]
    async fn remote_edit_while_a_changeset_is_in_flight() {
        let mut h = start().await;
        h.type_at(4, "AB");
        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let first = sent[0].1.clone();
        // Queued behind the in-flight changeset.
        h.type_at(6, "C");
        // The server committed "X" before our changeset (rev 1), then ours
        // rebased past it (rev 2).
        h.server_sends(new_changes(1, "Z:a>1|1=4=5+1$X"));
        h.app_handles_event().await;
        let server_x = parse("Z:a>1|1=4=5+1$X").unwrap();
        let server_text = ot::apply(
            &ot::follow(&server_x, &first).unwrap(),
            &ot::apply(&server_x, BASE).unwrap(),
        )
        .unwrap();
        assert_eq!(server_text, "one\nABhelloX\n");
        h.server_sends(json!({"type": "ACCEPT_COMMIT", "newRev": 2}));
        h.app_handles_event().await;
        assert_eq!(h.buffer, "one\nABChelloX\n");

        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 2);
        let (base_rev, cs, wire) = &sent[1];
        assert_eq!(*base_rev, 2);
        assert_eq!(wire, "Z:d>1|1=4=2*0+1$C");
        assert_eq!(ot::apply(cs, &server_text).unwrap(), h.buffer);
    }

    #[tokio::test(start_paused = true)]
    async fn queued_delete_is_rebased_past_a_remote_insert_before_it() {
        let mut h = start().await;
        // Delete "el" from "hello", then another author inserts "X" at the
        // start of the pad before our delete is sent.
        h.delete_at(5, 2);
        h.server_sends(new_changes(1, "Z:a>1+1$X"));
        h.app_handles_event().await;
        assert_eq!(h.buffer, "Xone\nhlo\n");

        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let (base_rev, cs, _) = &sent[0];
        assert_eq!(*base_rev, 1);
        assert_eq!(ot::apply(cs, "Xone\nhello\n").unwrap(), h.buffer);
    }

    #[tokio::test(start_paused = true)]
    async fn same_spot_insert_while_in_flight_matches_the_server_order() {
        let mut h = start().await;
        // Our "A" at offset 4 is sent; before the server commits it, another
        // author's "X" at the same offset is committed (rev 1). The server
        // rebases ours with Etherpad's follow, which puts "X" first.
        h.type_at(4, "A");
        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let first = sent[0].1.clone();
        let remote = "Z:a>1|1=4+1$X";
        h.server_sends(new_changes(1, remote));
        h.app_handles_event().await;
        h.server_sends(json!({"type": "ACCEPT_COMMIT", "newRev": 2}));
        h.app_handles_event().await;
        let x = parse(remote).unwrap();
        let server_text = ot::apply(
            &ot::follow_with_order(&x, &first, false).unwrap(),
            &ot::apply(&x, BASE).unwrap(),
        )
        .unwrap();
        assert_eq!(server_text, "one\nXAhello\n");
        assert_eq!(h.buffer, server_text);

        // A later edit has to apply to the server's text as it really is.
        h.type_at(6, "B");
        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 2);
        let (base_rev, cs, _) = &sent[1];
        assert_eq!(*base_rev, 2);
        assert_eq!(ot::apply(cs, &server_text).unwrap(), "one\nXABhello\n");
        assert_eq!(h.buffer, "one\nXABhello\n");
    }

    #[tokio::test(start_paused = true)]
    async fn task_reports_why_it_stopped() {
        let h = start().await;
        // A remote changeset for a 3-char text while the pad has 10 chars.
        h.server_sends(new_changes(1, "Z:3>1+1$X"));
        let reason = tokio::time::timeout(Duration::from_secs(5), h.handles.task)
            .await
            .expect("task ends")
            .expect("task does not panic")
            .expect("a reason");
        assert!(
            reason.contains("remote change does not fit"),
            "unexpected reason: {reason}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn emoji_from_a_browser_is_counted_in_utf16_both_ways() {
        let mut h = start().await;
        // A browser inserts an emoji at the end of "hello": Etherpad counts
        // it as two UTF-16 units.
        h.server_sends(new_changes(1, "Z:a>2|1=4=5+2$\u{1F600}"));
        h.app_handles_event().await;
        assert_eq!(h.buffer, "one\nhello\u{1F600}\n");

        // Type "!" after the emoji. On the wire the keep covers the emoji as
        // two units and the old length is 12.
        h.type_at(10, "!");
        let sent = h.user_changes().await;
        assert_eq!(sent.len(), 1);
        let (base_rev, _, wire) = &sent[0];
        assert_eq!(*base_rev, 1);
        assert_eq!(wire, "Z:c>1|1=4=7*0+1$!");
        assert_eq!(h.buffer, "one\nhello\u{1F600}!\n");
    }
}
