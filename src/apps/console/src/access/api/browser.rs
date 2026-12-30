//! A browser sign-in uses the daemon's HttpOnly cookie.

use std::{future::Future, path::PathBuf};

use canaveral_sdk::{
    types::{Id, SessionPut, SessionPutDelivery},
    ApiOrigin, CanaveralClient, ConfigError, Credentials, Error, ErrorCode, Uuid,
};
use gpui_kit::Context;

use super::{client_options, Session};
/// The names of what is kept for the account in [`super::places`].
const KEPT: [&str; 4] = [
    "console-place",
    "console-project",
    "console-drafts-",
    "console-moves-",
];
const ACCOUNT: &str = "console-account";
/// Another name for each sign-in. The tabs of a browser share one cookie, so
/// a tab that was open before must not go on under the next sign-in.
const SIGN_IN: &str = "console-sign-in";

use crate::{
    bridge, browser,
    model::{
        errors::{self, Wording},
        session::{Attempt, ProfileRow, Session as State, SignedOut},
    },
};

#[derive(Clone)]
pub struct Connection(String);

impl Connection {
    pub fn browser(origin: String) -> Self {
        Self(origin)
    }

    /// By the names that the files of the desktop app have.
    pub fn text_size_file(&self) -> Option<PathBuf> {
        Some("console-text-size".into())
    }

    pub fn appearance_file(&self) -> Option<PathBuf> {
        Some("console-appearance/themes.json".into())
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

    /// Where the cluster is, without the scheme that the browser shows itself.
    pub fn title(&self) -> &str {
        let address = self.address.as_str();
        address.split_once("://").map_or(address, |(_, host)| host)
    }

    /// A page belongs to the one cluster that serves it.
    pub fn profiles(&self) -> &[ProfileRow] {
        &[]
    }

    pub fn uses_profiles(&self) -> bool {
        false
    }

    /// The account that signed in here last, so that nobody types its long ID
    /// twice.
    pub fn last_account(&self) -> Option<String> {
        browser::read(ACCOUNT.as_ref())
    }

    pub fn new_account(&self) -> Option<String> {
        None
    }

    /// Loads this tab anew when a person signs in or out in another one.
    pub(in crate::api) fn follow_other_tabs() {
        browser::reload_after_change(SIGN_IN);
    }

    /// Whether the browser still has the sign-in that this tab shows. The
    /// browser can be late to say that another tab changed it.
    pub(crate) fn is_current(&self) -> bool {
        self.sign_in == browser::read(SIGN_IN.as_ref())
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.sign_in = browser::read(SIGN_IN.as_ref());
        self.refreshing = None;
        self.refresh = super::pacing::Refresh::default();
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
            // Before the cookie changes, so no other tab sends with the new one.
            browser::remove(SIGN_IN.as_ref());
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
            let account = account_id.to_string();
            // A session that ended by itself left them for the same person.
            if browser::read(ACCOUNT.as_ref()).is_some_and(|last| last != account) {
                KEPT.into_iter().for_each(browser::remove_all);
            }
            browser::write(ACCOUNT.as_ref(), &account);
            browser::write(SIGN_IN.as_ref(), &Uuid::new_v4().to_string());
            Ok(())
        });
    }

    /// Others may use this browser too, so what the person left behind goes.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.send(cx, true, |client| async move {
            match client.sign_out().await {
                Err(error) if error.code() != Some(&ErrorCode::Unauthenticated) => Err(error),
                _ => {
                    browser::remove(SIGN_IN.as_ref());
                    KEPT.into_iter().for_each(browser::remove_all);
                    Ok(())
                }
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
