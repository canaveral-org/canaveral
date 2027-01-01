//! The browser signs in to the installation serving this page.

use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Subscription, Window,
};

use crate::{
    api::Session,
    kit::{self, ButtonKind, ButtonState, Field, Gap},
    model::{errors::Wording, forms, session::Attempt, text},
};

pub struct ConnectionScreen {
    session: Entity<Session>,
    account: Field,
    password: Field,
    refused: Option<Wording>,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let account = Field::new("account-id", text::ACCOUNT_ID, false, window, cx);
        let password = Field::new("password", text::PASSWORD, true, window, cx);
        if let Some(last) = session.read(cx).last_account() {
            account.set(&last, window, cx);
        }
        let mut subscriptions = vec![cx.observe(&session, |_, _, cx| cx.notify())];
        for field in [&account, &password] {
            subscriptions.push(field.on_submit(window, cx, Self::sign_in));
        }
        Self {
            session,
            account,
            password,
            refused: None,
            _subscriptions: subscriptions,
        }
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.read(cx).state().can_sign_in()
            || self.session.read(cx).attempt().is_sending()
        {
            return;
        }
        match forms::account_id(&self.account.value(cx)) {
            Ok(account) => {
                self.refused = None;
                let password = self.password.value(cx);
                self.password.clear(window, cx);
                self.session
                    .update(cx, |session, cx| session.sign_in(account, password, cx));
            }
            Err(error) => {
                self.refused = Some(error);
                cx.notify();
            }
        }
    }

    fn form(&self, address: &str, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let form = kit::column("sign-in-fields", Gap::Related)
            .child(self.account.render(cx))
            .child(self.password.render(cx))
            .child(kit::button_of(
                "sign-in",
                if sending {
                    text::SIGNING_IN
                } else {
                    text::SIGN_IN
                },
                ButtonKind::Main,
                busy(sending),
                cx.listener(|this, _, window, cx| this.sign_in(window, cx)),
            ));
        kit::wide_section("sign-in-form", text::sign_in_to(address), form, cx).into_any_element()
    }
}

fn busy(sending: bool) -> ButtonState<'static> {
    if sending {
        ButtonState::Busy
    } else {
        ButtonState::Ready
    }
}

impl Render for ConnectionScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let state = session.state().clone();
        let address = session.address().to_owned();
        let sending = session.attempt().is_sending();
        let refused = self.refused.as_ref().or(match session.attempt() {
            Attempt::Failed(wording) => Some(wording),
            _ => None,
        });
        let mut screen = kit::page("connection-page")
            .children(refused.map(|wording| kit::problem("problem", wording, cx)));
        if state.can_sign_in() {
            return screen.child(self.form(&address, sending, cx));
        }
        screen = screen.child(kit::paragraphs(
            "connection",
            text::connection(&state, &address, None),
            cx,
        ));
        if state.me().is_some() {
            screen.child(kit::button_of(
                "sign-out",
                if sending {
                    text::SIGNING_OUT
                } else {
                    text::SIGN_OUT
                },
                ButtonKind::Usual,
                busy(sending),
                cx.listener(|this, _, _, cx| {
                    this.session.update(cx, |session, cx| session.sign_out(cx));
                }),
            ))
        } else if state.can_retry() {
            screen.child(kit::button_of(
                "retry-connection",
                text::TRY_AGAIN,
                ButtonKind::Main,
                busy(sending),
                cx.listener(|this, _, _, cx| {
                    this.session
                        .update(cx, |session, cx| session.retry_connection(cx));
                }),
            ))
        } else {
            screen
        }
    }
}
