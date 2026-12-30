//! Precedence when both a storage resource's lifecycle and its capacity are reported.

use crate::model::look::Tone;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Severity {
    Other,
    NearlyFull,
    Changing,
    GoingAway,
    NeedsAttention,
    Unavailable,
}

pub(crate) fn worst(
    states: impl IntoIterator<Item = (Severity, Tone, String)>,
) -> Option<(Tone, String)> {
    states
        .into_iter()
        .max_by_key(|(severity, ..)| *severity)
        .map(|(_, tone, words)| (tone, words))
}
