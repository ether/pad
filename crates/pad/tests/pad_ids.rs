//! New pad ids carry 128 random bits, and pad ids are encoded in URLs and
//! decoded when joining.

use pad::share::url_parse::parse_pad_url;
use pad::share::{new_pad_id, pad_url};

#[test]
fn untitled_id_is_random_and_url_safe() {
    let a = new_pad_id(None).unwrap();
    let b = new_pad_id(None).unwrap();
    assert_ne!(a, b);
    assert_eq!(a.len(), 22);
    assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
}

#[test]
fn stem_is_cleaned_and_kept() {
    let id = new_pad_id(Some("my notes/../etc?x#y")).unwrap();
    let (stem, random) = id.rsplit_once('-').unwrap();
    assert_eq!(stem, "my-notes-etc-x-y");
    assert_eq!(random.len(), 22);
}

#[test]
fn pad_url_encodes_the_id() {
    assert_eq!(
        pad_url("https://pad.example/", "a b/c?d"),
        "https://pad.example/p/a%20b%2Fc%3Fd"
    );
}

#[test]
fn joined_url_is_decoded() {
    let p = parse_pad_url("https://pad.example/p/a%20b").unwrap();
    assert_eq!(p.pad_id, "a b");
    assert_eq!(
        pad_url(&p.remote_base, &p.pad_id),
        "https://pad.example/p/a%20b"
    );
}
