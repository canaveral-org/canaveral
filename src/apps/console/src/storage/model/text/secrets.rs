//! What the Console says of the passwords and keys of a service.

use super::permanent;
use crate::model::secrets::{Used, PER_CONTAINER};
use canaveral_sdk::types::{PermanentManager, ServiceResource};

pub const SECTION: &str = "Secrets";
/// What they are, while a service has none.
pub const NONE: &str =
    "Keep passwords and keys here instead of in the settings. Nobody can read a value back.";
pub const UNREAD: &str = "The secrets of this project could not be read.";
pub const LOADING_NAME: &str = "Secret";
pub const FULL: &str = "It cannot have more secrets.";

pub const NEW: &str = "New secret";
pub const NEW_INTRO: &str =
    "A password or a key for the services of this project. After this, you give it to the service.";
pub const NAME_FIELD: &str = "Name: lowercase letters, digits and hyphens";
pub const VALUE_FIELD: &str = "Value";
/// What becomes of a value.
pub const NOT_SHOWN: &str =
    "The Console never shows the value again. Keep it somewhere else too if you need it later.";
pub const SAVE: &str = "Save";

pub const GIVE: &str = "Give";
pub const GIVE_TITLE: &str = "Give a secret to the service";
pub const GIVE_INTRO: &str =
    "This replaces every copy with one that has the secret. The app reads the value from a file.";
pub const GIVE_LATER_INTRO: &str =
    "The service has the secret when it starts again. The app reads the value from a file.";
pub const USE: &str = "Use one of the project";
pub const SECRET_CHOICE: &str = "Secret";
pub const READER_CHOICE: &str = "Container";

pub const REPLACE: &str = "New value";
pub const REPLACE_TITLE: &str = "Give a secret a new value";
pub const REPLACE_INTRO: &str =
    "Copies that run now keep the old value until they start again. Stop the service and start it again to give them the new one.";

pub const TAKE: &str = "Take away";
pub const TAKE_TITLE: &str = "Take a secret from the service";
pub const TAKE_INTRO: &str =
    "This replaces every copy with one that does not have the secret. An app that needs it may not start.";
pub const TAKE_LATER_INTRO: &str =
    "The service does not have the secret when it starts again. An app that needs it may not start.";

pub const DELETE: &str = "Delete";
pub const DELETE_TITLE: &str = "Delete a secret";
pub const DELETE_INTRO: &str = "The value is gone for good, and nobody can bring it back.";
pub const DELETE_KEPT: &str = "The project's services and volumes stay.";
/// Why a secret that is in use has no button to delete it.
pub const DELETE_LATER: &str =
    "Before you can delete it, take it away from every service that uses it.";

/// Where an app finds the value of the secret `name`.
pub fn file(name: &str) -> String {
    format!("/run/secrets/{name}")
}

/// What the button that copies that place does.
pub fn copy_file(name: &str) -> String {
    format!("Copy /run/secrets/{name}")
}

pub fn name(used: &Used) -> &str {
    match &used.known {
        Some((name, _)) => name,
        None => LOADING_NAME,
    }
}

/// The words of a button, with the secret that it is for.
pub fn named(words: &str, name: &str) -> String {
    format!("{words}: {name}")
}

/// Who else reads a secret, and which container does.
pub fn shared(used: &Used) -> Option<String> {
    let reader = used.reader.as_ref().map(|name| format!("Read by {name}"));
    let others = by("Also used by", &used.others);
    match (reader, others) {
        (Some(reader), Some(others)) => Some(format!("{reader}. {others}")),
        (reader, others) => reader.or(others),
    }
}

fn by(words: &str, names: &[String]) -> Option<String> {
    let (last, rest) = names.split_last()?;
    Some(match rest {
        [] => format!("{words} {last}"),
        rest => format!("{words} {} and {last}", rest.join(", ")),
    })
}

/// What someone reads who may not see the secrets of the project.
pub fn hidden(count: usize) -> String {
    let secrets = if count == 1 { "secret" } else { "secrets" };
    format!("{count} {secrets}. Only admins of the project see their names and change them.")
}

/// The note of the dialog that replaces the value of a secret that a service
/// uses.
pub fn replacing(used: &Used) -> Vec<String> {
    replaced(name(used), by("Also used by", &used.others))
}

/// The note of the same dialog where no service was chosen: `readers` are all
/// that use the secret.
pub fn replacing_for_all(name: &str, readers: &[String]) -> Vec<String> {
    replaced(name, by("Used by", readers))
}

fn replaced(name: &str, readers: Option<String>) -> Vec<String> {
    let mut note = vec![name.to_owned()];
    note.extend(readers);
    note.push(NOT_SHOWN.into());
    note
}

/// The note of a dialog that gives or takes the secret `name`.
pub fn moving(name: Option<&str>, service: &ServiceResource) -> Vec<String> {
    let mut note = Vec::new();
    note.extend(name.map(|name| format!("{name}, in {}", file(name))));
    if !matches!(service.managed_by, PermanentManager::Direct(_)) {
        note.push(format!(
            "{} manages this service. After a change here it cannot change the service any more, until you give the service back to it with Change management.",
            permanent::manager(&service.managed_by)
        ));
    }
    note
}

/// Why nothing can be added.
pub fn full(several: bool) -> String {
    let each = if several {
        "Each container"
    } else {
        "A service"
    };
    format!("{FULL} {each} takes at most {PER_CONTAINER}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_names_all_that_read_it() {
        let mut used = Used {
            id: "5e000000-0000-4000-8000-000000000001".parse().unwrap(),
            container: 0,
            reader: None,
            known: None,
            others: vec!["web".into()],
        };
        assert_eq!(shared(&used).as_deref(), Some("Also used by web"));
        used.others = ["web", "worker", "mailer"].map(String::from).to_vec();
        used.reader = Some("proxy".into());
        let said = "Read by proxy. Also used by web, worker and mailer";
        assert_eq!(shared(&used).as_deref(), Some(said));
        used.others.clear();
        assert_eq!(shared(&used).as_deref(), Some("Read by proxy"));
        assert!(hidden(1).starts_with("1 secret."));
        assert!(hidden(2).starts_with("2 secrets."));
    }
}
