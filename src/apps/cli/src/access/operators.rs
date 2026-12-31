//! Operator accounts and the password of the signed-in account.

use super::{Api, Failure, resources::Page, secret, token};
use canaveral_sdk::{Body, CredentialKind};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Operator {
    /// List operators, open invitations and those removed.
    List(Page),
    Show {
        id: Uuid,
    },
    /// Make a setup credential that works once and gives the operator role.
    ///
    /// Give it only to the person you invite. They run `setup`, or
    /// `setup --accept` when they already have an account.
    Invite {
        #[arg(long)]
        id: Option<Uuid>,
        /// A label that other operators see.
        #[arg(long)]
        note: Option<String>,
        /// How long the credential works. Defaults to 24 hours.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=86_400))]
        ttl_seconds: Option<u32>,
    },
    /// Take the operator role away, or cancel an invitation.
    ///
    /// Join tokens and setup credentials for organisations that this operator
    /// made keep working until they expire, 24 hours at most.
    Remove {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

impl Operator {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        match self {
            Self::List(page) => api.send(client.list_operators(page.into())).await,
            Self::Show { id } => api.send(client.get_operator(id)).await,
            Self::Invite {
                id,
                note,
                ttl_seconds,
            } => {
                let setup = token(CredentialKind::Setup)?;
                let mut body = json!({"token": setup.expose()});
                if let Some(note) = note {
                    body["note"] = json!(note);
                }
                if let Some(seconds) = ttl_seconds {
                    body["ttlSeconds"] = json!(seconds);
                }
                let id = id.unwrap_or_else(Uuid::new_v4);
                let operator = api
                    .send(client.invite_operator(id, Body::raw(body)))
                    .await?;
                Ok(json!({"operator": operator, "setupCredential": setup.expose()}))
            }
            Self::Remove { id, version } => api.send(client.remove_operator(id, version)).await,
        }
    }
}

/// Changes the signed-in account's password. Its other sessions end.
pub(super) async fn change_password(
    api: &Api,
    current: Option<&Path>,
    new: Option<&Path>,
) -> Result<Value, Failure> {
    // Ask for nothing when nobody is signed in.
    api.session()?;
    let current = secret(current, "Current password: ")?;
    let new = secret(new, "New password: ")?;
    let body = json!({"currentPassword": current.expose(), "newPassword": new.expose()});
    api.send(api.client.change_password(Body::raw(body))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn an_invitation_prints_its_credential_only_when_it_was_accepted() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let invite = || Operator::Invite {
            id: None,
            note: Some("Second operator".into()),
            ttl_seconds: Some(600),
        };
        fake.reply("inviteOperator", FakeResponse::problem(404, "not_found"));
        assert!(invite().run(&api).await.is_err());

        fake.reply(
            "inviteOperator",
            FakeResponse::new(201, json!({"state": "invited"})),
        );
        let invited = invite().run(&api).await.unwrap();
        let requests = fake.requests();
        let sent = &requests.last().unwrap().body;
        assert_eq!(sent["token"], invited["setupCredential"]);
        assert_eq!(sent["note"], "Second operator");
        assert_eq!(sent["ttlSeconds"], 600);
        assert_ne!(requests[0].body["token"], sent["token"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_password_change_reads_both_passwords_from_private_files() {
        use std::os::unix::fs::PermissionsExt;
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let write = |name: &str, text: &str, mode| {
            let path = directory.path().join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let current = write("current", "the current password\n", 0o600);
        let new = write("new", "the new password\n", 0o600);
        let open = write("open", "the new password\n", 0o644);
        assert!(
            change_password(&api, Some(&current), Some(&open))
                .await
                .is_err()
        );
        assert!(fake.requests().is_empty());

        fake.reply("changePassword", FakeResponse::new(204, Value::Null));
        change_password(&api, Some(&current), Some(&new))
            .await
            .unwrap();
        assert_eq!(
            fake.requests()[0].body,
            json!({"currentPassword": "the current password", "newPassword": "the new password"})
        );
    }
}
