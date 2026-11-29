//! Privacy mode (#501, ADR 0010): while it is on, every conversation but
//! the selected one hides its details, in both frontends.
//!
//! A hidden row keeps its place, its state markers (unread, flagged, has
//! attachments) and its date; its sender, subject, preview, thread count
//! and labels are replaced by placeholder bars. The bars' lengths come
//! from the row's id, never from its text, so they look like a list
//! without saying how long a subject is. This module holds what both
//! frontends draw and say the same way; the drawing is theirs.

/// What a screen reader is told for a hidden row, before its state.
pub const HIDDEN_ROW_LABEL: &str = "Hidden message";

/// Which part of a row a placeholder stands for: each part gets lengths
/// of its own, so the bars on one row do not all line up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderPart {
    /// The sender or recipients.
    Sender,
    /// The subject.
    Subject,
    /// The preview line.
    Preview,
}

impl PlaceholderPart {
    fn salt(self) -> u64 {
        match self {
            Self::Sender => 0x51_7c_c1_b7_27_22_0a_95,
            Self::Subject => 0x9e_37_79_b9_7f_4a_7c_15,
            Self::Preview => 0xc2_b2_ae_3d_27_d4_eb_4f,
        }
    }
}

/// One of `lengths`, picked by the row's `id` (a thread, draft or outbox
/// job id) and the `part`: the same row always gets the same length, and
/// nothing about the hidden text decides it. `lengths` must not be empty;
/// an empty slice gives 0.
pub fn placeholder_length(id: i64, part: PlaceholderPart, lengths: &[usize]) -> usize {
    if lengths.is_empty() {
        return 0;
    }
    // A 64-bit mix (SplitMix64's finaliser) so neighbouring ids differ.
    let mut x = (id as u64) ^ part.salt();
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    lengths[(x % lengths.len() as u64) as usize]
}
