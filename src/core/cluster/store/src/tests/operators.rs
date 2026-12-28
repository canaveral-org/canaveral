//! Operator accounts and password changes across a restart, a lost cache of
//! applied rows and a snapshot.

use super::project_roles::{copy_closed, keep_only_the_log, set_schema};
use super::*;
use canaveral_domain::{OperatorState, SetupGrant};

fn mark(value: u8) -> Verifier {
    serde_json::from_value(serde_json::to_value([value; 32]).unwrap()).unwrap()
}

async fn accept(store: &SqliteStore, command: Command) -> Applied {
    let Outcome::V1(applied) = store.propose(command).await.unwrap();
    assert!(
        !matches!(applied, Applied::Rejected(_)),
        "refused: {applied:?}"
    );
    applied
}

fn change_password(seq: u64, checked_version: u64) -> Command {
    command(
        operator(),
        seq,
        None,
        Mutation::ChangePassword {
            checked_version,
            password: serde_json::from_value(serde_json::json!("$argon2id$changed")).unwrap(),
        },
    )
}

#[tokio::test]
async fn operator_accounts_survive_a_restart_and_a_snapshot() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let seat = Uuid::from_u128(860);
    let setup = SetupGrant {
        id: seat,
        verifier: mark(86),
        expires_at: AT + 100,
    };
    let invite = Mutation::InviteOperator {
        operator_id: seat,
        setup,
        note: None,
    };
    accept(&store, command(operator(), 8600, None, invite)).await;
    redeem(&store, mark(86)).await;
    accept(&store, sign_in_command(200)).await;
    accept(&store, change_password(8601, 1)).await;
    let expected = committed_rows(&store).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, marker).await.unwrap();
    assert_eq!(committed_rows(&store).await, expected);
    let query = |actor| Query {
        actor,
        at: AT,
        kind: QueryKind::List {
            collection: Collection::Operators,
            after: None,
            limit: 50,
        },
    };
    let View::Page(page) = store.read(query(operator())).await.unwrap().unwrap().value else {
        panic!("no operators");
    };
    assert!(page.items.iter().all(|item| matches!(
        item,
        Resource::Operator(operator) if operator.state == OperatorState::Active
    )));
    assert_eq!(page.items.len(), 2);
    // The other session of the first operator ended with the change.
    assert!(matches!(
        store.read(query(Actor::Session(mark(200)))).await.unwrap(),
        Err(ErrorCode::Unauthenticated)
    ));
    assert_snapshot_restores(
        &store,
        [
            RecordKey::SessionCutoff(operator_id()),
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Operators,
                id: seat,
            })),
        ],
    )
    .await;
    store.shutdown().await.unwrap();
}

/// Sign-ins logged by the version before give the same rows here, so voters
/// that apply them on either version agree.
#[tokio::test]
async fn an_earlier_sign_in_replays_to_the_same_row() {
    let dir = tempdir().unwrap();
    let kept = dir.path().join("store.db");
    let lost = dir.path().join("lost.db");
    let store = create(&kept).await;
    bootstrap(&store).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&kept, &lost);

    let store = SqliteStore::open(&kept, marker).await.unwrap();
    accept(&store, sign_in_command(200)).await;
    let row = store
        .database
        .snapshot(|rows| rows.get(&RecordKey::Session(mark(200))))
        .await
        .unwrap()
        .unwrap();
    let row = serde_json::to_value(row).unwrap();
    assert!(row["value"].get("generation").is_none(), "{row}");
    let expected = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&lost, &kept);
    set_schema(
        &lost,
        crate::format::before_operator_accounts::SCHEMA_VERSION,
    );
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, expected);
    accept(&store, change_password(8601, 1)).await;
    store.shutdown().await.unwrap();
}
