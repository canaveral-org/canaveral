//! Where the person was last, so the next start opens there. It is kept in the
//! folder of the profile: each installation has its own, and it goes when the
//! profile goes. Losing it only means a start at home, so a file that cannot be
//! read or written is no failure to show.

use std::{fs, path::PathBuf};

use canaveral_sdk::types::Id;

use super::Session;
use crate::model::route::Route;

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

    fn kept(&self, file: &str) -> Option<PathBuf> {
        // Only of someone who is signed in: the others see no place.
        if !self.keeps_places || self.state.me().is_none() {
            return None;
        }
        let (profiles, name) = (self.profiles.as_ref()?, self.profile.as_ref()?);
        Some(profiles.root().join(name.as_str()).join(file))
    }

    /// The screen that the person was on last with this profile.
    pub fn last_place(&self) -> Option<Route> {
        let name = fs::read_to_string(self.kept(PLACE)?).ok()?;
        Route::kept(name.trim(), self.last_project())
    }

    /// Keeps `route` for the next start, if it is a place to start at.
    pub fn keep_place(&self, route: Route) {
        if let (Some(file), Some(name)) = (self.kept(PLACE), route.keep()) {
            let _ = fs::write(file, name);
        }
    }

    /// The project that the person chose last, after its organisation.
    pub fn last_project(&self) -> Option<(Id, Id)> {
        let ids = fs::read_to_string(self.kept(PROJECT)?).ok()?;
        let (organisation, project) = ids.trim().split_once(' ')?;
        Some((organisation.parse().ok()?, project.parse().ok()?))
    }

    pub fn keep_project(&self, organisation: Id, project: Id) {
        if let Some(file) = self.kept(PROJECT) {
            let _ = fs::write(file, format!("{organisation} {project}"));
        }
    }
}
