//! The screens a person can go to.

use canaveral_sdk::types::{Id, Me};

/// One screen. A route that shows a single thing carries its identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Connection,
    Account,
    Installation,
    Organisations,
    /// One organisation, below [`Route::Organisations`].
    Organisation(Id),
    Nodes,
    /// One node, below [`Route::Nodes`].
    Node(Id),
    /// Where a request would be placed, below [`Route::Nodes`].
    Placement,
    Projects,
    /// One project: its organisation and itself, below [`Route::Projects`].
    Project(Id, Id),
    /// The services of a project: the containers that run on the cluster.
    Services,
    /// One service: its organisation, its project and itself, below
    /// [`Route::Services`].
    Service(Id, Id, Id),
    /// The form for a service of a project, by its organisation and itself,
    /// below [`Route::Services`].
    NewService(Id, Id),
    VirtualMachines,
    /// One virtual machine: its organisation, its project and itself, below
    /// [`Route::VirtualMachines`].
    Vm(Id, Id, Id),
    Queue,
    /// One ephemeral request: its organisation, its project and itself,
    /// below [`Route::Queue`].
    Ephemeral(Id, Id, Id),
    Routes,
    /// One route: its organisation, its project and itself, below
    /// [`Route::Routes`].
    RouteDetail(Id, Id, Id),
    /// The managed databases of a project.
    Databases,
}

/// A named group of screens in the navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub routes: &'static [Route],
}

/// The navigation, in the order it is shown, read and stepped through.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "You",
        routes: &[Route::Connection, Route::Account],
    },
    Section {
        title: "Administration",
        routes: &[Route::Installation, Route::Organisations, Route::Nodes],
    },
    Section {
        title: "Workloads",
        routes: &[
            Route::Projects,
            Route::Services,
            Route::VirtualMachines,
            Route::Queue,
            Route::Routes,
        ],
    },
    Section {
        title: "Storage",
        routes: &[Route::Databases],
    },
];

impl Route {
    /// Every top-level screen, in navigation order. A screen that shows one
    /// thing is reached from its parent.
    pub fn all() -> impl Iterator<Item = Route> {
        SECTIONS.iter().flat_map(|section| section.routes).copied()
    }

    /// Where a person starts once signed in: with what they run, else with the
    /// machines they look after. Someone who has neither yet starts at their
    /// account, which is where they accept an invitation.
    pub fn home(me: &Me) -> Route {
        if !me.memberships.is_empty() {
            Route::Projects
        } else if me.account.operator {
            Route::Nodes
        } else {
            Route::Account
        }
    }

    /// Whether the navigation offers this screen. What only an operator can
    /// read is left out for someone who is signed in and is not one.
    pub fn is_offered(self, me: Option<&Me>) -> bool {
        match self {
            Route::Installation | Route::Nodes => me.is_none_or(|me| me.account.operator),
            _ => true,
        }
    }

    /// The name of the screen, the same wherever it appears.
    pub fn title(self) -> &'static str {
        match self {
            Route::Connection => "Connection",
            Route::Account => "Account",
            Route::Installation => "Installation",
            Route::Organisations => "Organisations",
            Route::Organisation(_) => "Organisation",
            Route::Nodes => "Cluster",
            Route::Node(_) => "Node",
            Route::Placement => "Placement",
            Route::Projects => "Projects",
            Route::Project(..) => "Project",
            Route::Services => "Services",
            Route::Service(..) => "Service",
            Route::NewService(..) => "New service",
            Route::VirtualMachines => "Virtual machines",
            Route::Vm(..) => "Virtual machine",
            Route::Queue => "Queue",
            Route::Ephemeral(..) => "Ephemeral request",
            Route::Routes => "Routes",
            Route::RouteDetail(..) => "Route",
            Route::Databases => "Databases",
        }
    }

    /// The top-level screen that the navigation highlights for this one.
    pub fn parent(self) -> Route {
        match self {
            Route::Organisation(_) => Route::Organisations,
            Route::Node(_) | Route::Placement => Route::Nodes,
            Route::Project(..) => Route::Projects,
            Route::Service(..) | Route::NewService(..) => Route::Services,
            Route::Vm(..) => Route::VirtualMachines,
            Route::Ephemeral(..) => Route::Queue,
            Route::RouteDetail(..) => Route::Routes,
            route => route,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAB: &str = "7e000000-0000-4000-8000-000000000001";
    const PROJECT: &str = "9b000000-0000-4000-8000-000000000001";
    const THING: &str = "5c000000-0000-4000-8000-000000000001";

    /// A service, a virtual machine, an ephemeral request and a route of one
    /// project.
    fn details() -> [Route; 4] {
        let (lab, project, thing) = (
            LAB.parse().unwrap(),
            PROJECT.parse().unwrap(),
            THING.parse().unwrap(),
        );
        [
            Route::Service(lab, project, thing),
            Route::Vm(lab, project, thing),
            Route::Ephemeral(lab, project, thing),
            Route::RouteDetail(lab, project, thing),
        ]
    }

    fn new_service() -> Route {
        Route::NewService(LAB.parse().unwrap(), PROJECT.parse().unwrap())
    }

    fn me(operator: bool, member: bool) -> Me {
        let membership = serde_json::json!({
            "id": THING, "createdAt": 1, "version": 1, "organisationId": LAB,
            "accountId": THING, "displayName": "Ada Example", "role": "member",
        });
        serde_json::from_value(serde_json::json!({
            "account": { "id": THING, "createdAt": 1, "version": 1,
                         "displayName": "Ada Example", "operator": operator },
            "memberships": if member { vec![membership] } else { vec![] },
        }))
        .unwrap()
    }

    #[test]
    fn a_person_starts_with_what_they_have() {
        assert_eq!(Route::home(&me(false, true)), Route::Projects);
        assert_eq!(Route::home(&me(true, true)), Route::Projects);
        assert_eq!(Route::home(&me(true, false)), Route::Nodes);
        assert_eq!(Route::home(&me(false, false)), Route::Account);
    }

    #[test]
    fn only_an_operator_is_offered_what_only_an_operator_can_read() {
        let hidden = |me: Option<&Me>| -> Vec<Route> {
            Route::all().filter(|route| !route.is_offered(me)).collect()
        };
        assert_eq!(hidden(None), []);
        assert_eq!(hidden(Some(&me(true, false))), []);
        assert_eq!(
            hidden(Some(&me(false, true))),
            [Route::Installation, Route::Nodes]
        );
    }

    #[test]
    fn the_navigation_lists_no_screen_twice() {
        let routes: Vec<_> = Route::all().collect();
        for (index, route) in routes.iter().enumerate() {
            assert!(
                !routes[..index].contains(route),
                "{route:?} is listed twice"
            );
        }
    }

    #[test]
    fn every_screen_has_its_own_name() {
        let mut titles: Vec<_> = Route::all().map(Route::title).collect();
        titles.push(Route::Organisation(LAB.parse().unwrap()).title());
        titles.push(Route::Node(LAB.parse().unwrap()).title());
        titles.push(Route::Placement.title());
        titles.push(Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap()).title());
        for detail in details() {
            titles.push(detail.title());
        }
        titles.push(new_service().title());
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), Route::all().count() + 9);
    }

    #[test]
    fn a_detail_screen_belongs_to_its_list() {
        let lab = Route::Organisation(LAB.parse().unwrap());
        assert_eq!(lab.parent(), Route::Organisations);
        assert!(!Route::all().any(|route| route == lab));
        for route in Route::all() {
            assert_eq!(route.parent(), route);
        }
        for detail in [Route::Node(LAB.parse().unwrap()), Route::Placement] {
            assert_eq!(detail.parent(), Route::Nodes);
            assert!(!Route::all().any(|route| route == detail));
        }
        // Two organisations are two screens.
        let other = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        assert_ne!(lab, other);

        let project = Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap());
        assert_eq!(project.parent(), Route::Projects);
        assert!(!Route::all().any(|route| route == project));

        assert_eq!(new_service().parent(), Route::Services);
        assert!(!Route::all().any(|route| route == new_service()));

        let parents = [
            Route::Services,
            Route::VirtualMachines,
            Route::Queue,
            Route::Routes,
        ];
        for (detail, parent) in details().into_iter().zip(parents) {
            assert_eq!(detail.parent(), parent);
            assert!(!Route::all().any(|route| route == detail));
        }
    }
}
