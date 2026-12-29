//! The PostgreSQL server Canaveral runs for a database: one container from
//! the official image, pinned by digest, on one volume.
//!
//! The API builds this recipe when somebody creates or starts a database and
//! commits it whole. Voters of different versions therefore store the same
//! service, whatever recipe their own binary has.

use super::*;

pub const POSTGRESQL_VERSION: &str = "18.7";

const INDEX: &str = "sha256:6ffe8a1f493d046f17c6ba72238347d9b9c63bf90d1dd385ecee394942eaf8bc";
const AMD64: &str = "sha256:07315615d76e42127d2030b527f049d8a0af49e64f2b6fe6fcde26f9ce4bf786";
const ARM64: &str = "sha256:3f8da32bcff266c1338a4b719adafc9d7935e589a8ceb689c68ff3fa550ddc7e";

/// The login of the connected application, and its database on the server.
pub const DATABASE_USER: &str = "app";

/// Runs with the memory and volume size in bytes as `$1` and `$2`, and with
/// the verifier of the application's password as `$3` while one is connected.
///
/// The data directory appears under its final name only when `initdb`
/// finished, so an interrupted first start begins again instead of leaving
/// half a database. The process numbers together stay under the 64 processes a
/// host gives a container. Only the application's own user has a password, so
/// nobody else gets in over the network. A health check needs no login.
///
/// A changed login is set before the server listens, with a server process
/// that serves nobody else. `login` on the volume names the one that is in the
/// data, so other starts skip this.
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
if [ "$(cat /data/login 2>/dev/null || echo none)" != "${3:-none}" ]; then
  role="do 'begin if not exists (select from pg_roles where rolname = ''app'') then"
  role="$role create role app; end if; end'"
  {
    echo "$role"
    if [ -n "${3:-}" ]; then
      echo "alter role app login password '$3'"
      echo 'create database app owner app'
    else
      echo 'alter role app nologin password null'
    fi
  } | postgres --single -D "$data" -c dynamic_shared_memory_type=mmap \
    -c log_destination=stderr -c log_min_error_statement=panic postgres > /tmp/login.log 2>&1
  if grep -E '(ERROR|FATAL|PANIC):' /tmp/login.log | grep -v 'database "app" already exists' >&2; then
    echo 'could not set the login of the application' >&2
    exit 1
  fi
  rm /tmp/login.log
  printf '%s' "${3:-none}" > /data/login.new
  mv /data/login.new /data/login
fi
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

/// A complete server: everything an apply needs that is not in the database's
/// own settings.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseLaunch {
    pub engine_version: String,
    pub engine: ServiceEngine,
    pub image: ServiceImage,
    /// One manifest of that image per architecture, so a start needs no
    /// lookup first.
    pub images: Vec<RegistryImageDescriptor>,
    /// The process. Apply adds the memory and the volume size in bytes.
    pub command: Vec<String>,
    pub port: ServicePort,
    /// Where the volume appears in the container.
    pub data: String,
}

pub fn postgresql_launch() -> DatabaseLaunch {
    let manifest = |digest: &str, size, platform| RegistryImageDescriptor {
        name: RegistryRepository {
            registry: "registry-1.docker.io".into(),
            repository: "library/postgres".into(),
        },
        root: RegistryBlob {
            digest: INDEX.into(),
            size: 10_229,
            media_type: "application/vnd.oci.image.index.v1+json".into(),
        },
        manifest: RegistryBlob {
            digest: digest.into(),
            size,
            media_type: "application/vnd.oci.image.manifest.v1+json".into(),
        },
        platform,
    };
    DatabaseLaunch {
        engine_version: POSTGRESQL_VERSION.into(),
        engine: ServiceEngine::Postgresql,
        image: ServiceImage::Registry(RegistryImageRef {
            registry: "docker.io".into(),
            repository: "library/postgres".into(),
            digest: INDEX.into(),
            tag: Some("18.7-trixie".into()),
        }),
        images: vec![
            manifest(AMD64, 3_251, RegistryPlatform::Amd64),
            manifest(ARM64, 3_253, RegistryPlatform::Arm64),
        ],
        command: ["/bin/bash", "-c", SCRIPT, "postgresql"]
            .map(str::to_owned)
            .to_vec(),
        port: ServicePort {
            name: "postgresql".into(),
            port: 5432,
            clients: None,
        },
        data: "/data".into(),
    }
}

impl DatabaseLaunch {
    /// The manifest of the image for a host's architecture.
    pub fn image_for(&self, architecture: &str) -> Option<&RegistryImageDescriptor> {
        self.images
            .iter()
            .find(|pin| pin.valid(architecture) && self.image.is_pinned_by(pin))
    }

    /// The service that runs this server on a host of `architecture`.
    pub fn service(
        &self,
        architecture: &str,
        volume_id: Uuid,
        cpu_millicores: u64,
        memory_bytes: u64,
        size_bytes: u64,
    ) -> ServiceSpec {
        let mut command = self.command.clone();
        command.extend([memory_bytes.to_string(), size_bytes.to_string()]);
        ServiceSpec {
            architecture: architecture.into(),
            replicas: 1,
            engine: Some(self.engine),
            stopped: false,
            internet_access: false,
            containers: vec![ServiceContainer {
                name: "server".into(),
                image: self.image.clone(),
                resources: Resources {
                    cpu_millicores,
                    memory_bytes,
                    ..Resources::default()
                },
                ports: vec![self.port.clone()],
                health_check: Some(HealthCheck {
                    port: self.port.name.clone(),
                    interval_seconds: 5,
                    timeout_seconds: 3,
                    failure_threshold: 3,
                    success_threshold: 1,
                    path: None,
                }),
                model: None,
                restart_policy: RestartPolicy::Always,
                volumes: vec![ServiceVolumeRef {
                    id: volume_id,
                    destination: Some(self.data.clone()),
                }],
                secrets: Vec::new(),
                temporary_folders: None,
                command: Some(command),
                args: None,
                environment: None,
            }],
        }
    }
}
