//! What the interface says. Every visible or spoken string is here, in
//! [`Route::title`](super::route::Route::title) or in
//! [`errors`](super::errors), so it can be translated. A screen with many
//! words has a module of its own.

#[path = "../../access/model/text/account.rs"]
pub mod account;
pub mod appearance;
#[path = "../../dashboard/model/text.rs"]
pub mod apps;
#[path = "../../cluster/model/text/cluster.rs"]
pub mod cluster;
#[path = "../../update/model/text/compatibility.rs"]
pub mod compatibility;
#[path = "../../storage/model/text/databases.rs"]
pub mod databases;
pub mod dialogs;
pub mod frame;
#[path = "../../cluster/model/text/installation.rs"]
pub mod installation;
#[path = "../../cluster/model/text/map.rs"]
pub mod map;
#[path = "../../access/model/text/members.rs"]
pub mod members;
#[path = "../../compute/model/text/new_service.rs"]
pub mod new_service;
#[path = "../../cluster/model/text/nodes.rs"]
pub mod nodes;
#[path = "../../access/model/text/organisations.rs"]
pub mod organisations;
#[path = "../../compute/model/text/permanent.rs"]
pub mod permanent;
#[path = "../../access/model/text/projects.rs"]
pub mod projects;
#[path = "../../compute/model/text/queue.rs"]
pub mod queue;
#[path = "../../networking/model/text/routes.rs"]
pub mod routes;
#[path = "../../storage/model/text/secrets.rs"]
pub mod secrets;
#[path = "../../compute/model/text/services.rs"]
pub mod services;
#[path = "../../cluster/model/text/settings.rs"]
pub mod settings;
#[path = "../../access/model/text/start.rs"]
pub mod start;
#[path = "../../update/model/text.rs"]
#[cfg(not(target_arch = "wasm32"))]
pub mod update;
#[path = "../../compute/model/text/vms.rs"]
pub mod vms;
#[path = "../../storage/model/text/volume_use.rs"]
pub mod volume_use;
#[path = "../../storage/model/text/volumes.rs"]
pub mod volumes;

use canaveral_sdk::types::OrganisationRole;

use super::{
    errors::Wording,
    session::{ProfileRow, Session, SignedOut, THIS_COMPUTER},
};

pub const APP_NAME: &str = "Canaveral Console";
pub const NO_DESKTOP: &str =
    "Canaveral Console could not reach a desktop to open its window on. Start it from a desktop session.";
pub const NAVIGATION: &str = "Screens";
pub const BACK: &str = "Back";
pub const FORWARD: &str = "Forward";
pub const GO_MENU: &str = "Go";
pub const VIEW_MENU: &str = "View";
pub const LARGER_TEXT: &str = "Larger text";
pub const SMALLER_TEXT: &str = "Smaller text";
pub const USUAL_TEXT: &str = "Usual text size";
pub const QUIT: &str = "Quit Canaveral Console";
pub const TRY_AGAIN: &str = "Try again";
/// What a hidden field says of a pasted text that it keeps as it was.
pub fn pasted(text: &str) -> String {
    let lines = text.lines().count();
    let kept = match text.contains('\t') {
        _ if lines < 2 => return "Pasted with its tabs.".into(),
        true => "line breaks and tabs",
        false => "line breaks",
    };
    format!("{lines} lines pasted. The {kept} are kept.")
}
/// What it says once that text was edited in the field.
pub const PASTE_LOST: &str =
    "The line breaks or tabs are gone because the text was changed here. Paste it again to keep them.";
/// On a screen that needs someone signed in.
pub const GO_TO_SIGN_IN: &str = "Go to sign in";
pub const CONNECTING: &str = "Connecting…";
pub const LOADING: &str = "Loading…";

pub const ACCOUNT_SECTION: &str = "Details";
pub const NAME: &str = "Name";

pub fn row_actions(name: &str) -> String {
    format!("More for {name}")
}
pub const ACCOUNT_ID: &str = "Account ID";
pub const CREATED: &str = "Created";
pub const OPERATOR: &str = "Operator";
pub const YES: &str = "Yes";
pub const NO: &str = "No";
pub const ORGANISATIONS_SECTION: &str = "Organisations";
pub const LOADING_ORGANISATIONS: &str = "Loading organisations…";
pub const NO_ORGANISATIONS: &str = "You are not a member of any organisation.";

pub const PASSWORD: &str = "Password";
pub const SIGN_IN: &str = "Sign in";
pub const SIGNING_IN: &str = "Signing in…";
pub const SIGN_OUT: &str = "Sign out";
pub const SIGNING_OUT: &str = "Signing out…";

pub const PROFILES_SECTION: &str = "Clusters";
pub const PROFILE_NAME: &str = "Profile name";
pub const ADDRESS: &str = "Address";
pub const CA_CERTIFICATE_FILE: &str = "Certificate authority file (empty for a public certificate)";
pub const ADD_PROFILE: &str = "Add an address by hand";
pub const SAVE_PROFILE: &str = "Save profile";
pub const CLOSE: &str = "Close";
pub const TECHNICAL: &str = "Technical details";
/// The button on a card that shows more of it, and then less again.
pub const DETAILS: &str = "Details";
pub const HIDE_DETAILS: &str = "Hide details";

/// When something was made, below its name.
pub fn made(at: u64) -> String {
    format!("Made on {}", super::format::date(at))
}
/// Said for a number that is not known, which is not the same as nothing.
pub const NO_READING: &str = "No reading";
pub const CANCEL: &str = "Cancel";
pub const REMOVE: &str = "Remove";
pub const REMOVE_FROM_HERE: &str = "Remove from this computer";
pub const USE: &str = "Use";
pub const IN_USE: &str = "In use, signed in";

pub const SETUP_SECTION: &str = "Set up an account";
pub const SETUP_INTRO: &str = "Use the setup credential that the operator gave you. It works once.";
pub const SETUP_CREDENTIAL: &str = "Setup credential";
pub const DISPLAY_NAME: &str = "Your name";
pub const NEW_PASSWORD: &str = "New password";
pub const REPEAT_PASSWORD: &str = "New password again";
pub const SET_UP: &str = "Set up account";

/// Said when the size of the text changed.
pub fn text_size(percent: u16) -> String {
    format!("Text size {percent}%.")
}

/// The profile, if it is worth naming: every profile but `default`.
fn named(profile: Option<&str>) -> Option<&str> {
    profile.filter(|profile| *profile != "default")
}

/// Who else uses this sign-in: nobody, because the browser keeps it to itself.
#[cfg(target_arch = "wasm32")]
fn shared(_: Option<&str>) -> String {
    "This sign-in is for this browser only.".into()
}

/// The command line tool uses the same sign-in, and how to name it there.
#[cfg(not(target_arch = "wasm32"))]
fn shared(profile: Option<&str>) -> String {
    match named(profile) {
        None => "The canaveral command shares this sign-in.".into(),
        Some(profile) => {
            format!("The canaveral command shares this sign-in, with --profile {profile}.")
        }
    }
}

/// What a cluster is called inside a sentence.
fn in_sentence(title: &str) -> &str {
    if title == THIS_COMPUTER {
        "this computer's cluster"
    } else {
        title
    }
}

/// The session, in a few words, for the foot of the navigation. `profile` is
/// the profile in use, `None` for a lone session file.
pub fn session_status(session: &Session, profile: Option<&str>) -> String {
    match session {
        Session::Connecting => "Connecting…".into(),
        Session::SignedIn(me) => match named(profile) {
            None => format!("Signed in as {}", me.account.display_name),
            Some(profile) => format!(
                "Signed in as {}, profile {profile}",
                me.account.display_name
            ),
        },
        Session::SignedOut(_) => "Not signed in".into(),
        Session::Expired => "Session ended".into(),
        Session::ConnectionLost(_) => "Connection lost".into(),
    }
}

/// What the connection screen says about the cluster in use, one paragraph
/// each. `title` is what the cluster is called, and `profile` the profile in
/// use, `None` for a lone session file.
pub fn connection(session: &Session, title: &str, profile: Option<&str>) -> Vec<String> {
    match session {
        Session::Connecting => vec![CONNECTING.into()],
        Session::SignedIn(me) => vec![
            format!(
                "Signed in to {} as {}.",
                in_sentence(title),
                me.account.display_name
            ),
            shared(profile),
        ],
        Session::SignedOut(SignedOut::NotSignedIn) => {
            vec!["You are not signed in here yet.".into(), shared(profile)]
        }
        Session::SignedOut(SignedOut::OtherInstallation) => vec![
            "Your saved session is for another address, so it is not used here.".into(),
            match profile {
                None => "Sign in to this one, or set CANAVERAL_CORE_API to the address that you signed in to.".into(),
                Some(_) => format!("Sign in to this one, or use another cluster. {}", shared(profile)),
            },
        ],
        Session::Expired => vec![
            "Your session has ended. Sign in again.".into(),
            shared(profile),
        ],
        Session::SignedOut(SignedOut::Unusable(wording)) | Session::ConnectionLost(wording) => {
            wording_paragraphs(wording)
        }
    }
}

/// In place of the address of a saved cluster that cannot be read.
pub const ADDRESS_LOST: &str = "Its address could not be read";

pub const REPLACE_SAVED: &str = "Replace it and sign in here";

/// What signing in does to the saved cluster whose profile a setting points at
/// another address, one paragraph each.
pub fn replaced(row: &ProfileRow) -> Vec<String> {
    vec![
        format!(
            "Signing in here replaces {} on this computer, which is at {}.",
            in_sentence(row.title()),
            row.address
        ),
        "Its address, certificate and sign-in are forgotten here. The cluster itself keeps running. To keep both, set CANAVERAL_CORE_PROFILE to a new name.".into(),
    ]
}

/// The title of the sign-in form.
pub fn sign_in_to(title: &str) -> String {
    format!("Sign in to {}", in_sentence(title))
}

/// What the account screen says while there is no account to show.
pub fn account_unavailable(session: &Session) -> Vec<String> {
    match session {
        Session::Connecting => vec!["Loading your account…".into()],
        session => unavailable(session),
    }
}

/// What a screen that reads from the API says while nobody is signed in.
pub fn unavailable(session: &Session) -> Vec<String> {
    match session {
        Session::Connecting => vec![CONNECTING.into()],
        Session::SignedIn(_) => Vec::new(),
        Session::SignedOut(_) => vec![
            "You are not signed in.".into(),
            "Sign in on the Connection screen.".into(),
        ],
        Session::Expired => vec![
            "Your session has ended.".into(),
            "Sign in again on the Connection screen.".into(),
        ],
        Session::ConnectionLost(wording) => wording_paragraphs(wording),
    }
}

pub fn role(role: &OrganisationRole) -> &'static str {
    match role {
        OrganisationRole::Owner => "Owner",
        OrganisationRole::Member => "Member",
        // A role that this version does not know.
        OrganisationRole::Unknown(_) => "Other role",
    }
}

/// The account ID of an account that was just set up, which the person signs
/// in with from now on.
pub fn new_account(account_id: &str) -> Vec<String> {
    vec![
        format!("Your account ID is {account_id}."),
        "Keep it: you sign in with it and your password.".into(),
    ]
}

/// A profile in the list, as it is read out: its name, its address and
/// whether it is signed in or in use.
pub fn profile_row(row: &ProfileRow) -> String {
    let mut text = format!("{}, {}", row.title(), row.address);
    if row.signed_in {
        text.push_str(", signed in");
    }
    if row.current {
        text.push_str(", in use");
    }
    text
}

/// Whether a saved cluster is in use and signed in, on its card.
pub fn profile_state(row: &ProfileRow) -> &'static str {
    match (row.current, row.signed_in) {
        (true, true) => IN_USE,
        (true, false) => "In use, not signed in",
        (false, true) => "Signed in",
        (false, false) => "Not signed in",
    }
}

/// The name of the button that switches to a saved cluster.
pub fn use_profile(title: &str) -> String {
    format!("Use {}", in_sentence(title))
}

/// The name of the menu on a saved cluster's card.
pub fn more_about(title: &str) -> String {
    format!("More for {}", in_sentence(title))
}

/// The name of the button that removes a saved cluster.
pub fn remove_profile(title: &str) -> String {
    format!("Remove {} from this computer", in_sentence(title))
}

/// The question before a profile is removed, one paragraph each.
pub fn confirm_removal(row: &ProfileRow) -> Vec<String> {
    let mut text = vec![
        format!("{}?", remove_profile(row.title())),
        "The cluster itself keeps running, with everything in it. You can connect to it again."
            .into(),
    ];
    if row.signed_in {
        text.push("The Console signs you out first, as canaveral logout does.".into());
    }
    text
}

pub fn wording_paragraphs(wording: &Wording) -> Vec<String> {
    [wording.what.as_ref(), wording.then.as_ref()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Why the application has no window, from GPUI's error, and what to do.
pub fn no_window(error: &str) -> &'static str {
    // GPUI has no kind of error for this, only these texts.
    if error.contains("No GPU adapter") || error.contains("Failed to create surface") {
        "Canaveral Console found no graphics driver that works. On Ubuntu or Debian, install the \
         package mesa-vulkan-drivers or the driver of your graphics card, and start it again."
    } else {
        "Canaveral Console could not open its window."
    }
}

pub const FOLLOW_LOGS: &str = "Follow";
pub const PAUSE_FOLLOWING_LOGS: &str = "Pause following";
pub const PAUSE_LOGS: &str = "Pause";
pub const COPY_LOGS_COMPACT: &str = "Copy";
pub const LOG_TIME_UNAVAILABLE: &str = "Time unavailable";

#[cfg(test)]
mod tests {
    use canaveral_sdk::types::{Account, Me};

    use super::*;

    #[test]
    fn every_session_says_where_it_stands() {
        let wording = Wording {
            field: None,
            what: "What.".into(),
            then: "Then.".into(),
        };
        for session in [
            Session::Connecting,
            Session::SignedOut(SignedOut::NotSignedIn),
            Session::SignedOut(SignedOut::OtherInstallation),
            Session::SignedOut(SignedOut::Unusable(wording.clone())),
            Session::Expired,
            Session::ConnectionLost(wording),
        ] {
            for profile in [None, Some("default"), Some("work")] {
                assert!(!connection(&session, "http://127.0.0.1:8080", profile).is_empty());
                assert!(!session_status(&session, profile).is_empty());
            }
            assert!(!account_unavailable(&session).is_empty());
        }
    }

    #[test]
    fn a_missing_graphics_driver_is_named() {
        for error in [
            "No GPU adapters found",
            "No GPU adapter found that can configure the display surface",
            "Failed to create surface: Failed to create surface for any enabled backend: {}",
        ] {
            assert!(no_window(error).contains("graphics driver"));
        }
        assert!(!no_window("Too many windows").contains("graphics driver"));
    }

    #[test]
    fn a_signed_out_person_learns_about_the_command() {
        let signed_out = Session::SignedOut(SignedOut::NotSignedIn);
        let text = connection(&signed_out, "Home lab", Some("home-lab"));
        assert!(text[1].contains("--profile home-lab"), "{text:?}");
        let text = connection(&signed_out, THIS_COMPUTER, Some("default"));
        assert!(!text[1].contains("--profile"), "{text:?}");
    }

    fn signed_in() -> Session {
        Session::SignedIn(Me {
            account: Account {
                id: "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5".parse().unwrap(),
                display_name: "Ada Example".into(),
                created_at: 1_765_756_800,
                operator: false,
                version: 4,
            },
            memberships: Vec::new(),
            password_change: None,
        })
    }

    #[test]
    fn the_cluster_signed_in_to_is_named() {
        for profile in [None, Some("default"), Some("home-lab")] {
            assert_eq!(
                connection(&signed_in(), "Home lab", profile)[0],
                "Signed in to Home lab as Ada Example."
            );
        }
        assert_eq!(
            connection(&signed_in(), THIS_COMPUTER, None)[0],
            "Signed in to this computer's cluster as Ada Example."
        );
        assert_eq!(
            session_status(&signed_in(), Some("default")),
            "Signed in as Ada Example"
        );
        assert_eq!(
            session_status(&signed_in(), Some("work")),
            "Signed in as Ada Example, profile work"
        );
    }
}
