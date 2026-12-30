//! PostgreSQL: one server from the official image, pinned by digest, on one
//! volume.

use canaveral_plugin::{
    Action, Blob, Capacity, Data, Endpoint, Image, Plugin, Ready, Room, Server, Stop,
};

mod ready;

/// Runs with the memory and volume size in bytes as `$1` and `$2`.
///
/// The data directory appears under its final name only when `initdb`
/// finished, so an interrupted first start begins again instead of leaving
/// half a database. The process numbers together stay under the 64 processes a
/// host gives a container. Until the database has a password, the network rules let
/// nobody in: only a health check, which needs no login, gets an answer.
const SCRIPT: &str = r#"set -eu
umask 077
export PATH=/usr/lib/postgresql/18/bin:/usr/bin:/bin
data=/data/18
if [ ! -s "$data/PG_VERSION" ]; then
  trap 'exit 130' INT
  rm -rf /data/initializing
  initdb --pgdata=/data/initializing --username=canaveral --auth-local=trust \
    --auth-host=scram-sha-256 --encoding=UTF8 --locale-provider=builtin \
    --locale=C.UTF-8 --no-instructions
  mv /data/initializing "$data"
fi
printf '%s\n' 'local all all trust' 'host all canaveral all reject' \
  'host all all all scram-sha-256' > /tmp/pg_hba.conf
wal=$(($2 / 8388608))
if [ "$wal" -gt 1024 ]; then wal=1024; fi
if [ "$wal" -lt 64 ]; then wal=64; fi
exec postgres -D "$data" -c listen_addresses='*' -c port=5432 \
  -c unix_socket_directories=/tmp -c hba_file=/tmp/pg_hba.conf \
  -c dynamic_shared_memory_type=mmap -c max_connections=32 \
  -c max_worker_processes=4 -c max_parallel_workers=2 \
  -c shared_buffers="$(($1 / 4194304))MB" -c min_wal_size=32MB \
  -c max_wal_size="${wal}MB" -c logging_collector=off -c log_destination=stderr
"#;

pub static PLUGIN: Plugin = Plugin {
    name: "postgresql",
    title: "PostgreSQL",
    summary: "A database server that several applications can share.",
    group: "database",
    capacity: Some(Capacity {
        least: Room {
            cpu_millicores: 100,
            memory_bytes: 256 << 20,
            disk_bytes: 512 << 20,
        },
        usual: Room {
            cpu_millicores: 500,
            memory_bytes: 512 << 20,
            disk_bytes: 10 << 30,
        },
    }),
    endpoints: &[Endpoint {
        name: "postgresql",
        speaks: "postgresql",
        port: 5432,
    }],
    data: Data::OneWriter { folder: "/data" },
    needs: &[],
    actions: &[Action::Stop],
    cannot: &[(
        Action::Pause,
        "Its memory is not kept. Stop it instead, its data stays.",
    )],
    server: Some(&Server {
        version: "18.7",
        image: Image {
            registry: "docker.io",
            endpoint: "registry-1.docker.io",
            repository: "library/postgres",
            tag: "18.7-trixie",
            index: Blob {
                digest: "sha256:6ffe8a1f493d046f17c6ba72238347d9b9c63bf90d1dd385ecee394942eaf8bc",
                size: 10_229,
            },
            amd64: Blob {
                digest: "sha256:07315615d76e42127d2030b527f049d8a0af49e64f2b6fe6fcde26f9ce4bf786",
                size: 3_251,
            },
            arm64: Blob {
                digest: "sha256:3f8da32bcff266c1338a4b719adafc9d7935e589a8ceb689c68ff3fa550ddc7e",
                size: 3_253,
            },
        },
        command: &["/bin/bash", "-c", SCRIPT, "postgresql"],
        // SIGINT is the fast shutdown: end the sessions, then write
        // everything. SIGTERM would wait for the sessions instead.
        stop: Stop {
            signal: 2,
            seconds: 60,
        },
        ready: Ready {
            question: ready::hello,
            answer: ready::state,
        },
        // Flushes on its volume, from a trace of the pinned image.
        system_calls: &["sync_file_range"],
    }),
};
