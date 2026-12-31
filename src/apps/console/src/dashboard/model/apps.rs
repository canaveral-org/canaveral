//! The apps that projects show to their members, and what the dashboard makes
//! of them.

use canaveral_sdk::types::{
    AppIcon, AppState, AppTarget, AppTargetAddress, AppTargetPort, Id, Me, OrganisationRole,
    PermanentRouteConfigAudience, PermanentRouteConfigBackend, PermanentRouteConfigListener,
    RouteResource, ServiceResource, ShownApp, ShownApps,
};

use super::{look::Tone, route::Audience};

/// The apps that one project shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectApps {
    pub organisation: Id,
    pub project: Id,
    /// The name of the project.
    pub name: String,
    pub apps: ShownApps,
}

/// The screens for `me`, when the account alone says that they run something:
/// the installation or an organisation. For anyone else their projects tell.
pub fn runs(me: &Me) -> Option<Audience> {
    let mut memberships = me.memberships.iter();
    if me.account.operator {
        Some(Audience::Operators)
    } else if memberships.any(|membership| membership.role == OrganisationRole::Owner) {
        Some(Audience::Builders)
    } else {
        None
    }
}

/// The screens for someone with a role in `projects`: an admin of one of them
/// builds.
pub fn audience(projects: &[ProjectApps]) -> Audience {
    if projects.iter().any(|project| project.apps.manages) {
        Audience::Builders
    } else {
        Audience::Members
    }
}

/// One tile, with the project it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile<'a> {
    pub project: &'a ProjectApps,
    pub app: &'a ShownApp,
}

/// The tiles that someone chose as favourites, of every project.
pub fn favourites(projects: &[ProjectApps]) -> Vec<Tile<'_>> {
    projects
        .iter()
        .flat_map(|project| tiles(project, true))
        .collect()
}

/// The tiles of a project that are favourites, or those that are not.
pub fn tiles(project: &ProjectApps, favourite: bool) -> Vec<Tile<'_>> {
    project
        .apps
        .items
        .iter()
        .filter(|app| app.favourite == favourite)
        .map(|app| Tile { project, app })
        .collect()
}

/// The mark beside how an app does.
pub fn tone(app: &ShownApp) -> Tone {
    match app.state {
        AppState::Works => Tone::Active,
        AppState::Starting | AppState::Updating => Tone::Busy,
        AppState::Broken => Tone::Danger,
        AppState::Unknown(_) => Tone::Idle,
    }
}

/// What choosing an app does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening<'a> {
    /// It opens this address.
    Address(&'a str),
    /// It opens a private service by its declared port.
    Private(&'a str),
    /// It works, and the Console cannot reach it: it has no public address.
    NoAddress,
    /// There is nothing to open until it works.
    Unavailable,
}

pub fn opening(app: &ShownApp) -> Opening<'_> {
    match (&app.state, app.url.as_deref()) {
        // The address comes from the installation. The system would open any
        // other scheme with whatever program claims it.
        (AppState::Works, Some(url))
            if url.starts_with("https://") || url.starts_with("http://") =>
        {
            Opening::Address(url)
        }
        (AppState::Works, None) => app
            .port
            .as_deref()
            .map_or(Opening::NoAddress, Opening::Private),
        (AppState::Works, Some(_)) => Opening::NoAddress,
        _ => Opening::Unavailable,
    }
}

/// Something that an app can open.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A port of the service, by name.
    Port(String),
    /// A public route of the project that leads to the service: its hostname,
    /// or the port it has on an address of the installation.
    Address { route: Id, address: String },
}

impl Target {
    pub fn opens(&self) -> AppTarget {
        match self {
            Self::Port(port) => AppTarget::Port(AppTargetPort {
                kind: "port".into(),
                port: port.clone(),
            }),
            Self::Address { route, .. } => AppTarget::Address(AppTargetAddress {
                kind: "address".into(),
                route_id: *route,
            }),
        }
    }
}

/// What `service` can open: the public addresses that lead to it, then its
/// ports.
pub fn targets(service: &ServiceResource, routes: &[RouteResource]) -> Vec<Target> {
    let addresses = routes.iter().filter_map(|route| {
        let config = &route.spec.workload.config;
        let address = match &config.listener {
            PermanentRouteConfigListener::Https(https) => https.hostname.clone(),
            PermanentRouteConfigListener::Tcp(tcp) => format!("port {}", tcp.port),
        };
        let leads_here = matches!(
            &config.backend,
            PermanentRouteConfigBackend::Service(backend) if backend.service_id == service.id
        );
        (leads_here && config.audience == PermanentRouteConfigAudience::Public).then_some(
            Target::Address {
                route: route.id,
                address,
            },
        )
    });
    let ports = service.spec.workload.config.containers.iter();
    let ports = ports.flat_map(|container| &container.ports);
    addresses
        .chain(ports.map(|port| Target::Port(port.name.clone())))
        .collect()
}

/// The icon that stands for an app when nobody chose another one.
pub const PLAIN_ICON: AppIcon = AppIcon::App;

/// Every icon that an app can have.
pub static ICONS: [AppIcon; 16] = [
    AppIcon::App,
    AppIcon::Book,
    AppIcon::Calendar,
    AppIcon::Camera,
    AppIcon::Chart,
    AppIcon::Chat,
    AppIcon::Checklist,
    AppIcon::Code,
    AppIcon::Document,
    AppIcon::Folder,
    AppIcon::Game,
    AppIcon::Home,
    AppIcon::Mail,
    AppIcon::Music,
    AppIcon::Shop,
    AppIcon::Video,
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const ID: &str = "9b000000-0000-4000-8000-000000000001";

    fn app(state: &str, url: Option<&str>, favourite: bool) -> Value {
        json!({
            "id": ID, "name": "Lunch list", "icon": "app", "description": "Who eats what.",
            "state": state, "since": null, "url": url, "favourite": favourite,
            "reportedAt": null,
        })
    }

    fn project(manages: bool, items: Vec<Value>) -> ProjectApps {
        ProjectApps {
            organisation: ID.parse().unwrap(),
            project: ID.parse().unwrap(),
            name: "Example Website".into(),
            apps: serde_json::from_value(json!({
                "items": items, "manages": manages, "admins": ["Ada Example"], "clock": 1_000,
            }))
            .unwrap(),
        }
    }

    fn me(operator: bool, role: &str) -> Me {
        serde_json::from_value(json!({
            "account": { "id": ID, "createdAt": 1, "version": 1, "displayName": "Ben Example",
                         "operator": operator },
            "memberships": [{ "id": ID, "createdAt": 1, "version": 1, "organisationId": ID,
                              "accountId": ID, "displayName": "Ben Example", "role": role }],
        }))
        .unwrap()
    }

    #[test]
    fn who_builds_gets_the_screens_for_it() {
        assert_eq!(runs(&me(true, "member")), Some(Audience::Operators));
        assert_eq!(runs(&me(false, "owner")), Some(Audience::Builders));
        assert_eq!(runs(&me(false, "member")), None);
        assert_eq!(audience(&[]), Audience::Members);
        let (member, admin) = (project(false, vec![]), project(true, vec![]));
        assert_eq!(audience(std::slice::from_ref(&member)), Audience::Members);
        assert_eq!(audience(&[member, admin]), Audience::Builders);
    }

    #[test]
    fn a_favourite_is_not_shown_twice() {
        let both = vec![app("works", None, true), app("works", None, false)];
        let projects = [project(false, both)];
        assert_eq!(favourites(&projects).len(), 1);
        assert_eq!(tiles(&projects[0], false).len(), 1);
    }

    #[test]
    fn only_a_web_address_of_a_working_app_opens() {
        for (state, url, expected) in [
            ("works", Some("https://lunch.example"), "opens"),
            ("works", Some("http://192.0.2.10:8000"), "opens"),
            ("works", Some("file:///etc/passwd"), "no address"),
            ("works", None, "no address"),
            ("broken", Some("https://lunch.example"), "unavailable"),
            ("starting", Some("https://lunch.example"), "unavailable"),
        ] {
            let app = serde_json::from_value(app(state, url, false)).unwrap();
            let found = match opening(&app) {
                Opening::Address(_) => "opens",
                Opening::Private(_) => "private",
                Opening::NoAddress => "no address",
                Opening::Unavailable => "unavailable",
            };
            assert_eq!(found, expected, "{state} {url:?}");
        }
        let mut private = app("works", None, false);
        private["opens"] = serde_json::json!({"kind": "port", "port": "http"});
        let read = |value| serde_json::from_value(value).unwrap();
        assert_eq!(opening(&read(private.clone())), Opening::NoAddress);
        private["port"] = serde_json::json!("web");
        assert_eq!(opening(&read(private)), Opening::Private("web"));
    }
}
