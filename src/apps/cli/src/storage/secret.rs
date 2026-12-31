//! Passwords and keys that a project keeps for its services.
//!
//! A value comes from a hidden prompt, standard input or a file, never from an
//! argument: other users of the machine can read those, and shells keep them.

use super::{
    Api, Failure,
    render::{Cell, Listing, Tone},
    resources::Page,
};
use crate::local;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use canaveral_sdk::Body;
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The API's limit, checked before the value leaves this machine.
const MAX_VALUE_BYTES: usize = 32 * 1024;

const HOW_TO_READ: &str =
    "A container of a service that names this secret reads it from /run/secrets/<name>.";
const OLD_VALUE: &str = "Running copies keep the old value until they start again. \
     Stop the service and start it to give all of them the new one.";

const LEFT_ON: &str = "A machine that was removed received the value of each secret marked \"replace\". \
     Withdraw that value where it is used, then store a new one with `secret replace`.";

#[derive(Subcommand)]
pub(super) enum Command {
    /// Store a value under a name. A container of a service that names the
    /// secret reads it from the file /run/secrets/<name>.
    ///
    /// Asks for the value, or reads it from standard input when that is not a
    /// terminal.
    Create {
        /// Lowercase letters, digits and hyphens, unique in the project.
        name: String,
        #[arg(long)]
        id: Option<Uuid>,
        #[command(flatten)]
        value: ValueSource,
    },
    /// List names and versions, and mark each secret whose current value a
    /// machine received that was removed since. No command shows a value.
    ///
    /// A stolen or lost machine counts only once an operator has removed it. If
    /// it was ever a control node, replace every secret, marked or not.
    List(Page),
    Show {
        id: Uuid,
    },
    /// Replace the value. Running copies keep the old value until they start
    /// again: stop the service and start it to give all of them the new one.
    Replace {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[command(flatten)]
        value: ValueSource,
    },
    /// Delete a secret that no service names.
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

#[derive(clap::Args)]
pub(super) struct ValueSource {
    /// Read the value from this file, byte for byte. A newline at the end
    /// becomes part of the value.
    #[arg(long)]
    file: Option<PathBuf>,
}

impl ValueSource {
    /// The value in base64. No failure repeats any of it.
    fn read(&self) -> Result<String, Failure> {
        match self.file.as_deref() {
            Some(path) => encode(open(path)?),
            None if io::stdin().is_terminal() => {
                let typed = rpassword::prompt_password("Secret value: ")
                    .map_err(|_| local("could not read the secret value from the terminal"))?;
                encode(typed.as_bytes())
            }
            None => encode(io::stdin().lock()),
        }
    }
}

fn open(path: &Path) -> Result<File, Failure> {
    File::open(path).map_err(|_| local("could not open the secret value file"))
}

fn encode(source: impl Read) -> Result<String, Failure> {
    let mut value = Vec::new();
    source
        .take(MAX_VALUE_BYTES as u64 + 1)
        .read_to_end(&mut value)
        .map_err(|_| local("could not read the secret value"))?;
    if value.is_empty() {
        return Err(local("the secret value is empty"));
    }
    if value.len() > MAX_VALUE_BYTES {
        return Err(local("the secret value is longer than 32 KiB"));
    }
    Ok(STANDARD.encode(value))
}

impl Command {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List(_)).then_some(&SECRETS)
    }

    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        match self {
            Self::Create { name, id, value } => {
                // Without --id the secret takes the operation's ID, so a
                // repeat with --operation-id names the same secret.
                let operation = api.operation_id.unwrap_or_else(Uuid::new_v4);
                let body = json!({"name": name, "valueBase64": value.read()?});
                let call = client
                    .create_secret(org, project, id.unwrap_or(operation), Body::raw(body))
                    .operation_id(operation);
                let secret = api.send(call).await?;
                eprintln!("{HOW_TO_READ}");
                Ok(secret)
            }
            Self::List(page) => {
                let page = api
                    .send(client.list_secrets(org, project, page.into()))
                    .await?;
                if page["items"].as_array().into_iter().flatten().any(is_left) {
                    eprintln!("{LEFT_ON}");
                }
                Ok(page)
            }
            Self::Show { id } => api.send(client.get_secret(org, project, id)).await,
            Self::Replace { id, version, value } => {
                let body = json!({"valueBase64": value.read()?});
                let call = client.replace_secret(org, project, id, version, Body::raw(body));
                let secret = api.send(call).await?;
                eprintln!("{OLD_VALUE}");
                Ok(secret)
            }
            Self::Delete { id, version } => {
                api.send(client.delete_secret(org, project, id, version))
                    .await
            }
        }
    }
}

static SECRETS: Listing = Listing {
    columns: &[
        ("NAME", |secret| Cell::of(&secret["name"])),
        ("VERSION", |secret| Cell::of(&secret["version"])),
        ("STATE", |secret| {
            if is_left(secret) {
                Cell::toned("replace", Tone::Bad)
            } else {
                Cell::new("-")
            }
        }),
        ("ID", |secret| Cell::of(&secret["id"])),
    ],
    empty: "No secrets in this project.",
};

fn is_left(secret: &Value) -> bool {
    secret["leftOn"]
        .as_array()
        .is_some_and(|machines| !machines.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{
        Args, fake_api,
        render::{Format, Style, View},
    };
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use clap::Parser;

    const VALUE: &[u8] = b"synthetic \x00 value\n";

    fn source(directory: &Path, value: &[u8]) -> ValueSource {
        let file = directory.join("value");
        std::fs::write(&file, value).unwrap();
        ValueSource { file: Some(file) }
    }

    #[tokio::test]
    async fn a_value_is_sent_byte_for_byte_and_a_repeat_names_the_same_secret() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&fake, directory.path());
        let (org, project) = (Uuid::new_v4(), Uuid::new_v4());
        let create = || Command::Create {
            name: "database-password".into(),
            id: None,
            value: source(directory.path(), VALUE),
        };

        fake.reply(
            "createSecret",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        let failure = create().run(&api, org, project).await.unwrap_err();
        assert_eq!(failure.exit_code(), 8);
        let first = fake.requests()[0].clone();
        api.operation_id = first.operation_id;
        fake.reply(
            "createSecret",
            FakeResponse::new(201, json!({"version": 1})),
        );
        create().run(&api, org, project).await.unwrap();
        let second = fake.requests()[1].clone();
        assert_eq!((&second.path, &second.body), (&first.path, &first.body));
        assert_eq!(second.operation_id, first.operation_id);
        assert_eq!(first.body["valueBase64"], STANDARD.encode(VALUE));

        api.operation_id = None;
        fake.reply(
            "replaceSecret",
            FakeResponse::new(200, json!({"version": 8})),
        );
        let replace = Command::Replace {
            id: Uuid::new_v4(),
            version: 7,
            value: source(directory.path(), VALUE),
        };
        replace.run(&api, org, project).await.unwrap();
        let sent = fake.requests()[2].clone();
        assert_eq!(sent.expected_version, Some(7));
        assert_eq!(sent.body, json!({"valueBase64": STANDARD.encode(VALUE)}));
    }

    #[test]
    fn a_list_marks_what_a_removed_machine_received() {
        let page = json!({"items": [
            {"id": Uuid::nil(), "name": "one", "version": 3},
            {"id": Uuid::nil(), "name": "two", "version": 1, "leftOn": [Uuid::nil()]},
        ], "nextCursor": null});
        let text = View::Listing(&SECRETS).render(&page, Format::Person(Style::default()));
        let marked: Vec<_> = text
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().nth(2).unwrap())
            .collect();
        assert_eq!(marked, ["-", "replace"], "{text}");
    }

    #[test]
    fn an_unusable_value_is_refused_here_and_not_repeated() {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            source(directory.path(), &[7; MAX_VALUE_BYTES])
                .read()
                .is_ok()
        );
        for value in [Vec::new(), b"synthetic".repeat(MAX_VALUE_BYTES / 9 + 1)] {
            let failure = source(directory.path(), &value).read().unwrap_err();
            let text = format!("{failure} {}", failure.json());
            assert!(!text.contains("synthetic"), "{text}");
        }
        let missing = ValueSource {
            file: Some(directory.path().join("absent")),
        };
        assert!(missing.read().is_err());
    }

    #[test]
    fn a_value_is_never_an_argument() {
        let id = Uuid::nil().to_string();
        let scope = [
            "canaveral",
            "secret",
            "--organisation",
            &id,
            "--project",
            &id,
        ];
        let parse = |rest: &[&str]| Args::try_parse_from(scope.iter().chain(rest));
        assert!(parse(&["create", "name"]).is_ok());
        assert!(parse(&["create", "name", "synthetic"]).is_err());
        assert!(parse(&["create", "name", "--value", "synthetic"]).is_err());
        let help = parse(&["create", "--help"]).err().unwrap().to_string();
        assert!(help.contains("/run/secrets/<name>"), "{help}");
        let help = parse(&["replace", "--help"]).err().unwrap().to_string();
        let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains("keep the old value until they start again"));
    }
}
