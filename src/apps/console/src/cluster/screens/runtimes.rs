//! What a machine with Canaveral OS can have besides its system, such as what
//! runs containers, and why it cannot have or use one. The list comes from the
//! machine, so a new runtime shows up without a change to this file.

use canaveral_sdk::types::{Id, NodeRuntime, NodeSystem};
use gpui_kit::{
    AnyElement, Context, ElementId, Entity, IntoElement, ParentElement as _, Render, Subscription,
    WeakEntity, Window, div, prelude::FluentBuilder as _,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, ButtonKind, ButtonState},
    model::text::nodes as words,
};

use super::change_dialog::{self, Change, ChangeDialog, CheckSpec, Form};

pub struct RuntimesScreen {
    session: Entity<Session>,
    id: Id,
    read: Option<(Entity<Live<NodeSystem>>, Subscription)>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

impl RuntimesScreen {
    pub fn new(id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |_, _, cx| cx.notify());
        Self {
            session,
            id,
            read: None,
            dialog: None,
            _session: observing,
        }
    }

    /// Starts reading when this is drawn for an operator, so that the part of
    /// a machine that is closed reads nothing.
    fn start(&mut self, cx: &mut Context<Self>) {
        let me = self.session.read(cx).state().me();
        if !me.is_some_and(|me| me.account.operator) {
            self.read = None;
        } else if self.read.is_none() {
            let live = live::node_system(self.id, cx);
            let observing = cx.observe(&live, |_, _, cx| cx.notify());
            self.read = Some((live, observing));
        }
    }

    pub fn reload(&self, cx: &mut Context<Self>) {
        if let Some((live, _)) = &self.read {
            live.update(cx, |live, cx| live.reload(cx));
        }
    }

    /// The dialog that chooses, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Opens the dialog with a box for each runtime that this machine has or
    /// can have. It starts with what is chosen now.
    pub fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((live, _)) = &self.read else {
            return;
        };
        let live = live.clone();
        let Some(system) = live
            .read(cx)
            .state()
            .loaded()
            .and_then(|it| it.system.as_ref())
        else {
            return;
        };
        let (id, boot) = (self.id, system.boot_id);
        let on_offer: Vec<_> = offered(system.runtimes.as_deref().unwrap_or_default())
            .cloned()
            .collect();
        let seen: Vec<_> = on_offer
            .iter()
            .filter(|runtime| runtime.chosen)
            .map(|runtime| runtime.id.clone())
            .collect();
        let form = Form {
            checks: (
                words::RUNTIMES,
                on_offer
                    .iter()
                    .map(|runtime| CheckSpec {
                        id: format!("runtime-{}", runtime.id).into(),
                        label: words::runtime_name(runtime).to_owned().into(),
                        checked: runtime.chosen,
                    })
                    .collect(),
            ),
            ..Form::default()
        };
        let change = Change {
            outcome: Some(words::runtimes_chosen),
            ..Change::new(
                words::CHOOSE_RUNTIMES,
                words::CHOOSE_RUNTIMES_INTRO,
                Vec::new(),
                words::SAVE,
                Box::new(move |values, cx| {
                    let chosen: Vec<_> = on_offer
                        .iter()
                        .zip(&values.checks)
                        .filter(|(_, checked)| **checked)
                        .map(|(runtime, _)| runtime.id.clone())
                        .collect();
                    api::choose_runtimes(&live, id, boot, seen.clone(), chosen, cx)
                }),
            )
        };
        self.dialog = Some(change_dialog::open_versioned(change, form, window, cx).downgrade());
    }

    fn list(&self, report: &NodeSystem, cx: &Context<Self>) -> AnyElement {
        // Another system than Canaveral OS, or an older version of it.
        let Some((system, runtimes)) = report
            .system
            .as_ref()
            .and_then(|system| Some((system, system.runtimes.as_ref()?)))
        else {
            return div().into_any_element();
        };
        let rows = runtimes
            .iter()
            .map(|runtime| {
                let id = ElementId::Name(format!("runtime-{}", runtime.id).into());
                let row = kit::SettingRow::new(
                    id,
                    words::runtime_name(runtime).to_owned(),
                    words::runtime_state(runtime),
                );
                match words::runtime_why(runtime) {
                    Some(why) => row.note(why.to_owned()),
                    None => row,
                }
            })
            .collect();
        let why_not = words::cannot_choose(report);
        let choose = kit::button_of(
            "choose-runtimes",
            words::CHOOSE_RUNTIMES,
            ButtonKind::Usual,
            ButtonState::available(why_not.is_none(), why_not.unwrap_or_default()),
            cx.listener(|this, _, window, cx| this.choose(window, cx)),
        );
        let content = kit::column("runtimes-content", kit::Gap::Group)
            .child(kit::paragraphs(
                "runtimes-intro",
                vec![words::RUNTIMES_INTRO.into()],
                cx,
            ))
            .map(|this| {
                if runtimes.is_empty() {
                    let text = words::no_runtimes(system);
                    return this.child(kit::quiet_line("runtimes-empty", text, cx));
                }
                this.child(kit::setting_rows("runtimes", words::RUNTIMES, rows, cx))
                    .child(choose)
            });
        kit::section("optional-runtimes", words::RUNTIMES, content, cx).into_any_element()
    }
}

/// What can be ticked: what the machine has, and what it can have.
fn offered(runtimes: &[NodeRuntime]) -> impl Iterator<Item = &NodeRuntime> {
    runtimes
        .iter()
        .filter(|runtime| runtime.chosen || runtime.unavailable.is_none())
}

impl Render for RuntimesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.start(cx);
        let Some((live, _)) = &self.read else {
            return div().into_any_element();
        };
        let again = live.clone();
        kit::live(
            "runtimes-data",
            live.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_RUNTIMES,
                empty: Vec::new(),
            },
            move |_, _, cx| again.update(cx, |live, cx| live.try_again(cx)),
            |report| self.list(report, cx),
            cx,
        )
        .into_any_element()
    }
}
