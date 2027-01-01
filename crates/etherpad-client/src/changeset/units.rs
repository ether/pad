//! Etherpad counts changeset lengths in UTF-16 code units (JavaScript string
//! length); [`crate::ot`] counts chars. These convert a changeset between
//! the two, given the text it applies to. They agree for text with no
//! characters outside the Basic Multilingual Plane (such as emoji).

use super::{Changeset, OpCode};
use crate::error::{ClientError, Result};

/// Convert a changeset from the wire (UTF-16 units) to chars. `text` is the
/// document it applies to. Errors if an op would split a character.
pub fn utf16_to_chars(cs: &Changeset, text: &str) -> Result<Changeset> {
    convert(cs, text, Direction::Utf16ToChars)
}

/// Convert a changeset counted in chars to UTF-16 units for the wire.
/// `text` is the document it applies to.
pub fn chars_to_utf16(cs: &Changeset, text: &str) -> Result<Changeset> {
    convert(cs, text, Direction::CharsToUtf16)
}

#[derive(Clone, Copy)]
enum Direction {
    Utf16ToChars,
    CharsToUtf16,
}

/// Take `n` of `cs`'s units from `chars`, returning (chars taken, units
/// taken) in the other counting.
fn take(chars: &mut std::str::Chars<'_>, n: u32, dir: Direction, what: &str) -> Result<(u32, u32)> {
    let (mut taken_chars, mut taken_units) = (0u32, 0u32);
    let err = |m: &str| ClientError::ApplyChangeset(format!("{m} ({what})"));
    match dir {
        Direction::Utf16ToChars => {
            while taken_units < n {
                let c = chars
                    .next()
                    .ok_or_else(|| err("changeset runs past the end"))?;
                taken_units += c.len_utf16() as u32;
                taken_chars += 1;
            }
            if taken_units != n {
                return Err(err("changeset splits a character"));
            }
            Ok((taken_chars, n))
        }
        Direction::CharsToUtf16 => {
            for _ in 0..n {
                let c = chars
                    .next()
                    .ok_or_else(|| err("changeset runs past the end"))?;
                taken_units += c.len_utf16() as u32;
            }
            Ok((n, taken_units))
        }
    }
}

fn convert(cs: &Changeset, text: &str, dir: Direction) -> Result<Changeset> {
    let text_chars = text.chars().count();
    let text_units = text.encode_utf16().count();
    let (expected_old, new_old) = match dir {
        Direction::Utf16ToChars => (text_units, text_chars),
        Direction::CharsToUtf16 => (text_chars, text_units),
    };
    if cs.old_len as usize != expected_old {
        return Err(ClientError::ApplyChangeset(format!(
            "changeset expects a text of {}, the text has {expected_old}",
            cs.old_len
        )));
    }
    let mut doc = text.chars();
    let mut bank = cs.char_bank.chars();
    let mut ops = Vec::with_capacity(cs.ops.len());
    let mut net_delta = 0i64;
    for op in &cs.ops {
        let (c, u) = match op.opcode {
            OpCode::Keep | OpCode::Delete => take(&mut doc, op.chars, dir, "text")?,
            OpCode::Insert => take(&mut bank, op.chars, dir, "char bank")?,
        };
        let n = match dir {
            Direction::Utf16ToChars => c,
            Direction::CharsToUtf16 => u,
        };
        match op.opcode {
            OpCode::Insert => net_delta += n as i64,
            OpCode::Delete => net_delta -= n as i64,
            OpCode::Keep => {}
        }
        let mut op = op.clone();
        op.chars = n;
        ops.push(op);
    }
    Ok(Changeset {
        old_len: u32::try_from(new_old)
            .map_err(|_| ClientError::ApplyChangeset("text too long".into()))?,
        net_delta,
        ops,
        char_bank: cs.char_bank.clone(),
    })
}
