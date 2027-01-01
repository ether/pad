//! Typed representation of an Etherpad changeset.
//!
//! Wire format: `Z:<old_len>(<>|<|=)<delta>(<ops>)$<char_bank>`
//! Ops: `*<n>` attribute, `|<n>` newlines, `+<n>` insert n chars from bank,
//!      `-<n>` delete n chars, `=<n>` keep n chars. All numbers in base36.
//!
//! See `https://github.com/ether/etherpad-lite/blob/develop/src/static/js/Changeset.js`.

pub mod parser;
pub mod serializer;
pub mod units;

use crate::attrib_pool::AttribPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    Insert, // +
    Delete, // -
    Keep,   // =
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub opcode: OpCode,
    /// Number of characters this op operates on.
    pub chars: u32,
    /// Number of newlines in this op's run.
    pub lines: u32,
    /// Attribute IDs (base36-decoded) applied to this op.
    pub attribs: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changeset {
    /// Length of the document this changeset applies to, in chars.
    pub old_len: u32,
    /// Net change in length. Positive = doc grows.
    pub net_delta: i64,
    pub ops: Vec<Op>,
    pub char_bank: String,
}

impl Changeset {
    pub fn new_len(&self) -> u32 {
        (self.old_len as i64 + self.net_delta) as u32
    }

    /// Check that the ops agree with the header and the char bank, the way
    /// Etherpad's `checkRep` does: keeps and deletes fit in `old_len`, the
    /// inserts use the whole bank and nothing more, and `net_delta` matches
    /// the ops. Lengths are counted in chars.
    pub fn validate(&self) -> crate::error::Result<()> {
        self.validate_counting(|s| s.chars().count())
    }

    /// [`Self::validate`] for a changeset as it is on the wire, where
    /// Etherpad counts lengths in UTF-16 code units.
    pub fn validate_utf16(&self) -> crate::error::Result<()> {
        self.validate_counting(|s| s.encode_utf16().count())
    }

    fn validate_counting(&self, len: impl Fn(&str) -> usize) -> crate::error::Result<()> {
        use crate::error::ClientError;
        let (mut consumed, mut inserted, mut deleted) = (0u64, 0u64, 0u64);
        for op in &self.ops {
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
        if consumed > self.old_len as u64 {
            return Err(ClientError::ParseChangeset(format!(
                "ops cover {consumed} of {} chars",
                self.old_len
            )));
        }
        let bank = len(&self.char_bank) as u64;
        if inserted != bank {
            return Err(ClientError::ParseChangeset(format!(
                "inserts use {inserted} chars but the bank has {bank}"
            )));
        }
        if self.net_delta != inserted as i64 - deleted as i64 {
            return Err(ClientError::ParseChangeset(format!(
                "header length change {} does not match ops ({inserted} in, {deleted} out)",
                self.net_delta
            )));
        }
        Ok(())
    }

    /// True if applying this changeset to any text-of-length-old_len is a no-op.
    pub fn is_identity(&self) -> bool {
        self.net_delta == 0
            && self.char_bank.is_empty()
            && self.ops.iter().all(|op| matches!(op.opcode, OpCode::Keep))
    }
}

/// A changeset paired with the attribute pool it references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesetWithPool {
    pub cs: Changeset,
    pub pool: AttribPool,
}
