//! A control keeps a durable local receipt for each admitted service stream.
//! Sending audit batches never runs in the stream's data path.
use crate::{api::State, now, private_file};
use canaveral_domain::{
    Actor, Applied, CLIENT_HISTORY_BATCH, ClientHistoryRow, CommandV2, Mutation, Store,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::Notify;
use uuid::Uuid;

const CAPACITY: usize = 4096;
const PRINCIPAL_CAPACITY: usize = 256;
const PROJECT_CAPACITY: usize = 1024;
const ATTEMPT_WINDOW: u64 = 60;
const BATCH_INTERVAL: Duration = Duration::from_secs(1);
const PERIOD: Duration = Duration::from_secs(10);

pub struct Journal {
    path: PathBuf,
    spool: Mutex<Spool>,
    ready: Notify,
}

struct Spool {
    entries: BTreeMap<Uuid, Entry>,
}

struct Entry {
    row: ClientHistoryRow,
    dirty: bool,
    pending_close: bool,
    attempt_sent: bool,
}

impl Journal {
    pub fn open(path: PathBuf) -> io::Result<Arc<Self>> {
        private_file::private_dir(&path)?;
        private_file::sync_parent(&path)?;
        let mut spool = Spool {
            entries: BTreeMap::new(),
        };
        for entry in fs::read_dir(&path)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else {
                return Err(invalid());
            };
            if name.starts_with(".tmp") {
                fs::remove_file(path.join(name))?;
                continue;
            }
            let Some((id, extension)) = name.split_once('.') else {
                return Err(invalid());
            };
            let id = Uuid::parse_str(id).map_err(|_| invalid())?;
            if !matches!(extension, "open" | "closed") {
                return Err(invalid());
            }
            if spool.entries.contains_key(&id) {
                continue;
            }
            let open_path = path.join(format!("{id}.open"));
            let closed_path = path.join(format!("{id}.closed"));
            let mut row = match private_file::read(&closed_path) {
                Ok(text) => decode(&text, id)
                    .map_err(|error| io::Error::other(format!("{id}.closed: {error}")))?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let read_open = || decode(&private_file::read(&open_path)?, id);
                    let mut row = read_open()
                        .map_err(|error| io::Error::other(format!("{id}.open: {error}")))?;
                    row.ended_at = Some(now().max(row.started_at));
                    row.end_reason = Some("interrupted".to_owned());
                    row
                }
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "could not read client history receipt {id}: {error}"
                    )));
                }
            };
            if row.ended_at.is_none() {
                row.ended_at = Some(now().max(row.started_at));
                row.end_reason = Some("interrupted".to_owned());
            }
            if spool.entries.len() >= CAPACITY {
                return Err(io::Error::other("client history journal is full"));
            }
            // A recovered aggregate may already be committed even if the local
            // acknowledgement was lost. Keep its count immutable.
            let attempt_sent = row.attempts.is_some();
            spool.entries.insert(
                id,
                Entry {
                    row,
                    dirty: true,
                    pending_close: false,
                    attempt_sent,
                },
            );
        }
        Ok(Arc::new(Self {
            path,
            spool: Mutex::new(spool),
            ready: Notify::new(),
        }))
    }

    fn start(self: &Arc<Self>, row: ClientHistoryRow) -> io::Result<Connection> {
        if row.ended_at.is_some() || !row.valid() {
            return Err(invalid());
        }
        let mut spool = self.spool.lock().map_err(|_| invalid())?;
        spool.room(&row)?;
        let id = row.id;
        // The start is complete before the TCP stream is exposed to the caller.
        self.save(&row, "open", false)?;
        spool.entries.insert(
            id,
            Entry {
                row,
                dirty: true,
                pending_close: false,
                attempt_sent: false,
            },
        );
        self.notify_if_full(&spool);
        Ok(Connection {
            journal: Arc::clone(self),
            id,
            finished: false,
        })
    }

    pub(crate) async fn admit(self: Arc<Self>, row: ClientHistoryRow) -> io::Result<Connection> {
        tokio::task::spawn_blocking(move || self.start(row))
            .await
            .map_err(io::Error::other)?
    }

    // Check admission before asking the relay. The final start rechecks under
    // the same lock before an established stream is exposed to its caller.
    pub(crate) fn check_admission(&self, row: &ClientHistoryRow) -> io::Result<()> {
        self.spool.lock().map_err(|_| invalid())?.room(row)?;
        if !fs::symlink_metadata(&self.path)?.is_dir() {
            return Err(invalid());
        }
        Ok(())
    }

    fn save(&self, row: &ClientHistoryRow, phase: &str, replace: bool) -> io::Result<()> {
        private_file::write_durable(
            &self.path.join(format!("{}.{phase}", row.id)),
            &serde_json::to_vec(row)?,
            replace,
        )
    }

    fn close(&self, id: Uuid, bytes_from_client: u64, bytes_to_client: u64, reason: &str) {
        let Ok(mut spool) = self.spool.lock() else {
            return;
        };
        let Some(entry) = spool.entries.get_mut(&id) else {
            return;
        };
        entry.row.ended_at = Some(now().max(entry.row.started_at));
        entry.row.bytes_from_client = bytes_from_client;
        entry.row.bytes_to_client = bytes_to_client;
        entry.row.end_reason = Some(reason.to_owned());
        entry.dirty = true;
        entry.pending_close = self.save(&entry.row, "closed", true).is_err();
        if entry.pending_close {
            tracing::error!(%id, "client history journal will retry a close");
        }
        self.notify_if_full(&spool);
    }

    pub(crate) async fn refuse(self: Arc<Self>, row: ClientHistoryRow, reason: &'static str) {
        if let Ok(Err(error)) =
            tokio::task::spawn_blocking(move || self.record_attempt(row, reason, now)).await
        {
            tracing::warn!(%error, "could not record refused client connection");
        }
    }

    fn record_attempt(
        &self,
        mut row: ClientHistoryRow,
        reason: &str,
        clock: impl FnOnce() -> u64,
    ) -> io::Result<()> {
        let mut spool = self.spool.lock().map_err(|_| invalid())?;
        let at = clock();
        row.started_at = at - at % ATTEMPT_WINDOW;
        row.ended_at = Some(at);
        row.end_reason = Some(reason.to_owned());
        row.device_id = None;
        row.attempts = Some(std::num::NonZeroU64::MIN);
        if !row.valid() {
            return Err(invalid());
        }
        if let Some(entry) = spool.entries.values_mut().find(|entry| {
            let old = &entry.row;
            !entry.attempt_sent
                && old.attempts.is_some()
                && old.project == row.project
                && old.principal == row.principal
                && old.service_id == row.service_id
                && old.port == row.port
                && old.end_reason == row.end_reason
                && old.started_at == row.started_at
        }) {
            row.id = entry.row.id;
            row.ended_at = row.ended_at.max(entry.row.ended_at);
            row.attempts = entry.row.attempts.map(|count| count.saturating_add(1));
            self.save(&row, "closed", true)?;
            entry.row = row;
            return Ok(());
        }
        spool.room(&row)?;
        self.save(&row, "closed", false)?;
        spool.entries.insert(
            row.id,
            Entry {
                row,
                dirty: true,
                pending_close: false,
                attempt_sent: false,
            },
        );
        self.notify_if_full(&spool);
        Ok(())
    }

    fn notify_if_full(&self, spool: &Spool) {
        if spool.ready(now()).take(CLIENT_HISTORY_BATCH).count() == CLIENT_HISTORY_BATCH {
            self.ready.notify_one();
        }
    }

    fn batch(&self) -> Vec<ClientHistoryRow> {
        self.batch_at(now())
    }

    fn batch_at(&self, at: u64) -> Vec<ClientHistoryRow> {
        self.spool
            .lock()
            .map(|mut spool| {
                for entry in spool
                    .entries
                    .values_mut()
                    .filter(|entry| entry.pending_close)
                {
                    entry.pending_close = self.save(&entry.row, "closed", true).is_err();
                }
                spool
                    .entries
                    .values_mut()
                    .filter(|entry| entry.ready(at))
                    .take(CLIENT_HISTORY_BATCH)
                    .map(|entry| {
                        entry.attempt_sent = entry.row.attempts.is_some();
                        entry.row.clone()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn acknowledged(&self, batch: &[ClientHistoryRow]) -> io::Result<()> {
        let mut spool = self.spool.lock().map_err(|_| invalid())?;
        for row in batch {
            let Some(entry) = spool.entries.get_mut(&row.id) else {
                continue;
            };
            if entry.row != *row {
                continue;
            } // A close arrived during the proposal.
            if row.ended_at.is_none() {
                entry.dirty = false;
                continue;
            }
            // Remove the opening receipt first. If this process stops between
            // the two removals, recovery still has the final, replayable row.
            for phase in ["open", "closed"] {
                let path = self.path.join(format!("{}.{phase}", row.id));
                match fs::remove_file(&path) {
                    Ok(()) => private_file::sync_parent(&path)?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            spool.entries.remove(&row.id);
        }
        Ok(())
    }

    pub(crate) async fn flush<S: Store + 'static>(self: Arc<Self>, state: Weak<State<S>>) {
        let mut next_batch = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(PERIOD) => {}
                _ = self.ready.notified() => {}
            }
            let Some(state) = state.upgrade() else { return };
            loop {
                let journal = Arc::clone(&self);
                let Ok(rows) = tokio::task::spawn_blocking(move || journal.batch()).await else {
                    return;
                };
                if rows.is_empty() {
                    break;
                }
                let more = rows.len() == CLIENT_HISTORY_BATCH;
                let command = CommandV2 {
                    actor: Actor::Internal,
                    at: now(),
                    operation: None,
                    if_match: None,
                    mutation: Mutation::RecordClientHistory { rows: rows.clone() },
                };
                let outcome = pace_proposal(&mut next_batch, state.propose(command)).await;
                if !matches!(outcome, Ok(Applied::Empty)) {
                    tracing::warn!("control refused a client history batch; it will be retried");
                    break;
                }
                let journal = Arc::clone(&self);
                if !matches!(
                    tokio::task::spawn_blocking(move || journal.acknowledged(&rows)).await,
                    Ok(Ok(()))
                ) {
                    tracing::warn!("could not clear replicated client history receipts");
                    break;
                }
                if !more {
                    break;
                }
            }
        }
    }
}

async fn pace_proposal<T>(
    next_batch: &mut tokio::time::Instant,
    proposal: impl std::future::Future<Output = T>,
) -> T {
    tokio::time::sleep_until(*next_batch).await;
    let outcome = proposal.await;
    *next_batch = tokio::time::Instant::now() + BATCH_INTERVAL;
    outcome
}

impl Spool {
    fn room(&self, row: &ClientHistoryRow) -> io::Result<()> {
        if self.entries.len() >= CAPACITY
            || self.entries.values().any(|entry| entry.pending_close)
            || self
                .entries
                .values()
                .filter(|entry| entry.row.principal == row.principal)
                .count()
                >= PRINCIPAL_CAPACITY
            || self
                .entries
                .values()
                .filter(|entry| entry.row.project == row.project)
                .count()
                >= PROJECT_CAPACITY
        {
            return Err(io::Error::other("client history journal unavailable"));
        }
        Ok(())
    }

    fn ready(&self, at: u64) -> impl Iterator<Item = &Entry> {
        self.entries.values().filter(move |entry| entry.ready(at))
    }
}

impl Entry {
    fn ready(&self, at: u64) -> bool {
        self.dirty
            && !self.pending_close
            && (self.row.attempts.is_none()
                || self.row.started_at.saturating_add(ATTEMPT_WINDOW) <= at)
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid client history journal record",
    )
}

fn decode(text: &str, id: Uuid) -> io::Result<ClientHistoryRow> {
    let row: ClientHistoryRow = serde_json::from_str(text).map_err(|_| invalid())?;
    if row.id != id || !row.valid() {
        return Err(invalid());
    }
    Ok(row)
}

pub(crate) struct Connection {
    journal: Arc<Journal>,
    id: Uuid,
    finished: bool,
}

impl Connection {
    pub(crate) async fn finish(
        mut self,
        bytes_from_client: u64,
        bytes_to_client: u64,
        reason: &'static str,
    ) {
        let journal = Arc::clone(&self.journal);
        let id = self.id;
        self.finished = true;
        let _ = tokio::task::spawn_blocking(move || {
            journal.close(id, bytes_from_client, bytes_to_client, reason)
        })
        .await;
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // A dropped request may never complete its upgrade callback.
        if !self.finished {
            self.journal.close(self.id, 0, 0, "interrupted");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{ClientHistoryPrincipal, ProjectScope};

    fn row() -> ClientHistoryRow {
        ClientHistoryRow {
            id: Uuid::new_v4(),
            project: ProjectScope {
                organisation_id: Uuid::new_v4(),
                project_id: Uuid::new_v4(),
            },
            principal: ClientHistoryPrincipal::Account(Uuid::new_v4()),
            device_id: Some(Uuid::new_v4()),
            service_id: Uuid::new_v4(),
            port: "http".into(),
            started_at: now(),
            ended_at: None,
            bytes_from_client: 0,
            bytes_to_client: 0,
            end_reason: None,
            attempts: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn journal_proposals_wait_a_second_after_success_and_failure() {
        use tokio::time::{Instant, sleep};

        let started = Instant::now();
        let mut next_batch = started;
        let finished = pace_proposal(&mut next_batch, async {
            assert!(started.elapsed() < Duration::from_secs(1));
            sleep(Duration::from_millis(200)).await;
            Instant::now()
        })
        .await;

        let failed_at = pace_proposal(&mut next_batch, async {
            assert!(finished.elapsed() >= Duration::from_secs(1));
            sleep(Duration::from_millis(200)).await;
            Err::<(), _>(Instant::now())
        })
        .await
        .unwrap_err();
        pace_proposal(&mut next_batch, async {
            assert!(failed_at.elapsed() >= Duration::from_secs(1));
        })
        .await;
    }

    #[test]
    fn history_admission_reserves_space_for_other_principals_and_projects() {
        let template = row();
        let mut spool = Spool {
            entries: BTreeMap::new(),
        };
        for _ in 0..PRINCIPAL_CAPACITY {
            let item = ClientHistoryRow {
                id: Uuid::new_v4(),
                ..template.clone()
            };
            spool.entries.insert(
                item.id,
                Entry {
                    row: item,
                    dirty: true,
                    pending_close: false,
                    attempt_sent: false,
                },
            );
        }
        assert!(spool.room(&template).is_err());
        let other = ClientHistoryRow {
            principal: row().principal,
            ..template.clone()
        };
        assert!(spool.room(&other).is_ok());
        for _ in PRINCIPAL_CAPACITY..PROJECT_CAPACITY {
            let item = ClientHistoryRow {
                project: template.project,
                ..row()
            };
            spool.entries.insert(
                item.id,
                Entry {
                    row: item,
                    dirty: true,
                    pending_close: false,
                    attempt_sent: false,
                },
            );
        }
        assert!(spool.room(&other).is_err());
        assert!(spool.room(&row()).is_ok());
    }

    #[test]
    fn refused_attempts_share_a_minute_bucket_and_a_single_history_row() {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::open(directory.path().join("history")).unwrap();
        let first = row();
        let second = ClientHistoryRow {
            id: Uuid::new_v4(),
            ..first.clone()
        };
        journal
            .record_attempt(first.clone(), "client_no_healthy_copy", || 121)
            .unwrap();
        journal
            .record_attempt(second, "client_no_healthy_copy", || 135)
            .unwrap();
        let spool = journal.spool.lock().unwrap();
        assert_eq!(spool.entries.len(), 1);
        assert!(spool.ready(179).next().is_none());
        let stored = &spool.ready(180).next().unwrap().row;
        assert_eq!(stored.attempts.unwrap().get(), 2);
        assert_eq!(stored.ended_at, Some(135));
        assert_eq!(stored.device_id, None);
    }

    #[test]
    fn sent_attempts_stay_immutable_and_each_port_has_its_own_bucket() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history");
        let journal = Journal::open(path.clone()).unwrap();
        let first = row();
        let other_port = ClientHistoryRow {
            id: Uuid::new_v4(),
            port: "sql".into(),
            ..first.clone()
        };
        journal
            .record_attempt(first.clone(), "client_connection_refused", || 177)
            .unwrap();
        journal
            .record_attempt(other_port.clone(), "client_connection_refused", || 178)
            .unwrap();
        let sent = journal.batch_at(180);
        assert_eq!(sent.len(), 2);
        let late = ClientHistoryRow {
            id: Uuid::new_v4(),
            ..first.clone()
        };
        // Its clock says the previous minute even though handoff won the lock.
        journal
            .record_attempt(late.clone(), "client_connection_refused", || 179)
            .unwrap();
        let journal = Journal::open(path).unwrap();
        let restarted = ClientHistoryRow {
            id: Uuid::new_v4(),
            ..first
        };
        journal
            .record_attempt(restarted.clone(), "client_connection_refused", || 179)
            .unwrap();
        let recovered = journal.batch_at(180);
        assert_eq!(recovered.len(), 4);
        for row in sent {
            assert!(recovered.contains(&row));
        }
        assert!(recovered.iter().all(|row| row.attempts.unwrap().get() == 1));
    }

    #[tokio::test]
    async fn a_restarted_journal_drains_an_old_conflicting_attempt_and_other_receipts() {
        use canaveral_domain::{MemoryStore, testing::advance_memory_fixture_clock};
        let store = MemoryStore::default();
        advance_memory_fixture_clock(&store, 179);
        let send = |rows| {
            store.propose(canaveral_domain::Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 179,
                operation: None,
                if_match: None,
                mutation: Mutation::RecordClientHistory { rows },
            }))
        };

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history");
        let journal = Journal::open(path.clone()).unwrap();
        let first = row();
        journal
            .record_attempt(first.clone(), "client_connection_refused", || 177)
            .unwrap();
        let committed = journal.batch_at(180);
        assert_eq!(
            send(committed.clone()).await.unwrap(),
            Applied::Empty.into()
        );
        // A pre-fix process could overwrite a sent receipt just before stopping.
        let mut stale = committed[0].clone();
        stale.attempts = std::num::NonZeroU64::new(2);
        journal.save(&stale, "closed", true).unwrap();
        journal
            .record_attempt(row(), "client_connection_refused", || 178)
            .unwrap();
        drop(journal);

        let journal = Journal::open(path.clone()).unwrap();
        let recovered = journal.batch_at(180);
        assert_eq!(recovered.len(), 2);
        assert!(recovered.contains(&stale));
        assert_eq!(
            send(recovered.clone()).await.unwrap(),
            Applied::Empty.into()
        );
        journal.acknowledged(&recovered).unwrap();
        assert!(Journal::open(path).unwrap().batch_at(180).is_empty());
    }

    #[tokio::test]
    async fn a_failed_close_retries_and_admission_recovers() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history");
        let journal = Journal::open(path.clone()).unwrap();
        let opened = row();
        let stream = journal.clone().admit(opened.clone()).await.unwrap();
        let obstruction = path.join(format!("{}.closed", opened.id));
        fs::create_dir(&obstruction).unwrap();
        stream.finish(31, 60, "completed").await;
        assert!(journal.clone().admit(row()).await.is_err());
        assert!(journal.batch().is_empty());
        fs::remove_dir(obstruction).unwrap();
        assert_eq!(journal.batch()[0].bytes_to_client, 60);
        assert!(journal.admit(row()).await.is_ok());
    }

    #[tokio::test]
    async fn a_durable_start_survives_a_restart_and_a_late_ack_cannot_drop_the_close() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history");
        let journal = Journal::open(path.clone()).unwrap();
        let opened = row();
        let stream = journal.clone().admit(opened.clone()).await.unwrap();
        let started = journal.batch();
        assert_eq!(started, vec![opened.clone()]);
        stream.finish(31, 60, "completed").await;
        journal.acknowledged(&started).unwrap();
        let closed = journal.batch();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].bytes_to_client, 60);
        let reopened = Journal::open(path.clone()).unwrap();
        assert_eq!(reopened.batch(), closed);
        reopened.acknowledged(&closed).unwrap();
        assert!(Journal::open(path).unwrap().batch().is_empty());
    }

    #[tokio::test]
    async fn an_interrupted_connection_remains_auditable_and_a_bad_disk_refuses_new_work() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history");
        let journal = Journal::open(path.clone()).unwrap();
        let opened = row();
        let start = journal.start(opened.clone()).unwrap();
        // Leave the receipt exactly as it was after admission.
        let mut start = start;
        start.finished = true;
        drop(start);
        let reopened = Journal::open(path).unwrap();
        let recovered = reopened.batch();
        assert_eq!(recovered[0].id, opened.id);
        assert_eq!(recovered[0].end_reason.as_deref(), Some("interrupted"));

        let bad = directory.path().join("unwritable");
        let journal = Journal::open(bad.clone()).unwrap();
        fs::remove_dir(&bad).unwrap();
        fs::write(&bad, b"not a journal directory").unwrap();
        assert!(journal.admit(row()).await.is_err());
    }
}
