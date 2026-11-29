//! Privacy mode's placeholders (ADR 0010): their lengths come from a row's
//! id, never from its text, and vary from row to row.

use std::collections::BTreeSet;

use zmail_core::privacy::{HIDDEN_ROW_LABEL, PlaceholderPart, placeholder_length};

const LENGTHS: &[usize] = &[40, 55, 70];

#[test]
fn a_row_always_gets_the_same_length() {
    for id in [0, 1, 7, 42, -3, i64::MAX] {
        for part in [
            PlaceholderPart::Sender,
            PlaceholderPart::Subject,
            PlaceholderPart::Preview,
        ] {
            let length = placeholder_length(id, part, LENGTHS);
            assert!(LENGTHS.contains(&length));
            assert_eq!(placeholder_length(id, part, LENGTHS), length);
        }
    }
}

#[test]
fn neighbouring_rows_get_every_length() {
    let used: BTreeSet<usize> = (1..=12)
        .map(|id| placeholder_length(id, PlaceholderPart::Subject, LENGTHS))
        .collect();
    assert_eq!(used.len(), LENGTHS.len(), "{used:?}");
}

#[test]
fn the_parts_of_one_row_differ() {
    let differs = (1..=12).any(|id| {
        placeholder_length(id, PlaceholderPart::Sender, LENGTHS)
            != placeholder_length(id, PlaceholderPart::Subject, LENGTHS)
    });
    assert!(differs, "the sender and subject bars do not all line up");
}

#[test]
fn no_lengths_give_no_bar() {
    assert_eq!(placeholder_length(5, PlaceholderPart::Preview, &[]), 0);
}

#[test]
fn a_hidden_row_is_announced_as_hidden() {
    assert_eq!(HIDDEN_ROW_LABEL, "Hidden message");
}
