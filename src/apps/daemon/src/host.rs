use crate::{ApiResult, ChangeSignal, auth, now};
use canaveral_domain::*;
use canaveral_store::{Identity, SqliteStore};
use std::{
    collections::BTreeSet, io::Read, path::Path, process::Command as Process, time::Duration,
};
use uuid::Uuid;

const HEARTBEAT: Duration = Duration::from_secs(15);

/// Only a local control-plane bootstrap can construct this identity.
#[derive(Clone, Copy)]
pub struct NodeIdentity(NodeActor);

impl NodeIdentity {
    /// The in-memory bootstrap uses an installation-local node ID.
    pub const TRANSIENT_NODE_ID: Uuid = Uuid::nil();

    /// The caller loads this identity from a validated, durable local
    /// replica marker and its enrolled signing identity.
    pub fn from_local_replica(actor: NodeActor) -> Self {
        Self(actor)
    }

    pub fn actor(self) -> NodeActor {
        self.0
    }
}

pub struct Bootstrap {
    pub node: NodeIdentity,
    /// Present only on the startup that committed the initialisation.
    pub setup_credential: Option<String>,
}

#[derive(Clone, Copy, Default)]
pub struct LossBootstrap {
    pub lab_timing: bool,
    pub failover: bool,
}

pub async fn initialise(
    store: &impl Store,
    state_directory: &Path,
    installation_name: &str,
    node_name: &str,
    host_enabled: bool,
) -> Result<Bootstrap, ErrorCode> {
    initialise_inner(
        store,
        state_directory,
        installation_name,
        node_name,
        host_enabled,
        Identity {
            installation_id: Uuid::new_v4(),
            node_id: NodeIdentity::TRANSIENT_NODE_ID,
        },
        LossBootstrap::default(),
        |_| Ok(()),
    )
    .await
    .map_err(|error| error.0)
}

/// Prepare delivery of the bootstrap token before committing its verifier.
pub async fn initialise_durable(
    store: &SqliteStore,
    state_directory: &Path,
    installation_name: &str,
    node_name: &str,
    host_enabled: bool,
    prepare_setup: impl FnOnce(&str) -> Result<(), ErrorCode>,
) -> Result<Bootstrap, ErrorCode> {
    initialise_durable_with_loss_policy(
        store,
        state_directory,
        installation_name,
        node_name,
        host_enabled,
        LossBootstrap::default(),
        prepare_setup,
    )
    .await
}

/// Atomically initialise the installation and its immutable loss timing mode.
#[doc(hidden)]
pub async fn initialise_durable_with_loss_policy(
    store: &SqliteStore,
    state_directory: &Path,
    installation_name: &str,
    node_name: &str,
    host_enabled: bool,
    loss: LossBootstrap,
    prepare_setup: impl FnOnce(&str) -> Result<(), ErrorCode>,
) -> Result<Bootstrap, ErrorCode> {
    if loss.lab_timing && !cfg!(any(feature = "lab-raft-faults", feature = "testing")) {
        return Err(ErrorCode::InvalidRequest);
    }
    initialise_inner(
        store,
        state_directory,
        installation_name,
        node_name,
        host_enabled,
        store.identity(),
        loss,
        prepare_setup,
    )
    .await
    .map_err(|error| error.0)
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
async fn initialise_inner(
    store: &impl Store,
    state_directory: &Path,
    installation_name: &str,
    node_name: &str,
    host_enabled: bool,
    identity: Identity,
    loss: LossBootstrap,
    prepare_setup: impl FnOnce(&str) -> Result<(), ErrorCode>,
) -> ApiResult<Bootstrap> {
    if let Some(node) = local_node(store, identity.node_id).await? {
        return Ok(Bootstrap {
            node,
            setup_credential: None,
        });
    }
    let token = auth::generate(CredentialKind::Setup)?;
    let at = now();
    let inventory = inventory(state_directory, host_enabled).await?;
    prepare_setup(&token)?;
    let result = propose_at(
        store,
        Actor::Internal,
        at,
        Mutation::Initialise {
            control_only: !host_enabled,
            lab_loss_timing: loss.lab_timing,
            protected_host_failover: loss.failover,
            installation_id: identity.installation_id,
            node_id: identity.node_id,
            installation_name: installation_name.to_owned(),
            node_name: node_name.to_owned(),
            inventory,
            operator_setup: SetupGrant {
                id: Uuid::new_v4(),
                verifier: auth::token_verifier(CredentialKind::Setup, &token, ErrorCode::Internal)?,
                expires_at: issuer_deadline(at, MAX_SETUP_LIFETIME).ok_or(ErrorCode::Internal)?,
            },
        },
    )
    .await?;
    match result {
        Applied::Resource(Resource::Node(node)) => Ok(Bootstrap {
            node: NodeIdentity(NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            }),
            setup_credential: Some(token),
        }),
        Applied::Empty => Ok(Bootstrap {
            node: local_node(store, identity.node_id)
                .await?
                .ok_or(ErrorCode::Internal)?,
            setup_credential: None,
        }),
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn local_node(store: &impl Store, node_id: Uuid) -> ApiResult<Option<NodeIdentity>> {
    match store
        .read(Query {
            actor: Actor::Internal,
            at: now(),
            kind: QueryKind::LocalNode { node_id },
        })
        .await?
    {
        Ok(Versioned {
            value: View::Resource(Resource::Node(node)),
            ..
        }) => Ok(Some(NodeIdentity(NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        }))),
        Err(ErrorCode::NotFound) => Ok(None),
        Err(error) => Err(error.into()),
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn propose_at(
    store: &impl Store,
    actor: Actor,
    at: Timestamp,
    mutation: Mutation,
) -> ApiResult<Applied> {
    let Outcome::V1(result) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at,
            operation: None,
            if_match: None,
            mutation,
        }))
        .await?;
    match result {
        Applied::Rejected(code) => Err(code.into()),
        outcome => Ok(outcome),
    }
}

impl NodeIdentity {
    /// Reports this control node to the cluster, whether it runs work or not.
    /// The identity can report only its own inventory, and does so in every
    /// interval in which `due` says that no other part of the daemon reports
    /// this machine. Every interval first reads at the leader's position, which
    /// proves that this node keeps up with the others. Whichever report goes
    /// out then says when that was.
    pub async fn report(
        self,
        store: &impl Store,
        state_directory: &Path,
        changes: Option<ChangeSignal>,
        executor_volumes: bool,
        due: impl AsyncFn() -> bool,
    ) {
        let mut timer = tokio::time::interval(HEARTBEAT);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        crate::software::read_state(0);
        let mut last = None;
        loop {
            timer.tick().await;
            if matches!(local_node(store, self.0.node_id).await, Ok(Some(_))) {
                crate::software::read_state(now());
            }
            if !due().await {
                continue;
            }
            let result = async {
                let inventory = host_inventory(state_directory, executor_volumes).await?;
                propose_at(
                    store,
                    Actor::Node(self.0),
                    now(),
                    Mutation::ReportInventory {
                        node_id: self.0.node_id,
                        incarnation: self.0.incarnation,
                        inventory,
                    },
                )
                .await
            }
            .await;
            let refused = result.as_ref().err().map(|error| error.0.code());
            if let (Ok(Applied::Resource(_)), Some(signal)) = (&result, &changes) {
                signal.notify();
            }
            // A node that left the control nodes is refused every time, while
            // its host role reports. One line for each reason is enough.
            if let Some(code) = refused.filter(|_| refused != last) {
                tracing::warn!(code, "node inventory report failed");
            }
            last = refused;
        }
    }
}

pub async fn inventory(directory: &Path, probes: bool) -> Result<NodeInventory, ErrorCode> {
    let path = directory.to_owned();
    tokio::task::spawn_blocking(move || NodeInventory {
        features: if probes {
            let mut features = configured_executor_features();
            features.extend(crate::software::feature_names(NodeSoftware::DAEMON));
            features
        } else {
            Default::default()
        },
        ..probe(&path, probes)
    })
    .await
    .map_err(|_| ErrorCode::Internal)
}

/// What a host reports, through control or from its own store. A control node
/// says with `executor_volumes` that its executor serves its volumes.
pub async fn host_inventory(
    directory: &Path,
    executor_volumes: bool,
) -> Result<NodeInventory, ErrorCode> {
    let mut inventory = inventory(directory, true).await?;
    if executor_volumes {
        inventory.features.insert(EXECUTOR_VOLUMES_FEATURE.into());
    }
    Ok(inventory)
}

/// The file where a host executor names the spec features it carries out,
/// in the queue it shares with its daemon or beside its socket. The executor
/// is a process of its own and can be older than this daemon, which reports
/// for it. An older one writes no such file.
pub const EXECUTOR_FEATURES_FILE: &str = "executor-features.json";

/// A host with this feature keeps its containers through a change of the
/// control nodes and starts them under several. That takes its daemon as well
/// as its executor, and an earlier daemon passes on only what the executor
/// names.
pub const CONTROL_CHANGE_FEATURE: &str = "control_change";

/// What this daemon and the executor it hands containers to do together.
fn configured_executor_features() -> BTreeSet<String> {
    let set = |name| std::env::var_os(name);
    with_daemon(
        match (
            set("CANAVERAL_HOST_EXECUTOR_QUEUE"),
            set("CANAVERAL_HOST_EXECUTOR_SOCKET"),
        ) {
            (Some(queue), None) => executor_features(Path::new(&queue)),
            (None, Some(socket)) => executor_features_beside(Path::new(&socket), 0),
            // With both set, this daemon has no executor.
            _ => BTreeSet::new(),
        },
    )
}

fn with_daemon(mut executor: BTreeSet<String>) -> BTreeSet<String> {
    if executor.contains(EXECUTOR_CONTROL_CHANGE_FEATURE) {
        executor.insert(CONTROL_CHANGE_FEATURE.into());
    }
    executor
}

/// The features the executor of this queue has, and none if that is unknown.
fn executor_features(queue: &Path) -> BTreeSet<String> {
    known(std::fs::File::open(queue.join(EXECUTOR_FEATURES_FILE)).and_then(named_features))
}

/// The features the executor on this socket has, and none if that is unknown.
/// Both files must belong to the `executor` account. The executor gives the
/// file its socket's time, so the file of a newer executor says nothing about
/// an older one that opened the socket after it.
pub fn executor_features_beside(socket: &Path, executor: u32) -> BTreeSet<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let read = || {
        let opened = std::fs::symlink_metadata(socket)?;
        let file = std::fs::File::open(socket.with_file_name(EXECUTOR_FEATURES_FILE))?;
        let published = file.metadata()?;
        if !opened.file_type().is_socket()
            || [&opened, &published]
                .iter()
                .any(|file| file.uid() != executor)
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        if opened.modified()? != published.modified()? {
            return Ok(BTreeSet::new());
        }
        named_features(file)
    };
    known(read())
}

fn named_features(file: std::fs::File) -> std::io::Result<BTreeSet<String>> {
    let mut text = String::new();
    file.take(8 * 1024).read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

fn known(features: std::io::Result<BTreeSet<String>>) -> BTreeSet<String> {
    features.unwrap_or_else(|error| {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(%error, "the host executor's features are unreadable");
        }
        BTreeSet::new()
    })
}

fn output(command: &mut Process) -> Option<String> {
    let output = command.env("LC_ALL", "C").output().ok()?;
    output.status.success().then_some(())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn disk(directory: &Path) -> Option<DiskInventory> {
    let report = output(Process::new("/bin/df").args(["-kP"]).arg(directory))
        .or_else(|| output(Process::new("/usr/bin/df").args(["-kP"]).arg(directory)))?;
    let mut columns = report.lines().nth(1)?.split_whitespace().skip(1);
    let total: u64 = columns.next()?.parse().ok()?;
    let available: u64 = columns.nth(1)?.parse().ok()?;
    Some(DiskInventory {
        total_bytes: total.checked_mul(1024)?,
        available_bytes: available.checked_mul(1024)?,
    })
}

#[cfg(target_os = "macos")]
fn diagnostics() -> (u64, Option<String>, Option<String>, VirtualisationInventory) {
    fn sysctl(key: &str) -> Option<String> {
        output(Process::new("/usr/sbin/sysctl").args(["-n", key]))
    }
    (
        sysctl("hw.memsize")
            .and_then(|memory| memory.parse().ok())
            .unwrap_or_default(),
        output(Process::new("/usr/bin/sw_vers").arg("-productName")),
        output(Process::new("/usr/bin/sw_vers").arg("-productVersion")),
        VirtualisationInventory {
            kvm: None,
            apple_virtualization: sysctl("kern.hv_support").map(|value| value == "1"),
            nested: None,
            windows_uefi: None,
            windows_vtpm: None,
        },
    )
}

#[cfg(target_os = "linux")]
fn diagnostics() -> (u64, Option<String>, Option<String>, VirtualisationInventory) {
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| {
            let value: u64 = contents
                .lines()
                .find_map(|line| line.strip_prefix("MemTotal:"))?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            value.checked_mul(1024)
        })
        .unwrap_or_default();
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let value = |key| {
        os.lines().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name == key).then(|| value.trim_matches('"').to_owned())
        })
    };
    let nested = ["kvm_intel", "kvm_amd"].into_iter().find_map(|driver| {
        let value =
            std::fs::read_to_string(format!("/sys/module/{driver}/parameters/nested")).ok()?;
        match value.trim() {
            "Y" | "1" => Some(true),
            "N" | "0" => Some(false),
            _ => None,
        }
    });
    (
        memory,
        value("NAME"),
        value("VERSION_ID"),
        VirtualisationInventory {
            kvm: Some(Path::new("/dev/kvm").exists()),
            apple_virtualization: None,
            nested,
            windows_uefi: None,
            windows_vtpm: None,
        },
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("Canaveral nodes require macOS or Linux");

fn probe(directory: &Path, probes: bool) -> NodeInventory {
    let platform = if cfg!(target_os = "macos") {
        HostPlatform::Macos
    } else {
        HostPlatform::Linux
    };
    let at = now();
    let (memory_bytes, os_name, os_version, virtualisation, disk, health) = if probes {
        let (memory, os_name, os_version, virtualisation) = diagnostics();
        let disk = disk(directory);
        let healthy = memory > 0 && disk.as_ref().is_some_and(|disk| disk.available_bytes > 0);
        (
            memory,
            os_name,
            os_version,
            Some(virtualisation),
            disk,
            Some(NodeHealth {
                healthy,
                reported_at: at,
            }),
        )
    } else {
        (0, None, None, None, None, None)
    };
    let logical_cpus = std::thread::available_parallelism()
        .map_or(1, |count| u32::try_from(count.get()).unwrap_or(u32::MAX));
    NodeInventory {
        features: Default::default(),
        platform,
        architecture: std::env::consts::ARCH.to_owned(),
        logical_cpus,
        memory_bytes,
        gpu_memory_bytes: None,
        reported_at: at,
        os_name,
        os_version,
        virtualisation,
        disk,
        health,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon reports what the executor beside it wrote, not what it
    /// was built with, and reports nothing on doubt.
    #[test]
    fn executor_features_come_from_the_executor_alone() {
        let queue = tempfile::tempdir().unwrap();
        let file = queue.path().join(EXECUTOR_FEATURES_FILE);
        assert!(executor_features(queue.path()).is_empty());
        std::fs::write(&file, r#"["service_image","later"]"#).unwrap();
        assert_eq!(
            executor_features(queue.path()),
            ["later", "service_image"].map(Into::into).into()
        );
        for unreadable in ["", "{}", &format!("[\"{}\"]", "x".repeat(8 * 1024))] {
            std::fs::write(&file, unreadable).unwrap();
            assert!(executor_features(queue.path()).is_empty());
        }
    }

    #[test]
    fn a_host_follows_control_nodes_only_when_its_executor_does() {
        let earlier = BTreeSet::from([SERVICE_IMAGE_FEATURE.to_owned()]);
        assert_eq!(with_daemon(earlier.clone()), earlier);
        let features = with_daemon(SERVICE_FEATURES.map(Into::into).into());
        assert!(features.contains(CONTROL_CHANGE_FEATURE));
        assert_eq!(features.len(), SERVICE_FEATURES.len() + 1);
    }

    #[tokio::test]
    async fn bootstrap_setup_keeps_the_issuer_margin() {
        let store = MemoryStore::default();
        let state_directory = tempfile::tempdir().unwrap();
        let setup = initialise(
            &store,
            state_directory.path(),
            "Installation",
            "Node",
            false,
        )
        .await
        .unwrap()
        .setup_credential
        .unwrap();
        let actor = Actor::Setup(CredentialKind::Setup.verifier(&setup).unwrap());
        let View::Clock(issued) = store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::Clock,
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("missing committed clock");
        };
        let check = || {
            store.read(Query {
                actor,
                at: u64::MAX,
                kind: QueryKind::CheckSetup,
            })
        };
        // Fast-forward the nominal lifetime, then commit two real clock ticks
        // using the maximum interval that could have accrued before issuance.
        testing::advance_memory_fixture_clock(&store, issued + 86_400);
        testing::tick_to(&store, issued + 86_409).await;
        assert_eq!(check().await.unwrap().unwrap().value, View::SetupUsable);
        testing::tick_to(&store, issued + 86_410).await;
        assert!(matches!(
            check().await,
            Ok(Err(ErrorCode::InvalidCredentials))
        ));
    }
}
