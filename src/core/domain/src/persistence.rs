//! The persistence facade: the one named path through which a storage
//! backend reaches the domain's record layout.
//!
//! A backend stores [`Record`] rows under [`RecordKey`] keys and exposes them
//! through [`Reader`] and [`Transaction`]. What a row means belongs to the
//! domain, so the knowledge a backend would otherwise write by hand (which
//! record a key holds, which keys are indexed by object, what a snapshot row
//! may contain) lives here instead.
//!
//! This module is the only public path to the record layout: the crate root
//! does not re-export these types, so `use canaveral_domain::RecordKey;` does
//! not compile.
//!
//! ```compile_fail
//! use canaveral_domain::RecordKey;
//! ```
//!
//! ```
//! use canaveral_domain::persistence::RecordKey;
//! ```

use crate::{
    CapacityLedger, Collection, INITIAL_EPOCH, Installation, MeshFences, Node, Object, Resource,
    StorageResult, StoreError, StoredLedgerFault, Subject, Version,
};
use uuid::Uuid;

pub use crate::apply::compose::{
    RejoinCertificate, RejoinCleanup, RejoinRequest, Superseded, lost_vm_needs_release,
    next_lost_vm, promote_rejoined_node, rejoin_node, release_lost_vm, replace_stateless_vm,
    replacement_receipt, supersede_predecessor,
};
pub use crate::apply::{
    PruneTarget, Reader, ReceiptBudget, ReceiptKey, ReceiptPrincipal, Record, RecordKey,
    SetupRecord, Transaction,
};
pub use crate::cluster_records::{
    check_inventory_grant, check_inventory_grant_in, lease_inventory_row, loss_timing_profile,
    protected_host_liveness,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RenewalRosterEvidence {
    pub position: crate::LeasePosition,
    pub voter_keys_digest: [u8; 32],
}

/// The sealed keys of Cluster's protected-execution records. Only Cluster
/// builds them; the persistence adapter decodes and reads them.
pub use crate::cluster_records::{
    AdmissionId, ContactId, PermitId, lab_loss_timing, lookup_protected_host_loss,
    moves_protected_vms, protected_host_authority_closed, protected_host_failover,
    protected_host_loss, protected_host_loss_target, record_protected_host_loss,
};
pub use canaveral_domain_cluster::LeaseLedger;

/// The installation row, if the store has been initialised. Any other record
/// under the installation key is corrupt.
pub fn installation_row(reader: &dyn Reader) -> StorageResult<Option<Installation>> {
    match reader.get(&RecordKey::Subject(Subject::Installation))? {
        Some(Record::Resource(Resource::Installation(installation))) => Ok(Some(installation)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

/// Epoch committed for this installation. The original state has no epoch
/// row. Only a later recovery can establish an explicit, noninitial epoch.
pub fn installation_epoch(reader: &dyn Reader) -> StorageResult<u64> {
    match reader.get(&RecordKey::InstallationEpoch)? {
        None => Ok(INITIAL_EPOCH),
        Some(Record::InstallationEpoch(epoch)) if valid_epoch_record(epoch) => Ok(epoch),
        _ => Err(StoreError::Corrupt),
    }
}

/// The registered installation recovery key (D124), if any. Survivors read it
/// from their own applied state, without quorum.
pub fn recovery_key(reader: &dyn Reader) -> StorageResult<Option<crate::RecoveryKey>> {
    match reader.get(&RecordKey::RecoveryKey)? {
        None => Ok(None),
        Some(Record::RecoveryKey(key)) if valid_recovery_key(&key) => Ok(Some(*key)),
        _ => Err(StoreError::Corrupt),
    }
}

fn valid_recovery_key(key: &crate::RecoveryKey) -> bool {
    key.revision > 0 && crate::valid_recovery_public_key(&key.public_key)
}

fn valid_epoch_record(epoch: u64) -> bool {
    epoch > INITIAL_EPOCH && i64::try_from(epoch).is_ok()
}

/// The node row with this id. A deleted node reads as absent; any other
/// record under the node key is corrupt.
pub fn node_row(reader: &dyn Reader, id: Uuid) -> StorageResult<Option<Node>> {
    match reader.get(&RecordKey::Subject(Subject::Object(Object {
        collection: Collection::Nodes,
        id,
    })))? {
        Some(Record::Resource(Resource::Node(node))) => Ok(Some(node)),
        Some(Record::Tombstone) | None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub fn mesh_fences(reader: &dyn Reader) -> StorageResult<MeshFences> {
    match reader.get(&RecordKey::MeshFences)? {
        // Gate live reads with the same checks as snapshot installation.
        // A malformed successor must never disable recovery quarantine.
        Some(Record::MeshFences(fences)) if fences.valid() => Ok(fences),
        None => Ok(MeshFences::default()),
        _ => Err(StoreError::Corrupt),
    }
}

/// The object a key is indexed under, for the collection and object id
/// columns that [`Reader::objects`] pages through. Only object subjects are
/// indexed; every other key has no index entry.
pub fn object_index(key: &RecordKey) -> Option<Object> {
    match key {
        RecordKey::Subject(Subject::Object(object)) => Some(*object),
        _ => None,
    }
}

/// Checks one record row of a snapshot before it is installed, for the
/// installation `installation` named in the snapshot header. Returns the
/// reason the row is refused. Ordering between rows is the caller's check.
pub fn check_snapshot_row(
    key: &RecordKey,
    record: &Record,
    installation: Uuid,
) -> Result<(), &'static str> {
    if *record == Record::Pruned {
        return Err("invalid record ordering or type in snapshot");
    }
    if *key == RecordKey::Subject(Subject::Installation)
        && !matches!(record, Record::Resource(Resource::Installation(row)) if row.id == installation)
    {
        return Err("snapshot installation row does not match header");
    }
    if let Record::CapacityLedger(ledger) = record {
        check_snapshot_ledger(ledger)?;
    }
    match (key, record) {
        (RecordKey::ClientHistoryIndex(project), Record::ClientHistoryIndex(index))
            if !project.project_id.is_nil()
                && !project.organisation_id.is_nil()
                && index.valid() => {}
        (RecordKey::ClientHistoryIndex(_), _) | (_, Record::ClientHistoryIndex(_)) => {
            return Err("invalid connection history index in snapshot");
        }
        (RecordKey::ClientHistoryRow(project, id), Record::ClientHistoryRow(row))
            if *project == row.project && *id == row.id && row.valid() => {}
        (RecordKey::ClientHistoryRow(..), _) | (_, Record::ClientHistoryRow(_)) => {
            return Err("invalid connection history row in snapshot");
        }
        (RecordKey::ClientDevices(account), Record::ClientDevices(rows))
            if !account.is_nil()
                && !rows.is_empty()
                && crate::client_devices::valid_records(rows) => {}
        (RecordKey::ClientDevices(_), _) | (_, Record::ClientDevices(_)) => {
            return Err("invalid device rows in snapshot");
        }
        (RecordKey::ClientDeviceBinding(account, session), Record::ClientDeviceBinding(device))
            if !account.is_nil() && !session.is_nil() && !device.is_nil() => {}
        (RecordKey::ClientDeviceBinding(..), _) | (_, Record::ClientDeviceBinding(_)) => {
            return Err("invalid device session binding in snapshot");
        }
        (RecordKey::InstallationEpoch, Record::InstallationEpoch(epoch))
            if valid_epoch_record(*epoch) => {}
        (RecordKey::InstallationEpoch, _) | (_, Record::InstallationEpoch(_)) => {
            return Err("invalid installation epoch row in snapshot");
        }
        (RecordKey::Settings(_), Record::Settings(choices)) if choices.valid() => {}
        (RecordKey::Settings(_), _) | (_, Record::Settings(_)) => {
            return Err("invalid settings row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::SettingChanges { .. },
                id,
            })),
            Record::Resource(Resource::SettingChange(change)),
        ) if *id == change.id && change.valid() => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::SettingChanges { .. },
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::SettingChange(_))) => {
            return Err("invalid setting change row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::ProjectRoleChanges { project },
                id,
            })),
            Record::Resource(Resource::ProjectRoleChange(change)),
        ) if *project == change.project
            && *id == change.id
            && !id.is_nil()
            && change.from != change.to
            && ![change.from, change.to].contains(&Some(crate::ProjectRole::Viewer)) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::ProjectRoleChanges { .. },
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::ProjectRoleChange(_))) => {
            return Err("invalid project role change row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::ShownApps { .. },
                id,
            })),
            Record::ShownApp(app),
        ) if !id.is_nil() && app.tile.valid() => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::ShownApps { .. },
                ..
            })),
            _,
        )
        | (_, Record::ShownApp(_)) => {
            return Err("invalid shown app row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Operators,
                id,
            })),
            Record::Resource(Resource::Operator(operator)),
        ) if *id == operator.id && operator.version > 0 && operator_row_is_whole(operator) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Operators,
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::Operator(_))) => {
            return Err("invalid operator row in snapshot");
        }
        (RecordKey::SessionCutoff(_), Record::SessionCutoff(cutoff)) if cutoff.generation > 0 => {}
        (RecordKey::SessionCutoff(_), _) | (_, Record::SessionCutoff(_)) => {
            return Err("invalid session cutoff row in snapshot");
        }
        (RecordKey::RecoveryKey, Record::RecoveryKey(key)) if valid_recovery_key(key) => {}
        (RecordKey::RecoveryKey, _) | (_, Record::RecoveryKey(_)) => {
            return Err("invalid recovery key row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Databases { project },
                id,
            })),
            Record::Resource(Resource::Database(database)),
        ) if *project == database.project
            && *id == database.id
            && !id.is_nil()
            && database.version > 0
            && database.service_id.is_none_or(|id| !id.is_nil())
            && database.status.is_none()
            && database.runtime.as_ref().is_none_or(|runtime| {
                database.spec.server.is_some()
                    && !runtime.node_id.is_nil()
                    && runtime.service_id
                        == crate::database_service_id(crate::database_object(*project, *id))
            })
            && canaveral_domain_foundation::label(&database.spec.name) => {}
        // A deleted database keeps its ID reserved.
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Databases { .. },
                ..
            })),
            Record::Tombstone,
        ) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Databases { .. },
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::Database(_))) => {
            return Err("invalid database row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Models,
                id,
            })),
            Record::Resource(Resource::Model(model)),
        ) if *id == model.id && model.valid() => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Models,
                ..
            })),
            Record::Tombstone,
        ) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Models,
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::Model(_))) => {
            return Err("invalid model row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection:
                    Collection::VolumeSnapshots { project }
                    | Collection::LiveVolumeSnapshots { project },
                id,
            })),
            Record::Resource(Resource::VolumeSnapshot(snapshot)),
        ) if *project == snapshot.project
            && *id == snapshot.id
            && !id.is_nil()
            && snapshot.version > 0
            && !snapshot.node_id.is_nil()
            && !snapshot.volume.id.is_nil() => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::VolumeSnapshots { .. },
                ..
            })),
            Record::Tombstone,
        ) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection:
                    Collection::VolumeSnapshots { .. } | Collection::LiveVolumeSnapshots { .. },
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::VolumeSnapshot(_))) => {
            return Err("invalid volume snapshot row in snapshot");
        }
        (RecordKey::DatabaseName(_, name), Record::DatabaseName(id))
            if !id.is_nil() && canaveral_domain_foundation::label(name) => {}
        (RecordKey::DatabaseName(..), _) | (_, Record::DatabaseName(_)) => {
            return Err("invalid database name row in snapshot");
        }
        (RecordKey::VolumeName(_, name), Record::VolumeName(id))
            if !id.is_nil() && canaveral_domain_foundation::label(name) => {}
        (RecordKey::VolumeName(..), _) | (_, Record::VolumeName(_)) => {
            return Err("invalid volume name row in snapshot");
        }
        (
            RecordKey::DatabaseService(Object {
                collection:
                    Collection::Permanent {
                        resource_kind: crate::PermanentKind::Service,
                        ..
                    },
                id,
            }),
            Record::DatabaseServiceCount(count),
        ) if !id.is_nil() && *count > 0 => {}
        (RecordKey::DatabaseService(_), _) | (_, Record::DatabaseServiceCount(_)) => {
            return Err("invalid database binding row in snapshot");
        }
        (RecordKey::ProjectCanvas(_), Record::ProjectCanvas(canvas)) if canvas.valid() => {}
        (RecordKey::ProjectCanvas(_), _) | (_, Record::ProjectCanvas(_)) => {
            return Err("invalid project canvas row in snapshot");
        }
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Secrets { .. },
                ..
            })),
            Record::Tombstone,
        ) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Secrets { project },
                id,
            })),
            Record::Resource(Resource::Secret(secret)),
        ) if *project == secret.project
            && *id == secret.id
            && !id.is_nil()
            && secret.version > 0
            && secret.left_on.is_empty()
            && canaveral_domain_foundation::label(&secret.name) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Secrets { .. },
                ..
            })),
            _,
        )
        | (_, Record::Resource(Resource::Secret(_))) => {
            return Err("invalid secret row in snapshot");
        }
        (
            RecordKey::SecretValue(Object {
                collection: Collection::Secrets { .. },
                id,
            }),
            Record::SecretValue { revision, .. },
        ) if !id.is_nil() && *revision > 0 => {}
        (RecordKey::SecretName(_, name), Record::SecretName(id))
            if !id.is_nil() && canaveral_domain_foundation::label(name) => {}
        (
            RecordKey::SecretDeliveries(Object {
                collection: Collection::Secrets { .. },
                id,
            }),
            Record::SecretDeliveries(nodes),
        ) if !id.is_nil()
            && !nodes.is_empty()
            && nodes.iter().all(|(node, received)| {
                !node.is_nil()
                    && !received.is_empty()
                    && received
                        .iter()
                        .all(|(incarnation, revision)| *incarnation > 0 && *revision > 0)
            }) => {}
        (RecordKey::SecretCount(_), Record::SecretCount(count))
            if (1..=crate::MAX_PROJECT_SECRETS).contains(count) => {}
        (RecordKey::SecretsKey, Record::SecretsKey(_)) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::OwnImages { .. },
                ..
            })),
            Record::Tombstone,
        ) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::OwnImages { project },
                id,
            })),
            Record::Resource(Resource::OwnImage(image)),
        ) if *project == image.project
            && *id == image.id
            && !id.is_nil()
            && image.version == 1
            && image.spec.valid() => {}
        (RecordKey::OwnImageCount(_), Record::OwnImageCount(count))
            if (1..=crate::MAX_OWN_IMAGES).contains(count) => {}
        (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::OwnImages { .. },
                ..
            }))
            | RecordKey::OwnImageCount(_),
            _,
        )
        | (_, Record::Resource(Resource::OwnImage(_)) | Record::OwnImageCount(_)) => {
            return Err("invalid system image row in snapshot");
        }
        (RecordKey::SecretsKeyChange, Record::SecretsKeyChange(rotation)) if rotation.valid() => {}
        (
            RecordKey::SecretValue(_)
            | RecordKey::SecretName(..)
            | RecordKey::SecretDeliveries(_)
            | RecordKey::SecretCount(_)
            | RecordKey::SecretsKey
            | RecordKey::SecretsKeyChange,
            _,
        )
        | (
            _,
            Record::SecretValue { .. }
            | Record::SecretName(_)
            | Record::SecretDeliveries(_)
            | Record::SecretCount(_)
            | Record::SecretsKey(_)
            | Record::SecretsKeyChange(_),
        ) => {
            return Err("invalid secret custody row in snapshot");
        }
        (RecordKey::MeshFences, Record::MeshFences(fences)) if fences.valid() => {}
        (RecordKey::MeshFences, _) | (_, Record::MeshFences(_)) => {
            return Err("invalid mesh fencing row in snapshot");
        }
        _ => {}
    }
    Ok(())
}

/// An active operator has an account; an open invitation has none yet.
fn operator_row_is_whole(operator: &crate::Operator) -> bool {
    match operator.state {
        crate::OperatorState::Invited => operator.account_id.is_none(),
        crate::OperatorState::Active => operator.account_id.is_some(),
        crate::OperatorState::Removed => operator.removed_at.is_some(),
    }
}

/// Cluster owns the ledger rules ([`CapacityLedger::check_stored`]); this only
/// names the refusal for a snapshot.
fn check_snapshot_ledger(ledger: &CapacityLedger) -> Result<(), &'static str> {
    ledger.check_stored().map_err(|fault| match fault {
        StoredLedgerFault::InvalidReservation => "snapshot ledger holds an invalid reservation",
        StoredLedgerFault::OverLimit => "snapshot ledger exceeds the node reservation limit",
    })
}

/// The fence queue position whose release maintenance refused, if one is
/// recorded. It is a local diagnostic and grants no authority.
pub fn ingress_fence_maintenance_issue(reader: &dyn Reader) -> StorageResult<Option<Version>> {
    match reader.get(&RecordKey::IngressFenceMaintenanceIssue)? {
        None => Ok(None),
        Some(Record::ExecutionRevision(position)) => Ok(Some(position)),
        _ => Err(StoreError::Corrupt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_NODE_RESERVATIONS;
    use crate::store::MemoryTransaction;
    use crate::{
        Bucket, HostPlatform, HostRole, NodeInventory, ReservationRequest, Resources, WorkloadKind,
    };

    fn installation(id: Uuid) -> Installation {
        Installation {
            id,
            name: "Test installation".into(),
            created_at: 1,
            version: 1,
        }
    }

    fn node(id: Uuid) -> Node {
        Node {
            id,
            name: "Test node".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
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
            },
            cluster: Box::default(),
        }
    }

    fn node_key(id: Uuid) -> RecordKey {
        RecordKey::Subject(Subject::Object(Object {
            collection: Collection::Nodes,
            id,
        }))
    }

    fn ledger(ordinary: usize, claims: usize) -> CapacityLedger {
        let mut ledger = CapacityLedger::default();
        for index in 0..ordinary + claims {
            let workload_id = Uuid::from_u128(index as u128 + 1);
            ledger.reservations.insert(
                workload_id,
                ReservationRequest {
                    workload_id,
                    organisation_id: None,
                    workload_kind: WorkloadKind::General,
                    preemptible: false,
                    bucket: Bucket::Permanent,
                    architecture: "aarch64".into(),
                    role: HostRole::Vm,
                    resources: Resources {
                        cpu_millicores: 1,
                        ..Resources::default()
                    },
                    borrowed: Resources::default(),
                    failover: index >= ordinary,
                },
            );
        }
        ledger
    }

    #[test]
    fn persistence_installation_row_reads_the_installation_or_refuses_corruption() {
        let id = Uuid::from_u128(1);
        let mut tx = MemoryTransaction::default();
        assert_eq!(installation_row(&tx).unwrap(), None);

        tx.put(
            RecordKey::Subject(Subject::Installation),
            Record::Resource(Resource::Installation(installation(id))),
        )
        .unwrap();
        assert_eq!(installation_row(&tx).unwrap(), Some(installation(id)));

        for corrupt in [
            Record::Tombstone,
            Record::Resource(Resource::Node(node(id))),
        ] {
            tx.put(RecordKey::Subject(Subject::Installation), corrupt)
                .unwrap();
            assert_eq!(installation_row(&tx), Err(StoreError::Corrupt));
        }
    }

    #[test]
    fn persistence_node_row_matches_the_store_node_read() {
        let id = Uuid::from_u128(7);
        let mut tx = MemoryTransaction::default();
        assert_eq!(node_row(&tx, id).unwrap(), None);

        tx.put(node_key(id), Record::Resource(Resource::Node(node(id))))
            .unwrap();
        assert_eq!(node_row(&tx, id).unwrap(), Some(node(id)));
        assert_eq!(node_row(&tx, Uuid::from_u128(8)).unwrap(), None);

        tx.put(node_key(id), Record::Tombstone).unwrap();
        assert_eq!(node_row(&tx, id).unwrap(), None);

        tx.put(
            node_key(id),
            Record::Resource(Resource::Installation(installation(id))),
        )
        .unwrap();
        assert_eq!(node_row(&tx, id), Err(StoreError::Corrupt));
    }

    #[test]
    fn persistence_object_index_covers_object_subjects_only() {
        let object = Object {
            collection: Collection::Nodes,
            id: Uuid::from_u128(3),
        };
        assert_eq!(
            object_index(&RecordKey::Subject(Subject::Object(object))),
            Some(object)
        );
        for key in [
            RecordKey::Subject(Subject::Installation),
            RecordKey::IngressFenceMaintenanceIssue,
            RecordKey::CapacityLedger(object.id),
            RecordKey::Maintenance,
        ] {
            assert_eq!(object_index(&key), None, "{key:?}");
        }

        // The index agrees with the rows a reader pages through.
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Object(object)),
            Record::Resource(Resource::Node(node(object.id))),
        )
        .unwrap();
        tx.put(
            RecordKey::CapacityLedger(object.id),
            Record::CapacityLedger(CapacityLedger::default()),
        )
        .unwrap();
        let listed: Vec<Object> = tx
            .objects(Collection::Nodes, None, 10)
            .unwrap()
            .into_iter()
            .map(|(object, _)| object)
            .collect();
        let indexed: Vec<Object> = tx.rows().keys().filter_map(object_index).collect();
        assert_eq!(listed, indexed);
    }

    #[test]
    fn persistence_snapshot_row_checks_keep_the_store_reasons() {
        let id = Uuid::from_u128(1);
        let installation_key = RecordKey::Subject(Subject::Installation);
        assert_eq!(
            check_snapshot_row(
                &installation_key,
                &Record::Resource(Resource::Installation(installation(id))),
                id,
            ),
            Ok(())
        );
        for row in [
            Record::Resource(Resource::Installation(installation(Uuid::from_u128(2)))),
            Record::Tombstone,
        ] {
            assert_eq!(
                check_snapshot_row(&installation_key, &row, id),
                Err("snapshot installation row does not match header")
            );
        }
        assert_eq!(
            check_snapshot_row(&node_key(id), &Record::Pruned, id),
            Err("invalid record ordering or type in snapshot")
        );
        assert_eq!(
            check_snapshot_row(
                &node_key(id),
                &Record::Resource(Resource::Node(node(id))),
                id
            ),
            Ok(())
        );

        let ledger_key = RecordKey::CapacityLedger(id);
        // Failover claims do not count against the limit.
        assert_eq!(
            check_snapshot_row(
                &ledger_key,
                &Record::CapacityLedger(ledger(MAX_NODE_RESERVATIONS, 2)),
                id
            ),
            Ok(())
        );
        assert_eq!(
            check_snapshot_row(
                &ledger_key,
                &Record::CapacityLedger(ledger(MAX_NODE_RESERVATIONS + 1, 0)),
                id
            ),
            Err("snapshot ledger exceeds the node reservation limit")
        );
        // An ordinary reservation marked as a failover claim does not escape
        // the count.
        let mut relabelled = ledger(MAX_NODE_RESERVATIONS, 0);
        let mut environment = relabelled.reservations.pop_last().unwrap().1;
        environment.bucket = Bucket::Ephemeral;
        environment.failover = true;
        relabelled
            .reservations
            .insert(environment.workload_id, environment);
        assert_eq!(
            check_snapshot_row(&ledger_key, &Record::CapacityLedger(relabelled), id),
            Err("snapshot ledger holds an invalid reservation")
        );
        // A reservation filed under another workload's id is refused too.
        let mut misfiled = ledger(1, 0);
        let reservation = misfiled.reservations.pop_last().unwrap().1;
        misfiled
            .reservations
            .insert(Uuid::from_u128(99), reservation);
        assert_eq!(
            check_snapshot_row(&ledger_key, &Record::CapacityLedger(misfiled), id),
            Err("snapshot ledger holds an invalid reservation")
        );
    }

    #[test]
    fn persistence_ingress_fence_maintenance_issue_reads_none_and_some() {
        let mut tx = MemoryTransaction::default();
        assert_eq!(ingress_fence_maintenance_issue(&tx).unwrap(), None);

        tx.put(
            RecordKey::IngressFenceMaintenanceIssue,
            Record::ExecutionRevision(12),
        )
        .unwrap();
        assert_eq!(ingress_fence_maintenance_issue(&tx).unwrap(), Some(12));

        tx.put(RecordKey::IngressFenceMaintenanceIssue, Record::Tombstone)
            .unwrap();
        assert_eq!(
            ingress_fence_maintenance_issue(&tx),
            Err(StoreError::Corrupt)
        );
    }

    /// The stored bytes of one key per family. Sealing a key's payload in a
    /// newtype must not change them: they are SQLite primary keys, snapshot
    /// rows and replayed records.
    #[test]
    fn record_key_encoding_is_stable() {
        use crate::cluster_records::protected::records::testing as sealed;
        let one = Uuid::from_u128(1);
        let two = Uuid::from_u128(2);
        let project = crate::ProjectScope {
            organisation_id: one,
            project_id: two,
        };
        let cases = [
            (RecordKey::HostnameLimits, r#"{"kind":"hostname_limits"}"#),
            (
                sealed::contact_key(one),
                r#"{"kind":"host_contact","value":"00000000-0000-0000-0000-000000000001"}"#,
            ),
            (
                sealed::admission_key(two),
                r#"{"kind":"lease_admission","value":"00000000-0000-0000-0000-000000000002"}"#,
            ),
            (
                sealed::permit_key(7),
                r#"{"kind":"lease_permit","value":7}"#,
            ),
            (
                RecordKey::PermanentFence(crate::NodeActor {
                    node_id: one,
                    incarnation: 3,
                }),
                r#"{"kind":"permanent_fence","value":{"nodeId":"00000000-0000-0000-0000-000000000001","incarnation":3}}"#,
            ),
            (
                RecordKey::Receipt(ReceiptKey {
                    principal: ReceiptPrincipal::Internal,
                    method: "PUT".into(),
                    path: "/x".into(),
                    operation_id: two,
                }),
                r#"{"kind":"receipt","value":{"principal":{"kind":"internal"},"method":"PUT","path":"/x","operationId":"00000000-0000-0000-0000-000000000002"}}"#,
            ),
            (
                RecordKey::Subject(Subject::Installation),
                r#"{"kind":"subject","value":{"kind":"installation"}}"#,
            ),
            (
                RecordKey::Subject(Subject::Object(Object {
                    collection: Collection::Nodes,
                    id: one,
                })),
                r#"{"kind":"subject","value":{"kind":"object","value":{"collection":{"kind":"nodes"},"id":"00000000-0000-0000-0000-000000000001"}}}"#,
            ),
            (
                RecordKey::EphemeralShapeId {
                    project,
                    fit: "a".into(),
                },
                r#"{"kind":"ephemeral_shape_id","value":{"project":{"organisationId":"00000000-0000-0000-0000-000000000001","projectId":"00000000-0000-0000-0000-000000000002"},"fit":"a"}}"#,
            ),
        ];
        for (key, expected) in cases {
            assert_eq!(serde_json::to_string(&key).unwrap(), expected);
            assert_eq!(serde_json::from_str::<RecordKey>(expected).unwrap(), key);
        }
    }
}
