//! The changes that wait on a canvas: they are drawn there, listed in words
//! before anything happens, and sent as one edit for each service.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use canaveral_sdk::{
    types::{Id, PermanentRouteConfigBackend, ServiceResource},
    Error, ErrorCode,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, WeakEntity, Window,
};

use super::{
    addresses::{self, AddressLink, Draft as AddressDraft, State as AddressState},
    attach,
    changes::{self, Change, Changes, Ends, Folder},
    details,
    links::{Bindings, State as BindingState},
    map::{Line, Map, Thing},
    progress::{Attempt, BlockProgress, Confirmation, Observation, WAIT_LIMIT},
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
    deployment: Option<Deployment>,
    outcome: Option<BTreeSet<ReviewDraft>>,
    names: BTreeMap<Thing, String>,
    pub(super) own_versions: BTreeMap<Thing, (u64, u64)>,
    pub(super) held_volumes: BTreeMap<Id, super::removals::VolumeHold>,
    own_removed: BTreeSet<Thing>,
    removed_names: BTreeSet<String>,
    /// The edit of each service that was sent.
    sent: BTreeMap<Id, MutationId>,
    /// The version that an edit gave a service, until the project was read
    /// again and has it.
    landed: BTreeMap<Id, Confirmation>,
    /// Why changes were dropped that are not possible any more.
    dropped: Vec<String>,
    /// What is kept of the changes on this computer, once that was read.
    kept: Option<Option<String>>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ReviewDraft {
    New(Id),
    Volume(Ends),
    Database(Id),
    Address(Id),
    Settings(u64),
    Removal(Thing),
}

/// Only Deploy creates this plan. A server answer or read may advance it.
/// A draft being drawn, edited or taken back cannot advance it.
struct Deployment {
    permit: Attempt<Send>,
    _deadline: Task<()>,
    check: Option<Task<()>>,
    planned: BTreeSet<ReviewDraft>,
    removals: BTreeMap<Thing, Vec<(Line, Release)>>,
    rereading: [bool; 2],
    waiting_machine: Option<Id>,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Send {
    New(Id),
    Service(Id),
    Binding(Id),
    Address(Id),
    Removal(Thing),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Release {
    Service(Id),
    Database(Id),
    Address(Id),
    Removal(Thing),
    None,
}

enum ReleaseState {
    Waiting,
    Confirmed,
    Refused,
}

struct ReviewLine {
    what: String,
    draft: Option<ReviewDraft>,
    conflict: Option<String>,
    reason: Option<String>,
    path: Option<String>,
    resolution: Option<String>,
}

impl ReviewLine {
    fn draft(what: String, draft: ReviewDraft) -> Self {
        Self {
            what,
            draft: Some(draft),
            conflict: None,
            reason: None,
            path: None,
            resolution: None,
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

    fn add_service_edit(&mut self, mut edit: ServiceEdit) {
        self.waiting.service_edits.retain(|_, earlier| {
            if earlier.edit.place == edit.place && !earlier.busy() {
                earlier.edit.recover_with(&mut edit);
                edit.supersede(&mut earlier.edit);
            }
            !earlier.edit.is_empty()
        });
        if edit.is_empty() {
            return;
        }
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
            .is_none_or(|draft| matches!(draft.state, EditState::Sent))
        {
            return;
        }
        let draft = self
            .waiting
            .service_edits
            .remove(&id)
            .expect("a waiting edit");
        self.no_longer_attempted(ReviewDraft::Settings(id));
        self.disarm_release(Release::Service(draft.edit.place.2), cx);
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
                if matches!(draft.state, EditState::Sent) || draft.edit.incomplete() {
                    return None;
                }
                let Some(spec) = things.specs.get(&draft.edit.place.2) else {
                    return Some((
                        id,
                        Some(EditState::Failed(words::NOTHING_TO_CHANGE.into())),
                        None,
                    ));
                };
                let wanted = draft.edit.same(spec);
                if let EditState::Reading(read) = draft.state {
                    let current = things
                        .services
                        .iter()
                        .find(|one| one.id == draft.edit.place.2)
                        .map(|one| one.version);
                    return match read.receipt.observe(current, wanted) {
                        Observation::Wait => None,
                        Observation::Seen => Some((id, None, None)),
                        Observation::Conflict => {
                            Some((id, Some(EditState::Conflict), Some(spec.clone())))
                        }
                        Observation::Dropped => Some((
                            id,
                            Some(EditState::Failed(words::NOTHING_TO_CHANGE.into())),
                            None,
                        )),
                    };
                }
                if wanted {
                    Some((id, None, None))
                } else if draft.edit.conflicts(spec) {
                    Some((id, Some(EditState::Conflict), None))
                } else {
                    None
                }
            })
            .collect();
        for (id, state, undone) in changes {
            if let Some(state) = state {
                let draft = self.waiting.service_edits.get_mut(&id).unwrap();
                if let Some(spec) = undone {
                    draft.edit.confirm_was_undone(&spec);
                }
                draft.state = state;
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
        self.release_taken_back(Thing::Service(line.0), cx);
        self.no_longer_attempted(ReviewDraft::Volume(line));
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

    pub(super) fn block_progress(&self) -> BTreeMap<Thing, BlockProgress> {
        use BlockProgress::{Applying, Choice, Draft, Failed, Machine};

        let mut blocks = BTreeMap::new();
        let mut mark = |thing: Thing, progress: BlockProgress| {
            blocks
                .entry(thing)
                .and_modify(|previous| *previous = progress.max(*previous))
                .or_insert(progress);
        };
        for (service, progress) in self
            .waiting
            .changes
            .block_progress()
            .chain(self.adding.block_progress())
        {
            let expired = self
                .waiting
                .landed
                .get(&service)
                .is_some_and(|read| read.expired);
            let progress = if progress == Applying && expired {
                Failed
            } else {
                progress
            };
            mark(Thing::Service(service), progress);
        }
        for draft in self.waiting.bindings.drafts.values() {
            let progress = match draft.state {
                BindingState::Waiting => Draft,
                BindingState::Sent(..) => Applying,
                BindingState::Reading(read) => BlockProgress::reading(read),
                BindingState::Failed(_) => Failed,
                BindingState::Conflict(_) => Choice,
            };
            mark(Thing::Database(draft.binding.database), progress);
        }
        for draft in self.waiting.service_edits.values() {
            let progress = match draft.state {
                EditState::Draft if draft.edit.incomplete() => Choice,
                EditState::Draft => Draft,
                EditState::Sent => Applying,
                EditState::Reading(read) => BlockProgress::reading(read),
                EditState::Failed(_) => Failed,
                EditState::Conflict => Choice,
            };
            mark(Thing::Service(draft.edit.place.2), progress);
        }
        for (&address, draft) in &self.waiting.addresses {
            let progress = match draft.state {
                AddressState::Draft => Draft,
                AddressState::Sent(..) => Applying,
                AddressState::Reading(read) => BlockProgress::reading(read),
                AddressState::Failed(_) => Failed,
                AddressState::Conflict(_) => Choice,
            };
            mark(Thing::Route(address), progress);
        }
        for (&thing, draft) in &self.waiting.removals {
            let progress = match draft.state {
                RemovalState::Draft => Draft,
                RemovalState::Sent(_) | RemovalState::Reading | RemovalState::Removing => Applying,
                RemovalState::Held => Machine,
                RemovalState::Failed(_) => Failed,
                RemovalState::Conflict => Choice,
            };
            mark(thing, progress);
        }
        blocks
    }

    /// Takes every change back that is not on its way.
    fn withdraw_all(&mut self, cx: &mut Context<Self>) {
        self.cancel_deploy(cx);
        self.waiting.outcome = None;
        self.waiting.dropped.clear();
        let removals: Vec<_> = self.waiting.removals.keys().copied().collect();
        for thing in removals {
            self.take_back_removal(thing, cx);
        }
        let planned: Vec<_> = self.adding.added().collect();
        for service in &planned {
            self.adding.take_back(*service);
        }
        if !planned.is_empty() {
            self.draw(cx);
        }
        for service in self.waiting.changes.services() {
            if self.waiting.sent.contains_key(&service)
                || self.waiting.landed.contains_key(&service)
            {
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
        let addresses: Vec<_> = self.waiting.addresses.keys().copied().collect();
        for address in addresses {
            self.take_back_address(address, cx);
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
            let state = if super::progress::own_removal(place, removal.thing, cx)
                && self.removal_is_reported(removal.thing)
            {
                RemovalState::Removing
            } else {
                RemovalState::Draft
            };
            self.waiting
                .removals
                .insert(removal.thing, RemovalDraft { removal, state });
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
        self.waiting.names.extend(
            map.blocks
                .iter()
                .map(|(&thing, block)| (thing, block.label.clone())),
        );
        self.follow_bindings(cx);
        self.follow_addresses(cx);
        self.follow_service_edits();
        self.draw_service_links(map, cx);
        self.follow_removals(cx);
        let mut over: Vec<_> = Vec::new();
        let mut applied = false;
        for (service, read) in self.waiting.landed.clone() {
            let version = self.service_of(service).map(|service| service.version);
            if read.receipt.observe(version, true) == Observation::Wait {
                continue;
            }
            self.waiting.landed.remove(&service);
            for (line, change) in self
                .waiting
                .changes
                .all()
                .into_iter()
                .filter(|(line, _)| line.0 == service && self.waiting.changes.saving(*line))
                .collect::<Vec<_>>()
            {
                let wanted = match change {
                    Change::Attach(folder) => self.volume_mount(line) == Some(folder),
                    Change::Detach => !map.lines.contains(&provider::line(line)),
                };
                if wanted {
                    self.waiting.changes.remove(line);
                    applied = true;
                } else {
                    self.waiting
                        .changes
                        .mark_conflict(line, words::DRAFT_CONFLICT.into());
                }
                over.push(line);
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
            if done && !changes.saving(*line) && changes.conflict(*line).is_none() {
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
        self.thing_name(Thing::Service(service))
    }

    pub(super) fn thing_name(&self, thing: Thing) -> String {
        let current = match thing {
            Thing::Service(id) => self
                .service_of(id)
                .map(|service| service.spec.name.as_str())
                .or_else(|| self.adding.name(id)),
            _ => None,
        };
        current
            .or_else(|| self.waiting.names.get(&thing).map(String::as_str))
            .map(str::to_owned)
            .unwrap_or_else(|| words::what(thing).into())
    }

    fn issue(&self, thing: Thing, why: &str) -> String {
        match self.named_issue(thing, why) {
            (Some(name), why) => format!("{name}: {why}"),
            (None, why) => why,
        }
    }

    /// The reason of an issue, with the name of its thing unless the reason
    /// starts with that.
    fn named_issue(&self, thing: Thing, why: &str) -> (Option<String>, String) {
        let why = match why {
            "Earlier work on this resource has not finished." => words::EARLIER_WORK_PENDING,
            _ => why,
        };
        let name = self.thing_name(thing);
        let named = why
            .strip_prefix(&name)
            .is_some_and(|tail| tail.starts_with([' ', ':']));
        ((!named).then_some(name), why.into())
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

    fn requests_out(&self) -> bool {
        !self.waiting.sent.is_empty()
            || self
                .waiting
                .bindings
                .drafts
                .values()
                .any(|draft| matches!(draft.state, BindingState::Sent(..)))
            || self
                .waiting
                .addresses
                .values()
                .any(|draft| matches!(draft.state, AddressState::Sent(..)))
            || self
                .waiting
                .removals
                .values()
                .any(|draft| matches!(draft.state, RemovalState::Sent(_)))
    }

    fn can_deploy(&self, cx: &App) -> bool {
        self.waiting.deployment.is_none()
            && !self.requests_out()
            && self.can_change(cx)
            && self.apply_unavailable(cx).is_none()
            && self.drafts().any(|draft| match draft {
                ReviewDraft::Removal(thing) => self.waiting.removals[&thing].can_take_back(),
                _ => true,
            })
    }

    fn deploy_label(&self) -> &'static str {
        if let Some(planned) = &self.waiting.outcome {
            if self.drafts().any(|draft| planned.contains(&draft)) {
                return words::DEPLOY_AGAIN;
            }
        }
        words::DEPLOY
    }

    /// Sends each planned service and one edit for each of the others.
    fn apply(&mut self, cx: &mut Context<Self>) {
        if !self.can_deploy(cx) {
            return;
        }
        self.waiting.dropped.clear();
        self.waiting.outcome = None;
        self.waiting.removed_names.clear();
        self.follow_service_edits();
        let planned: BTreeSet<_> = self.drafts().filter(|draft| !self.paused(*draft)).collect();
        let permit = Attempt::new(planned.iter().map(|&draft| self.request_for(draft)));
        let removals = self.plan_removals(cx);
        let deadline = Self::deploy_deadline(cx);
        self.waiting.deployment = Some(Deployment {
            permit,
            _deadline: deadline,
            check: None,
            planned,
            removals,
            rereading: [false; 2],
            waiting_machine: None,
        });
        for id in self.adding.added().collect::<Vec<_>>() {
            if !self.waiting.sent.contains_key(&id) && self.start_request(Send::New(id), cx) {
                self.make(id, cx);
            }
        }
        let mut services = self.waiting.changes.ready_services();
        services.extend(
            self.waiting
                .service_edits
                .values()
                .filter(|draft| draft.ready())
                .map(|draft| draft.edit.place.2),
        );
        for service in services {
            if self.removing(Thing::Service(service)) {
                continue;
            }
            let on_its_way = self.waiting.sent.contains_key(&service)
                || self.waiting.landed.contains_key(&service);
            if on_its_way {
                continue;
            }
            let volumes: BTreeSet<_> = self
                .waiting
                .changes
                .sendable(service)
                .filter(|(volume, change)| self.mount_can_deploy(*volume, change))
                .map(|(volume, _)| volume)
                .collect();
            let settings = self
                .waiting
                .service_edits
                .values()
                .any(|draft| draft.edit.place.2 == service && draft.ready());
            if volumes.is_empty() && !settings {
                continue;
            }
            if !self.start_request(Send::Service(service), cx) {
                continue;
            }
            let before = self
                .service_of(service)
                .map_or(0, |service| service.version);
            match self.send_service(service, &volumes, cx) {
                Ok(id) => {
                    self.track_receipt(id, Thing::Service(service), before, false, cx);
                    self.waiting.sent.insert(service, id);
                    self.waiting
                        .own_versions
                        .insert(Thing::Service(service), (before, before));
                    self.waiting
                        .changes
                        .send(service, |volume| volumes.contains(&volume));
                    for draft in self
                        .waiting
                        .service_edits
                        .values_mut()
                        .filter(|draft| draft.edit.place.2 == service)
                    {
                        if draft.ready() {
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
        self.deploy_bindings();
        self.deploy_addresses(cx);
        self.advance_deploy(cx);
        cx.notify();
    }

    fn mount_can_deploy(&self, volume: Id, change: &Change) -> bool {
        matches!(change, Change::Detach) || !self.removing(Thing::Volume(volume))
    }

    fn send_service(
        &mut self,
        service: Id,
        volumes: &BTreeSet<Id>,
        cx: &mut Context<Self>,
    ) -> Result<MutationId, Wording> {
        let gone = || words::refused(&Refusal::new(words::NOTHING_TO_CHANGE));
        let resource = self.service_of(service).ok_or_else(gone)?;
        let things = self.known_things().ok_or_else(gone)?;
        let spec = things.specs.get(&service).ok_or_else(gone)?.clone();
        let version = api::Revision::of(resource.version, serde_json::json!(resource), Some(&spec));
        // One that was taken back may have made room for another.
        let waiting = &self.waiting.changes;
        for (_, change) in waiting
            .sendable(service)
            .filter(|(volume, _)| volumes.contains(volume))
        {
            if let Some(why) = self.bad_folder(service, change, waiting) {
                return Err(words::refused(&why));
            }
        }
        if !volumes.is_empty() {
            if let Some(why) = self.misplaced(service, None) {
                return Err(words::refused(&Refusal::new(why)));
            }
        }
        let handed = self.on_blocks(cx, |blocks, canvas| blocks.submit(service, volumes, canvas));
        handed
            .unwrap_or(Ok(()))
            .map_err(|why| words::refused(&why))?;
        let changes = self
            .waiting
            .changes
            .sendable(service)
            .filter(|(volume, _)| volumes.contains(volume));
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
            .filter(|draft| draft.edit.place.2 == service && draft.ready())
            .map(|draft| &draft.edit)
            .collect();
        // A named canvas connection can refine a variable changed in its form.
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
        self.disarm_release(Release::Service(service), cx);
        for draft in self
            .waiting
            .service_edits
            .values_mut()
            .filter(|draft| draft.edit.place.2 == service)
        {
            if !draft.edit.incomplete() && !matches!(draft.state, EditState::Conflict) {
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
        let mut unknown =
            self.settle_bindings(cx) | self.settle_addresses(cx) | self.settle_removals(cx);
        let mutations = Mutations::global(cx);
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
            let result = mutations.read(cx).state(id).cloned();
            super::progress::arrived(id, result.as_ref(), cx);
            mutations.update(cx, |mutations, _| mutations.forget(id));
            match outcome {
                Ok(version) => {
                    if let Some((before, written)) =
                        self.waiting.own_versions.get_mut(&Thing::Service(service))
                    {
                        *written = version.max(before.saturating_add(1));
                    }
                    let version = self
                        .waiting
                        .own_versions
                        .get(&Thing::Service(service))
                        .map_or(version, |(_, written)| *written);
                    let active = self.waiting.deployment.is_some();
                    if active
                        || self
                            .waiting
                            .changes
                            .lines(service)
                            .into_iter()
                            .any(|line| self.waiting.changes.saving(line))
                    {
                        self.waiting
                            .landed
                            .insert(service, Confirmation::new(version, active));
                    }
                    for draft in self
                        .waiting
                        .service_edits
                        .values_mut()
                        .filter(|draft| draft.edit.place.2 == service)
                    {
                        if matches!(draft.state, EditState::Sent) {
                            draft.state = EditState::Reading(Confirmation::new(version, active));
                        }
                    }
                }
                Err(why) => self.failed(service, &why, cx),
            }
            cx.notify();
        }
        if unknown {
            // What was made after all shows then, and does not wait any more.
            if let Some(deploy) = &mut self.waiting.deployment {
                deploy.rereading = [true, true];
            }
            self.things()
                .clone()
                .update(cx, |things, cx| things.reload(cx));
            let (organisation, project) = self.project_place();
            api::live::reload_databases(organisation, project, cx);
        }
        self.advance_deploy(cx);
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
            if self.during_deploy() {
                self.adding.made(service, cx);
            } else {
                self.adding.lose(service, false, cx);
            }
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
        Mutations::global(cx).update(cx, |mutations, cx| {
            for id in waiting.sent.into_values() {
                if !super::progress::abandon(id, cx) {
                    mutations.let_go(id);
                }
            }
            for draft in waiting.bindings.drafts.into_values() {
                if let BindingState::Sent(id, _) = draft.state {
                    if !super::progress::abandon(id, cx) {
                        mutations.let_go(id);
                    }
                }
            }
            for draft in waiting.addresses.into_values() {
                if let AddressState::Sent(id, _) = draft.state {
                    if !super::progress::abandon(id, cx) {
                        mutations.let_go(id);
                    }
                }
            }
            for draft in waiting.removals.into_values() {
                if let RemovalState::Sent(id) = draft.state {
                    if !super::progress::abandon(id, cx) {
                        mutations.let_go(id);
                    }
                }
            }
        });
    }

    fn request_for(&self, draft: ReviewDraft) -> Send {
        match draft {
            ReviewDraft::New(id) => Send::New(id),
            ReviewDraft::Volume((id, _)) => Send::Service(id),
            ReviewDraft::Settings(id) => {
                Send::Service(self.waiting.service_edits[&id].edit.place.2)
            }
            ReviewDraft::Database(id) => Send::Binding(id),
            ReviewDraft::Address(id) => Send::Address(id),
            ReviewDraft::Removal(thing) => Send::Removal(thing),
        }
    }

    fn deploy_deadline(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |canvas, cx| {
            cx.background_executor().timer(WAIT_LIMIT).await;
            let _ = canvas.update(cx, |canvas, cx| canvas.expire_deploy(true, cx));
        })
    }

    pub(super) fn start_request(&mut self, step: Send, cx: &mut Context<Self>) -> bool {
        let Some(deploy) = &mut self.waiting.deployment else {
            return false;
        };
        if !deploy.permit.start(&step) {
            return false;
        }
        // A newly authorized step gets its own wait, even late in a chain.
        deploy._deadline = Self::deploy_deadline(cx);
        true
    }

    pub(super) fn track_receipt(
        &self,
        id: MutationId,
        thing: Thing,
        before: u64,
        deletion: bool,
        cx: &mut Context<Self>,
    ) {
        super::progress::track(
            id,
            self.project_place(),
            thing,
            before,
            deletion,
            cx.weak_entity(),
            cx,
        );
    }

    pub(super) fn during_deploy(&self) -> bool {
        self.waiting.deployment.is_some()
    }

    pub(super) fn service_request_in_flight(&self, id: Id) -> bool {
        self.waiting.sent.contains_key(&id)
    }

    pub(super) fn removal_requirements(&self, thing: Thing, cx: &App) -> Vec<String> {
        let map = self.deploy_map(cx);
        map.lines
            .into_iter()
            .filter(|&line| self.release_for(thing, line) == Some(Release::None))
            .map(|line| {
                let name = self.thing_name(thing);
                let user = self.thing_name(if line.from == thing {
                    line.to
                } else {
                    line.from
                });
                words::remove_first(thing, line.from, line.to, &name, &user)
            })
            .collect()
    }

    pub(super) fn removal_was_sent(&mut self, thing: Thing) {
        self.waiting.own_removed.insert(thing);
    }

    pub(super) fn removal_was_refused(&mut self, thing: Thing) {
        self.waiting.own_removed.remove(&thing);
    }

    pub(super) fn removed_by_us(&mut self, thing: Thing, cx: &mut Context<Self>) {
        if !self.waiting.own_removed.remove(&thing)
            && !super::progress::own_removal(self.project_place(), thing, cx)
        {
            return;
        }
        self.waiting.removed_names.insert(self.thing_name(thing));
        let affected = |draft| match draft {
            ReviewDraft::Settings(id) => {
                thing == Thing::Service(self.waiting.service_edits[&id].edit.place.2)
            }
            ReviewDraft::Volume((service, volume)) => {
                thing == Thing::Service(service) || thing == Thing::Volume(volume)
            }
            ReviewDraft::Address(id) => {
                thing == Thing::Route(id)
                    || thing == Thing::Service(self.waiting.addresses[&id].link.destination().0)
            }
            ReviewDraft::Database(id) => {
                let binding = self.waiting.bindings.drafts[&id].binding;
                thing == Thing::Database(id)
                    || binding
                        .service
                        .is_some_and(|id| thing == Thing::Service(id))
            }
            _ => false,
        };
        let gone: Vec<_> = self.drafts().filter(|&draft| affected(draft)).collect();
        for draft in gone {
            // The refreshed canvas already has no real line to this resource.
            match draft {
                ReviewDraft::Settings(id) => {
                    self.waiting.service_edits.remove(&id);
                }
                ReviewDraft::Volume(line) => self.waiting.changes.remove(line),
                ReviewDraft::Address(id) => {
                    self.waiting.addresses.remove(&id);
                }
                ReviewDraft::Database(id) => self.waiting.bindings.remove(id),
                _ => {}
            }
        }
        cx.notify();
    }

    fn expire_deploy(&mut self, deadline: bool, cx: &mut Context<Self>) {
        let Some(deploy) = self.waiting.deployment.take() else {
            return;
        };
        // This is the deadline task itself. Let it return normally.
        if deadline {
            deploy._deadline.detach();
        }
        self.waiting.outcome = Some(deploy.planned);
        self.waiting.bindings.disarm();
        for (thing, draft) in &mut self.waiting.removals {
            if matches!(draft.state, RemovalState::Reading) {
                draft.state = RemovalState::Removing;
            } else if matches!(draft.state, RemovalState::Held) {
                draft.state = RemovalState::Failed(words::STILL_HELD.into());
            } else if deploy.removals.contains_key(thing)
                && matches!(draft.state, RemovalState::Draft)
            {
                draft.state = RemovalState::Failed(words::READ_NOT_SEEN.into());
            }
        }
        for read in self.waiting.landed.values_mut() {
            read.expired = true;
        }
        for draft in self.waiting.service_edits.values_mut() {
            if let EditState::Reading(read) = &mut draft.state {
                read.expired = true;
            }
        }
        for draft in self.waiting.bindings.drafts.values_mut() {
            if let BindingState::Reading(read) = &mut draft.state {
                read.expired = true;
            }
        }
        for draft in self.waiting.addresses.values_mut() {
            if let AddressState::Reading(read) = &mut draft.state {
                read.expired = true;
            }
        }
        self.adding.expire(cx);
        self.draw(cx);
    }

    fn drafts(&self) -> impl Iterator<Item = ReviewDraft> + '_ {
        let changes = &self.waiting.changes;
        self.adding
            .added()
            .map(ReviewDraft::New)
            .chain(
                changes
                    .services()
                    .into_iter()
                    .flat_map(|service| changes.lines(service))
                    .map(ReviewDraft::Volume),
            )
            .chain(
                self.waiting
                    .bindings
                    .drafts
                    .keys()
                    .copied()
                    .map(ReviewDraft::Database),
            )
            .chain(
                self.waiting
                    .addresses
                    .keys()
                    .copied()
                    .map(ReviewDraft::Address),
            )
            .chain(
                self.waiting
                    .service_edits
                    .keys()
                    .copied()
                    .map(ReviewDraft::Settings),
            )
            .chain(
                self.waiting
                    .removals
                    .keys()
                    .copied()
                    .map(ReviewDraft::Removal),
            )
    }

    pub(super) fn removing(&self, thing: Thing) -> bool {
        self.waiting.removals.contains_key(&thing)
    }

    fn paused(&self, draft: ReviewDraft) -> bool {
        let own = match draft {
            ReviewDraft::New(id) => Thing::Service(id),
            ReviewDraft::Volume((service, volume)) => {
                return self.removing(Thing::Service(service))
                    || self
                        .waiting
                        .changes
                        .of(service)
                        .into_iter()
                        .any(|(id, change)| {
                            id == volume && !self.mount_can_deploy(volume, change)
                        });
            }
            ReviewDraft::Settings(id) => {
                Thing::Service(self.waiting.service_edits[&id].edit.place.2)
            }
            ReviewDraft::Address(id) => {
                return self.removing(Thing::Route(id))
                    || self.removing(Thing::Service(
                        self.waiting.addresses[&id].link.destination().0,
                    ));
            }
            ReviewDraft::Database(id) => {
                let binding = self.waiting.bindings.drafts[&id].binding;
                if binding.removes() {
                    return false;
                }
                return self.removing(Thing::Database(id))
                    || binding
                        .service
                        .is_some_and(|id| self.removing(Thing::Service(id)));
            }
            ReviewDraft::Removal(_) => return false,
        };
        self.removing(own)
    }

    /// The same rule holds for every removal: each live use needs a
    /// confirmed change to release it. A database's binding is a use of
    /// either endpoint. Other lines point from the user to what it uses.
    fn release_for(&self, thing: Thing, line: Line) -> Option<Release> {
        if let (Thing::Service(service), Thing::Database(database)) = (line.from, line.to) {
            if thing == line.from || thing == line.to {
                let binding = self
                    .waiting
                    .bindings
                    .drafts
                    .get(&database)
                    .map(|draft| draft.binding);
                return Some(match binding {
                    Some(binding)
                        if binding.before == Some(service)
                            && binding.service != Some(service)
                            && !self.paused(ReviewDraft::Database(database)) =>
                    {
                        Release::Database(database)
                    }
                    _ if thing == line.from && self.removing(line.to) => Release::Removal(line.to),
                    _ => Release::None,
                });
            }
        }
        if line.to != thing {
            return None;
        }
        Some(if self.removing(line.from) {
            Release::Removal(line.from)
        } else {
            match (line.from, thing) {
                (Thing::Service(service), Thing::Volume(volume)) => self
                    .waiting
                    .changes
                    .of(service)
                    .into_iter()
                    .find(|(id, change)| *id == volume && **change == Change::Detach)
                    .map_or(Release::None, |_| Release::Service(service)),
                (Thing::Service(service), _) if self.service_will_let_go(service, thing) => {
                    Release::Service(service)
                }
                (Thing::Route(address), Thing::Service(service))
                    if self
                        .waiting
                        .addresses
                        .get(&address)
                        .is_some_and(|draft| draft.link.destination().0 != service) =>
                {
                    Release::Address(address)
                }
                _ => Release::None,
            }
        })
    }

    fn service_will_let_go(&self, service: Id, thing: Thing) -> bool {
        let Some(mut spec) = self
            .known_things()
            .and_then(|things| things.specs.get(&service))
            .cloned()
        else {
            return false;
        };
        let mut edits: Vec<_> = self
            .waiting
            .service_edits
            .values()
            .filter(|draft| draft.edit.place.2 == service)
            .collect();
        edits.sort_by_key(|draft| draft.edit.link.is_some());
        if edits.is_empty()
            || edits
                .iter()
                .any(|draft| draft.edit.apply(&mut spec).is_none())
        {
            return false;
        }
        let Some(containers) = spec
            .pointer("/workload/config/containers")
            .and_then(serde_json::Value::as_array)
        else {
            return false;
        };
        match thing {
            Thing::Service(id) => {
                let Some(target) = self.service_of(id) else {
                    return false;
                };
                let name = &target.spec.name;
                !containers
                    .iter()
                    .flat_map(|container| container["environment"].as_array().into_iter().flatten())
                    .filter_map(|setting| setting["value"].as_str())
                    .any(|value| super::service_links::service_name(value) == Some(name))
            }
            Thing::Secret(id) => {
                let id = id.to_string();
                !containers
                    .iter()
                    .flat_map(|container| container["secrets"].as_array().into_iter().flatten())
                    .any(|secret| secret["id"] == id)
            }
            _ => false,
        }
    }

    fn deploy_map(&self, cx: &App) -> Map {
        let mut map = self.map(cx);
        map.lines.extend(
            self.databases()
                .into_iter()
                .flatten()
                .filter_map(|database| {
                    Some(Line {
                        from: Thing::Service(database.service_id?),
                        to: Thing::Database(database.id),
                    })
                }),
        );
        if let Some(things) = self.known_things() {
            map.lines.extend(things.routes.iter().filter_map(|route| {
                let PermanentRouteConfigBackend::Service(to) = &route.spec.workload.config.backend
                else {
                    return None;
                };
                Some(Line {
                    from: Thing::Route(route.id),
                    to: Thing::Service(to.service_id),
                })
            }));
        }
        map
    }

    pub(super) fn uses_will_be_released(&self, thing: Thing, cx: &App) -> bool {
        let map = self.deploy_map(cx);
        let mut releases = map
            .lines
            .into_iter()
            .filter_map(|line| self.release_for(thing, line));
        releases.next().is_some_and(|first| first != Release::None)
            && releases.all(|release| release != Release::None)
    }

    fn plan_removals(&self, cx: &App) -> BTreeMap<Thing, Vec<(Line, Release)>> {
        let map = self.deploy_map(cx);
        let mut removals = BTreeMap::new();
        for (&thing, draft) in &self.waiting.removals {
            if matches!(draft.state, RemovalState::Draft | RemovalState::Failed(_)) {
                let releases = map
                    .lines
                    .iter()
                    .filter_map(|&line| Some((line, self.release_for(thing, line)?)))
                    .collect();
                removals.insert(thing, releases);
            }
        }
        removals
    }

    fn release_state(&self, release: Release, line: Line, map: &Map) -> ReleaseState {
        let state = match release {
            Release::Service(service) => {
                if self.waiting.sent.contains_key(&service)
                    || self.waiting.landed.contains_key(&service)
                {
                    return ReleaseState::Waiting;
                }
                self.waiting.changes.failure(service).or_else(|| {
                    self.waiting
                        .service_edits
                        .values()
                        .filter(|draft| draft.edit.place.2 == service)
                        .find_map(|draft| match &draft.state {
                            EditState::Failed(why) => Some(why.as_str()),
                            _ => None,
                        })
                })
            }
            Release::Database(id) => match self.waiting.bindings.drafts.get(&id) {
                Some(draft) if draft.busy() || self.waiting.bindings.armed(id) => {
                    return ReleaseState::Waiting
                }
                Some(draft) => match &draft.state {
                    BindingState::Failed(why) => Some(why.as_str()),
                    _ => None,
                },
                None => None,
            },
            Release::Address(id) => match self.waiting.addresses.get(&id) {
                Some(draft) if draft.busy() => return ReleaseState::Waiting,
                Some(draft) => match &draft.state {
                    AddressState::Failed(why) => Some(why.as_str()),
                    _ => None,
                },
                None => None,
            },
            Release::Removal(thing) => match self.waiting.removals.get(&thing) {
                Some(draft)
                    if draft.busy()
                        || self
                            .waiting
                            .deployment
                            .as_ref()
                            .is_some_and(|deploy| deploy.removals.contains_key(&thing)) =>
                {
                    return ReleaseState::Waiting
                }
                Some(draft) => match &draft.state {
                    RemovalState::Failed(why) => Some(why.as_str()),
                    _ => None,
                },
                None => None,
            },
            Release::None => None,
        };
        match state {
            Some(_) => ReleaseState::Refused,
            None if map.lines.contains(&line) => ReleaseState::Refused,
            None => ReleaseState::Confirmed,
        }
    }

    fn blocked_removal(&mut self, thing: Thing, line: Line) {
        let user = if line.from == thing {
            line.to
        } else {
            line.from
        };
        let reason = if matches!(
            (line.from, line.to),
            (Thing::Service(_), Thing::Database(_))
        ) {
            words::removal_connected(&self.thing_name(thing), &self.thing_name(user))
        } else {
            words::removal_stays(&self.thing_name(thing), &self.thing_name(user))
        };
        if let Some(draft) = self
            .waiting
            .removals
            .get_mut(&thing)
            .filter(|draft| !draft.busy())
        {
            draft.state = RemovalState::Failed(reason);
        }
    }

    fn disarm_release(&mut self, release: Release, cx: &mut Context<Self>) {
        let Some(deploy) = &mut self.waiting.deployment else {
            return;
        };
        let mut blocked = Vec::new();
        deploy.removals.retain(|thing, uses| {
            if let Some((line, _)) = uses.iter().find(|(_, step)| *step == release) {
                blocked.push((*thing, *line));
                false
            } else {
                true
            }
        });
        for (thing, line) in blocked {
            self.blocked_removal(thing, line);
        }
        cx.notify();
    }

    pub(super) fn release_taken_back(&mut self, thing: Thing, cx: &mut Context<Self>) {
        let step = match thing {
            Thing::Database(id) => {
                self.no_longer_attempted(ReviewDraft::Database(id));
                Release::Database(id)
            }
            Thing::Route(id) => {
                self.no_longer_attempted(ReviewDraft::Address(id));
                Release::Address(id)
            }
            Thing::Service(id) => Release::Service(id),
            _ => return,
        };
        self.disarm_release(step, cx);
    }

    pub(super) fn release_failed(&mut self, thing: Thing, cx: &mut Context<Self>) {
        let step = match thing {
            Thing::Database(id) => Release::Database(id),
            Thing::Route(id) => Release::Address(id),
            _ => return,
        };
        self.disarm_release(step, cx);
    }

    pub(super) fn removal_failed(&mut self, thing: Thing, cx: &mut Context<Self>) {
        self.disarm_release(Release::Removal(thing), cx);
    }

    pub(super) fn removal_taken_back(&mut self, thing: Thing, cx: &mut Context<Self>) {
        self.no_longer_attempted(ReviewDraft::Removal(thing));
        if let Some(deploy) = &mut self.waiting.deployment {
            deploy.removals.remove(&thing);
            deploy.permit.discard(&Send::Removal(thing));
            if deploy
                .waiting_machine
                .is_some_and(|id| thing == Thing::Volume(id))
            {
                deploy.waiting_machine = None;
            }
        }
        self.disarm_release(Release::Removal(thing), cx);
    }

    pub(super) fn cancel_deploy(&mut self, cx: &mut Context<Self>) {
        self.expire_deploy(false, cx);
        self.waiting.bindings.disarm();
    }

    fn no_longer_attempted(&mut self, draft: ReviewDraft) {
        if let Some(deploy) = &mut self.waiting.deployment {
            deploy.planned.remove(&draft);
            let request = match draft {
                ReviewDraft::New(id) => Some(Send::New(id)),
                ReviewDraft::Database(id) => Some(Send::Binding(id)),
                ReviewDraft::Address(id) => Some(Send::Address(id)),
                ReviewDraft::Removal(thing) => Some(Send::Removal(thing)),
                _ => None,
            };
            if let Some(request) = request {
                deploy.permit.discard(&request);
            }
        }
        if let Some(outcome) = &mut self.waiting.outcome {
            outcome.remove(&draft);
        }
    }

    pub(super) fn deploy_read(&mut self, databases: bool, cx: &mut Context<Self>) {
        if let Some(deploy) = &mut self.waiting.deployment {
            deploy.rereading[usize::from(databases)] = false;
        }
        self.advance_deploy(cx);
    }

    fn ready_cycles(&self, deploy: &Deployment, map: &Map) -> Vec<BTreeSet<Thing>> {
        let graph: BTreeMap<_, _> = deploy
            .removals
            .iter()
            .filter(|(thing, _)| matches!(thing, Thing::Service(_)))
            .map(|(&thing, uses)| {
                let edges = uses
                    .iter()
                    .filter_map(|&(_, release)| match release {
                        Release::Removal(user @ Thing::Service(_)) => Some(user),
                        _ => None,
                    })
                    .collect();
                (thing, edges)
            })
            .collect();
        super::progress::cycles(&graph)
            .into_iter()
            .filter(|group| {
                group.iter().all(|thing| {
                    let Some(draft) = self.waiting.removals.get(thing) else {
                        return false;
                    };
                    if matches!(draft.state, RemovalState::Conflict) {
                        return false;
                    }
                    let uses = &deploy.removals[thing];
                    uses.iter().all(|&(line, release)| {
                        matches!(release, Release::Removal(user) if group.contains(&user))
                            || matches!(
                                self.release_state(release, line, map),
                                ReleaseState::Confirmed
                            )
                    }) && !map.lines.iter().any(|&line| {
                        self.release_for(*thing, line).is_some()
                            && !uses.iter().any(|(old, _)| *old == line)
                    })
                })
            })
            .collect()
    }

    /// An API response can complete an earlier step. Only a read that sees its
    /// effect can release a removal. The plan is cleared at the end of Deploy.
    pub(super) fn advance_deploy(&mut self, cx: &mut Context<Self>) {
        if self.waiting.deployment.is_none() {
            return;
        }
        if !self.can_change(cx) {
            self.cancel_deploy(cx);
            return;
        }
        if !self.is_lost() {
            self.continue_bindings(cx);
            let map = self.deploy_map(cx);
            let mut ready = Vec::new();
            let mut refused = Vec::new();
            let mut held = Vec::new();
            let deploy = self.waiting.deployment.as_ref().unwrap();
            let ready_cycles = self.ready_cycles(deploy, &map);
            for (&thing, uses) in &deploy.removals {
                if let Some(draft) = self.waiting.removals.get(&thing) {
                    if matches!(draft.state, RemovalState::Conflict) {
                        ready.push((thing, false));
                        continue;
                    }
                    if matches!(
                        thing,
                        Thing::Database(_) | Thing::Volume(_) | Thing::Service(_)
                    ) && !self.databases_current(cx)
                    {
                        continue;
                    }
                    let mut waiting = false;
                    for &(line, release) in uses {
                        if matches!(release, Release::Removal(user) if ready_cycles.iter()
                            .any(|group| group.contains(&thing) && group.contains(&user)))
                        {
                            continue;
                        }
                        match self.release_state(release, line, &map) {
                            ReleaseState::Confirmed => {}
                            ReleaseState::Waiting => waiting = true,
                            ReleaseState::Refused => {
                                refused.push((thing, line));
                                waiting = true;
                                break;
                            }
                        }
                    }
                    // A new connection can have arrived while another step was on its way.
                    if !waiting {
                        let new_use = map.lines.iter().copied().find(|&line| {
                            self.release_for(thing, line).is_some()
                                && !uses.iter().any(|(old, _)| *old == line)
                        });
                        if let Some(line) = new_use {
                            refused.push((thing, line));
                        } else if self.volume_still_held(thing) {
                            held.push(thing);
                        } else {
                            ready.push((thing, true));
                        }
                    }
                } else {
                    ready.push((thing, false));
                }
            }
            for (thing, line) in refused {
                self.waiting
                    .deployment
                    .as_mut()
                    .unwrap()
                    .removals
                    .remove(&thing);
                self.blocked_removal(thing, line);
            }
            let deploy = self.waiting.deployment.as_mut().unwrap();
            deploy.waiting_machine = held.iter().find_map(|thing| match thing {
                Thing::Volume(id) => Some(*id),
                _ => None,
            });
            for thing in held {
                self.waiting.removals.get_mut(&thing).unwrap().state = RemovalState::Held;
            }
            // Disarm all members of a ready group before sending any of it.
            // A synchronous refusal of one member must not erase the others.
            for (thing, _) in &ready {
                deploy.removals.remove(thing);
            }
            for (thing, send) in ready {
                if send {
                    self.deploy_removal(thing, cx);
                }
            }
        }
        if !self.deployment_in_flight()
            && !self
                .waiting
                .deployment
                .as_ref()
                .unwrap()
                .rereading
                .contains(&true)
        {
            let deploy = self.waiting.deployment.take().unwrap();
            for (thing, uses) in deploy.removals {
                if let Some((line, _)) = uses.first() {
                    self.blocked_removal(thing, *line);
                }
            }
            self.waiting.bindings.disarm();
            self.waiting.outcome = Some(deploy.planned);
        }
        self.poll_deploy_reads(cx);
        cx.notify();
    }

    fn poll_deploy_reads(&mut self, cx: &mut Context<Self>) {
        let volume_waits = self
            .waiting
            .deployment
            .as_ref()
            .is_some_and(|deploy| deploy.waiting_machine.is_some());
        let waiting = volume_waits
            || self
                .waiting
                .removals
                .values()
                .any(|draft| matches!(draft.state, RemovalState::Reading));
        let Some(deploy) = &mut self.waiting.deployment else {
            return;
        };
        if !waiting || deploy.check.is_some() {
            return;
        }
        deploy.check = Some(cx.spawn(async move |canvas, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let _ = canvas.update(cx, |canvas, cx| {
                let Some(deploy) = &mut canvas.waiting.deployment else {
                    return;
                };
                if let Some(check) = deploy.check.take() {
                    check.detach();
                }
                canvas
                    .things()
                    .clone()
                    .update(cx, |things, cx| things.reload(cx));
            });
        }));
    }

    fn awaiting_read(&self) -> Option<Thing> {
        self.waiting
            .landed
            .iter()
            .find(|(_, read)| !read.expired)
            .map(|(&id, _)| Thing::Service(id))
            .or_else(|| {
                self.waiting
                    .bindings
                    .drafts
                    .values()
                    .find(
                        |draft| matches!(draft.state, BindingState::Reading(read) if !read.expired),
                    )
                    .map(|draft| Thing::Database(draft.binding.database))
            })
            .or_else(|| {
                self.waiting
                    .addresses
                    .values()
                    .find(
                        |draft| matches!(draft.state, AddressState::Reading(read) if !read.expired),
                    )
                    .map(|draft| Thing::Route(draft.link.address))
            })
            .or_else(|| self.adding.awaiting().map(Thing::Service))
            .or_else(|| {
                self.waiting
                    .removals
                    .iter()
                    .find(|(_, draft)| matches!(draft.state, RemovalState::Reading))
                    .map(|(&thing, _)| thing)
            })
    }

    fn deployment_in_flight(&self) -> bool {
        !self.waiting.sent.is_empty()
            || self
                .waiting
                .deployment
                .as_ref()
                .is_some_and(|plan| plan.waiting_machine.is_some())
            || self.waiting.landed.values().any(|read| !read.expired)
            || self
                .waiting
                .bindings
                .drafts
                .values()
                .any(|draft| draft.busy())
            || self.waiting.addresses.values().any(|draft| draft.busy())
            || self.waiting.removals.values().any(|draft| draft.busy())
            || self.adding.awaiting().is_some()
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
        let sending = self.requests_out();
        let ready = self.can_deploy(cx);
        let outcome = self.waiting.outcome.as_ref().and_then(|planned| {
            let remaining: BTreeSet<_> = self.drafts().collect();
            let applied = planned.difference(&remaining).count();
            (applied < planned.len()).then_some((applied, planned.len()))
        });
        let machine = self
            .waiting
            .deployment
            .as_ref()
            .and_then(|deploy| deploy.waiting_machine);
        let waiting_name = if let Some(volume) = machine {
            Some(words::waiting_for_volume(
                &self.thing_name(Thing::Volume(volume)),
            ))
        } else {
            self.awaiting_read()
                .map(|thing| format!("Waiting to confirm {}.", self.thing_name(thing)))
        };
        let only_removing = count == self.waiting.removals.len()
            && self
                .waiting
                .removals
                .values()
                .all(|draft| matches!(draft.state, RemovalState::Removing));
        let title = if let Some(wait) = &waiting_name {
            wait.clone()
        } else if sending {
            words::APPLYING.into()
        } else if only_removing {
            words::STILL_REMOVING.into()
        } else if let Some((applied, total)) = outcome {
            format!("{applied} of {total} changes are applied.")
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
        let mut notices: Vec<_> = self
            .adding
            .failures()
            .map(|text| (None, text.to_owned()))
            .collect();
        for service in self.waiting.changes.services() {
            notices.extend(
                self.waiting
                    .changes
                    .lines(service)
                    .into_iter()
                    .filter_map(|line| {
                        self.waiting
                            .changes
                            .conflict(line)
                            .map(|why| self.named_issue(Thing::Volume(line.1), why))
                    }),
            );
            notices.extend(
                self.waiting
                    .changes
                    .failure(service)
                    .map(|why| self.named_issue(Thing::Service(service), why)),
            );
        }
        notices.extend(self.waiting.bindings.drafts.values().filter_map(|draft| {
            let why = match &draft.state {
                BindingState::Failed(why) => why,
                BindingState::Reading(read) if read.expired => words::READ_NOT_SEEN,
                BindingState::Conflict(_) => words::DRAFT_CONFLICT,
                _ => return None,
            };
            Some(self.named_issue(Thing::Database(draft.binding.database), why))
        }));
        notices.extend(self.waiting.service_edits.values().filter_map(|draft| {
            let incomplete = draft.edit.missing_reason();
            let why = match (&draft.state, &incomplete) {
                (_, Some(why)) => why.as_str(),
                (EditState::Failed(why), _) => why.as_str(),
                (EditState::Reading(read), _) if read.expired => words::READ_NOT_SEEN,
                (EditState::Conflict, _) => words::DRAFT_CONFLICT,
                _ => return None,
            };
            Some(self.named_issue(Thing::Service(draft.edit.place.2), why))
        }));
        notices.extend(self.waiting.removals.iter().filter_map(|(&thing, draft)| {
            let why = match &draft.state {
                RemovalState::Failed(why) => why,
                RemovalState::Conflict => words::DRAFT_CONFLICT,
                RemovalState::Removing if !only_removing => words::STILL_REMOVING,
                _ => return None,
            };
            Some(self.named_issue(thing, why))
        }));
        notices.extend(self.waiting.addresses.iter().filter_map(|(&id, draft)| {
            let why = match &draft.state {
                AddressState::Failed(why) => why,
                AddressState::Reading(read) if read.expired => words::READ_NOT_SEEN,
                AddressState::Conflict(_) => words::DRAFT_CONFLICT,
                _ => return None,
            };
            Some(self.named_issue(Thing::Route(id), why))
        }));
        notices.extend(self.waiting.dropped.iter().map(|text| (None, text.clone())));
        if outcome.is_some() {
            notices.extend(
                self.waiting
                    .removed_names
                    .iter()
                    .map(|name| (None, format!("{name} was removed."))),
            );
        }
        let notices = words::one_line_each(notices);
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
                    (words::DETAILS, words::REVIEW, self.deploy_label()),
                    (
                        ready,
                        waiting_name.is_some() || outcome.is_some() || sending,
                    ),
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
                .map_or_else(|| self.thing_name(thing), |block| block.label.clone())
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
                    if let Change::Attach(folder) = change {
                        row.path = Some(folder.path.clone());
                    }
                    row.conflict = changes
                        .conflict(line)
                        .map(|why| self.issue(Thing::Volume(volume), why));
                    row.reason = changes.failure_for(line).map(str::to_owned).or_else(|| {
                        let read = self.waiting.landed.get(&id)?;
                        (read.expired && changes.saving(line)).then(|| words::READ_NOT_SEEN.into())
                    });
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
            if matches!(draft.state, BindingState::Reading(read) if read.expired) {
                row.reason =
                    Some(self.issue(Thing::Database(binding.database), words::READ_NOT_SEEN));
            } else if let BindingState::Failed(why) = &draft.state {
                row.reason = Some(self.issue(Thing::Database(binding.database), why));
            }
            if matches!(draft.state, BindingState::Sent(..)) {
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
            if matches!(draft.state, AddressState::Reading(read) if read.expired) {
                row.reason = Some(self.issue(Thing::Route(id), words::READ_NOT_SEEN));
            } else if let AddressState::Failed(why) = &draft.state {
                row.reason = Some(self.issue(Thing::Route(id), why));
            }
            if matches!(draft.state, AddressState::Sent(..)) {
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
            let group = plan.entry(draft.edit.place.2).or_default();
            if matches!(draft.state, EditState::Conflict) {
                let conflicts = self
                    .known_things()
                    .and_then(|things| things.specs.get(&draft.edit.place.2))
                    .map(|spec| draft.edit.review_conflicts(spec))
                    .unwrap_or_default();
                if conflicts.is_empty() {
                    let mut row = ReviewLine::draft(summary, ReviewDraft::Settings(id));
                    row.conflict = Some(words::DRAFT_CONFLICT.into());
                    group.rows.push(row);
                } else {
                    for (field, why) in conflicts {
                        let mut row = ReviewLine::draft(summary.clone(), ReviewDraft::Settings(id));
                        row.conflict = Some(why);
                        row.resolution = field;
                        group.rows.push(row);
                    }
                }
            } else {
                let mut row = ReviewLine::draft(summary, ReviewDraft::Settings(id));
                if let Some(why) = draft.edit.missing_reason() {
                    row.reason = Some(self.issue(Thing::Service(draft.edit.place.2), &why));
                } else if matches!(draft.state, EditState::Reading(read) if read.expired) {
                    row.reason =
                        Some(self.issue(Thing::Service(draft.edit.place.2), words::READ_NOT_SEEN));
                } else if let EditState::Failed(why) = &draft.state {
                    row.reason = Some(self.issue(Thing::Service(draft.edit.place.2), why));
                }
                if matches!(draft.state, EditState::Sent) {
                    row.draft = None;
                }
                group.rows.push(row);
            }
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
                row.reason = Some(self.issue(thing, why));
            }
            if !draft.can_take_back() {
                row.draft = None;
            }
            if matches!(draft.state, RemovalState::Removing) {
                row.reason = Some(self.issue(thing, words::STILL_REMOVING));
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
                self.no_longer_attempted(draft);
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

    fn keep_my_settings(&mut self, id: u64, field: Option<&str>, cx: &mut Context<Self>) {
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
        draft.edit.keep_mine(&spec, field);
        draft.state = if draft.edit.conflicts(&spec) {
            EditState::Conflict
        } else {
            EditState::Draft
        };
        self.draw(cx);
    }

    fn take_their_settings(&mut self, id: u64, field: Option<&str>, cx: &mut Context<Self>) {
        let Some(draft) = self.waiting.service_edits.get(&id) else {
            return;
        };
        if draft.edit.link.is_some() {
            self.take_back_settings(id, cx);
            return;
        }
        let service = draft.edit.place.2;
        let Some(spec) = self
            .known_things()
            .and_then(|things| things.specs.get(&service))
            .cloned()
        else {
            return;
        };
        self.release_taken_back(Thing::Service(service), cx);
        let draft = self.waiting.service_edits.get_mut(&id).unwrap();
        draft.edit.take_theirs(field);
        draft.state = if draft.edit.conflicts(&spec) {
            EditState::Conflict
        } else {
            EditState::Draft
        };
        if draft.edit.is_empty() {
            self.take_back_settings(id, cx);
        } else {
            self.draw(cx);
        }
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
            !canvas.can_deploy(cx)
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
                let field = line.resolution.clone();
                actions.push(
                    kit::action(
                        ("keep-mine", index),
                        if matches!(draft, ReviewDraft::Settings(_)) {
                            words::KEEP_MINE
                        } else {
                            words::KEEP_MY_DRAFT
                        },
                        None,
                        enabled,
                        move |_, _, cx| {
                            let _ = canvas.update(cx, |canvas, cx| match draft {
                                ReviewDraft::Database(id) => canvas.keep_my_binding(id, cx),
                                ReviewDraft::Volume(line) => canvas.keep_my_volume(line, cx),
                                ReviewDraft::Address(id) => canvas.keep_my_address(id, cx),
                                ReviewDraft::Settings(id) => {
                                    canvas.keep_my_settings(id, field.as_deref(), cx)
                                }
                                ReviewDraft::Removal(thing) => canvas.keep_my_removal(thing, cx),
                                _ => {}
                            });
                        },
                    )
                    .into_any_element(),
                );
            }
            let canvas = self.canvas.clone();
            let field = line.resolution;
            let take_theirs = line.conflict.is_some() && matches!(draft, ReviewDraft::Settings(_));
            actions.push(
                kit::review::quiet_button(
                    ("take-back-draft", index),
                    if take_theirs {
                        words::TAKE_THEIRS
                    } else {
                        words::TAKE_BACK
                    },
                    (!take_theirs).then(|| words::take_back_one(&line.what)),
                    enabled,
                    move |_, _, cx| {
                        let _ = canvas.update(cx, |canvas, cx| match draft {
                            ReviewDraft::Settings(id) if take_theirs => {
                                canvas.take_their_settings(id, field.as_deref(), cx)
                            }
                            _ => canvas.take_back(draft, cx),
                        });
                    },
                )
                .into_any_element(),
            );
        }
        let texts = std::iter::once(line.what)
            .chain(line.conflict)
            .chain(line.reason)
            .collect();
        kit::review::change(index, texts, line.path.as_deref(), actions, cx).into_any_element()
    }

    fn footer(&self, review: &Entity<Self>, cx: &App) -> AnyElement {
        let enabled = self.canvas.upgrade().is_some_and(|canvas| {
            let canvas = canvas.read(cx);
            canvas.can_deploy(cx)
        });
        let label = self
            .canvas
            .upgrade()
            .map_or(words::DEPLOY, |canvas| canvas.read(cx).deploy_label());
        let apply = review.downgrade();
        let take_back = self.canvas.clone();
        let can_take_back = self.canvas.upgrade().is_some_and(|canvas| {
            let canvas = canvas.read(cx);
            !canvas.waiting.dropped.is_empty()
                || canvas.drafts().any(|draft| match draft {
                    ReviewDraft::Removal(thing) => canvas.waiting.removals[&thing].can_take_back(),
                    _ => true,
                })
        });
        kit::review::actions(
            kit::main_action(
                "apply",
                label,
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
                can_take_back,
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
