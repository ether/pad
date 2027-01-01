pub mod bridge;
pub mod collision;
pub mod inbound;
pub mod network;
pub mod osc52;
pub mod outbound;
pub mod qr;
pub mod scanner;
pub mod url_parse;

use outbound::OutboundQueue;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub struct ShareState {
    pub pad_id: String,
    pub remote_base: String,
    pub author_id: String,
    pub outbound: OutboundQueue,
    pub events_rx: mpsc::UnboundedReceiver<network::NetEvent>,
    pub presence_rx: mpsc::UnboundedReceiver<network::PresenceEvent>,
    pub net_task: JoinHandle<Option<String>>,
    pub authors: std::collections::HashSet<String>,
}

impl ShareState {
    pub fn share_url(&self) -> String {
        format!(
            "{}/p/{}",
            self.remote_base.trim_end_matches('/'),
            self.pad_id
        )
    }

    pub fn unshare(self) {
        self.net_task.abort();
    }

    /// Apply what the network task has sent since the last call: remote
    /// changes go into `buffer`, presence updates into `authors`.
    ///
    /// Returns why sharing has to stop, if it does: a remote change that
    /// does not apply to `buffer` (the local text no longer matches the
    /// pad, so later edits would land in the wrong place), or the network
    /// task having ended.
    pub fn drain(&mut self, buffer: &mut crate::buffer::Buffer) -> Option<String> {
        // Remote changesets and "edits received" marks arrive on one channel
        // in the order the network task produced them; handle them in that
        // order so each remote is rebased past exactly the edits the network
        // task had not received yet.
        let mut applied_remote = false;
        let mut stop = None;
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                network::NetEvent::Synced { net_received } => {
                    self.outbound.drop_received(net_received);
                }
                network::NetEvent::Remote { cs, net_received } => {
                    if let Err(e) = self.outbound.apply_remote(&cs, net_received, buffer) {
                        stop = Some(format!("a remote change did not apply: {e}"));
                        break;
                    }
                    applied_remote = true;
                }
            }
        }
        if applied_remote {
            self.outbound.report_seen();
        }
        while let Ok(p) = self.presence_rx.try_recv() {
            match p {
                network::PresenceEvent::Join { author_id, .. } => {
                    self.authors.insert(author_id);
                }
                network::PresenceEvent::Leave { author_id } => {
                    self.authors.remove(&author_id);
                }
            }
        }
        if stop.is_none() && self.net_task.is_finished() {
            use futures_util::FutureExt;
            stop = Some(match (&mut self.net_task).now_or_never() {
                Some(Ok(Some(reason))) => reason,
                Some(Err(e)) if e.is_panic() => "the network task crashed".into(),
                _ => "the server closed the session".into(),
            });
        }
        stop
    }
}
