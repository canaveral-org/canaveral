//! The screens a person can go to.

use canaveral_sdk::types::{Id, Me};

use super::apps;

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
    /// Everything in one project, on a canvas or in a list: its organisation
    /// and itself, below [`Route::Projects`].
    ProjectCanvas(Id, Id),
    /// The name, access and keys of one project: its organisation and itself,
    /// below [`Route::Projects`].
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
    /// The apps that projects show to their members.
    Dashboard,
}

/// Whom the window is for: which screens it offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// Someone who runs the installation: every screen.
    Operators,
    /// Someone who builds in a project: all but what only an operator can read.
    Builders,
    /// Someone who only uses what is shown to them: no technical screen.
    Members,
}

impl Audience {
    /// Whether the window goes to `route` for them. The API refuses what a
    /// person may not see. This keeps a member from screens that only refuse.
    pub fn may_visit(self, route: Route) -> bool {
        self != Audience::Members || route.parent().is_offered(self)
    }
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
        title: "Apps",
        routes: &[Route::Dashboard],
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

    /// Where the place opens for these people: at the first screen that they
    /// are offered. A place with none is not offered either.
    pub fn entrance(&self, audience: Audience) -> Option<Route> {
        let mut routes = self.routes.iter().copied();
        routes.find(|route| route.is_offered(audience))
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

    /// Where a person starts once signed in: with what they run, with the apps
    /// that others show them, else with the machines they look after. Someone who has neither yet starts at their
    /// account, which is where they accept an invitation.
    pub fn home(me: &Me) -> Route {
        if !me.memberships.is_empty() {
            match apps::runs(me) {
                Some(_) => Route::Projects,
                None => Route::Dashboard,
            }
        } else if me.account.operator {
            Route::Nodes
        } else {
            Route::Account
        }
    }

    /// Whether the navigation offers this screen.
    pub fn is_offered(self, audience: Audience) -> bool {
        match self {
            Route::Nodes | Route::Placement | Route::Installation => {
                audience == Audience::Operators
            }
            Route::Dashboard | Route::Account | Route::Connection => true,
            _ => audience != Audience::Members,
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
            Route::ProjectCanvas(..) => "Project",
            Route::Project(..) => "Project settings",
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
            Route::Dashboard => "Apps",
        }
    }

    /// The screen that this one is reached from, or itself when a bar leads to it.
    pub fn parent(self) -> Route {
        match self {
            Route::Organisation(_) => Route::Organisations,
            Route::Node(_) => Route::Nodes,
            Route::ProjectCanvas(..) | Route::Project(..) => Route::Projects,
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

    /// Someone who may run the installation, with a `role` in Example Lab.
    fn me(operator: bool, role: Option<&str>) -> Me {
        let membership = serde_json::json!({
            "id": THING, "createdAt": 1, "version": 1, "organisationId": LAB,
            "accountId": THING, "displayName": "Ada Example", "role": role,
        });
        serde_json::from_value(serde_json::json!({
            "account": { "id": THING, "createdAt": 1, "version": 1,
                         "displayName": "Ada Example", "operator": operator },
            "memberships": if role.is_some() { vec![membership] } else { vec![] },
        }))
        .unwrap()
    }

    #[test]
    fn a_person_starts_with_what_they_have() {
        assert_eq!(Route::home(&me(false, Some("owner"))), Route::Projects);
        assert_eq!(Route::home(&me(true, Some("member"))), Route::Projects);
        assert_eq!(Route::home(&me(false, Some("member"))), Route::Dashboard);
        assert_eq!(Route::home(&me(true, None)), Route::Nodes);
        assert_eq!(Route::home(&me(false, None)), Route::Account);
    }

    #[test]
    fn only_an_operator_is_offered_what_only_an_operator_can_read() {
        let hidden = |audience: Audience| -> Vec<Route> {
            Route::all()
                .filter(|route| !route.is_offered(audience))
                .collect()
        };
        assert_eq!(hidden(Audience::Operators), []);
        assert_eq!(
            hidden(Audience::Builders),
            [Route::Nodes, Route::Placement, Route::Installation]
        );
    }

    #[test]
    fn a_member_gets_no_technical_screen() {
        let open: Vec<_> = Route::all()
            .filter(|route| Audience::Members.may_visit(*route))
            .collect();
        assert_eq!(open, [Route::Dashboard, Route::Account, Route::Connection]);
        for detail in details() {
            assert!(!Audience::Members.may_visit(detail));
            assert!(Audience::Builders.may_visit(detail));
        }
        assert!(Route::all().all(|route| Audience::Operators.may_visit(route)));
    }

    #[test]
    fn a_place_opens_only_at_a_screen_that_the_person_is_offered() {
        let entrances = |audience: Audience| -> Vec<Route> {
            AREAS
                .iter()
                .filter_map(|area| area.entrance(audience))
                .collect()
        };
        let main: Vec<_> = AREAS.iter().map(Area::main).collect();
        assert_eq!(entrances(Audience::Operators), main);
        assert_eq!(
            entrances(Audience::Builders),
            [
                Route::Projects,
                Route::Databases,
                Route::Dashboard,
                Route::Account
            ]
        );
        assert_eq!(
            entrances(Audience::Members),
            [Route::Dashboard, Route::Account]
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
        titles.push(Route::ProjectCanvas(LAB.parse().unwrap(), PROJECT.parse().unwrap()).title());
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
        let node = Route::Node(LAB.parse().unwrap());
        assert_eq!(node.parent(), Route::Nodes);
        assert!(!Route::all().any(|route| route == node));
        // Two organisations are two screens.
        let other = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        assert_ne!(lab, other);

        let (organisation, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
        for project in [
            Route::ProjectCanvas(organisation, project),
            Route::Project(organisation, project),
        ] {
            assert_eq!(project.parent(), Route::Projects);
            assert!(!Route::all().any(|route| route == project));
        }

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
            assert_eq!(detail.area().title, "Projects");
            assert!(!Route::all().any(|route| route == detail));
        }
    }
}
