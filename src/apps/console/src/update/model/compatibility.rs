//! What an installation of another version than the Console can and cannot do.
//! The API lists its own operations, so nothing here compares version numbers.

use std::collections::BTreeSet;

use canaveral_sdk::operation;

use super::route::Route;

/// How the operations of an installation differ from the ones that this
/// Console knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compatibility {
    /// Operations that this Console knows and the installation does not have.
    missing: BTreeSet<String>,
    /// Whether the installation has operations that this Console does not know.
    pub newer: bool,
}

impl Compatibility {
    pub fn compare<'a>(
        known: impl IntoIterator<Item = &'a str>,
        offered: &BTreeSet<String>,
    ) -> Self {
        let known: BTreeSet<&str> = known.into_iter().collect();
        Self {
            missing: known
                .iter()
                .filter(|operation| !offered.contains(**operation))
                .map(|operation| (*operation).to_owned())
                .collect(),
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

    /// Whether the installation lacks what this screen reads first.
    pub fn lacks(&self, route: Route) -> bool {
        reads(route).is_some_and(|operation| self.missing.contains(operation))
    }

    /// The screens that do not work with the installation.
    pub fn missing_screens(&self) -> impl Iterator<Item = Route> + '_ {
        Route::all().filter(|route| self.lacks(*route))
    }
}

/// The operation without which a screen, or the list it belongs to, has
/// nothing to show.
pub fn reads(route: Route) -> Option<&'static str> {
    let operation = match route.parent() {
        Route::Installation => operation::GET_INSTALLATION,
        Route::Organisations => operation::LIST_ORGANISATIONS,
        Route::Nodes => operation::LIST_NODES,
        Route::Placement => operation::EXPLAIN_PLACEMENT,
        Route::Projects => operation::LIST_PROJECTS,
        Route::Services => operation::LIST_SERVICES,
        Route::VirtualMachines => operation::LIST_VMS,
        Route::Queue => operation::LIST_EPHEMERAL,
        Route::Routes => operation::LIST_ROUTES,
        Route::Databases => operation::LIST_DATABASES,
        // The Console's own, and what signing in reads.
        _ => return None,
    };
    Some(operation.operation_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_same_operations_are_no_difference() {
        let same = Compatibility::compare(["getMe", "listVms"], &set(&["getMe", "listVms"]));
        assert_eq!(same, Compatibility::default());
        assert!(!same.older());
    }

    #[test]
    fn an_older_installation_lacks_the_screens_it_has_no_operation_for() {
        let older = Compatibility::compare(
            ["getMe", "listVms", "listDatabases", "createVm"],
            &set(&["getMe", "listVms"]),
        );
        assert!(older.older() && !older.newer);
        let missing: Vec<_> = older.missing_screens().collect();
        assert_eq!(missing, [Route::Databases]);
        assert!(!older.lacks(Route::VirtualMachines));
        assert!(!older.lacks(Route::Connection));
    }

    #[test]
    fn a_newer_installation_has_operations_of_its_own() {
        let newer = Compatibility::compare(["getMe"], &set(&["getMe", "listFuture"]));
        assert!(newer.newer && !newer.older());
        assert_eq!(newer.missing_screens().count(), 0);
        // Something new and something gone: neither side is simply older.
        let other = Compatibility::compare(["getMe", "listVms"], &set(&["getMe", "listFuture"]));
        assert!(other.newer && !other.older() && other.lacks(Route::VirtualMachines));
    }

    #[test]
    fn every_screen_but_the_consoles_own_names_what_it_reads() {
        for route in Route::all() {
            let own = matches!(route, Route::Connection | Route::Account);
            assert_eq!(reads(route).is_none(), own, "{route:?}");
        }
    }
}
