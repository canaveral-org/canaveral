//! What the Projects screens say: the projects of an organisation, who has
//! access to one, and its keys.

use canaveral_sdk::types::{
    GrantCandidate, KeyAction, Project, ProjectKey, ProjectMember, ProjectRole, ProjectRoleChange,
};

use crate::model::format;

pub const LIST: &str = "Projects";
pub const LOADING: &str = "Loading projects…";
pub const EMPTY: &str = "This organisation has no project that you can see.";
pub const EMPTY_TITLE: &str = "No projects yet";
pub const EMPTY_THEN: &str = "Make the first one with New project.";
/// On the card of a project that this person may not look into.
pub const NOT_ADMIN: &str = "Only its admins see what is in it";
pub const NOT_READ: &str = "Could not read what is in it";
/// The same when its card still shows what was there before.
pub const OLD: &str = "Could not read it again";

/// Read out when the cards of `projects` begin to say one of these.
pub fn unread(projects: usize) -> Option<String> {
    match projects {
        0 => None,
        1 => Some("Could not read what is in 1 project".into()),
        many => Some(format!("Could not read what is in {many} projects")),
    }
}

pub const NEW: &str = "New project";
pub const NEW_INTRO: &str = "You become the first admin of the new project.";
pub const CREATE: &str = "Create";
pub const OPEN: &str = "Open";
pub const RENAME: &str = "Rename";
pub const RENAME_INTRO: &str = "Programs and people find the project by its ID, which stays.";
pub const SAVE: &str = "Save";
pub const DELETE: &str = "Delete";
pub const DELETE_TITLE: &str = "Delete project";
pub const DELETE_INTRO: &str =
    "Deleting a project cannot be undone. The installation refuses while the project still holds anything.";
pub const DELETE_SUBMIT: &str = "Delete project";

pub const PROJECT_LOADING: &str = "Loading the project…";
pub const PROJECT_ID: &str = "Project ID";
pub const ORGANISATION_ID: &str = "Organisation ID";

pub const GRANTS_SECTION: &str = "People with access";
pub const PEOPLE: &str = "People";
pub const GRANTS_LIST: &str = "People with access";
pub const GRANTS_LOADING: &str = "Loading who has access…";
pub const GRANTS_EMPTY: &str = "Nobody has access to this project.";
pub const ROLE_HISTORY: &str = "Role history";
pub const ROLE_HISTORY_LOADING: &str = "Loading role history…";
pub const ROLE_HISTORY_EMPTY: &str = "No role changes have been recorded.";
pub const GRANT: &str = "Grant access";
pub const MEMBER: &str = "Member";
pub const CANDIDATES_LOADING: &str = "Loading the members who can get access…";
pub const CANDIDATES_EMPTY: &str = "Every member of the organisation has access already.";
pub const ROLE: &str = "Role";
pub const CHANGE_ROLE: &str = "Change role";
pub const ROLE_INTRO: &str = "The role applies at once, and in this project only.";
/// What someone with the role chosen can do.
pub const ADMIN_ALLOWS: &str = "As an admin they can build in this project, read its logs, and manage its people and keys, including who may publish addresses. They can also use its apps and borrow environments.";
pub const MEMBER_ALLOWS: &str = "As a member they can use the apps that this project shows them, and borrow environments within its limits. They cannot see what else runs in it, build, read its logs, or manage its people and keys. Project keys keep working until someone revokes them.";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove access";
pub const REMOVE_INTRO: &str =
    "They can no longer use this project. They stay a member of the organisation. Project keys keep working until someone revokes them.";
pub const REMOVE_SUBMIT: &str = "Remove access";

pub const KEYS_SECTION: &str = "Keys";
pub const KEYS_LIST: &str = "Project keys";
pub const KEYS_LOADING: &str = "Loading keys…";
pub const KEYS_EMPTY: &str = "This project has no key.";
pub const NEW_KEY: &str = "New key";
pub const NEW_KEY_INTRO: &str =
    "A program uses a project key to reach this project. The key is shown once, after the installation has registered it.";
pub const KEY_NAME: &str = "Key name";
pub const KEY_ACTIONS: &str = "What the key may do";
pub const KEY_CREATE: &str = "Create key";
/// The title of the dialog that shows a new key once.
pub const KEY_SHOWN: &str = "Project key";
pub const KEY_LOADING: &str = "Loading the key…";
pub const KEY_ID: &str = "Key ID";
pub const KEY_ALLOWS_NOTHING: &str = "Nothing yet";
pub const REVOKE: &str = "Revoke";
pub const REVOKE_TITLE: &str = "Revoke key";
pub const REVOKE_INTRO: &str = "Programs that use this key stop working. This cannot be undone.";
pub const REVOKE_SUBMIT: &str = "Revoke key";

/// Roles that can be assigned from the Console, in picker order.
pub const ASSIGNABLE_ROLES: [ProjectRole; 2] = [ProjectRole::Admin, ProjectRole::Member];

/// What a key may be allowed to do, in order.
pub const ACTIONS: [KeyAction; 4] = [
    KeyAction::ProjectRead,
    KeyAction::EphemeralUse,
    KeyAction::PermanentWrite,
    KeyAction::ClientConnect,
];

pub fn role(role: &ProjectRole) -> &'static str {
    match role {
        ProjectRole::Admin => "Admin",
        ProjectRole::Member => "Member",
        // A role that this version does not know.
        ProjectRole::Unknown(_) => "Unknown role",
    }
}

/// What the role lets someone do, for a role that can be assigned.
pub fn role_allows(role: &ProjectRole) -> Option<&'static str> {
    match role {
        ProjectRole::Admin => Some(ADMIN_ALLOWS),
        ProjectRole::Member => Some(MEMBER_ALLOWS),
        ProjectRole::Unknown(_) => None,
    }
}

pub fn action(action: &KeyAction) -> &'static str {
    match action {
        KeyAction::ProjectRead => "Read the project",
        KeyAction::EphemeralUse => "Request ephemeral machines",
        KeyAction::PermanentWrite => "Change permanent workloads",
        KeyAction::ClientConnect => "Connect to services from a computer",
        KeyAction::SecretUse => "Use secrets in services",
        KeyAction::SecretWrite => "Manage secrets",
        KeyAction::Unknown(_) => "Something this version does not know",
    }
}

/// What a key may do, in a line.
pub fn actions(actions: &[KeyAction]) -> String {
    if actions.is_empty() {
        return KEY_ALLOWS_NOTHING.into();
    }
    actions.iter().map(action).collect::<Vec<_>>().join(", ")
}

pub fn open(project: &Project) -> String {
    format!("Open project {}", project.name)
}

pub fn grant_row(member: &ProjectMember) -> String {
    format!("{}, {}", member.display_name, role(&member.role))
}

pub fn role_change(change: &ProjectRoleChange) -> String {
    let actor = change
        .changed_by
        .display_name
        .clone()
        .unwrap_or_else(|| change.changed_by.organisation_member_id.to_string());
    let member = change
        .display_name
        .clone()
        .unwrap_or_else(|| change.organisation_member_id.to_string());
    let describe = |value: Option<&ProjectRole>| value.map_or("No access", role);
    let from = describe(change.from.as_ref());
    let to = describe(change.to.as_ref());
    format!("{actor} changed {member} from {from} to {to}")
}

pub fn change_role_name(member: &ProjectMember) -> String {
    format!("Change the role of {} in this project", member.display_name)
}

pub fn remove_name(member: &ProjectMember) -> String {
    format!("Remove the access of {}", member.display_name)
}

pub fn candidate(candidate: &GrantCandidate) -> String {
    candidate.display_name.clone()
}

pub fn key_detail(key: &ProjectKey) -> String {
    format!(
        "Created {} · {}",
        format::date(key.created_at),
        actions(&key.actions)
    )
}

pub fn key_row(key: &ProjectKey) -> String {
    format!("{}, {}", key.name, key_detail(key).replace(" · ", ", "))
}

/// The name of the button that shows its details, or hides them again.
pub fn key_details_name(key: &ProjectKey, open: bool) -> String {
    if open {
        format!("Hide the details of key {}", key.name)
    } else {
        format!("Details of key {}", key.name)
    }
}

pub fn revoke_name(key: &ProjectKey) -> String {
    format!("Revoke key {}", key.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_actions_read_well() {
        assert_eq!(role(&ProjectRole::Admin), "Admin");
        assert_eq!(role(&ProjectRole::Member), "Member");
        assert_eq!(
            role(&ProjectRole::Unknown("auditor".into())),
            "Unknown role"
        );
        assert_eq!(actions(&[]), "Nothing yet");
        assert_eq!(
            actions(&[KeyAction::ProjectRead, KeyAction::PermanentWrite]),
            "Read the project, Change permanent workloads"
        );
        assert_eq!(
            action(&KeyAction::ClientConnect),
            "Connect to services from a computer"
        );
        assert_eq!(
            action(&KeyAction::Unknown("future:thing".into())),
            "Something this version does not know"
        );
    }
}
