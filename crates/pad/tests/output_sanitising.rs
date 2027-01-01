//! Text that came from a server or a co-editor is cleaned before pad prints
//! it outside the TUI: `--restore` snapshots, scanner entries, snapshots kept
//! across a share.

use pad::buffer::Buffer;
use pad::buffer::sidecar::SidecarHandle;
use pad::recover::snapshot_for_terminal;
use pad::share::scanner::parse_instances;
use serde_json::json;

#[test]
fn restore_output_drops_escape_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("s.snapshot");
    std::fs::write(&p, "line one\n\u{1b}]52;c;aGk=\u{7}line two\n").unwrap();
    assert_eq!(
        snapshot_for_terminal(&p).unwrap(),
        "line one\n]52;c;aGk=line two\n"
    );
}

#[test]
fn scanner_keeps_only_plain_https_instances() {
    let body = json!([
        {"url": "https://good.example", "name": "Good\u{1b}[2J pad"},
        {"url": "https://good.example:8443/", "name": "Port"},
        {"url": "http://plain.example", "name": "Plain"},
        {"url": "https://path.example/p/x", "name": "Path"},
        {"url": "https://user@creds.example", "name": "Creds"},
        {"url": "javascript:alert(1)", "name": "JS"},
        {"url": "https://q.example/?x=1", "name": "Query"},
    ]);
    let got: Vec<(String, String)> = parse_instances(&body)
        .into_iter()
        .map(|i| (i.url, i.label))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "https://good.example".to_string(),
                "Good[2J pad".to_string()
            ),
            ("https://good.example:8443".to_string(), "Port".to_string()),
        ]
    );
}

#[test]
fn two_pre_share_snapshots_in_one_second_are_both_kept() {
    let state = tempfile::tempdir().unwrap();
    let sc = SidecarHandle::new_untitled(state.path()).unwrap();
    let mut local = Buffer::empty();
    local.insert_str("local text");
    let mut remote = Buffer::empty();
    remote.insert_str("remote text");
    sc.pre_share_snapshot(&local).unwrap();
    sc.pre_share_snapshot(&remote).unwrap();
    let mut texts: Vec<String> = std::fs::read_dir(sc.dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("pre-share-"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["local text", "remote text"]);
}
