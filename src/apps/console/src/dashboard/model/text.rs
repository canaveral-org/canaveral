//! What the dashboard says: the apps that someone may use, how each does and
//! whom to ask, in words that need no knowledge of Canaveral.

use canaveral_sdk::types::{AppIcon, AppState, ShownApp};

use crate::model::{
    apps::{ProjectApps, Target},
    format,
};

pub const LOADING: &str = "Loading your apps…";
pub const FAVOURITES: &str = "Favourites";
/// The name of a list of tiles, for a screen reader.
pub const APPS: &str = "Apps";

/// Said to someone who is in no project.
pub const NO_PROJECT: &str = "There is nothing here for you yet.";
pub const NO_PROJECT_THEN: &str =
    "Apps appear once someone adds you to a project. Ask the person who invited you.";

pub const OPEN: &str = "Open";
pub const NEEDS_DESKTOP: &str =
    "This app is private. Open it from the Console app for Mac or Linux.";
pub const CONNECTING: &str = "Connecting…";
pub const CONNECTED: &str = "Open on this computer.";
pub const DISCONNECT: &str = "Close connection";
pub const DISCONNECTED: &str = "Connection closed.";
pub const FAVOURITE: &str = "Make favourite";
pub const NOT_FAVOURITE: &str = "Remove from favourites";
pub const REPORT: &str = "Tell the admins";
/// The same for an app that works as far as Canaveral can tell.
pub const REPORT_WORKING: &str = "It does not work";
pub const CHANGE: &str = "Change";
pub const HIDE: &str = "Stop showing";
pub const CLEAR: &str = "Mark as solved";

pub const WORKS: &str = "Works";
/// Said by an app that works and has no public address.
pub const NO_ADDRESS: &str = "The Console cannot open this app yet.";

pub const AS_MEMBER: &str = "View as member";
pub const AS_ADMIN: &str = "Back to your own view";
pub const AS_MEMBER_NOTE: &str = "This is what a member sees.";
pub const AS_MEMBER_NOTE_THEN: &str = "Members see these apps and nothing else of your projects.";

pub const MEMBERS_SECTION: &str = "Members";
pub const NOT_SHOWN: &str = "Members do not see this service.";
pub const SHOW: &str = "Show to members";
pub const SHOW_TITLE: &str = "Show to members";
pub const SHOW_INTRO: &str = "Everyone in the project gets a tile for this service. They see what you fill in here and whether it works, and nothing else.";
pub const CHANGE_TITLE: &str = "Change the tile";
pub const CHANGE_INTRO: &str = "Members see the change at once.";
pub const HIDE_TITLE: &str = "Stop showing to members";
pub const HIDE_INTRO: &str = "The tile goes away for everyone, also for those who made it a favourite. The service keeps running.";
pub const TILE_NAME: &str = "Name";
pub const DESCRIPTION: &str = "What it is for, in one sentence";
pub const ICON: &str = "Icon";
pub const OPENS: &str = "What it opens";
/// Said while the dialog waits for the ports and addresses of the service.
pub const READING_TARGETS: &str = "Reading what this service can open…";
pub const PREVIEW: &str = "What members see";
pub const SAVE: &str = "Show";
pub const SAVE_CHANGE: &str = "Save";
pub const PUBLIC_WARNING: &str = "This address is public. Anyone who knows it can open the app, also people outside the project.";
pub const PORT_NOTE: &str =
    "Members open this app through a private connection. Its port must allow connections from their computers.";

pub fn icon(icon: &AppIcon) -> &'static str {
    match icon {
        AppIcon::App => "App",
        AppIcon::Book => "Book",
        AppIcon::Calendar => "Calendar",
        AppIcon::Camera => "Camera",
        AppIcon::Chart => "Chart",
        AppIcon::Chat => "Chat",
        AppIcon::Checklist => "Checklist",
        AppIcon::Code => "Code",
        AppIcon::Document => "Document",
        AppIcon::Folder => "Folder",
        AppIcon::Game => "Game",
        AppIcon::Home => "Home",
        AppIcon::Mail => "Mail",
        AppIcon::Music => "Music",
        AppIcon::Shop => "Shop",
        AppIcon::Video => "Video",
        AppIcon::Unknown(_) => "Other",
    }
}

pub fn target(target: &Target) -> String {
    match target {
        Target::Port(port) => format!("The port {port}"),
        Target::Address { address, .. } => format!("The public address {address}"),
    }
}

/// How an app does. `now` is the installation's clock.
pub fn state(app: &ShownApp, now: u64) -> String {
    match &app.state {
        AppState::Works => WORKS.into(),
        AppState::Starting => "Starting. This can take a few minutes.".into(),
        AppState::Updating => "Being updated. It is back in a few minutes.".into(),
        AppState::Broken => match app.since {
            Some(since) => format!("Has not worked for {}", ago(since, now)),
            None => "Does not work".into(),
        },
        AppState::Unknown(_) => "The Console does not know how this app does.".into(),
    }
}

/// How long ago something was, in one unit: nobody needs the seconds.
fn ago(then: u64, now: u64) -> String {
    let seconds = now.saturating_sub(then);
    let unit = [86_400, 3_600, 60]
        .into_iter()
        .find(|unit| seconds >= *unit);
    match unit {
        Some(unit) => format::duration(seconds / unit * unit),
        None => "less than a minute".into(),
    }
}

/// What became of telling the admins, for the person who may do so.
pub fn told(app: &ShownApp, now: u64) -> Option<String> {
    let at = app.reported_at?;
    Some(format!("The admins were told {} ago.", ago(at, now)))
}

/// What an admin reads when someone says that an app does not work.
pub fn reported(app: &ShownApp, now: u64) -> Option<String> {
    let at = app.reported_at?;
    let who = app.reported_by.as_deref().unwrap_or("Someone");
    Some(format!(
        "{who} said {} ago that this app does not work.",
        ago(at, now)
    ))
}

/// Names in a sentence: "Ada", "Ada or Ben", "Ada, Ben or Cleo".
fn any_of(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [names @ .., last] => format!("{} or {last}", names.join(", ")),
    }
}

pub fn empty_projects(count: usize) -> String {
    if count == 1 {
        "1 project shows no app to its members yet".into()
    } else {
        format!("{count} projects show no app to their members yet")
    }
}

/// What a project says that shows no app: whom a member can ask, and what an
/// admin can do.
pub fn no_apps(project: &ProjectApps, manages: bool) -> Vec<String> {
    if manages {
        return vec![
            "Members of this project see no app yet.".into(),
            format!("Open one of its services and choose {SHOW}."),
        ];
    }
    let ask = match any_of(&project.apps.admins) {
        names if names.is_empty() => "This project has no admin to ask for one.".into(),
        names => format!("Ask {names} to show you one."),
    };
    vec!["This project has no apps for you yet.".into(), ask]
}

/// What the screen of a service says when members have a tile for it.
pub fn shown_as(app: &str) -> String {
    format!("Members see this service as {app} on their dashboard.")
}

/// The name of a control of one tile, for a screen reader.
pub fn on(label: &str, app: &str) -> String {
    format!("{label}: {app}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_told_in_one_unit() {
        for (seconds, expected) in [
            (0, "less than a minute"),
            (59, "less than a minute"),
            (60, "1 minute"),
            (3_599, "59 minutes"),
            (7_300, "2 hours"),
            (90_000, "1 day"),
        ] {
            assert_eq!(ago(1_000, 1_000 + seconds), expected);
        }
        // The clocks of two answers can differ a little.
        assert_eq!(ago(1_001, 1_000), "less than a minute");
    }

    #[test]
    fn names_read_as_a_sentence() {
        let names = |names: &[&str]| any_of(&names.iter().map(|n| (*n).into()).collect::<Vec<_>>());
        assert_eq!(names(&["Ada"]), "Ada");
        assert_eq!(names(&["Ada", "Ben"]), "Ada or Ben");
        assert_eq!(names(&["Ada", "Ben", "Cleo"]), "Ada, Ben or Cleo");
    }
}
