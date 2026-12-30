//! The words a plugin and the core share.
//!
//! A plugin says what it provides, what it needs and what it cannot do. Only
//! the core decides: where something runs, what it may reach and who may use
//! it. A plugin links this crate and no other part of Canaveral, so it cannot
//! know another plugin or go around the core.
//!
//! Agreement between control nodes needs one more rule. What the cluster
//! commits carries everything the decision needs, such as a server's whole
//! recipe. Code that applies a commit never looks a plugin up, because another
//! node may have other plugins.

mod name;
mod registry;
#[cfg(feature = "testing")]
pub mod testing;
mod words;

pub use name::{InvalidName, PluginName};
pub use registry::{Provided, Refused, Registry};
pub use words::{
    Action, Blob, Capacity, Data, Endpoint, Image, Plugin, Ready, Requirement, Room, Server, State,
    Stop,
};
