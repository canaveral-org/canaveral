use super::{
    render::{self, Cell, Listing, Tone},
    resources::Page,
    Api, Failure,
};
use canaveral_sdk::{
    types::{
        DatabaseBinding, DatabaseEngine, DatabaseFile, DatabaseRunning, DatabaseServer,
        DatabaseSpec,
    },
    Call, CanaveralClient, ErrorCode,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, ValueEnum)]
pub(super) enum Engine {
    Postgresql,
    Sqlite,
}

/// What a database may use. All but the disk space is for PostgreSQL.
#[derive(Args)]
pub(super) struct Server {
    /// Disk space for the data, in whole MiB. Without it, PostgreSQL gets
    /// 10240 and SQLite 1024.
    #[arg(long, value_name = "MIB", value_parser = clap::value_parser!(u32).range(64..=1_048_576))]
    disk_mib: Option<u32>,
    /// Memory of a PostgreSQL server, in whole MiB.
    #[arg(long, value_name = "MIB", default_value_t = 512, value_parser = clap::value_parser!(u32).range(256..))]
    memory_mib: u32,
    /// Thousandths of a CPU for a PostgreSQL server.
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(100..))]
    cpu_millicores: u32,
    /// The node that must hold the data of a PostgreSQL database. Canaveral
    /// chooses one without it.
    #[arg(long)]
    node: Option<Uuid>,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Create a database. A PostgreSQL database starts right away. A SQLite
    /// database gets its folder when a service connects.
    Create {
        id: Uuid,
        #[arg(long)]
        name: String,
        #[arg(long)]
        engine: Engine,
        #[command(flatten)]
        server: Server,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    /// Connect a service. With SQLite the service gets a folder for the file,
    /// starts again with it, and can run only one copy.
    Connect {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        service: Uuid,
        /// The folder of a SQLite database, a top-level directory such as
        /// /data, which is the default.
        #[arg(long)]
        path: Option<String>,
        /// The container that gets the folder. The first one without it.
        #[arg(long)]
        container: Option<String>,
    },
    /// Disconnect the service. A SQLite database keeps its data.
    Disconnect {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Start a stopped database on the data it had.
    Start {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Stop a database. Its data stays, its memory and CPU are given back.
    Stop {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Delete a database and all its data, for good. Refused while a service
    /// is connected.
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

const CONNECT_REFUSED: &[(ErrorCode, &str)] = &[
    (
        ErrorCode::VolumeWriterBusy,
        "only one copy of a service can have a SQLite database. Set the service's replicas to 1 first",
    ),
    (
        ErrorCode::AlreadyExists,
        "the service already has something in that folder. Choose another one with --path",
    ),
    (
        ErrorCode::NoEligibleNode,
        "no node can run the service and hold its data. A connected database stays on its node",
    ),
];

const DELETE_REFUSED: &[(ErrorCode, &str)] = &[
    (
        ErrorCode::ParentNotEmpty,
        "a service still uses this database. Disconnect it first",
    ),
    (
        ErrorCode::VolumeWriterBusy,
        "the service that was disconnected still has the data. Try again when it has let go",
    ),
];

/// Asks for a database that runs, or for one that is stopped.
fn running(
    client: &CanaveralClient,
    (org, project, id): (Uuid, Uuid, Uuid),
    version: u64,
    running: bool,
) -> Call {
    client
        .set_database_running(org, project, id, version, DatabaseRunning { running })
        .untyped()
}

static DATABASES: Listing = Listing {
    columns: &[
        ("NAME", |database| Cell::of(&database["spec"]["name"])),
        ("ENGINE", |database| Cell::of(&database["spec"]["engine"])),
        ("SIZE", |database| {
            let spec = &database["spec"];
            let part = if spec["file"].is_null() {
                &spec["server"]
            } else {
                &spec["file"]
            };
            Cell::new(render::bytes(&part["sizeBytes"]))
        }),
        ("STATUS", |database| {
            let phase = &database["status"]["phase"];
            let tone = match phase.as_str() {
                Some("running" | "ready") => Tone::Good,
                Some("starting" | "stopping" | "deleting") => Tone::Waiting,
                Some("not_ready") => Tone::Bad,
                _ => Tone::Plain,
            };
            Cell::toned(render::words(phase), tone)
        }),
        ("CONNECTED SERVICE ID", |database| {
            Cell::of(&database["serviceId"])
        }),
        ("ID", |database| Cell::of(&database["id"])),
    ],
    empty: "No databases in this project.",
};

impl Command {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List(_)).then_some(&DATABASES)
    }

    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let refused = match &self {
            Self::Connect { .. } => CONNECT_REFUSED,
            Self::Delete { .. } => DELETE_REFUSED,
            _ => &[],
        };
        let call = match self {
            Self::Create {
                id,
                name,
                engine,
                server,
            } => {
                let mib = |count: u32| u64::from(count) << 20;
                let spec = match engine {
                    Engine::Postgresql => DatabaseSpec {
                        name,
                        engine: DatabaseEngine::Postgresql,
                        server: Some(DatabaseServer {
                            size_bytes: mib(server.disk_mib.unwrap_or(10_240)),
                            memory_bytes: mib(server.memory_mib),
                            cpu_millicores: server.cpu_millicores.into(),
                            node_id: server.node,
                        }),
                        file: None,
                    },
                    Engine::Sqlite => DatabaseSpec {
                        name,
                        engine: DatabaseEngine::Sqlite,
                        server: None,
                        file: Some(DatabaseFile {
                            size_bytes: mib(server.disk_mib.unwrap_or(1_024)),
                        }),
                    },
                };
                client.create_database(org, project, id, spec).untyped()
            }
            Self::List(page) => client.list_databases(org, project, page.into()).untyped(),
            Self::Show { id } => client.get_database(org, project, id).untyped(),
            Self::Connect {
                id,
                version,
                service,
                path,
                container,
            } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding {
                        service_id: Some(service),
                        path,
                        container,
                    },
                )
                .untyped(),
            Self::Disconnect { id, version } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding {
                        service_id: None,
                        path: None,
                        container: None,
                    },
                )
                .untyped(),
            Self::Start { id, version } => running(client, (org, project, id), version, true),
            Self::Stop { id, version } => running(client, (org, project, id), version, false),
            Self::Delete { id, version } => client.delete_database(org, project, id, version),
        };
        api.send(call)
            .await
            .map_err(|failure| failure.explained(refused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::{Format, Style, View};
    use serde_json::json;

    #[test]
    fn the_list_shows_the_size_and_the_service_of_every_database() {
        const SERVICE: &str = "00000000-0000-0000-0000-000000000001";
        let page = json!({"items": [
            {"id": "a", "serviceId": SERVICE, "status": {"phase": "ready", "path": "/files"},
             "spec": {"name": "notes", "engine": "sqlite", "file": {"sizeBytes": 64 << 20}}},
            {"id": "b", "serviceId": null, "status": {"phase": "running"},
             "spec": {"name": "orders", "engine": "postgresql",
                      "server": {"sizeBytes": 10_u64 << 30}}},
            {"id": "c", "serviceId": null, "status": {"phase": "declared"},
             "spec": {"name": "old", "engine": "sqlite"}},
        ]});
        let shown = View::Listing(&DATABASES).render(&page, Format::Person(Style::default()));
        let row = |name: &str| {
            let line = shown.lines().find(|line| line.starts_with(name)).unwrap();
            line.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(
            row("notes"),
            format!("notes sqlite 64 MiB ready {SERVICE} a")
        );
        assert_eq!(row("orders"), "orders postgresql 10 GiB running - b");
        assert_eq!(row("old"), "old sqlite - declared - c");
    }
}
