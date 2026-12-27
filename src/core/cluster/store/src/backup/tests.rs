use super::*;
use crate::{
    raft::Member,
    replication::{
        MemoryNetwork, PeerIdentity, ReplicationOptions, TokioClock, TrustCheckpointArchive,
    },
    tests::{bootstrap, edit, read_installation, recovery_key},
    OpenOptions,
};
use canaveral_domain::persistence::{Reader as _, Record, RecordKey};
use canaveral_domain::{Applied, Outcome, PublicControlCa, Resource, Store as _};
use rcgen::SigningKey as _;
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

/// The one control node of a cluster that workers can join.
struct Control {
    directory: tempfile::TempDir,
    marker: StoreMarker,
    /// Without one, a test can add members outside the managed path.
    ca: Option<rcgen::KeyPair>,
}

impl Control {
    async fn start() -> (Self, SqliteStore) {
        let ca = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        Self::start_with(Some(ca)).await
    }

    async fn start_with(ca: Option<rcgen::KeyPair>) -> (Self, SqliteStore) {
        let directory = tempfile::tempdir().unwrap();
        let identity = OpenOptions {
            installation_id: Some(Uuid::from_u128(10)),
            node_id: Some(Uuid::from_u128(1)),
        };
        let marker = StoreMarker {
            installation_id: identity.installation_id.unwrap(),
            node_id: identity.node_id.unwrap(),
            epoch: canaveral_domain::INITIAL_EPOCH,
        };
        let control = Self {
            directory,
            marker,
            ca,
        };
        let store =
            SqliteStore::create_replicated(control.path("lost"), identity, control.options())
                .await
                .unwrap();
        bootstrap(&store).await;
        (control, store)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(format!("{name}.sqlite3"))
    }

    fn options(&self) -> ReplicationOptions {
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let identity = PeerIdentity::from_marker(self.marker, 1);
        let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
        if let Some(key) = &self.ca {
            let mut params = rcgen::CertificateParams::default();
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            let ca = params.self_signed(key).unwrap();
            options.bootstrap_ca = Some(PublicControlCa::from_der(ca.der()).unwrap());
            options.bootstrap_leaf_spki = Some(rcgen::PublicKeyData::subject_public_key_info(key));
        }
        options
    }

    async fn open(&self, name: &str) -> SqliteStore {
        SqliteStore::open_replicated(self.path(name), self.marker, self.options())
            .await
            .unwrap()
    }
}

async fn register_key(store: &SqliteStore) -> [u8; 32] {
    let key = recovery_key::key_pair(7);
    let registered = store.propose(recovery_key::register(500, &key)).await;
    assert_eq!(registered.unwrap(), Outcome::V1(Applied::Empty));
    key.verifying_key().to_bytes()
}

async fn rename(store: &SqliteStore, seq: u64) {
    let renamed = store.propose(edit(seq)).await.unwrap();
    assert!(
        matches!(
            renamed,
            Outcome::V1(Applied::Resource(Resource::Installation(_)))
        ),
        "{renamed:?}"
    );
}

/// The last applied position, the term and the bounds of the change window.
async fn numbers(store: &SqliteStore) -> (LogPosition, u64, (u64, u64)) {
    store
        .database
        .run(|handle| {
            let db = &handle.connection;
            let applied = raft::last_applied(db)?.unwrap();
            let vote: Vote = raft_state(db, raft::VOTE)?.unwrap();
            let bounds = db
                .query_row("SELECT floor, latest FROM change_bounds", [], |row| {
                    Ok((
                        u64::try_from(row.get::<_, i64>(0)?).unwrap(),
                        u64::try_from(row.get::<_, i64>(1)?).unwrap(),
                    ))
                })
                .map_err(sql_error)?;
            Ok((
                LogPosition::from_log_id(&applied),
                vote.leader_id().term(),
                bounds,
            ))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_restored_node_continues_past_everything_the_lost_one_did() {
    let (control, lost) = Control::start().await;
    let recipient = register_key(&lost).await;
    rename(&lost, 1).await;
    let backed_up = read_installation(&lost).await.value;
    let image = control.path("image");
    let described = lost.write_backup_image(image.clone()).await.unwrap();
    assert_eq!(described, lost.backup_preview().await.unwrap());
    assert_eq!(described.identity, control.marker);
    assert_eq!(described.recovery_public_key, recipient);

    // The lost node carries on after the backup.
    rename(&lost, 2).await;
    rename(&lost, 3).await;
    let (lost_applied, lost_term, (_, lost_cursor)) = numbers(&lost).await;
    assert!(lost_applied.index > described.applied.index);
    lost.shutdown().await.unwrap();

    let restored = restore_backup_image(image.clone(), control.marker, 60)
        .await
        .unwrap();
    assert_eq!(restored.identity, control.marker);
    assert!(restored.roster.index > lost_applied.index + 60 * NUMBERS_PER_SECOND);

    let store = control.open("image").await;
    let permits = store
        .database
        .snapshot(|rows| rows.get(&RecordKey::PermanentPermitSequence))
        .await
        .unwrap();
    assert!(
        matches!(permits, Some(Record::ExecutionRevision(last)) if last >= NUMBER_MARGIN),
        "{permits:?}"
    );
    // What was backed up is there, and what came after it is not.
    assert_eq!(read_installation(&store).await.value, backed_up);
    rename(&store, 2).await;
    let (applied, term, (floor, latest)) = numbers(&store).await;
    assert!(applied.index > restored.roster.index);
    assert!(term > lost_term);
    assert!(floor > lost_cursor && latest > floor);

    // The node's own CA vouches for the step from the roster of the backup, so
    // a worker that trusts that roster follows.
    let evidence = store
        .committed_trust_evidence(restored.roster)
        .await
        .unwrap();
    let predecessor = evidence.predecessor.as_ref().unwrap();
    assert_eq!(predecessor.revision.unwrap().index, described.roster.index);
    let message = evidence
        .checkpoint_bytes(evidence.predecessor_digest())
        .unwrap();
    store
        .archive_trust_checkpoint(TrustCheckpointArchive {
            position: restored.roster,
            signatures: [(
                control.marker.node_id,
                control.ca.as_ref().unwrap().sign(&message).unwrap(),
            )]
            .into(),
        })
        .await
        .unwrap();

    // The restored node can be backed up and restored in turn.
    let second = control.path("second");
    let again = store.write_backup_image(second.clone()).await.unwrap();
    assert_eq!(again.roster, restored.roster);
    store.shutdown().await.unwrap();
    let next = restore_backup_image(second, control.marker, 0)
        .await
        .unwrap();
    assert!(next.roster.index > applied.index);
    let store = control.open("second").await;
    rename(&store, 3).await;
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_image_holds_applied_state_only() {
    let (control, store) = Control::start().await;
    register_key(&store).await;
    let image = control.path("image");
    store.write_backup_image(image.clone()).await.unwrap();
    // Never over another file, which could be a store.
    assert!(store.write_backup_image(image.clone()).await.is_err());
    store.shutdown().await.unwrap();
    let db = Connection::open(&image).unwrap();
    for table in ["raft_log", "snapshot_chunks"] {
        let rows: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&image).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn a_restored_node_can_hand_its_state_to_another() {
    let (control, store) = Control::start_with(None).await;
    register_key(&store).await;
    let image = control.path("image");
    store.write_backup_image(image.clone()).await.unwrap();
    store.shutdown().await.unwrap();
    restore_backup_image(image, control.marker, 60)
        .await
        .unwrap();
    let store = control.open("image").await;
    // Changes after the restore: the retained window must stay whole.
    rename(&store, 1).await;
    rename(&store, 2).await;
    let member = StoreMarker {
        node_id: Uuid::from_u128(2),
        ..control.marker
    };
    store
        .raft
        .add_learner(member.node_id, Member::new(member.node_id), false)
        .await
        .unwrap();
    let snapshot = crate::snapshot::build(&store.database).await.unwrap();
    let empty = tempfile::tempdir().unwrap();
    let receiver = SqliteStore::create_empty_member(empty.path().join("store.db"), member)
        .await
        .unwrap();
    crate::snapshot::install(&receiver.database, snapshot.meta, snapshot.snapshot)
        .await
        .unwrap();
    assert_eq!(
        receiver.health().await.unwrap().last_applied,
        store.health().await.unwrap().last_applied
    );
    receiver.shutdown().await.unwrap();
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_a_single_control_node_with_a_recovery_key_is_backed_up() {
    let (control, store) = Control::start_with(None).await;
    let image = control.path("image");
    assert_eq!(
        store.write_backup_image(image.clone()).await,
        Err(BackupError::RecoveryKeyUnregistered)
    );
    register_key(&store).await;
    let backed_up = store.write_backup_image(image.clone()).await.unwrap();

    // Another control node may hold newer state, also as a learner.
    let other = Uuid::from_u128(2);
    store
        .raft
        .add_learner(other, Member::new(other), false)
        .await
        .unwrap();
    assert_eq!(
        store.backup_preview().await,
        Err(BackupError::SeveralControlNodes)
    );
    let refused = control.path("refused");
    assert_eq!(
        store.write_backup_image(refused.clone()).await,
        Err(BackupError::SeveralControlNodes)
    );
    assert!(!refused.exists());
    store.shutdown().await.unwrap();

    // An image of several voters is refused at the restore too.
    let db = Connection::open(&image).unwrap();
    let roster: Membership = raft_state(&db, raft::MEMBERSHIP).unwrap().unwrap();
    let voters = BTreeSet::from([control.marker.node_id, other]);
    let nodes: std::collections::BTreeMap<_, _> =
        voters.iter().map(|id| (*id, Member::new(*id))).collect();
    save_raft_state(
        &db,
        raft::MEMBERSHIP,
        &Membership::new(
            *roster.log_id(),
            openraft::Membership::new(vec![voters], nodes).unwrap(),
        ),
    )
    .unwrap();
    drop(db);
    assert_eq!(
        restore_backup_image(image.clone(), control.marker, 0).await,
        Err(BackupError::SeveralControlNodes)
    );
    // It changed nothing.
    let applied = raft::last_applied(&Connection::open(&image).unwrap()).unwrap();
    assert_eq!(
        LogPosition::from_log_id(&applied.unwrap()),
        backed_up.applied
    );
}

#[tokio::test]
async fn a_restore_checks_whose_state_it_is() {
    let (control, store) = Control::start().await;
    register_key(&store).await;
    let image = control.path("image");
    store.write_backup_image(image.clone()).await.unwrap();
    store.shutdown().await.unwrap();
    let stranger = StoreMarker {
        installation_id: Uuid::from_u128(11),
        ..control.marker
    };
    assert!(matches!(
        restore_backup_image(image.clone(), stranger, 0).await,
        Err(BackupError::Open(_))
    ));
    // A clock that is far off must not use up the numbers.
    assert_eq!(
        restore_backup_image(image, control.marker, u64::MAX / 2).await,
        Err(BackupError::Storage(StoreError::Corrupt))
    );
}
