//! A NEW_CHANGES whose changeset disagrees with its own header or char bank
//! is a protocol error, not something to hand to `ot`.
#![cfg(feature = "mock-socket")]

use etherpad_client::session::{InboundEvent, PadSession, SessionConfig};
use etherpad_client::socket::mock::MockSocket;
use serde_json::json;

async fn session_with(changeset: &str) -> PadSession {
    let socket = MockSocket::new();
    let inject = socket.injector.clone();
    inject
        .send(json!({
            "type": "CLIENT_VARS",
            "data": {
                "userId": "a.me",
                "collab_client_vars": {"initialAttributedText": {"text": "hello\n"}, "rev": 0},
            },
        }))
        .unwrap();
    inject
        .send(json!({
            "type": "COLLABROOM",
            "data": {"type": "NEW_CHANGES", "newRev": 1, "changeset": changeset},
        }))
        .unwrap();
    let mut s = PadSession::new(
        Box::new(socket),
        SessionConfig {
            pad_id: "p".into(),
            token: "t.x".into(),
            protocol_version: 2,
        },
    );
    s.handshake().await.unwrap();
    s
}

#[tokio::test]
async fn insert_longer_than_bank_is_rejected() {
    let mut s = session_with("Z:6>3+3$").await;
    assert!(s.pump_once_event().await.is_err());
}

#[tokio::test]
async fn ops_past_old_len_are_rejected() {
    let mut s = session_with("Z:6<3=5-3$").await;
    assert!(s.pump_once_event().await.is_err());
}

#[tokio::test]
async fn emoji_insert_counted_in_utf16_is_accepted() {
    let mut s = session_with("Z:6>2=5+2$\u{1F600}").await;
    assert!(matches!(
        s.pump_once_event().await,
        Ok(InboundEvent::Changeset(_))
    ));
}
