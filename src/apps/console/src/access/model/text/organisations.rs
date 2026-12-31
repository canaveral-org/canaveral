//! What the Organisations screens say.

use canaveral_sdk::types::{OrganisationListItem, OrganisationState, OwnerSetup};

pub const LIST: &str = "Organisations";
pub const EMPTY: &str = "There is no organisation to show.";
pub const NEW: &str = "New organisation";
pub const NEW_INTRO: &str = "The first owner manages the organisation and its members. Someone else gets a setup credential, which is shown once. Give it to them: with it they set up an account or, signed in, accept the invitation.";
/// Who can be the first owner, as ids and words.
pub const FIRST_OWNERS: [(&str, &str); 2] =
    [("owner-invited", "Someone else"), ("owner-self", "You")];
/// The place of someone else in [`FIRST_OWNERS`].
pub const INVITED: usize = 0;
pub const CREATE: &str = "Create";
pub const OPEN: &str = "Open";
pub const STATE: &str = "State";
pub const OWNER_SETUP: &str = "First owner";
pub const NO_OWNER: &str = "Has no owner yet";
pub const MEMBERS: &str = "Members";
pub const PROJECTS: &str = "Projects";
pub const ORGANISATION_ID: &str = "Organisation ID";
pub const LOADING: &str = "Loading the organisation…";

pub fn state(state: &OrganisationState) -> &str {
    match state {
        OrganisationState::Active => "Active",
        OrganisationState::Disabled => "Disabled",
        // A state that this version does not know, as the API names it.
        other @ OrganisationState::Unknown(_) => other.as_str(),
    }
}

pub fn owner_setup(setup: &OwnerSetup) -> &str {
    match setup {
        OwnerSetup::Complete => "Set up",
        OwnerSetup::Pending => "Not set up yet",
        other @ OwnerSetup::Unknown(_) => other.as_str(),
    }
}

/// A count of members or projects.
pub fn count(count: u64, one: &str, many: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {many}"),
    }
}

pub fn members(item: &OrganisationListItem) -> String {
    count(item.member_count, "member", "members")
}

pub fn projects(item: &OrganisationListItem) -> String {
    count(item.project_count, "project", "projects")
}

/// The state of an organisation that is not active.
pub fn unusual(item: &OrganisationListItem) -> Option<String> {
    (item.state != OrganisationState::Active).then(|| state(&item.state).to_owned())
}

/// Its card, as it is read out.
pub fn card_name(item: &OrganisationListItem) -> String {
    let mut parts = vec![open(&item.name), members(item), projects(item)];
    parts.extend(unusual(item));
    parts.join(", ")
}

/// The name of the button that opens an organisation.
pub fn open(name: &str) -> String {
    format!("Open organisation {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_well() {
        assert_eq!(count(1, "member", "members"), "1 member");
        assert_eq!(count(0, "member", "members"), "0 members");
        assert_eq!(
            state(&OrganisationState::Unknown("archived".into())),
            "archived"
        );
    }
}
