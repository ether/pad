//! Live: a generated pad id, with the longest stem, is one Etherpad accepts.
//! Run with `--include-ignored` and `PAD_ETHERPAD_BASE`.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a running Etherpad; run with --include-ignored"]
async fn generated_pad_id_is_accepted() {
    let Ok(base) = std::env::var("PAD_ETHERPAD_BASE") else {
        eprintln!("PAD_ETHERPAD_BASE unset, skipping");
        return;
    };
    let id = pad::share::new_pad_id(Some(&"long file name ".repeat(10))).unwrap();
    assert!(id.chars().count() <= 50, "{id}");
    let handles = pad::share::network::connect(&base, &id)
        .await
        .unwrap_or_else(|e| panic!("connect to {id}: {}", e.message));
    assert!(!handles.author_id.is_empty());
    handles.task.abort();
}
