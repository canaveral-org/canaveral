//! What an installation of another version than the Console can and cannot do.
//! The API lists its own operations, so nothing here compares version numbers.

use std::collections::BTreeSet;

use super::route::Route;

/// How the operations of an installation differ from the ones that this
/// Console knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compatibility {
    /// Operations that this Console knows and the installation does not have.
    missing: BTreeSet<String>,
    /// The screens that have nothing to show without one of those.
    screens: Vec<Route>,
    /// Whether the installation has operations that this Console does not know.
    pub newer: bool,
}

impl Compatibility {
    /// `reads` names the operation without which a screen has nothing to show.
    pub fn compare<'a>(
        known: impl IntoIterator<Item = &'a str>,
        offered: &BTreeSet<String>,
        reads: impl Fn(Route) -> Option<&'a str>,
    ) -> Self {
        let known: BTreeSet<&str> = known.into_iter().collect();
        let missing: BTreeSet<String> = known
            .iter()
            .filter(|operation| !offered.contains(**operation))
            .map(|operation| (*operation).to_owned())
            .collect();
        Self {
            screens: Route::all()
                .filter(|route| reads(*route).is_some_and(|one| missing.contains(one)))
                .collect(),
            missing,
            newer: offered.iter().any(|one| !known.contains(one.as_str())),
        }
    }

    pub fn differs(&self) -> bool {
        self.newer || !self.missing.is_empty()
    }

    /// Whether the installation is older. One that lacks something and has
    /// something new is only another version.
    pub fn older(&self) -> bool {
        !self.newer && !self.missing.is_empty()
    }

    /// Whether something that the Console knows does not work.
    pub fn lacks_something(&self) -> bool {
        !self.missing.is_empty()
    }

    /// Whether the installation lacks what this screen, or the list it belongs
    /// to, reads first.
    pub fn lacks(&self, route: Route) -> bool {
        self.screens.contains(&route.parent())
    }

    /// The screens that do not work with the installation.
    pub fn missing_screens(&self) -> impl Iterator<Item = Route> + '_ {
        self.screens.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(known: &[&'static str], offered: &[&str]) -> Compatibility {
        let offered = offered.iter().map(|name| (*name).to_owned()).collect();
        Compatibility::compare(known.iter().copied(), &offered, |route| match route {
            Route::VirtualMachines => Some("listVms"),
            Route::Databases => Some("listDatabases"),
            _ => None,
        })
    }

    #[test]
    fn the_same_operations_are_no_difference() {
        let same = compare(&["getMe", "listVms"], &["getMe", "listVms"]);
        assert_eq!(same, Compatibility::default());
        assert!(!same.older());
    }

    #[test]
    fn an_older_installation_lacks_the_screens_it_has_no_operation_for() {
        let older = compare(
            &["getMe", "listVms", "listDatabases", "createVm"],
            &["getMe", "listVms"],
        );
        assert!(older.older() && !older.newer);
        let missing: Vec<_> = older.missing_screens().collect();
        assert_eq!(missing, [Route::Databases]);
        assert!(!older.lacks(Route::VirtualMachines));
        assert!(!older.lacks(Route::Connection));
    }

    #[test]
    fn a_newer_installation_has_operations_of_its_own() {
        let newer = compare(&["getMe"], &["getMe", "listFuture"]);
        assert!(newer.newer && !newer.older());
        assert_eq!(newer.missing_screens().count(), 0);
        // Something new and something gone: neither side is simply older.
        let other = compare(&["getMe", "listVms"], &["getMe", "listFuture"]);
        assert!(other.newer && !other.older() && other.lacks(Route::VirtualMachines));
    }
}
