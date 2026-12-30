//! What the Organisation screen says about its members, their setup
//! credentials and the audit of those credentials.

use canaveral_sdk::types::{OrganisationMember, OrganisationRole, SetupAudit};

use crate::model::format;

pub const SECTION: &str = "Members";
pub const LIST: &str = "Members";
pub const LOADING: &str = "Loading members…";
pub const EMPTY: &str = "This organisation has no member to show.";
/// Said instead of the members to someone who is not an owner.
pub const OWNERS_ONLY: &str =
    "Only an owner of this organisation sees its members and invitations.";

pub const ADD: &str = "Add a member";
pub const ADD_INTRO: &str =
    "The new member gets a setup credential, which is shown once. Give it to them: with it they set up an account or, signed in, accept the invitation.";
pub const ADD_SUBMIT: &str = "Add member";
pub const ROLE: &str = "Role";
pub const CHANGE_ROLE: &str = "Change role";
pub const CHANGE_ROLE_INTRO: &str =
    "An owner manages the organisation, its members and its projects. A member uses the projects they are given access to.";
pub const SAVE: &str = "Save";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove member";
pub const REMOVE_INTRO: &str = "The member loses access to this organisation and its projects.";
pub const REMOVE_KEPT: &str = "Their account stays on the installation.";
pub const REMOVE_LAST_OWNER: &str = "An owner cannot be removed while they are the last one.";
pub const REMOVE_SUBMIT: &str = "Remove member";

pub const NEW_SETUP: &str = "New setup credential";
pub const NEW_SETUP_INTRO: &str =
    "A new setup credential replaces one that was not used yet, which then stops working. It is shown once.";
pub const FIRST_OWNER_SETUP: &str = "First owner setup";
pub const FIRST_OWNER_SETUP_INTRO: &str =
    "This organisation has no owner yet. A setup credential for its first owner replaces any earlier one, which then stops working. It is shown once.";
pub const ISSUE: &str = "Issue credential";
/// The title of the dialog that shows a setup credential once.
pub const SETUP_CREDENTIAL: &str = "Setup credential";

pub const AUDIT_SECTION: &str = "Invitations";
pub const AUDIT_LIST: &str = "Setup credentials issued";
pub const AUDIT_LOADING: &str = "Loading the invitations…";
pub const AUDIT_EMPTY: &str = "Nobody has been invited to this organisation yet.";
pub const AUDIT_RECORD_LOADING: &str = "Loading the setup credential…";
pub const ISSUED_FOR: &str = "For";
pub const ISSUED_BY: &str = "Issued by";
pub const ISSUED: &str = "Issued";
pub const EXPIRES: &str = "Expires";
pub const OUTCOME: &str = "Outcome";
pub const NOT_USED: &str = "Not used";
pub const EXPIRED: &str = "Not used, expired";
pub const NOTE: &str = "Note";
pub const SETUP_ID: &str = "Setup ID";

/// A member's name, or that their setup is still pending.
pub fn name(member: &OrganisationMember) -> String {
    match &member.display_name {
        Some(name) => name.clone(),
        None => "Member not set up yet".into(),
    }
}

/// Whether the member has yet to redeem a setup credential.
pub fn pending(member: &OrganisationMember) -> bool {
    member.account_id.is_none()
}

pub fn role(role: &OrganisationRole) -> &'static str {
    super::role(role)
}

/// Said of a member who has yet to redeem a setup credential. It also tells
/// apart several of them, who have no name yet.
pub fn waiting(member: &OrganisationMember) -> String {
    format!("Invited {}", format::date(member.created_at))
}

/// A member's card, as it is read out.
pub fn row_name(member: &OrganisationMember) -> String {
    format!("{}, {}", name(member), role(&member.role))
}

pub fn change_role_name(member: &OrganisationMember) -> String {
    format!("Change the role of {}", name(member))
}

pub fn remove_name(member: &OrganisationMember) -> String {
    format!("Remove {}", name(member))
}

pub fn new_setup_name(member: &OrganisationMember) -> String {
    format!("New setup credential for {}", name(member))
}

/// The options of a role in an organisation, in order.
pub const ROLES: [OrganisationRole; 2] = [OrganisationRole::Owner, OrganisationRole::Member];

/// Who a setup credential was for, by name when the member is known. Without
/// the members read, nothing here says whether someone is still one.
pub fn audit_for(record: &SetupAudit, members: Option<&[OrganisationMember]>) -> String {
    let Some(members) = members else {
        return format!("Member {}", record.member_id);
    };
    members
        .iter()
        .find(|member| member.id == record.member_id)
        .map(name)
        .unwrap_or_else(|| format!("A former member ({})", record.member_id))
}

/// Who issued a setup credential, by name when they are a member.
pub fn audit_by(record: &SetupAudit, members: Option<&[OrganisationMember]>) -> String {
    account(record.created_by, members)
}

fn account(id: canaveral_sdk::types::Id, members: Option<&[OrganisationMember]>) -> String {
    let Some(members) = members else {
        return format!("account {id}");
    };
    members
        .iter()
        .find(|member| member.account_id == Some(id))
        .and_then(|member| member.display_name.clone())
        .unwrap_or_else(|| format!("someone who is not a member ({id})"))
}

/// Whether, when and by whom a setup credential was redeemed.
pub fn outcome(record: &SetupAudit, members: Option<&[OrganisationMember]>) -> String {
    match (record.redeemed_at, record.redeemed_by) {
        (Some(at), Some(by)) => {
            format!("Used by {} on {}", account(by, members), format::date(at))
        }
        (Some(at), None) => format!("Used on {}", format::date(at)),
        _ => NOT_USED.into(),
    }
}

/// The same on a card, without the name: that is most often who it was for.
/// `now` is the time here.
pub fn used(record: &SetupAudit, now: u64) -> String {
    match record.redeemed_at {
        Some(at) => format!("Used {}", format::date(at)),
        None if record.expires_at <= now => EXPIRED.into(),
        None => NOT_USED.into(),
    }
}

/// When a setup credential was issued, on its card.
pub fn issued(record: &SetupAudit) -> String {
    format!("Issued {}", format::date(record.created_at))
}

/// The card of a setup credential, as it is read out.
pub fn audit_row(record: &SetupAudit, members: Option<&[OrganisationMember]>) -> String {
    let member = audit_for(record, members);
    format!("Setup credential for {member}, {}", issued(record))
}

/// Distinguishes the credential's menu from the person's menu.
pub fn audit_action_subject(record: &SetupAudit, members: Option<&[OrganisationMember]>) -> String {
    let member = audit_for(record, members);
    format!("the setup credential for {member}")
}

/// The name of the button that shows its details, or hides them again.
pub fn audit_details_name(
    record: &SetupAudit,
    members: Option<&[OrganisationMember]>,
    open: bool,
) -> String {
    let member = audit_for(record, members);
    if open {
        format!("Hide the details of the setup credential for {member}")
    } else {
        format!("Details of the setup credential for {member}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn member(display_name: Option<&str>) -> OrganisationMember {
        serde_json::from_value(json!({
            "id": "6a1b2c3d-0000-4000-8000-000000000009", "createdAt": 1,
            "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
            "accountId": display_name.map(|_| "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5"),
            "displayName": display_name, "role": "member",
        }))
        .unwrap()
    }

    #[test]
    fn a_member_reads_well_set_up_or_not() {
        let ada = member(Some("Ada Example"));
        assert_eq!(row_name(&ada), "Ada Example, Member");
        let pending = member(None);
        assert_eq!(row_name(&pending), "Member not set up yet, Member");
        assert_eq!(waiting(&pending), "Invited 1 January 1970");
        let mut unknown = ada.clone();
        unknown.role = OrganisationRole::Unknown("auditor".into());
        assert_eq!(row_name(&unknown), "Ada Example, Other role");
    }

    #[test]
    fn an_audit_record_names_people_it_knows() {
        let ada = member(Some("Ada Example"));
        let mut record: SetupAudit = serde_json::from_value(json!({
            "id": "5a000000-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
            "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
            "memberId": ada.id, "createdBy": ada.account_id,
            "redeemedBy": null, "expiresAt": 1_765_843_200, "redeemedAt": null,
        }))
        .unwrap();
        assert_eq!(
            audit_row(&record, Some(std::slice::from_ref(&ada))),
            "Setup credential for Ada Example, Issued 15 December 2025"
        );
        assert_eq!(
            audit_by(&record, Some(std::slice::from_ref(&ada))),
            "Ada Example"
        );
        assert_eq!(used(&record, 1_765_843_199), "Not used");
        assert_eq!(used(&record, 1_765_843_200), "Not used, expired");
        record.redeemed_at = Some(1_765_800_000);
        record.redeemed_by = ada.account_id;
        assert_eq!(
            outcome(&record, Some(&[])),
            "Used by someone who is not a member (0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5) on 15 December 2025"
        );
        // Before the members are read, nobody is called a former one.
        assert_eq!(
            audit_row(&record, None),
            "Setup credential for Member 6a1b2c3d-0000-4000-8000-000000000009, Issued 15 December 2025"
        );
        assert_eq!(
            outcome(&record, None),
            "Used by account 0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5 on 15 December 2025"
        );
        assert_eq!(used(&record, 1_765_843_200), "Used 15 December 2025");
        assert_eq!(
            super::super::dialogs::expiry(Some(1_765_843_200)),
            ["It expires on 16 December 2025, 00:00 UTC."]
        );
        assert!(super::super::dialogs::expiry(None).is_empty());
    }
}
