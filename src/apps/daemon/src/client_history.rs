//! A control keeps a durable local receipt for each admitted service stream.
//! Sending audit batches never runs in the stream's data path.
use crate::{api::State, now, private_file};
use canaveral_domain::{
    Actor, Applied, ClientHistoryRow, CommandV2, Mutation, Store, CLIENT_HISTORY_BATCH,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use uuid::Uuid;

const CAPACITY: usize = 4096;
const PERIOD: Duration = Duration::from_secs(10);

pub struct Journal {
    path: PathBuf,
    spool: Mutex<Spool>,
}

struct Spool {
    entries: BTreeMap<Uuid, Entry>,
    failed: bool,
}

struct Entry {
    row: ClientHistoryRow,
    dirty: bool,
}

impl Journal {
    pub fn open(path: PathBuf) -> io::Result<Arc<Self>> {
        private_file::private_dir(&path)?;
        private_file::sync_parent(&path)?;
        let mut spool = Spool {
            entries: BTreeMap::new(),
            failed: false,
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
                Ok(text) => decode(&text, id)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let mut row = decode(&private_file::read(&open_path)?, id)?;
                    row.ended_at = Some(now().max(row.started_at));
                    row.end_reason = Some("interrupted".to_owned());
                    row
                }
                Err(error) => return Err(error),
            };
            if row.ended_at.is_none() {
                row.ended_at = Some(now().max(row.started_at));
                row.end_reason = Some("interrupted".to_owned());
            }
            if spool.entries.len() >= CAPACITY {
                return Err(io::Error::other("client history journal is full"));
            }
            spool.entries.insert(id, Entry { row, dirty: true });
        }
        Ok(Arc::new(Self {
            path,
            spool: Mutex::new(spool),
        }))
    }

    fn start(self: &Arc<Self>, row: ClientHistoryRow) -> io::Result<Connection> {
        if row.ended_at.is_some() || !row.valid() {
            return Err(invalid());
        }
        let mut spool = self.spool.lock().map_err(|_| invalid())?;
        if spool.failed || spool.entries.len() >= CAPACITY {
            return Err(io::Error::other("client history journal unavailable"));
        }
        let id = row.id;
        // The start is complete before the TCP stream is exposed to the caller.
        self.save(&row, "open")?;
        spool.entries.insert(id, Entry { row, dirty: true });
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

    fn save(&self, row: &ClientHistoryRow, phase: &str) -> io::Result<()> {
        private_file::write_durable(
            &self.path.join(format!("{}.{phase}", row.id)),
            &serde_json::to_vec(row)?,
            false,
        )
    }

    fn close(&self, id: Uuid, bytes_from_client: u64, bytes_to_client: u64, reason: &str) {
        let Ok(mut spool) = self.spool.lock() else {
            return;
        };
        let Some(entry) = spool.entries.get_mut(&id) else {
            return;
        };
        let mut row = entry.row.clone();
        row.ended_at = Some(now().max(row.started_at));
        row.bytes_from_client = bytes_from_client;
        row.bytes_to_client = bytes_to_client;
        row.end_reason = Some(reason.to_owned());
        if self.save(&row, "closed").is_err() {
            spool.failed = true;
            tracing::error!("client history journal could not record a close");
            return;
        }
        *entry = Entry { row, dirty: true };
    }

    fn batch(&self) -> Vec<ClientHistoryRow> {
        self.spool
            .lock()
            .map(|spool| {
                spool
                    .entries
                    .values()
                    .filter(|entry| entry.dirty)
                    .take(CLIENT_HISTORY_BATCH)
                    .map(|entry| entry.row.clone())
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
        loop {
            tokio::time::sleep(PERIOD).await;
            let Some(state) = state.upgrade() else { return };
            let rows = self.batch();
            if rows.is_empty() {
                continue;
            }
            let command = CommandV2 {
                actor: Actor::Internal,
                at: now(),
                operation: None,
                if_match: None,
                mutation: Mutation::RecordClientHistory { rows: rows.clone() },
            };
            if matches!(state.propose(command).await, Ok(Applied::Empty)) {
                let journal = Arc::clone(&self);
                if !matches!(
                    tokio::task::spawn_blocking(move || journal.acknowledged(&rows)).await,
                    Ok(Ok(()))
                ) {
                    tracing::warn!("could not clear replicated client history receipts");
                }
            }
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid client history journal record",
    )
}

fn decode(text: &str, id: Uuid) -> io::Result<ClientHistoryRow> {
    let row: ClientHistoryRow = serde_json::from_str(text)?;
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
        }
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
