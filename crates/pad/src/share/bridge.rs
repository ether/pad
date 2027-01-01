use etherpad_client::changeset::{Changeset, Op, OpCode};

/// Push the op(s) covering `run` (the exact chars a keep/delete/insert spans)
/// onto `ops`, in Etherpad's canonical form.
///
/// Etherpad's `checkRep` requires any op with `|<lines>` (lines > 0) to end its
/// run on a `\n`. Browsers apply changesets line-by-line (`mutateTextLines`),
/// so a multi-line op that ends mid-line makes them drop or misplace chars.
/// When `run` has newlines but doesn't end with one, split it at the last
/// `\n` into `|N<op><chars through last \n>` followed by `<op><rest>` with
/// lines 0. E.g. a keep over `"ab\ncd\nef"` becomes `|2=6=2`, not `|2=8`.
///
/// Attributes are left empty; callers add authorship downstream
/// (see `PadSession::send_changeset`).
fn push_run(ops: &mut Vec<Op>, opcode: OpCode, run: &str) {
    let chars = run.chars().count() as u32;
    if chars == 0 {
        return;
    }
    let lines = run.matches('\n').count() as u32;
    if lines > 0 && !run.ends_with('\n') {
        let last_nl_byte = run.rfind('\n').expect("has \\n");
        let prefix_chars = run[..last_nl_byte + 1].chars().count() as u32;
        ops.push(Op {
            opcode,
            chars: prefix_chars,
            lines,
            attribs: vec![],
        });
        ops.push(Op {
            opcode,
            chars: chars - prefix_chars,
            lines: 0,
            attribs: vec![],
        });
    } else {
        ops.push(Op {
            opcode,
            chars,
            lines,
            attribs: vec![],
        });
    }
}

/// The first `char_count` characters of `s`.
fn char_prefix(s: &str, char_count: u32) -> &str {
    match s.char_indices().nth(char_count as usize) {
        Some((byte, _)) => &s[..byte],
        None => s,
    }
}

/// Rebuild `cs` (based on `old_text`) in Etherpad's canonical wire form:
/// line counts taken from the text each op covers, multi-line runs split at
/// their last `\n` (see [`push_run`]), adjacent runs of the same kind merged,
/// deletes before inserts between keeps, and no trailing keep.
///
/// `ot::follow` works on chars only and leaves every rebased keep/delete with
/// `lines: 0`, which Etherpad rejects ("not in canonical form"). Attributes
/// are dropped, as everywhere in this module.
///
/// Errors if `cs` does not fit `old_text`: a different `old_len`, ops that
/// run past its end, or inserts that run past the char bank.
pub fn canonicalize(cs: &Changeset, old_text: &str) -> anyhow::Result<Changeset> {
    let old: Vec<char> = old_text.chars().collect();
    let bank: Vec<char> = cs.char_bank.chars().collect();
    if cs.old_len as usize != old.len() {
        anyhow::bail!(
            "changeset expects {} chars, text has {}",
            cs.old_len,
            old.len()
        );
    }
    let slice = |chars: &[char], from: usize, n: usize, what: &str| -> anyhow::Result<String> {
        from.checked_add(n)
            .and_then(|end| chars.get(from..end))
            .map(|c| c.iter().collect())
            .ok_or_else(|| anyhow::anyhow!("changeset runs past the end of its {what}"))
    };
    let (mut pos, mut bank_pos) = (0usize, 0usize);
    let mut ops = Vec::new();
    let (mut keep, mut del, mut ins) = (String::new(), String::new(), String::new());
    let flush_changes = |ops: &mut Vec<Op>, del: &mut String, ins: &mut String| {
        push_run(ops, OpCode::Delete, del);
        push_run(ops, OpCode::Insert, ins);
        del.clear();
        ins.clear();
    };
    for op in &cs.ops {
        let n = op.chars as usize;
        match op.opcode {
            OpCode::Keep => {
                if !del.is_empty() || !ins.is_empty() {
                    flush_changes(&mut ops, &mut del, &mut ins);
                }
                keep.push_str(&slice(&old, pos, n, "text")?);
                pos += n;
            }
            OpCode::Delete | OpCode::Insert => {
                if !keep.is_empty() {
                    push_run(&mut ops, OpCode::Keep, &keep);
                    keep.clear();
                }
                if matches!(op.opcode, OpCode::Delete) {
                    del.push_str(&slice(&old, pos, n, "text")?);
                    pos += n;
                } else {
                    ins.push_str(&slice(&bank, bank_pos, n, "char bank")?);
                    bank_pos += n;
                }
            }
        }
    }
    flush_changes(&mut ops, &mut del, &mut ins);
    Ok(Changeset {
        old_len: cs.old_len,
        net_delta: cs.net_delta,
        ops,
        char_bank: cs.char_bank.clone(),
    })
}

/// Build a Changeset that inserts `text` at char offset `pos` in the document
/// `old_text`. The leading keep and the insert are both split at line
/// boundaries as needed (see [`push_run`]).
pub fn changeset_for_insert(old_text: &str, pos: u32, text: &str) -> Changeset {
    let old_len = old_text.chars().count() as u32;
    let inserted = text.chars().count() as u32;
    let mut ops = Vec::new();
    push_run(&mut ops, OpCode::Keep, char_prefix(old_text, pos));
    push_run(&mut ops, OpCode::Insert, text);
    // Trailing keep is implicit in canonical form (final Keep covering rest
    // of doc is omitted).
    Changeset {
        old_len,
        net_delta: inserted as i64,
        ops,
        char_bank: text.to_string(),
    }
}

/// Build a Changeset that replaces `deleted_text` at offset `pos` in
/// `old_text` with `inserted_text` — a single-changeset form for the
/// Replace path so the server applies and broadcasts the substitution as
/// one atomic step. Keep, delete and insert runs are each split at line
/// boundaries as needed (see [`push_run`]).
pub fn changeset_for_replace(
    old_text: &str,
    pos: u32,
    deleted_text: &str,
    inserted_text: &str,
) -> Changeset {
    let old_len = old_text.chars().count() as u32;
    let deleted_chars = deleted_text.chars().count() as u32;
    let inserted_chars = inserted_text.chars().count() as u32;
    let mut ops = Vec::new();
    push_run(&mut ops, OpCode::Keep, char_prefix(old_text, pos));
    push_run(&mut ops, OpCode::Delete, deleted_text);
    push_run(&mut ops, OpCode::Insert, inserted_text);
    Changeset {
        old_len,
        net_delta: inserted_chars as i64 - deleted_chars as i64,
        ops,
        char_bank: inserted_text.to_string(),
    }
}

/// Build a Changeset that deletes `deleted_text` (which lives at offset `pos`
/// in the document `old_text`).
///
/// **Wire-format note:** Etherpad's `checkRep` asserts the `char_bank` is
/// EMPTY at the end of a changeset — only Insert ops consume from it. So
/// despite our knowing what the deleted text is, the bank STAYS empty.
/// The deleted chars are reconstructed server-side from the source text
/// + op.chars (see Changeset.ts `applyToText` case `-`).
pub fn changeset_for_delete(old_text: &str, pos: u32, deleted_text: String) -> Changeset {
    let old_len = old_text.chars().count() as u32;
    let deleted_chars = deleted_text.chars().count() as u32;
    let mut ops = Vec::new();
    push_run(&mut ops, OpCode::Keep, char_prefix(old_text, pos));
    push_run(&mut ops, OpCode::Delete, &deleted_text);
    // Trailing keep is implicit — omit even when non-zero.
    Changeset {
        old_len,
        net_delta: -(deleted_chars as i64),
        ops,
        char_bank: String::new(),
    }
}

#[cfg(test)]
mod canonicalize_tests {
    use super::*;
    use etherpad_client::changeset::parser::parse;

    #[test]
    fn rejects_a_changeset_for_different_text() {
        let cs = parse("Z:5>1=5+1$x").unwrap();
        assert!(canonicalize(&cs, "ab\n").is_err());
    }

    #[test]
    fn rejects_an_insert_past_the_bank() {
        let cs = parse("Z:3>3=1+3$x").unwrap();
        assert!(canonicalize(&cs, "ab\n").is_err());
    }

    #[test]
    fn rejects_a_delete_past_the_end() {
        let cs = parse("Z:3<5=1-5$").unwrap();
        assert!(canonicalize(&cs, "ab\n").is_err());
    }

    #[test]
    fn rebuilds_line_counts() {
        let cs = parse("Z:6>1=4+1$x").unwrap();
        let c = canonicalize(&cs, "ab\ncd\n").unwrap();
        assert_eq!(
            etherpad_client::changeset::serializer::serialize(&c),
            "Z:6>1|1=3=1+1$x"
        );
    }
}
