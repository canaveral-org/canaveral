//! The changes that wait on a canvas: they are drawn there, listed in words
//! before anything happens, and sent as one edit for each service.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use canaveral_sdk::{
    types::{Id, ServiceResource},
    Error, ErrorCode,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use super::{
    addresses::{self, AddressLink, Draft as AddressDraft, State as AddressState},
    attach,
    changes::{self, Change, Changes, Ends, Folder},
    details,
    links::{Bindings, State as BindingState},
    map::{Map, Thing},
    provider::{self, ProjectBlocks},
    removals::{Draft as RemovalDraft, Removal, State as RemovalState},
    screen::ProjectCanvas,
    service_edits::{EditDraft, EditState, ServiceEdit},
    text as words,
};
use crate::{
    api::{self, MutationId, MutationState, Mutations, Session},
    canvas::{Canvas, ConnectionId, Refusal},
    kit,
    model::{
        errors::{self, Wording},
        text::volume_use::FOLLOWS,
        volume_use::{self, Around, Home, Offer},
    },
};

/// What waits to be applied, and what is on its way.
#[derive(Default)]
pub struct Waiting {
    changes: Changes,
    pub(super) bindings: Bindings,
    pub(super) addresses: BTreeMap<Id, AddressDraft>,
    service_edits: BTreeMap<u64, EditDraft>,
    next_edit: u64,
    pub(super) removals: BTreeMap<Thing, RemovalDraft>,
    pub(super) deploy_removals: BTreeSet<Thing>,
    /// The edit of each service that was sent.
    sent: BTreeMap<Id, MutationId>,
    /// The version that an edit gave a service, until the project was read
    /// again and has it.
    landed: BTreeMap<Id, u64>,
    /// Why changes were dropped that are not possible any more.
    dropped: Vec<String>,
    /// What is kept of the changes on this computer, once that was read.
    kept: Option<Option<String>>,
}

#[derive(Clone, Copy, Debug)]
enum ReviewDraft {
    New(Id),
    Volume(Ends),
    Database(Id),
    Address(Id),
    Settings(u64),
    Removal(Thing),
}

struct ReviewLine {
    what: String,
    draft: Option<ReviewDraft>,
    conflict: Option<String>,
    reason: Option<String>,
}

impl ReviewLine {
    fn draft(what: String, draft: ReviewDraft) -> Self {
        Self {
            what,
            draft: Some(draft),
            conflict: None,
            reason: None,
        }
    }
}

#[derive(Default)]
struct ReviewChanges {
    notes: Vec<String>,
    rows: Vec<ReviewLine>,
}

struct ReviewGroup {
    thing: Thing,
    name: String,
    changes: ReviewChanges,
}

impl Waiting {
    /// Whether a line to this volume waits, or is on its way.
    pub(super) fn attaches(&self, volume: Id) -> bool {
        self.changes.attaches(volume)
    }
}

impl ProjectCanvas {
    /// Changes what is on the canvas, once it is drawn.
    pub(super) fn on_blocks<R>(
        &self,
        cx: &mut App,
        change: impl FnOnce(&ProjectBlocks, &mut Canvas) -> R,
    ) -> Option<R> {
        let (blocks, view) = self.blocks()?;
        Some(view.update(cx, |view, cx| {
            view.update(cx, |canvas| change(blocks, canvas))
        }))
    }

    pub(super) fn service_of(&self, service: Id) -> Option<&ServiceResource> {
        let services = &self.known_things()?.services;
        services.iter().find(|known| known.id == service)
    }

    pub(crate) fn stage_service_edit(
        &mut self,
        edit: ServiceEdit,
        cx: &mut Context<Self>,
    ) -> Result<(), Wording> {
        let (organisation, project, service) = edit.place;
        if self.project_place() != (organisation, project) || !self.can_change(cx) {
            return Err(errors::SERVICE_CHANGE_FOR_ADMINS);
        }
        let map = self.map(cx);
        if let Some(manager) = map.managed.get(&Thing::Service(service)) {
            return Err(words::refused(&Refusal::new(words::changed_there(manager))));
        }
        if edit.is_empty() {
            return Err(errors::SERVICE_NOT_CHANGED);
        }
        self.add_service_edit(edit);
        self.draw(cx);
        self.reveal_thing(Thing::Service(service), cx);
        Ok(())
    }

    fn add_service_edit(&mut self, edit: ServiceEdit) {
        self.waiting.service_edits.retain(|_, earlier| {
            if earlier.edit.place == edit.place && !earlier.busy() {
                edit.supersede(&mut earlier.edit);
            }
            !earlier.edit.is_empty()
        });
        let id = self.waiting.next_edit;
        self.waiting.next_edit += 1;
        self.waiting.service_edits.insert(
            id,
            EditDraft {
                edit,
                state: EditState::Draft,
            },
        );
    }

    pub(super) fn reconcile_service_links(
        &mut self,
        changed: Vec<ServiceEdit>,
        cx: &mut Context<Self>,
    ) {
        let gone = self.blocks().map(|(blocks, view)| {
            let canvas = view.read(cx).canvas();
            self.waiting
                .service_edits
                .iter()
                .filter_map(|(&id, draft)| {
                    let link = draft.edit.link.as_ref()?;
                    if !matches!(draft.state, EditState::Draft) {
                        return None;
                    }
                    (!blocks.has_binding(link.line(draft.edit.place.2), link.removes, canvas))
                        .then_some(id)
                })
                .collect::<Vec<_>>()
        });
        for id in gone.into_iter().flatten() {
            self.waiting.service_edits.remove(&id);
        }
        for edit in changed {
            let present = self.waiting.service_edits.values().any(|draft| {
                draft.edit.place == edit.place
                    && draft
                        .edit
                        .link
                        .as_ref()
                        .zip(edit.link.as_ref())
                        .is_some_and(|(current, next)| {
                            current.removes == next.removes && current.same_setting(next)
                        })
            });
            if !present {
                self.add_service_edit(edit);
            }
        }
    }

    fn draw_service_links(&self, map: &Map, cx: &mut Context<Self>) {
        let Some((blocks, view)) = self.blocks() else {
            return;
        };
        let current = view.read(cx).canvas();
        let links: Vec<_> = self
            .waiting
            .service_edits
            .values()
            .filter_map(|draft| {
                let link = draft.edit.link.as_ref()?;
                let line = link.line(draft.edit.place.2);
                (link.removes == map.lines.contains(&line)
                    && !blocks.has_binding(line, link.removes, current))
                .then_some((line, link.removes))
            })
            .collect();
        if links.is_empty() {
            return;
        }
        self.on_blocks(cx, |blocks, canvas| {
            for (line, removes) in links {
                let _ = blocks.stage_binding(line, removes, canvas);
            }
        });
    }

    fn take_back_settings(&mut self, id: u64, cx: &mut Context<Self>) {
        if self
            .waiting
            .service_edits
            .get(&id)
            .is_none_or(EditDraft::busy)
        {
            return;
        }
        let draft = self
            .waiting
            .service_edits
            .remove(&id)
            .expect("a waiting edit");
        if let Some(link) = draft.edit.link {
            let line = link.line(draft.edit.place.2);
            let also_waiting = self.waiting.service_edits.values().any(|other| {
                other.edit.link.as_ref().is_some_and(|other_link| {
                    other_link.removes == link.removes
                        && other_link.line(other.edit.place.2) == line
                })
            });
            if !also_waiting {
                self.on_blocks(cx, |blocks, canvas| {
                    blocks.withdraw_binding(line, link.removes, canvas)
                });
            }
        }
        self.draw(cx);
    }

    fn follow_service_edits(&mut self) {
        let Some(things) = self.known_things() else {
            return;
        };
        let changes: Vec<_> = self
            .waiting
            .service_edits
            .iter()
            .filter_map(|(&id, draft)| {
                if matches!(draft.state, EditState::Sent) {
                    return None;
                }
                let Some(spec) = things.specs.get(&draft.edit.place.2) else {
                    return Some((id, Some(EditState::Failed(words::NOTHING_TO_CHANGE.into()))));
                };
                if draft.edit.same(spec) {
                    Some((id, None))
                } else if draft.edit.conflicts(spec) {
                    Some((id, Some(EditState::Conflict)))
                } else {
                    None
                }
            })
            .collect();
        for (id, state) in changes {
            if let Some(state) = state {
                self.waiting.service_edits.get_mut(&id).unwrap().state = state;
            } else {
                self.waiting.service_edits.remove(&id);
            }
        }
    }

    /// Someone drew a line, which is a change once its folder is known.
    pub(super) fn drafted(
        &mut self,
        line: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stage_database_line(line, cx)
            || self.choose_address_port(line, window, cx)
            || self.choose_service_setting(line, window, cx)
        {
            return;
        }
        let ends = self.on_blocks(cx, |blocks, canvas| blocks.drafted(line, canvas));
        let Some(ends) = ends.flatten() else {
            return;
        };
        if !self.can_change(cx) || !self.databases_current(cx) {
            self.withdraw(ends, cx);
            return;
        }
        if let Some(why) = self.misplaced(ends.0, Some(ends.1)) {
            let why = words::no_line(&self.service_name(ends.0), &why);
            if !self.waiting.dropped.contains(&why) {
                self.waiting.dropped.push(why);
            }
            self.withdraw(ends, cx);
            return;
        }
        let Some(service) = self.service_of(ends.0) else {
            self.withdraw(ends, cx);
            return;
        };
        let canvas = cx.weak_entity();
        let done = move |folder, cx: &mut App| {
            let _ = canvas.update(cx, |canvas, cx| match folder {
                Some(folder) if canvas.can_change(cx) && canvas.databases_current(cx) => {
                    canvas.waiting.changes.add(ends, Change::Attach(folder));
                    canvas.draw(cx);
                    canvas.reveal_thing(Thing::Service(ends.0), cx);
                }
                _ => canvas.withdraw(ends, cx),
            });
        };
        attach::open(service, &self.waiting.changes, done, window, cx);
    }

    /// Someone took a line away, or took a change back on the canvas.
    pub(super) fn redrawn(&mut self, cx: &mut Context<Self>) {
        self.database_lines_changed(cx);
        self.service_links_changed(cx);
        let drawn = self.on_blocks(cx, |blocks, canvas| {
            (blocks.changed(canvas), blocks.removed(canvas))
        });
        let Some((changed, removed)) = drawn else {
            return;
        };
        let changes = &mut self.waiting.changes;
        changes.keep(&changed);
        for line in removed {
            if !changes.has(line) {
                changes.add(line, Change::Detach);
            }
        }
        let fresh: Vec<_> = changes
            .all()
            .into_iter()
            .filter(|(line, change)| *change == Change::Detach && changes.baseline(*line).is_none())
            .map(|(line, _)| line)
            .collect();
        for line in fresh {
            let current = self.volume_mount(line);
            self.waiting.changes.rebase(line, current);
        }
        self.draw(cx);
    }

    fn withdraw(&mut self, line: Ends, cx: &mut Context<Self>) {
        self.waiting.changes.remove(line);
        self.on_blocks(cx, |blocks, canvas| blocks.withdraw(line, canvas));
        self.draw(cx);
    }

    /// Whether anything is not applied yet.
    pub(super) fn has_waiting(&self) -> bool {
        !self.waiting.changes.is_empty()
            || !self.waiting.bindings.drafts.is_empty()
            || !self.waiting.addresses.is_empty()
            || !self.waiting.service_edits.is_empty()
            || !self.waiting.removals.is_empty()
            || self.adding.added().next().is_some()
    }

    pub(super) fn mark_waiting(&self, map: &mut Map) {
        for id in self.waiting.changes.services() {
            let waiting = self
                .waiting
                .changes
                .of(id)
                .into_iter()
                .filter(|(volume, change)| {
                    if self.waiting.changes.conflict((id, *volume)).is_some() {
                        return true;
                    }
                    let attached = map.lines.contains(&provider::line((id, *volume)));
                    attached != matches!(change, Change::Attach(_))
                })
                .count();
            if waiting == 0 {
                continue;
            }
            let Some(block) = map.blocks.get_mut(&Thing::Service(id)) else {
                continue;
            };
            if self.waiting.sent.contains_key(&id) || self.waiting.landed.contains_key(&id) {
                block.state = Some(crate::canvas::BlockState {
                    tone: crate::canvas::Tone::Busy,
                    text: words::APPLYING.into(),
                });
            } else {
                block.decorate().change = Some(crate::canvas::BlockChange {
                    label: if self
                        .waiting
                        .changes
                        .lines(id)
                        .into_iter()
                        .any(|line| self.waiting.changes.conflict(line).is_some())
                    {
                        words::DRAFT_CONFLICT.into()
                    } else {
                        words::draft_changes(waiting)
                    },
                    icon: "icons/pencil.svg",
                });
            }
        }
        for draft in self.waiting.bindings.drafts.values() {
            let Some(block) = map.blocks.get_mut(&Thing::Database(draft.binding.database)) else {
                continue;
            };
            if draft.busy() {
                block.state = Some(crate::canvas::BlockState {
                    tone: crate::canvas::Tone::Busy,
                    text: words::APPLYING.into(),
                });
            } else {
                let label = if matches!(draft.state, BindingState::Conflict(_)) {
                    words::DRAFT_CONFLICT.into()
                } else {
                    words::draft_changes(1)
                };
                block.decorate().change = Some(crate::canvas::BlockChange {
                    label,
                    icon: "icons/pencil.svg",
                });
            }
        }
        for draft in self.waiting.service_edits.values() {
            let Some(block) = map.blocks.get_mut(&Thing::Service(draft.edit.place.2)) else {
                continue;
            };
            if draft.busy() {
                if self
                    .known_things()
                    .and_then(|things| things.specs.get(&draft.edit.place.2))
                    .is_some_and(|spec| draft.edit.same(spec))
                {
                    continue;
                }
                block.state = Some(crate::canvas::BlockState {
                    tone: crate::canvas::Tone::Busy,
                    text: words::APPLYING.into(),
                });
            } else {
                let label = if matches!(draft.state, EditState::Conflict) {
                    words::DRAFT_CONFLICT
                } else if draft.edit.describes_variables() {
                    words::DRAFT_VARIABLES
                } else {
                    words::DRAFT_SETTINGS
                };
                block.decorate().change = Some(crate::canvas::BlockChange {
                    label: label.into(),
                    icon: "icons/pencil.svg",
                });
            }
        }
        for (&address, draft) in &self.waiting.addresses {
            let thing = Thing::Route(address);
            let Some(block) = map.blocks.get_mut(&thing) else {
                continue;
            };
            block.decorate().change = Some(crate::canvas::BlockChange {
                label: if matches!(draft.state, AddressState::Conflict(_)) {
                    words::DRAFT_CONFLICT.into()
                } else {
                    words::ADDRESS_CHANGE.into()
                },
                icon: "icons/pencil.svg",
            });
        }
        for (&thing, draft) in &self.waiting.removals {
            if let Some(block) = map.blocks.get_mut(&thing) {
                block.decorate().change = Some(crate::canvas::BlockChange {
                    label: if matches!(draft.state, RemovalState::Conflict) {
                        words::DRAFT_CONFLICT.into()
                    } else {
                        words::DRAFT_REMOVAL.into()
                    },
                    icon: "icons/pencil.svg",
                });
            }
        }
    }

    /// Takes every change back that is not on its way.
    fn withdraw_all(&mut self, cx: &mut Context<Self>) {
        self.waiting.dropped.clear();
        let planned: Vec<_> = self.adding.added().collect();
        for service in &planned {
            self.adding.take_back(*service);
        }
        if !planned.is_empty() {
            self.draw(cx);
        }
        for service in self.waiting.changes.services() {
            if self.waiting.sent.contains_key(&service) {
                continue;
            }
            for line in self.waiting.changes.lines(service) {
                self.withdraw(line, cx);
            }
        }
        let bindings: Vec<_> = self.waiting.bindings.drafts.keys().copied().collect();
        for database in bindings {
            self.take_back_binding(database, cx);
        }
        let settings: Vec<_> = self.waiting.service_edits.keys().copied().collect();
        for id in settings {
            self.take_back_settings(id, cx);
        }
        let removals: Vec<_> = self.waiting.removals.keys().copied().collect();
        let addresses: Vec<_> = self.waiting.addresses.keys().copied().collect();
        for address in addresses {
            self.take_back_address(address, cx);
        }
        for thing in removals {
            self.take_back_removal(thing, cx);
        }
        cx.notify();
    }

    /// Finds the changes that waited here before, once it is known what the
    /// project has.
    pub(super) fn find_changes(&mut self, cx: &App) {
        let known = self.known_things().is_some() && !self.is_lost();
        let Some(account) = self.owner(cx).filter(|_| known) else {
            return;
        };
        if self.waiting.kept.is_some() {
            return;
        }
        let (_, project) = self.project_place();
        let kept = Session::global(cx).read(cx).last_drafts(account, project);
        if let Some((things, saved)) = self.known_things().zip(kept.as_deref()) {
            let existing: BTreeSet<_> = things.services.iter().map(|one| one.id).collect();
            self.adding.restore(saved, |id| existing.contains(&id));
        }
        self.waiting
            .changes
            .read(kept.as_deref().unwrap_or_default());
        self.waiting
            .bindings
            .read(kept.as_deref().unwrap_or_default());
        let place = self.project_place();
        for edit in kept
            .as_deref()
            .into_iter()
            .flat_map(str::lines)
            .filter_map(ServiceEdit::read)
        {
            if (edit.place.0, edit.place.1) == place {
                self.add_service_edit(edit);
            }
        }
        for removal in kept
            .as_deref()
            .into_iter()
            .flat_map(str::lines)
            .filter_map(|line| Removal::read(line, place))
        {
            self.waiting.removals.insert(
                removal.thing,
                RemovalDraft {
                    removal,
                    state: RemovalState::Draft,
                },
            );
        }
        for link in kept
            .as_deref()
            .into_iter()
            .flat_map(str::lines)
            .filter_map(AddressLink::read)
        {
            self.waiting.addresses.insert(
                link.address,
                AddressDraft {
                    link,
                    state: AddressState::Draft,
                },
            );
        }
        self.waiting.kept = Some(kept);
    }

    /// Keeps the changes on this computer until they are applied or taken back.
    pub(super) fn keep_changes(&mut self, cx: &App) {
        let Some(account) = self.owner(cx) else {
            return;
        };
        let mut written = self.waiting.changes.written().unwrap_or_default();
        self.adding.keep(&mut written, cx);
        self.waiting.bindings.write(&mut written);
        for draft in self.waiting.addresses.values() {
            written.push_str(&draft.link.written());
        }
        for record in self
            .waiting
            .service_edits
            .values()
            .filter_map(|draft| draft.edit.written())
        {
            written.push_str(&record);
        }
        for draft in self.waiting.removals.values() {
            written.push_str(&draft.removal.written());
        }
        let written = (!written.is_empty()).then_some(written);
        let kept = &mut self.waiting.kept;
        if kept.as_ref().is_some_and(|kept| *kept != written) {
            let (_, project) = self.project_place();
            let session = Session::global(cx).read(cx);
            session.keep_drafts(account, project, written.as_deref());
            self.waiting.kept = Some(written);
        }
    }

    /// Makes the canvas and the changes agree after the project was read: what
    /// is as it was wanted is no change any more, and the rest is drawn.
    pub(super) fn draw_changes(&mut self, map: &Map, cx: &mut Context<Self>) {
        self.follow_bindings(cx);
        self.follow_addresses(cx);
        self.follow_service_edits();
        self.draw_service_links(map, cx);
        self.follow_removals(cx);
        let mut over: Vec<_> = Vec::new();
        let mut applied = false;
        for (service, landed) in self.waiting.landed.clone() {
            let version = self.service_of(service).map(|service| service.version);
            if version.is_none_or(|version| version >= landed) {
                self.waiting.landed.remove(&service);
                over.extend(self.waiting.changes.applied(service));
                applied = true;
            }
        }
        let mut changes = std::mem::take(&mut self.waiting.changes);
        let wanted = changes.all();
        for (line, change) in &wanted {
            let ends = provider::line(*line);
            let attach = matches!(change, Change::Attach(_));
            let current = self.volume_mount(*line);
            let done = match change {
                Change::Attach(folder) => current.as_ref() == Some(folder),
                Change::Detach => !map.lines.contains(&ends),
            };
            if done && changes.conflict(*line).is_none() {
                changes.remove(*line);
                over.push(*line);
            } else if changes.ready(*line) {
                if current.as_ref() != changes.baseline(*line) {
                    if let Some(current) = &current {
                        changes.mark_conflict(
                            *line,
                            words::current_mount(&current.path, &current.container),
                        );
                        over.push(*line);
                        continue;
                    }
                }
                // Someone else may have changed what it needs meanwhile.
                let answers = [ends.from, ends.to].map(|end| match attach {
                    true => map.joins.get(&end)?.as_ref().err(),
                    false => map.fixed.get(&end),
                });
                let answers = answers.into_iter().flatten().map(Refusal::new);
                let folder = self.bad_folder(line.0, change, &changes);
                if let Some(why) = answers.chain(folder).next() {
                    changes.mark_conflict(*line, why.reason);
                    over.push(*line);
                }
            }
        }
        let lost = self.is_lost();
        let refused = self.on_blocks(cx, |blocks, canvas| {
            for line in over {
                blocks.withdraw(line, canvas);
            }
            let mut refused = Vec::new();
            let drawn = blocks.changed(canvas);
            for (line, change) in wanted {
                // While nothing answers, nothing can be asked either.
                let already_real = map.lines.contains(&provider::line(line))
                    && matches!(change, Change::Attach(_));
                if lost || drawn.contains(&line) || !changes.ready(line) || already_real {
                    continue;
                }
                if let Err(why) = blocks.draft(line, &change, canvas) {
                    refused.push((line, why));
                }
            }
            refused
        });
        self.waiting.changes = changes;
        let drawn = self.on_blocks(cx, |blocks, canvas| blocks.changed(canvas));
        self.waiting.changes.shown(&drawn.unwrap_or_default());
        if applied && self.is_applied() {
            kit::announce(words::APPLIED, cx);
        }
        for (line, why) in refused.into_iter().flatten() {
            self.waiting.changes.mark_conflict(line, why.reason);
        }
    }

    fn volume_mount(&self, (service, volume): Ends) -> Option<Folder> {
        self.service_of(service)?
            .spec
            .workload
            .config
            .containers
            .iter()
            .find_map(|container| {
                let mount = container.volumes.iter().find(|mount| mount.id == volume)?;
                Some(Folder {
                    container: container.name.clone(),
                    path: mount.destination.clone().unwrap_or_default(),
                })
            })
    }

    fn keep_my_volume(&mut self, line: Ends, cx: &mut Context<Self>) {
        if self.waiting.changes.conflict(line).is_none() {
            return;
        }
        let current = self.volume_mount(line);
        self.waiting.changes.rebase(line, current);
        self.draw(cx);
    }

    /// Why the folder of a change cannot be had any more.
    fn bad_folder(&self, service: Id, change: &Change, changes: &Changes) -> Option<Refusal> {
        let Change::Attach(folder) = change else {
            return None;
        };
        let fits = changes::fits(self.service_of(service)?, folder, changes);
        fits.err().map(|why| Refusal::new(words::bad_folder(why)))
    }

    /// Why a service would never start again with the volumes that wait for it,
    /// or with one that was just drawn beside them: all have to be on one
    /// machine that can run it.
    fn misplaced(&self, id: Id, drawn: Option<Id>) -> Option<String> {
        let (things, service) = (self.known_things()?, self.service_of(id)?);
        let changes = self.waiting.changes.sendable(id);
        let attached = changes.filter(|(_, change)| matches!(change, Change::Attach(_)));
        let mut volumes: BTreeSet<_> = attached.map(|(volume, _)| volume).collect();
        volumes.extend(drawn);
        let around = Around {
            volumes: &things.volumes,
            services: &things.services,
            vms: &things.vms,
            nodes: self.nodes(),
        };
        // What is wrong with another draft is no reason to refuse this one.
        let mut asked = volumes
            .iter()
            .filter(|one| drawn.is_none_or(|it| it == **one));
        let refused = asked.find_map(|volume| around.check(service, *volume).err());
        if let Some(why) = refused {
            // Nobody has to see the machines to know where its data is.
            let known = matches!(volume_use::home(service, &things.volumes), Home::On(_));
            return Some(match why == errors::VOLUME_ELSEWHERE {
                true if self.nodes_unread() => errors::MACHINES_UNREAD.what.into(),
                true if !known && !self.sees_nodes() => words::MACHINE_NOT_SEEN.into(),
                _ => why.what.into(),
            });
        }
        let known = things
            .volumes
            .iter()
            .filter(|one| volumes.contains(&one.id));
        let machines: BTreeSet<_> = known.filter_map(volume_use::machine).collect();
        (machines.len() > 1).then(|| words::TWO_MACHINES.into())
    }

    /// Whether a service that loses its last volume may start where this person
    /// cannot give it back.
    fn strays(&self, service: &ServiceResource) -> bool {
        let changes = self.waiting.changes.of(service.id);
        let goes = |id: Id| {
            let mut changes = changes.iter();
            changes.any(|(volume, change)| *volume == id && **change == Change::Detach)
        };
        let containers = service.spec.workload.config.containers.iter();
        let mut volumes = containers.flat_map(|one| &one.volumes).peekable();
        !self.sees_nodes()
            && volumes.peek().is_some()
            && volumes.all(|used| goes(used.id))
            && changes.iter().all(|(_, change)| **change == Change::Detach)
    }

    /// Whether a service goes to another machine for its first volume.
    fn follows(&self, service: &ServiceResource) -> bool {
        let volumes = self.known_things().map(|things| &things.volumes);
        let changes = self.waiting.changes.of(service.id);
        let gets = |id: Id| {
            let mut changes = changes.iter();
            changes.any(|(volume, change)| *volume == id && matches!(change, Change::Attach(_)))
        };
        let volumes = volumes.into_iter().flatten().filter(|one| gets(one.id));
        let offers: Vec<_> = volumes.map(Offer::of).collect();
        volume_use::moves(service, &offers)
    }

    pub(super) fn service_name(&self, service: Id) -> String {
        let known = self.service_of(service).map(|known| &*known.spec.name);
        let name = known.or_else(|| self.adding.name(service));
        name.unwrap_or(words::SERVICE).into()
    }

    /// Asks for a service that is planned here, under the ID that it has here.
    fn make(&mut self, id: Id, cx: &mut Context<Self>) {
        let described = self.adding.described(id, cx);
        let things = self.things().downgrade();
        let reload = move |cx: &mut App| {
            let _ = things.update(cx, |things, cx| things.reload(cx));
        };
        let place = self.project_place();
        let sent = described.and_then(|entry| api::create_service(place, id, &entry, reload, cx));
        match sent {
            Ok(sent) => {
                self.waiting.sent.insert(id, sent);
                self.adding.send(id, cx);
            }
            Err(why) => self.adding.refuse(id, why, cx),
        }
    }

    fn apply_unavailable(&self, cx: &App) -> Option<&'static str> {
        self.change_unavailable(cx).or_else(|| {
            ((!self.waiting.changes.services().is_empty()
                || !self.waiting.bindings.drafts.is_empty())
                && !self.databases_current(cx))
            .then_some(words::VOLUME_DATABASE_UNKNOWN)
        })
    }

    /// Sends each planned service and one edit for each of the others.
    fn apply(&mut self, cx: &mut Context<Self>) {
        if !self.can_change(cx) || self.apply_unavailable(cx).is_some() {
            return;
        }
        self.waiting.dropped.clear();
        for id in self.adding.added().collect::<Vec<_>>() {
            if !self.waiting.sent.contains_key(&id) {
                self.make(id, cx);
            }
        }
        self.follow_service_edits();
        let mut services = self.waiting.changes.ready_services();
        services.extend(
            self.waiting
                .service_edits
                .values()
                .filter(|draft| matches!(draft.state, EditState::Draft | EditState::Failed(_)))
                .map(|draft| draft.edit.place.2),
        );
        for service in services {
            let on_its_way = self.waiting.sent.contains_key(&service)
                || self.waiting.landed.contains_key(&service);
            if on_its_way {
                continue;
            }
            match self.send_service(service, cx) {
                Ok(id) => {
                    self.waiting.sent.insert(service, id);
                    self.waiting.changes.send(service);
                    for draft in self
                        .waiting
                        .service_edits
                        .values_mut()
                        .filter(|draft| draft.edit.place.2 == service)
                    {
                        if matches!(draft.state, EditState::Draft | EditState::Failed(_)) {
                            draft.state = EditState::Sent;
                        }
                    }
                }
                Err(why) => {
                    let why = words::not_applied(&self.service_name(service), &why);
                    self.failed(service, &why, cx);
                }
            }
        }
        self.deploy_bindings(cx);
        self.deploy_addresses(cx);
        self.deploy_removals(cx);
        cx.notify();
    }

    fn send_service(&mut self, service: Id, cx: &mut Context<Self>) -> Result<MutationId, Wording> {
        let gone = || words::refused(&Refusal::new(words::NOTHING_TO_CHANGE));
        let version = self.service_of(service).ok_or_else(gone)?.version;
        let things = self.known_things().ok_or_else(gone)?;
        let spec = things.specs.get(&service).ok_or_else(gone)?.clone();
        // One that was taken back may have made room for another.
        let waiting = &self.waiting.changes;
        for (_, change) in waiting.sendable(service) {
            if let Some(why) = self.bad_folder(service, change, waiting) {
                return Err(words::refused(&why));
            }
        }
        if waiting.sendable(service).next().is_some() {
            if let Some(why) = self.misplaced(service, None) {
                return Err(words::refused(&Refusal::new(why)));
            }
        }
        let handed = self.on_blocks(cx, |blocks, canvas| blocks.submit(service, canvas));
        handed
            .unwrap_or(Ok(()))
            .map_err(|why| words::refused(&why))?;
        let changes = self.waiting.changes.sendable(service);
        let changes: Vec<_> = changes
            .map(|(volume, change)| match change {
                Change::Attach(folder) => {
                    let Folder { container, path } = folder.clone();
                    (volume, Some((container, path)))
                }
                Change::Detach => (volume, None),
            })
            .collect();
        let things = self.things().downgrade();
        let reload = move |cx: &mut App| {
            let _ = things.update(cx, |things, cx| things.reload(cx));
        };
        let (organisation, project) = self.project_place();
        let place = (organisation, project, service);
        let mut edited = spec.clone();
        let mut edits: Vec<_> = self
            .waiting
            .service_edits
            .values()
            .filter(|draft| {
                draft.edit.place.2 == service
                    && matches!(draft.state, EditState::Draft | EditState::Failed(_))
            })
            .map(|draft| &draft.edit)
            .collect();
        // Variable forms can replace an array. Apply each named link setting
        // after the forms so their other variables survive in the same edit.
        edits.sort_by_key(|edit| edit.link.is_some());
        for edit in edits {
            if let Some(link) = &edit.link {
                if !link.removes
                    && self
                        .service_of(link.to)
                        .is_none_or(|target| !link.target_is(target))
                {
                    return Err(words::refused(&Refusal::new(words::SERVICE_ADDRESS_GONE)));
                }
            }
            edit.apply(&mut edited).ok_or(errors::REOPEN_CHANGED)?;
        }
        api::change_canvas_service(place, version, (&spec, &edited), &changes, reload, cx)
    }

    /// The edit of a service did not happen as far as anyone knows, so its
    /// lines are drafts again.
    fn failed(&mut self, service: Id, why: &str, cx: &mut Context<Self>) {
        for draft in self
            .waiting
            .service_edits
            .values_mut()
            .filter(|draft| draft.edit.place.2 == service)
        {
            if !matches!(draft.state, EditState::Conflict) {
                draft.state = EditState::Failed(why.into());
            }
        }
        let lines = self.waiting.changes.fail(service, why);
        self.on_blocks(cx, |blocks, canvas| {
            for line in lines {
                blocks.withdraw(line, canvas);
            }
        });
        self.draw(cx);
    }

    /// Follows the edits that are on their way.
    pub(super) fn settle_changes(&mut self, cx: &mut Context<Self>) {
        self.settle_bindings(cx);
        self.settle_addresses(cx);
        self.settle_removals(cx);
        let mutations = Mutations::global(cx);
        let mut unknown = false;
        for (service, id) in self.waiting.sent.clone() {
            if self.adding.has(service) {
                unknown |= self.settle_made(service, id, cx);
                continue;
            }
            let name = self.service_name(service);
            let outcome = match mutations.read(cx).state(id) {
                Some(MutationState::Sending) => continue,
                Some(MutationState::Failed(Error::UncertainMutation(_))) => {
                    unknown = true;
                    Err(words::maybe_applied(&name))
                }
                Some(MutationState::Failed(error)) => {
                    let why = errors::describe_service_change(error);
                    Err(words::not_applied(&name, &why))
                }
                // An answer without a version counts as soon as it is read.
                Some(MutationState::Done(answer)) => Ok(answer["version"].as_u64().unwrap_or(0)),
                None => Ok(0),
            };
            self.waiting.sent.remove(&service);
            mutations.update(cx, |mutations, _| mutations.forget(id));
            match outcome {
                Ok(version) => {
                    self.waiting.landed.insert(service, version);
                    for draft in self
                        .waiting
                        .service_edits
                        .values_mut()
                        .filter(|draft| draft.edit.place.2 == service)
                    {
                        if matches!(draft.state, EditState::Sent) {
                            draft.state = EditState::Reading;
                        }
                    }
                }
                Err(why) => self.failed(service, &why, cx),
            }
            cx.notify();
        }
        if unknown {
            // What was made after all shows then, and does not wait any more.
            self.things()
                .clone()
                .update(cx, |things, cx| things.reload(cx));
        }
    }

    /// Follows a planned service that is on its way. Answers whether the project
    /// has to be read to know what became of it.
    fn settle_made(&mut self, service: Id, id: MutationId, cx: &mut Context<Self>) -> bool {
        let mutations = Mutations::global(cx);
        let refused = match mutations.read(cx).state(id) {
            Some(MutationState::Sending) => return false,
            Some(MutationState::Failed(error)) => Some(error.clone()),
            Some(MutationState::Done(_)) | None => None,
        };
        self.waiting.sent.remove(&service);
        mutations.update(cx, |mutations, _| mutations.forget(id));
        cx.notify();
        let Some(error) = refused else {
            self.adding.made(service, cx);
            return false;
        };
        let before = self.adding.may_be_made(service);
        match error {
            Error::UncertainMutation(_) => self.adding.lose(service, false, cx),
            // After a lost answer the ID is only taken when that one made it.
            _ if before && error.code() == Some(&ErrorCode::AlreadyExists) => {
                self.adding.lose(service, true, cx);
            }
            _ => {
                let why = errors::describe_service_change(&error);
                self.adding.refuse(service, why, cx);
                return before;
            }
        }
        true
    }

    /// Forgets the changes. What is on its way still arrives.
    pub(super) fn forget_changes(&mut self, cx: &mut App) {
        let waiting = std::mem::take(&mut self.waiting);
        Mutations::global(cx).update(cx, |mutations, _| {
            for id in waiting.sent.into_values() {
                mutations.let_go(id);
            }
            for draft in waiting.bindings.drafts.into_values() {
                if let BindingState::Sent(id, _) = draft.state {
                    mutations.let_go(id);
                }
            }
            for draft in waiting.addresses.into_values() {
                if let AddressState::Sent(id) = draft.state {
                    mutations.let_go(id);
                }
            }
            for draft in waiting.removals.into_values() {
                if let RemovalState::Sent(id) = draft.state {
                    mutations.let_go(id);
                }
            }
        });
    }

    pub(super) fn removal_waits_for_change(&self, thing: Thing, map: &Map) -> bool {
        match thing {
            Thing::Database(id) => self
                .waiting
                .bindings
                .drafts
                .get(&id)
                .is_some_and(|draft| draft.binding.removes()),
            Thing::Service(id) => {
                self.waiting.sent.contains_key(&id) || self.waiting.landed.contains_key(&id)
            }
            Thing::Volume(id) => map.lines.iter().any(|line| {
                if line.to != thing {
                    return false;
                }
                let Thing::Service(service) = line.from else {
                    return false;
                };
                self.waiting
                    .changes
                    .of(service)
                    .into_iter()
                    .any(|(volume, change)| volume == id && *change == Change::Detach)
            }),
            _ => false,
        }
    }

    /// Whether nothing is left to apply, and nothing of it went wrong.
    fn is_applied(&self) -> bool {
        !self.has_waiting() && self.waiting.dropped.is_empty()
    }

    /// Tells what became of the planned services that the project has now, and
    /// whether each is surely as its form said.
    pub(super) fn tell_made(&mut self, there: &[(Id, bool)], cx: &mut App) {
        for (service, _) in there.iter().filter(|(_, same)| !same) {
            let name = self.service_name(*service);
            self.waiting.dropped.push(words::made_before(&name));
        }
        if self.is_applied() {
            kit::announce(words::APPLIED, cx);
        }
    }

    pub(super) fn floating_changes(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let count = self.waiting.changes.len()
            + self.adding.added().count()
            + self.waiting.bindings.drafts.len()
            + self.waiting.addresses.len()
            + self.waiting.service_edits.len()
            + self.waiting.removals.len();
        if count == 0 {
            return (!self.waiting.dropped.is_empty()).then(|| {
                kit::column("canvas-waiting", kit::Gap::Small)
                    .child(kit::note("changes", self.waiting.dropped.clone(), cx))
                    .child(kit::button(
                        "take-back",
                        words::OK,
                        cx.listener(|canvas, _, _, cx| canvas.withdraw_all(cx)),
                    ))
                    .into_any_element()
            });
        }
        let sending = self.waiting.changes.is_sending()
            || self.adding.is_sending()
            || self
                .waiting
                .bindings
                .drafts
                .values()
                .any(|draft| draft.busy())
            || self
                .waiting
                .service_edits
                .values()
                .any(|draft| draft.busy())
            || self.waiting.removals.values().any(|draft| draft.busy())
            || self.waiting.addresses.values().any(|draft| draft.busy());
        let ready = !sending && self.apply_unavailable(cx).is_none();
        let title = if sending {
            words::APPLYING.into()
        } else {
            words::changes_to_apply(count)
        };
        let canvas = cx.entity();
        let detail_canvas = canvas.clone();
        let details = Rc::new(move |window: &mut Window, cx: &mut App| {
            let review = cx.new(|cx| Review::new(&detail_canvas, window, cx));
            let footer = review.downgrade();
            kit::open_centered_dialog(
                words::REVIEW,
                review.into(),
                move |cx| footer.upgrade().map(|view| view.read(cx).footer(&view, cx)),
                window,
                cx,
            );
        });
        let deploy = Rc::new(move |_: &mut Window, cx: &mut App| {
            canvas.update(cx, |canvas, cx| canvas.apply(cx));
        });
        let mut notices: Vec<_> = self.adding.failures().map(str::to_owned).collect();
        for service in self.waiting.changes.services() {
            notices.extend(
                self.waiting
                    .changes
                    .lines(service)
                    .into_iter()
                    .filter_map(|line| self.waiting.changes.conflict(line).map(str::to_owned)),
            );
            notices.extend(self.waiting.changes.failure(service).map(str::to_owned));
        }
        notices.extend(self.waiting.bindings.drafts.values().filter_map(
            |draft| match &draft.state {
                BindingState::Failed(why) => Some(why.clone()),
                BindingState::Conflict(_) => Some(words::DRAFT_CONFLICT.into()),
                _ => None,
            },
        ));
        notices.extend(self.waiting.service_edits.values().filter_map(
            |draft| match &draft.state {
                EditState::Failed(why) => Some(why.clone()),
                EditState::Conflict => Some(words::DRAFT_CONFLICT.into()),
                _ => None,
            },
        ));
        notices.extend(
            self.waiting
                .removals
                .values()
                .filter_map(|draft| match &draft.state {
                    RemovalState::Failed(why) => Some(why.clone()),
                    RemovalState::Conflict => Some(words::DRAFT_CONFLICT.into()),
                    _ => None,
                }),
        );
        notices.extend(
            self.waiting
                .addresses
                .values()
                .filter_map(|draft| match &draft.state {
                    AddressState::Failed(why) => Some(why.clone()),
                    AddressState::Conflict(_) => Some(words::DRAFT_CONFLICT.into()),
                    _ => None,
                }),
        );
        notices.extend(self.waiting.dropped.iter().cloned());
        let announce = [title.clone(), words::waiting(count)]
            .into_iter()
            .chain(notices.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        Some(
            kit::column("canvas-waiting", kit::Gap::Small)
                .items_center()
                .child(kit::announcement("changes-said", announce))
                .child(kit::canvas_controls::changes(
                    title.into(),
                    (words::DETAILS, words::REVIEW, words::DEPLOY),
                    ready,
                    details,
                    deploy,
                    cx,
                ))
                .children((!notices.is_empty()).then(|| kit::note("changes", notices, cx)))
                .into_any_element(),
        )
    }

    /// What happens to each service, in words.
    fn plan(&self, cx: &App) -> Vec<ReviewGroup> {
        let map = self.map(cx);
        let label = |thing| {
            map.blocks
                .get(&thing)
                .map_or_else(|| words::what(thing).into(), |block| block.label.clone())
        };
        let mut plan = BTreeMap::<Id, ReviewChanges>::new();
        let changes = &self.waiting.changes;
        for id in self.adding.added() {
            let block = map.blocks.get(&Thing::Service(id));
            let image = block.and_then(|block| block.detail.as_deref());
            let about = match self.adding.described(id, cx) {
                Ok(entry) => words::creates(image, entry.copies),
                Err(why) => words::not_ready(&why),
            };
            plan.entry(id)
                .or_default()
                .rows
                .push(ReviewLine::draft(about, ReviewDraft::New(id)));
        }
        for id in changes.services() {
            let service = self.service_of(id);
            let config = service.map(|service| &service.spec.workload.config);
            let several = config.is_some_and(|config| config.containers.len() > 1);
            let group = plan.entry(id).or_default();
            group
                .rows
                .extend(changes.of(id).into_iter().map(|(volume, change)| {
                    let volume_name = label(Thing::Volume(volume));
                    let what = match change {
                        Change::Attach(folder) => {
                            let inside = several.then_some(folder.container.as_str());
                            words::attaches(&volume_name, &folder.path, inside)
                        }
                        Change::Detach => words::detaches(&volume_name),
                    };
                    let line = (id, volume);
                    let mut row = ReviewLine::draft(what, ReviewDraft::Volume(line));
                    row.conflict = changes.conflict(line).map(str::to_owned);
                    row.reason = changes.failure_for(line).map(str::to_owned);
                    if changes.saving(line) {
                        row.draft = None;
                    }
                    row
                }));
            if service.is_some_and(|service| self.follows(service)) {
                group.notes.push(FOLLOWS.into());
            }
            if service.is_some_and(|service| self.strays(service)) {
                group.notes.push(words::MAY_STRAY.into());
            }
        }
        for draft in self.waiting.bindings.drafts.values() {
            let binding = draft.binding;
            let Some(service) = binding.service.or(binding.before) else {
                continue;
            };
            let database = label(Thing::Database(binding.database));
            let what = if binding.removes() {
                words::loses_database(&database)
            } else {
                words::gets_database(&database)
            };
            let mut row = ReviewLine::draft(what, ReviewDraft::Database(binding.database));
            if let BindingState::Conflict(other) = draft.state {
                row.conflict = Some(words::database_now(
                    &database,
                    other.map(|id| label(Thing::Service(id))),
                ));
            }
            if let BindingState::Failed(why) = &draft.state {
                row.reason = Some(why.clone());
            }
            if draft.busy() {
                row.draft = None;
            }
            plan.entry(service).or_default().rows.push(row);
        }
        for (&id, draft) in &self.waiting.addresses {
            let (service, port) = draft.link.destination();
            let address = label(Thing::Route(id));
            let to = words::address_destination(&label(Thing::Service(service)), port);
            let mut row = ReviewLine::draft(
                words::sends_address(&address, &to),
                ReviewDraft::Address(id),
            );
            if let AddressState::Conflict(other) = &draft.state {
                let to = addresses::destination(other, |id| label(Thing::Service(id)));
                row.conflict = Some(words::current_address(&address, &to));
            }
            if let AddressState::Failed(why) = &draft.state {
                row.reason = Some(why.clone());
            }
            if draft.busy() {
                row.draft = None;
            }
            plan.entry(service).or_default().rows.push(row);
        }
        let mut workloads: BTreeMap<_, _> = changes
            .services()
            .into_iter()
            .map(|id| (id, None))
            .collect();
        for (&id, draft) in &self.waiting.service_edits {
            let summary = if let Some(link) = &draft.edit.link {
                words::address_setting(&link.variable, &link.host, link.removes)
            } else if draft.edit.describes_variables() {
                words::DRAFT_VARIABLES.into()
            } else {
                words::DRAFT_SETTINGS.into()
            };
            let mut row = ReviewLine::draft(summary, ReviewDraft::Settings(id));
            if matches!(draft.state, EditState::Conflict) {
                row.conflict = self
                    .known_things()
                    .and_then(|things| {
                        draft
                            .edit
                            .review_conflict(things.specs.get(&draft.edit.place.2)?)
                    })
                    .or_else(|| Some(words::DRAFT_CONFLICT.into()));
            }
            if let EditState::Failed(why) = &draft.state {
                row.reason = Some(why.clone());
            }
            if draft.busy() {
                row.draft = None;
            }
            plan.entry(draft.edit.place.2).or_default().rows.push(row);
            if draft.edit.changes_workload() {
                let stopped = workloads.entry(draft.edit.place.2).or_default();
                if let Some(wanted) = draft.edit.changes_stopped() {
                    *stopped = Some(wanted);
                }
            }
        }
        for (id, wanted) in workloads {
            let stopped = self
                .service_of(id)
                .is_some_and(|service| service.spec.workload.config.stopped == Some(true));
            let note = match (stopped, wanted.unwrap_or(stopped)) {
                (true, false) => words::WILL_START,
                (false, true) => words::WILL_STOP,
                (true, true) => words::STAYS_STOPPED,
                (false, false) => words::RESTARTS,
            };
            plan.entry(id).or_default().notes.insert(0, note.into());
        }
        let mut other = Vec::new();
        for (&thing, draft) in &self.waiting.removals {
            let effect = words::removal_effect(thing);
            let mut row = ReviewLine::draft(effect.into(), ReviewDraft::Removal(thing));
            if matches!(draft.state, RemovalState::Conflict) {
                row.conflict = Some(words::DRAFT_CONFLICT.into());
            }
            if let RemovalState::Failed(why) = &draft.state {
                row.reason = Some(why.clone());
            }
            if draft.busy() {
                row.draft = None;
            }
            if let Thing::Service(id) = thing {
                plan.entry(id).or_default().rows.push(row);
            } else {
                other.push(ReviewGroup {
                    thing,
                    name: label(thing),
                    changes: ReviewChanges {
                        notes: Vec::new(),
                        rows: vec![row],
                    },
                });
            }
        }
        let mut plan: Vec<_> = plan.into_iter().collect();
        plan.sort_by_key(|(id, _)| (!self.adding.has(*id), *id));
        plan.into_iter()
            .map(|(id, changes)| {
                let thing = Thing::Service(id);
                ReviewGroup {
                    thing,
                    name: label(thing),
                    changes,
                }
            })
            .chain(other)
            .collect()
    }

    fn take_back(&mut self, draft: ReviewDraft, cx: &mut Context<Self>) {
        match draft {
            ReviewDraft::New(id) if !self.waiting.sent.contains_key(&id) => {
                self.adding.take_back(id);
                self.draw(cx);
            }
            ReviewDraft::Volume(ends) if !self.waiting.sent.contains_key(&ends.0) => {
                self.withdraw(ends, cx);
            }
            ReviewDraft::Database(id) => self.take_back_binding(id, cx),
            ReviewDraft::Address(id) => self.take_back_address(id, cx),
            ReviewDraft::Settings(id) => self.take_back_settings(id, cx),
            ReviewDraft::Removal(thing) => self.take_back_removal(thing, cx),
            _ => {}
        }
    }

    fn keep_my_settings(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(draft) = self
            .waiting
            .service_edits
            .get(&id)
            .filter(|draft| matches!(draft.state, EditState::Conflict))
        else {
            return;
        };
        let Some(spec) = self
            .known_things()
            .and_then(|things| things.specs.get(&draft.edit.place.2))
            .cloned()
        else {
            return;
        };
        let draft = self.waiting.service_edits.get_mut(&id).unwrap();
        draft.edit.keep_mine(&spec);
        draft.state = EditState::Draft;
        self.draw(cx);
    }
}

/// The dialog that lists the changes and applies them.
struct Review {
    canvas: WeakEntity<ProjectCanvas>,
    applied: bool,
    _observing: Subscription,
}

impl Review {
    fn new(canvas: &Entity<ProjectCanvas>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            canvas: canvas.downgrade(),
            applied: false,
            _observing: cx.observe_in(canvas, window, |review, canvas, window, cx| {
                // Everything was taken back, so nothing is left to read here.
                if !review.applied && !canvas.read(cx).has_waiting() {
                    review.applied = true;
                    kit::close_dialog(window, cx);
                }
                cx.notify();
            }),
        }
    }

    /// The canvas shows how it goes on.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.canvas.upgrade().is_none_or(|canvas| {
            let canvas = canvas.read(cx);
            !canvas.can_change(cx) || canvas.apply_unavailable(cx).is_some()
        }) || std::mem::replace(&mut self.applied, true)
        {
            return;
        }
        kit::close_dialog(window, cx);
        let _ = self.canvas.update(cx, |canvas, cx| canvas.apply(cx));
    }

    fn row(&self, index: usize, line: ReviewLine, enabled: bool, cx: &App) -> AnyElement {
        let mut actions = Vec::new();
        if let Some(draft) = line.draft {
            if line.conflict.is_some() {
                let canvas = self.canvas.clone();
                actions.push(
                    kit::action(
                        ("keep-mine", index),
                        words::KEEP_MY_DRAFT,
                        None,
                        enabled,
                        move |_, _, cx| {
                            let _ = canvas.update(cx, |canvas, cx| match draft {
                                ReviewDraft::Database(id) => canvas.keep_my_binding(id, cx),
                                ReviewDraft::Volume(line) => canvas.keep_my_volume(line, cx),
                                ReviewDraft::Address(id) => canvas.keep_my_address(id, cx),
                                ReviewDraft::Settings(id) => canvas.keep_my_settings(id, cx),
                                ReviewDraft::Removal(thing) => canvas.keep_my_removal(thing, cx),
                                _ => {}
                            });
                        },
                    )
                    .into_any_element(),
                );
            }
            let canvas = self.canvas.clone();
            actions.push(
                kit::review::quiet_button(
                    ("take-back-draft", index),
                    words::TAKE_BACK,
                    Some(words::take_back_one(&line.what)),
                    enabled,
                    move |_, _, cx| {
                        let _ = canvas.update(cx, |canvas, cx| canvas.take_back(draft, cx));
                    },
                )
                .into_any_element(),
            );
        }
        let texts = std::iter::once(line.what)
            .chain(line.conflict)
            .chain(line.reason)
            .collect();
        kit::review::change(index, texts, actions, cx).into_any_element()
    }

    fn footer(&self, review: &Entity<Self>, cx: &App) -> AnyElement {
        let enabled = self.canvas.upgrade().is_some_and(|canvas| {
            let canvas = canvas.read(cx);
            canvas.can_change(cx) && canvas.apply_unavailable(cx).is_none()
        });
        let apply = review.downgrade();
        let take_back = self.canvas.clone();
        kit::review::actions(
            kit::main_action(
                "apply",
                words::DEPLOY,
                enabled && !self.applied,
                move |_, window, cx| {
                    let _ = apply.update(cx, |review, cx| review.apply(window, cx));
                },
            )
            .into_any_element(),
            kit::button("not-yet", words::NOT_YET, |_, window, cx| {
                kit::close_dialog(window, cx);
            })
            .into_any_element(),
            kit::review::quiet_button(
                "take-back",
                words::TAKE_BACK_ALL,
                None,
                true,
                move |_, _, cx| {
                    let _ = take_back.update(cx, |canvas, cx| canvas.withdraw_all(cx));
                },
            )
            .into_any_element(),
            cx,
        )
        .into_any_element()
    }
}

impl Render for Review {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let canvas = self.canvas.upgrade();
        let (plan, unavailable) = canvas.map_or_else(Default::default, |canvas| {
            let canvas = canvas.read(cx);
            (canvas.plan(cx), canvas.apply_unavailable(cx))
        });
        let enabled = unavailable.is_none();
        let services = plan.into_iter().enumerate().map(|(index, group)| {
            let rows = group
                .changes
                .rows
                .into_iter()
                .enumerate()
                .map(|(index, line)| self.row(index, line, enabled, cx))
                .collect();
            kit::review::group(
                index,
                group.name,
                details::symbol(group.thing),
                group.changes.notes,
                rows,
                cx,
            )
        });
        kit::column("review-body", kit::Gap::Group)
            .children(services)
            .children(unavailable.map(|why| kit::note("lost", vec![why.into()], cx)))
    }
}
