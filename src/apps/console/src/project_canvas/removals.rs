//! Deletions confirmed in the canvas and held until Deploy.

use canaveral_sdk::types::{Id, PermanentState, VolumeCondition, VolumeResource, VolumeState};
use gpui_kit::{App, Context, Window};

use super::{applying::Send, map::Thing, screen::ProjectCanvas, text};
use crate::{
    api::{self, MutationId, MutationState, Mutations, Revision, live},
    canvas::Refusal,
    kit,
    model::{
        errors::{self, Wording},
        secrets,
        text::{secrets as secret_words, volumes as volume_words},
        volumes,
    },
    screens::change_dialog::{self, Change, Form},
};

pub(super) fn open_volume_removal(
    subject: crate::screens::volume::Subject,
    window: &mut Window,
    cx: &mut App,
) {
    change_dialog::open_canvas_removal(Thing::Volume(subject.volume.id), window, cx);
}

#[derive(Clone, Debug)]
pub(crate) struct Removal {
    pub place: (Id, Id),
    pub thing: Thing,
    pub revision: Revision,
}

impl Removal {
    pub(crate) fn read(line: &str, place: (Id, Id)) -> Option<Self> {
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let ["remove", kind, id, version] = words.as_slice() else {
            return None;
        };
        let id = id.parse().ok()?;
        let thing = match *kind {
            "service" => Thing::Service(id),
            "address" => Thing::Route(id),
            "database" => Thing::Database(id),
            "volume" => Thing::Volume(id),
            "secret" => Thing::Secret(id),
            "machine" => Thing::Vm(id),
            _ => return None,
        };
        Some(Self {
            place,
            thing,
            revision: Revision::exact(version.parse().ok()?),
        })
    }

    /// Whether `current` is what the person confirmed, apart from what a machine
    /// reported since. The data of a volume can grow with a report, so a volume
    /// has a rule of its own: [`VolumeHold`].
    fn confirms(&self, current: &Revision) -> bool {
        self.revision.number == current.number
            || (!matches!(self.thing, Thing::Volume(_)) && self.revision.same_settings(current))
    }

    pub(crate) fn written(&self) -> String {
        let (kind, id) = match self.thing {
            Thing::Service(id) => ("service", id),
            Thing::Route(id) => ("address", id),
            Thing::Database(id) => ("database", id),
            Thing::Volume(id) => ("volume", id),
            Thing::Secret(id) => ("secret", id),
            Thing::Vm(id) => ("machine", id),
        };
        format!("remove {kind} {id} {}\n", self.revision.number)
    }
}

pub(super) enum State {
    Draft,
    Sent(MutationId),
    Reading,
    Removing,
    Held,
    Failed(String),
    Conflict,
}

pub(super) struct Draft {
    pub removal: Removal,
    pub state: State,
}

impl Draft {
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Sent(_) | State::Reading)
    }

    pub(super) fn can_take_back(&self) -> bool {
        !matches!(
            self.state,
            State::Sent(_) | State::Reading | State::Removing
        )
    }
}

/// The confirmed volume. A later report may release the attachment, but
/// changing the desired volume still needs a fresh confirmation from the user.
pub(super) struct VolumeHold(VolumeResource);

impl VolumeHold {
    fn new(volume: &VolumeResource) -> Self {
        Self(volume.clone())
    }

    fn accepts(&self, current: &VolumeResource) -> bool {
        let before = &self.0;
        before.spec == current.spec
            && before.generation == current.generation
            && before.managed_by == current.managed_by
            && before.state == current.state
            && before.r#move == current.r#move
            && before.restored_from == current.restored_from
            && before.snapshot_schedule == current.snapshot_schedule
    }
}

impl ProjectCanvas {
    fn can_stage_removal(&self, thing: Thing, cx: &App) -> bool {
        let Some(things) = self.known_things() else {
            return false;
        };
        let map = self.map(cx);
        if map.managed.contains_key(&thing) || !self.can_change(cx) {
            return false;
        }
        match thing {
            Thing::Volume(id) => {
                self.databases_current(cx)
                    && !self
                        .databases()
                        .into_iter()
                        .flatten()
                        .any(|db| db.id == id && db.runtime.is_some())
                    && things.volumes.iter().any(|volume| {
                        volume.id == id
                            && (volumes::removes(volume, self.uses(id, things))
                                || (volumes::changes(volume)
                                    && volume.drift.is_none()
                                    && self.uses_will_be_released(thing, cx)))
                    })
            }
            Thing::Secret(id) => {
                secrets::readers_of(id, &things.services).is_empty()
                    || self.uses_will_be_released(thing, cx)
            }
            Thing::Database(_) => self.databases_current(cx),
            _ => self.removal_version(thing).is_some(),
        }
    }

    fn removal_version(&self, thing: Thing) -> Option<u64> {
        let things = self.known_things()?;
        match thing {
            Thing::Service(id) => self.service_of(id).map(|service| service.version),
            Thing::Database(id) => self
                .databases()?
                .iter()
                .find(|database| database.id == id)
                .map(|database| database.version),
            Thing::Volume(id) => things
                .volumes
                .iter()
                .find(|volume| volume.id == id)
                .map(|volume| volume.version),
            Thing::Secret(id) => things
                .secrets
                .iter()
                .find(|secret| secret.id == id)
                .map(|secret| secret.version),
            Thing::Vm(id) => things
                .vms
                .iter()
                .find(|machine| machine.id == id)
                .map(|machine| machine.version),
            Thing::Route(id) => things
                .routes
                .iter()
                .find(|route| route.id == id)
                .map(|route| route.version),
        }
    }

    /// The resource as it was read last, to tell a change from a report.
    pub(super) fn revision_of(&self, thing: Thing) -> Option<Revision> {
        let version = self.removal_version(thing)?;
        let things = self.known_things()?;
        let read = match thing {
            Thing::Service(id) => {
                let service = serde_json::json!(self.service_of(id)?);
                Revision::of(version, service, things.specs.get(&id))
            }
            Thing::Route(id) => {
                let route = things.routes.iter().find(|route| route.id == id)?;
                Revision::of(
                    version,
                    serde_json::json!(route),
                    things.route_specs.get(&id),
                )
            }
            Thing::Vm(id) => {
                let machine = things.vms.iter().find(|machine| machine.id == id)?;
                Revision::of(version, serde_json::json!(machine), None)
            }
            Thing::Volume(id) => {
                let volume = things.volumes.iter().find(|volume| volume.id == id)?;
                Revision::of(version, serde_json::json!(volume), None)
            }
            Thing::Database(_) | Thing::Secret(_) => Revision::exact(version),
        };
        Some(read)
    }

    /// An earlier request can have lost its answer without starting removal.
    pub(super) fn removal_is_reported(&self, thing: Thing) -> bool {
        let Some(things) = self.known_things() else {
            return false;
        };
        match thing {
            Thing::Service(id) => self
                .service_of(id)
                .is_some_and(|service| service.state == PermanentState::Deleting),
            Thing::Route(id) => things
                .routes
                .iter()
                .any(|route| route.id == id && route.state == PermanentState::Deleting),
            Thing::Vm(id) => things
                .vms
                .iter()
                .any(|vm| vm.id == id && vm.state == PermanentState::Deleting),
            Thing::Volume(id) => things
                .volumes
                .iter()
                .any(|volume| volume.id == id && volume.state == VolumeState::Deleting),
            Thing::Database(id) => {
                self.databases().into_iter().flatten().any(|database| {
                    database.id == id && crate::model::databases::deleting(database)
                })
            }
            Thing::Secret(_) => false,
        }
    }

    pub(crate) fn open_removal(&self, thing: Thing, window: &mut Window, cx: &mut Context<Self>) {
        let map = self.map(cx);
        let Some(block) = map.blocks.get(&thing) else {
            return;
        };
        let Some(revision) = self.revision_of(thing).filter(|_| self.can_change(cx)) else {
            return;
        };
        if !self.can_stage_removal(thing, cx) {
            return;
        }
        let removal = Removal {
            place: self.project_place(),
            thing,
            revision,
        };
        let mut note = self.removal_requirements(thing, cx);
        let mut intro = text::REMOVAL_WAITS;
        let mut lost = match thing {
            Thing::Secret(_) => secret_words::DELETE_INTRO,
            _ => text::removal_effect(thing),
        }
        .to_owned();
        let mut kept = None;
        if let Thing::Volume(id) = thing {
            intro = volume_words::REMOVE_INTRO;
            let Some(volume) = self
                .known_things()
                .into_iter()
                .flat_map(|things| &things.volumes)
                .find(|volume| volume.id == id)
            else {
                return;
            };
            note.push(volume_words::size(volume));
            lost = volume_words::removing(volume);
            kept = Some(volume_words::SNAPSHOTS_STAY);
        }
        let mut form = Form {
            note,
            ..Form::default()
        };
        let change = Change::new(
            text::REMOVE_DRAFT,
            intro,
            Vec::new(),
            text::ADD_TO_CHANGES,
            Box::new(move |_, cx| {
                if change_dialog::collect_canvas_removal(removal.clone(), cx) {
                    return Err(errors::NOTHING_CHANGED);
                }
                Err(errors::REOPEN_CHANGED)
            }),
        )
        .losing_data(
            kit::Removal {
                name: block.label.clone(),
                lost,
                kept,
            },
            &mut form,
        );
        change_dialog::open_versioned(change, form, window, cx);
    }

    pub(crate) fn stage_removal(
        &mut self,
        removal: Removal,
        cx: &mut Context<Self>,
    ) -> Result<(), Wording> {
        if self.project_place() != removal.place || !self.can_change(cx) {
            return Err(errors::SERVICE_CHANGE_FOR_ADMINS);
        }
        if !self
            .revision_of(removal.thing)
            .is_some_and(|current| removal.confirms(&current))
            || !self.can_stage_removal(removal.thing, cx)
        {
            return Err(errors::REOPEN_CHANGED);
        }
        if let Some(manager) = self.map(cx).managed.get(&removal.thing) {
            return Err(text::refused(&Refusal::new(text::changed_there(manager))));
        }
        if self
            .waiting
            .removals
            .get(&removal.thing)
            .is_some_and(|draft| !draft.can_take_back())
        {
            return Err(errors::REOPEN_CHANGED);
        }
        self.removal_taken_back(removal.thing, cx);
        if let Thing::Volume(id) = removal.thing {
            if let Some(hold) = self
                .known_things()
                .into_iter()
                .flat_map(|things| &things.volumes)
                .find(|volume| volume.id == id)
                .map(VolumeHold::new)
            {
                self.waiting.held_volumes.insert(id, hold);
            }
        }
        let thing = removal.thing;
        self.waiting.removals.insert(
            thing,
            Draft {
                removal,
                state: State::Draft,
            },
        );
        self.draw(cx);
        self.reveal_thing(thing, cx);
        Ok(())
    }

    pub(super) fn take_back_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        if self
            .waiting
            .removals
            .get(&thing)
            .is_some_and(Draft::can_take_back)
        {
            self.waiting.removals.remove(&thing);
            if let Thing::Volume(id) = thing {
                self.waiting.held_volumes.remove(&id);
            }
            self.removal_taken_back(thing, cx);
            self.draw(cx);
        }
    }

    pub(super) fn keep_my_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        let Some(revision) = self.revision_of(thing) else {
            return;
        };
        if let Some(draft) = self
            .waiting
            .removals
            .get_mut(&thing)
            .filter(|draft| matches!(draft.state, State::Conflict))
        {
            draft.removal.revision = revision;
            draft.state = State::Draft;
            self.draw(cx);
        }
    }

    /// An acknowledged removal finishes when its own list no longer has it.
    /// A read of an unrelated list is needed only before sending a new removal.
    pub(super) fn finish_removals(&mut self, cx: &mut Context<Self>) {
        if self.is_lost() || self.known_things().is_none() {
            return;
        }
        let gone: Vec<_> = self
            .waiting
            .removals
            .iter()
            .filter_map(|(&thing, draft)| {
                (matches!(draft.state, State::Reading | State::Removing)
                    && (!matches!(thing, Thing::Database(_)) || self.databases_current(cx))
                    && self.removal_version(thing).is_none())
                .then_some(thing)
            })
            .collect();
        for thing in gone {
            self.forget_removal(thing, cx);
        }
    }

    fn forget_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        self.waiting.removals.remove(&thing);
        if let Thing::Volume(id) = thing {
            self.waiting.held_volumes.remove(&id);
        }
        self.removed_by_us(thing, cx);
    }

    pub(super) fn follow_removals(&mut self, cx: &mut Context<Self>) {
        if !self.can_change(cx) || self.waiting.removals.is_empty() {
            return;
        }
        let removals: Vec<_> = self.waiting.removals.keys().copied().collect();
        for thing in removals {
            if self.removal_request_in_flight(thing, cx) {
                continue;
            }
            let current = self.revision_of(thing);
            let accepted_volume = match (thing, self.known_things()) {
                (Thing::Volume(id), Some(things)) => self
                    .waiting
                    .held_volumes
                    .get(&id)
                    .zip(things.volumes.iter().find(|volume| volume.id == id))
                    .is_some_and(|(hold, volume)| hold.accepts(volume)),
                _ => false,
            };
            let own = self
                .waiting
                .own_versions
                .get(&thing)
                .copied()
                .or_else(|| super::progress::own_version(self.project_place(), thing, cx));
            let ours = super::progress::own_removal(self.project_place(), thing, cx)
                && self.removal_is_reported(thing);
            let draft = self.waiting.removals.get_mut(&thing).unwrap();
            let Some(current) = current else {
                if !matches!(draft.state, State::Sent(_)) {
                    self.forget_removal(thing, cx);
                }
                continue;
            };
            if matches!(draft.state, State::Removing) {
                continue;
            }
            let confirmed = draft.removal.revision.number;
            if confirmed == current.number {
                // One that was kept over a restart knows only its number.
                draft.removal.revision = current;
                continue;
            }
            // A report says nothing about why a removal could not be applied.
            let reported = draft.removal.confirms(&current);
            let carry = reported
                || accepted_volume
                || own.is_some_and(|(before, written)| {
                    confirmed == before && current.number == written && written > before
                });
            if carry && !draft.busy() {
                draft.removal.revision = current;
                let keeps = matches!(draft.state, State::Held)
                    || (reported && matches!(draft.state, State::Failed(_)));
                if !keeps {
                    draft.state = State::Draft;
                }
            } else if !draft.busy() {
                // The list can come after the draft, and our answer after we left.
                draft.state = if ours {
                    State::Removing
                } else {
                    State::Conflict
                };
            }
        }
    }

    fn removal_request_in_flight(&self, thing: Thing, cx: &App) -> bool {
        match thing {
            Thing::Database(id) => {
                !self.databases_current(cx)
                    || self
                        .waiting
                        .bindings
                        .drafts
                        .get(&id)
                        .is_some_and(|draft| matches!(draft.state, super::links::State::Sent(..)))
            }
            Thing::Service(id) => self.service_request_in_flight(id),
            Thing::Route(id) => self
                .waiting
                .addresses
                .get(&id)
                .is_some_and(|draft| matches!(draft.state, super::addresses::State::Sent(..))),
            _ => false,
        }
    }

    pub(super) fn volume_still_held(&self, thing: Thing) -> bool {
        let Thing::Volume(id) = thing else {
            return false;
        };
        self.known_things()
            .into_iter()
            .flat_map(|things| &things.volumes)
            .find(|volume| volume.id == id)
            .is_some_and(|volume| {
                volume.observed.as_ref().is_some_and(|seen| seen.attached)
                    || volume.conditions.iter().any(|condition| {
                        matches!(
                            condition,
                            VolumeCondition::AttachmentPending | VolumeCondition::DetachUnconfirmed
                        )
                    })
            })
    }

    pub(super) fn deploy_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        if !self.start_request(Send::Removal(thing), cx) {
            return;
        }
        let removal = self.waiting.removals[&thing].removal.clone();
        let version = removal.revision.number;
        let sent = self.send_removal(removal, cx);
        match &sent {
            Ok(id) => {
                self.track_receipt(*id, thing, version, true, cx);
                self.removal_was_sent(thing);
            }
            Err(_) => self.removal_failed(thing, cx),
        }
        let draft = self.waiting.removals.get_mut(&thing).unwrap();
        draft.state = sent.map_or_else(|why| State::Failed(why.what.to_string()), State::Sent);
    }

    fn send_removal(
        &self,
        removal: Removal,
        cx: &mut Context<Self>,
    ) -> Result<MutationId, Wording> {
        if self.removal_version(removal.thing) != Some(removal.revision.number) {
            return Err(errors::REOPEN_CHANGED);
        }
        if let Thing::Volume(id) = removal.thing {
            let volume = self
                .known_things()
                .and_then(|things| things.volumes.iter().find(|volume| volume.id == id));
            if volume.is_none_or(|volume| !volumes::removes(volume, false)) {
                return Err(text::refused(&Refusal::new(volume_words::IN_USE)));
            }
        }
        let (organisation, project) = removal.place;
        let things = self.things().downgrade();
        let reload = move |cx: &mut App| {
            if matches!(removal.thing, Thing::Database(_)) {
                live::reload_databases(organisation, project, cx);
            } else {
                let _ = things.update(cx, |things, cx| things.reload(cx));
            }
        };
        let revision = removal.revision;
        let version = revision.number;
        match removal.thing {
            Thing::Service(id) => api::delete(
                api::Kind::Service,
                (organisation, project, id),
                revision,
                reload,
                cx,
            ),
            Thing::Route(id) => api::delete(
                api::Kind::Route,
                (organisation, project, id),
                revision,
                reload,
                cx,
            ),
            Thing::Vm(id) => api::delete(
                api::Kind::Vm,
                (organisation, project, id),
                revision,
                reload,
                cx,
            ),
            Thing::Database(id) => {
                api::delete_database((organisation, project, id), version, reload, cx)
            }
            Thing::Volume(id) => {
                api::delete_volume((organisation, project, id), version, reload, cx)
            }
            Thing::Secret(id) => {
                api::delete_secret((organisation, project, id), version, reload, cx)
            }
        }
    }

    pub(super) fn settle_removals(&mut self, cx: &mut Context<Self>) -> bool {
        let mutations = Mutations::global(cx);
        let mut changed = false;
        let mut uncertain = false;
        let mut failed = Vec::new();
        let mut refused = Vec::new();
        let active = self.during_deploy();
        for draft in self.waiting.removals.values_mut() {
            let State::Sent(id) = draft.state else {
                continue;
            };
            draft.state = match mutations.read(cx).state(id) {
                Some(MutationState::Sending) => continue,
                Some(MutationState::Failed(error)) if errors::answer_was_lost(error) => {
                    uncertain = true;
                    State::Failed(text::ANSWER_LOST.into())
                }
                Some(MutationState::Failed(error)) => {
                    refused.push(draft.removal.thing);
                    let describe = match draft.removal.thing {
                        Thing::Service(_) => errors::describe_service_removal,
                        Thing::Database(_) => errors::describe_database_deletion,
                        Thing::Volume(_) => errors::describe_volume_removal,
                        Thing::Secret(_) => errors::describe_secret_change,
                        _ => errors::describe,
                    };
                    State::Failed(describe(error).what.to_string())
                }
                _ if active => State::Reading,
                _ => State::Removing,
            };
            if matches!(draft.state, State::Failed(_)) {
                failed.push(draft.removal.thing);
            }
            let result = mutations.read(cx).state(id).cloned();
            super::progress::arrived(id, result.as_ref(), cx);
            mutations.update(cx, |mutations, _| mutations.forget(id));
            changed = true;
        }
        for thing in refused {
            self.removal_was_refused(thing);
        }
        for thing in failed {
            self.removal_failed(thing, cx);
        }
        if changed {
            self.draw(cx);
        }
        uncertain
    }
}
