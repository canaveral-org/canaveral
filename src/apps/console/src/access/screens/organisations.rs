//! The organisations the account can see, and a new one for an operator.

use std::rc::Rc;

use canaveral_sdk::types::OrganisationListItem;
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, MainAction, OnSelect, Symbol},
    model::{
        errors,
        look::Tone,
        route::Route,
        text,
        text::{members, organisations as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, FieldSpec, Form},
    Navigate,
};

pub struct OrganisationsScreen {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl OrganisationsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&organisations, |_, _, cx| cx.notify()),
            ],
            session,
            organisations,
            navigate,
            dialog: None,
        }
    }

    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The dialog that creates an organisation, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// "New organisation" for the bar above, for an operator.
    pub fn main_action(this: &Entity<Self>, cx: &App) -> Option<MainAction> {
        let me = this.read(cx).session.read(cx).state().me()?;
        let this = this.clone();
        me.account.operator.then(|| MainAction {
            id: "new-organisation",
            label: words::NEW,
            enabled: true,
            on_click: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create(window, cx));
            }),
        })
    }

    /// Opens the dialog that creates an organisation. The API lets only an
    /// operator create one. The setup credential of an owner who is someone
    /// else is shown once, when the organisation is there.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (send, shown) = change_dialog::revealing(members::SETUP_CREDENTIAL, |values, cx| {
            let owner = values.choices[0].ok_or(errors::CHOICE_MISSING)?;
            api::create_organisation(&values.text[0], owner == words::INVITED, cx)
        });
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![FieldSpec {
                id: "organisation-name",
                label: text::NAME,
                kind: Default::default(),
                secret: false,
                value: String::new(),
            }],
            words::CREATE,
            send,
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "first-owner",
                name: words::OWNER_SETUP,
                options: words::FIRST_OWNERS
                    .map(|(id, owner)| (id.into(), owner.into()))
                    .into(),
                selected: None,
            }],
            ..Form::default()
        };
        let dialog = change_dialog::open_form(change, form, Some(shown), window, cx);
        self.dialog = Some(dialog.downgrade());
    }
}

/// An organisation by its name, with how many people and projects it has.
fn card(item: &OrganisationListItem, open: OnSelect, cx: &App) -> AnyElement {
    let id = |part: &str| ElementId::Name(format!("{part}-{}", item.id).into());
    let counts = div()
        .flex()
        .flex_wrap()
        .gap_3()
        .child(kit::counted(Symbol::People, words::members(item), cx))
        .child(kit::counted(Symbol::Projects, words::projects(item), cx));
    let about = div()
        .flex()
        .flex_col()
        .gap_2()
        .min_w_0()
        .child(kit::card_title(item.name.clone()))
        .child(counts)
        // Most are active, so only another state is worth a line.
        .children(
            words::unusual(item).map(|state| kit::status(id("state"), Tone::Idle, state, cx)),
        );
    let head = div()
        .flex()
        .gap_3()
        .min_w_0()
        .child(kit::symbol_tile(Symbol::Organisation, cx))
        .child(about);
    kit::card(
        id("open"),
        words::card_name(item),
        Some(open),
        vec![head.into_any_element()],
    )
    .into_any_element()
}

impl Render for OrganisationsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let organisations = self.organisations.clone();
        let navigate = self.navigate.clone();
        let list = kit::live(
            "organisations-data",
            self.organisations.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING_ORGANISATIONS,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
            |items| {
                let cards = items.iter().map(|item| {
                    let navigate = navigate.clone();
                    let route = Route::Organisation(item.id);
                    card(
                        item,
                        Rc::new(move |window, cx| navigate(route, window, cx)),
                        cx,
                    )
                });
                kit::cards("organisations", words::LIST, cards.collect()).into_any_element()
            },
            cx,
        );
        list.into_any_element()
    }
}
