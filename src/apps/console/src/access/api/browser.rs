//! A browser sign-in uses the daemon's HttpOnly cookie.

use std::future::Future;

use canaveral_sdk::{
    types::{Id, SessionPut, SessionPutDelivery},
    ApiOrigin, CanaveralClient, ConfigError, Credentials, Error, ErrorCode, Uuid,
};
use gpui_kit::Context;

use super::{client_options, Session};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session::{Attempt, Session as State, SignedOut},
    },
};

#[derive(Clone)]
pub struct Connection(String);

impl Connection {
    pub fn browser(origin: String) -> Self {
        Self(origin)
    }

    pub(super) fn address(&self) -> String {
        self.0.clone()
    }

    fn client(&self) -> Result<CanaveralClient, Wording> {
        let url = self
            .0
            .parse()
            .map_err(|_| errors::config(ConfigError::InvalidOrigin))?;
        let origin = ApiOrigin::new(url).map_err(errors::config)?;
        CanaveralClient::new(client_options(origin, Credentials::browser_session()))
            .map_err(errors::config)
    }
}

impl Session {
    pub fn profile(&self) -> Option<&str> {
        None
    }

    pub fn new_account(&self) -> Option<String> {
        None
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.refreshing = None;
        self.refresh = super::live::Refresh::default();
        self.client = None;
        self.set(State::Connecting, cx);
        match self.connection.client() {
            Ok(client) => {
                self.client = Some(client);
                self.read_me(cx);
            }
            Err(error) => self.set(State::SignedOut(SignedOut::Unusable(error)), cx),
        }
    }

    pub fn sign_in(&mut self, account_id: Id, password: String, cx: &mut Context<Self>) {
        self.send(cx, false, move |client| async move {
            client
                .sign_in(
                    Uuid::new_v4(),
                    SessionPut {
                        account_id,
                        password,
                        delivery: SessionPutDelivery::Cookie,
                    },
                )
                .await?;
            Ok(())
        });
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.send(cx, true, |client| async move {
            match client.sign_out().await {
                Ok(_) => Ok(()),
                Err(error) if error.code() == Some(&ErrorCode::Unauthenticated) => Ok(()),
                Err(error) => Err(error),
            }
        });
    }

    fn send<F>(
        &mut self,
        cx: &mut Context<Self>,
        signing_out: bool,
        work: impl FnOnce(CanaveralClient) -> F,
    ) where
        F: Future<Output = Result<(), Error>> + 'static,
    {
        if self.attempt.is_sending() {
            return;
        }
        let client = match self.connection.client() {
            Ok(client) => client,
            Err(wording) => {
                self.attempt = Attempt::Failed(wording);
                cx.notify();
                return;
            }
        };
        self.attempt = Attempt::Sending;
        self.ending_sign_in = signing_out;
        cx.notify();
        let task = bridge::run(cx, work(client));
        self.working = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                this.ending_sign_in = false;
                match result {
                    Ok(()) => {
                        this.attempt = Attempt::Idle;
                        this.connect(cx);
                    }
                    Err(error) => {
                        this.attempt = Attempt::Failed(errors::describe_without_receipt(&error));
                        cx.notify();
                    }
                }
            });
        }));
    }
}
