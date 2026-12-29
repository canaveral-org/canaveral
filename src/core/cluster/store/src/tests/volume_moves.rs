//! The stored record of a volume's move to another node.

use super::*;
use canaveral_domain::persistence::Transaction;
use canaveral_domain::{
    volume_engine_id, volume_object, NodeActor, VolumeCopy, VolumeMove, VolumeMoveFirstCopy,
    VolumeMovePhase, VolumeMoveProof, VolumeMoveStatus,
};

/// The record is all that knows of the second copy and of the pause in which
/// no writer may start. A member that joins from a snapshot must have it.
#[tokio::test]
async fn a_volume_move_survives_snapshot_install_and_restart() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let source = create(&path).await;
    let marker = source.marker();
    let node = |id| NodeActor {
        node_id: Uuid::from_u128(id),
        incarnation: 1,
    };
    let (from, to, id) = (node(1), node(2), Uuid::from_u128(3));
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(4),
        project_id: Uuid::from_u128(5),
    };
    let object = volume_object(project, Uuid::from_u128(6));
    let digest = Fingerprint::of(b"content");
    let record = Record::VolumeMove(Box::new(VolumeMove {
        object,
        from,
        to,
        status: VolumeMoveStatus {
            id,
            from_node_id: from.node_id,
            to_node_id: to.node_id,
            phase: VolumeMovePhase::Finishing,
            moved: false,
            failure: None,
            waiting: None,
            first_copy: Some(VolumeMoveFirstCopy {
                sent_bytes: 1 << 30,
                seconds: 20,
            }),
            downtime_seconds: 50,
            keep_seconds: 60,
            remove_at: None,
        },
        other: Some(VolumeCopy {
            id: Uuid::from_u128(8),
            node: to,
            reserved_bytes: 1 << 30,
            engine_id: Some(Uuid::from_u128(9)),
            engine_generation: 2,
            engine_consumer: Uuid::from_u128(10),
            provision_started: true,
            provisioned: true,
            ownership_uncertain: false,
            refusal: None,
            stale: false,
            answered_epoch: Some(1),
            observed_bytes: Some(1 << 30),
            observed_sequence: 4,
            epoch: 1,
            attachment: None,
            dispatch: None,
            no_room: false,
        }),
        access: Some(digest),
        sent: Some(VolumeMoveProof { epoch: 3, digest }),
        received: None,
        failures: 1,
        given_up: true,
    }));
    let key = RecordKey::Subject(Subject::Object(Object {
        collection: Collection::VolumeMoves,
        id: volume_engine_id(object),
    }));
    source
        .database
        .run({
            let (key, record) = (key.clone(), record.clone());
            move |handle| Rows::new(&handle.connection, None).put(key, record)
        })
        .await
        .unwrap();

    assert_snapshot_restores(&source, [key.clone()]).await;
    source.shutdown().await.unwrap();
    let reopened = SqliteStore::open(&path, marker).await.unwrap();
    let kept = reopened.database.snapshot(move |rows| rows.get(&key)).await;
    assert_eq!(kept.unwrap(), Some(record));
    reopened.shutdown().await.unwrap();
}
