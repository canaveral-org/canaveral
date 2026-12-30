//! Deletions confirmed in the canvas and held until Deploy.

use canaveral_sdk::types::Id;
use gpui_kit::{App, Context, Window};

use super::{map::Thing, screen::ProjectCanvas, text};
use crate::{
    api::{self, live, MutationId, MutationState, Mutations},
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

#[derive(Clone, Copy, Debug)]
pub(crate) struct Removal {
    pub place: (Id, Id),
    pub thing: Thing,
    pub version: u64,
}

impl Removal {
    pub fn read(line: &str, place: (Id, Id)) -> Option<Self> {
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
            version: version.parse().ok()?,
        })
    }

    pub fn written(self) -> String {
        let (kind, id) = match self.thing {
            Thing::Service(id) => ("service", id),
            Thing::Route(id) => ("address", id),
            Thing::Database(id) => ("database", id),
            Thing::Volume(id) => ("volume", id),
            Thing::Secret(id) => ("secret", id),
            Thing::Vm(id) => ("machine", id),
        };
        format!("remove {kind} {id} {}\n", self.version)
    }
}

pub(super) enum State {
    Draft,
    Sent(MutationId),
    Reading,
    Failed(String),
    Conflict,
}

pub(super) struct Draft {
    pub removal: Removal,
    pub state: State,
}

impl Draft {
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Sent(_) | State::Reading)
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

    pub(crate) fn open_removal(&self, thing: Thing, window: &mut Window, cx: &mut Context<Self>) {
        let map = self.map(cx);
        let Some(block) = map.blocks.get(&thing) else {
            return;
        };
        let Some(version) = self.removal_version(thing).filter(|_| self.can_change(cx)) else {
            return;
        };
        if !self.can_stage_removal(thing, cx) {
            return;
        }
        let removal = Removal {
            place: self.project_place(),
            thing,
            version,
        };
        let mut note = Vec::new();
        let mut intro = text::REMOVAL_WAITS;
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
            note = volume_words::removing(&block.label, volume);
        }
        let lost = match thing {
            Thing::Secret(_) => secret_words::DELETE_INTRO,
            _ => text::removal_effect(thing),
        };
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
                if change_dialog::collect_canvas_removal(removal, cx) {
                    return Err(errors::NOTHING_CHANGED);
                }
                Err(errors::REOPEN_CHANGED)
            }),
        )
        .losing_data(
            kit::Removal {
                name: block.label.clone(),
                lost: lost.into(),
                kept: None,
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
        if self.removal_version(removal.thing) != Some(removal.version)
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
            .is_some_and(Draft::busy)
        {
            return Err(errors::REOPEN_CHANGED);
        }
        self.removal_taken_back(removal.thing, cx);
        self.waiting.removals.insert(
            removal.thing,
            Draft {
                removal,
                state: State::Draft,
            },
        );
        self.draw(cx);
        self.reveal_thing(removal.thing, cx);
        Ok(())
    }

    pub(super) fn take_back_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        if self
            .waiting
            .removals
            .get(&thing)
            .is_some_and(|draft| !draft.busy())
        {
            self.waiting.removals.remove(&thing);
            self.removal_taken_back(thing, cx);
            self.draw(cx);
        }
    }

    pub(super) fn keep_my_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        let Some(version) = self.removal_version(thing) else {
            return;
        };
        if let Some(draft) = self
            .waiting
            .removals
            .get_mut(&thing)
            .filter(|draft| matches!(draft.state, State::Conflict))
        {
            draft.removal.version = version;
            draft.state = State::Draft;
            self.draw(cx);
        }
    }

    pub(super) fn follow_removals(&mut self, cx: &mut Context<Self>) {
        if !self.can_change(cx) || self.waiting.removals.is_empty() {
            return;
        }
        let now: Vec<_> = self
            .waiting
            .removals
            .keys()
            .map(|&thing| (thing, self.removal_version(thing)))
            .collect();
        for (thing, version) in now {
            if let Thing::Database(id) = thing {
                let disconnecting = self
                    .waiting
                    .bindings
                    .drafts
                    .get(&id)
                    .is_some_and(|draft| draft.binding.removes() && draft.busy());
                if disconnecting || !self.databases_current(cx) {
                    continue;
                }
            }
            let draft = self.waiting.removals.get_mut(&thing).unwrap();
            if version.is_none() && !matches!(draft.state, State::Sent(_)) {
                self.waiting.removals.remove(&thing);
            } else if version != Some(draft.removal.version) && !draft.busy() {
                draft.state = State::Conflict;
            }
        }
    }

    pub(super) fn deploy_removal(&mut self, thing: Thing, cx: &mut Context<Self>) {
        let removal = self.waiting.removals[&thing].removal;
        let sent = self.send_removal(removal, cx);
        if let Err(why) = &sent {
            self.removal_failed(thing, &why.what, cx);
        }
        let draft = self.waiting.removals.get_mut(&thing).unwrap();
        draft.state = sent.map_or_else(|why| State::Failed(why.what.to_string()), State::Sent);
    }

    fn send_removal(
        &self,
        removal: Removal,
        cx: &mut Context<Self>,
    ) -> Result<MutationId, Wording> {
        if self.removal_version(removal.thing) != Some(removal.version) {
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
        let version = removal.version;
        match removal.thing {
            Thing::Service(id) => api::delete(
                api::Kind::Service,
                (organisation, project, id),
                version,
                reload,
                cx,
            ),
            Thing::Route(id) => api::delete(
                api::Kind::Route,
                (organisation, project, id),
                version,
                reload,
                cx,
            ),
            Thing::Vm(id) => api::delete(
                api::Kind::Vm,
                (organisation, project, id),
                version,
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
                    let describe = match draft.removal.thing {
                        Thing::Service(_) => errors::describe_service_removal,
                        Thing::Database(_) => errors::describe_database_deletion,
                        Thing::Volume(_) => errors::describe_volume_removal,
                        Thing::Secret(_) => errors::describe_secret_change,
                        _ => errors::describe,
                    };
                    State::Failed(describe(error).what.to_string())
                }
                _ => State::Reading,
            };
            if let State::Failed(why) = &draft.state {
                failed.push((draft.removal.thing, why.clone()));
            }
            mutations.update(cx, |mutations, _| mutations.forget(id));
            changed = true;
        }
        for (thing, why) in failed {
            self.removal_failed(thing, &why, cx);
        }
        if changed {
            self.draw(cx);
        }
        uncertain
    }
}
