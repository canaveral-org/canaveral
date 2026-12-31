//! One permanent virtual machine, reached from the Virtual machines screen:
//! its spec under plain labels, its conditions and replicas, and its edit,
//! management and deletion. It says what the API does not offer yet.

use std::rc::Rc;

use canaveral_sdk::types::{Id, Node, VmResource};
use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Subscription, WeakEntity,
    Window,
};

use crate::{
    api::{self, Kind, Live, Session, WithSpec, live},
    kit::{self, ButtonKind, ButtonState, Gap, OnSelect},
    model::{
        look::Kind as LookKind,
        route::Route,
        specs,
        text::{permanent as shared, vms as words},
    },
};

use super::{
    Navigate,
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, Reload},
    vms::{VmText, vm_choices, vm_fields, vm_form},
};

pub struct VmScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    vm: Entity<Live<WithSpec<VmResource>>>,
    machines: Option<(Entity<Live<Vec<Node>>>, Subscription)>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl VmScreen {
    pub fn new(
        organisation: Id,
        project: Id,
        id: Id,
        navigate: Navigate,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let vm = live::vm(organisation, project, id, cx);
        let mut screen = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| this.follow(cx)),
                cx.observe(&vm, |this, _, cx| this.follow(cx)),
            ],
            organisation,
            project,
            id,
            session,
            vm,
            machines: None,
            navigate,
            dialog: None,
        };
        screen.follow(cx);
        screen
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let knows_machine = self
            .vm
            .read(cx)
            .state()
            .loaded()
            .and_then(|read| words::machine(&read.resource))
            .is_some();
        let operator = self
            .session
            .read(cx)
            .state()
            .me()
            .is_some_and(|me| me.account.operator);
        if !knows_machine || !operator {
            self.machines = None;
        } else if self.machines.is_none() {
            let machines = live::nodes(cx);
            let observing = cx.observe(&machines, |_, _, cx| cx.notify());
            self.machines = Some((machines, observing));
        }
        cx.notify();
    }

    fn running_on<'a>(&self, vm: &VmResource, cx: &'a gpui_kit::App) -> Option<&'a str> {
        let id = words::machine(vm)?;
        self.machines
            .as_ref()?
            .0
            .read(cx)
            .state()
            .loaded()?
            .iter()
            .find(|machine| machine.id == id)
            .map(|machine| machine.name.as_str())
    }

    pub fn vm(&self) -> &Entity<Live<WithSpec<VmResource>>> {
        &self.vm
    }

    /// The dialog that changes the virtual machine, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
        if let Some(read) = self.loaded(cx) {
            change_dialog::about(&self.dialog, read.resource.spec.name, cx);
        }
    }

    /// Reads the virtual machine again, and the list it is in.
    fn reload(&self) -> Reload {
        let (organisation, project, vm) = (self.organisation, self.project, self.vm.clone());
        Rc::new(move |cx| {
            vm.update(cx, |live, cx| live.reload(cx));
            live::reload_vms(organisation, project, cx);
        })
    }

    fn place(&self) -> api::Place {
        (self.organisation, self.project, self.id)
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<VmResource>> {
        self.vm.read(cx).state().loaded().cloned()
    }

    /// Opens the form that edits the virtual machine, filled in as it was
    /// read.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let fill = specs::vm_fill(&read.resource.spec);
        let (place, version, reload) = (self.place(), read.revision.clone(), self.reload());
        let spec = read.spec;
        let change = Change::new(
            words::EDIT_TITLE,
            words::EDIT_INTRO,
            vm_fields(VmText {
                name: fill.name,
                image: fill.image,
                resources: fill.resources,
                secrets: fill.secrets,
                volumes: fill.volumes,
            }),
            shared::SAVE,
            Box::new(move |values, cx| {
                let entry = specs::vm(&vm_form(values))?;
                let reload = reload.clone();
                api::edit_vm(
                    place,
                    version.clone(),
                    &spec,
                    &entry,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        self.open(
            change,
            vm_choices(fill.architecture, fill.platform),
            None,
            window,
            cx,
        );
    }

    /// Opens the dialog that edits the spec as JSON.
    pub fn edit_as_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let change = permanent::edit_as_json(
            Kind::Vm,
            words::EDIT_JSON_TITLE,
            self.place(),
            permanent::fixed(read.revision),
            api::spec_text(&read.spec),
            self.reload(),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that changes who manages the virtual machine.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, form) = permanent::manage(
            Kind::Vm,
            self.place(),
            permanent::fixed(read.revision),
            self.reload(),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that deletes the virtual machine, then goes back to
    /// the list.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, done) = permanent::delete(
            Kind::Vm,
            (words::DELETE_TITLE, words::DELETE_INTRO),
            self.place(),
            permanent::fixed(read.revision),
            self.reload(),
            (self.navigate.clone(), Route::VirtualMachines),
        );
        self.open(change, Form::default(), Some(done), window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    pub(crate) fn heading(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let read = self.vm.read(cx).state().loaded()?;
        let name = &read.resource.spec.name;
        let edit = kit::button_of(
            "edit",
            shared::EDIT,
            ButtonKind::Usual,
            ButtonState::Ready,
            cx.listener(|this, _, window, cx| this.edit(window, cx)),
        )
        .named(shared::edit_name(name));
        let commands = [
            (
                shared::EDIT_TEXT,
                Self::edit_as_json as fn(&mut Self, &mut Window, &mut Context<Self>),
            ),
            (shared::WHO_MANAGES, Self::manage),
            (shared::REMOVE, Self::delete),
        ];
        let entries = commands.into_iter().map(|(label, command)| {
            let screen = cx.weak_entity();
            let select: OnSelect = Rc::new(move |window, cx| {
                let _ = screen.update(cx, |this, cx| command(this, window, cx));
            });
            (label.into(), select)
        });
        let more = kit::more(
            "vm-more",
            crate::model::text::row_actions(name),
            true,
            entries.collect(),
        );
        Some(
            kit::detail_heading(
                LookKind::Vm,
                name.clone(),
                Some(words::standing(&read.resource)),
                vec![edit.into_any_element(), more.into_any_element()],
                cx,
            )
            .into_any_element(),
        )
    }
}

impl Render for VmScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let vm = self.vm.clone();
        let loaded = self.loaded(cx);
        let overview = loaded.as_ref().and_then(|read| {
            let vm = &read.resource;
            let notes = words::summary(vm, self.running_on(vm, cx));
            (!notes.is_empty()).then(|| kit::paragraphs("vm-overview", notes, cx))
        });
        let add_volume = loaded
            .as_ref()
            .filter(|read| read.resource.spec.workload.config.volumes.is_empty())
            .map(|_| {
                kit::add_button(
                    "add-volume",
                    words::ADD_VOLUME,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.edit(window, cx)),
                )
            });
        let technical = loaded.as_ref().map(|read| {
            let fields = kit::fields("vm-technical-fields", words::technical(&read.resource), cx);
            kit::technical("vm-technical", fields, window, cx).into_any_element()
        });
        let details = kit::live(
            "vm-data",
            self.vm.read(cx).state(),
            kit::LiveText {
                loading: words::VM_LOADING,
                empty: vec![words::VM_EMPTY.into()],
            },
            move |_, _, cx| vm.update(cx, |live, cx| live.try_again(cx)),
            |read| {
                let rows = words::details(&read.resource)
                    .into_iter()
                    .map(|(name, value)| kit::SettingRow::new(name, name, value))
                    .collect();
                kit::wide_section(
                    "vm-settings",
                    words::SETTINGS_SECTION,
                    kit::column("settings", Gap::Small)
                        .child(kit::setting_rows(
                            "vm-fields",
                            words::SETTINGS_SECTION,
                            rows,
                            cx,
                        ))
                        .children(add_volume)
                        .child(kit::quiet_line("vm-capabilities", words::CAPABILITIES, cx)),
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        kit::page("vm-page")
            .children(overview)
            .child(details)
            .children(technical)
            .into_any_element()
    }
}
