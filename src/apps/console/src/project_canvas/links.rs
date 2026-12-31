//! Database bindings that wait beside the service and volume changes.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{DatabaseResource, Id};
use gpui_kit::{App, Context};

use super::{
    applying::Send,
    map::{Line, Thing},
    progress::{Confirmation, Observation},
    screen::ProjectCanvas,
    text,
};
use crate::{
    api::{self, MutationId, MutationState, Mutations, live},
    canvas::{ConnectionId, Refusal},
    model::errors::{self, Wording},
};

#[derive(Clone, Copy)]
pub(crate) struct BindingEdit {
    pub place: (Id, Id, Id),
    pub version: u64,
    pub service: Option<Id>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Binding {
    pub database: Id,
    pub before: Option<Id>,
    pub service: Option<Id>,
}

impl Binding {
    pub(super) fn line(self) -> Option<Line> {
        let service = self.service.or(self.before)?;
        Some(Line {
            from: Thing::Service(service),
            to: Thing::Database(self.database),
        })
    }

    pub(super) fn removes(self) -> bool {
        self.service.is_none()
    }
}

#[derive(Clone, Debug)]
pub(super) enum State {
    Waiting,
    Sent(MutationId, u64),
    Reading(Confirmation),
    Failed(String),
    Conflict(Option<Id>),
}

#[derive(Clone, Debug)]
pub(super) struct Draft {
    pub binding: Binding,
    pub state: State,
}

impl Draft {
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Sent(..))
            || matches!(self.state, State::Reading(read) if !read.expired)
    }
}

#[derive(Default)]
pub(super) struct Bindings {
    pub drafts: BTreeMap<Id, Draft>,
    /// Also sends bindings whose new service arrives after Deploy was pressed.
    applying: BTreeSet<Id>,
}

impl Bindings {
    pub(super) fn armed(&self, id: Id) -> bool {
        self.applying.contains(&id)
    }

    pub(super) fn disarm(&mut self) {
        self.applying.clear();
    }

    pub(super) fn add(&mut self, binding: Binding) {
        if binding.before == binding.service {
            return;
        }
        self.applying.remove(&binding.database);
        self.drafts.insert(
            binding.database,
            Draft {
                binding,
                state: State::Waiting,
            },
        );
    }

    pub(super) fn remove(&mut self, database: Id) {
        self.applying.remove(&database);
        self.drafts.remove(&database);
    }

    pub(super) fn read(&mut self, saved: &str) {
        let endpoint = |word: &str| {
            if word == "-" {
                Some(None)
            } else {
                word.parse().ok().map(Some)
            }
        };
        for line in saved.lines() {
            let words: Vec<_> = line.split_ascii_whitespace().collect();
            let ["database", database, before, service] = words.as_slice() else {
                continue;
            };
            let (Ok(database), Some(before), Some(service)) =
                (database.parse(), endpoint(before), endpoint(service))
            else {
                continue;
            };
            self.add(Binding {
                database,
                before,
                service,
            });
        }
    }

    pub(super) fn write(&self, out: &mut String) {
        use std::fmt::Write as _;
        let endpoint = |id: Option<Id>| id.map_or_else(|| "-".into(), |id| id.to_string());
        for draft in self.drafts.values() {
            let Binding {
                database,
                before,
                service,
            } = draft.binding;
            writeln!(
                out,
                "database {database} {} {}",
                endpoint(before),
                endpoint(service)
            )
            .expect("formatting into a string");
        }
    }
}

impl ProjectCanvas {
    fn database_for_binding(&self, id: Id) -> Option<&DatabaseResource> {
        self.databases()?.iter().find(|database| database.id == id)
    }

    /// Returns true for a database line, so the volume form is not opened.
    pub(super) fn stage_database_line(&mut self, id: ConnectionId, cx: &mut Context<Self>) -> bool {
        let line = self.on_blocks(cx, |blocks, canvas| blocks.binding_line(id, canvas));
        let Some(Some(
            line @ Line {
                from: Thing::Service(service),
                to: Thing::Database(database),
            },
        )) = line
        else {
            return false;
        };
        let version = self
            .database_for_binding(database)
            .map(|known| known.version);
        let (organisation, project) = self.project_place();
        if version.is_some_and(|version| {
            self.stage_binding_edit(
                BindingEdit {
                    place: (organisation, project, database),
                    version,
                    service: Some(service),
                },
                cx,
            )
            .is_ok()
        }) {
            return true;
        }
        self.on_blocks(cx, |blocks, canvas| {
            blocks.withdraw_binding(line, false, canvas);
        });
        true
    }

    pub(crate) fn stage_binding_edit(
        &mut self,
        edit: BindingEdit,
        cx: &mut Context<Self>,
    ) -> Result<(), Wording> {
        let (organisation, project, database) = edit.place;
        if self.project_place() != (organisation, project)
            || !self.can_change(cx)
            || !self.databases_current(cx)
        {
            return Err(errors::REOPEN_CHANGED);
        }
        let known = self
            .database_for_binding(database)
            .filter(|known| known.version == edit.version)
            .ok_or(errors::REOPEN_CHANGED)?;
        if edit
            .service
            .is_some_and(|service| self.service_of(service).is_none() && !self.adding.has(service))
        {
            return Err(errors::REOPEN_CHANGED);
        }
        self.update_binding(
            Binding {
                database,
                before: known.service_id,
                service: edit.service,
            },
            cx,
        )?;
        self.draw(cx);
        self.reveal_thing(Thing::Database(database), cx);
        Ok(())
    }

    fn update_binding(&mut self, binding: Binding, cx: &mut Context<Self>) -> Result<(), Wording> {
        let database = binding.database;
        let earlier = self.waiting.bindings.drafts.get(&database);
        if earlier.is_some_and(Draft::busy) {
            return Err(errors::REOPEN_CHANGED);
        }
        if earlier.is_some_and(|earlier| earlier.binding == binding) {
            return Ok(());
        }
        if let Some(line) = binding.line().filter(|_| binding.before != binding.service) {
            self.on_blocks(cx, |blocks, canvas| {
                blocks.stage_binding(line, binding.removes(), canvas)
            })
            .ok_or(errors::REOPEN_CHANGED)?
            .map_err(|why| text::refused(&why))?;
        }
        if let Some(previous) = earlier.map(|earlier| earlier.binding) {
            if let Some(line) = previous.line() {
                self.on_blocks(cx, |blocks, canvas| {
                    blocks.withdraw_binding(line, previous.removes(), canvas);
                });
            }
            self.waiting.bindings.remove(database);
        }
        self.waiting.bindings.add(binding);
        Ok(())
    }

    pub(super) fn database_lines_changed(&mut self, cx: &mut Context<Self>) {
        let Some(removed) = self.on_blocks(cx, |blocks, canvas| blocks.removed_bindings(canvas))
        else {
            return;
        };
        for line in removed {
            let Line {
                from: Thing::Service(service),
                to: Thing::Database(database),
            } = line
            else {
                continue;
            };
            let _ = self.update_binding(
                Binding {
                    database,
                    before: Some(service),
                    service: None,
                },
                cx,
            );
        }
        let gone: Vec<_> = self
            .waiting
            .bindings
            .drafts
            .values()
            .filter(|draft| !draft.busy())
            .filter_map(|draft| {
                let binding = draft.binding;
                let line = binding.line()?;
                let remains = self.on_blocks(cx, |blocks, canvas| {
                    blocks.has_binding(line, binding.removes(), canvas)
                })?;
                (!remains).then_some(binding.database)
            })
            .collect();
        for database in gone {
            self.waiting.bindings.remove(database);
        }
    }

    pub(super) fn take_back_binding(&mut self, database: Id, cx: &mut Context<Self>) {
        let Some(draft) = self
            .waiting
            .bindings
            .drafts
            .get(&database)
            .filter(|draft| !matches!(draft.state, State::Sent(..)))
        else {
            return;
        };
        let binding = draft.binding;
        self.waiting.bindings.remove(database);
        self.release_taken_back(Thing::Database(database), cx);
        if let Some(line) = binding.line() {
            self.on_blocks(cx, |blocks, canvas| {
                blocks.withdraw_binding(line, binding.removes(), canvas);
            });
        }
        self.draw(cx);
    }

    pub(super) fn keep_my_binding(&mut self, database: Id, cx: &mut Context<Self>) {
        let Some(draft) = self.waiting.bindings.drafts.get_mut(&database) else {
            return;
        };
        let State::Conflict(other) = draft.state else {
            return;
        };
        draft.binding.before = other;
        draft.state = State::Waiting;
        self.draw(cx);
    }

    pub(super) fn follow_bindings(&mut self, cx: &mut Context<Self>) {
        if self.waiting.bindings.drafts.is_empty() || !self.databases_current(cx) {
            return;
        }
        let known: BTreeMap<_, _> = self
            .databases()
            .unwrap_or_default()
            .iter()
            .map(|database| (database.id, (database.service_id, database.version)))
            .collect();
        let mut finished = Vec::new();
        let mut conflicts = Vec::new();
        for (&database, draft) in &mut self.waiting.bindings.drafts {
            if matches!(draft.state, State::Sent(..)) {
                continue;
            }
            let Some(&(service, version)) = known.get(&database) else {
                draft.state = State::Failed(text::NOTHING_TO_CHANGE.into());
                self.waiting.bindings.applying.remove(&database);
                continue;
            };
            let wanted = service == draft.binding.service;
            if let State::Reading(read) = draft.state {
                match read.receipt.observe(Some(version), wanted) {
                    Observation::Wait => continue,
                    Observation::Seen => finished.push(database),
                    Observation::Conflict => {
                        draft.state = State::Conflict(service);
                        conflicts.push(database);
                    }
                    Observation::Dropped => unreachable!("the database is known"),
                }
            } else if wanted {
                finished.push(database);
            } else if service != draft.binding.before {
                draft.state = State::Conflict(service);
                self.waiting.bindings.applying.remove(&database);
            }
        }
        for database in finished {
            self.waiting.bindings.remove(database);
        }
        for database in conflicts {
            self.release_failed(Thing::Database(database), cx);
        }
        let lines: Vec<_> = self
            .waiting
            .bindings
            .drafts
            .values()
            .filter(|draft| !draft.busy())
            .filter_map(|draft| Some((draft.binding.line()?, draft.binding.removes())))
            .collect();
        self.on_blocks(cx, |blocks, canvas| {
            for (line, removes) in lines {
                let _ = blocks.stage_binding(line, removes, canvas);
            }
        });
    }

    pub(super) fn deploy_bindings(&mut self) {
        let active: Vec<_> = self
            .waiting
            .bindings
            .drafts
            .values()
            .map(|draft| draft.binding)
            .filter(|binding| {
                binding.removes()
                    || (!self.removing(Thing::Database(binding.database))
                        && binding
                            .service
                            .is_none_or(|service| !self.removing(Thing::Service(service))))
            })
            .map(|binding| binding.database)
            .collect();
        let bindings = &mut self.waiting.bindings;
        for database in active {
            let draft = bindings.drafts.get_mut(&database).unwrap();
            if matches!(draft.state, State::Failed(_))
                || matches!(draft.state, State::Reading(read) if read.expired)
            {
                draft.state = State::Waiting;
            }
            if matches!(draft.state, State::Waiting) {
                bindings.applying.insert(database);
            }
        }
    }

    pub(super) fn continue_bindings(&mut self, cx: &mut Context<Self>) {
        if !self.databases_current(cx) {
            return;
        }
        let ready: Vec<_> = self
            .waiting
            .bindings
            .drafts
            .values()
            .filter(|draft| {
                matches!(draft.state, State::Waiting)
                    && self
                        .waiting
                        .bindings
                        .applying
                        .contains(&draft.binding.database)
            })
            .map(|draft| draft.binding)
            .collect();
        for binding in ready {
            if binding.service.is_some_and(|service| {
                self.adding.has(service) && self.service_of(service).is_none()
            }) {
                continue;
            }
            self.waiting.bindings.applying.remove(&binding.database);
            if !self.start_request(Send::Binding(binding.database), cx) {
                continue;
            }
            let next = match self.send_binding(binding, cx) {
                Ok((id, previous)) => {
                    self.track_receipt(id, Thing::Database(binding.database), previous, false, cx);
                    State::Sent(id, previous)
                }
                Err(why) => {
                    self.release_failed(Thing::Database(binding.database), cx);
                    if let Some(line) = binding.line() {
                        self.on_blocks(cx, |blocks, canvas| {
                            blocks.withdraw_binding(line, binding.removes(), canvas);
                            let _ = blocks.stage_binding(line, binding.removes(), canvas);
                        });
                    }
                    State::Failed(why)
                }
            };
            self.waiting
                .bindings
                .drafts
                .get_mut(&binding.database)
                .unwrap()
                .state = next;
        }
    }

    fn send_binding(
        &self,
        binding: Binding,
        cx: &mut Context<Self>,
    ) -> Result<(MutationId, u64), String> {
        if !self.can_change(cx) || !self.databases_current(cx) {
            return Err(text::STALE.into());
        }
        let live_database = self
            .database_for_binding(binding.database)
            .ok_or(text::NOTHING_TO_CHANGE)?;
        let line = binding.line().ok_or(text::NOTHING_TO_CHANGE)?;
        self.on_blocks(cx, |blocks, canvas| {
            blocks.send_binding(line, binding.removes(), canvas)
        })
        .ok_or(text::NOTHING_TO_CHANGE)?
        .map_err(|why: Refusal| why.reason)?;
        let (organisation, project) = self.project_place();
        let things = self.things().downgrade();
        let reload = move |cx: &mut App| {
            live::reload_databases(organisation, project, cx);
            let _ = things.update(cx, |things, cx| things.reload(cx));
        };
        api::bind_database(
            (organisation, project, binding.database),
            live_database.version,
            binding.service,
            reload,
            cx,
        )
        .map(|id| (id, live_database.version))
        .map_err(|why| why.what.to_string())
    }

    pub(super) fn settle_bindings(&mut self, cx: &mut Context<Self>) -> bool {
        let mutations = Mutations::global(cx);
        let mut settled = Vec::new();
        let mut uncertain = false;
        let active = self.during_deploy();
        for draft in self.waiting.bindings.drafts.values_mut() {
            let State::Sent(id, previous) = draft.state else {
                continue;
            };
            let outcome = match mutations.read(cx).state(id) {
                Some(MutationState::Sending) => continue,
                Some(MutationState::Failed(error)) if errors::answer_was_lost(error) => {
                    uncertain = true;
                    Err(text::ANSWER_LOST.into())
                }
                Some(MutationState::Failed(error)) => Err(errors::describe(error).what.to_string()),
                Some(MutationState::Done(answer)) => Ok(answer["version"].as_u64()),
                _ => Ok(None),
            };
            let result = mutations.read(cx).state(id).cloned();
            super::progress::arrived(id, result.as_ref(), cx);
            mutations.update(cx, |mutations, _| mutations.forget(id));
            draft.state = match &outcome {
                Ok(written) => {
                    let version = written.unwrap_or_else(|| previous.saturating_add(1));
                    self.waiting
                        .own_versions
                        .insert(Thing::Database(draft.binding.database), (previous, version));
                    State::Reading(Confirmation::new(version, active))
                }
                Err(why) => State::Failed(why.clone()),
            };
            settled.push((draft.binding, outcome));
        }
        if settled.is_empty() {
            return false;
        }
        for (binding, answer) in &settled {
            if answer.is_err() {
                self.release_failed(Thing::Database(binding.database), cx);
            }
        }
        self.on_blocks(cx, |blocks, canvas| {
            for (binding, answer) in settled {
                if answer.is_err() {
                    if let Some(line) = binding.line() {
                        blocks.withdraw_binding(line, binding.removes(), canvas);
                    }
                }
            }
        });
        self.draw(cx);
        uncertain
    }
}
