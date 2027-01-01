//! Text from a server shown in a message or on stderr loses control chars.

use pad::tui::sanitize::for_message;

#[test]
fn strips_escape_sequences_and_line_breaks() {
    let s = "server disconnected: \u{1b}]52;c;aGk=\u{7}bad\nline\u{9b}2J";
    assert_eq!(for_message(s), "server disconnected: ]52;c;aGk=badline2J");
}

#[test]
fn caps_length() {
    let s = "x".repeat(2000);
    let out = for_message(&s);
    assert_eq!(out.chars().count(), 503);
    assert!(out.ends_with("..."));
}
