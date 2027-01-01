//! `ShareState::drain` stops sharing, and leaves the buffer and the pending
//! edits alone, when a remote change cannot be applied or the network task
//! has ended.

use etherpad_client::changeset::parser::parse;
use pad::buffer::Buffer;
use pad::share::ShareState;
use pad::share::bridge::changeset_for_insert;
use pad::share::network::{NetEvent, PresenceEvent};
use pad::share::outbound::{AppMsg, OutboundQueue};
use tokio::sync::mpsc;

struct Rig {
    share: ShareState,
    events: mpsc::UnboundedSender<NetEvent>,
    _presence: mpsc::UnboundedSender<PresenceEvent>,
    _app_rx: mpsc::UnboundedReceiver<AppMsg>,
}

fn rig(task: tokio::task::JoinHandle<Option<String>>) -> Rig {
    let (app_tx, app_rx) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let (presence, presence_rx) = mpsc::unbounded_channel();
    Rig {
        share: ShareState {
            pad_id: "p".into(),
            remote_base: "http://127.0.0.1:1".into(),
            author_id: "a.me".into(),
            outbound: OutboundQueue::new(app_tx),
            events_rx,
            presence_rx,
            net_task: task,
            authors: Default::default(),
        },
        events,
        _presence: presence,
        _app_rx: app_rx,
    }
}

fn running() -> tokio::task::JoinHandle<Option<String>> {
    tokio::spawn(std::future::pending())
}

#[tokio::test]
async fn remote_that_does_not_apply_stops_sharing_and_keeps_state() {
    let mut r = rig(running());
    let mut buf = Buffer::from_text("hello\n");
    // A pending local edit the network task has not received.
    let local = changeset_for_insert("hello\n", 5, "!");
    buf = Buffer::from_text(&etherpad_client::ot::apply(&local, &buf.text()).unwrap());
    r.share.outbound.send(local.clone()).unwrap();

    // A remote change for a different text (10 chars, not 6).
    r.events
        .send(NetEvent::Remote {
            cs: parse("Z:a>1+1$X").unwrap(),
            net_received: 0,
        })
        .unwrap();
    let reason = r.share.drain(&mut buf).expect("sharing stops");
    assert!(reason.contains("did not apply"), "{reason}");
    assert_eq!(buf.text(), "hello!\n");
    let pending: Vec<_> = r.share.outbound.pending().cloned().collect();
    assert_eq!(pending, vec![local]);
}

#[tokio::test]
async fn remote_that_rebases_but_does_not_fit_the_buffer_keeps_pending_edits() {
    let mut r = rig(running());
    // The pending edit is based on "hello\n", but the buffer has drifted.
    let local = changeset_for_insert("hello\n", 5, "!");
    r.share.outbound.send(local.clone()).unwrap();
    let mut buf = Buffer::from_text("something else\n");

    r.events
        .send(NetEvent::Remote {
            cs: parse("Z:6>1+1$X").unwrap(),
            net_received: 0,
        })
        .unwrap();
    assert!(r.share.drain(&mut buf).is_some());
    assert_eq!(buf.text(), "something else\n");
    let pending: Vec<_> = r.share.outbound.pending().cloned().collect();
    assert_eq!(pending, vec![local], "pending edits must not be rebased");
}

#[tokio::test]
async fn ended_network_task_reports_its_reason() {
    let task = tokio::spawn(async { Some("connection lost: reset".to_string()) });
    let mut r = rig(task);
    while !r.share.net_task.is_finished() {
        tokio::task::yield_now().await;
    }
    let mut buf = Buffer::from_text("hello\n");
    assert_eq!(
        r.share.drain(&mut buf).as_deref(),
        Some("connection lost: reset")
    );
}

#[tokio::test]
async fn remote_that_applies_keeps_sharing() {
    let mut r = rig(running());
    let mut buf = Buffer::from_text("hello\n");
    r.events
        .send(NetEvent::Remote {
            cs: parse("Z:6>1+1$X").unwrap(),
            net_received: 0,
        })
        .unwrap();
    assert_eq!(r.share.drain(&mut buf), None);
    assert_eq!(buf.text(), "Xhello\n");
}
