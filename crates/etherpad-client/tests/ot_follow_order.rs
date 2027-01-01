//! `follow` with deletes after the other side's ops run out, and
//! `follow_with_order`, which breaks same-position insert ties the way an
//! Etherpad server does.

use etherpad_client::changeset::parser::parse;
use etherpad_client::ot::{apply, follow, follow_with_order};

#[test]
fn follow_keeps_a_delete_that_comes_after_the_other_inserts() {
    // "hello world\n": remote inserts "X" at 0, local deletes "world".
    // The remote has no trailing keep, so the local delete is copied after
    // the remote's ops run out.
    let base = "hello world\n";
    let remote = parse("Z:c>1+1$X").unwrap();
    let local = parse("Z:c<5=6-5$").unwrap();

    let local_after = follow(&remote, &local).expect("follow must succeed");
    let remote_after = follow(&local, &remote).expect("follow must succeed");

    let via_remote = apply(&local_after, &apply(&remote, base).unwrap()).unwrap();
    let via_local = apply(&remote_after, &apply(&local, base).unwrap()).unwrap();
    assert_eq!(via_remote, "Xhello \n");
    assert_eq!(via_local, "Xhello \n");
}

#[test]
fn follow_keeps_a_replace_that_comes_after_the_other_inserts() {
    let base = "hello world\n";
    let remote = parse("Z:c>1+1$X").unwrap();
    let local = parse("Z:c>0=6-5+5$there").unwrap();

    let local_after = follow(&remote, &local).unwrap();
    assert_eq!(
        apply(&local_after, &apply(&remote, base).unwrap()).unwrap(),
        "Xhello there\n"
    );
}

#[test]
fn follow_with_order_puts_the_first_argument_first_on_a_tie() {
    let base = "ab\n";
    // Local inserts "A" at 1, remote inserts "X" at 1. "A" sorts before "X",
    // so the serialized tiebreak would put the local insert first; the
    // server puts the revision it committed first (the remote) on the left.
    let remote = parse("Z:3>1=1+1$X").unwrap();
    let local = parse("Z:3>1=1+1$A").unwrap();

    let local_after = follow_with_order(&remote, &local, false).unwrap();
    let remote_after = follow_with_order(&local, &remote, true).unwrap();

    let server = apply(&local_after, &apply(&remote, base).unwrap()).unwrap();
    let client = apply(&remote_after, &apply(&local, base).unwrap()).unwrap();
    assert_eq!(server, "aXAb\n");
    assert_eq!(client, "aXAb\n");
}

#[test]
fn follow_with_order_puts_a_newline_insert_after_text() {
    let base = "ab\n";
    // The remote starts with a newline, the local insert does not: Etherpad
    // puts the text first so it does not split a line.
    let remote = parse("Z:3>1=1|1+1$\n").unwrap();
    let local = parse("Z:3>1=1+1$A").unwrap();

    let local_after = follow_with_order(&remote, &local, false).unwrap();
    let remote_after = follow_with_order(&local, &remote, true).unwrap();

    let server = apply(&local_after, &apply(&remote, base).unwrap()).unwrap();
    let client = apply(&remote_after, &apply(&local, base).unwrap()).unwrap();
    assert_eq!(server, "aA\nb\n");
    assert_eq!(client, "aA\nb\n");
}
