use super::{
    render::{self, Cell, Listing, Tone},
    resources::Page,
    Api, Failure,
};
use canaveral_sdk::{
    types::{DatabaseBinding, DatabaseEngine, DatabaseRunning, DatabaseServer, DatabaseSpec},
    Call, CanaveralClient,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, ValueEnum)]
pub(super) enum Engine {
    Postgresql,
    Sqlite,
}

/// What the server of a PostgreSQL database may use.
#[derive(Args)]
pub(super) struct Server {
    /// Disk space for the data, in whole MiB.
    #[arg(long, value_name = "MIB", default_value_t = 10_240, value_parser = clap::value_parser!(u32).range(512..=1_048_576))]
    disk_mib: u32,
    #[arg(long, value_name = "MIB", default_value_t = 512, value_parser = clap::value_parser!(u32).range(256..))]
    memory_mib: u32,
    /// Thousandths of a CPU.
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(100..))]
    cpu_millicores: u32,
    /// The node that must hold the data. Canaveral chooses one without it.
    #[arg(long)]
    node: Option<Uuid>,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Create a database. A PostgreSQL database starts right away.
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
    Connect {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        service: Uuid,
    },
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
    /// Delete a database and all its data, for good.
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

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

/// How full the disk of a database is, or nothing before it is measured.
fn disk(database: &Value) -> Cell {
    let disk = &database["status"]["disk"];
    if disk.is_null() {
        return Cell::of(disk);
    }
    let [used, free] = ["usedBytes", "availableBytes"].map(|part| render::bytes(&disk[part]));
    let words = format!("{used} used, {free} free");
    if disk["nearlyFull"] == true {
        Cell::toned(format!("{words}, nearly full"), Tone::Bad)
    } else {
        Cell::new(words)
    }
}

static DATABASES: Listing = Listing {
    columns: &[
        ("NAME", |database| Cell::of(&database["spec"]["name"])),
        ("ENGINE", |database| Cell::of(&database["spec"]["engine"])),
        ("STATUS", |database| {
            let phase = &database["status"]["phase"];
            let tone = match phase.as_str() {
                Some("running") => Tone::Good,
                Some("starting" | "stopping" | "deleting") => Tone::Waiting,
                Some("not_ready") => Tone::Bad,
                _ => Tone::Plain,
            };
            Cell::toned(render::words(phase), tone)
        }),
        ("DISK", disk),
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
        let call = match self {
            Self::Create {
                id,
                name,
                engine,
                server,
            } => {
                let mib = |count: u32| u64::from(count) << 20;
                let (engine, server) = match engine {
                    Engine::Postgresql => (
                        DatabaseEngine::Postgresql,
                        Some(DatabaseServer {
                            size_bytes: mib(server.disk_mib),
                            memory_bytes: mib(server.memory_mib),
                            cpu_millicores: server.cpu_millicores.into(),
                            node_id: server.node,
                        }),
                    ),
                    Engine::Sqlite => (DatabaseEngine::Sqlite, None),
                };
                let spec = DatabaseSpec {
                    name,
                    engine,
                    server,
                };
                client.create_database(org, project, id, spec).untyped()
            }
            Self::List(page) => client.list_databases(org, project, page.into()).untyped(),
            Self::Show { id } => client.get_database(org, project, id).untyped(),
            Self::Connect {
                id,
                version,
                service,
            } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding {
                        service_id: Some(service),
                    },
                )
                .untyped(),
            Self::Disconnect { id, version } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding { service_id: None },
                )
                .untyped(),
            Self::Start { id, version } => running(client, (org, project, id), version, true),
            Self::Stop { id, version } => running(client, (org, project, id), version, false),
            Self::Delete { id, version } => client.delete_database(org, project, id, version),
        };
        api.send(call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_list_says_how_full_a_disk_is() {
        let disk_of = |used: u64, free: u64, nearly_full| {
            disk(&json!({ "status": { "disk": {
                "usedBytes": used << 30, "availableBytes": free << 30, "nearlyFull": nearly_full,
            } } }))
        };
        assert_eq!(disk_of(2, 8, false), Cell::new("2 GiB used, 8 GiB free"));
        assert_eq!(
            disk_of(19, 1, true),
            Cell::toned("19 GiB used, 1 GiB free, nearly full", Tone::Bad)
        );
        assert_eq!(disk(&json!({ "status": {} })), Cell::new("-"));
    }
}
