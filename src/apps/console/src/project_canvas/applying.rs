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
    div, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use super::{
    attach,
    changes::{self, Change, Changes, Ends, Folder},
    map::{Map, Thing},
    provider::{self, ProjectBlocks},
    screen::ProjectCanvas,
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

impl Waiting {
    /// Whether a line to this volume waits, or is on its way.
    pub(super) fn attaches(&self, volume: Id) -> bool {
        self.changes.attaches(volume)
    }
}

impl ProjectCanvas {
    /// Changes what is on the canvas, once it is drawn.
    fn on_blocks<R>(
        &self,
        cx: &mut App,
        change: impl FnOnce(&ProjectBlocks, &mut Canvas) -> R,
    ) -> Option<R> {
        let (blocks, view) = self.blocks()?;
        Some(view.update(cx, |view, cx| {
            view.update(cx, |canvas| change(blocks, canvas))
        }))
    }

    fn service_of(&self, service: Id) -> Option<&ServiceResource> {
        let services = &self.known_things()?.services;
        services.iter().find(|known| known.id == service)
    }

    /// Someone drew a line, which is a change once its folder is known.
    pub(super) fn drafted(
        &mut self,
        line: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                }
                _ => canvas.withdraw(ends, cx),
            });
        };
        attach::open(service, &self.waiting.changes, done, window, cx);
    }

    /// Someone took a line away, or took a change back on the canvas.
    pub(super) fn redrawn(&mut self, cx: &mut Context<Self>) {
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
        self.draw(cx);
    }

    fn withdraw(&mut self, line: Ends, cx: &mut Context<Self>) {
        self.waiting.changes.remove(line);
        self.on_blocks(cx, |blocks, canvas| blocks.withdraw(line, canvas));
        self.draw(cx);
    }

    /// Whether anything is not applied yet.
    pub(super) fn has_waiting(&self) -> bool {
        !self.waiting.changes.is_empty() || self.adding.added().next().is_some()
    }

    pub(super) fn mark_waiting(&self, map: &mut Map) {
        for id in self.waiting.changes.services() {
            let waiting = self
                .waiting
                .changes
                .of(id)
                .into_iter()
                .filter(|(volume, change)| {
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
                    label: words::draft_changes(waiting),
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
        cx.notify();
    }

    /// Finds the changes that waited here before, once it is known what the
    /// project has.
    fn find_changes(&mut self, cx: &App) {
        let known = self.known_things().is_some() && !self.is_lost();
        let Some(account) = self.owner(cx).filter(|_| known) else {
            return;
        };
        if self.waiting.kept.is_some() {
            return;
        }
        let (_, project) = self.project_place();
        let kept = Session::global(cx).read(cx).last_drafts(account, project);
        self.waiting
            .changes
            .read(kept.as_deref().unwrap_or_default());
        self.waiting.kept = Some(kept);
    }

    /// Keeps the changes on this computer until they are applied or taken back.
    pub(super) fn keep_changes(&mut self, cx: &App) {
        let Some(account) = self.owner(cx) else {
            return;
        };
        let written = self.waiting.changes.written();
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
        self.find_changes(cx);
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
        let mut impossible = Vec::new();
        for (line, change) in &wanted {
            let ends = provider::line(*line);
            let attach = matches!(change, Change::Attach(_));
            if map.lines.contains(&ends) == attach {
                changes.remove(*line);
                over.push(*line);
            } else if !self.waiting.sent.contains_key(&line.0) {
                // Someone else may have changed what it needs meanwhile.
                let answers = [ends.from, ends.to].map(|end| match attach {
                    true => map.joins.get(&end)?.as_ref().err(),
                    false => map.fixed.get(&end),
                });
                let answers = answers.into_iter().flatten().map(Refusal::new);
                let folder = self.bad_folder(line.0, change, &changes);
                if let Some(why) = answers.chain(folder).next() {
                    changes.remove(*line);
                    over.push(*line);
                    impossible.push((*line, why));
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
                if lost || drawn.contains(&line) || !changes.has(line) {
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
        for (line, why) in impossible.into_iter().chain(refused.into_iter().flatten()) {
            self.waiting.changes.remove(line);
            let name = self.service_name(line.0);
            self.waiting
                .dropped
                .push(words::dropped(&name, &why.reason));
        }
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
        let changes = self.waiting.changes.of(id).into_iter();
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
            (!self.waiting.changes.services().is_empty() && !self.databases_current(cx))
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
        for service in self.waiting.changes.services() {
            let on_its_way = self.waiting.sent.contains_key(&service)
                || self.waiting.landed.contains_key(&service);
            if on_its_way {
                continue;
            }
            match self.send_service(service, cx) {
                Ok(id) => {
                    self.waiting.sent.insert(service, id);
                    self.waiting.changes.send(service);
                }
                Err(why) => {
                    let why = words::not_applied(&self.service_name(service), &why);
                    self.failed(service, &why, cx);
                }
            }
        }
        cx.notify();
    }

    fn send_service(&mut self, service: Id, cx: &mut Context<Self>) -> Result<MutationId, Wording> {
        let gone = || words::refused(&Refusal::new(words::NOTHING_TO_CHANGE));
        let version = self.service_of(service).ok_or_else(gone)?.version;
        let things = self.known_things().ok_or_else(gone)?;
        let spec = things.specs.get(&service).ok_or_else(gone)?.clone();
        // One that was taken back may have made room for another.
        let waiting = &self.waiting.changes;
        for (_, change) in waiting.of(service) {
            if let Some(why) = self.bad_folder(service, change, waiting) {
                return Err(words::refused(&why));
            }
        }
        if let Some(why) = self.misplaced(service, None) {
            return Err(words::refused(&Refusal::new(why)));
        }
        let handed = self.on_blocks(cx, |blocks, canvas| blocks.submit(service, canvas));
        handed
            .unwrap_or(Ok(()))
            .map_err(|why| words::refused(&why))?;
        let changes = self.waiting.changes.of(service).into_iter();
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
        api::change_volumes(place, version, &spec, &changes, reload, cx)
    }

    /// The edit of a service did not happen as far as anyone knows, so its
    /// lines are drafts again.
    fn failed(&mut self, service: Id, why: &str, cx: &mut Context<Self>) {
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
        });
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
        let count = self.waiting.changes.len() + self.adding.added().count();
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
        let sending = self.waiting.changes.is_sending() || self.adding.is_sending();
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
            kit::open_centered_dialog(words::REVIEW, review.into(), window, cx);
        });
        let deploy = Rc::new(move |_: &mut Window, cx: &mut App| {
            canvas.update(cx, |canvas, cx| canvas.apply(cx));
        });
        let mut notices: Vec<_> = self.adding.failures().map(str::to_owned).collect();
        for service in self.waiting.changes.services() {
            notices.extend(self.waiting.changes.failure(service).map(str::to_owned));
        }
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
    fn plan(&self, cx: &App) -> Vec<(String, Vec<String>)> {
        let map = self.map(cx);
        let label = |volume| {
            let block = map.blocks.get(&Thing::Volume(volume));
            block.map_or_else(|| words::VOLUME.into(), |block| block.label.clone())
        };
        let changes = &self.waiting.changes;
        let services = changes.services().into_iter();
        let planned = self.adding.added().map(|id| {
            let block = map.blocks.get(&Thing::Service(id));
            let image = block.and_then(|block| block.detail.as_deref());
            let texts = match self.adding.described(id, cx) {
                Ok(entry) => vec![words::creates(image, entry.copies)],
                Err(why) => vec![words::not_ready(&why)],
            };
            (self.service_name(id), texts)
        });
        let edited = services.map(|id| {
            let service = self.service_of(id);
            let config = service.map(|service| &service.spec.workload.config);
            let several = config.is_some_and(|config| config.containers.len() > 1);
            let mut texts: Vec<_> = changes
                .of(id)
                .into_iter()
                .map(|(volume, change)| match change {
                    Change::Attach(folder) => {
                        let inside = several.then_some(folder.container.as_str());
                        words::attaches(&label(volume), &folder.path, inside)
                    }
                    Change::Detach => words::detaches(&label(volume)),
                })
                .collect();
            let stopped = config.is_some_and(|config| config.stopped == Some(true));
            texts.push(if stopped {
                words::STAYS_STOPPED.into()
            } else {
                words::RESTARTS.into()
            });
            if service.is_some_and(|service| self.follows(service)) {
                texts.push(FOLLOWS.into());
            }
            if service.is_some_and(|service| self.strays(service)) {
                texts.push(words::MAY_STRAY.into());
            }
            (self.service_name(id), texts)
        });
        planned.chain(edited).collect()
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
}

impl Render for Review {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let canvas = self.canvas.upgrade();
        let take_back = self.canvas.clone();
        let (plan, unavailable) = canvas.map_or_else(Default::default, |canvas| {
            let canvas = canvas.read(cx);
            (canvas.plan(cx), canvas.apply_unavailable(cx))
        });
        let services = plan.into_iter().enumerate().map(|(index, (name, texts))| {
            let texts: Vec<_> = std::iter::once(name).chain(texts).collect();
            let texts = kit::paragraphs("changes", texts, cx);
            div().id(("service", index)).child(texts)
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(services)
            .children(unavailable.map(|why| kit::note("lost", vec![why.into()], cx)))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(kit::main_action(
                        "apply",
                        words::APPLY,
                        unavailable.is_none() && !self.applied,
                        cx.listener(|review, _, window, cx| review.apply(window, cx)),
                    ))
                    .child(kit::button("not-yet", words::NOT_YET, |_, window, cx| {
                        kit::close_dialog(window, cx);
                    }))
                    .child(kit::button(
                        "take-back",
                        words::TAKE_BACK,
                        move |_, _, cx| {
                            let _ = take_back.update(cx, |canvas, cx| canvas.withdraw_all(cx));
                        },
                    )),
            )
    }
}
