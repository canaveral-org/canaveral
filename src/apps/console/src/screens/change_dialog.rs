//! The dialog that sends a change: a short form, and what became of it.
//!
//! The dialog hands the change to [`Mutations`], which keeps it: closing the
//! dialog never aborts a change, and what the change reads again afterwards
//! happens anyway. When the answer is lost, Try again sends the same change,
//! with the same operation ID and body, so the API does not make it twice.
//!
//! A change that issues a credential, such as a setup credential or a project
//! key, shows it once in the one-time credential dialog with [`revealing`],
//! and only after the API has answered that it is done: a refused change, or
//! one whose outcome stays unknown, never shows a credential that the API may
//! not know.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Deref,
    rc::Rc,
};

use canaveral_sdk::{Error, ErrorCode, Secret, types::NodeBudgets};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    Global, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString, Styled as _,
    Subscription, WeakEntity, Window, prelude::FluentBuilder as _,
};
use serde_json::Value;

use super::secret_dialog;
use crate::{
    api::{MutationId, MutationState, Mutations, Session, displayed},
    kit::{self, Field},
    model::{
        errors::{self, Wording},
        forms, text,
    },
    project_canvas::{addresses::AddressLink, removals::Removal, service_edits::ServiceEdit},
};

/// One field of the form.
pub struct FieldSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    /// Hides what is typed, as for a credential.
    pub secret: bool,
    /// What the field holds when the dialog opens, such as the current name.
    pub value: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum FieldKind {
    #[default]
    Line,
    Confirmation,
    Multiline,
    Grouped(&'static str),
}

pub fn amount_fields(group: &'static str, values: [String; 4]) -> impl Iterator<Item = FieldSpec> {
    forms::AMOUNT_FIELDS
        .into_iter()
        .zip(values)
        .map(move |((id, label), value)| grouped_field(group, id, label, value))
}

pub fn budget_fields(budgets: &NodeBudgets) -> impl Iterator<Item = FieldSpec> {
    forms::budget_entries(budgets)
        .map(|(group, id, label, value)| grouped_field(group, id, label, value))
}

pub fn grouped_field(
    group: &'static str,
    id: &'static str,
    label: &'static str,
    value: String,
) -> FieldSpec {
    FieldSpec {
        id,
        label,
        value,
        kind: FieldKind::Grouped(group),
        secret: false,
    }
}

/// One choice of the form, such as a role.
pub struct ChoiceSpec {
    pub id: &'static str,
    pub name: &'static str,
    /// Each option's id and words.
    pub options: Vec<(String, String)>,
    /// The option chosen when the dialog opens, such as the current role.
    pub selected: Option<usize>,
}

/// A box of the form to tick, such as one thing that a key may do.
pub struct CheckSpec {
    pub id: SharedString,
    pub label: SharedString,
    pub checked: bool,
}

/// Help shown for the current choice selections, when relevant.
pub type ChoiceHelp = fn(&[ChoiceSpec], &App) -> Option<AnyElement>;

/// Draws what the change will make of what the form holds now.
pub type Preview = Box<dyn Fn(&Values, &App) -> AnyElement>;
/// Draws a part of the form, told whether it can be changed now.
pub type Draw = Rc<dyn Fn(bool, &mut App) -> AnyElement>;

/// A part of the form that draws itself.
/// `send` reads what it holds. Enter in one of `fields` sends the form.
pub struct Content {
    pub fields: Vec<Field>,
    pub draw: Draw,
}

/// What a form has besides its text fields: choices, and boxes to tick under
/// a name. A note under the introduction says what the change is of, such as a
/// name, or what is lost with it.
#[derive(Default)]
pub struct Form {
    pub note: Vec<String>,
    pub choices: Vec<ChoiceSpec>,
    pub checks: (&'static str, Vec<CheckSpec>),
    pub choice_help: Option<ChoiceHelp>,
    /// Drawn again each time the form changes.
    pub preview: Option<Preview>,
    pub content: Option<Content>,
}

impl Form {
    /// States what is lost and kept when a change does not remove data.
    pub(crate) fn with_consequences(mut self, lost: &str, kept: &str) -> Self {
        self.note
            .extend(kit::Removal::consequences(lost, Some(kept)));
        self
    }
}

/// What the form holds when it is sent: what the fields hold, in order, which
/// it also reads as, then the option chosen of each choice and each box.
pub struct Values {
    pub text: Vec<String>,
    pub choices: Vec<Option<usize>>,
    pub checks: Vec<bool>,
}

/// A field may hold a secret, so what was read of it is wiped.
impl Drop for Values {
    fn drop(&mut self) {
        for text in &mut self.text {
            drop(Secret::new(std::mem::take(text)));
        }
    }
}

impl Deref for Values {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.text
    }
}

/// Sends the change with what the form holds. A form that does not check
/// out gets its wording back, and nothing is sent.
pub type SendChange = Box<dyn Fn(&Values, &mut App) -> Result<MutationId, Wording>>;

/// A change to ask for.
pub struct Change {
    pub title: &'static str,
    pub intro: &'static str,
    pub fields: Vec<FieldSpec>,
    pub submit: &'static str,
    pub send: SendChange,
    /// The words for a failed change.
    pub describe: fn(&Error) -> Wording,
    /// Empties the fields after a refusal, as for a credential that does not
    /// work.
    pub clear_on_refusal: bool,
    /// What is said of the answer once the change is made, where the answer
    /// decides what came of it. Otherwise it is said that it was accepted.
    pub outcome: Option<Outcome>,
}

/// Words the API's answer to a change, or says why nothing came of it: the API
/// can pass on that a machine refused.
pub type Outcome = fn(&Value) -> Result<String, Wording>;

impl Change {
    pub(crate) fn losing_data(mut self, removal: kit::Removal, form: &mut Form) -> Self {
        let index = self.fields.len();
        self.fields.push(FieldSpec {
            id: "confirm-name",
            label: kit::Removal::FIELD,
            kind: FieldKind::Confirmation,
            secret: false,
            value: String::new(),
        });
        let name = removal.name.clone();
        form.note.splice(..0, removal.words());
        let send = self.send;
        self.send = Box::new(move |values, cx| {
            kit::Removal::confirmed(&name, &values.text[index]).map_err(|why| why.at(index))?;
            send(values, cx)
        });
        self
    }

    pub(crate) fn guarded(mut self, check: impl Fn(&App) -> Result<(), Wording> + 'static) -> Self {
        let send = self.send;
        self.send = Box::new(move |values, cx| {
            check(cx)?;
            send(values, cx)
        });
        self
    }

    /// A change whose failures are worded by [`describe`] and whose fields
    /// are kept after a refusal.
    pub fn new(
        title: &'static str,
        intro: &'static str,
        fields: Vec<FieldSpec>,
        submit: &'static str,
        send: SendChange,
    ) -> Self {
        Self {
            title,
            intro,
            fields,
            submit,
            send,
            describe,
            clear_on_refusal: false,
            outcome: None,
        }
    }
}

/// Where the dialog stands. A change that is done closes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// The person fills in the form. A refusal says why.
    Editing(Option<Wording>),
    /// Submit is disabled until the answer arrives.
    Sending,
    /// The answer was lost. Try again sends the same change.
    Uncertain(Wording),
    /// A fixed version is stale. Close and reopen from the refreshed row.
    Stale,
}

type Canvas = crate::project_canvas::screen::ProjectCanvas;

#[derive(Default)]
struct CanvasDialogs(HashMap<AnyWindowHandle, (WeakEntity<Canvas>, u64)>);

impl Global for CanvasDialogs {}

/// The service form validates through its usual API entry point. A service
/// edit from a canvas dialog is handed back here before creating a request.
#[derive(Default)]
struct CanvasEdit {
    collecting: bool,
    edit: Option<Captured>,
}

enum Captured {
    Service(ServiceEdit),
    Removal(Box<Removal>),
    Address(AddressLink),
    Binding(crate::project_canvas::links::BindingEdit),
}

impl Global for CanvasEdit {}

pub(crate) fn collect_canvas_edit(
    place: (
        canaveral_sdk::types::Id,
        canaveral_sdk::types::Id,
        canaveral_sdk::types::Id,
    ),
    before: &Value,
    spec: &Value,
    cx: &mut App,
) -> bool {
    let active = cx.default_global::<CanvasEdit>();
    if active.collecting {
        return collect_canvas_service_edit(ServiceEdit::new(place, before, spec), cx);
    }
    false
}

pub(crate) fn collect_canvas_service_edit(edit: ServiceEdit, cx: &mut App) -> bool {
    let active = cx.default_global::<CanvasEdit>();
    if active.collecting {
        active.edit = Some(Captured::Service(edit));
        return true;
    }
    false
}

pub(crate) fn collect_canvas_removal(removal: Removal, cx: &mut App) -> bool {
    let active = cx.default_global::<CanvasEdit>();
    if active.collecting {
        active.edit = Some(Captured::Removal(Box::new(removal)));
        true
    } else {
        false
    }
}

pub(crate) fn collect_canvas_address(link: AddressLink, cx: &mut App) -> bool {
    let active = cx.default_global::<CanvasEdit>();
    if active.collecting {
        active.edit = Some(Captured::Address(link));
        true
    } else {
        false
    }
}

pub(crate) fn collect_canvas_binding(
    binding: crate::project_canvas::links::BindingEdit,
    cx: &mut App,
) -> bool {
    let active = cx.default_global::<CanvasEdit>();
    if active.collecting {
        active.edit = Some(Captured::Binding(binding));
        return true;
    }
    false
}

pub(crate) fn canvas_owner(window: &Window, canvas: Option<Entity<Canvas>>, cx: &mut App) {
    let canvas = canvas.map(|canvas| (canvas.downgrade(), canvas.read(cx).access_generation()));
    let owners = &mut cx.default_global::<CanvasDialogs>().0;
    match canvas {
        Some(canvas) => {
            owners.insert(window.window_handle(), canvas);
        }
        None => {
            owners.remove(&window.window_handle());
        }
    }
}

fn current_canvas(window: &Window, cx: &App) -> Option<(WeakEntity<Canvas>, u64)> {
    cx.try_global::<CanvasDialogs>()?
        .0
        .get(&window.window_handle())
        .cloned()
}

pub(crate) fn open_canvas_removal(
    thing: crate::project_canvas::map::Thing,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some((canvas, generation)) = current_canvas(window, cx) else {
        return false;
    };
    let _ = canvas.update(cx, |canvas, cx| {
        if canvas.access_generation() == generation {
            canvas.open_removal(thing, window, cx);
        }
    });
    true
}

pub struct ChangeDialog {
    canvas: Option<(WeakEntity<Canvas>, u64)>,
    fixed_version: bool,
    /// Whether the change takes something away for good.
    destructive: bool,
    cancel: FocusHandle,
    title: &'static str,
    intro: &'static str,
    submit: &'static str,
    send: SendChange,
    describe: fn(&Error) -> Wording,
    clear_on_refusal: bool,
    outcome: Option<Outcome>,
    fields: Vec<Field>,
    field_kinds: Vec<FieldKind>,
    problem_field: Option<usize>,
    reveal_field: Rc<Cell<Option<usize>>>,
    scroll: ScrollHandle,
    choices: Vec<ChoiceSpec>,
    choice_help: Option<ChoiceHelp>,
    preview: Option<Preview>,
    content: Option<Content>,
    checks: (&'static str, Vec<CheckSpec>),
    note: Vec<String>,
    stage: Stage,
    mutation: Option<MutationId>,
    /// Runs once the change is done and the dialog has closed.
    on_done: Option<Done>,
    _subscriptions: Vec<Subscription>,
}

/// What happens once a change is done, such as showing a secret that it made.
pub type Done = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Opens the dialog for `change`, with the focus in its first field.
pub fn open(change: Change, window: &mut Window, cx: &mut App) -> Entity<ChangeDialog> {
    open_then(change, None, window, cx)
}

/// Opens the dialog for `change`, as [`open`] does, and runs `on_done` once the
/// change is done and the dialog has closed. While the change is on its way,
/// the dialog cannot be closed, so that `on_done` is not lost.
pub fn open_then(
    change: Change,
    on_done: Option<Done>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    open_form(change, Form::default(), on_done, window, cx)
}

/// The send closure captures a single revision. After a conflict only
/// reopening the form can supply a fresh revision and confirmation.
pub fn open_versioned(
    mut change: Change,
    form: Form,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let session = Session::global(cx);
    let epoch = session.read(cx).epoch();
    let canvas_owned = current_canvas(window, cx).is_some();
    let send = change.send;
    change.send = Box::new(move |values, cx| {
        if !canvas_owned && session.read(cx).epoch() != epoch {
            return Err(errors::REOPEN_CHANGED);
        }
        send(values, cx)
    });
    let dialog = open_form(change, form, None, window, cx);
    dialog.update(cx, |dialog, _| dialog.fixed_version = true);
    dialog
}

/// Opens the dialog for `change` with the choices and boxes of `form`, as
/// [`open_then`] does.
pub fn open_form(
    change: Change,
    form: Form,
    on_done: Option<Done>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChangeDialog> {
    let title = change.title;
    let dialog = cx.new(|cx| ChangeDialog::new(change, form, on_done, window, cx));
    let weak = dialog.downgrade();
    let footer = weak.clone();
    let scroll = dialog.read(cx).scroll.clone();
    kit::open_dialog_with_footer(
        title,
        dialog.clone().into(),
        move |cx| {
            weak.upgrade()
                .is_none_or(|dialog| dialog.read(cx).can_close())
        },
        move |cx| {
            footer
                .upgrade()
                .map(|dialog| dialog.read(cx).footer(&dialog, cx))
        },
        Some(scroll),
        window,
        cx,
    );
    // Opening a dialog focuses only the dialog itself.
    let first = dialog.read(cx).fields.first().cloned();
    if let Some(first) = first.filter(|_| !dialog.read(cx).destructive) {
        first.focus(window, cx);
    } else {
        // The caller says only after this what the change takes away. Someone
        // who presses Enter twice on Remove then removes nothing.
        let dialog = dialog.downgrade();
        window.defer(cx, move |window, cx| {
            let dialog = dialog.upgrade().filter(|it| it.read(cx).destructive);
            if let Some(dialog) = dialog {
                let cancel = dialog.read(cx).cancel.clone();
                window.focus(&cancel, cx);
            }
        });
    }
    dialog
}

impl ChangeDialog {
    fn new(
        change: Change,
        form: Form,
        on_done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields: Vec<_> = change
            .fields
            .iter()
            .map(|spec| {
                let field = if spec.kind == FieldKind::Multiline {
                    Field::multiline(spec.id, spec.label, window, cx)
                } else {
                    Field::new(spec.id, spec.label, spec.secret, window, cx)
                };
                if !spec.value.is_empty() {
                    field.set(&spec.value, window, cx);
                }
                field
            })
            .collect();
        let inside = form.content.iter().flat_map(|content| &content.fields);
        let mut subscriptions: Vec<_> = fields
            .iter()
            .chain(inside)
            .map(|field| field.on_submit(window, cx, |this, window, cx| this.submit(window, cx)))
            .collect();
        if form.preview.is_some() {
            let drawn_again = |_: &mut Self, cx: &mut Context<Self>| cx.notify();
            subscriptions.extend(fields.iter().map(|field| field.on_change(cx, drawn_again)));
        }
        let canvas = current_canvas(window, cx);
        if let Some(owner) = canvas.as_ref().and_then(|(owner, _)| owner.upgrade()) {
            subscriptions.push(cx.observe(&owner, |_, _, cx| cx.notify()));
        }
        let mutations = Mutations::global(cx);
        subscriptions.push(cx.observe_in(&mutations, window, |this, _, window, cx| {
            this.mutation_changed(window, cx);
        }));
        // A dialog that closes forgets a change that has settled. One that is
        // on its way, or whose answer was lost and can be tried again, stays
        // in the store, so its outcome still lands. One that holds a secret
        // goes as soon as it settles, because only this dialog tries it again.
        let secret = change.fields.iter().any(|field| field.secret);
        subscriptions.push(cx.on_release(move |this, cx| {
            this.forget_settled(cx);
            if let Some(id) = this.mutation.filter(|_| secret) {
                Mutations::global(cx).update(cx, |mutations, _| mutations.let_go(id));
            }
        }));
        Self {
            canvas,
            fixed_version: false,
            destructive: change
                .fields
                .iter()
                .any(|field| field.kind == FieldKind::Confirmation),
            cancel: cx.focus_handle(),
            title: change.title,
            intro: change.intro,
            submit: change.submit,
            send: change.send,
            describe: change.describe,
            clear_on_refusal: change.clear_on_refusal,
            outcome: change.outcome,
            fields,
            field_kinds: change.fields.iter().map(|spec| spec.kind).collect(),
            problem_field: None,
            reveal_field: Rc::new(Cell::new(
                change
                    .fields
                    .first()
                    .filter(|field| field.kind == FieldKind::Multiline)
                    .map(|_| 0),
            )),
            scroll: ScrollHandle::new(),
            choices: form.choices,
            choice_help: form.choice_help,
            preview: form.preview,
            content: form.content,
            checks: form.checks,
            note: form.note,
            stage: Stage::Editing(None),
            mutation: None,
            on_done,
            _subscriptions: subscriptions,
        }
    }

    pub fn title(&self) -> &'static str {
        self.title
    }

    /// Whether it is marked as one that takes something away.
    pub fn is_destructive(&self) -> bool {
        self.destructive
    }

    /// What it is about and what the change does to it, below the introduction.
    pub fn note(&self) -> &[String] {
        &self.note
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// Whether the person can close the dialog. Not while a change whose
    /// outcome only this dialog shows is on its way: the change would still
    /// be made, and what it made, such as a join string that exists only
    /// here, would be lost. A change whose answer was lost can be left: it
    /// is made again only by Try again, here.
    pub fn can_close(&self) -> bool {
        self.on_done.is_none() || self.stage != Stage::Sending
    }

    /// The change this dialog sent last, if any.
    pub fn mutation(&self) -> Option<MutationId> {
        self.mutation
    }

    /// Chooses option `index` of choice `choice`, as a click on it does.
    pub fn choose(&mut self, choice: usize, index: usize, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) {
            return;
        }
        if let Some(spec) = self.choices.get_mut(choice) {
            spec.selected = Some(index);
            cx.notify();
        }
    }

    /// Learns a default while the form is open. The options and an existing
    /// selection belong to the form as it was opened.
    pub(crate) fn follow_empty_choice<T: 'static>(
        &mut self,
        source: &Entity<T>,
        id: &'static str,
        default: impl Fn(&T, &App) -> Option<String> + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(choice) = self.choices.iter().position(|choice| choice.id == id) else {
            return;
        };
        let following = cx.observe(source, move |dialog, source, cx| {
            let spec = &dialog.choices[choice];
            if spec.selected.is_some() || !matches!(dialog.stage, Stage::Editing(_)) {
                return;
            }
            let Some(option) = default(source.read(cx), cx) else {
                return;
            };
            if let Some(index) = spec.options.iter().position(|(id, _)| id == &option) {
                dialog.choose(choice, index, cx);
            }
        });
        self._subscriptions.push(following);
    }

    /// Ticks or clears box `check`, as a click on it does.
    pub fn tick(&mut self, check: usize, checked: bool, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) {
            return;
        }
        if let Some(spec) = self.checks.1.get_mut(check) {
            spec.checked = checked;
            cx.notify();
        }
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    fn render_fields(&self, cx: &App) -> Vec<AnyElement> {
        let mut elements = Vec::new();
        let mut index = 0;
        for group in self.field_kinds.chunk_by(|a, b| a == b) {
            let children = (index..index + group.len()).map(|field_index| {
                let input = self.fields[field_index].render_in(true, cx);
                kit::column_body(kit::Gap::Small)
                    .when(self.problem_field == Some(field_index), |field| {
                        field.col_span_full().children(
                            self.problem()
                                .map(|wording| kit::problem("problem", &wording, cx)),
                        )
                    })
                    .when(self.reveal_field.get() == Some(field_index), |field| {
                        let scroll = self.scroll.clone();
                        let reveal = self.reveal_field.clone();
                        let problem = self.problem_field == Some(field_index);
                        field.on_children_prepainted(move |children, window, cx| {
                            if reveal.take() != Some(field_index) {
                                return;
                            }
                            kit::scroll_to(&scroll, children, problem, window, cx);
                        })
                    })
                    .child(input)
                    .into_any_element()
            });
            if let FieldKind::Grouped(title) = group[0] {
                let columns = kit::field_columns(children);
                elements.push(
                    kit::group(title, title, vec![columns.into_any_element()], cx)
                        .into_any_element(),
                );
            } else {
                elements.extend(children);
            }
            index += group.len();
        }
        elements
    }

    fn values(&self, cx: &App) -> Values {
        Values {
            text: self.fields.iter().map(|field| field.value(cx)).collect(),
            choices: self.choices.iter().map(|choice| choice.selected).collect(),
            checks: self.checks.1.iter().map(|check| check.checked).collect(),
        }
    }

    /// The button that sends the change.
    fn main_action(
        &self,
        id: &'static str,
        label: &'static str,
        state: kit::ButtonState<'_>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let kind = if self.destructive {
            kit::ButtonKind::Danger
        } else {
            kit::ButtonKind::Main
        };
        kit::button_of(id, label, kind, state, on_click).into_any_element()
    }

    /// The fields of the part that draws itself.
    pub fn inside(&self) -> &[Field] {
        let content = self.content.as_ref();
        content.map_or(&[], |content| content.fields.as_slice())
    }

    fn blocked(&self, cx: &App) -> bool {
        self.canvas.as_ref().is_some_and(|(canvas, generation)| {
            canvas.upgrade().is_none_or(|canvas| {
                let canvas = canvas.read(cx);
                canvas.access_generation() != *generation || !canvas.can_change(cx)
            })
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing(_)) || self.blocked(cx) {
            return;
        }
        // The change sent before has settled: a new one replaces it.
        self.forget_settled(cx);
        self.problem_field = None;
        let values = self.values(cx);
        let canvas = self.canvas.as_ref().map(|(canvas, _)| canvas.clone());
        if canvas.is_some() {
            cx.default_global::<CanvasEdit>().collecting = true;
        }
        let mut sent = (self.send)(&values, cx);
        if let Some(canvas) = canvas {
            let captured = std::mem::take(cx.default_global::<CanvasEdit>());
            if let Some(edit) = captured.edit {
                match canvas.update(cx, |canvas, cx| match edit {
                    Captured::Service(edit) => canvas.stage_service_edit(edit, cx),
                    Captured::Removal(removal) => canvas.stage_removal(*removal, cx),
                    Captured::Address(link) => canvas.stage_address_link(link, cx),
                    Captured::Binding(binding) => canvas.stage_binding_edit(binding, cx),
                }) {
                    Ok(Ok(())) => {
                        kit::close_dialog(window, cx);
                        kit::announce(crate::project_canvas::text::ADDED_TO_CHANGES, cx);
                        return;
                    }
                    Ok(Err(why)) => sent = Err(why),
                    Err(_) => sent = Err(errors::NOT_SIGNED_IN),
                }
            }
        }
        match sent {
            Ok(id) => {
                self.mutation = Some(id);
                self.stage = Stage::Sending;
            }
            Err(wording) if self.fixed_version && wording == errors::REOPEN_CHANGED => {
                self.stage = Stage::Stale;
                window.focus(&self.cancel, cx);
            }
            Err(wording) => {
                self.problem_field = wording.field;
                self.stage = Stage::Editing(Some(wording));
                self.refused(window, cx);
            }
        }
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.blocked(cx) {
            return;
        }
        let (Stage::Uncertain(_), Some(id)) = (&self.stage, self.mutation) else {
            return;
        };
        self.stage = Stage::Sending;
        Mutations::global(cx).update(cx, |mutations, cx| mutations.retry(id, cx));
        cx.notify();
    }

    fn mutation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.mutation else {
            return;
        };
        let state = Mutations::global(cx).read(cx).state(id).cloned();
        match state {
            Some(MutationState::Done(answer)) => {
                let said = match self.outcome.map(|outcome| outcome(&answer)) {
                    Some(Ok(said)) => said,
                    Some(Err(wording)) => {
                        self.stage = Stage::Editing(Some(wording));
                        self.refused(window, cx);
                        cx.notify();
                        return;
                    }
                    None => text::dialogs::accepted(self.title),
                };
                kit::close_dialog(window, cx);
                kit::announce(&said, cx);
                if let Some(on_done) = self.on_done.take() {
                    on_done(window, cx);
                }
                // After `on_done`, which may read the answer's headers.
                self.forget_settled(cx);
            }
            Some(MutationState::Failed(error)) => {
                let wording = (self.describe)(&error);
                match &error {
                    _ if self.fixed_version
                        && (error.code() == Some(&ErrorCode::VersionConflict)
                            || wording == errors::REOPEN_CHANGED) =>
                    {
                        self.stage = Stage::Stale;
                        window.focus(&self.cancel, cx);
                    }
                    Error::UncertainMutation(uncertain) if uncertain.can_retry() => {
                        self.stage = Stage::Uncertain(wording);
                    }
                    Error::UncertainMutation(_) => {
                        self.stage = Stage::Editing(Some(wording));
                    }
                    _ => {
                        self.problem_field = self.refused_field(&error);
                        self.stage = Stage::Editing(Some(wording));
                        self.refused(window, cx);
                    }
                }
            }
            Some(MutationState::Sending) => self.stage = Stage::Sending,
            None => self.stage = Stage::Editing(None),
        }
        cx.notify();
    }

    /// Removes the change this dialog sent from the store once it has settled,
    /// so that neither its body, such as a setup credential, nor its answer
    /// stays in memory. A change that is still on its way, or whose answer was
    /// lost and can be tried again, is kept.
    fn forget_settled(&mut self, cx: &mut App) {
        let Some(id) = self.mutation else {
            return;
        };
        let mutations = Mutations::global(cx);
        let settled = match mutations.read(cx).state(id) {
            Some(MutationState::Sending) => false,
            Some(MutationState::Failed(Error::UncertainMutation(uncertain))) => {
                !uncertain.can_retry()
            }
            Some(_) | None => true,
        };
        if settled {
            self.mutation = None;
            mutations.update(cx, |mutations, _| mutations.forget(id));
        }
    }

    /// After a refusal: empty the fields that should not be sent again, and
    /// start at the first one. Otherwise put the focus in the field that it is
    /// about. When it is about none, the focus stays in its field, or goes to
    /// the first one. A field that is not drawn, such as a size of one's own
    /// while another is chosen, never gets it.
    fn refused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clear_on_refusal {
            for field in &self.fields {
                field.clear(window, cx);
            }
        }
        let drawn: Vec<_> = self
            .inputs()
            .enumerate()
            .filter(|(_, field)| field.is_drawn(window, cx))
            .collect();
        let about = |(index, _): &&(usize, &Field)| Some(*index) == self.problem_field;
        let current = |(_, field): &&(usize, &Field)| field.is_focused(window, cx);
        let kept = match self.clear_on_refusal {
            true => None,
            false => drawn.iter().find(about).or(drawn.iter().find(current)),
        };
        let Some(&(index, field)) = kept.or(drawn.first()) else {
            return;
        };
        field.focus(window, cx);
        if index < self.fields.len() {
            self.reveal_field.set(Some(index));
        } else {
            field.reveal_in(&self.scroll);
        }
    }

    fn inputs(&self) -> impl Iterator<Item = &Field> {
        self.fields
            .iter()
            .chain(self.content.iter().flat_map(|content| &content.fields))
    }

    fn refused_field(&self, error: &Error) -> Option<usize> {
        let pointer = error
            .api_error()?
            .problem
            .field
            .as_deref()?
            .strip_prefix('/')?;
        let group = pointer.split('/').find_map(|part| match part {
            "permanent" => Some(0),
            "ephemeral" => Some(1),
            "headroom" => Some(2),
            _ => None,
        });
        let container = pointer
            .split_once("containers/")
            .and_then(|(_, tail)| tail.split('/').next()?.parse().ok());
        for component in pointer.rsplit('/') {
            let name = match component {
                "minimum" => "setting-minimum",
                "maximum" => "setting-maximum",
                "sizeBytes" => "volume-size",
                "valueBase64" => "secret-value",
                "meshPublicKey" => "mesh-key",
                "imageId" => "vm-image",
                "port" if pointer.contains("/listener/") => "route-address",
                "port" if pointer.contains("/healthCheck/") => "service-check",
                "cpuMillicores" => "cpu",
                "memoryBytes" => "memory",
                "diskBytes" => "disk",
                "gpuMemoryBytes" => "gpu-memory",
                "hostname" => "route-address",
                "serviceId" | "requestId" => "route-target",
                "ttlSeconds" => "renew-lifetime",
                "stackId" => "stack-id",
                "intervalSeconds" => "service-interval",
                "timeoutSeconds" => "service-timeout",
                "failureThreshold" => "service-failures",
                "successThreshold" => "service-successes",
                field => field,
            };
            let mut matching = self.inputs().enumerate().filter(|(_, field)| {
                let id = field.id();
                id == name
                    || id
                        .strip_suffix(name)
                        // Memory is not the memory of a GPU.
                        .is_some_and(|prefix| prefix.ends_with('-') && !prefix.ends_with("gpu-"))
            });
            let position = match name {
                "cpu" | "memory" if self.content.is_some() => container.unwrap_or_default(),
                "cpu" | "memory" | "disk" | "gpu-memory" => group.unwrap_or_default(),
                _ => 0,
            };
            if let Some((index, _)) = matching.nth(position) {
                return Some(index);
            }
        }
        None
    }

    fn problem(&self) -> Option<Wording> {
        match &self.stage {
            Stage::Editing(Some(wording)) | Stage::Uncertain(wording) => Some(wording.clone()),
            Stage::Stale => Some(errors::REOPEN_CHANGED),
            _ => None,
        }
    }

    fn footer(&self, dialog: &Entity<Self>, cx: &App) -> AnyElement {
        use kit::ButtonState::{self, Busy, Off, Ready};

        let sending = self.stage == Stage::Sending;
        let blocked = self.blocked(cx);
        let allow_change = ButtonState::available(!blocked, "Access changed. Reopen this form.");
        let dialog = dialog.downgrade();
        let primary = if matches!(self.stage, Stage::Uncertain(_)) {
            let retry = dialog.clone();
            self.main_action("retry", text::TRY_AGAIN, allow_change, move |_, _, cx| {
                let _ = retry.update(cx, |this, cx| this.retry(cx));
            })
        } else {
            let label = if sending {
                text::dialogs::SENDING
            } else {
                self.submit
            };
            let state = match self.stage {
                Stage::Sending => Busy,
                Stage::Editing(_) => allow_change,
                Stage::Stale => Off("Reopen this form to get the latest details."),
                Stage::Uncertain(_) => Off("This change has already been sent."),
            };
            let submit = dialog.clone();
            self.main_action("submit", label, state, move |_, window, cx| {
                let _ = submit.update(cx, |this, cx| this.submit(window, cx));
            })
        };
        let cancel = kit::button_of(
            "cancel",
            text::CANCEL,
            kit::ButtonKind::Usual,
            if self.can_close() {
                Ready
            } else {
                Off("Wait for the change to finish.")
            },
            move |_, window, cx| {
                if dialog
                    .upgrade()
                    .is_some_and(|dialog| dialog.read(cx).can_close())
                {
                    kit::close_dialog(window, cx);
                }
            },
        )
        .focus(&self.cancel)
        .into_any_element();
        kit::change_footer()
            .when(
                self.problem_field
                    .is_none_or(|index| index >= self.fields.len()),
                |footer| {
                    footer.children(
                        self.problem()
                            .map(|wording| kit::problem("problem", &wording, cx)),
                    )
                },
            )
            .child(kit::row("actions", vec![primary, cancel]))
            .into_any_element()
    }
}

impl Render for ChangeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        displayed::surface(cx.entity_id(), None, || {
            self.render_dialog(cx).into_any_element()
        })
    }
}

impl ChangeDialog {
    fn render_dialog(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = matches!(self.stage, Stage::Editing(_));
        let content = self.content.as_ref().map(|content| content.draw.clone());
        let content = content.map(|draw| draw(editing, cx));
        let entity = cx.entity().downgrade();
        let choices: Vec<_> = self
            .choices
            .iter()
            .enumerate()
            .map(|(choice, spec)| {
                let entity = entity.clone();
                kit::choice(
                    spec.id,
                    spec.name,
                    spec.options.clone(),
                    spec.selected,
                    move |option, _, cx| {
                        let _ = entity.update(cx, |this, cx| this.choose(choice, option, cx));
                    },
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let (checks_name, checks) = &self.checks;
        let checks: Vec<_> = checks
            .iter()
            .enumerate()
            .map(|(check, spec)| {
                let entity = entity.clone();
                kit::check(
                    spec.id.clone(),
                    spec.label.clone(),
                    spec.checked,
                    move |checked, _, cx| {
                        let _ = entity.update(cx, |this, cx| this.tick(check, checked, cx));
                    },
                )
                .into_any_element()
            })
            .collect();
        kit::column("change-form", kit::Gap::Group)
            .children(
                (!self.intro.is_empty())
                    .then(|| kit::paragraphs("intro", vec![self.intro.into()], cx)),
            )
            .when(!self.note.is_empty(), |this| {
                this.child(kit::note_in_card("note", self.note.clone(), cx))
            })
            .children(self.blocked(cx).then(|| {
                kit::note_in_card(
                    "project-access",
                    vec!["Project access must be confirmed before sending this change.".into()],
                    cx,
                )
            }))
            .children(self.render_fields(cx))
            .children(content)
            .children(choices)
            .children(self.choice_help.and_then(|help| help(&self.choices, cx)))
            .when(!checks.is_empty(), |this| {
                this.child(kit::group("checks", checks_name, checks, cx))
            })
            .children(self.preview.as_ref().map(|draw| draw(&self.values(cx), cx)))
    }
}

/// Puts the focus of the dialog just opened on Cancel, for one that follows
/// another without being asked for. Enter pressed twice in the first would
/// otherwise send the second, which nobody has read yet.
pub fn start_at_cancel(
    dialog: &Option<WeakEntity<ChangeDialog>>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(dialog) = dialog.as_ref().and_then(WeakEntity::upgrade) {
        let cancel = dialog.read(cx).cancel.clone();
        window.focus(&cancel, cx);
    }
}

/// Says in the note of the dialog just opened what it is about.
pub fn about(dialog: &Option<WeakEntity<ChangeDialog>>, name: String, cx: &mut App) {
    if let Some(dialog) = dialog.as_ref().and_then(WeakEntity::upgrade) {
        dialog.update(cx, |dialog, cx| {
            dialog.note.insert(0, name);
            cx.notify();
        });
    }
}

/// Marks the dialog just opened as one that takes something away for good.
pub fn destructive(dialog: &Option<WeakEntity<ChangeDialog>>, cx: &mut App) {
    if let Some(dialog) = dialog.as_ref().and_then(WeakEntity::upgrade) {
        dialog.update(cx, |dialog, cx| {
            dialog.destructive = true;
            cx.notify();
        });
    }
}

/// [`about`] and [`destructive`]: `name` is what is taken away.
pub fn takes_away(dialog: &Option<WeakEntity<ChangeDialog>>, name: String, cx: &mut App) {
    about(dialog, name, cx);
    destructive(dialog, cx);
}

/// The words for a failed change that needs nothing special.
pub fn describe(error: &Error) -> Wording {
    errors::describe_change(error)
}

/// A change that issues a credential, shown once under `title` when the
/// change is done, with when it expires if the answer says so. `send` returns
/// the change and its credential. Give the returned [`Done`] to
/// [`open_then`] or [`open_form`]. The dialog keeps the credential of the
/// change sent last, so a refused change or one whose outcome stays unknown
/// never shows it, and drops it when it closes; [`Secret`] wipes its memory.
/// A change that issues a credential only for some of its choices returns an
/// `Option` of one.
pub fn revealing<S: Into<Option<Secret>>>(
    title: &'static str,
    send: impl Fn(&Values, &mut App) -> Result<(MutationId, S), Wording> + 'static,
) -> (SendChange, Done) {
    let made: Rc<RefCell<Option<(MutationId, Secret)>>> = Rc::default();
    let sent = made.clone();
    let send: SendChange = Box::new(move |values, cx| {
        // A new change replaces the credential of the one sent before.
        *sent.borrow_mut() = None;
        let (id, secret) = send(values, cx)?;
        *sent.borrow_mut() = secret.into().map(|secret| (id, secret));
        Ok(id)
    });
    let shown: Done = Box::new(move |window, cx| {
        let Some((id, secret)) = made.borrow_mut().take() else {
            return;
        };
        let expires_at = Mutations::global(cx).read(cx).expires_at(id);
        secret_dialog::open_with(title, secret, text::dialogs::expiry(expires_at), window, cx);
    });
    (send, shown)
}
