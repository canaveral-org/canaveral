//! One permanent virtual machine, reached from the Virtual machines screen:
//! its spec under plain labels, its conditions and replicas, and its edit,
//! management and deletion, and its screen, which a person opens to see it and
//! type on it. It says what is not offered yet.

use std::rc::Rc;

use canaveral_sdk::types::{Id, VmResource};
use gpui_kit::{
    div, AnyElement, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, ScreenState, Session, WithSpec},
    kit::{self, screen::Input},
    model::{
        route::Route,
        screen_keys::CONTROL_ALT_DELETE,
        specs,
        text::{permanent as shared, vms as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, Reload},
    vms::{vm_choices, vm_fields, vm_form, VmText},
    Navigate,
};

pub struct VmScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    vm: Entity<Live<WithSpec<VmResource>>>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    screen: Option<OpenScreen>,
    _observing: [Subscription; 2],
}

/// The screen while a person has it open.
struct OpenScreen {
    connection: Entity<api::VmScreen>,
    view: Entity<kit::screen::Screen>,
    /// Who opened it: nobody else may go on using it.
    epoch: Option<u64>,
    _pictures: Subscription,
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
        Self {
            _observing: [
                cx.observe(&session, |this, session, cx| {
                    let epoch = session.read(cx).epoch();
                    this.screen.take_if(|screen| screen.epoch != epoch);
                    cx.notify();
                }),
                cx.observe(&vm, |_, _, cx| cx.notify()),
            ],
            organisation,
            project,
            id,
            session,
            vm,
            navigate,
            dialog: None,
            screen: None,
        }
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
        let (place, version, reload) = (self.place(), read.resource.version, self.reload());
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
                api::edit_vm(place, version, &spec, &entry, move |cx| reload(cx), cx)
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
            permanent::fixed(read.resource.version),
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
            permanent::fixed(read.resource.version),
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
            permanent::fixed(read.resource.version),
            self.reload(),
            (self.navigate.clone(), Route::VirtualMachines),
        );
        self.open(change, Form::default(), Some(done), window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// Opens the dialog that stops the virtual machine, or starts it again.
    pub fn switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let stop = read.resource.spec.workload.config.stopped != Some(true);
        let (title, intro, submit) = match stop {
            true => (words::STOP_TITLE, words::STOP_INTRO, words::STOP),
            false => (words::START_TITLE, words::START_INTRO, words::START),
        };
        let (place, version, reload) = (self.place(), read.resource.version, self.reload());
        let change = Change::new(
            title,
            intro,
            Vec::new(),
            submit,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                let done = move |cx: &mut gpui_kit::App| reload(cx);
                api::set_stopped(Kind::Vm, place, version, &read.spec, stop, done, cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// What the connection to the screen says, while it is open.
    pub fn screen(&self) -> Option<&Entity<api::VmScreen>> {
        self.screen.as_ref().map(|screen| &screen.connection)
    }

    /// Connects to the screen and puts the keyboard on it.
    pub fn open_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .loaded(cx)
            .map(|read| words::screen_name(&read.resource.spec.name))
            .unwrap_or_default();
        let connection = api::VmScreen::open(self.place(), cx);
        let inputs = connection.clone();
        let view = kit::screen::Screen::build(
            name,
            move |input, cx| {
                let connection = inputs.read(cx);
                match input {
                    Input::Keys(presses) => connection.press(presses),
                    Input::Pointer { at, buttons } => connection.point(at, buttons),
                }
            },
            window,
            cx,
        );
        window.focus(&view.focus_handle(cx), cx);
        self.screen = Some(OpenScreen {
            _pictures: cx.observe(&connection, |this, connection, cx| {
                if let (ScreenState::Shown(picture), Some(screen)) =
                    (connection.read(cx).state().clone(), &this.screen)
                {
                    screen.view.update(cx, |view, cx| {
                        view.show(picture.width, picture.height, picture.pixels.clone(), cx)
                    });
                }
                cx.notify();
            }),
            connection,
            view,
            epoch: self.session.read(cx).epoch(),
        });
        cx.notify();
    }

    pub fn close_screen(&mut self, cx: &mut Context<Self>) {
        self.screen = None;
        cx.notify();
    }

    fn screen_part(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = |cx: &mut Context<Self>| {
            kit::action(
                "open-screen",
                words::OPEN_SCREEN,
                None,
                true,
                cx.listener(|this, _, window, cx| this.open_screen(window, cx)),
            )
            .into_any_element()
        };
        let part = div().flex().flex_col().gap_3();
        let Some(OpenScreen {
            connection, view, ..
        }) = &self.screen
        else {
            return part
                .child(kit::paragraphs(
                    "screen-intro",
                    vec![words::SCREEN_INTRO.into()],
                    cx,
                ))
                .child(open(cx))
                .into_any_element();
        };
        let state = connection.read(cx).state().clone();
        if let ScreenState::Ended(wording) = state {
            return part
                .child(kit::announcement("screen-state", wording.what.to_string()))
                .child(kit::paragraphs(
                    "screen-ended",
                    vec![wording.what.into(), wording.then.into()],
                    cx,
                ))
                .child(open(cx))
                .into_any_element();
        }
        let shown = matches!(state, ScreenState::Shown(_));
        let said = if shown {
            words::SCREEN_OPEN
        } else {
            words::SCREEN_CONNECTING
        };
        part.child(kit::announcement("screen-state", said))
            .child(kit::row(
                "screen-actions",
                vec![
                    kit::action(
                        "close-screen",
                        words::CLOSE_SCREEN,
                        None,
                        true,
                        cx.listener(|this, _, _, cx| this.close_screen(cx)),
                    )
                    .into_any_element(),
                    kit::action(
                        "control-alt-delete",
                        words::CONTROL_ALT_DELETE,
                        None,
                        shown,
                        cx.listener(|this, _, _, cx| {
                            if let Some(screen) = &this.screen {
                                screen.connection.read(cx).press(CONTROL_ALT_DELETE);
                            }
                        }),
                    )
                    .into_any_element(),
                ],
            ))
            .child(view.clone())
            .child(kit::paragraphs(
                "screen-keys",
                vec![if shown {
                    words::SCREEN_KEYS.into()
                } else {
                    words::SCREEN_CONNECTING.into()
                }],
                cx,
            ))
            .into_any_element()
    }

    fn actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let spec = self.loaded(cx).map(|read| read.resource.spec);
        let stopped = spec
            .as_ref()
            .is_some_and(|spec| spec.workload.config.stopped == Some(true));
        let name = spec.map(|spec| spec.name).unwrap_or_default();
        kit::row(
            "vm-changes",
            vec![
                kit::action(
                    "switch",
                    if stopped { words::START } else { words::STOP },
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.switch(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "edit",
                    shared::EDIT,
                    Some(shared::edit_name(&name)),
                    true,
                    cx.listener(|this, _, window, cx| this.edit(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "edit-json",
                    shared::EDIT_JSON,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.edit_as_json(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "manage",
                    shared::MANAGE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.manage(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "delete",
                    shared::DELETE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.delete(window, cx)),
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }
}

impl Render for VmScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let vm = self.vm.clone();
        let loaded = self.vm.read(cx).state().loaded().is_some();
        let actions = loaded.then(|| self.actions(cx));
        let details = kit::live(
            "vm-data",
            self.vm.read(cx).state(),
            kit::LiveText {
                loading: words::VM_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| vm.update(cx, |live, cx| live.reload(cx)),
            |read| kit::fields("vm-fields", words::details(&read.resource), cx).into_any_element(),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::section(
                "details",
                words::DETAILS_SECTION,
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(actions)
                    .child(details),
                cx,
            ))
            .children(loaded.then(|| {
                kit::wide_section("vm-screen", words::SCREEN_SECTION, self.screen_part(cx), cx)
            }))
            .child(kit::section(
                "vm-gaps",
                words::GAPS_SECTION,
                kit::paragraphs("gaps", words::gaps(), cx),
                cx,
            ))
            .into_any_element()
    }
}
