//! Joining a pad gives up when the server accepts the connection and then
//! says nothing.

use std::time::Duration;

#[tokio::test]
async fn stalled_server_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Accept and hold connections without answering.
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });
    let base = format!("http://{addr}");
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        pad::share::network::connect_within(&base, "p", Duration::from_millis(300)),
    )
    .await
    .expect("connect must not hang");
    let err = res.err().expect("connect fails");
    assert!(err.message.contains("no answer"), "{}", err.message);
}
