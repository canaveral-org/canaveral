//! Where the person was last, so the next start opens there, and what they
//! drew on a canvas and did not apply. It is kept in the folder of the profile:
//! each installation has its own, and it goes when the profile goes. Losing it
//! only means a start at home and lines to draw again, so a file that cannot be
//! read or written is no failure to show.

use std::{
    fs,
    path::{Path, PathBuf},
};

use canaveral_sdk::types::Id;

use super::Session;
use crate::model::route::Route;

// Each file starts with the account it is of: another person can sign in with
// the same profile, and starts anew.

/// The screen by its name.
const PLACE: &str = "console-place";
/// The changes on a canvas, by account and project.
const DRAFTS: &str = "console-drafts";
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
        Some((self.in_profile(file)?, self.state.me()?.account.id))
    }

    fn in_profile(&self, file: &str) -> Option<PathBuf> {
        let name = self.profile.as_ref().filter(|_| self.keeps_places)?;
        let profiles = self.profiles.as_ref()?;
        Some(profiles.root().join(name.as_str()).join(file))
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

    /// Each account has its own, so nobody writes over those of another. The
    /// screen says whose they are: a lost connection does not end its drafts.
    fn drafts(&self, account: Id, project: Id) -> Option<PathBuf> {
        self.in_profile(&format!("{DRAFTS}-{account}-{project}"))
    }

    /// The changes of this account that waited on the canvas of this project.
    pub fn last_drafts(&self, account: Id, project: Id) -> Option<String> {
        fs::read_to_string(self.drafts(account, project)?).ok()
    }

    fn moves_file(&self, account: Id, (organisation, project): (Id, Id)) -> Option<PathBuf> {
        self.in_profile(&format!("console-moves-{account}-{organisation}-{project}"))
    }

    pub(crate) fn last_moves(&self, account: Id, place: (Id, Id)) -> Option<String> {
        fs::read_to_string(self.moves_file(account, place)?).ok()
    }

    pub(crate) fn keep_moves(&self, account: Id, place: (Id, Id), draft: Option<&str>) {
        if let Some(file) = self.moves_file(account, place) {
            let _ = match draft {
                Some(draft) => replace(&file, draft),
                None => fs::remove_file(file),
            };
        }
    }

    /// Keeps the changes that wait on the canvas of this project, if any do.
    pub fn keep_drafts(&self, account: Id, project: Id, drafts: Option<&str>) {
        let Some(file) = self.drafts(account, project) else {
            return;
        };
        let _ = match drafts {
            Some(drafts) => replace(&file, drafts),
            None => fs::remove_file(file),
        };
    }
}

/// Writes a file as a whole, so that half a folder is never read.
fn replace(file: &Path, text: &str) -> std::io::Result<()> {
    let new = file.with_extension("new");
    fs::write(&new, text)?;
    fs::rename(new, file)
}
