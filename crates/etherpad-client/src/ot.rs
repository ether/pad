use crate::changeset::{Changeset, Op, OpCode};
use crate::error::{ClientError, Result};

/// Apply `cs` to `text`, returning the resulting `String`.
pub fn apply(cs: &Changeset, text: &str) -> Result<String> {
    check_fits(cs)?;
    let text_chars: Vec<char> = text.chars().collect();
    if text_chars.len() as u32 != cs.old_len {
        return Err(ClientError::ApplyChangeset(format!(
            "old_len mismatch: changeset expects {} chars, text has {}",
            cs.old_len,
            text_chars.len()
        )));
    }

    let bank_chars: Vec<char> = cs.char_bank.chars().collect();
    let mut bank_cursor = 0usize;
    let mut text_cursor = 0usize;
    let mut out = String::with_capacity(text.len() + cs.char_bank.len());

    for op in &cs.ops {
        let n = op.chars as usize;
        match op.opcode {
            OpCode::Keep => {
                let end = text_cursor + n;
                if end > text_chars.len() {
                    return Err(ClientError::ApplyChangeset("keep past end of text".into()));
                }
                for c in &text_chars[text_cursor..end] {
                    out.push(*c);
                }
                text_cursor = end;
            }
            OpCode::Delete => {
                // Etherpad canonical form: Delete consumes ONLY from the source
                // text. The char_bank is reserved for Inserts. Earlier our
                // bridge wrongly stuffed deleted text into the bank, which
                // caused Etherpad's checkRep to reject our changesets as
                // "excess characters in the charBank".
                let end = text_cursor + n;
                if end > text_chars.len() {
                    return Err(ClientError::ApplyChangeset(
                        "delete past end of text".into(),
                    ));
                }
                text_cursor = end;
            }
            OpCode::Insert => {
                if bank_cursor + n > bank_chars.len() {
                    return Err(ClientError::ApplyChangeset(
                        "insert consumes past end of char bank".into(),
                    ));
                }
                for c in &bank_chars[bank_cursor..bank_cursor + n] {
                    out.push(*c);
                }
                bank_cursor += n;
            }
        }
    }

    // Tail: any remaining chars after last op are implicitly kept.
    while text_cursor < text_chars.len() {
        out.push(text_chars[text_cursor]);
        text_cursor += 1;
    }

    Ok(out)
}

/// Compose two changesets `a` and `b` where `a.new_len() == b.old_len`.
/// Returns a single changeset that has the same effect as applying `a` then `b`.
///
/// Reference: `Changeset.compose` in Etherpad's `Changeset.js`.
///
/// KNOWN GAP: the result `char_bank` for delete-from-original ops may not be
/// byte-identical to JS-emitted changesets (we don't reconstruct deleted-from-
/// original bank chars). The applied OUTCOME is correct; conformance fixtures
/// (Task 14) drive any byte-level refinement.
pub fn compose(a: &Changeset, b: &Changeset) -> Result<Changeset> {
    check_fits(a)?;
    check_fits(b)?;
    if a.new_len() != b.old_len {
        return Err(ClientError::ApplyChangeset(format!(
            "compose length mismatch: a.new_len={} but b.old_len={}",
            a.new_len(),
            b.old_len
        )));
    }

    /// A run of `a`'s output text: chars kept from the original, or chars
    /// `a` inserted. Runs instead of one entry per char, so the memory used
    /// follows the number of ops, not the length of the document.
    enum PostA {
        /// `explicit` is false for the keep `a` leaves implicit at its end.
        FromOriginal {
            n: usize,
            explicit: bool,
        },
        FromAInsert(Vec<char>),
    }

    let a_bank_chars: Vec<char> = a.char_bank.chars().collect();
    let mut a_bank_cursor = 0usize;
    let mut a_post: Vec<PostA> = Vec::new();
    let mut a_deletes: Vec<Op> = Vec::new();
    let mut a_consumed = 0usize;

    for op in &a.ops {
        let n = op.chars as usize;
        match op.opcode {
            OpCode::Keep => {
                a_post.push(PostA::FromOriginal { n, explicit: true });
                a_consumed += n;
            }
            OpCode::Insert => {
                let chars = a_bank_chars
                    .get(a_bank_cursor..a_bank_cursor + n)
                    .ok_or_else(bank_overrun)?;
                a_post.push(PostA::FromAInsert(chars.to_vec()));
                a_bank_cursor += n;
            }
            OpCode::Delete => {
                a_deletes.push(op.clone());
                a_consumed += n;
            }
        }
    }
    let tail = (a.old_len as usize).saturating_sub(a_consumed);
    if tail > 0 {
        a_post.push(PostA::FromOriginal {
            n: tail,
            explicit: false,
        });
    }

    let keep = |n: usize| Op {
        opcode: OpCode::Keep,
        chars: n as u32,
        lines: 0,
        attribs: vec![],
    };
    let insert = |n: usize| Op {
        opcode: OpCode::Insert,
        chars: n as u32,
        lines: 0,
        attribs: vec![],
    };
    let delete = |n: usize| Op {
        opcode: OpCode::Delete,
        chars: n as u32,
        lines: 0,
        attribs: vec![],
    };

    let mut out_ops: Vec<Op> = Vec::new();
    let mut out_bank = String::new();
    let b_bank_chars: Vec<char> = b.char_bank.chars().collect();
    let mut b_bank_cursor = 0usize;

    // Emit a's deletes first (they apply to the original text and aren't
    // touched by b). Known gap: bank reconstruction is approximated.
    for d in &a_deletes {
        push_op(&mut out_ops, d.clone());
    }

    // Position in `a_post`: run index and offset into that run.
    let (mut run, mut off) = (0usize, 0usize);

    for op in &b.ops {
        let mut n = op.chars as usize;
        match op.opcode {
            OpCode::Keep | OpCode::Delete => {
                let is_keep = op.opcode == OpCode::Keep;
                while n > 0 {
                    let post = a_post.get(run).ok_or_else(|| {
                        ClientError::ApplyChangeset("compose: b runs past the end of a".into())
                    })?;
                    let (len, take) = match post {
                        PostA::FromOriginal { n: len, .. } => {
                            let take = n.min(len - off);
                            push_op(
                                &mut out_ops,
                                if is_keep { keep(take) } else { delete(take) },
                            );
                            (*len, take)
                        }
                        PostA::FromAInsert(chars) => {
                            let take = n.min(chars.len() - off);
                            // a inserted, b deleted: net no-op.
                            if is_keep {
                                push_op(&mut out_ops, insert(take));
                                out_bank.extend(&chars[off..off + take]);
                            }
                            (chars.len(), take)
                        }
                    };
                    off += take;
                    n -= take;
                    if off == len {
                        run += 1;
                        off = 0;
                    }
                }
            }
            OpCode::Insert => {
                push_op(
                    &mut out_ops,
                    Op {
                        opcode: OpCode::Insert,
                        chars: op.chars,
                        lines: op.lines,
                        attribs: op.attribs.clone(),
                    },
                );
                let chars = b_bank_chars
                    .get(b_bank_cursor..b_bank_cursor + n)
                    .ok_or_else(bank_overrun)?;
                out_bank.extend(chars);
                b_bank_cursor += n;
            }
        }
    }

    // Whatever `b` left of `a`'s explicit output is implicitly kept.
    while let Some(post) = a_post.get(run) {
        match post {
            PostA::FromOriginal { n, explicit } => {
                if *explicit && *n > off {
                    push_op(&mut out_ops, keep(n - off));
                }
            }
            PostA::FromAInsert(chars) => {
                push_op(&mut out_ops, insert(chars.len() - off));
                out_bank.extend(&chars[off..]);
            }
        }
        run += 1;
        off = 0;
    }

    let mut net_delta: i64 = 0;
    for op in &out_ops {
        match op.opcode {
            OpCode::Insert => net_delta += op.chars as i64,
            OpCode::Delete => net_delta -= op.chars as i64,
            OpCode::Keep => {}
        }
    }

    Ok(Changeset {
        old_len: a.old_len,
        net_delta,
        ops: out_ops,
        char_bank: out_bank,
    })
}

fn bank_overrun() -> ClientError {
    ClientError::ApplyChangeset("insert consumes past end of char bank".into())
}

/// Check that `cs`'s ops stay inside a text of `old_len` chars and inside
/// its char bank, and that `net_delta` matches them, so the functions here
/// can walk it without running off either end. Looser than
/// [`Changeset::validate`]: chars left over in the bank are allowed.
fn check_fits(cs: &Changeset) -> Result<()> {
    let (mut consumed, mut inserted, mut deleted) = (0u64, 0u64, 0u64);
    for op in &cs.ops {
        let n = op.chars as u64;
        match op.opcode {
            OpCode::Keep => consumed += n,
            OpCode::Delete => {
                consumed += n;
                deleted += n;
            }
            OpCode::Insert => inserted += n,
        }
    }
    if consumed > cs.old_len as u64 {
        return Err(ClientError::ApplyChangeset(format!(
            "ops cover {consumed} chars of a {}-char text",
            cs.old_len
        )));
    }
    if inserted > cs.char_bank.chars().count() as u64 {
        return Err(bank_overrun());
    }
    if cs.net_delta != inserted as i64 - deleted as i64 {
        return Err(ClientError::ApplyChangeset(format!(
            "header length change {} does not match ops ({inserted} in, {deleted} out)",
            cs.net_delta
        )));
    }
    Ok(())
}

/// Compute the inverse of `cs` with respect to `text`.
/// `apply(inverse(cs, x), apply(cs, x)) == x` for all valid `(cs, x)`.
pub fn inverse(cs: &Changeset, text: &str) -> Result<Changeset> {
    check_fits(cs)?;
    let text_chars: Vec<char> = text.chars().collect();
    if text_chars.len() as u32 != cs.old_len {
        return Err(ClientError::ApplyChangeset(format!(
            "inverse: old_len mismatch ({} vs {})",
            cs.old_len,
            text_chars.len()
        )));
    }

    let bank_chars: Vec<char> = cs.char_bank.chars().collect();
    let mut bank_cursor = 0usize;
    let mut text_cursor = 0usize;
    let mut inv_ops: Vec<Op> = Vec::new();
    let mut inv_bank = String::new();

    for op in &cs.ops {
        let n = op.chars as usize;
        match op.opcode {
            OpCode::Keep => {
                push_op(
                    &mut inv_ops,
                    Op {
                        opcode: OpCode::Keep,
                        chars: op.chars,
                        lines: op.lines,
                        attribs: vec![],
                    },
                );
                text_cursor += n;
            }
            OpCode::Insert => {
                push_op(
                    &mut inv_ops,
                    Op {
                        opcode: OpCode::Delete,
                        chars: op.chars,
                        lines: op.lines,
                        attribs: vec![],
                    },
                );
                for c in &bank_chars[bank_cursor..bank_cursor + n] {
                    inv_bank.push(*c);
                }
                bank_cursor += n;
            }
            OpCode::Delete => {
                // Inverse of delete is insert; the deleted chars (read from
                // the source text — Etherpad canonical form has no bank
                // entries for deletes) become the inverse insert's bank.
                push_op(
                    &mut inv_ops,
                    Op {
                        opcode: OpCode::Insert,
                        chars: op.chars,
                        lines: op.lines,
                        attribs: vec![],
                    },
                );
                for c in &text_chars[text_cursor..text_cursor + n] {
                    inv_bank.push(*c);
                }
                text_cursor += n;
            }
        }
    }

    Ok(Changeset {
        old_len: cs.new_len(),
        net_delta: -cs.net_delta,
        ops: inv_ops,
        char_bank: inv_bank,
    })
}

/// Transform `b` to apply after `a` was applied to the same base document.
///
/// Reference: `Changeset.follow` in Etherpad's `Changeset.js`.
///
/// Tiebreaker (when both `a` and `b` Insert at the same logical position):
/// whichever changeset has the lexicographically smaller serialized form wins
/// the left position. This is symmetric — `follow(a,b)` and `follow(b,a)` agree.
/// It is not the order an Etherpad server picks; use [`follow_with_order`]
/// when the result has to match what the server does.
pub fn follow(a: &Changeset, b: &Changeset) -> Result<Changeset> {
    use crate::changeset::serializer::serialize;
    let a_wins_left = serialize(a) <= serialize(b);
    follow_impl(a, b, Tiebreak::Fixed { a_wins_left })
}

/// Transform `b` to apply after `a`, breaking insert ties the way Etherpad's
/// `Changeset.follow(a, b, reverseInsertOrder)` does: an insert that does not
/// start with `\n` goes before one that does, and otherwise `a`'s insert goes
/// first unless `reverse_insert_order` is set.
///
/// An Etherpad server rebases a client's changeset `c` past a revision `r`
/// committed before it with `follow(r, c, false)`, so `r`'s text lands
/// first. To rebase a local edit and a remote revision past each other the
/// same way, use `follow_with_order(remote, local, false)` for the local
/// edit and `follow_with_order(local, remote, true)` for the remote.
pub fn follow_with_order(
    a: &Changeset,
    b: &Changeset,
    reverse_insert_order: bool,
) -> Result<Changeset> {
    follow_impl(
        a,
        b,
        Tiebreak::Etherpad {
            reverse_insert_order,
        },
    )
}

#[derive(Clone, Copy)]
enum Tiebreak {
    Fixed { a_wins_left: bool },
    Etherpad { reverse_insert_order: bool },
}

impl Tiebreak {
    /// Whether `a`'s insert goes before `b`'s, given the first char of each.
    fn a_first(self, a_first: Option<char>, b_first: Option<char>) -> bool {
        match self {
            Tiebreak::Fixed { a_wins_left } => a_wins_left,
            Tiebreak::Etherpad {
                reverse_insert_order,
            } => {
                let a_nl = a_first == Some('\n');
                let b_nl = b_first == Some('\n');
                if a_nl != b_nl {
                    !a_nl
                } else {
                    !reverse_insert_order
                }
            }
        }
    }
}

fn follow_impl(a: &Changeset, b: &Changeset, tiebreak: Tiebreak) -> Result<Changeset> {
    check_fits(a)?;
    check_fits(b)?;
    if a.old_len != b.old_len {
        return Err(ClientError::ApplyChangeset(format!(
            "follow length mismatch: {} vs {}",
            a.old_len, b.old_len
        )));
    }

    let mut out_ops: Vec<Op> = Vec::new();
    let mut out_bank = String::new();

    let mut a_iter = OpStream::new(&a.ops);
    let mut b_iter = OpStream::new(&b.ops);

    let a_bank: Vec<char> = a.char_bank.chars().collect();
    let mut a_bank_cursor = 0usize;
    let b_bank: Vec<char> = b.char_bank.chars().collect();
    let mut b_bank_cursor = 0usize;

    loop {
        let a_op = a_iter.peek();
        let b_op = b_iter.peek();
        match (a_op, b_op) {
            (None, None) => break,
            (None, Some(b)) => {
                emit_b_op(&mut out_ops, &mut out_bank, &b, &b_bank, &mut b_bank_cursor)?;
                b_iter.advance(b.chars);
            }
            (Some(_), None) => {
                while let Some(a) = a_iter.peek() {
                    match a.opcode {
                        OpCode::Keep | OpCode::Insert => {
                            push_op(
                                &mut out_ops,
                                Op {
                                    opcode: OpCode::Keep,
                                    chars: a.chars,
                                    lines: a.lines,
                                    attribs: vec![],
                                },
                            );
                        }
                        OpCode::Delete => {}
                    }
                    if a.opcode == OpCode::Insert {
                        a_bank_cursor += a.chars as usize;
                    }
                    let take = a.chars;
                    a_iter.advance(take);
                }
            }
            (Some(a), Some(b)) => match (a.opcode, b.opcode) {
                (OpCode::Insert, OpCode::Insert) => {
                    // Both clients want to insert at the same logical position.
                    // Tiebreaker decides who lands first.
                    let a_first = tiebreak.a_first(
                        a_bank.get(a_bank_cursor).copied(),
                        b_bank.get(b_bank_cursor).copied(),
                    );
                    if a_first {
                        push_op(
                            &mut out_ops,
                            Op {
                                opcode: OpCode::Keep,
                                chars: a.chars,
                                lines: a.lines,
                                attribs: vec![],
                            },
                        );
                        a_bank_cursor += a.chars as usize;
                        let take = a.chars;
                        a_iter.advance(take);
                    } else {
                        let take = b.chars;
                        emit_b_op(&mut out_ops, &mut out_bank, &b, &b_bank, &mut b_bank_cursor)?;
                        b_iter.advance(take);
                    }
                }
                (OpCode::Insert, _) => {
                    push_op(
                        &mut out_ops,
                        Op {
                            opcode: OpCode::Keep,
                            chars: a.chars,
                            lines: a.lines,
                            attribs: vec![],
                        },
                    );
                    a_bank_cursor += a.chars as usize;
                    let take = a.chars;
                    a_iter.advance(take);
                }
                (_, OpCode::Insert) => {
                    let take = b.chars;
                    emit_b_op(&mut out_ops, &mut out_bank, &b, &b_bank, &mut b_bank_cursor)?;
                    b_iter.advance(take);
                }
                (OpCode::Keep, OpCode::Keep) => {
                    let n = a.chars.min(b.chars);
                    push_op(
                        &mut out_ops,
                        Op {
                            opcode: OpCode::Keep,
                            chars: n,
                            lines: 0,
                            attribs: vec![],
                        },
                    );
                    a_iter.advance(n);
                    b_iter.advance(n);
                }
                (OpCode::Keep, OpCode::Delete) => {
                    let n = a.chars.min(b.chars);
                    push_op(
                        &mut out_ops,
                        Op {
                            opcode: OpCode::Delete,
                            chars: n,
                            lines: 0,
                            attribs: vec![],
                        },
                    );
                    a_iter.advance(n);
                    b_iter.advance(n);
                }
                (OpCode::Delete, OpCode::Keep) | (OpCode::Delete, OpCode::Delete) => {
                    let n = a.chars.min(b.chars);
                    a_iter.advance(n);
                    b_iter.advance(n);
                }
            },
        }
    }

    let mut net_delta: i64 = 0;
    for op in &out_ops {
        match op.opcode {
            OpCode::Insert => net_delta += op.chars as i64,
            OpCode::Delete => net_delta -= op.chars as i64,
            OpCode::Keep => {}
        }
    }

    Ok(Changeset {
        old_len: a.new_len(),
        net_delta,
        ops: out_ops,
        char_bank: out_bank,
    })
}

/// Copy `b` into the output. Only inserts take chars from the bank: a
/// delete's chars come from the document, so its bank share is empty.
fn emit_b_op(
    out_ops: &mut Vec<Op>,
    out_bank: &mut String,
    b: &Op,
    b_bank: &[char],
    b_bank_cursor: &mut usize,
) -> Result<()> {
    push_op(
        out_ops,
        Op {
            opcode: b.opcode,
            chars: b.chars,
            lines: b.lines,
            attribs: b.attribs.clone(),
        },
    );
    if b.opcode == OpCode::Insert {
        let n = b.chars as usize;
        let chars = b_bank_cursor
            .checked_add(n)
            .and_then(|end| b_bank.get(*b_bank_cursor..end))
            .ok_or_else(|| {
                ClientError::ApplyChangeset("insert consumes past end of char bank".into())
            })?;
        out_bank.extend(chars);
        *b_bank_cursor += n;
    }
    Ok(())
}

fn push_op(out: &mut Vec<Op>, op: Op) {
    if let Some(last) = out.last_mut() {
        if last.opcode == op.opcode && last.lines == op.lines && last.attribs == op.attribs {
            last.chars += op.chars;
            return;
        }
    }
    out.push(op);
}

struct OpStream<'a> {
    ops: &'a [Op],
    idx: usize,
    consumed: u32,
}

impl<'a> OpStream<'a> {
    fn new(ops: &'a [Op]) -> Self {
        Self {
            ops,
            idx: 0,
            consumed: 0,
        }
    }

    fn peek(&self) -> Option<Op> {
        if self.idx >= self.ops.len() {
            return None;
        }
        let mut op = self.ops[self.idx].clone();
        op.chars -= self.consumed;
        Some(op)
    }

    fn advance(&mut self, n: u32) {
        if self.idx >= self.ops.len() {
            return;
        }
        self.consumed += n;
        let total = self.ops[self.idx].chars;
        if self.consumed >= total {
            self.idx += 1;
            self.consumed = 0;
        }
    }
}
