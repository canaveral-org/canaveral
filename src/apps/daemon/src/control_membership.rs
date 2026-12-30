use crate::host::CONTROL_CHANGE_FEATURE;
use canaveral_domain::persistence::Transaction;
use canaveral_domain::{
    control_relay_allows, eligible_control_learner, remove_control_authority, Actor, Collection,
    Command, ErrorCode, HostPlatform, Node, NodeActor, PermanentKind, PermanentProtection,
    PermanentReconcileItem, PublicControlCa, Query, QueryKind, StorageResult, Store, View,
    CONTROL_ROLE_EFFECT_VERSION, DEFAULT_PAGE_SIZE,
};
use canaveral_store::{
    replication::{
        Configuration, ConsensusGate, LeaderBarrier, LeaderBarrierError, LogPosition,
        MembershipChange, MembershipDomainEffect, MembershipError, MembershipIntent, Peer,
        PeerIdentity, PeerProgress, PromotionBlocker, Revision, TrustCheckpointArchive,
    },
    SqliteStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ControlMembershipRequest {
    Prepare {
        expected_revision: Revision,
        change: MembershipChange,
    },
    Apply {
        expected_revision: Revision,
    },
    Withdraw {
        intent_position: LogPosition,
    },
    Archive {
        position: LogPosition,
    },
}

pub struct MembershipRefusal {
    pub code: ErrorCode,
    pub leader: Option<SocketAddr>,
    pub archive: Option<Box<ArchiveFailure>>,
    pub services: Option<ServicesAtRisk>,
    pub slow: Option<Box<SlowMachine>>,
    pub renewal_voter: Option<Uuid>,
}

/// Why running container services hold a change of the control nodes back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServicesAtRisk {
    /// This machine runs one, and its software cannot follow the change.
    EarlierVersion(String),
    /// Machines would not know where to reach this control node.
    NoAddress(String),
}

/// A machine that stores changes too slowly to get a vote.
#[derive(Debug)]
pub struct SlowMachine {
    pub machine: String,
    pub write_time: Duration,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveFailure {
    pub position: LogPosition,
    pub reason: &'static str,
    pub missing_signers: BTreeMap<Uuid, &'static str>,
}

impl From<ArchiveFailure> for MembershipRefusal {
    fn from(archive: ArchiveFailure) -> Self {
        Self {
            code: ErrorCode::Unavailable,
            leader: None,
            archive: Some(Box::new(archive)),
            services: None,
            slow: None,
            renewal_voter: None,
        }
    }
}

impl From<ErrorCode> for MembershipRefusal {
    fn from(code: ErrorCode) -> Self {
        Self {
            code,
            leader: None,
            archive: None,
            services: None,
            slow: None,
            renewal_voter: None,
        }
    }
}

fn membership_error(error: MembershipError) -> MembershipRefusal {
    match error {
        MembershipError::Unavailable | MembershipError::EvidenceUnavailable => {
            ErrorCode::Unavailable
        }
        MembershipError::StaleRevision
        | MembershipError::Interrupted(_)
        | MembershipError::InProgress
        | MembershipError::IntentConflict
        | MembershipError::LearnerBehind
        | MembershipError::StaleLearner => ErrorCode::OperationConflict,
        MembershipError::CheckpointRequired(_) => ErrorCode::ControlCheckpointRequired,
        MembershipError::LeafKeyInactive => ErrorCode::ControlLeafKeyInactive,
        MembershipError::RenewalLeaderOff => ErrorCode::RenewalLeaderOff,
        MembershipError::RenewalVoterModeUnknown(voter) => {
            return MembershipRefusal {
                renewal_voter: Some(voter),
                ..ErrorCode::RenewalVoterModeUnknown.into()
            };
        }
        MembershipError::RenewalPromisesDraining => ErrorCode::RenewalPromisesDraining,
        MembershipError::InvalidConfiguration => ErrorCode::InvalidRequest,
        MembershipError::PolicyRefused => ErrorCode::Forbidden,
    }
    .into()
}

pub type Allowing<'a> = Pin<Box<dyn Future<Output = Result<(), ErrorCode>> + Send + 'a>>;

/// The key of the installation's secrets, which every voter has to hold.
pub trait SharedKey: Send + Sync {
    /// Refuse a change from the voters `before` to those `after` that would
    /// leave the secrets to control nodes without the key.
    fn allows_voters<'a>(
        &'a self,
        before: &'a BTreeSet<Uuid>,
        after: &'a BTreeSet<Uuid>,
    ) -> Allowing<'a>;
}

pub async fn execute(
    store: &SqliteStore,
    id: Uuid,
    request: ControlMembershipRequest,
    secrets: Option<&dyn SharedKey>,
    collect: impl AsyncFnOnce(
        LogPosition,
    )
        -> Result<std::collections::BTreeMap<Uuid, Vec<u8>>, MembershipRefusal>,
) -> Result<Value, MembershipRefusal> {
    local_membership_authority(store.identity().node_id, store.leader_barrier().await)?;
    execute_local(store, id, request, secrets, collect).await
}

fn local_membership_authority(
    local: Uuid,
    barrier: Result<LeaderBarrier, LeaderBarrierError>,
) -> Result<(), MembershipRefusal> {
    match barrier {
        Ok(barrier) if barrier.leader.node_id != local => match barrier.api_address {
            Some(address) => Err(MembershipRefusal {
                code: ErrorCode::ControlLeaderRequired,
                leader: Some(address),
                ..ErrorCode::ControlLeaderRequired.into()
            }),
            None => Err(ErrorCode::ControlLeaderAddressUnavailable.into()),
        },
        Err(LeaderBarrierError::QuorumUnavailable) => {
            Err(ErrorCode::ControlQuorumUnavailable.into())
        }
        Ok(_) => Ok(()),
    }
}

async fn execute_local(
    store: &SqliteStore,
    id: Uuid,
    request: ControlMembershipRequest,
    secrets: Option<&dyn SharedKey>,
    collect: impl AsyncFnOnce(
        LogPosition,
    )
        -> Result<std::collections::BTreeMap<Uuid, Vec<u8>>, MembershipRefusal>,
) -> Result<Value, MembershipRefusal> {
    match request {
        ControlMembershipRequest::Prepare {
            expected_revision,
            change,
        } => {
            if matches!(
                change,
                MembershipChange::UpdateEndpoints {
                    leaf_spki: Some(_),
                    ..
                }
            ) || matches!(change, MembershipChange::RetireLeafPin { .. })
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            validate_learner(store, &change).await?;
            // A repeated operation gets its stored answer.
            if !store
                .knows_membership_operation(id)
                .await
                .map_err(membership_error)?
            {
                let view = store.view().await.map_err(membership_error)?;
                keep_services_running(store, &view.committed, &change).await?;
                keep_one_voter(&view.committed, &change)?;
                refuse_slow_voter(store, &view.progress, &change).await?;
                keep_secrets_readable(secrets, &view.committed, &change).await?;
            }
            let position = store
                .prepare_membership(MembershipIntent {
                    operation_id: id,
                    expected_revision,
                    change,
                })
                .await
                .map_err(membership_error)?;
            Ok(json!({"operationId": id, "position": position}))
        }
        ControlMembershipRequest::Apply { expected_revision } => {
            // A service may have moved since the intent. A committed joint
            // configuration is never held back: it can only be finished.
            let view = store.view().await.map_err(membership_error)?;
            if let Some(pending) = view
                .pending_intent
                .filter(|pending| pending.intent.operation_id == id && pending.joint.is_none())
            {
                keep_services_running(store, &view.committed, &pending.intent.change).await?;
                keep_one_voter(&view.committed, &pending.intent.change)?;
                keep_secrets_readable(secrets, &view.committed, &pending.intent.change).await?;
            }
            let receipt = store
                .apply_membership(id, expected_revision)
                .await
                .map_err(membership_error)?;
            Ok(
                json!({"operationId": id, "position": receipt.position, "withdrawn": receipt.aborted}),
            )
        }
        ControlMembershipRequest::Withdraw { intent_position } => {
            let receipt = store
                .abort_membership(id, intent_position)
                .await
                .map_err(membership_error)?;
            Ok(
                json!({"operationId": id, "position": receipt.position, "withdrawn": receipt.aborted}),
            )
        }
        ControlMembershipRequest::Archive { position } => {
            let signatures = collect(position).await?;
            store
                .archive_trust_checkpoint(TrustCheckpointArchive {
                    position,
                    signatures,
                })
                .await
                .map_err(membership_error)?;
            Ok(json!({"operationId": id, "position": position}))
        }
    }
}

/// Whether `change` ends the single control node that a host with earlier
/// software depends on. Its containers pin the control configuration they
/// start under, and none starts there beside a second voter. With a learner,
/// such a host already loses the names of a project's services.
fn ends_sole_control_node(committed: &Configuration, change: &MembershipChange) -> bool {
    matches!(committed.voter_sets.as_slice(), [voters] if voters.len() == 1)
        && match change {
            MembershipChange::AddLearner { .. } => true,
            // Also one that replaces it by another single control node.
            MembershipChange::Transition { voters, .. } => !committed.voter_sets.contains(voters),
            MembershipChange::RemoveLearner { .. }
            | MembershipChange::UpdateEndpoints { .. }
            | MembershipChange::RetireLeafPin { .. } => false,
        }
}

/// The control node that machines could not find after `change`, because it
/// announced no address. While it leads, they can renew no lease.
fn voter_without_address(committed: &Configuration, change: &MembershipChange) -> Option<Uuid> {
    let votes = |id: &Uuid| {
        committed
            .voter_sets
            .iter()
            .any(|voters| voters.contains(id))
    };
    let announced = |id: &Uuid| {
        let addresses = committed.endpoints.get(id);
        addresses.is_some_and(|addresses| !addresses.is_empty())
    };
    match change {
        // A current voter without one must not block a repair.
        MembershipChange::Transition { voters, .. } => voters
            .iter()
            .copied()
            .find(|id| !votes(id) && !announced(id)),
        MembershipChange::UpdateEndpoints {
            identity,
            endpoints,
            ..
        } => {
            let id = identity.node_id;
            (endpoints.enrolment.is_empty() && votes(&id) && announced(&id)).then_some(id)
        }
        MembershipChange::AddLearner { .. }
        | MembershipChange::RemoveLearner { .. }
        | MembershipChange::RetireLeafPin { .. } => None,
    }
}

/// Refuses a change of the control nodes after which a running container
/// service or Linux VM would stop within one lease: its machine has software
/// that cannot follow the change, or could not find a control node.
async fn keep_services_running(
    store: &SqliteStore,
    committed: &Configuration,
    change: &MembershipChange,
) -> Result<(), MembershipRefusal> {
    let follow = ends_sole_control_node(committed, change);
    let hidden = voter_without_address(committed, change);
    if !follow && hidden.is_none() {
        return Ok(());
    }
    let View::LocalCluster { nodes, .. } =
        view(store, Actor::Internal, QueryKind::LocalCluster).await?
    else {
        return Err(ErrorCode::Internal.into());
    };
    let earlier =
        |node: &&Node| follow && !node.inventory.features.contains(CONTROL_CHANGE_FEATURE);
    if hidden.is_none() && !nodes.iter().any(|node| earlier(&node)) {
        return Ok(());
    }
    let LeasedWork { hosts, placed } = leased_work(store, committed, &nodes).await?;
    // Every joined machine has the same name until someone changes it.
    let name = |node: &Node| format!("{} ({})", node.name, node.id);
    let mut running = nodes.iter().filter(|node| hosts.contains(&node.id));
    let services = if let Some(node) = running.find(earlier) {
        ServicesAtRisk::EarlierVersion(name(node))
    } else if let Some(id) = hidden.filter(|_| placed) {
        let node = nodes.iter().find(|node| node.id == id);
        ServicesAtRisk::NoAddress(node.map_or_else(|| id.to_string(), name))
    } else {
        return Ok(());
    };
    Err(MembershipRefusal {
        services: Some(services),
        ..ErrorCode::ParentNotEmpty.into()
    })
}

/// Placed work that runs on leases from the leader.
#[derive(Default)]
struct LeasedWork {
    /// The machines with a container service, or with a VM that stays on its
    /// Linux machine. What a machine reports now does not matter, as its
    /// executor may be an earlier one again. A Mac runs its own VMs without
    /// such a lease.
    hosts: BTreeSet<Uuid>,
    /// Whether there is any, also a VM that can move to another machine. Its
    /// host always followed several voters, and needs the leader's address.
    placed: bool,
}

/// Every slot in which `item` can have a copy, also one that is leaving and
/// the extra ones of a service that moves off a host.
fn slots(item: &PermanentReconcileItem) -> impl Iterator<Item = u16> + '_ {
    (0..item.replicas)
        .chain(item.retiring)
        .chain(item.standins.iter().copied())
}

async fn leased_work(
    store: &SqliteStore,
    committed: &Configuration,
    nodes: &[Node],
) -> Result<LeasedWork, ErrorCode> {
    let local = store.identity().node_id;
    let actor = committed
        .peers
        .get(&local)
        .map(|peer| Actor::Node(node_actor(peer.identity)))
        .ok_or(ErrorCode::Unavailable)?;
    let linux = |id: &Uuid| {
        let node = nodes.iter().find(|node| node.id == *id);
        node.is_some_and(|node| node.inventory.platform == HostPlatform::Linux)
    };
    let mut found = LeasedWork::default();
    let mut after = None;
    loop {
        let limit = DEFAULT_PAGE_SIZE;
        let page = view(store, actor, QueryKind::PermanentReconcile { after, limit }).await?;
        let View::PermanentReconcile { items, next_after } = page else {
            return Err(ErrorCode::Internal);
        };
        let work = items
            .iter()
            .filter_map(|item| match item.object.collection {
                Collection::Permanent {
                    resource_kind: kind @ (PermanentKind::Service | PermanentKind::Vm),
                    ..
                } => Some((item, kind)),
                _ => None,
            });
        for (item, kind, replica) in
            work.flat_map(|(item, kind)| slots(item).map(move |slot| (item, kind, slot)))
        {
            let object = item.object;
            let query = QueryKind::PermanentExecution { object, replica };
            let slot = match view(store, actor, query).await {
                Ok(View::PermanentExecution(slot)) => slot,
                Ok(_) => return Err(ErrorCode::Internal),
                Err(ErrorCode::NotFound) => continue, // removed since the page
                Err(error) => return Err(error),
            };
            let permitted = slot.permit.map(|permit| permit.node.node_id);
            let reserved = slot.reservation.map(|reservation| reservation.node.node_id);
            let places = permitted.into_iter().chain(reserved);
            let moves = slot.protection == PermanentProtection::FailoverProtected;
            for id in places {
                let stays = kind == PermanentKind::Service || !moves && linux(&id);
                found.placed |= stays || moves;
                if stays {
                    found.hosts.insert(id);
                }
            }
        }
        if next_after.is_none() {
            return Ok(found);
        }
        after = next_after;
    }
}

async fn view(store: &SqliteStore, actor: Actor, kind: QueryKind) -> Result<View, ErrorCode> {
    let reply = store.read(Query { actor, at: 0, kind }).await;
    let reply = reply.map_err(|_| ErrorCode::ControlQuorumUnavailable)??;
    Ok(reply.value)
}

/// The first new voter of `change` that stores changes too slowly, and how
/// long it usually takes. Only a node without a vote has a blocker.
fn slow_voter(
    progress: &BTreeMap<Uuid, PeerProgress>,
    change: &MembershipChange,
) -> Option<(Uuid, Duration)> {
    let MembershipChange::Transition { voters, .. } = change else {
        return None;
    };
    voters.iter().find_map(|id| {
        let peer = progress.get(id)?;
        (peer.promotion_blocker == Some(PromotionBlocker::SlowWrites))
            .then_some((*id, peer.write_time?))
    })
}

/// Refuses a vote for a node that stores changes too slowly. Every change
/// waits for a majority of the voters, so the installation would often wait
/// for that node, and soon treat it as unreachable.
async fn refuse_slow_voter(
    store: &SqliteStore,
    progress: &BTreeMap<Uuid, PeerProgress>,
    change: &MembershipChange,
) -> Result<(), MembershipRefusal> {
    let Some((id, write_time)) = slow_voter(progress, change) else {
        return Ok(());
    };
    let snapshot = store
        .read_control_snapshot()
        .await
        .map_err(|_| ErrorCode::ControlQuorumUnavailable)?
        .ok_or(ErrorCode::ControlQuorumUnavailable)?;
    let machine = snapshot
        .nodes
        .into_iter()
        .find(|node| node.id == id)
        // Every joined machine has the same name until someone changes it.
        .map_or_else(|| id.to_string(), |node| format!("{} ({id})", node.name));
    Err(MembershipRefusal {
        slow: Some(Box::new(SlowMachine {
            machine,
            write_time,
        })),
        ..ErrorCode::OperationConflict.into()
    })
}

/// Refuses a vote for a node without the key of the installation's secrets, and
/// a change that takes the last node with the key away. The key reaches a new
/// control node by itself, usually within a minute.
async fn keep_secrets_readable(
    secrets: Option<&dyn SharedKey>,
    committed: &Configuration,
    change: &MembershipChange,
) -> Result<(), MembershipRefusal> {
    let (Some(secrets), MembershipChange::Transition { voters, .. }) = (secrets, change) else {
        return Ok(());
    };
    let before = committed.voter_sets.iter().flatten().copied().collect();
    Ok(secrets.allows_voters(&before, voters).await?)
}

/// Refuses a change after which no current voter stays one. Until a change is
/// final, only a voter of both lists may act for clients, so nobody could
/// finish such a change.
fn keep_one_voter(committed: &Configuration, change: &MembershipChange) -> Result<(), ErrorCode> {
    match change {
        MembershipChange::Transition { voters, .. }
            if committed
                .voter_sets
                .iter()
                .all(|current| current.is_disjoint(voters)) =>
        {
            Err(ErrorCode::InvalidRequest)
        }
        _ => Ok(()),
    }
}

async fn validate_learner(
    store: &SqliteStore,
    change: &MembershipChange,
) -> Result<(), MembershipRefusal> {
    let (peer, ca, pin) = match change {
        MembershipChange::AddLearner {
            peer,
            ca,
            leaf_spki,
            ..
        } => (peer, ca, leaf_spki),
        _ => return Ok(()),
    };
    let pin = pin.as_deref().ok_or(ErrorCode::InvalidRequest)?;
    let snapshot = store
        .read_control_snapshot()
        .await
        .map_err(|_| ErrorCode::ControlQuorumUnavailable)?
        .ok_or(ErrorCode::ControlQuorumUnavailable)?;
    let node = snapshot
        .nodes
        .iter()
        .find(|node| node.id == peer.identity.node_id);
    if snapshot.installation_id != peer.identity.installation_id
        || snapshot.epoch != peer.identity.epoch
        || !ControlDomainEffect.eligible_learner(node, peer, ca, Some(pin))
    {
        return Err(ErrorCode::NotFound.into());
    }
    Ok(())
}

/// Projects the loss of control authority into the node resource in the
/// membership apply transaction. Cluster holds the rules; see
/// [`eligible_control_learner`] and [`remove_control_authority`].
pub struct ControlDomainEffect;

impl MembershipDomainEffect for ControlDomainEffect {
    fn version(&self) -> &str {
        CONTROL_ROLE_EFFECT_VERSION
    }

    fn eligible_learner(
        &self,
        node: Option<&Node>,
        peer: &Peer,
        ca: &PublicControlCa,
        leaf_spki: Option<&[u8]>,
    ) -> bool {
        eligible_control_learner(node, node_actor(peer.identity), ca, leaf_spki)
    }

    fn remove_control_authority(
        &self,
        rows: &mut dyn Transaction,
        identity: PeerIdentity,
        _: LogPosition,
    ) -> StorageResult<()> {
        remove_control_authority(rows, node_actor(identity))
    }
}

fn node_actor(identity: PeerIdentity) -> NodeActor {
    NodeActor {
        node_id: identity.node_id,
        incarnation: identity.incarnation,
    }
}

/// A control voter may relay an authenticated host's own report, checkpoint
/// confirmation or mesh identity rotation, as Cluster decides
/// ([`control_relay_allows`]). The store binds the sender to a committed
/// voter before it consults this gate.
pub struct ControlRelayGate;

impl ConsensusGate for ControlRelayGate {
    fn requires_durable_admission(&self) -> bool {
        false
    }

    fn allow_node_relay(&self, _: PeerIdentity, actor: NodeActor, command: &Command) -> bool {
        let Command::V2(command) = command;
        control_relay_allows(actor, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{
        Actor, CommandV2, ControlSetConfirmation, HostPlatform, Mutation, NodeInventory,
    };
    use canaveral_store::replication::ControlEndpoints;

    fn identity(id: u128) -> PeerIdentity {
        PeerIdentity {
            installation_id: Uuid::from_u128(40),
            node_id: Uuid::from_u128(id),
            incarnation: 1,
            epoch: 1,
        }
    }

    #[test]
    fn mesh_relay_is_bound_to_the_node_and_conditional_version() {
        let sender = identity(42);
        let actor = NodeActor {
            node_id: identity(43).node_id,
            incarnation: 2,
        };
        let rotate = |target, if_match| {
            Command::V2(CommandV2 {
                actor: Actor::Node(actor),
                at: 1,
                mutation: Mutation::RotateNodeIdentity {
                    node: target,
                    identity: canaveral_domain::PublicNodeIdentity {
                        mesh_public_key: "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into(),
                        endpoints: vec!["wg://192.0.2.1:51820".into()],
                        ..Default::default()
                    },
                },
                operation: None,
                if_match,
            })
        };
        let eligible = |target, version| {
            ControlRelayGate.allow_node_relay(sender, actor, &rotate(target, version))
        };
        assert!(eligible(actor, Some(1)));
        assert!(!eligible(actor, None));
        assert!(!eligible(
            NodeActor {
                node_id: sender.node_id,
                ..actor
            },
            Some(1)
        ));
        assert!(!eligible(
            NodeActor {
                incarnation: 1,
                ..actor
            },
            Some(1)
        ));
    }

    #[test]
    fn only_a_change_that_ends_the_sole_control_node_is_held_back() {
        let voters = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let configuration = |voter_sets| Configuration {
            revision: None,
            voter_sets,
            learners: BTreeMap::new(),
            peers: BTreeMap::new(),
            leaf_pins: BTreeMap::new(),
            alternate_leaf_pins: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            api_endpoints: BTreeMap::new(),
        };
        let transition = |ids: &[u128]| MembershipChange::Transition {
            voters: voters(ids),
            departing: BTreeMap::new(),
        };
        let sole = configuration(vec![voters(&[1])]);
        let three = configuration(vec![voters(&[1, 2, 3])]);
        let joint = configuration(vec![voters(&[1]), voters(&[1, 2, 3])]);
        assert!(ends_sole_control_node(&sole, &transition(&[1, 2, 3])));
        assert!(ends_sole_control_node(&sole, &transition(&[2])));
        for running in [&three, &joint] {
            assert!(!ends_sole_control_node(running, &transition(&[1, 2, 3])));
            assert!(!ends_sole_control_node(running, &transition(&[1])));
        }
        let remove = MembershipChange::RemoveLearner {
            identity: identity(2),
        };
        assert!(!ends_sole_control_node(&sole, &remove));
    }

    #[test]
    fn every_copy_of_a_service_counts_where_it_is() {
        let item = PermanentReconcileItem {
            object: canaveral_domain::Object {
                collection: Collection::Permanent {
                    project: canaveral_domain::ProjectScope {
                        organisation_id: Uuid::from_u128(1),
                        project_id: Uuid::from_u128(2),
                    },
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(3),
            },
            replicas: 2,
            retiring: Some(4),
            standins: vec![30, 31],
            moving: true,
        };
        assert_eq!(slots(&item).collect::<Vec<_>>(), [0, 1, 4, 30, 31]);
    }

    #[test]
    fn a_new_voter_needs_an_address_and_a_voter_keeps_it() {
        let voters = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let address: SocketAddr = ([127, 0, 0, 1], 8443).into();
        // Voters 1 and 2, of which only 1 can be found, and three learners.
        let committed = Configuration {
            revision: None,
            voter_sets: vec![voters(&[1, 2])],
            learners: BTreeMap::new(),
            peers: BTreeMap::new(),
            leaf_pins: BTreeMap::new(),
            alternate_leaf_pins: BTreeMap::new(),
            endpoints: [(1, vec![address]), (3, vec![address]), (4, vec![])]
                .into_iter()
                .map(|(id, addresses)| (Uuid::from_u128(id), addresses))
                .collect(),
            api_endpoints: BTreeMap::new(),
        };
        let vote = |ids: &[u128]| {
            let change = MembershipChange::Transition {
                voters: voters(ids),
                departing: BTreeMap::new(),
            };
            voter_without_address(&committed, &change).map(|id| id.as_u128())
        };
        assert_eq!(vote(&[1, 2, 3]), None);
        assert_eq!(vote(&[2]), None, "a repair goes on");
        assert_eq!(vote(&[1, 2, 4]), Some(4), "an empty list");
        assert_eq!(vote(&[1, 2, 5]), Some(5), "no list");
        let announce = |id, enrolment| {
            let change = MembershipChange::UpdateEndpoints {
                identity: identity(id),
                endpoints: ControlEndpoints {
                    enrolment,
                    ..ControlEndpoints::default()
                },
                leaf_spki: None,
            };
            voter_without_address(&committed, &change).map(|id| id.as_u128())
        };
        assert_eq!(announce(1, vec![]), Some(1));
        assert_eq!(announce(1, vec![address]), None);
        assert_eq!(announce(2, vec![]), None, "it had none before");
        assert_eq!(announce(3, vec![]), None, "it does not vote");
    }

    #[test]
    fn only_a_new_voter_with_slow_writes_is_refused() {
        let [voter, fast, slow] = [1, 2, 3].map(Uuid::from_u128);
        let peer = |millis, promotion_blocker| PeerProgress {
            matched: None,
            applied: None,
            last_contact_age: None,
            write_time: Some(Duration::from_millis(millis)),
            promotion_blocker,
        };
        // A slow node that already votes has no blocker, so it can stay.
        let progress = BTreeMap::from([
            (voter, peer(190, None)),
            (fast, peer(4, None)),
            (slow, peer(190, Some(PromotionBlocker::SlowWrites))),
        ]);
        let transition = |ids: &[Uuid]| MembershipChange::Transition {
            voters: ids.iter().copied().collect(),
            departing: BTreeMap::new(),
        };
        assert_eq!(slow_voter(&progress, &transition(&[voter, fast])), None);
        assert_eq!(
            slow_voter(&progress, &transition(&[voter, fast, slow])),
            Some((slow, Duration::from_millis(190)))
        );
        let remove = MembershipChange::RemoveLearner {
            identity: identity(3),
        };
        assert_eq!(slow_voter(&progress, &remove), None);
    }

    #[test]
    fn a_change_must_keep_one_of_the_current_voters() {
        let voters = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let committed = |voter_sets| Configuration {
            revision: None,
            voter_sets,
            learners: BTreeMap::new(),
            peers: BTreeMap::new(),
            leaf_pins: BTreeMap::new(),
            alternate_leaf_pins: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            api_endpoints: BTreeMap::new(),
        };
        let transition = |ids: &[u128]| MembershipChange::Transition {
            voters: voters(ids),
            departing: BTreeMap::new(),
        };
        let refused = Err(ErrorCode::InvalidRequest);
        let sole = committed(vec![voters(&[1])]);
        assert_eq!(keep_one_voter(&sole, &transition(&[2])), refused);
        assert!(keep_one_voter(&sole, &transition(&[1, 2])).is_ok());
        let three = committed(vec![voters(&[1, 2, 3])]);
        assert_eq!(keep_one_voter(&three, &transition(&[4, 5, 6])), refused);
        assert!(keep_one_voter(&three, &transition(&[3, 4, 5])).is_ok());
        // A change that is already halfway can always be repeated.
        let joint = committed(vec![voters(&[1]), voters(&[2])]);
        assert!(keep_one_voter(&joint, &transition(&[2])).is_ok());
        let remove = MembershipChange::RemoveLearner {
            identity: identity(2),
        };
        assert!(keep_one_voter(&sole, &remove).is_ok());
    }

    #[test]
    fn membership_execution_maps_a_failed_quorum_barrier() {
        let error = local_membership_authority(
            Uuid::from_u128(42),
            Err(LeaderBarrierError::QuorumUnavailable),
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ControlQuorumUnavailable);
        assert!(error.leader.is_none());
    }

    #[test]
    fn membership_execution_requires_an_address_only_for_a_remote_leader() {
        let leader = identity(42);
        let mut barrier = LeaderBarrier {
            leader,
            through: LogPosition {
                index: 1,
                term: 1,
                leader: leader.node_id,
            },
            api_address: None,
        };
        assert!(local_membership_authority(leader.node_id, Ok(barrier)).is_ok());
        let remote = identity(43).node_id;
        let refused = local_membership_authority(remote, Ok(barrier)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::ControlLeaderAddressUnavailable);
        assert!(refused.leader.is_none());
        barrier.api_address = Some(([127, 0, 0, 1], 12000).into());
        let refused = local_membership_authority(remote, Ok(barrier)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::ControlLeaderRequired);
        assert_eq!(refused.leader, barrier.api_address);
    }

    #[test]
    fn node_relay_is_bound_to_the_reporting_identity_and_command() {
        let sender = identity(42);
        let actor = NodeActor {
            node_id: identity(43).node_id,
            incarnation: 2,
        };
        let inventory = NodeInventory {
            features: Default::default(),
            platform: HostPlatform::Linux,
            architecture: "aarch64".into(),
            logical_cpus: 1,
            memory_bytes: 4096,
            gpu_memory_bytes: None,
            disk: None,
            os_name: None,
            os_version: None,
            virtualisation: None,
            health: None,
            reported_at: 1,
        };
        let report = |incarnation| Mutation::ReportInventory {
            node_id: actor.node_id,
            incarnation,
            inventory: inventory.clone(),
        };
        let confirm = |node| Mutation::ConfirmControlSet {
            node,
            confirmation: ControlSetConfirmation {
                epoch: 1,
                term: 1,
                index: 1,
                leader: sender.node_id,
                voter_sets: vec![[sender.node_id].into_iter().collect()],
            },
        };
        let allowed = |body_actor, mutation| {
            ControlRelayGate.allow_node_relay(
                sender,
                actor,
                &Command::V2(CommandV2 {
                    actor: body_actor,
                    mutation,
                    at: 1,
                    operation: None,
                    if_match: None,
                }),
            )
        };
        assert!(allowed(Actor::Node(actor), report(actor.incarnation)));
        assert!(allowed(Actor::Node(actor), confirm(actor)));
        assert!(!allowed(Actor::Node(actor), report(1)));
        assert!(!allowed(
            Actor::Node(actor),
            confirm(NodeActor {
                node_id: sender.node_id,
                ..actor
            })
        ));
        assert!(!allowed(Actor::Internal, report(actor.incarnation)));
        assert!(!allowed(
            Actor::Node(actor),
            Mutation::RemoveNode {
                node: actor,
                force: false
            }
        ));
    }
}
