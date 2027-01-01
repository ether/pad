//! Live: two pad network sessions on one Etherpad pad exchange text with an
//! emoji in it (two UTF-16 units, one char) and both end up with the same
//! text as the server. Run with `--include-ignored` and `PAD_ETHERPAD_BASE`.

use etherpad_client::ot;
use pad::share::bridge::changeset_for_insert;
use pad::share::network::{NetEvent, NetworkHandles, connect};
use pad::share::outbound::OutboundQueue;
use std::time::Duration;

struct Peer {
    handles: NetworkHandles,
    app: OutboundQueue,
    buffer: String,
}

impl Peer {
    async fn join(base: &str, pad_id: &str) -> Peer {
        let mut handles = connect(base, pad_id).await.expect("connect");
        let (dummy, _) = tokio::sync::mpsc::unbounded_channel();
        let tx = std::mem::replace(&mut handles.outbound_tx, dummy);
        let buffer = handles.initial_text.clone();
        Peer {
            handles,
            app: OutboundQueue::new(tx),
            buffer,
        }
    }

    fn type_at(&mut self, pos: u32, text: &str) {
        let cs = changeset_for_insert(&self.buffer, pos, text);
        self.buffer = ot::apply(&cs, &self.buffer).unwrap();
        self.app.send(cs).unwrap();
    }

    /// Apply events until the buffer equals `want` or 10 s pass.
    async fn wait_for(&mut self, want: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.buffer != want {
            let ev = tokio::time::timeout_at(deadline, self.handles.events_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out; buffer is {:?}", self.buffer))
                .expect("network task running");
            match ev {
                NetEvent::Remote { cs, net_received } => {
                    let x = self.app.rebase_remote(&cs, net_received).unwrap();
                    self.buffer = ot::apply(&x, &self.buffer).unwrap();
                    self.app.report_seen();
                }
                NetEvent::Synced { net_received } => self.app.drop_received(net_received),
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a running Etherpad; run with --include-ignored"]
async fn emoji_text_stays_in_step_with_the_server() {
    let Ok(base) = std::env::var("PAD_ETHERPAD_BASE") else {
        eprintln!("PAD_ETHERPAD_BASE unset, skipping");
        return;
    };
    let pad_id = format!("pad-utf16-{}", uuid::Uuid::now_v7().simple());
    let mut a = Peer::join(&base, &pad_id).await;
    let mut b = Peer::join(&base, &pad_id).await;
    let start = a.buffer.clone();
    assert_eq!(start, b.buffer);

    // A types an emoji line at the start; B sees it.
    a.type_at(0, "x\u{1F600}y\n");
    let want = format!("x\u{1F600}y\n{start}");
    b.wait_for(&want).await;

    // B types after the emoji; A sees it.
    b.type_at(2, "Z");
    let want = format!("x\u{1F600}Zy\n{start}");
    a.wait_for(&want).await;

    // A third session loads what the server has.
    let c = Peer::join(&base, &pad_id).await;
    assert_eq!(c.buffer, want);
}
