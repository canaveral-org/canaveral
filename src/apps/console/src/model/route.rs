//! The screens a person can go to.

use canaveral_sdk::types::Id;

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
    /// Where a request would be placed.
    Placement,
    Projects,
    /// One project: its organisation and itself, below [`Route::Projects`].
    Project(Id, Id),
    /// The services of a project: the containers that run on the cluster.
    Services,
    /// One service: its organisation, its project and itself, below
    /// [`Route::Services`].
    Service(Id, Id, Id),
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

/// A main place of the application, in the bar at the side. What people rarely
/// need, such as the queue, is one level deeper: a tab above its screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub title: &'static str,
    /// Its screens. The first is where the place opens.
    pub routes: &'static [Route],
}

/// The main places, in the order they are shown, read and stepped through.
pub const AREAS: &[Area] = &[
    Area {
        title: "Projects",
        routes: &[
            Route::Projects,
            Route::Services,
            Route::VirtualMachines,
            Route::Routes,
            Route::Queue,
        ],
    },
    Area {
        title: "Cluster",
        routes: &[Route::Nodes, Route::Placement, Route::Installation],
    },
    Area {
        title: "Storage",
        routes: &[Route::Databases],
    },
    Area {
        title: "Account",
        routes: &[Route::Account, Route::Connection, Route::Organisations],
    },
];

impl Area {
    /// Where the place opens.
    pub fn main(&self) -> Route {
        self.routes[0]
    }
}

impl Route {
    /// Every screen that a bar leads to, in the order of the places. A screen
    /// that shows one thing is reached from its parent.
    pub fn all() -> impl Iterator<Item = Route> {
        AREAS.iter().flat_map(|area| area.routes).copied()
    }

    /// The main place that this screen is in.
    pub fn area(self) -> &'static Area {
        let parent = self.parent();
        AREAS
            .iter()
            .find(|area| area.routes.contains(&parent))
            .expect("every screen is in a place")
    }

    /// Its words on a tab. The first screen of a place does not repeat the
    /// name of the place.
    pub fn tab(self) -> &'static str {
        if self.title() == self.area().title {
            "Overview"
        } else {
            self.title()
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
            Route::Nodes => "Nodes",
            Route::Node(_) => "Node",
            Route::Placement => "Placement",
            Route::Projects => "Projects",
            Route::Project(..) => "Project",
            Route::Services => "Services",
            Route::Service(..) => "Service",
            Route::VirtualMachines => "Virtual machines",
            Route::Vm(..) => "Virtual machine",
            Route::Queue => "Queue",
            Route::Ephemeral(..) => "Ephemeral request",
            Route::Routes => "Routes",
            Route::RouteDetail(..) => "Route",
            Route::Databases => "Databases",
        }
    }

    /// The screen that this one is reached from, or itself when a bar leads to it.
    pub fn parent(self) -> Route {
        match self {
            Route::Organisation(_) => Route::Organisations,
            Route::Node(_) => Route::Nodes,
            Route::Project(..) => Route::Projects,
            Route::Service(..) => Route::Services,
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
    fn a_place_is_never_named_twice_on_its_own_screens() {
        for area in AREAS {
            for route in area.routes {
                assert_eq!(route.area(), area);
                assert_ne!(route.tab(), area.title);
            }
        }
    }

    #[test]
    fn every_screen_has_its_own_name() {
        let mut titles: Vec<_> = Route::all().map(Route::title).collect();
        titles.push(Route::Organisation(LAB.parse().unwrap()).title());
        titles.push(Route::Node(LAB.parse().unwrap()).title());
        titles.push(Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap()).title());
        for detail in details() {
            titles.push(detail.title());
        }
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), Route::all().count() + 7);
    }

    #[test]
    fn a_detail_screen_belongs_to_its_list() {
        let lab = Route::Organisation(LAB.parse().unwrap());
        assert_eq!(lab.parent(), Route::Organisations);
        assert!(!Route::all().any(|route| route == lab));
        for route in Route::all() {
            assert_eq!(route.parent(), route);
        }
        let node = Route::Node(LAB.parse().unwrap());
        assert_eq!(node.parent(), Route::Nodes);
        assert!(!Route::all().any(|route| route == node));
        // Two organisations are two screens.
        let other = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        assert_ne!(lab, other);

        let project = Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap());
        assert_eq!(project.parent(), Route::Projects);
        assert!(!Route::all().any(|route| route == project));

        let parents = [
            Route::Services,
            Route::VirtualMachines,
            Route::Queue,
            Route::Routes,
        ];
        for (detail, parent) in details().into_iter().zip(parents) {
            assert_eq!(detail.parent(), parent);
            assert_eq!(detail.area().title, "Projects");
            assert!(!Route::all().any(|route| route == detail));
        }
    }
}
