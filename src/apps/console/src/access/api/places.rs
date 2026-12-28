//! Where the person was last, so the next start opens there. It is kept in the
//! folder of the profile: each installation has its own, and it goes when the
//! profile goes. Losing it only means a start at home, so a file that cannot be
//! read or written is no failure to show.

use std::{fs, path::PathBuf};

use canaveral_sdk::types::Id;

use super::Session;
use crate::model::route::Route;

// Each file starts with the account it is of: another person can sign in with
// the same profile, and starts anew.

/// The screen by its name.
const PLACE: &str = "console-place";
/// The project chosen, with its organisation before it.
const PROJECT: &str = "console-project";

impl Session {
    /// Keeps where the person is from now on, and tells where they were. Only
    /// the window that follows a sign-in does: a picture of a screen, or a test
    /// of one, is not a visit.
    pub fn follow_places(&mut self) {
        self.keeps_places = true;
    }

    /// The file, and the account that is signed in. The others see no place.
    fn kept(&self, file: &str) -> Option<(PathBuf, Id)> {
        let account = self.state.me().filter(|_| self.keeps_places)?.account.id;
        let (profiles, name) = (self.profiles.as_ref()?, self.profile.as_ref()?);
        Some((profiles.root().join(name.as_str()).join(file), account))
    }

    fn read_kept(&self, file: &str) -> Option<String> {
        let (file, account) = self.kept(file)?;
        let text = fs::read_to_string(file).ok()?;
        let (of, kept) = text.trim().split_once(' ')?;
        of.parse::<Id>()
            .is_ok_and(|of| of == account)
            .then(|| kept.to_owned())
    }

    fn keep(&self, file: &str, what: &str) {
        if let Some((file, account)) = self.kept(file) {
            let _ = fs::write(file, format!("{account} {what}"));
        }
    }

    /// The screen that the person was on last with this profile.
    pub fn last_place(&self) -> Option<Route> {
        Route::kept(&self.read_kept(PLACE)?, self.last_project())
    }

    /// Keeps `route` for the next start, if it is a place to start at.
    pub fn keep_place(&self, route: Route) {
        if let Some(name) = route.keep() {
            self.keep(PLACE, name);
        }
    }

    /// The project that the person chose last, after its organisation.
    pub fn last_project(&self) -> Option<(Id, Id)> {
        let ids = self.read_kept(PROJECT)?;
        let (organisation, project) = ids.split_once(' ')?;
        Some((organisation.parse().ok()?, project.parse().ok()?))
    }

    pub fn keep_project(&self, organisation: Id, project: Id) {
        self.keep(PROJECT, &format!("{organisation} {project}"));
    }
}
