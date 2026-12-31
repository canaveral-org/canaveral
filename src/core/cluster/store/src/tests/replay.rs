//! First-release replay and format goldens for the SQLite store.
//!
//! The journal and its transcript come from
//! `canaveral_domain::testing::journal`; the memory store records the
//! transcript golden. The record, snapshot and Raft log goldens beside this
//! file are this store's persistent formats for that journal. The
//! first-release goldens are frozen at v0.10.0-rc.1. The recovery-format
//! snapshot records the expected result of upgrading the frozen image.

use super::*;
use crate::{SnapshotLimits, raft::Payload, snapshot};
use canaveral_domain::testing::journal::{
    self, Transcript, check_golden, first_release_journal, load_transcript,
    read_first_release_state, record_transcript, replay_first_release_journal,
};
use std::io::{Read, Seek};

/// Formats recorded by the frozen first-release goldens.
const SCHEMA: u32 = 50;
const RAFT: u32 = 47;
const SNAPSHOT: &str = "CNVSNP42";

/// The first-release snapshot must stay small enough to review and to keep
/// in the repository.
const SNAPSHOT_LIMIT: usize = 256 * 1024;

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests")
        .join(name)
}

fn options() -> OpenOptions {
    OpenOptions {
        installation_id: Some(journal::INSTALLATION_ID),
        node_id: Some(journal::NODE_ID),
    }
}

/// Logs commands as the first release did, without the project rule that
/// entries name from schema 58 on. The log and snapshot goldens depend on it:
/// a snapshot holds the digest of its last entry.
struct FirstRelease<'a>(&'a SqliteStore);

impl Store for FirstRelease<'_> {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.0.ephemeral_clock_available().await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.0
            .raft
            .client_write(project_roles::earlier_entry(command))
            .await
            .map_err(|_| StoreError::Unavailable)?
            .data
            .ok_or(StoreError::Corrupt)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.0.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.0.changes(scope, cursor).await
    }
}

/// A store created with the journal's identity and the whole journal
/// applied, with the transcript it recorded.
async fn first_release_store(path: &Path) -> (SqliteStore, Transcript) {
    let store = SqliteStore::create(path, options()).await.unwrap();
    let transcript = record_transcript(&FirstRelease(&store), &first_release_journal()).await;
    (store, transcript)
}

async fn change_bounds(store: &SqliteStore) -> (Cursor, Cursor) {
    store
        .database
        .snapshot(|rows| rows.change_bounds())
        .await
        .unwrap()
}

#[test]
fn golden_formats_are_the_first_release_formats() {
    assert_eq!(crate::format::SCHEMA_VERSION, SCHEMA + 53);
    assert_eq!(crate::format::RAFT_FORMAT, RAFT);
    assert_eq!(crate::format::SNAPSHOT_FORMAT, "CNVSNP91");
    assert_eq!(crate::format::FRAME_MAGIC, b"CNVV");
    assert_eq!(crate::format::ALPN, b"canaveral-store/79");
    assert_eq!(
        crate::format::VM_DISPATCH_ALPN,
        b"canaveral-store/79-vm-dispatch"
    );
}

/// The SQLite store reaches the memory store's transcript, keeps its state
/// across a restart, and answers every re-proposed command with the golden
/// replay outcome without appending a change.
#[tokio::test]
async fn sqlite_store_matches_the_first_release_transcript_across_restart() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let golden = load_transcript();
    let (store, transcript) = first_release_store(&path).await;
    assert_eq!(transcript, golden);
    let bounds = change_bounds(&store).await;
    store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, options()).await.unwrap();
    assert_eq!(change_bounds(&store).await, bounds);
    assert_eq!(read_first_release_state(&store).await, golden.state);
    let journal = first_release_journal();
    let replays = replay_first_release_journal(&store, &journal).await;
    for (index, (replay, expected)) in replays.iter().zip(&golden.replays).enumerate() {
        assert_eq!(replay, expected, "step {index} replay after restart");
    }
    assert_eq!(replays.len(), golden.replays.len());
    assert_eq!(change_bounds(&store).await, bounds);
    assert_eq!(read_first_release_state(&store).await, golden.state);
    store.shutdown().await.unwrap();
}

/// The change bounds, then the records table sorted by line and the changes
/// table in cursor order, one JSON line per row carrying the stored
/// encodings verbatim.
async fn table_lines(store: &SqliteStore) -> Vec<u8> {
    let lines = store
        .database
        .run(|handle| {
            let mut records_lines = Vec::new();
            let mut records = handle
                .connection
                .prepare("SELECT key, data FROM records")
                .map_err(database::sql_error)?;
            let mut rows = records.query([]).map_err(database::sql_error)?;
            while let Some(row) = rows.next().map_err(database::sql_error)? {
                let key: Vec<u8> = row.get(0).map_err(database::sql_error)?;
                let data: Vec<u8> = row.get(1).map_err(database::sql_error)?;
                database::decode::<RecordKey>(&key)?;
                database::decode::<Record>(&data)?;
                let mut line = br#"{"table":"records","key":"#.to_vec();
                line.extend_from_slice(&key);
                line.extend_from_slice(br#","value":"#);
                line.extend_from_slice(&data);
                line.push(b'}');
                records_lines.push(line);
            }
            records_lines.sort();
            let mut change_lines = Vec::new();
            let mut changes = handle
                .connection
                .prepare("SELECT cursor, data FROM changes ORDER BY cursor")
                .map_err(database::sql_error)?;
            let mut rows = changes.query([]).map_err(database::sql_error)?;
            while let Some(row) = rows.next().map_err(database::sql_error)? {
                let cursor: i64 = row.get(0).map_err(database::sql_error)?;
                let data: Vec<u8> = row.get(1).map_err(database::sql_error)?;
                database::decode::<canaveral_domain::ChangeRecord>(&data)?;
                let mut line =
                    format!(r#"{{"table":"changes","cursor":{cursor},"value":"#).into_bytes();
                line.extend_from_slice(&data);
                line.push(b'}');
                change_lines.push(line);
            }
            let (floor, latest): (i64, i64) = handle
                .connection
                .query_row(
                    "SELECT floor, latest FROM change_bounds WHERE singleton = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(database::sql_error)?;
            let mut out = vec![
                format!(r#"{{"table":"change_bounds","floor":{floor},"latest":{latest}}}"#)
                    .into_bytes(),
            ];
            out.extend(records_lines);
            out.extend(change_lines);
            Ok(out)
        })
        .await
        .unwrap();
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    out
}

#[tokio::test]
async fn first_release_records_are_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let lines = table_lines(&store).await;
    for line in lines
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        serde_json::from_slice::<serde_json::Value>(line).expect("each row is a JSON line");
    }
    check_golden(&golden("first-release-records.jsonl"), &lines);
    store.shutdown().await.unwrap();
}

// CRC-64/ECMA-182, as the snapshot footer computes it, so a test can build
// an image whose only defect is the one under test.
fn crc64(bytes: &[u8]) -> u64 {
    let mut crc = 0_u64;
    for byte in bytes {
        let mut value = u64::from((crc >> 56) as u8 ^ byte);
        value <<= 56;
        for _ in 0..8 {
            value = if value >> 63 != 0 {
                (value << 1) ^ 0x42F0_E1EB_A9EA_3693
            } else {
                value << 1
            };
        }
        crc = (crc << 8) ^ value;
    }
    crc
}

/// Opening reseals a stored snapshot under the current marker, in the same
/// transaction as the schema: the 0.10.0-rc.1 image at schema 52 and the
/// same body under `CNVSNP43` at schema 55, `CNVSNP44` at schema 56,
/// `CNVSNP45` at schema 57, `CNVSNP46` at schema 58, `CNVSNP47` at
/// schema 59, `CNVSNP48` at schema 60, `CNVSNP49` at schema 61, `CNVSNP50` at
/// schema 62, `CNVSNP51` at schema 63, `CNVSNP52` at schema 64,
/// `CNVSNP53` at schema 65, `CNVSNP54` at schema 66, `CNVSNP55` at
/// schema 67, `CNVSNP56` at schema 68,
/// `CNVSNP57` at schema 69,
/// `CNVSNP58` at schema 70,
/// `CNVSNP59` at schema 71,
/// `CNVSNP60` at schema 72,
/// `CNVSNP61` at schema 73,
/// `CNVSNP62` at schema 74, `CNVSNP63` at
/// schema 75,
/// `CNVSNP64` at schema 76,
/// `CNVSNP65` at schema 77,
/// `CNVSNP66` at schema 78, `CNVSNP67` at
/// schema 79 and
/// `CNVSNP68` at schema 80,
/// then `CNVSNP69` at schema 81,
/// then `CNVSNP70` at schema 82,
/// then `CNVSNP71` at schema 83,
/// then `CNVSNP72` at schema 84,
/// then `CNVSNP73` at schema 85,
/// `CNVSNP74` at schema 86,
/// then `CNVSNP75` at schema 87,
/// then `CNVSNP76` at schema 88,
/// then `CNVSNP77` at schema 89,
/// then `CNVSNP78` at schema 90,
/// then `CNVSNP79` at schema 91, `CNVSNP80` at schema 92,
/// `CNVSNP83` at schema 95, `CNVSNP84` at schema 96, and
/// `CNVSNP85` at schema 97, through `CNVSNP90` at schema 102.
#[tokio::test]
async fn schema_upgrade_reseals_the_first_release_snapshot() {
    let legacy = fs::read(golden("first-release.snapshot")).unwrap();
    assert_eq!(&legacy[..8], SNAPSHOT.as_bytes());
    let mut before_gate = legacy[..legacy.len() - 16].to_vec();
    before_gate[..8].copy_from_slice(crate::format::before_gate::SNAPSHOT_FORMAT.as_bytes());
    let mut sealed_before_gate = Vec::new();
    sealed(&before_gate)
        .read_to_end(&mut sealed_before_gate)
        .unwrap();
    let prior = fs::read(golden("recovery-format.snapshot")).unwrap();
    let [
        sealed_schema_55,
        sealed_schema_56,
        sealed_schema_58,
        sealed_schema_59,
        sealed_schema_60,
        sealed_schema_61,
        sealed_schema_62,
        sealed_schema_63,
        sealed_schema_64,
        sealed_schema_65,
        sealed_schema_66,
        sealed_schema_67,
        sealed_schema_68,
        sealed_schema_69,
        sealed_schema_70,
        sealed_schema_71,
        sealed_schema_72,
        sealed_schema_73,
        sealed_schema_74,
        sealed_schema_75,
        sealed_schema_76,
        sealed_schema_77,
        sealed_schema_78,
        sealed_schema_79,
        sealed_schema_80,
        sealed_schema_81,
        sealed_schema_82,
        sealed_schema_83,
        sealed_schema_84,
        sealed_schema_85,
        sealed_schema_86,
        sealed_schema_87,
        sealed_schema_88,
        sealed_schema_89,
        sealed_schema_90,
        sealed_schema_91,
        sealed_schema_92,
        sealed_schema_95,
        sealed_schema_96,
        sealed_schema_97,
        sealed_schema_98,
        sealed_schema_99,
        sealed_schema_100,
        sealed_schema_101,
        sealed_schema_102,
    ] = [
        "CNVSNP43",
        "CNVSNP44",
        crate::format::before_volume_destinations::SNAPSHOT_FORMAT,
        crate::format::before_admins_build::SNAPSHOT_FORMAT,
        crate::format::before_service_inputs::SNAPSHOT_FORMAT,
        crate::format::before_service_stop::SNAPSHOT_FORMAT,
        crate::format::before_operator_accounts::SNAPSHOT_FORMAT,
        crate::format::before_models::SNAPSHOT_FORMAT,
        crate::format::before_canvas_places::SNAPSHOT_FORMAT,
        crate::format::before_hostname_backends::SNAPSHOT_FORMAT,
        crate::format::before_client_ports::SNAPSHOT_FORMAT,
        crate::format::before_secrets::SNAPSHOT_FORMAT,
        crate::format::before_vm_settings::SNAPSHOT_FORMAT,
        crate::format::before_volume_names::SNAPSHOT_FORMAT,
        crate::format::before_service_moves::SNAPSHOT_FORMAT,
        crate::format::before_service_internet::SNAPSHOT_FORMAT,
        crate::format::before_volume_snapshots::SNAPSHOT_FORMAT,
        crate::format::before_node_full::SNAPSHOT_FORMAT,
        crate::format::before_shown_apps::SNAPSHOT_FORMAT,
        crate::format::before_secret_files::SNAPSHOT_FORMAT,
        crate::format::before_several_voters::SNAPSHOT_FORMAT,
        crate::format::before_secret_variables::SNAPSHOT_FORMAT,
        crate::format::before_shared_secrets_key::SNAPSHOT_FORMAT,
        crate::format::before_volume_schedule::SNAPSHOT_FORMAT,
        crate::format::before_priority_levels::SNAPSHOT_FORMAT,
        crate::format::before_settings::SNAPSHOT_FORMAT,
        crate::format::before_service_folders::SNAPSHOT_FORMAT,
        crate::format::before_own_images::SNAPSHOT_FORMAT,
        crate::format::before_paused_environments::SNAPSHOT_FORMAT,
        crate::format::before_replaced_copies::SNAPSHOT_FORMAT,
        crate::format::before_volume_moves::SNAPSHOT_FORMAT,
        crate::format::before_service_models::SNAPSHOT_FORMAT,
        crate::format::before_database_servers::SNAPSHOT_FORMAT,
        crate::format::before_service_history::SNAPSHOT_FORMAT,
        crate::format::before_pause_at_end::SNAPSHOT_FORMAT,
        crate::format::before_startup::SNAPSHOT_FORMAT,
        crate::format::before_paused_settings::SNAPSHOT_FORMAT,
        crate::format::before_secrets_rotation::SNAPSHOT_FORMAT,
        crate::format::before_client_devices::SNAPSHOT_FORMAT,
        crate::format::before_service_rollouts::SNAPSHOT_FORMAT,
        crate::format::before_tunnels::SNAPSHOT_FORMAT,
        crate::format::before_hostname_address_move::SNAPSHOT_FORMAT,
        crate::format::before_priority_preemption::SNAPSHOT_FORMAT,
        crate::format::before_stack_releases::SNAPSHOT_FORMAT,
        crate::format::before_executor_slots::SNAPSHOT_FORMAT,
    ]
    .map(|magic| {
        let mut body = prior[..prior.len() - 16].to_vec();
        body[..8].copy_from_slice(magic.as_bytes());
        let mut image = Vec::new();
        sealed(&body).read_to_end(&mut image).unwrap();
        image
    });
    for (schema, dropped, image) in [
        (
            52,
            "DROP TABLE recovery_approval; DROP TABLE recovery_approval_refusal;
             DROP TABLE recovery_public_key;
             DROP TABLE recovery_seed_chunks;",
            &legacy,
        ),
        (55, "", &sealed_schema_55),
        (56, "", &sealed_schema_56),
        (
            crate::format::before_gate::SCHEMA_VERSION,
            "",
            &sealed_before_gate,
        ),
        (58, "", &sealed_schema_58),
        (59, "", &sealed_schema_59),
        (60, "", &sealed_schema_60),
        (61, "", &sealed_schema_61),
        (62, "", &sealed_schema_62),
        (63, "", &sealed_schema_63),
        (64, "", &sealed_schema_64),
        (65, "", &sealed_schema_65),
        (66, "", &sealed_schema_66),
        (67, "", &sealed_schema_67),
        (68, "", &sealed_schema_68),
        (69, "", &sealed_schema_69),
        (70, "", &sealed_schema_70),
        (71, "", &sealed_schema_71),
        (72, "", &sealed_schema_72),
        (73, "", &sealed_schema_73),
        (74, "", &sealed_schema_74),
        (75, "", &sealed_schema_75),
        (76, "", &sealed_schema_76),
        (77, "", &sealed_schema_77),
        (78, "", &sealed_schema_78),
        (79, "", &sealed_schema_79),
        (80, "", &sealed_schema_80),
        (81, "", &sealed_schema_81),
        (82, "", &sealed_schema_82),
        (83, "", &sealed_schema_83),
        (84, "", &sealed_schema_84),
        (85, "", &sealed_schema_85),
        (86, "", &sealed_schema_86),
        (87, "", &sealed_schema_87),
        (88, "", &sealed_schema_88),
        (89, "", &sealed_schema_89),
        (90, "", &sealed_schema_90),
        (
            crate::format::before_startup::SCHEMA_VERSION,
            "",
            &sealed_schema_91,
        ),
        (
            crate::format::before_paused_settings::SCHEMA_VERSION,
            "",
            &sealed_schema_92,
        ),
        (
            crate::format::before_secrets_rotation::SCHEMA_VERSION,
            "",
            &sealed_schema_95,
        ),
        (
            crate::format::before_client_devices::SCHEMA_VERSION,
            "",
            &sealed_schema_96,
        ),
        (
            crate::format::before_service_rollouts::SCHEMA_VERSION,
            "",
            &sealed_schema_97,
        ),
        (
            crate::format::before_tunnels::SCHEMA_VERSION,
            "",
            &sealed_schema_98,
        ),
        (
            crate::format::before_hostname_address_move::SCHEMA_VERSION,
            "",
            &sealed_schema_99,
        ),
        (
            crate::format::before_priority_preemption::SCHEMA_VERSION,
            "",
            &sealed_schema_100,
        ),
        (
            crate::format::before_stack_releases::SCHEMA_VERSION,
            "",
            &sealed_schema_101,
        ),
        (
            crate::format::before_executor_slots::SCHEMA_VERSION,
            "",
            &sealed_schema_102,
        ),
    ] {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.db");
        let (store, _) = first_release_store(&path).await;
        snapshot::build(&store.database).await.unwrap();
        store.shutdown().await.unwrap();

        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "{dropped} DELETE FROM snapshot_chunks; PRAGMA user_version = {schema};"
        ))
        .unwrap();
        for (position, chunk) in image.chunks(64 * 1024).enumerate() {
            db.execute(
                "INSERT INTO snapshot_chunks (position, data) VALUES (?1, ?2)",
                rusqlite::params![i64::try_from(position).unwrap(), chunk],
            )
            .unwrap();
        }
        drop(db);

        let reopened = SqliteStore::open(&path, options())
            .await
            .unwrap_or_else(|error| panic!("opening schema {schema}: {error}"));
        let mut snapshot = snapshot::current(&reopened.database)
            .await
            .unwrap()
            .unwrap();
        let mut migrated = Vec::new();
        snapshot.snapshot.read_to_end(&mut migrated).unwrap();
        let mut current = prior[..prior.len() - 16].to_vec();
        current[..8].copy_from_slice(crate::format::SNAPSHOT_FORMAT.as_bytes());
        let mut expected = Vec::new();
        sealed(&current).read_to_end(&mut expected).unwrap();
        assert_eq!(migrated, expected, "schema {schema}");
        reopened.shutdown().await.unwrap();
        let version: u32 = rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, crate::format::SCHEMA_VERSION);
    }
}

#[tokio::test]
async fn address_move_upgrade_reseals_predecessor_databases() {
    // The SQLite files were written by their own revisions with
    // first_release_store, followed by snapshot::build and a clean shutdown.
    // Version 97: 0509f3ae07e2dd6bb14c28755f42404dc7c3f925.
    // Version 98: 626edbb75e6cc4f6db22a3b68d03b705958df468.
    // Version 99: a8a47aa8db10a7313a8ddecc99d4bb7576d3a86f.
    for (name, schema, magic) in [
        (
            "before-service-rollouts.sqlite",
            crate::format::before_service_rollouts::SCHEMA_VERSION,
            crate::format::before_service_rollouts::SNAPSHOT_FORMAT,
        ),
        (
            "before-tunnels.sqlite",
            crate::format::before_tunnels::SCHEMA_VERSION,
            crate::format::before_tunnels::SNAPSHOT_FORMAT,
        ),
        (
            "before-hostname-address-move.sqlite",
            crate::format::before_hostname_address_move::SCHEMA_VERSION,
            crate::format::before_hostname_address_move::SNAPSHOT_FORMAT,
        ),
    ] {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.db");
        fs::copy(golden(name), &path).unwrap();
        let version = |db: &rusqlite::Connection| {
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap()
        };
        let read_image = |db: &rusqlite::Connection| {
            let mut chunks = db
                .prepare("SELECT data FROM snapshot_chunks ORDER BY position")
                .unwrap();
            let mut image = Vec::new();
            for chunk in chunks
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .unwrap()
            {
                image.extend(chunk.unwrap());
            }
            image
        };

        let original = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(version(&original), schema);
        let original_image = read_image(&original);
        assert!(original_image.starts_with(magic.as_bytes()));
        drop(original);

        let store = SqliteStore::open(&path, options()).await.unwrap();
        let mut current = snapshot::current(&store.database).await.unwrap().unwrap();
        snapshot::validate(
            &mut current.snapshot,
            store.marker(),
            SnapshotLimits::default(),
        )
        .unwrap_or_else(|error| panic!("snapshot from schema {schema}: {error}"));
        assert_eq!(
            read_first_release_state(&store).await,
            load_transcript().state
        );
        store.shutdown().await.unwrap();

        let migrated = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(version(&migrated), crate::format::SCHEMA_VERSION);
        let mut body = original_image[..original_image.len() - 16].to_vec();
        body[..8].copy_from_slice(crate::format::SNAPSHOT_FORMAT.as_bytes());
        let mut expected = Vec::new();
        sealed(&body).read_to_end(&mut expected).unwrap();
        assert_eq!(read_image(&migrated), expected, "schema {schema}");
    }
}

/// `body` with a valid length and checksum footer.
fn sealed(body: &[u8]) -> fs::File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(body).unwrap();
    file.write_all(&(body.len() as u64 + 16).to_be_bytes())
        .unwrap();
    file.write_all(&crc64(body).to_be_bytes()).unwrap();
    file.rewind().unwrap();
    file
}

fn refusal(mut image: fs::File, marker: StoreMarker) -> String {
    snapshot::validate(&mut image, marker, SnapshotLimits::default())
        .err()
        .expect("malformed snapshot accepted")
        .to_string()
}

#[tokio::test]
async fn first_release_snapshot_is_byte_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let marker = store.marker();
    let mut image = snapshot::build(&store.database).await.unwrap();
    store.shutdown().await.unwrap();
    let mut bytes = Vec::new();
    image.snapshot.rewind().unwrap();
    image.snapshot.read_to_end(&mut bytes).unwrap();
    assert!(
        bytes.len() < SNAPSHOT_LIMIT,
        "the first-release snapshot is {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[..8], crate::format::SNAPSHOT_FORMAT.as_bytes());
    let previous = fs::read(golden("recovery-format.snapshot")).unwrap();
    let mut body = previous[..previous.len() - 16].to_vec();
    body[..8].copy_from_slice(crate::format::SNAPSHOT_FORMAT.as_bytes());
    let mut golden = Vec::new();
    sealed(&body).read_to_end(&mut golden).unwrap();
    assert_eq!(bytes, golden);

    // The reframed golden is a valid image for its installation.
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&golden).unwrap();
    file.rewind().unwrap();
    snapshot::validate(&mut file, marker, SnapshotLimits::default()).unwrap();
    let body = &golden[..golden.len() - 16];
    assert_eq!(crc64(body).to_be_bytes(), golden[golden.len() - 8..]);

    // Wrong magic, under a valid checksum.
    let mut foreign = body.to_vec();
    foreign[..8].copy_from_slice(b"XXXXXXXX");
    assert_eq!(
        refusal(sealed(&foreign), marker),
        "unsupported snapshot format"
    );
    // Older snapshot formats are refused by their magic alone.
    for older in [
        b"CNVSNP43",
        b"CNVSNP44",
        b"CNVSNP45",
        b"CNVSNP46",
        b"CNVSNP47",
        b"CNVSNP48",
        b"CNVSNP49",
        b"CNVSNP50",
        b"CNVSNP51",
        b"CNVSNP52",
        b"CNVSNP53",
        b"CNVSNP54",
        b"CNVSNP55",
        b"CNVSNP56",
        b"CNVSNP57",
        b"CNVSNP58",
        b"CNVSNP59",
        b"CNVSNP60",
        b"CNVSNP61",
        b"CNVSNP62",
        b"CNVSNP63",
        b"CNVSNP64",
        b"CNVSNP65",
        b"CNVSNP66",
        b"CNVSNP67",
        b"CNVSNP68",
        b"CNVSNP69",
        b"CNVSNP70",
        b"CNVSNP71",
        b"CNVSNP72",
        b"CNVSNP73",
        b"CNVSNP74",
        b"CNVSNP75",
        b"CNVSNP76",
        b"CNVSNP77",
        b"CNVSNP78",
        b"CNVSNP79",
        b"CNVSNP80",
        b"CNVSNP81",
        b"CNVSNP83",
        b"CNVSNP84",
        b"CNVSNP85",
        b"CNVSNP86",
        b"CNVSNP87",
        b"CNVSNP88",
        b"CNVSNP89",
        b"CNVSNP90",
        b"CNVSNP42",
        b"CNVSNP41",
        b"CNVSNP40",
        b"CNVSNP27",
    ] {
        let mut legacy = body.to_vec();
        legacy[..8].copy_from_slice(older);
        assert_eq!(
            refusal(sealed(&legacy), marker),
            "unsupported snapshot format"
        );
    }
    // An image from an older Raft format under the current magic.
    let mut current = snapshot::SnapshotFile::from(sealed(body));
    let older_raft = snapshot::rewrite_test_header(&mut current, marker, |header| {
        header["raft_format"] = serde_json::json!(RAFT - 1);
    });
    assert_eq!(
        refusal(older_raft, marker),
        "incompatible snapshot store format"
    );
    // Truncation breaks the footer.
    let mut cut = tempfile::tempfile().unwrap();
    cut.write_all(&golden[..golden.len() - 1]).unwrap();
    assert_eq!(refusal(cut, marker), "snapshot length or checksum mismatch");
    // Truncation inside the row frames, resealed, is still refused.
    let truncated = refusal(sealed(&body[..body.len() / 2]), marker);
    assert!(
        truncated.contains("snapshot"),
        "unexpected refusal {truncated}"
    );
    // So is an image too short to carry a footer.
    assert_eq!(refusal(sealed(b""), marker), "invalid snapshot size");
    // And one for another installation.
    let foreign_marker = StoreMarker {
        installation_id: Uuid::from_u128(0xFFFF),
        ..marker
    };
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&golden).unwrap();
    assert_eq!(
        refusal(file, foreign_marker),
        "snapshot belongs to another installation or epoch"
    );
}

/// The first blank, membership and normal entries of the journal's Raft log,
/// stored bytes verbatim.
#[tokio::test]
async fn first_release_raft_log_entry_is_byte_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let entries: Vec<Vec<u8>> = store
        .database
        .run(|handle| {
            let mut statement = handle
                .connection
                .prepare("SELECT entry FROM raft_log ORDER BY position")
                .map_err(database::sql_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .map_err(database::sql_error)?;
            rows.map(|row| row.map_err(database::sql_error))
                .collect::<StorageResult<Vec<_>>>()
        })
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let first = |kind: &str| {
        entries
            .iter()
            .find(|bytes| {
                let entry: crate::raft::Entry = database::decode(bytes).unwrap();
                matches!(
                    (kind, &entry.payload),
                    ("blank", Payload::Blank)
                        | ("membership", Payload::Membership(_))
                        | ("normal", Payload::Normal(_))
                )
            })
            .unwrap_or_else(|| panic!("the journal log has no {kind} entry"))
            .clone()
    };
    let mut golden_bytes = b"{".to_vec();
    for (index, kind) in ["blank", "membership", "normal"].into_iter().enumerate() {
        let bytes = first(kind);
        // Each entry decodes and encodes back to its stored bytes.
        let entry: crate::raft::Entry = database::decode(&bytes).unwrap();
        assert_eq!(database::encode(&entry).unwrap(), bytes, "{kind} entry");
        if index > 0 {
            golden_bytes.push(b',');
        }
        golden_bytes.extend_from_slice(format!("\n  \"{kind}\": ").as_bytes());
        golden_bytes.extend_from_slice(&bytes);
    }
    golden_bytes.extend_from_slice(b"\n}\n");
    serde_json::from_slice::<serde_json::Value>(&golden_bytes).unwrap();
    check_golden(&golden("first-release-log.json"), &golden_bytes);
}
