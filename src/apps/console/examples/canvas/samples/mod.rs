//! Graphs made of the two sample kinds of block, which the canvas's own tests
//! use as well. Each kind is a module that knows nothing of the other.

#[allow(
    unused_imports,
    reason = "each test program and example uses a part of it"
)]
use canaveral_console::canvas::*;

#[allow(dead_code, reason = "each test program and example uses a part of it")]
mod providers;

#[allow(
    unused_imports,
    reason = "each test program and example uses a part of it"
)]
pub(crate) use providers::{Sample, many, sample};
