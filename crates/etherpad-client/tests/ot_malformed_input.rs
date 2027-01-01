//! `follow`, `compose`, `inverse` and `apply` must return an error, never
//! panic, when given a changeset whose ops disagree with its header or its
//! char bank. Remote deletes positioned after a pending local insert are a
//! normal case and must transform cleanly.

use etherpad_client::changeset::parser::parse;
use etherpad_client::ot::{apply, compose, follow, inverse};

#[test]
fn follow_remote_delete_after_pending_insert() {
    // Local: insert "X" at 0 (no trailing keep, as the pad bridge emits).
    // Remote: delete "world" from "hello world\n".
    let base = "hello world\n";
    let local = parse("Z:c>1+1$X").unwrap();
    let remote = parse("Z:c<5=6-5$").unwrap();

    let remote_prime = follow(&local, &remote).expect("follow must succeed");
    let after_local = apply(&local, base).unwrap();
    assert_eq!(apply(&remote_prime, &after_local).unwrap(), "Xhello \n");
}

#[test]
fn follow_remote_replace_after_pending_insert() {
    let base = "hello world\n";
    let local = parse("Z:c>1+1$X").unwrap();
    // Replace "world" with "there".
    let remote = parse("Z:c>0=6-5+5$there").unwrap();

    let remote_prime = follow(&local, &remote).expect("follow must succeed");
    let after_local = apply(&local, base).unwrap();
    assert_eq!(
        apply(&remote_prime, &after_local).unwrap(),
        "Xhello there\n"
    );
}

#[test]
fn follow_rejects_insert_longer_than_bank() {
    let local = parse("Z:5>1+1$X").unwrap();
    let remote = parse("Z:5>3+3$").unwrap();
    assert!(follow(&local, &remote).is_err());
}

#[test]
fn follow_rejects_ops_past_old_len() {
    let local = parse("Z:5>1+1$X").unwrap();
    let remote = parse("Z:5<3=4-3$").unwrap();
    assert!(follow(&local, &remote).is_err());
}

#[test]
fn compose_rejects_keep_past_old_len_without_allocating() {
    // Keep count ~2e9 on an empty document.
    let a = parse("Z:0>0=zzzzzz$").unwrap();
    let b = parse("Z:0>0$").unwrap();
    assert!(compose(&a, &b).is_err());
}

#[test]
fn compose_rejects_insert_longer_than_bank() {
    let a = parse("Z:0>3+3$a").unwrap();
    let b = parse("Z:3>0=3$").unwrap();
    assert!(compose(&a, &b).is_err());
}

#[test]
fn inverse_rejects_delete_past_end() {
    let cs = parse("Z:2<5-5$").unwrap();
    assert!(inverse(&cs, "ab").is_err());
}

#[test]
fn inverse_rejects_insert_longer_than_bank() {
    let cs = parse("Z:2>4+4$a").unwrap();
    assert!(inverse(&cs, "ab").is_err());
}

#[test]
fn validate_rejects_net_delta_mismatch() {
    // Header says +2 but ops only insert 1.
    let cs = parse("Z:2>2+1$a").unwrap();
    assert!(cs.validate().is_err());
    assert!(apply(&cs, "ab").is_err());
}

#[test]
fn validate_accepts_ordinary_changesets() {
    for wire in [
        "Z:5>1+1=5$A",
        "Z:c<5=6-5$",
        "Z:c>0=6-5+5$there",
        "Z:6>2|1=3=1|1+2$x\n",
        "Z:1>0$",
    ] {
        parse(wire).unwrap().validate().unwrap_or_else(|e| {
            panic!("{wire} should validate: {e}");
        });
    }
}
