//! The signed-in account and its organisations. The account comes from the
//! session's `getMe`, the organisations' names from the shared list.

use std::rc::Rc;

use canaveral_sdk::types::OrganisationListItem;
use gpui_kit::{
    div, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ButtonKind, ButtonState, Symbol},
    model::{
        account::{membership_rows, organisation_names},
        errors, format,
        look::Tone,
        route::Route,
        text,
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    Navigate,
};

pub struct AccountScreen {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    navigate: Navigate,
    invitations: bool,
    /// The dialog this screen opened last, while it is open.
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: Vec<Subscription>,
}

impl AccountScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        let observing = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.observe(&organisations, |_, _, cx| cx.notify()),
        ];
        Self {
            session,
            organisations,
            navigate,
            invitations: false,
            dialog: None,
            _observing: observing,
        }
    }

    /// The organisations, whose names the memberships show.
    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The dialog this screen opened, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    pub fn show_invitations(&mut self, invitations: bool, cx: &mut Context<Self>) {
        if self.invitations != invitations {
            self.invitations = invitations;
            cx.notify();
        }
    }

    fn invitation_button(&self, cx: &Context<Self>) -> gpui_kit::AnyElement {
        kit::button_of(
            "accept-invitation",
            text::account::ACCEPT_INVITATION,
            ButtonKind::Usual,
            ButtonState::Ready,
            cx.listener(|this, _, window, cx| this.accept_invitation(window, cx)),
        )
        .into_any_element()
    }

    /// Opens the dialog that changes the account's name.
    pub fn change_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(me) = self.session.read(cx).state().me() else {
            return;
        };
        let version = me.account.version;
        let change = Change {
            title: text::account::CHANGE_NAME_TITLE,
            intro: text::account::CHANGE_NAME_INTRO,
            fields: vec![FieldSpec {
                id: "display-name",
                label: text::NAME,
                kind: Default::default(),
                secret: false,
                value: me.account.display_name.clone(),
            }],
            submit: text::account::SAVE,
            send: Box::new(move |values, cx| api::edit_me(version, &values[0], cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
            outcome: None,
        };
        self.dialog =
            Some(change_dialog::open_versioned(change, Default::default(), window, cx).downgrade());
    }

    /// Opens the dialog that accepts an invitation with a setup credential.
    pub fn accept_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = Change {
            title: text::account::ACCEPT_INVITATION,
            intro: text::account::ACCEPT_INVITATION_INTRO,
            fields: vec![FieldSpec {
                id: "credential",
                label: text::SETUP_CREDENTIAL,
                kind: Default::default(),
                secret: true,
                value: String::new(),
            }],
            submit: text::account::ACCEPT,
            send: Box::new(|values, cx| api::accept_invitation(&values[0], cx)),
            describe: errors::describe_invitation,
            clear_on_refusal: true,
            outcome: None,
        };
        self.open(change, window, cx);
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut App) {
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }
}

impl Render for AccountScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me().cloned() else {
            let texts = text::account_unavailable(self.session.read(cx).state());
            return super::signed_out_saying(texts, &self.session, cx);
        };
        if self.invitations {
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_4()
                .child(kit::quiet(text::account::ACCEPT_INVITATION_INTRO, cx))
                .child(self.invitation_button(cx))
                .into_any_element();
        }
        let account = &me.account;
        let about = text::account::about(account.operator, &format::date(account.created_at));
        let details = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(kit::person(&account.display_name, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_40()
                    .child(kit::spoken(
                        "name",
                        account.display_name.clone(),
                        kit::card_title(account.display_name.clone()),
                    ))
                    .child(kit::spoken("about", about.clone(), kit::quiet(about, cx))),
            )
            .child(kit::row(
                "account-actions",
                vec![
                    kit::button_of(
                        "change-name",
                        text::account::CHANGE_NAME,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, window, cx| this.change_name(window, cx)),
                    )
                    .into_any_element(),
                    self.invitation_button(cx),
                ],
            ));
        let navigate = self.navigate.clone();
        let organisations = self.organisations.clone();
        let list = kit::live(
            "organisations-list",
            self.organisations.read(cx).state(),
            kit::LiveText {
                loading: text::LOADING_ORGANISATIONS,
                empty: vec![text::NO_ORGANISATIONS.into()],
            },
            move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
            |items| {
                if me.memberships.is_empty() {
                    return kit::paragraphs("empty", vec![text::NO_ORGANISATIONS.into()], cx)
                        .into_any_element();
                }
                let cards = membership_rows(&me, &organisation_names(items))
                    .into_iter()
                    .map(|row| {
                        let role = text::role(&row.role);
                        let (navigate, to) = (navigate.clone(), Route::Organisation(row.id));
                        kit::Item::new(
                            ElementId::Name(format!("open-{}", row.id).into()),
                            Symbol::Organisation,
                            row.organisation,
                            role.to_owned(),
                        )
                        .open(Rc::new(move |window, cx| navigate(to, window, cx)))
                    })
                    .collect();
                kit::items("memberships", text::ORGANISATIONS_SECTION, cards, cx).into_any_element()
            },
            cx,
        );
        let session = self.session.read(cx);
        let words = text::connection(session.state(), session.address(), session.profile());
        let connected = words.into_iter().next().unwrap_or_default();
        let navigate = self.navigate.clone();
        let connection = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(kit::status("connection-state", Tone::Active, connected, cx))
            .child(kit::button_of(
                "open-connection",
                text::account::CONNECTION,
                ButtonKind::Usual,
                ButtonState::Ready,
                move |_, window, cx| navigate(Route::Connection, window, cx),
            ));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::card(
                "account",
                text::ACCOUNT_SECTION,
                None,
                vec![details.into_any_element()],
            ))
            .child(kit::wide_section(
                "organisations",
                text::ORGANISATIONS_SECTION,
                list,
                cx,
            ))
            .child(kit::technical(
                "account-technical",
                kit::fields(
                    "details",
                    vec![(text::ACCOUNT_ID, account.id.to_string())],
                    cx,
                ),
                window,
                cx,
            ))
            .child(connection)
            .into_any_element()
    }
}
