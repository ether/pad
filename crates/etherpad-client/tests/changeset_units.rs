//! Converting changesets between Etherpad's UTF-16 unit counts and chars.

use etherpad_client::changeset::parser::parse;
use etherpad_client::changeset::serializer::serialize;
use etherpad_client::changeset::units::{chars_to_utf16, utf16_to_chars};
use etherpad_client::ot::apply;

#[test]
fn remote_emoji_insert_converts_to_one_char() {
    // A browser inserts one emoji (two UTF-16 units) after "ab".
    let wire = parse("Z:3>2=2+2$\u{1F600}").unwrap();
    wire.validate_utf16().unwrap();
    let cs = utf16_to_chars(&wire, "ab\n").unwrap();
    assert_eq!(serialize(&cs), "Z:3>1=2+1$\u{1F600}");
    assert_eq!(apply(&cs, "ab\n").unwrap(), "ab\u{1F600}\n");
}

#[test]
fn keep_over_an_emoji_counts_two_units_on_the_wire() {
    let text = "\u{1F600}b\n";
    // Type "x" after the emoji: keep 1 char.
    let cs = parse("Z:3>1=1+1$x").unwrap();
    let wire = chars_to_utf16(&cs, text).unwrap();
    assert_eq!(serialize(&wire), "Z:4>1=2+1$x");
    wire.validate_utf16().unwrap();
    assert_eq!(
        serialize(&utf16_to_chars(&wire, text).unwrap()),
        "Z:3>1=1+1$x"
    );
}

#[test]
fn delete_of_an_emoji_round_trips() {
    let text = "a\u{1F600}\n";
    let wire = parse("Z:4<2=1-2$").unwrap();
    let cs = utf16_to_chars(&wire, text).unwrap();
    assert_eq!(serialize(&cs), "Z:3<1=1-1$");
    assert_eq!(apply(&cs, text).unwrap(), "a\n");
    assert_eq!(serialize(&chars_to_utf16(&cs, text).unwrap()), "Z:4<2=1-2$");
}

#[test]
fn op_that_splits_an_emoji_is_an_error() {
    let wire = parse("Z:4<1=1-1$").unwrap();
    assert!(utf16_to_chars(&wire, "a\u{1F600}\n").is_err());
}

#[test]
fn wrong_length_is_an_error() {
    let wire = parse("Z:3>1+1$x").unwrap();
    // "a😀\n" is 4 units.
    assert!(utf16_to_chars(&wire, "a\u{1F600}\n").is_err());
}

#[test]
fn ascii_is_unchanged() {
    let text = "one\nhello\n";
    let cs = parse("Z:a>2|1=4=2+2$AB").unwrap();
    assert_eq!(chars_to_utf16(&cs, text).unwrap(), cs);
    assert_eq!(utf16_to_chars(&cs, text).unwrap(), cs);
}
