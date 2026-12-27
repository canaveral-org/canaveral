//! Graphs made of the two sample kinds of block, which the canvas's own tests
//! use as well. Each kind is a module that knows nothing of the other.

#[allow(unused_imports)]
use canaveral_console::canvas::*;

#[allow(dead_code)]
mod providers;

#[allow(unused_imports)]
pub use providers::{many, sample, Sample};
