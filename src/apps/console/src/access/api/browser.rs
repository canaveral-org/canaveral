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
/// Whose sign-in the browser has, with another name for each. The tabs share
/// one cookie, so a tab that was open before must not go on under the next
/// sign-in. It is only for what the browser keeps: the API itself refuses a
/// request that is meant for another account.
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

    /// A client for whoever is signed in, or only for `account`.
    fn client(&self, account: Option<Id>) -> Result<CanaveralClient, Wording> {
        let url = self
            .0
            .parse()
            .map_err(|_| errors::config(ConfigError::InvalidOrigin))?;
        let origin = ApiOrigin::new(url).map_err(errors::config)?;
        let credentials = account.map_or_else(
            Credentials::browser_session,
            Credentials::browser_session_of,
        );
        CanaveralClient::new(client_options(origin, credentials)).map_err(errors::config)
    }
}

/// Removes what is kept for the accounts that `goes` picks. The account comes
/// after the start of the name, or else first in the text.
fn forget(goes: impl Fn(Option<Id>) -> bool) {
    for start in KEPT {
        for name in browser::names(start) {
            let text = browser::read(name.as_ref()).unwrap_or_default();
            let of = if start.ends_with('-') {
                name[start.len()..].get(..36)
            } else {
                text.split(' ').next()
            };
            if goes(of.and_then(|of| of.parse().ok())) {
                browser::remove(name.as_ref());
            }
        }
    }
}

/// Says to every tab that someone signed in, or out.
fn mark(account: Option<Id>) -> String {
    let account = account.map_or_else(|| "nobody".into(), |account| account.to_string());
    let sign_in = format!("{account} {}", Uuid::new_v4());
    browser::write(SIGN_IN.as_ref(), &sign_in);
    sign_in
}

fn signed_in(account: Id) -> String {
    browser::write(ACCOUNT.as_ref(), &account.to_string());
    // Before what others left goes, so that their tabs keep nothing after it.
    let sign_in = mark(Some(account));
    forget(|of| of != Some(account));
    sign_in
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
    pub(super) fn is_current(&self) -> bool {
        self.sign_in.is_some() && self.sign_in == browser::read(SIGN_IN.as_ref())
    }

    /// The API said who is signed in. From here on this tab only acts for them.
    pub(super) fn confirm_account(&mut self, account: Id) {
        if let Ok(client) = self.connection.client(Some(account)) {
            self.client = Some(client);
        }
        let now = browser::read(SIGN_IN.as_ref());
        if now != self.sign_in {
            // Another tab changed it since, and this one is about to load anew.
            self.sign_in = None;
        } else if now.is_none_or(|now| !now.starts_with(&account.to_string())) {
            self.sign_in = Some(signed_in(account));
        }
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.sign_in = browser::read(SIGN_IN.as_ref());
        self.refreshing = None;
        self.refresh = super::pacing::Refresh::default();
        self.client = None;
        self.set(State::Connecting, cx);
        match self.connection.client(None) {
            Ok(client) => {
                self.client = Some(client);
                self.read_me(cx);
            }
            Err(error) => self.set(State::SignedOut(SignedOut::Unusable(error)), cx),
        }
    }

    pub fn sign_in(&mut self, account_id: Id, password: String, cx: &mut Context<Self>) {
        let client = self.connection.client(None);
        self.send(cx, false, client, move |client| async move {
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
            // A session that ended by itself left things for the same person.
            signed_in(account_id);
            Ok(())
        });
    }

    /// Others may use this browser too, so what the person left behind goes.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        let me = self.state.me().or(self.disconnected_me.as_ref());
        let Some(account) = me.map(|me| me.account.id) else {
            return self.connect(cx);
        };
        let client = self.connection.client(Some(account));
        let own = self.sign_in.clone();
        self.send(cx, true, client, |client| async move {
            match client.sign_out().await {
                Err(error) if error.code() != Some(&ErrorCode::Unauthenticated) => Err(error),
                _ => {
                    // Someone else can have signed in since.
                    if own.is_some() && own == browser::read(SIGN_IN.as_ref()) {
                        mark(None);
                    }
                    forget(|of| of == Some(account));
                    Ok(())
                }
            }
        });
    }

    fn send<F>(
        &mut self,
        cx: &mut Context<Self>,
        signing_out: bool,
        client: Result<CanaveralClient, Wording>,
        work: impl FnOnce(CanaveralClient) -> F,
    ) where
        F: Future<Output = Result<(), Error>> + 'static,
    {
        if self.attempt.is_sending() {
            return;
        }
        let client = match client {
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
