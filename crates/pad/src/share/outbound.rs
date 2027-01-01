use etherpad_client::changeset::Changeset;
use etherpad_client::ot;
use std::collections::VecDeque;
use tokio::sync::mpsc;

/// Message from the App to the network task.
#[derive(Debug, Clone)]
pub enum AppMsg {
    /// A local edit, built against the App's buffer after it had applied
    /// `seen` remote changesets.
    Edit { cs: Changeset, seen: u64 },
    /// The App has applied `seen` remote changesets, so the network task can
    /// forget them.
    Seen(u64),
}

/// Local changesets sent to the network task that it may not have received
/// yet, in send order.
///
/// A remote changeset from the network task is already rebased past every
/// edit the network task had received; `rebase_remote` rebases it past the
/// rest so it applies to the local buffer.
pub struct OutboundQueue {
    sink: mpsc::UnboundedSender<AppMsg>,
    /// (send number, changeset), oldest first.
    pending: VecDeque<(u64, Changeset)>,
    sent: u64,
    seen: u64,
}

impl OutboundQueue {
    pub fn new(sink: mpsc::UnboundedSender<AppMsg>) -> Self {
        Self {
            sink,
            pending: VecDeque::new(),
            sent: 0,
            seen: 0,
        }
    }

    /// Enqueue + send. The changeset stays in `pending` until the network
    /// task reports it received it.
    pub fn send(&mut self, cs: Changeset) -> anyhow::Result<()> {
        self.sent += 1;
        self.pending.push_back((self.sent, cs.clone()));
        self.sink
            .send(AppMsg::Edit {
                cs,
                seen: self.seen,
            })
            .map_err(|_| anyhow::anyhow!("network task closed"))?;
        Ok(())
    }

    /// [`Self::send`], ignoring a closed network task: the App notices the
    /// task has ended on its next tick and stops sharing, with the task's
    /// reason. The edit is already in the buffer either way.
    pub fn send_edit(&mut self, cs: Changeset) {
        let _ = self.send(cs);
    }

    /// Drop the oldest pending changeset.
    pub fn ack_one(&mut self) {
        self.pending.pop_front();
    }

    /// Drop the changesets the network task has received (the first
    /// `net_received` sent).
    pub fn drop_received(&mut self, net_received: u64) {
        while self
            .pending
            .front()
            .is_some_and(|(n, _)| *n <= net_received)
        {
            self.pending.pop_front();
        }
    }

    /// Rebase a remote changeset from the network task onto the local
    /// buffer. `net_received` is how many local edits the network task had
    /// received when it sent `remote`; edits sent after those are rebased
    /// past `remote` here, the same way the network task rebases them when
    /// they reach it.
    ///
    /// On error nothing changes: the pending edits and the seen count stay
    /// as they were.
    pub fn rebase_remote(
        &mut self,
        remote: &Changeset,
        net_received: u64,
    ) -> anyhow::Result<Changeset> {
        let (x, rebased) = self.rebased_past(remote, net_received)?;
        self.commit(net_received, rebased);
        Ok(x)
    }

    /// [`Self::rebase_remote`], then apply the result to `buffer`. The queue
    /// only changes if the buffer took the remote, so a failure leaves the
    /// pending edits and the buffer consistent with each other.
    pub fn apply_remote(
        &mut self,
        remote: &Changeset,
        net_received: u64,
        buffer: &mut crate::buffer::Buffer,
    ) -> anyhow::Result<()> {
        let (x, rebased) = self.rebased_past(remote, net_received)?;
        crate::share::inbound::apply_rebased(buffer, &x)?;
        self.commit(net_received, rebased);
        Ok(())
    }

    /// The remote rebased past the pending edits the network task had not
    /// received, and those edits rebased past the remote.
    fn rebased_past(
        &self,
        remote: &Changeset,
        net_received: u64,
    ) -> anyhow::Result<(Changeset, VecDeque<(u64, Changeset)>)> {
        let mut x = remote.clone();
        let mut rebased = VecDeque::with_capacity(self.pending.len());
        for (n, local) in self.pending.iter().filter(|(n, _)| *n > net_received) {
            // The server puts the remote's text first on a tie; see
            // `ot::follow_with_order`.
            let local_after =
                ot::follow_with_order(&x, local, false).map_err(|e| anyhow::anyhow!("{e}"))?;
            x = ot::follow_with_order(local, &x, true).map_err(|e| anyhow::anyhow!("{e}"))?;
            rebased.push_back((*n, local_after));
        }
        Ok((x, rebased))
    }

    fn commit(&mut self, net_received: u64, rebased: VecDeque<(u64, Changeset)>) {
        // The network task numbers every remote it forwards, and the two
        // counts must stay in step.
        self.seen += 1;
        self.drop_received(net_received);
        self.pending = rebased;
    }

    /// Tell the network task how many remote changesets have been applied.
    pub fn report_seen(&self) {
        let _ = self.sink.send(AppMsg::Seen(self.seen));
    }

    pub fn pending(&self) -> impl Iterator<Item = &Changeset> {
        self.pending.iter().map(|(_, cs)| cs)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etherpad_client::changeset::{Changeset, Op, OpCode};

    fn dummy_insert() -> Changeset {
        Changeset {
            old_len: 0,
            net_delta: 1,
            ops: vec![Op {
                opcode: OpCode::Insert,
                chars: 1,
                lines: 0,
                attribs: vec![],
            }],
            char_bank: "x".into(),
        }
    }

    #[test]
    fn enqueue_and_ack() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut q = OutboundQueue::new(tx);
        q.send(dummy_insert()).unwrap();
        q.send(dummy_insert()).unwrap();
        assert_eq!(q.pending_len(), 2);
        let _ = rx.try_recv();
        let _ = rx.try_recv();
        q.ack_one();
        assert_eq!(q.pending_len(), 1);
        q.ack_one();
        assert_eq!(q.pending_len(), 0);
        q.ack_one();
        assert_eq!(q.pending_len(), 0);
    }
}
