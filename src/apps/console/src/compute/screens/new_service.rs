//! The form that creates a service from an image. The person names an image,
//! the screen says which one that is and for which machines, and fills in the
//! rest. Once the service is made, its own screen shows it start.

use canaveral_sdk::{
    types::{Id, ImageLookup, ImagePlatform},
    Error,
};
use gpui_kit::{
    div, AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window,
};

use crate::{
    api::{self, Kind, MutationId, MutationState, Mutations, Session},
    kit::{self, Field},
    model::{
        errors::{self, Wording},
        route::Route,
        service_create::{self as form, ServiceForm, Start},
        session::Session as State,
        text::{self, new_service as words},
    },
};

use super::{change_dialog::Stage, permanent, Navigate};

/// What is known of the image that the person named.
enum Image {
    Unknown,
    /// The answer is on its way. Dropping it gives it up.
    Looking(#[allow(dead_code)] Task<()>),
    Found {
        /// What the field held when it was looked up.
        asked: String,
        found: Box<ImageLookup>,
        /// The version chosen, of those offered.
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

/// The fields that an image fills in, and what it filled in.
struct Rest {
    start: Start,
    name: Field,
    copies: Field,
    cpu: Field,
    memory: Field,
    ports: Field,
}

impl Rest {
    /// Each field with its part of `start`.
    fn parts<'a>(&'a self, start: &'a Start) -> [(&'a Field, &'a str); 5] {
        [
            (&self.name, &start.name),
            (&self.copies, &start.copies),
            (&self.cpu, &start.cpu),
            (&self.memory, &start.memory),
            (&self.ports, &start.ports),
        ]
    }
}

pub struct NewServiceScreen {
    project: (Id, Id),
    session: Entity<Session>,
    /// Who fills in the form.
    account: Option<Id>,
    navigate: Navigate,
    field: Field,
    image: Image,
    rest: Rest,
    check: bool,
    command: Field,
    variables: Vec<Variable>,
    next_row: usize,
    stage: Stage,
    /// The change on its way, and the service that it makes.
    sent: Option<(MutationId, Id)>,
    /// The service that was made. Its screen is next, once this one shows.
    made: Option<Id>,
    /// Nobody left since it was drawn last.
    showing: bool,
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
        let rest = Rest {
            start: Start::default(),
            name: text("service-name", words::NAME_FIELD),
            copies: text("service-copies", words::COPIES_FIELD),
            cpu: text("service-cpu", words::CPU_FIELD),
            memory: text("service-memory", words::MEMORY_FIELD),
            ports: text("service-ports", words::PORTS_FIELD),
        };
        let command = text("service-command", words::COMMAND_FIELD);
        let mutations = Mutations::global(cx);
        Self {
            _subscriptions: vec![
                cx.observe_in(&session, window, |this, _, window, cx| {
                    this.session_changed(window, cx);
                }),
                field.on_submit(window, cx, |this, window, cx| this.look_up(window, cx)),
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
            rest,
            check: true,
            command,
            variables: Vec::new(),
            next_row: 0,
            stage: Stage::Editing(None),
            sent: None,
            made: None,
            showing: false,
            lost: None,
        }
    }

    /// Someone goes to another screen, or closes the panel that this is in. A
    /// service that was made meanwhile does not take them to its screen.
    pub fn leave(&mut self) {
        self.showing = false;
        self.made = None;
    }

    /// Starts over with new fields, so that nothing typed before is left, not
    /// even to undo to.
    fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget(cx);
        *self = Self::blank(self.project, self.navigate.clone(), window, cx);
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

    /// The fields that the image fills in: name, copies, CPUs, memory and
    /// ports, then the command.
    pub fn fields(&self) -> [&Field; 6] {
        let rest = &self.rest;
        [
            &rest.name,
            &rest.copies,
            &rest.cpu,
            &rest.memory,
            &rest.ports,
            &self.command,
        ]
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
                        found: Box::new(found),
                        chosen: 0,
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
        let platform = form::offered(found).get(*chosen).copied()?;
        Some((found, platform))
    }

    /// Fills in the fields for the version chosen. What the person changed
    /// stays as it is.
    fn fill_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some((found, platform)) = self.chosen() else {
            return;
        };
        let start = form::start(found, platform);
        let (before, now) = (self.rest.parts(&self.rest.start), self.rest.parts(&start));
        for ((field, before), (_, now)) in before.into_iter().zip(now) {
            if before != now && field.value(cx) == before {
                field.set(now, window, cx);
            }
        }
        self.rest.start = start;
    }

    /// Chooses version `index` of those offered, as a click on it does.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let (true, Image::Found { chosen, .. }) = (self.editing(), &mut self.image) {
            *chosen = index;
            self.fill_in(window, cx);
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

    fn send(&mut self, cx: &mut Context<Self>) -> Result<(MutationId, Id), Wording> {
        if self.renamed(cx) {
            return Err(errors::IMAGE_RENAMED);
        }
        let Some((found, platform)) = self.chosen() else {
            return Err(errors::IMAGE_MISSING);
        };
        let [name, copies, cpu, memory, ports, command] =
            self.fields().map(|field| field.value(cx));
        let variables: Vec<_> = self
            .variables
            .iter()
            .map(|one| (one.name.value(cx), one.value.value(cx)))
            .collect();
        let form = ServiceForm {
            name: &name,
            copies: &copies,
            cpu: &cpu,
            memory: &memory,
            ports: &ports,
            check: self.check,
            command: &command,
            variables: &variables,
        };
        let entry = form::service(&form, found, platform)?;
        let (organisation, project) = self.project;
        let reload = permanent::reload_list(Kind::Service, organisation, project);
        api::create_service(self.project, &entry, move |cx| reload(cx), cx)
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if !self.editing() {
            return;
        }
        self.forget(cx);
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

    /// What was found, the versions to choose from, and what may go wrong.
    fn found(&self, found: &ImageLookup, chosen: usize, cx: &Context<Self>) -> AnyElement {
        let offered = form::offered(found);
        let screen = cx.entity().downgrade();
        let choice = (offered.len() > 1).then(|| {
            let options = offered
                .iter()
                .map(|one| (one.architecture.as_str().to_owned(), words::version(one)))
                .collect();
            kit::choice(
                "architecture",
                words::MACHINES,
                options,
                Some(chosen),
                move |index, window, cx| {
                    let _ = screen.update(cx, |this, cx| this.choose(index, window, cx));
                },
                cx,
            )
        });
        let platform = offered.get(chosen).copied();
        let note = |id, texts: Vec<String>| {
            (!texts.is_empty()).then(|| kit::note(id, texts, cx).into_any_element())
        };
        let problems = platform.map(words::problems).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::fields("image-fields", words::found(found), cx))
            .children(choice)
            .children(note("image-problems", problems))
            .into_any_element()
    }

    fn variable_rows(&self, cx: &Context<Self>) -> AnyElement {
        let rows = self.variables.iter().enumerate().map(|(index, variable)| {
            let row = variable.row;
            let name = words::variable(index + 1);
            let remove = cx.listener(move |this, _, _, cx| {
                if this.editing() {
                    this.variables.retain(|one| one.row != row);
                    cx.notify();
                }
            });
            div()
                .id(("variable", row))
                .role(Role::Group)
                .aria_label(SharedString::from(name))
                .flex()
                .items_end()
                .gap_2()
                .child(div().flex_1().min_w_0().child(variable.name.render(cx)))
                .child(div().flex_1().min_w_0().child(variable.value.render(cx)))
                .child(kit::action(
                    ("remove-variable", row),
                    words::REMOVE_VARIABLE,
                    Some(words::remove_variable(index + 1)),
                    true,
                    remove,
                ))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::paragraphs(
                "variables-intro",
                words::variables_intro(),
                cx,
            ))
            .children(rows)
            .child(kit::action(
                "add-variable",
                words::ADD_VARIABLE,
                None,
                self.variables.len() < form::MAX_VARIABLES,
                cx.listener(|this, _, window, cx| this.add_variable(window, cx)),
            ))
            .into_any_element()
    }

    /// The rest of the form, once the image is known.
    fn settings(&self, platform: &ImagePlatform, cx: &Context<Self>) -> AnyElement {
        let screen = cx.entity().downgrade();
        let [name, copies, cpu, memory, ports, command] = self.fields();
        let check = kit::check(
            "service-check",
            words::CHECK_FIELD,
            self.check,
            move |checked, _, cx| {
                let _ = screen.update(cx, |this, cx| {
                    this.check = checked;
                    cx.notify();
                });
            },
        );
        let fields = [name, copies, cpu, memory, ports].map(|field| field.render(cx));
        let settings = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(fields)
            .child(check)
            .child(command.render(cx))
            .child(kit::paragraphs(
                "command-default",
                vec![words::command_default(platform)],
                cx,
            ));
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::section(
                "settings",
                words::SETTINGS_SECTION,
                settings,
                cx,
            ))
            .child(kit::section(
                "variables",
                words::VARIABLES_SECTION,
                self.variable_rows(cx),
                cx,
            ))
            .into_any_element()
    }

    fn actions(&self, cx: &Context<Self>) -> AnyElement {
        let ready = self.editing()
            && !self.renamed(cx)
            && self
                .chosen()
                .is_some_and(|(_, platform)| form::blocking(platform).is_empty());
        let main = match self.stage {
            Stage::Uncertain(_) => kit::action(
                "retry",
                text::TRY_AGAIN,
                None,
                true,
                cx.listener(|this, _, _, cx| this.retry(cx)),
            )
            .into_any_element(),
            _ => kit::action(
                "create",
                if self.editing() {
                    words::CREATE
                } else {
                    text::dialogs::SENDING
                },
                None,
                ready,
                cx.listener(|this, _, _, cx| this.create(cx)),
            )
            .into_any_element(),
        };
        let navigate = self.navigate.clone();
        let cancel = kit::action("cancel", text::CANCEL, None, true, move |_, window, cx| {
            navigate(Route::Services, window, cx);
        });
        kit::row("actions", vec![main, cancel.into_any_element()]).into_any_element()
    }
}

impl Render for NewServiceScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        self.showing = true;
        if let Some(service) = self.made.take() {
            let (organisation, project) = self.project;
            let navigate = self.navigate.clone();
            window.defer(cx, move |window, cx| {
                navigate(Route::Service(organisation, project, service), window, cx);
            });
        }
        let looking = matches!(self.image, Image::Looking(_));
        let look_up = kit::action(
            "look-up",
            words::LOOK_UP,
            None,
            self.editing() && !looking,
            cx.listener(|this, _, window, cx| this.look_up(window, cx)),
        );
        let problem = |id: &'static str, wording: &Wording| {
            div()
                .id(id)
                .child(kit::paragraphs(
                    "text",
                    text::wording_paragraphs(wording),
                    cx,
                ))
                .child(kit::announcement("announcement", wording.what.clone()))
                .into_any_element()
        };
        let (image, settings) = match &self.image {
            Image::Unknown => (None, None),
            Image::Looking(_) => (
                Some(
                    kit::paragraphs("looking", vec![words::LOOKING.into()], cx).into_any_element(),
                ),
                None,
            ),
            Image::Failed(wording) => (Some(problem("image-problem", wording)), None),
            Image::Found { .. } if self.renamed(cx) => {
                (Some(problem("image-problem", &errors::IMAGE_RENAMED)), None)
            }
            Image::Found { found, chosen, .. } => (
                Some(self.found(found, *chosen, cx)),
                self.chosen()
                    .map(|(_, platform)| self.settings(platform, cx)),
            ),
        };
        let failed = match &self.stage {
            Stage::Editing(Some(wording)) | Stage::Uncertain(wording) => {
                Some(problem("problem", wording))
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(kit::paragraphs("intro", words::intro(), cx))
                    .child(self.field.render(cx))
                    .child(look_up)
                    .children(image),
            )
            .children(settings)
            .children(failed)
            .child(self.actions(cx))
            .into_any_element()
    }
}
