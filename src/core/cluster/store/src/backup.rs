//! Back up a running control node's store and restore it on a new machine.
//!
//! The image is one consistent read of the database, taken while the store
//! runs. It holds the applied state only: no Raft log, no snapshot and no
//! entry that was not applied yet, so nothing in it was ever unanswered.
//!
//! A restore keeps the installation, the node and its trust, and moves every
//! number past what the lost node can have used after the backup: the Raft
//! term and position, the change cursor, and each counter a worker compares.
//! Workers follow the roster by its position, so they accept the restored
//! node and from then on refuse the one it replaces.

use crate::{
    OpenError, SqliteStore, StoreMarker,
    database::{
        Database, OpenMode, decode, encode, raft_state, save_raft_state, sql_error, sql_index,
    },
    raft::{self, Entry, LogId, Membership, Payload, Vote},
    records::Rows,
    recovery,
    replication::{self, LogPosition},
    snapshot,
};
use canaveral_domain::{
    MAX_API_INTEGER, Query, StoreError, View,
    persistence::{Superseded, supersede_predecessor},
    read_view,
};
use openraft::vote::RaftLeaderId;
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

/// Terms a restore skips, besides one for each second since the backup. The
/// lost node may have been elected again after it.
const TERM_MARGIN: u64 = 1 << 20;
/// Numbers a restore skips, besides [`NUMBERS_PER_SECOND`]. Hosts refuse a
/// permit they have seen, and may refuse all below it, so the lost node must
/// not have come near the first one after a restore.
pub const NUMBER_MARGIN: u64 = 1 << 32;
/// Numbers allowed for each second since the backup, far more than a control
/// node can commit. It also keeps two restores of one backup apart.
const NUMBERS_PER_SECOND: u64 = 1 << 16;

/// What a backup image holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupImage {
    pub identity: StoreMarker,
    /// The last change the image holds.
    pub applied: LogPosition,
    /// The roster and trust the image holds. Workers can follow the restored
    /// node only from a roster it knows.
    pub roster: LogPosition,
    /// The operator's recovery key the backup must be encrypted for.
    pub recovery_public_key: [u8; 32],
}

/// Where the restored node continues.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restored {
    pub identity: StoreMarker,
    pub roster: LogPosition,
    pub superseded: Superseded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackupError {
    /// No operator recovery key is registered, so nobody could read it.
    RecoveryKeyUnregistered,
    /// More than one control node, or one that is joining. The state of one
    /// of several voters must not come back on its own.
    SeveralControlNodes,
    /// A control membership change is in flight. Try again when it ends.
    MembershipChanging,
    /// The store has stopped for a recovery.
    Surrendered,
    Open(OpenError),
    Storage(StoreError),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecoveryKeyUnregistered => f.write_str("no recovery key is registered"),
            Self::SeveralControlNodes => {
                f.write_str("the cluster has more than one control node, or one is joining")
            }
            Self::MembershipChanging => f.write_str("the control nodes are being changed"),
            Self::Surrendered => f.write_str("the store has stopped for a recovery"),
            Self::Open(error) => error.fmt(f),
            Self::Storage(error) => write!(f, "{error:?}"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<StoreError> for BackupError {
    fn from(error: StoreError) -> Self {
        Self::Storage(error)
    }
}

fn unavailable<E>(_: E) -> BackupError {
    BackupError::Storage(StoreError::Unavailable)
}

fn sql(error: rusqlite::Error) -> BackupError {
    BackupError::Storage(sql_error(error))
}

impl SqliteStore {
    /// Write the applied state to `destination`, which must not exist, while
    /// the store keeps running. The image is not encrypted: keep it in a
    /// private directory and remove it once it is.
    pub async fn write_backup_image(
        &self,
        destination: PathBuf,
    ) -> Result<BackupImage, BackupError> {
        let marker = self.marker();
        self.database
            .snapshot_io(move |reader, _| Ok(write_image(reader, marker, &destination)))
            .await
            .map_err(unavailable)?
    }

    /// What a backup made now would hold, or why none can be made.
    pub async fn backup_preview(&self) -> Result<BackupImage, BackupError> {
        let marker = self.marker();
        self.database
            .read_connection(move |connection| Ok(describe(connection, marker)))
            .await?
    }
}

/// Answer `query` from the stopped store at `path`, replicated or not.
pub async fn read_stopped(
    path: PathBuf,
    identity: StoreMarker,
    query: Query,
) -> Result<View, BackupError> {
    let database = tokio::task::spawn_blocking(move || {
        match Database::open(path.clone(), OpenMode::Existing(identity.into()), true) {
            Err(OpenError::StoreModeMismatch) => {
                Database::open(path, OpenMode::Existing(identity.into()), false)
            }
            opened => opened,
        }
    })
    .await
    .map_err(unavailable)?
    .map_err(BackupError::Open)?;
    let answer = database.snapshot(move |rows| read_view(rows, query)).await;
    database.close().await?;
    answer?
        .map(|answer| answer.value)
        .map_err(|_| StoreError::Unavailable.into())
}

/// Check that one control node alone holds this state, and describe it.
fn describe(db: &Connection, identity: StoreMarker) -> Result<BackupImage, BackupError> {
    if recovery::has_surrendered(db)? {
        return Err(BackupError::Surrendered);
    }
    let applied = raft::last_applied(db)?.ok_or(StoreError::Corrupt)?;
    let roster: Membership = raft_state(db, raft::MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    if replication::control_state(db)?.changing() {
        return Err(BackupError::MembershipChanging);
    }
    if roster.nodes().count() != 1 || roster.voter_ids().ne([identity.node_id]) {
        return Err(BackupError::SeveralControlNodes);
    }
    Ok(BackupImage {
        identity,
        applied: LogPosition::from_log_id(&applied),
        roster: LogPosition::from_log_id(&roster.log_id().ok_or(StoreError::Corrupt)?),
        recovery_public_key: recovery::local_public_key(db)?
            .ok_or(BackupError::RecoveryKeyUnregistered)?
            .public_key,
    })
}

fn write_image(
    reader: &Connection,
    marker: StoreMarker,
    destination: &Path,
) -> Result<BackupImage, BackupError> {
    // Refuse before the copy, and check the copy itself again below.
    describe(reader, marker)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    };
    options.open(destination).map_err(unavailable)?;
    let result = (|| {
        reader
            .execute(
                "VACUUM INTO ?1",
                [destination.to_str().ok_or(StoreError::Unavailable)?],
            )
            .map_err(sql)?;
        let image = Connection::open(destination).map_err(sql)?;
        let described = describe(&image, marker)?;
        let applied = raft::last_applied(&image)?.ok_or(StoreError::Corrupt)?;
        image
            .execute_batch(
                "BEGIN; DELETE FROM raft_log; DELETE FROM snapshot_chunks;
                 DELETE FROM recovery_approval; DELETE FROM recovery_approval_refusal;",
            )
            .map_err(sql)?;
        drop_snapshot(&image)?;
        save_raft_state(&image, raft::PURGED, &applied)?;
        image.execute_batch("COMMIT; VACUUM;").map_err(sql)?;
        image.close().map_err(|(_, error)| sql(error))?;
        Ok(described)
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

fn drop_snapshot(db: &Connection) -> canaveral_domain::StorageResult<()> {
    for key in [
        snapshot::SNAPSHOT_META,
        snapshot::SNAPSHOT_SIZE,
        snapshot::SNAPSHOT_BOUNDARY,
    ] {
        db.execute("DELETE FROM raft_state WHERE key = ?1", [key])
            .map_err(sql_error)?;
    }
    Ok(())
}

/// Turn the image at `path` into the store the replacement machine starts
/// from. `age_seconds` is the time since the backup was made.
///
/// The image comes from this version or an earlier one. The change is made in
/// place, in one transaction, and is durable when this returns. Work on a copy
/// that nothing starts from before then. A second call on the same file moves
/// it further ahead, which is safe.
pub async fn restore_backup_image(
    path: PathBuf,
    identity: StoreMarker,
    age_seconds: u64,
) -> Result<Restored, BackupError> {
    // Opening it checks its identity and brings an older format forward.
    let image = path.clone();
    let database = tokio::task::spawn_blocking(move || {
        Database::open(image, OpenMode::Existing(identity.into()), true)
    })
    .await
    .map_err(unavailable)?
    .map_err(BackupError::Open)?;
    database.close().await?;
    tokio::task::spawn_blocking(move || restore(&path, identity, age_seconds))
        .await
        .map_err(unavailable)?
}

fn restore(path: &Path, identity: StoreMarker, age_seconds: u64) -> Result<Restored, BackupError> {
    let restored = rewrite(path, identity, age_seconds)?;
    fs::File::open(path)
        .and_then(|file| file.sync_all())
        .and_then(|()| {
            fs::File::open(
                path.parent()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?,
            )?
            .sync_all()
        })
        .map_err(unavailable)?;
    Ok(restored)
}

fn rewrite(path: &Path, identity: StoreMarker, age_seconds: u64) -> Result<Restored, BackupError> {
    let margin = age_seconds
        .checked_mul(NUMBERS_PER_SECOND)
        .and_then(|numbers| numbers.checked_add(NUMBER_MARGIN))
        .ok_or(StoreError::Corrupt)?;
    let ahead = |value: u64, margin: u64| {
        value
            .checked_add(margin)
            .filter(|value| *value <= MAX_API_INTEGER)
            .ok_or(StoreError::Corrupt)
    };
    let mut db = Connection::open(path).map_err(sql)?;
    // Everything must be in the one file: a log beside it could be left out
    // of a later copy.
    let mode: String = db
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .map_err(sql)?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(StoreError::Unavailable.into());
    }
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")
        .map_err(sql)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(sql)?;
    describe(&tx, identity)?;
    let last = raft::last_applied(&tx)?.ok_or(StoreError::Corrupt)?;
    let old: Membership = raft_state(&tx, raft::MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;

    let vote: Option<Vote> = raft_state(&tx, raft::VOTE)?;
    let term = ahead(
        vote.map_or(0, |vote| vote.leader_id().term())
            .max(last.committed_leader_id().term),
        ahead(TERM_MARGIN, age_seconds)?,
    )?;
    let vote = Vote::new_committed(term, identity.node_id);
    let id = LogId::new(vote.leader_id().to_committed(), ahead(last.index, margin)?);
    let roster = Membership::new(Some(id), old.membership().clone());
    replication::extend_for_restore(&tx, identity, &old, &roster)?;
    tx.execute("DELETE FROM raft_log", []).map_err(sql)?;
    tx.execute("DELETE FROM snapshot_chunks", []).map_err(sql)?;
    drop_snapshot(&tx)?;
    tx.execute(
        "INSERT INTO raft_log (position, entry) VALUES (?1, ?2)",
        rusqlite::params![
            sql_index(id.index)?,
            encode(&Entry {
                log_id: id,
                payload: Payload::Membership(roster.membership().clone()),
            })?
        ],
    )
    .map_err(sql)?;
    // The skipped positions count as compacted, so a node that joins later
    // starts from a snapshot.
    save_raft_state(
        &tx,
        raft::PURGED,
        &LogId::new(*last.committed_leader_id(), id.index - 1),
    )?;
    save_raft_state(&tx, raft::VOTE, &vote)?;
    save_raft_state(&tx, raft::APPLIED, &id)?;
    save_raft_state(&tx, raft::MEMBERSHIP, &roster)?;

    // Watches start over: their cursors may name changes of the lost node.
    let latest: i64 = tx
        .query_row(
            "SELECT latest FROM change_bounds WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;
    let latest = ahead(
        u64::try_from(latest).map_err(|_| StoreError::Corrupt)?,
        margin,
    )?;
    tx.execute("DELETE FROM changes", []).map_err(sql)?;
    tx.execute(
        "UPDATE change_bounds SET floor = ?1, latest = ?1 WHERE singleton = 1",
        [sql_index(latest)?],
    )
    .map_err(sql)?;

    let keys = {
        let mut statement = tx.prepare("SELECT key FROM records").map_err(sql)?;
        let rows = statement
            .query_map([], |row| row.get::<_, Vec<u8>>(0))
            .map_err(sql)?;
        rows.map(|key| decode(&key.map_err(sql_error)?))
            .collect::<Result<Vec<_>, StoreError>>()?
    };
    let superseded = supersede_predecessor(
        &mut Rows::new(
            &tx,
            #[cfg(test)]
            None,
        ),
        keys,
        margin,
    )?;
    replication::renewal::supersede(&tx, id)?;

    // A node that joins later receives this state as a snapshot.
    let control = replication::control_state(&tx)?;
    let renewals = replication::renewal::history(&tx)?;
    if !control.valid_snapshot(identity, id, &roster)
        || !renewals.valid(identity, control.epochs(), id)
        || !replication::renewal::restorable(&tx, &renewals)?
    {
        return Err(StoreError::Corrupt.into());
    }
    tx.commit().map_err(sql)?;
    db.close().map_err(|(_, error)| sql(error))?;
    Ok(Restored {
        identity,
        roster: LogPosition::from_log_id(&id),
        superseded,
    })
}

#[cfg(test)]
mod tests;
