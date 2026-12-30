use super::{Api, Failure};
use crate::cli::render::{Cell, Listing};
use canaveral_sdk::types::{
    AppFavourite, AppIcon, AppTarget, AppTargetAddress, AppTargetPort, AppTile,
};
use clap::{builder::PossibleValuesParser, Args, Subcommand};
use serde_json::Value;
use uuid::Uuid;

static APPS: Listing = Listing {
    columns: &[
        ("NAME", |app| Cell::of(&app["name"])),
        ("STATE", |app| Cell::of(&app["state"])),
        ("PORT", |app| Cell::of(&app["port"])),
        ("ADDRESS", |app| Cell::of(&app["url"])),
        ("ID", |app| Cell::of(&app["id"])),
    ],
    empty: "No apps are shown in this project.",
};

/// The icons that a tile can have.
const ICONS: [&str; 16] = [
    "app",
    "book",
    "calendar",
    "camera",
    "chart",
    "chat",
    "checklist",
    "code",
    "document",
    "folder",
    "game",
    "home",
    "mail",
    "music",
    "shop",
    "video",
];

/// What members see of the service, and what opens.
#[derive(Args)]
pub(super) struct Tile {
    /// The service to show. Showing it again replaces its tile.
    service: Uuid,
    #[arg(long)]
    name: String,
    /// One sentence that says what the app is for.
    #[arg(long)]
    description: String,
    #[arg(long, default_value = "app", value_parser = PossibleValuesParser::new(ICONS))]
    icon: String,
    /// Open this port of the service, by name.
    #[arg(long, required_unless_present = "route", conflicts_with = "route")]
    port: Option<String>,
    /// Open the public address of this route. It stays open to anyone who
    /// knows the address.
    #[arg(long)]
    route: Option<Uuid>,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// List the apps that members see and how they are doing.
    List,
    /// Show a service to the project's members.
    Show(Tile),
    /// Stop showing a service. The service keeps running.
    Hide { service: Uuid },
    /// Put an app first on your own dashboard, or take it off with --remove.
    Favourite {
        service: Uuid,
        #[arg(long)]
        remove: bool,
    },
    /// Tell the project's admins that an app does not work.
    Report { service: Uuid },
    /// Clear the report about an app.
    ClearReport { service: Uuid },
}

impl Command {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List).then_some(&APPS)
    }

    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::List => client.list_shown_apps(org, project).untyped(),
            Self::Show(tile) => {
                let opens = match (tile.port, tile.route) {
                    (Some(port), None) => AppTarget::Port(AppTargetPort {
                        kind: "port".into(),
                        port,
                    }),
                    (None, Some(route_id)) => AppTarget::Address(AppTargetAddress {
                        kind: "address".into(),
                        route_id,
                    }),
                    _ => unreachable!("clap requires exactly one target"),
                };
                let body = AppTile {
                    name: tile.name,
                    icon: AppIcon::from(tile.icon.as_str()),
                    description: tile.description,
                    opens,
                };
                client.show_app(org, project, tile.service, body).untyped()
            }
            Self::Hide { service } => client.hide_app(org, project, service).untyped(),
            Self::Favourite { service, remove } => {
                let body = AppFavourite { favourite: !remove };
                client
                    .set_app_favourite(org, project, service, body)
                    .untyped()
            }
            Self::Report { service } => client.report_app(org, project, service).untyped(),
            Self::ClearReport { service } => {
                client.clear_app_report(org, project, service).untyped()
            }
        };
        api.send(call).await
    }
}
