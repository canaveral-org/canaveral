//! Composition: the only place that calls several owners for one event.
//!
//! An owner decides from its own records and from facts it is given. When an
//! event crosses owners, the module here gathers the other owners' facts in
//! the command's transaction, passes them to the deciding owner as data, and
//! then stages each owner's writes in the order the event has always had.
//! Owners never call each other for these events.

use super::*;

pub(super) mod apps;
pub(super) mod cluster;
pub(super) mod database;
pub(super) mod maintenance_check;
pub(super) mod node_work;
mod rejoin;
mod replace_vm;
mod restore;
pub(super) mod work_queue;
pub use rejoin::{
    RejoinCertificate, RejoinCleanup, RejoinRequest, promote_rejoined_node, rejoin_node,
};
pub use replace_vm::{
    StatelessReplacement, lost_vm_needs_release, next_lost_vm, release_lost_vm,
    replace_stateless_vm, replacement_receipt,
};
pub use restore::{Superseded, supersede_predecessor};
pub(super) use work_queue::{
    Ranks, permanent_before_resume, permanent_fits_elsewhere, priority_preemption,
};
