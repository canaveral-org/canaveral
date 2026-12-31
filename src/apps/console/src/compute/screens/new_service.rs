//! The form that creates a service from an image. The person names an image,
//! the screen says which one that is and for which machines, and fills in the
//! rest. Once the service is made, its own screen shows it start.

use std::rc::Rc;

use canaveral_sdk::{
    Error,
    types::{Id, ImageLookup, ImagePlatform, Node},
};
use gpui_kit::{App, Context, Entity, Pixels, Subscription, Task, Window};

use crate::{
    api::{self, Kind, Live, MutationId, MutationState, Mutations, Session},
    kit::Field,
    model::{
        errors::{self, Wording},
        service_create::{self as form, Machines, Part, Port, ServiceEntry, ServiceForm, Start},
        session::Session as State,
        text::new_service as words,
    },
};

use super::{Navigate, change_dialog::Stage, permanent, sizing::Sizing};

#[path = "new_service_view.rs"]
mod view;

/// What is known of the image that the person named.
enum Image {
    Unknown,
    /// The answer is on its way. Dropping it gives it up.
    Looking(
        #[allow(
            dead_code,
            reason = "held, never read: dropping the task ends the search"
        )]
        Task<()>,
    ),
    Found {
        /// What the field held when it was looked up.
        asked: String,
        found: Box<ImageLookup>,
        /// The version chosen.
        chosen: usize,
    },
    Failed(Wording),
}

/// A variable of the container, and the number that its row keeps.
struct Variable {
    row: usize,
    name: Field,
    value: Field,
}

type OnCanvas = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a canvas does with the form beside it, which plans a service there and
/// makes nothing by itself.
#[derive(Clone)]
pub struct Plan {
    /// The service is as it should be, so it waits with the other changes.
    pub add: OnCanvas,
    /// Nobody wants it any more.
    pub drop: OnCanvas,
    /// It waits with the other changes already.
    pub added: bool,
}

/// The machines there are, for whoever may know.
struct Known {
    nodes: Entity<Live<Vec<Node>>>,
    _observing: Subscription,
}

pub struct NewServiceScreen {
    project: (Id, Id),
    session: Entity<Session>,
    /// Who fills in the form.
    account: Option<Id>,
    navigate: Navigate,
    field: Field,
    image: Image,
    machines: Option<Known>,
    name: Field,
    /// What the image filled in.
    start: Start,
    sizing: Sizing,
    ports: Vec<Port>,
    /// The port that is being added, and why it cannot be.
    port_name: Field,
    port_number: Field,
    port_problem: Option<Wording>,
    check: bool,
    internet: bool,
    command: Field,
    variables: Vec<Variable>,
    next_row: usize,
    /// The part of the settings that is open for a change.
    open: Option<Part>,
    stage: Stage,
    /// The change on its way, and the service that it makes.
    sent: Option<(MutationId, Id)>,
    /// The service that was made. Its screen is next, once this one shows.
    made: Option<Id>,

    /// Nobody left since it was drawn last.
    showing: bool,
    /// How wide the form is, once it was drawn.
    width: Option<Pixels>,
    /// The canvas that this is beside, which shows the block by itself.
    plan: Option<Plan>,
    canvas_changes: bool,
    /// Whose session ended before it was known whether their service was made.
    lost: Option<Id>,
    _subscriptions: Vec<Subscription>,
}

impl NewServiceScreen {
    pub fn new(
        project: (Id, Id),
        navigate: Navigate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Someone who comes here is about to name an image.
        cx.defer_in(window, |this, window, cx| this.field.focus(window, cx));
        Self::blank(project, navigate, window, cx)
    }

    /// The form with nothing filled in.
    fn blank(
        project: (Id, Id),
        navigate: Navigate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let field = Field::new("image", words::IMAGE_FIELD, false, window, cx);
        let mut text = |id, label| Field::new(id, label, false, window, cx);
        let name = text("service-name", words::NAME_FIELD);
        let port_number = text("port-number", words::PORT_NUMBER);
        let port_name = text("port-name", words::PORT_NAME);
        let command = text("service-command", words::COMMAND_FIELD);
        let mutations = Mutations::global(cx);
        Self {
            _subscriptions: vec![
                cx.observe_in(&session, window, |this, _, window, cx| {
                    this.session_changed(window, cx);
                }),
                field.on_submit(window, cx, |this, window, cx| this.look_up(window, cx)),
                port_number.on_submit(window, cx, |this, window, cx| this.add_port(window, cx)),
                port_name.on_submit(window, cx, |this, window, cx| this.add_port(window, cx)),
                cx.observe_in(&mutations, window, |this, _, window, cx| {
                    this.mutation_changed(window, cx);
                }),
            ],
            project,
            account: session.read(cx).state().me().map(|me| me.account.id),
            session,
            navigate,
            field,
            image: Image::Unknown,
            machines: None,
            name,
            start: Start::default(),
            sizing: Sizing::new(window, cx),
            ports: Vec::new(),
            port_name,
            port_number,
            port_problem: None,
            check: true,
            internet: false,
            command,
            variables: Vec::new(),
            next_row: 0,
            open: None,
            stage: Stage::Editing(None),
            sent: None,
            made: None,

            showing: false,
            width: None,
            plan: None,
            canvas_changes: true,
            lost: None,
        }
    }

    /// The form beside a canvas that shows the block of [`Self::block`].
    pub fn beside_canvas(mut self, plan: Plan) -> Self {
        self.plan = Some(plan);
        self
    }

    pub(crate) fn set_canvas_changes(&mut self, allowed: bool, cx: &mut Context<Self>) {
        if self.canvas_changes != allowed {
            self.canvas_changes = allowed;
            cx.notify();
        }
    }

    /// The service of the form waits with the other changes of its canvas.
    pub fn set_added(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = &mut self.plan {
            plan.added = true;
            cx.notify();
        }
    }

    /// Nothing can be changed while the canvas makes the service.
    pub fn set_sending(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Sending;
        cx.notify();
    }

    /// The canvas did not make the service, or not as far as it knows.
    pub fn set_editing(&mut self, problem: Option<Wording>, cx: &mut Context<Self>) {
        self.stage = Stage::Editing(problem);
        cx.notify();
    }

    /// Someone goes to another screen. A service that was made meanwhile does
    /// not take them to its screen.
    pub fn leave(&mut self) {
        self.showing = false;
        self.made = None;
    }

    /// Starts over with new fields, so that nothing typed before is left, not
    /// even to undo to.
    fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget(cx);
        let plan = self.plan.take();
        *self = Self::blank(self.project, self.navigate.clone(), window, cx);
        self.plan = plan;
        cx.notify();
    }

    /// What one person typed is not for the next, and a change of a session
    /// that ended cannot be sent again. A sign-out can lead straight to a
    /// session of someone else.
    fn session_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let ended = matches!(state, State::SignedOut(_) | State::Expired);
        let account = state.me().map(|me| me.account.id);
        let other = account.is_some() && account != self.account;
        if self.account.is_some() && (ended || other) {
            let mutations = Mutations::global(cx).read(cx);
            let lost = self.sent.is_some_and(|(id, _)| {
                matches!(mutations.state(id), Some(MutationState::Sending))
                    || mutations.may_have_committed(id)
            });
            let lost = self.account.filter(|_| lost);
            self.start_over(window, cx);
            self.lost = lost;
        }
        // Only the same person hears of it, once they are back.
        if account.is_some() && self.lost.take() == account {
            self.stage = Stage::Editing(Some(errors::SERVICE_MAY_EXIST));
        }
        self.account = account.or(self.account);
        cx.notify();
    }

    /// The field that names the image.
    pub fn image(&self) -> &Field {
        &self.field
    }

    /// The other fields: the name, the CPUs and memory of a size of one's own,
    /// the number and name of a port to add, and the command.
    pub fn fields(&self) -> Vec<&Field> {
        let own = self.sizing.fields().flatten();
        let rest = [&self.port_number, &self.port_name, &self.command];
        [&self.name].into_iter().chain(own).chain(rest).collect()
    }

    pub fn copies(&self) -> u64 {
        self.sizing.copies()
    }

    pub fn ports(&self) -> &[Port] {
        &self.ports
    }

    /// The name and the value of each variable.
    pub fn variables(&self) -> Vec<[&Field; 2]> {
        let rows = self.variables.iter();
        rows.map(|one| [&one.name, &one.value]).collect()
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    fn editing(&self) -> bool {
        matches!(self.stage, Stage::Editing(_))
    }

    /// Asks which image the field names.
    fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing() {
            return;
        }
        self.stage = Stage::Editing(None);
        let asked = self.field.value(cx).trim().to_owned();
        if asked.is_empty() {
            self.image = Image::Failed(errors::IMAGE_MISSING);
            cx.notify();
            return;
        }
        let answer = api::lookup_image(self.project, &asked, cx);
        self.image = Image::Looking(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.image = match answer {
                    Ok(found) => Image::Found {
                        asked,
                        chosen: form::first(&found),
                        found: Box::new(found),
                    },
                    Err(wording) => Image::Failed(wording),
                };
                this.fill_in(window, cx);
            });
        }));
        cx.notify();
    }

    /// The image that was found and the version of it that is chosen.
    fn chosen(&self) -> Option<(&ImageLookup, &ImagePlatform)> {
        let Image::Found { found, chosen, .. } = &self.image else {
            return None;
        };
        Some((found, found.platforms.get(*chosen)?))
    }

    /// Fills in the fields for the version chosen. What the person changed
    /// stays as it is.
    fn fill_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some((found, platform)) = self.chosen() else {
            return;
        };
        let start = form::start(found, platform);
        if self.name.value(cx) == self.start.name {
            self.name.set(&start.name, window, cx);
        }
        if self.ports == self.start.ports {
            self.ports.clone_from(&start.ports);
        }
        self.start = start;
        self.count_machines(cx);
    }

    /// Reads the machines, which only an operator may.
    fn count_machines(&mut self, cx: &mut Context<Self>) {
        let me = self.session.read(cx).state().me();
        if self.machines.is_none() && me.is_some_and(|me| me.account.operator) {
            let nodes = api::live::nodes(cx);
            self.machines = Some(Known {
                _observing: cx.observe(&nodes, |_, _, cx| cx.notify()),
                nodes,
            });
        }
    }

    /// The machines of the kind that `platform` is for, if they are known.
    fn machines(&self, platform: &ImagePlatform, cx: &App) -> Option<Machines> {
        let nodes = self.machines.as_ref()?.nodes.read(cx).state().loaded()?;
        let organisation = self.project.0;
        Some(Machines::of(
            nodes,
            platform.architecture.as_str(),
            organisation,
        ))
    }

    /// The machines that the service would be on.
    fn chosen_machines(&self, cx: &App) -> Machines {
        let machines = self
            .chosen()
            .and_then(|(_, platform)| self.machines(platform, cx));
        machines.unwrap_or_default()
    }

    /// Chooses version `index` of the image, as a click on it does.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let (true, Image::Found { chosen, .. }) = (self.editing(), &mut self.image) {
            *chosen = index;
            self.fill_in(window, cx);
        }
    }

    /// Opens a part of the settings, or closes the one that is open.
    fn toggle(&mut self, part: Part, cx: &mut Context<Self>) {
        self.open = (self.open != Some(part)).then_some(part);
        cx.notify();
    }

    /// The CPUs and memory of each copy, as they would be typed.
    fn amounts(&self, cx: &App) -> [String; 2] {
        let mut amounts = self.sizing.amounts(cx).into_iter();
        amounts.next().unwrap_or_default()
    }

    /// The size, while it can be changed.
    fn resizing(&mut self) -> Option<&mut Sizing> {
        self.editing().then_some(&mut self.sizing)
    }

    /// The port in the fields for a new one, unless there is none.
    fn typed_port(&self, cx: &App) -> Option<Result<Port, Wording>> {
        let [name, number] = [&self.port_name, &self.port_number].map(|field| field.value(cx));
        let typed = !(name.trim().is_empty() && number.trim().is_empty());
        typed.then(|| form::port(&name, &number, &self.ports))
    }

    /// The ports that the service gets. One that was typed and not added yet is
    /// meant as well.
    fn all_ports(&self, cx: &App) -> Vec<Port> {
        let typed = self.typed_port(cx).and_then(Result::ok);
        self.ports.iter().cloned().chain(typed).collect()
    }

    fn add_port(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing() {
            return;
        }
        self.port_problem = match self.typed_port(cx) {
            Some(Ok(port)) => {
                self.ports.push(port);
                self.port_name.clear(window, cx);
                self.port_number.clear(window, cx);
                None
            }
            Some(Err(wording)) => Some(wording),
            None => Some(errors::PORT_NOT_ADDED),
        };
        self.port_number.focus(window, cx);
        cx.notify();
    }

    fn remove_port(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.editing() && index < self.ports.len() {
            self.ports.remove(index);
            self.port_problem = None;
            cx.notify();
        }
    }

    fn add_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing() || self.variables.len() >= form::MAX_VARIABLES {
            return;
        }
        let variable = Variable {
            row: self.next_row,
            name: Field::new("name", words::VARIABLE_NAME, false, window, cx),
            value: Field::new("value", words::VARIABLE_VALUE, false, window, cx),
        };
        variable.name.focus(window, cx);
        self.next_row += 1;
        self.variables.push(variable);
        cx.notify();
    }

    /// Whether the field names another image than the one that was found.
    fn renamed(&self, cx: &App) -> bool {
        matches!(&self.image, Image::Found { asked, .. } if self.field.value(cx).trim() != asked)
    }

    /// The service as the form describes it, or all that is in the way and in
    /// which part, from the top of the form.
    fn entry(&self, cx: &App) -> Result<ServiceEntry, Vec<(Option<Part>, Wording)>> {
        self.entry_on(&self.chosen_machines(cx), cx)
    }

    /// The service as it was typed, if it can be one. Whether a machine has
    /// room for it changes by itself, so that does not count here.
    pub fn typed(&self, cx: &App) -> Option<ServiceEntry> {
        self.entry_on(&Machines::default(), cx).ok()
    }

    fn entry_on(
        &self,
        machines: &Machines,
        cx: &App,
    ) -> Result<ServiceEntry, Vec<(Option<Part>, Wording)>> {
        if self.renamed(cx) {
            return Err(vec![(None, errors::IMAGE_RENAMED)]);
        }
        let Some((found, platform)) = self.chosen() else {
            let wording = match &self.image {
                Image::Failed(wording) => wording.clone(),
                _ if self.field.value(cx).trim().is_empty() => errors::IMAGE_MISSING,
                _ => errors::IMAGE_NOT_LOOKED_UP,
            };
            return Err(vec![(None, wording)]);
        };
        if !form::blocking(platform).is_empty() {
            return Err(vec![(None, errors::IMAGE_BLOCKED)]);
        }
        let variables: Vec<_> = self
            .variables
            .iter()
            .map(|one| (one.name.value(cx), one.value.value(cx)))
            .collect();
        let [cpu, memory] = self.amounts(cx);
        let form = ServiceForm {
            name: &self.name.value(cx),
            copies: self.sizing.copies(),
            cpu: &cpu,
            memory: &memory,
            ports: &self.all_ports(cx),
            check: self.check,
            internet: self.internet,
            command: &self.command.value(cx),
            variables: &variables,
        };
        let mut wrong = Vec::new();
        if form::size(&cpu, &memory).is_ok_and(|size| !machines.fit(size)) {
            wrong.push((Part::Size, errors::NO_MACHINE_FITS));
        }
        if let Some(Err(wording)) = self.typed_port(cx) {
            wrong.push((Part::Ports, wording));
        }
        match form::service(&form, found, platform) {
            Ok(entry) if wrong.is_empty() => return Ok(entry),
            Ok(_) => {}
            Err(more) => wrong.extend(more),
        }
        wrong.sort_by_key(|(part, _)| *part);
        let wrong = wrong.into_iter();
        Err(wrong.map(|(part, wording)| (Some(part), wording)).collect())
    }

    /// The service as the form describes it, or the first thing in the way.
    pub fn described(&self, cx: &App) -> Result<ServiceEntry, Wording> {
        self.entry(cx).map_err(|wrong| {
            let first = wrong.into_iter().next();
            first.map_or(errors::IMAGE_MISSING, |(_, wording)| wording)
        })
    }

    fn send(&mut self, cx: &mut Context<Self>) -> Result<(MutationId, Id), Wording> {
        let entry = self.described(cx)?;
        let (organisation, project) = self.project;
        let reload = permanent::reload_list(Kind::Service, organisation, project);
        let id = api::new_id();
        let sent = api::create_service(self.project, id, &entry, move |cx| reload(cx), cx)?;
        Ok((sent, id))
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing() || !self.canvas_changes {
            return;
        }
        self.forget(cx);
        if let Some(plan) = &self.plan {
            let add = plan.add.clone();
            match self.described(cx) {
                // The canvas changes this form, so it waits until this is done.
                Ok(_) => window.defer(cx, move |window, cx| add(window, cx)),
                Err(wording) => self.stage = Stage::Editing(Some(wording)),
            }
            cx.notify();
            return;
        }
        self.stage = match self.send(cx) {
            Ok(sent) => {
                self.sent = Some(sent);
                Stage::Sending
            }
            Err(wording) => Stage::Editing(Some(wording)),
        };
        cx.notify();
    }

    /// Sends the same change again, so the service is not made twice.
    fn retry(&mut self, cx: &mut Context<Self>) {
        if let (Stage::Uncertain(_), Some((id, _))) = (&self.stage, self.sent) {
            self.stage = Stage::Sending;
            Mutations::global(cx).update(cx, |mutations, cx| mutations.retry(id, cx));
            cx.notify();
        }
    }

    /// Drops a change that has settled from the store.
    fn forget(&mut self, cx: &mut Context<Self>) {
        if let Some((id, _)) = self.sent.take() {
            Mutations::global(cx).update(cx, |mutations, _| mutations.forget(id));
        }
    }

    fn mutation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, service)) = self.sent else {
            return;
        };
        let state = Mutations::global(cx).read(cx).state(id).cloned();
        match state {
            Some(MutationState::Done(_)) => {
                // Someone who went elsewhere stays there, also when they come
                // back for the next service.
                let showing = self.showing;
                self.start_over(window, cx);
                self.made = showing.then_some(service);
            }
            Some(MutationState::Failed(error)) => {
                let wording = errors::describe_service_change(&error);
                self.stage = match &error {
                    Error::UncertainMutation(uncertain) if uncertain.can_retry() => {
                        Stage::Uncertain(wording)
                    }
                    _ => Stage::Editing(Some(wording)),
                };
            }
            Some(MutationState::Sending) | None => return,
        }
        cx.notify();
    }
}
