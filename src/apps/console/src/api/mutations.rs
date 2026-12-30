//! Changes that were sent, kept by the application rather than by the view
//! that started them.
//!
//! A view can close while its change is on the way. The store keeps the SDK's
//! call, so the outcome still arrives, and trying again sends the same
//! operation ID and body: the API answers with the first outcome instead of
//! making the change twice.

use std::{collections::HashMap, rc::Rc};

use canaveral_sdk::{Call, Error};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use serde_json::Value;

use super::{revisions::Recheck, Session};
use crate::bridge;

/// Names one change in the store.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct MutationId(u64);

/// Where a change stands.
#[derive(Clone, Debug)]
pub enum MutationState {
    Sending,
    /// The API's answer.
    Done(Value),
    /// The API refused, or the outcome is unknown: see
    /// [`Error::UncertainMutation`].
    Failed(Error),
}

/// What the application does once a change settles, such as reading the
/// changed data again. It runs after each send, even when the view that
/// started the change has closed.
pub type Then = Rc<dyn Fn(&MutationState, &mut App)>;

struct Entry {
    call: Call,
    state: MutationState,
    then: Option<Then>,
    recheck: Option<Recheck>,
    /// The `Canaveral-Expires-At` header of the answer: when a credential
    /// that the change issued expires.
    expires_at: Option<u64>,
    /// Nobody asks for it any more, so it goes once it has settled.
    let_go: bool,
    /// Owned here, so closing a view does not abort the request.
    _sending: Option<Task<()>>,
}

/// Every change of this run of the application, until it is forgotten.
#[derive(Default)]
pub struct Mutations {
    next: u64,
    entries: HashMap<MutationId, Entry>,
}

struct MutationsGlobal(Entity<Mutations>);

impl Global for MutationsGlobal {}

pub(super) fn init(cx: &mut App) {
    let mutations = cx.new(|_| Mutations::default());
    cx.set_global(MutationsGlobal(mutations));
}

impl Mutations {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<MutationsGlobal>().0.clone()
    }

    /// Sends a change and keeps it until [`Mutations::forget`]. The store
    /// keeps the response as JSON, whatever the call's type.
    pub fn send<R>(&mut self, call: Call<R>, cx: &mut Context<Self>) -> MutationId {
        self.insert(call, None, None, cx)
    }

    /// Sends a change, and runs `then` each time a send of it settles, also
    /// after [`Mutations::retry`].
    pub fn send_then<R>(
        &mut self,
        call: Call<R>,
        then: impl Fn(&MutationState, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> MutationId {
        self.insert(call, Some(Rc::new(then)), None, cx)
    }

    pub(super) fn send_rechecking<R>(
        &mut self,
        call: Call<R>,
        then: impl Fn(&MutationState, &mut App) + 'static,
        recheck: Option<Recheck>,
        cx: &mut Context<Self>,
    ) -> MutationId {
        self.insert(call, Some(Rc::new(then)), recheck, cx)
    }

    fn insert<R>(
        &mut self,
        call: Call<R>,
        then: Option<Then>,
        recheck: Option<Recheck>,
        cx: &mut Context<Self>,
    ) -> MutationId {
        let call = call.untyped();
        let id = MutationId(self.next);
        self.next += 1;
        self.entries.insert(
            id,
            Entry {
                call,
                state: MutationState::Sending,
                then,
                recheck,
                expires_at: None,
                let_go: false,
                _sending: None,
            },
        );
        self.dispatch(id, cx);
        id
    }

    /// Sends a change that failed again, with the same operation ID and body.
    pub fn retry(&mut self, id: MutationId, cx: &mut Context<Self>) {
        let current = Session::global(cx).read(cx).is_current();
        if current && matches!(self.state(id), Some(MutationState::Failed(_))) {
            self.dispatch(id, cx);
        }
    }

    pub fn state(&self, id: MutationId) -> Option<&MutationState> {
        self.entries.get(&id).map(|entry| &entry.state)
    }

    /// Whether the API may have made the change, even if it failed since.
    pub fn may_have_committed(&self, id: MutationId) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|entry| entry.call.may_have_committed())
    }

    /// When a credential that a done change issued expires, as the API
    /// said in its answer, in Unix seconds of the installation clock.
    pub fn expires_at(&self, id: MutationId) -> Option<u64> {
        self.entries.get(&id).and_then(|entry| entry.expires_at)
    }

    pub fn forget(&mut self, id: MutationId) {
        self.entries.remove(&id);
    }

    /// Forgets a change once it has settled. One that is on its way still
    /// arrives, which [`Mutations::forget`] would stop.
    pub fn let_go(&mut self, id: MutationId) {
        match self.entries.get_mut(&id) {
            Some(entry) if matches!(entry.state, MutationState::Sending) => entry.let_go = true,
            _ => self.forget(id),
        }
    }

    fn dispatch(&mut self, id: MutationId, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        entry.state = MutationState::Sending;
        // A clone of the call is the same operation.
        let mut call = entry.call.clone();
        let mut recheck = entry.recheck.take();
        let session = Session::global(cx);
        let reads = session.read(cx).shared_reads.clone();
        let sending = bridge::run(cx, call.clone().send());
        entry._sending = Some(cx.spawn(async move |this, cx| {
            let mut answer = sending.await;
            while let (Some(check), Err(error)) = (&mut recheck, &answer) {
                let Some(next) = check.after_refusal(&call, error, cx).await else {
                    break;
                };
                let next_send = this.update(cx, |this, cx| {
                    let entry = this.entries.get_mut(&id)?;
                    entry.call = next.clone();
                    Some(bridge::run(cx, next.clone().send()))
                });
                let Ok(Some(next_send)) = next_send else {
                    return;
                };
                call = next;
                answer = next_send.await;
            }
            let (state, expires_at) = match answer {
                Ok(response) => {
                    cx.update(|cx| {
                        if reads.same_session(&session.read(cx).shared_reads) {
                            reads.wrote(call.path(), &response);
                        }
                    });
                    (MutationState::Done(response.data), response.expires_at)
                }
                Err(error) => (MutationState::Failed(error), None),
            };
            let then = this.update(cx, |this, cx| {
                let entry = this.entries.get_mut(&id)?;
                entry.state = state.clone();
                entry.expires_at = expires_at;
                cx.notify();
                let then = entry.then.clone();
                if entry.let_go {
                    // This is the task, which has to run to its end.
                    if let Some(sending) = entry._sending.take() {
                        sending.detach();
                    }
                    this.forget(id);
                }
                then
            });
            // Outside the store's update, so `then` may read the store.
            if let Ok(Some(then)) = then {
                cx.update(|cx| then(&state, cx));
            }
        }));
        cx.notify();
    }
}
