//! Database bindings that wait beside the service and volume changes.

use std::collections::BTreeMap;

use canaveral_sdk::types::{DatabaseResource, Id};
use gpui_kit::{App, Context};

use super::{
    map::{Line, Thing},
    screen::ProjectCanvas,
    text,
};
use crate::{
    api::{self, live, MutationId, MutationState, Mutations},
    canvas::{ConnectionId, Refusal},
    model::errors,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Binding {
    pub database: Id,
    pub before: Option<Id>,
    pub service: Option<Id>,
}

impl Binding {
    pub fn line(self) -> Option<Line> {
        let service = self.service.or(self.before)?;
        Some(Line {
            from: Thing::Service(service),
            to: Thing::Database(self.database),
        })
    }

    pub fn removes(self) -> bool {
        self.service.is_none()
    }
}

#[derive(Clone, Debug)]
pub(super) enum State {
    Waiting,
    Sent(MutationId),
    Reading,
    Failed(String),
    Conflict(Option<Id>),
}

#[derive(Clone, Debug)]
pub(super) struct Draft {
    pub binding: Binding,
    pub state: State,
}

impl Draft {
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Sent(_) | State::Reading)
    }
}

#[derive(Default)]
pub(super) struct Bindings {
    pub drafts: BTreeMap<Id, Draft>,
    /// Also sends bindings whose new service arrives after Deploy was pressed.
    pub applying: bool,
}

impl Bindings {
    pub fn add(&mut self, binding: Binding) {
        if binding.before == binding.service {
            return;
        }
        self.drafts.insert(
            binding.database,
            Draft {
                binding,
                state: State::Waiting,
            },
        );
    }

    pub fn read(&mut self, saved: &str) {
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

    pub fn write(&self, out: &mut String) {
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
        let before = self
            .database_for_binding(database)
            .map(|known| known.service_id);
        if self.can_change(cx)
            && self.databases_current(cx)
            && !self.waiting.bindings.drafts.contains_key(&database)
        {
            if let Some(before) = before {
                self.waiting.bindings.add(Binding {
                    database,
                    before,
                    service: Some(service),
                });
                self.draw(cx);
                self.reveal_thing(Thing::Database(database), cx);
                return true;
            }
        }
        self.on_blocks(cx, |blocks, canvas| {
            blocks.withdraw_binding(line, false, canvas)
        });
        true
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
            if self.waiting.bindings.drafts.contains_key(&database) {
                continue;
            }
            self.waiting.bindings.add(Binding {
                database,
                before: Some(service),
                service: None,
            });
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
            self.waiting.bindings.drafts.remove(&database);
        }
    }

    pub(super) fn take_back_binding(&mut self, database: Id, cx: &mut Context<Self>) {
        let Some(draft) = self
            .waiting
            .bindings
            .drafts
            .get(&database)
            .filter(|draft| !draft.busy())
        else {
            return;
        };
        let binding = draft.binding;
        self.waiting.bindings.drafts.remove(&database);
        if let Some(line) = binding.line() {
            self.on_blocks(cx, |blocks, canvas| {
                blocks.withdraw_binding(line, binding.removes(), canvas)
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
            .map(|database| (database.id, database.service_id))
            .collect();
        let mut finished = Vec::new();
        for (&database, draft) in &mut self.waiting.bindings.drafts {
            let Some(&service) = known.get(&database) else {
                if !draft.busy() {
                    draft.state = State::Failed(text::NOTHING_TO_CHANGE.into());
                }
                continue;
            };
            if service == draft.binding.service {
                if !matches!(draft.state, State::Sent(_)) {
                    finished.push(database);
                }
            } else if service != draft.binding.before && !draft.busy() {
                draft.state = State::Conflict(service);
            }
        }
        for database in finished {
            self.waiting.bindings.drafts.remove(&database);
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
        if self.waiting.bindings.applying {
            self.send_bindings(cx);
        }
    }

    pub(super) fn deploy_bindings(&mut self, cx: &mut Context<Self>) {
        for draft in self.waiting.bindings.drafts.values_mut() {
            if matches!(draft.state, State::Failed(_)) {
                draft.state = State::Waiting;
            }
        }
        self.waiting.bindings.applying = true;
        self.follow_bindings(cx);
    }

    fn send_bindings(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<_> = self
            .waiting
            .bindings
            .drafts
            .values()
            .filter(|draft| matches!(draft.state, State::Waiting))
            .map(|draft| draft.binding)
            .collect();
        self.waiting.bindings.applying = false;
        for binding in ready {
            if binding.service.is_some_and(|service| {
                self.adding.has(service) && self.service_of(service).is_none()
            }) {
                self.waiting.bindings.applying = true;
                continue;
            }
            let next = match self.send_binding(binding, cx) {
                Ok(id) => State::Sent(id),
                Err(why) => {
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

    fn send_binding(&self, binding: Binding, cx: &mut Context<Self>) -> Result<MutationId, String> {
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
        .map_err(|why| why.what.to_string())
    }

    pub(super) fn settle_bindings(&mut self, cx: &mut Context<Self>) {
        let mutations = Mutations::global(cx);
        let mut settled = Vec::new();
        for draft in self.waiting.bindings.drafts.values_mut() {
            let State::Sent(id) = draft.state else {
                continue;
            };
            let outcome = match mutations.read(cx).state(id) {
                Some(MutationState::Sending) => continue,
                Some(MutationState::Failed(error)) => Err(errors::describe(error).what.to_string()),
                _ => Ok(()),
            };
            mutations.update(cx, |mutations, _| mutations.forget(id));
            draft.state = match &outcome {
                Ok(()) => State::Reading,
                Err(why) => State::Failed(why.clone()),
            };
            settled.push((draft.binding, outcome));
        }
        if settled.is_empty() {
            return;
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
    }
}
