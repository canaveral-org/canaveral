//! Lifecycle shared by canvas changes. The kind of edit supplies its content,
//! receipt and conflict wording. It does not get to extend a Deploy.
//!
//! | State | Shown | Available action | Leaves this state on |
//! | --- | --- | --- | --- |
//! | Waiting | Draft, prerequisite, or why the last try failed | Deploy, Take back | Deploy or withdrawal |
//! | Sending | Named request in progress | Take back the other drafts | API answer, including a lost or refused answer |
//! | Confirmed | Waiting for the named resource to be read | Take back | Read at the confirmed version, withdrawal, or deadline |
//! | Seen | Confirmed result in the current read | None | Reconciliation records it as done |
//! | Conflict | Named difference and how to resolve it | Keep mine, Take theirs, Take back | Resolution or withdrawal |
//! | Done | Applied count | None | Removed from the draft list |
//! | Dropped | Why the change is no longer possible, if it needs saying | Dismiss | Removed from the draft list |
//!
//! Waiting for a machine to release a volume or another deletion to finish
//! has the same deadline as waiting for a read. A deadline ends this Deploy's
//! authority to send. A request that was already sent still gets its answer.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use canaveral_sdk::types::Id;
use gpui_kit::{App, Global, WeakEntity};

use super::{map::Thing, screen::ProjectCanvas};
use crate::api::{MutationId, MutationState, Mutations, Session};

type Resource = ((Id, u64), (Id, Id), Thing);

struct PendingWrite {
    resource: Resource,
    canvas: WeakEntity<ProjectCanvas>,
    before: u64,
    deletion: bool,
    abandoned: bool,
}

#[derive(Default)]
struct OwnWrites {
    pending: std::collections::HashMap<MutationId, PendingWrite>,
    confirmed: BTreeMap<Resource, ChangeReceipt>,
}

#[derive(Clone, Copy)]
enum ChangeReceipt {
    Version(u64, u64),
    Removed,
}

impl Global for OwnWrites {}

/// A canvas can be replaced while its request still belongs to this sign-in.
/// Only receipts, never draft values or authority to send, outlive that view.
pub(super) fn track(
    id: MutationId,
    place: (Id, Id),
    thing: Thing,
    before: u64,
    deletion: bool,
    canvas: WeakEntity<ProjectCanvas>,
    cx: &mut App,
) {
    let Some(sign_in) = Session::global(cx).read(cx).confirmed_sign_in() else {
        return;
    };
    if !cx.has_global::<OwnWrites>() {
        cx.set_global(OwnWrites::default());
        let mutations = Mutations::global(cx);
        cx.observe(&mutations, |mutations, cx| {
            let orphaned: Vec<_> = cx
                .global::<OwnWrites>()
                .pending
                .iter()
                .filter(|(_, pending)| pending.abandoned || pending.canvas.upgrade().is_none())
                .map(|(&id, _)| id)
                .collect();
            for id in orphaned {
                let state = mutations.read(cx).state(id).cloned();
                if let Some(state) = state.filter(|state| !matches!(state, MutationState::Sending))
                {
                    arrived(id, Some(&state), cx);
                    mutations.update(cx, |mutations, _| mutations.forget(id));
                }
            }
        })
        .detach();
    }
    cx.global_mut::<OwnWrites>().pending.insert(
        id,
        PendingWrite {
            resource: (sign_in, place, thing),
            canvas,
            before,
            deletion,
            abandoned: false,
        },
    );
}

pub(super) fn abandon(id: MutationId, cx: &mut App) -> bool {
    if !cx.has_global::<OwnWrites>() {
        return false;
    }
    let Some(pending) = cx.global_mut::<OwnWrites>().pending.get_mut(&id) else {
        return false;
    };
    pending.abandoned = true;
    true
}

pub(super) fn arrived(id: MutationId, state: Option<&MutationState>, cx: &mut App) {
    if !cx.has_global::<OwnWrites>() || matches!(state, Some(MutationState::Sending)) {
        return;
    }
    let writes = cx.global_mut::<OwnWrites>();
    let Some(pending) = writes.pending.remove(&id) else {
        return;
    };
    let receipt = match state {
        Some(MutationState::Done(_)) if pending.deletion => ChangeReceipt::Removed,
        Some(MutationState::Failed(error))
            if pending.deletion && crate::model::errors::answer_was_lost(error) =>
        {
            ChangeReceipt::Removed
        }
        Some(MutationState::Done(answer)) => {
            let Some(version) = answer["version"]
                .as_u64()
                .filter(|&version| version > pending.before)
            else {
                return;
            };
            let before = match writes.confirmed.get(&pending.resource) {
                Some(ChangeReceipt::Version(earlier, previous)) if *previous == pending.before => {
                    *earlier
                }
                _ => pending.before,
            };
            ChangeReceipt::Version(before, version)
        }
        _ => return,
    };
    writes.confirmed.insert(pending.resource, receipt);
    if writes.confirmed.len() > 256 {
        writes.confirmed.pop_first();
    }
}

fn own_write(place: (Id, Id), thing: Thing, cx: &App) -> Option<ChangeReceipt> {
    let sign_in = Session::global(cx).read(cx).confirmed_sign_in()?;
    cx.try_global::<OwnWrites>()?
        .confirmed
        .get(&(sign_in, place, thing))
        .copied()
}

pub(super) fn own_version(place: (Id, Id), thing: Thing, cx: &App) -> Option<(u64, u64)> {
    match own_write(place, thing, cx)? {
        ChangeReceipt::Version(before, after) => Some((before, after)),
        ChangeReceipt::Removed => None,
    }
}

pub(super) fn own_removal(place: (Id, Id), thing: Thing, cx: &App) -> bool {
    matches!(own_write(place, thing, cx), Some(ChangeReceipt::Removed))
}

/// One short status on a block. When several drafts concern the same block,
/// a choice takes precedence over a wait, an active request, and a refusal.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum BlockProgress {
    Draft,
    Failed,
    Applying,
    Machine,
    Choice,
}

impl BlockProgress {
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Waiting for you",
            Self::Failed => "Could not be applied",
            Self::Applying => "Being applied",
            Self::Machine => "Waiting for machine",
            Self::Choice => "Needs your choice",
        }
    }

    pub fn reading(confirmed: Confirmation) -> Self {
        if confirmed.expired {
            Self::Failed
        } else {
            Self::Applying
        }
    }
}

pub(super) const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// The write operations authorized by a single press, consumed as they start.
pub(super) struct Attempt<S>(BTreeSet<S>);

impl<S: Ord> Attempt<S> {
    pub fn new(steps: impl IntoIterator<Item = S>) -> Self {
        Self(steps.into_iter().collect())
    }

    pub fn start(&mut self, step: &S) -> bool {
        self.0.remove(step)
    }

    pub fn discard(&mut self, step: &S) {
        self.0.remove(step);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Receipt(pub u64);

/// The UI stops waiting at the deadline, but a later current read must
/// still be reconciled against the confirmed version.
#[derive(Clone, Copy, Debug)]
pub(super) struct Confirmation {
    pub receipt: Receipt,
    pub expired: bool,
}

impl Confirmation {
    pub fn new(version: u64, active: bool) -> Self {
        Self {
            receipt: Receipt(version),
            expired: !active,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Observation {
    Wait,
    Seen,
    Conflict,
    Dropped,
}

impl Receipt {
    pub fn observe(self, version: Option<u64>, matches: bool) -> Observation {
        match version {
            None => Observation::Dropped,
            Some(version) if version < self.0 => Observation::Wait,
            Some(_) if matches => Observation::Seen,
            Some(_) => Observation::Conflict,
        }
    }
}

/// Services in a mutual dependency are removed in one group. Every other
/// dependency must still be confirmed before any member of the group starts.
pub(super) fn cycles<K: Copy + Ord>(graph: &BTreeMap<K, BTreeSet<K>>) -> Vec<BTreeSet<K>> {
    fn reachable<K: Copy + Ord>(start: K, graph: &BTreeMap<K, BTreeSet<K>>) -> BTreeSet<K> {
        let mut seen = BTreeSet::new();
        let mut queue = vec![start];
        while let Some(node) = queue.pop() {
            if seen.insert(node) {
                queue.extend(graph.get(&node).into_iter().flatten().copied());
            }
        }
        seen
    }

    let mut groups = Vec::new();
    let mut assigned = BTreeSet::new();
    for &node in graph.keys() {
        if assigned.contains(&node) {
            continue;
        }
        let group: BTreeSet<_> = reachable(node, graph)
            .into_iter()
            .filter(|&other| reachable(other, graph).contains(&node))
            .collect();
        if group.len() > 1 {
            assigned.extend(group.iter().copied());
            groups.push(group);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};

    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    enum Resource {
        Service,
        Database,
        Volume,
        Address,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Draft {
        Waiting,
        Sending,
        Confirmed(Receipt),
        Conflict,
    }

    struct World {
        version: u64,
        value: bool,
        other_value: Option<bool>,
        draft: Option<Draft>,
        taken_back: bool,
        held: bool,
        gone: bool,
    }

    /// Drive the same authorization and receipt rules as the view, with the
    /// API and replica reads represented as separate events.
    #[test]
    fn seeded_deploys_reach_a_state_that_can_be_left() {
        const SEED: u64 = 0xcafe_2026_d3c3_0030;
        let mut random = SEED;
        let mut pick = |limit: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random % limit
        };
        for round in 0..96 {
            let context = || format!("seed {SEED:#x}, scenario {round}");
            let resources = [
                Resource::Service,
                Resource::Database,
                Resource::Volume,
                Resource::Address,
            ];
            let mut world = BTreeMap::new();
            for resource in resources {
                for id in 0..2 + pick(3) {
                    world.insert(
                        (resource, id),
                        World {
                            version: 1,
                            value: false,
                            other_value: None,
                            draft: Some(Draft::Waiting),
                            taken_back: false,
                            held: resource == Resource::Volume && pick(2) == 0,
                            gone: false,
                        },
                    );
                }
            }
            let keys: Vec<_> = world.keys().copied().collect();
            let mut attempt = None;
            let mut press = 0;
            let mut sent = BTreeSet::new();
            let mut answers = VecDeque::new();
            for event in 0..104 {
                let key = keys[pick(keys.len() as u64) as usize];
                let kind = if event < 80 {
                    pick(9)
                } else {
                    (event - 80) % 8
                };
                match kind {
                    0 if attempt.is_none() => {
                        press += 1;
                        attempt = Some(Attempt::new(world.iter().filter_map(|(&key, one)| {
                            (one.draft == Some(Draft::Waiting)).then_some(key)
                        })));
                    }
                    1 if event < 80 => {
                        let one = world.get_mut(&key).unwrap();
                        if one.draft != Some(Draft::Sending) {
                            one.draft = None;
                            one.taken_back = true;
                            if let Some(attempt) = &mut attempt {
                                attempt.discard(&key);
                            }
                        }
                    }
                    2 if event < 80 => {
                        let one = world.get_mut(&key).unwrap();
                        one.version += 1;
                        one.value = pick(2) == 1;
                        one.other_value = Some(one.value);
                    }
                    3 | 4 => {
                        if let Some(key) = answers.pop_front() {
                            let one = world.get_mut(&key).unwrap();
                            if one.gone || (event < 80 && pick(4) == 0) {
                                one.draft = Some(Draft::Conflict);
                            } else {
                                one.version += 1;
                                one.value = true;
                                one.other_value = None;
                                one.draft = Some(Draft::Confirmed(Receipt(one.version)));
                                if event < 80 && pick(4) == 0 {
                                    // A lost answer or an external reversal can
                                    // arrive before the first current read.
                                    one.version += 1;
                                    one.value = false;
                                    one.other_value = Some(false);
                                }
                            }
                        }
                    }
                    5 if answers.is_empty() => {
                        // Returning to a project, or reaching the deadline,
                        // ends authority, and keeps any uncertain draft visible.
                        attempt = None;
                        for one in world.values_mut() {
                            if matches!(one.draft, Some(Draft::Confirmed(_))) {
                                one.draft = Some(Draft::Conflict);
                            }
                        }
                    }
                    6 => world.get_mut(&key).unwrap().held = false,
                    7 if event < 80 => {
                        let one = world.get_mut(&key).unwrap();
                        one.gone = true;
                        if let Some(attempt) = &mut attempt {
                            attempt.discard(&key);
                        }
                        if one.draft != Some(Draft::Sending)
                            && !matches!(one.draft, Some(Draft::Confirmed(_)))
                        {
                            one.draft = None;
                        }
                    }
                    _ => {}
                }
                for (&key, one) in &mut world {
                    let allowed = !one.held
                        && !one.gone
                        && pick(4) == 0
                        && attempt.as_mut().is_some_and(|attempt| attempt.start(&key));
                    if allowed {
                        assert!(press > 0 && !one.taken_back, "{}", context());
                        assert!(sent.insert((press, key)), "{}", context());
                        one.draft = Some(Draft::Sending);
                        answers.push_back(key);
                    }
                    if let Some(Draft::Confirmed(receipt)) = one.draft {
                        let version = if one.gone {
                            None
                        } else if event < 80 && pick(3) == 0 {
                            Some(one.version.saturating_sub(2))
                        } else {
                            Some(one.version)
                        };
                        match receipt.observe(version, one.value) {
                            Observation::Wait => {}
                            Observation::Seen => one.draft = None,
                            Observation::Conflict => one.draft = Some(Draft::Conflict),
                            Observation::Dropped => one.draft = None,
                        }
                        if version.is_some_and(|version| version >= receipt.0) && !one.value {
                            assert_eq!(one.draft, Some(Draft::Conflict), "{}", context());
                        }
                    }
                }
            }
            for one in world.values_mut().filter(|one| one.held) {
                if one.draft == Some(Draft::Waiting) {
                    one.draft = Some(Draft::Conflict);
                }
            }
            for _ in 0..3 {
                // With a still world, finish answers and let remaining waiting
                // drafts go in at most three explicit Deploys.
                attempt = Some(Attempt::new(world.iter().filter_map(|(&key, one)| {
                    (one.draft == Some(Draft::Waiting)).then_some(key)
                })));
                press += 1;
                for (&key, one) in &mut world {
                    if attempt.as_mut().unwrap().start(&key) {
                        assert!(
                            !one.taken_back && sent.insert((press, key)),
                            "{}",
                            context()
                        );
                        one.draft = Some(Draft::Sending);
                    }
                    if one.draft == Some(Draft::Sending) {
                        one.version += 1;
                        one.value = true;
                        one.other_value = None;
                        one.draft = Some(Draft::Confirmed(Receipt(one.version)));
                    }
                    if let Some(Draft::Confirmed(receipt)) = one.draft {
                        one.draft = match receipt.observe(Some(one.version), one.value) {
                            Observation::Seen => None,
                            Observation::Conflict => Some(Draft::Conflict),
                            _ => one.draft,
                        };
                    }
                }
            }
            for one in world.values() {
                assert!(
                    matches!(one.draft, None | Some(Draft::Conflict)),
                    "{}",
                    context()
                );
                if !one.gone && !one.taken_back && one.draft.is_none() {
                    assert_eq!(one.value, one.other_value.unwrap_or(true), "{}", context());
                }
            }
        }
    }
}
