use super::{
    plugins,
    render::{self, Cell, Listing, Tone},
    resources::Page,
    Api, Failure,
};
use crate::local;
use canaveral_sdk::{
    types::{DatabaseBinding, DatabaseRunning, DatabaseServer, DatabaseSpec, Plugin},
    Call, CanaveralClient,
};
use clap::{Args, Subcommand};
use serde_json::Value;
use uuid::Uuid;

/// What the server of a database may use. Whatever is left out is the usual
/// amount of its engine.
#[derive(Args)]
pub(super) struct Server {
    /// Disk space for the data, in whole MiB.
    #[arg(long, value_name = "MIB", value_parser = clap::value_parser!(u32).range(512..=1_048_576))]
    disk_mib: Option<u32>,
    /// Memory, in whole MiB.
    #[arg(long, value_name = "MIB", value_parser = clap::value_parser!(u32).range(256..))]
    memory_mib: Option<u32>,
    /// Thousandths of a CPU.
    #[arg(long, value_parser = clap::value_parser!(u32).range(100..))]
    cpu_millicores: Option<u32>,
    /// The node that must hold the data. Canaveral chooses one without it.
    #[arg(long)]
    node: Option<Uuid>,
}

impl Server {
    fn chosen(&self) -> bool {
        self.disk_mib.is_some()
            || self.memory_mib.is_some()
            || self.cpu_millicores.is_some()
            || self.node.is_some()
    }

    /// The server that was chosen in full, which needs no engine to complete it.
    fn whole(&self) -> Option<DatabaseServer> {
        Some(DatabaseServer {
            size_bytes: u64::from(self.disk_mib?) << 20,
            memory_bytes: u64::from(self.memory_mib?) << 20,
            cpu_millicores: self.cpu_millicores?.into(),
            node_id: self.node,
        })
    }

    /// The amounts to send for a database of `engine`.
    fn of(&self, engine: Option<&Plugin>) -> Result<DatabaseServer, Failure> {
        let engine =
            engine.ok_or_else(|| local("no such engine; `canaveral plugins` lists them"))?;
        let usual = engine
            .capacity
            .as_ref()
            .map(|capacity| &capacity.usual)
            .ok_or_else(|| {
                local("this engine has no server, so leave out the disk, memory, CPU and node")
            })?;
        let mib = |chosen: Option<u32>, usual| chosen.map_or(usual, |count| u64::from(count) << 20);
        Ok(DatabaseServer {
            size_bytes: mib(self.disk_mib, usual.size_bytes),
            memory_bytes: mib(self.memory_mib, usual.memory_bytes),
            cpu_millicores: self.cpu_millicores.map_or(usual.cpu_millicores, u64::from),
            node_id: self.node,
        })
    }
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Create a database. One with a server starts right away.
    Create {
        id: Uuid,
        #[arg(long)]
        name: String,
        /// What it runs on; `canaveral plugins` lists them.
        #[arg(long)]
        engine: String,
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
                let server = if let Some(whole) = server.whole() {
                    Some(whole)
                } else if server.chosen() {
                    let engine = match plugins::find(api, "database", &engine).await {
                        Err(Failure::Api(refusal)) if refusal.status == 404 => {
                            return Err(local(
                                "this installation is older and does not say what is usual, so give --disk-mib, --memory-mib and --cpu-millicores",
                            ))
                        }
                        found => found?,
                    };
                    Some(server.of(engine.as_ref())?)
                } else {
                    None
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

    #[test]
    fn what_is_left_out_is_the_usual_amount_of_the_engine() {
        let engine = |capacity: Value| -> Plugin {
            let mut plugin = json!({
                "name": "test_engine", "title": "Test", "summary": "A test.",
                "group": "database", "longestName": 60, "endpoints": [], "actions": [],
                "cannot": [],
            });
            if !capacity.is_null() {
                plugin["capacity"] = capacity;
            }
            serde_json::from_value(plugin).unwrap()
        };
        let room = json!({ "cpuMillicores": 700, "memoryBytes": 5, "sizeBytes": 6 });
        let served = engine(json!({ "least": room, "usual": room }));
        let mut chosen = Server {
            disk_mib: Some(2048),
            memory_mib: None,
            cpu_millicores: None,
            node: None,
        };
        let server = chosen.of(Some(&served)).unwrap();
        assert_eq!(
            (
                server.size_bytes,
                server.memory_bytes,
                server.cpu_millicores
            ),
            (2 << 30, 5, 700)
        );
        assert!(chosen.of(Some(&engine(Value::Null))).is_err());
        assert!(chosen.of(None).is_err());
        assert!(chosen.chosen() && chosen.whole().is_none());
        chosen.memory_mib = Some(256);
        chosen.cpu_millicores = Some(100);
        let whole = chosen.whole().unwrap();
        assert_eq!((whole.memory_bytes, whole.cpu_millicores), (256 << 20, 100));
        chosen.memory_mib = None;
        chosen.cpu_millicores = None;
        chosen.disk_mib = None;
        assert!(!chosen.chosen());
    }
}
