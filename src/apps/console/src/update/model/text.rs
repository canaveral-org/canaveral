//! The words about the Console's own version and its updates.

use crate::update::{Build, Problem, Refusal, State, Track};

pub const SECTION: &str = "This app";
pub const TRACK: &str = "Updates";
pub const CHECK: &str = "Check for updates";
pub const INSTALL: &str = "Install and restart";

/// Which build this is. The commit is left out: `--version` prints it.
pub fn version(build: Build<'_>) -> String {
    match build.number {
        Some(number) => format!("Canaveral Console {} (build {number})", build.version),
        None => format!("Canaveral Console {build}"),
    }
}

pub fn track(track: Track) -> &'static str {
    match track {
        Track::Stable => "Stable: builds that were approved for everyone",
        Track::Nightly => "Nightly: the last build of an earlier day",
        Track::Dev => "Dev: every change at once, tried the least",
    }
}

/// What the panel says under the version, one paragraph each.
pub fn state(state: &State) -> Vec<String> {
    match state {
        State::Off(problem) | State::Failed(problem) => self::problem(problem),
        State::Idle => Vec::new(),
        State::Checking => vec!["Looking for updates…".into()],
        State::UpToDate => vec!["There is no newer build.".into()],
        State::Offered(offer) => vec![
            format!(
                "Version {} (build {}) is available.",
                offer.version, offer.number
            ),
            "Installing it closes this window and opens the new version. You stay signed in."
                .into(),
        ],
        State::Installing(offer) => vec![
            format!(
                "Installing version {} (build {})…",
                offer.version, offer.number
            ),
            "The Console restarts when it is done.".into(),
        ],
    }
}

fn problem(problem: &Problem) -> Vec<String> {
    let texts: [&str; 2] = match problem {
        Problem::NotAnApp => return vec!["This build does not update itself.".into()],
        Problem::NotMoved => [
            "The Console cannot update itself from here.",
            "Quit it, move it to the Applications folder and open it again.",
        ],
        Problem::NotWritable => [
            "The update was not installed: you may not change this app.",
            "Ask an administrator of this Mac to install the new version.",
        ],
        Problem::Unreachable => [
            "The Console could not get the update from GitHub.",
            "Check the connection to the internet, then try again.",
        ],
        Problem::NeedsSystem(system) => {
            return vec![
                format!("The new version needs macOS {system} or later."),
                "This version keeps working.".into(),
            ];
        }
        Problem::Refused(Refusal::NotNewer) => [
            "The build that was offered is not newer than this one, so it was refused.",
            "This version keeps working.",
        ],
        Problem::Refused(Refusal::NotSigned | Refusal::OtherSigner) => [
            "The build that was offered is not signed by Canaveral, so it was refused.",
            "This version keeps working. Do not install that build by hand.",
        ],
        Problem::Refused(Refusal::NotForThisApp | Refusal::Changed) => [
            "The build that was offered is not the one that Canaveral signed, so it was refused.",
            "This version keeps working. Try again later.",
        ],
        Problem::DoesNotStart => [
            "The new version did not start, so this one was kept.",
            "Try again when there is a later build.",
        ],
        Problem::Replaced => [
            "The app was replaced while it was open.",
            "Quit the Console and open it again.",
        ],
        Problem::NotRestored(path) => {
            return vec![
                "The new version did not start, and this one could not be put back.".into(),
                format!(
                    "It is at {}. That folder is hidden: in the Finder, choose Go to Folder and enter it.",
                    path.parent().unwrap_or(path).display()
                ),
                "Then move the app back to where it was.".into(),
            ];
        }
    };
    texts.map(String::from).into()
}
