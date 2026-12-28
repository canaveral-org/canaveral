//! How something does, for a mark that has a shape and a colour for each.

/// From the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tone {
    /// It runs and is healthy.
    Good,
    /// Nothing is known of it, or it does nothing.
    Idle,
    /// It is on its way.
    Busy,
    Warning,
    Danger,
}
