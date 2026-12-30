//! The screens a person can go to.

use canaveral_sdk::types::{Id, Me};

/// One screen. A route that shows a single thing carries its identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Old links and the original Home shortcut open Projects.
    Home,
    Connection,
    Account,
    Appearance,
    Installation,
    Organisations,
    Invitations,
    /// One organisation, below [`Route::Organisations`].
    Organisation(Id),
    Nodes,
    ClusterSummary,
    /// One node, below [`Route::Nodes`].
    Node(Id),
    /// Where a request would be placed.
    Placement,
    Limits,
    /// Everything that can be adjusted in the cluster.
    Settings,
    Projects,
    /// Everything in one project, on a canvas or in a list: its organisation
    /// and itself, below [`Route::Projects`].
    ProjectCanvas(Id, Id),
    /// The name, access and keys of one project: its organisation and itself,
    /// below [`Route::Projects`].
    Project(Id, Id),
    ProjectCharts(Id, Id),
    ProjectLogs(Id, Id),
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
    /// One database: its organisation, project and ID, in Storage.
    Database(Id, Id, Id),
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
    /// person may not see. A project can explain who may open it.
    pub fn may_visit(self, route: Route) -> bool {
        matches!(route, Route::ProjectCanvas(..))
            || self != Audience::Members
            || route.parent().is_offered(self)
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
        ],
    },
    Area {
        title: "Apps",
        routes: &[Route::Dashboard],
    },
    Area {
        title: "Cluster",
        routes: &[Route::Nodes, Route::ClusterSummary, Route::Installation],
    },
    Area {
        title: "Storage",
        routes: &[Route::Databases],
    },
    Area {
        title: "Use",
        routes: &[Route::Placement, Route::Limits, Route::Queue],
    },
    Area {
        title: "People",
        routes: &[Route::Organisations, Route::Invitations],
    },
    Area {
        title: "Settings",
        routes: &[
            Route::Settings,
            Route::Account,
            Route::Connection,
            Route::Appearance,
        ],
    },
];

impl Area {
    /// Where the place opens.
    pub fn main(&self) -> Route {
        self.routes[0]
    }

    /// Members have a bar for their apps. Their account is in the person menu.
    pub(crate) fn in_side_bar(self, audience: Audience) -> bool {
        audience != Audience::Members || self.main() == Route::Dashboard
    }

    /// Where the place opens for these people: at the first screen that they
    /// are offered. A place with none is not offered either.
    pub fn entrance(&self, audience: Audience) -> Option<Route> {
        let mut routes = self.routes.iter().copied();
        routes.find(|route| route.is_offered(audience))
    }
}

impl Route {
    pub fn is_personal(self) -> bool {
        matches!(self, Self::Account | Self::Appearance)
    }

    /// The project is named in the bar above these views.
    pub fn project_view_title(self) -> Option<&'static str> {
        match self {
            Self::ProjectCharts(..) => Some("Charts"),
            Self::ProjectLogs(..) => Some("Logs"),
            Self::Project(..) => Some("Settings"),
            _ => None,
        }
    }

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

    /// Where a person starts once signed in: with the apps that are shown to
    /// them, or at Projects, which says how what they run and the machines they look
    /// after do. Someone who has neither yet starts at their account, which is
    /// where they accept an invitation.
    pub fn home(me: &Me, audience: Audience) -> Route {
        if audience == Audience::Members && !me.memberships.is_empty() {
            Route::Dashboard
        } else if Route::Projects.is_open_to(me, audience) {
            Route::Projects
        } else {
            Route::Account
        }
    }

    /// Where a person starts once signed in: where they `left` off, if they may
    /// still go there, and otherwise at [`Route::home`].
    pub fn start(me: &Me, audience: Audience, left: Option<Route>) -> Route {
        left.map(Route::canonical)
            .filter(|route| audience.may_visit(*route) && route.is_open_to(me, audience))
            .unwrap_or_else(|| Route::home(me, audience))
    }

    /// Whether there is anything on this screen for this person. The screens of
    /// projects need an organisation, and a project needs its own.
    fn is_open_to(self, me: &Me, audience: Audience) -> bool {
        let is_member = |of: Id| {
            let mut memberships = me.memberships.iter();
            memberships.any(|membership| membership.organisation_id == of)
        };
        match self {
            Route::ProjectCanvas(organisation, _)
            | Route::Project(organisation, _)
            | Route::ProjectCharts(organisation, _)
            | Route::ProjectLogs(organisation, _) => is_member(organisation),
            Route::Projects => {
                audience != Audience::Members && (me.account.operator || !me.memberships.is_empty())
            }
            Route::Services
            | Route::VirtualMachines
            | Route::Routes
            | Route::Queue
            | Route::Limits => !me.memberships.is_empty(),
            Route::Databases => !me.memberships.is_empty(),
            Route::Database(organisation, ..) => is_member(organisation),
            route => route.is_offered(audience),
        }
    }

    /// The name that keeps this screen for the next start. A thing that may be
    /// gone by then is kept as the screen that lists it, except a project. The
    /// screens of the account are no place to start.
    pub fn keep(self) -> Option<&'static str> {
        match self {
            Route::ProjectCanvas(..) => Some(self.title()),
            Route::Account
            | Route::Connection
            | Route::Appearance
            | Route::Organisations
            | Route::Organisation(_)
            | Route::Invitations => None,
            route => Some(route.parent().title()),
        }
    }

    /// The screen that `name` keeps, if this version has it. `project` is the
    /// one chosen last, after its organisation.
    pub fn kept(name: &str, project: Option<(Id, Id)>) -> Option<Route> {
        if name == Self::Home.title() {
            return Some(Self::Projects);
        }
        let project = project.map(|(organisation, id)| Route::ProjectCanvas(organisation, id));
        Route::all()
            .chain(project)
            .find(|route| route.keep() == Some(name))
    }

    /// Whether the navigation offers this screen.
    pub fn is_offered(self, audience: Audience) -> bool {
        match self {
            Route::Nodes
            | Route::ClusterSummary
            | Route::Settings
            | Route::Placement
            | Route::Installation => audience == Audience::Operators,
            Route::Dashboard
            | Route::Account
            | Route::Connection
            | Route::Appearance
            | Route::Invitations => true,
            _ => audience != Audience::Members,
        }
    }

    /// The name of the screen, the same wherever it appears.
    pub fn title(self) -> &'static str {
        match self {
            Route::Home => "Home",
            Route::Connection => "Connection",
            Route::Account => "Account",
            Route::Appearance => super::text::appearance::TITLE,
            Route::Installation => "Installation",
            Route::Organisations => "Organisations",
            Route::Invitations => "Invitations",
            Route::Organisation(_) => "Organisation",
            Route::Nodes => "Cluster",
            Route::ClusterSummary => "Cluster health",
            Route::Node(_) => "Machine",
            Route::Placement => "Placement",
            Route::Limits => "Limits",
            Route::Settings => "Settings",
            Route::Projects => "Projects",
            Route::ProjectCanvas(..) => "Project",
            Route::Project(..) => "Project settings",
            Route::ProjectCharts(..) => "Project charts",
            Route::ProjectLogs(..) => "Project logs",
            Route::Services => "Services",
            Route::Service(..) => "Service",
            Route::NewService(..) => "New service",
            Route::VirtualMachines => "Virtual machines",
            Route::Vm(..) => "Virtual machine",
            Route::Queue => "Queue",
            Route::Ephemeral(..) => "Borrowed environment",
            Route::Routes => "Routes",
            Route::RouteDetail(..) => "Route",
            Route::Databases => "Databases",
            Route::Database(..) => "Database",
            Route::Dashboard => "Apps",
        }
    }

    /// What someone can find inside this screen, beyond its title.
    pub(crate) fn find_words(self) -> &'static str {
        match self {
            Self::Projects => "all projects",
            Self::Services => "containers",
            Self::VirtualMachines => "vm vms",
            Self::Routes => "addresses domains",
            Self::Dashboard => "shown apps",
            Self::Nodes => "machines hosts",
            Self::ClusterSummary => "trouble problems",
            Self::Installation => "version",
            Self::Databases => "volumes database",
            Self::Placement => "where workloads run",
            Self::Limits => "usage allowances",
            Self::Queue => "waiting requests simulators",
            Self::Organisations => "members owners",
            Self::Invitations => "invite",
            Self::Settings => "cluster controls",
            Self::Account => "profile",
            Self::Connection => "connections clusters",
            Self::Appearance => "themes contrast text size",
            _ => "",
        }
    }

    /// The project a detail screen belongs to.
    pub fn project_scope(self) -> Option<(Id, Id)> {
        match self {
            Self::ProjectCanvas(organisation, project)
            | Self::Project(organisation, project)
            | Self::ProjectCharts(organisation, project)
            | Self::ProjectLogs(organisation, project)
            | Self::NewService(organisation, project)
            | Self::Service(organisation, project, _)
            | Self::Vm(organisation, project, _)
            | Self::Ephemeral(organisation, project, _)
            | Self::RouteDetail(organisation, project, _)
            | Self::Database(organisation, project, _) => Some((organisation, project)),
            _ => None,
        }
    }

    /// The screen that this one is reached from, or itself when a bar leads to it.
    pub fn parent(self) -> Route {
        match self {
            Route::Organisation(_) => Route::Organisations,
            Route::Node(_) => Route::Nodes,
            Route::Home
            | Route::ProjectCanvas(..)
            | Route::Project(..)
            | Route::ProjectCharts(..)
            | Route::ProjectLogs(..) => Route::Projects,
            Route::Service(..) | Route::NewService(..) => Route::Services,
            Route::Vm(..) => Route::VirtualMachines,
            Route::Ephemeral(..) => Route::Queue,
            Route::RouteDetail(..) => Route::Routes,
            Route::Database(..) => Route::Databases,
            route => route,
        }
    }

    /// Where this screen is in the address of a page, after the `#`.
    pub fn address(self) -> String {
        let list = |route: Route| route.title().to_lowercase().replace(' ', "-");
        let place = list(self.parent());
        match self {
            Route::ProjectCanvas(organisation, project) => {
                format!("{place}/{organisation}/{project}")
            }
            Route::Project(organisation, project) => {
                format!("{place}/{organisation}/{project}/settings")
            }
            Route::ProjectCharts(organisation, project) => {
                format!("{place}/{organisation}/{project}/charts")
            }
            Route::ProjectLogs(organisation, project) => {
                format!("{place}/{organisation}/{project}/logs")
            }
            Route::NewService(organisation, project) => {
                format!("{place}/{organisation}/{project}/new")
            }
            Route::Service(organisation, project, id)
            | Route::Vm(organisation, project, id)
            | Route::Ephemeral(organisation, project, id)
            | Route::RouteDetail(organisation, project, id)
            | Route::Database(organisation, project, id) => {
                format!("{place}/{organisation}/{project}/{id}")
            }
            Route::Organisation(id) | Route::Node(id) => format!("{place}/{id}"),
            _ => place,
        }
    }

    /// The screen at `address`, if this version has it.
    pub fn at(address: &str) -> Option<Route> {
        let mut parts = address.split('/');
        let place = parts.next()?;
        let list = Route::all().find(|route| route.address() == place)?;
        let rest: Vec<_> = parts.collect();
        let id = |text: &str| text.parse::<Id>().ok();
        Some(match (list, rest.as_slice()) {
            (list, []) => list,
            (Route::Organisations, [one]) => Route::Organisation(id(one)?),
            (Route::Nodes, [one]) => Route::Node(id(one)?),
            (Route::Projects, [organisation, project]) => {
                Route::ProjectCanvas(id(organisation)?, id(project)?)
            }
            (list, [organisation, project, last]) => {
                let (organisation, project) = (id(organisation)?, id(project)?);
                match (list, *last) {
                    (Route::Projects, "settings") => Route::Project(organisation, project),
                    (Route::Projects, "charts") => Route::ProjectCharts(organisation, project),
                    (Route::Projects, "logs") => Route::ProjectLogs(organisation, project),
                    (Route::Services, "new") => Route::NewService(organisation, project),
                    (Route::Services, one) => Route::Service(organisation, project, id(one)?),
                    (Route::VirtualMachines, one) => Route::Vm(organisation, project, id(one)?),
                    (Route::Queue, one) => Route::Ephemeral(organisation, project, id(one)?),
                    (Route::Routes, one) => Route::RouteDetail(organisation, project, id(one)?),
                    (Route::Databases, one) => Route::Database(organisation, project, id(one)?),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    pub fn canonical(self) -> Route {
        if self == Route::Home {
            Route::Projects
        } else {
            self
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
        use Audience::{Builders, Members, Operators};
        let member = me(false, Some("member"));
        assert_eq!(Route::home(&member, Builders), Route::Projects);
        assert_eq!(Route::home(&member, Members), Route::Dashboard);
        assert_eq!(
            Route::home(&me(true, Some("member")), Operators),
            Route::Projects
        );
        assert_eq!(Route::home(&me(true, None), Operators), Route::Projects);
        assert_eq!(Route::home(&me(false, None), Members), Route::Account);
    }

    #[test]
    fn a_person_starts_where_they_left_off_if_they_may() {
        let (lab, other) = (LAB.parse().unwrap(), THING.parse().unwrap());
        let project = PROJECT.parse().unwrap();
        let builder = &(me(false, Some("member")), Audience::Builders);
        let member = &(me(false, Some("member")), Audience::Members);
        let operator = &(me(true, None), Audience::Operators);
        for ((me, audience), left, start) in [
            (builder, None, Route::Projects),
            (builder, Some(Route::Projects), Route::Projects),
            (builder, Some(Route::Services), Route::Services),
            (builder, Some(Route::Databases), Route::Databases),
            (
                builder,
                Some(Route::ProjectCanvas(lab, project)),
                Route::ProjectCanvas(lab, project),
            ),
            // They left that organisation, or someone else signed in.
            (
                builder,
                Some(Route::ProjectCanvas(other, project)),
                Route::Projects,
            ),
            // They are no longer an operator.
            (builder, Some(Route::Nodes), Route::Projects),
            (operator, Some(Route::Placement), Route::Placement),
            // They belong to no organisation any more.
            (operator, Some(Route::Services), Route::Projects),
            (operator, Some(Route::Databases), Route::Projects),
            // They no longer build anything, or never did.
            (member, None, Route::Dashboard),
            (member, Some(Route::Dashboard), Route::Dashboard),
            (member, Some(Route::Home), Route::Dashboard),
            (member, Some(Route::Services), Route::Dashboard),
            (
                member,
                Some(Route::ProjectCanvas(lab, project)),
                Route::ProjectCanvas(lab, project),
            ),
        ] {
            assert_eq!(Route::start(me, *audience, left), start, "{left:?}");
        }
    }

    #[test]
    fn every_screen_is_found_at_its_address() {
        let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
        let screens = Route::all().chain(details()).chain([
            new_service(),
            Route::Organisation(lab),
            Route::Node(lab),
            Route::ProjectCanvas(lab, project),
            Route::Project(lab, project),
            Route::ProjectCharts(lab, project),
            Route::ProjectLogs(lab, project),
            Route::Database(lab, project, THING.parse().unwrap()),
        ]);
        let mut found = std::collections::BTreeSet::new();
        for route in screens {
            let address = route.address();
            assert_eq!(Route::at(&address), Some(route), "{address}");
            assert!(found.insert(address));
        }
        for nowhere in [
            "",
            "somewhere",
            "projects/",
            "projects/x/y",
            "nodes/x",
            &format!("projects/{LAB}/{PROJECT}/secrets"),
            &format!("services/{LAB}/{PROJECT}/{THING}/more"),
        ] {
            assert_eq!(Route::at(nowhere), None, "{nowhere}");
        }
    }

    #[test]
    fn the_last_place_is_found_again() {
        let ids = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
        for route in Route::all() {
            let account = matches!(
                route,
                Route::Account
                    | Route::Connection
                    | Route::Appearance
                    | Route::Organisations
                    | Route::Invitations
            );
            let kept = route.keep().and_then(|name| Route::kept(name, None));
            assert_eq!(kept, (!account).then_some(route), "{route:?}");
        }
        let project = Route::ProjectCanvas(ids.0, ids.1);
        let name = project.keep().unwrap();
        assert_eq!(Route::kept(name, Some(ids)), Some(project));
        assert_eq!(Route::kept(name, None), None);
        // One thing of a project is kept as the list that it is in.
        for detail in details() {
            assert_eq!(detail.keep(), detail.parent().keep());
        }
        assert_eq!(Route::kept("Somewhere", Some(ids)), None);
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
            [
                Route::Nodes,
                Route::ClusterSummary,
                Route::Installation,
                Route::Placement,
                Route::Settings
            ]
        );
    }

    #[test]
    fn a_member_gets_no_technical_screen() {
        let open: Vec<_> = Route::all()
            .filter(|route| Audience::Members.may_visit(*route))
            .collect();
        assert_eq!(
            open,
            [
                Route::Dashboard,
                Route::Invitations,
                Route::Account,
                Route::Connection,
                Route::Appearance
            ]
        );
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
                Route::Dashboard,
                Route::Databases,
                Route::Limits,
                Route::Organisations,
                Route::Account
            ]
        );
        assert_eq!(
            entrances(Audience::Members),
            [Route::Dashboard, Route::Invitations, Route::Account]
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
            assert_eq!(
                detail.area().title,
                if parent == Route::Queue {
                    "Use"
                } else {
                    "Projects"
                }
            );
            assert!(!Route::all().any(|route| route == detail));
        }
    }
}
