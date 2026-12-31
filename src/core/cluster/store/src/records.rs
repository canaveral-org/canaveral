use crate::database::{decode, encode, sql_error, sql_index};
use canaveral_domain::persistence::{
    Reader, Record, RecordKey, RenewalRosterEvidence, Transaction, installation_epoch,
    lease_inventory_row, node_row, object_index,
};
use canaveral_domain::{
    Change, ChangeRecord, Collection, Cursor, Node, Object, PHASE_ZERO_CHANGE_RETENTION,
    StorageResult, StoreError, Subject,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Default)]
struct CommandWrites {
    nodes: BTreeMap<Uuid, Option<Node>>,
    retired_vms: Vec<Uuid>,
}

pub(crate) struct Rows<'db> {
    connection: &'db Connection,
    writes: Option<CommandWrites>,
    renewal_roster: Option<RenewalRosterEvidence>,
    #[cfg(test)]
    fault: Option<&'db crate::tests::Fault>,
    #[cfg(test)]
    byte_counts: Option<&'db RowBytes>,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct RowBytes {
    pub(crate) read: std::cell::Cell<usize>,
    pub(crate) written: std::cell::Cell<usize>,
}

impl<'db> Rows<'db> {
    pub(crate) fn new(
        connection: &'db Connection,
        #[cfg(test)] fault: Option<&'db crate::tests::Fault>,
    ) -> Self {
        Self {
            connection,
            writes: None,
            renewal_roster: None,
            #[cfg(test)]
            fault,
            #[cfg(test)]
            byte_counts: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_byte_counts(mut self, counts: &'db RowBytes) -> Self {
        self.byte_counts = Some(counts);
        self
    }

    pub(crate) fn with_renewal_roster(mut self, evidence: Option<RenewalRosterEvidence>) -> Self {
        self.renewal_roster = evidence;
        self
    }

    pub(crate) fn track_command_writes(&mut self) {
        self.writes = Some(CommandWrites::default());
    }

    /// Actual retirement staged by this apply, never inferred from an
    /// accepted receipt or version-conflict response.
    pub(crate) fn retired_vms(&self) -> &[Uuid] {
        self.writes
            .as_ref()
            .map_or(&[], |writes| &writes.retired_vms)
    }

    pub(crate) fn node_writes(&self) -> Option<&BTreeMap<Uuid, Option<Node>>> {
        self.writes
            .as_ref()
            .map(|writes| &writes.nodes)
            .filter(|writes| !writes.is_empty())
    }

    pub(crate) fn node(&self, id: Uuid) -> StorageResult<Option<Node>> {
        node_row(self, id)
    }
}

impl Rows<'_> {
    /// Traverse both sides of the committed lease index. A visitor can stop
    /// after a refusal. Unknown inventory is a storage error.
    pub(crate) fn visit_lease_inventory(
        &self,
        mut visit: impl FnMut(canaveral_domain::persistence::LeaseLedger) -> StorageResult<bool>,
    ) -> StorageResult<bool> {
        // The pinned JSON key format puts both lease_admission and lease_permit
        // in this byte range. Stream the primary index without scanning unrelated
        // collections or using the caller's claimed list as an inventory.
        let mut statement = self
            .connection
            .prepare("SELECT key FROM records WHERE key >= ?1 AND key < ?2")
            .map_err(sql_error)?;
        let mut keys = statement
            .query([
                br#"{"kind":"lease_"#.as_slice(),
                br#"{"kind":"lease`"#.as_slice(),
            ])
            .map_err(sql_error)?;
        while let Some(row) = keys.next().map_err(sql_error)? {
            let key: RecordKey = decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?;
            let Some(ledger) = lease_inventory_row(self, &key)? else {
                continue;
            };
            if !visit(ledger)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn control_state(&self) -> StorageResult<crate::replication::ControlState> {
        crate::replication::control_state(self.connection)
    }
    pub(crate) fn applied_departure(
        &self,
        node: uuid::Uuid,
    ) -> StorageResult<Option<crate::replication::LogPosition>> {
        crate::replication::applied_departure(self.connection, node)
    }
    pub(crate) fn last_applied(&self) -> StorageResult<Option<crate::raft::LogId>> {
        crate::raft::last_applied(self.connection)
    }
    pub(crate) fn applied_membership(
        &self,
    ) -> StorageResult<Option<(crate::raft::LogId, crate::raft::Membership)>> {
        let Some(applied) = self.last_applied()? else {
            return Ok(None);
        };
        let membership = crate::database::raft_state(self.connection, crate::raft::MEMBERSHIP)?
            .ok_or(StoreError::Corrupt)?;
        Ok(Some((applied, membership)))
    }
}

impl Reader for Rows<'_> {
    fn renewal_roster(&self) -> Option<RenewalRosterEvidence> {
        self.renewal_roster
    }

    fn has_active_protected_execution(
        &self,
        node: canaveral_domain::NodeActor,
    ) -> StorageResult<bool> {
        let epoch = installation_epoch(self)?;
        self.visit_lease_inventory(|ledger| {
            let execution = ledger.admission().execution;
            Ok(ledger.retired() || execution.node != node || execution.epoch != epoch)
        })
        .map(|scanned_all| !scanned_all)
    }

    fn get(&self, key: &RecordKey) -> StorageResult<Option<Record>> {
        self.connection
            .prepare_cached("SELECT data FROM records WHERE key = ?1")
            .map_err(sql_error)?
            .query_row([encode(key)?], |row| row.get::<_, Vec<u8>>(0))
            .optional()
            .map_err(sql_error)?
            .map(|data| {
                #[cfg(test)]
                if let Some(counts) = self.byte_counts {
                    counts.read.set(counts.read.get() + data.len());
                }
                decode(&data)
            })
            .transpose()
    }

    fn ephemeral_assignment_ids(
        &self,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<Uuid>> {
        // The stored JSON keys share this prefix and use fixed-width UUID
        // strings. Seek on the existing primary key, including on resume.
        let lower = match after {
            Some(id) => encode(&RecordKey::EphemeralAssignment(id))?,
            None => br#"{"kind":"ephemeral_assignment","#.to_vec(),
        };
        let upper = encode(&RecordKey::EphemeralAssignment(Uuid::from_u128(u128::MAX)))?;
        let mut statement = self
            .connection
            .prepare("SELECT key FROM records WHERE key > ?1 AND key <= ?2 ORDER BY key LIMIT ?3")
            .map_err(sql_error)?;
        let mut rows = statement
            .query(params![
                lower,
                upper,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])
            .map_err(sql_error)?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().map_err(sql_error)? {
            let RecordKey::EphemeralAssignment(id) =
                decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?
            else {
                return Err(StoreError::Corrupt);
            };
            ids.push(id);
        }
        Ok(ids)
    }

    fn objects(
        &self,
        collection: Collection,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<(Object, Record)>> {
        // Use the empty blob as the lower bound for the first page. It sorts
        // before every valid UUID, including nil.
        let after = after
            .as_ref()
            .map_or(&[][..], |id| id.as_bytes().as_slice());
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT object_id, data FROM records WHERE collection = ?1 AND object_id > ?2
             ORDER BY object_id LIMIT ?3",
            )
            .map_err(sql_error)?;
        let mut rows = statement
            .query(params![
                encode(&collection)?,
                after,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])
            .map_err(sql_error)?;
        let mut objects = Vec::new();
        while let Some(row) = rows.next().map_err(sql_error)? {
            let id = Uuid::from_slice(
                row.get_ref(0)
                    .map_err(sql_error)?
                    .as_blob()
                    .map_err(|_| StoreError::Corrupt)?,
            )
            .map_err(|_| StoreError::Corrupt)?;
            let data: Vec<u8> = row.get(1).map_err(sql_error)?;
            #[cfg(test)]
            if let Some(counts) = self.byte_counts {
                counts.read.set(counts.read.get() + data.len());
            }
            let record = decode(&data)?;
            objects.push((Object { collection, id }, record));
        }
        Ok(objects)
    }

    fn next_object_id(
        &self,
        collection: Collection,
        after: Option<Uuid>,
    ) -> StorageResult<Option<Uuid>> {
        let lower_bound = after
            .as_ref()
            .map_or(&[][..], |id| id.as_bytes().as_slice());
        self.connection
            .query_row(
                "SELECT object_id FROM records WHERE collection = ?1 AND object_id > ?2
                 ORDER BY object_id LIMIT 1",
                params![encode(&collection)?, lower_bound],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(sql_error)?
            .map(|bytes| Uuid::from_slice(&bytes).map_err(|_| StoreError::Corrupt))
            .transpose()
    }

    fn change_bounds(&self) -> StorageResult<(Cursor, Cursor)> {
        self.connection
            .prepare_cached("SELECT floor, latest FROM change_bounds WHERE singleton = 1")
            .map_err(sql_error)?
            .query_row([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(sql_error)
            .and_then(|(floor, latest)| Ok((Cursor(unsigned(floor)?), Cursor(unsigned(latest)?))))
    }

    fn change_rows(&self, after: Cursor, limit: usize) -> StorageResult<Vec<ChangeRecord>> {
        let mut statement = self
            .connection
            .prepare("SELECT data FROM changes WHERE cursor > ?1 ORDER BY cursor LIMIT ?2")
            .map_err(sql_error)?;
        let mut rows = statement
            .query(params![
                sql_index(after.0)?,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])
            .map_err(sql_error)?;
        let mut changes = Vec::new();
        while let Some(row) = rows.next().map_err(sql_error)? {
            changes.push(decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?);
        }
        Ok(changes)
    }
}

impl Transaction for Rows<'_> {
    fn put(&mut self, key: RecordKey, record: Record) -> StorageResult<()> {
        // A normal Raft entry cannot establish, replace or prune the epoch.
        if key == RecordKey::InstallationEpoch || matches!(record, Record::InstallationEpoch(_)) {
            return Err(StoreError::Corrupt);
        }
        if let RecordKey::Subject(Subject::Object(Object {
            collection: Collection::Nodes,
            id,
        })) = &key
        {
            if self
                .writes
                .as_ref()
                .is_some_and(|writes| !writes.nodes.contains_key(id))
            {
                let before = self.node(*id)?;
                self.writes
                    .as_mut()
                    .expect("tracking command writes")
                    .nodes
                    .insert(*id, before);
            }
        }
        if let (Some(writes), RecordKey::LeaseAdmission(id), Record::LeaseLedger(ledger)) =
            (&mut self.writes, &key, &record)
        {
            if ledger.retired() && ledger.admission().binding == canaveral_domain::LeaseBinding::Vm
            {
                let generation = ledger.admission().execution.execution_generation;
                if generation != id.get() {
                    return Err(StoreError::Corrupt);
                }
                writes.retired_vms.push(generation);
            }
        }
        if key == RecordKey::RecoveryKey {
            crate::recovery::mirror_public_key(self.connection, &record)?;
        }
        let encoded_key = encode(&key)?;
        if record == Record::Pruned {
            self.connection
                .prepare_cached("DELETE FROM records WHERE key = ?1")
                .map_err(sql_error)?
                .execute([encoded_key])
                .map_err(sql_error)?;
            return Ok(());
        }
        let object = object_index(&key);
        let (collection, object_id) = match &object {
            Some(object) => (
                Some(encode(&object.collection)?),
                Some(object.id.as_bytes().as_slice()),
            ),
            None => (None, None),
        };
        let data = encode(&record)?;
        #[cfg(test)]
        if let Some(counts) = self.byte_counts {
            counts.written.set(counts.written.get() + data.len());
        }
        self.connection
            .prepare_cached(
                "INSERT INTO records (key, data, collection, object_id) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (key) DO UPDATE SET data = excluded.data",
            )
            .map_err(sql_error)?
            .execute(params![encoded_key, data, collection, object_id])
            .map_err(sql_error)?;
        #[cfg(test)]
        if let Some(fault) = self.fault {
            fault.reach(crate::tests::Point::MidApply);
        }
        Ok(())
    }

    fn append_change(&mut self, subject: Subject, change: Change) -> StorageResult<()> {
        let (previous_floor, latest) = self.change_bounds()?;
        let cursor = Cursor(latest.0.checked_add(1).ok_or(StoreError::Corrupt)?);
        // A restored store starts with an empty window above zero.
        let floor = cursor
            .0
            .saturating_sub(PHASE_ZERO_CHANGE_RETENTION as u64)
            .max(previous_floor.0);
        let data = encode(&ChangeRecord {
            cursor,
            subject,
            change,
        })?;
        #[cfg(test)]
        if let Some(counts) = self.byte_counts {
            counts.written.set(counts.written.get() + data.len());
        }
        self.connection
            .prepare_cached("INSERT INTO changes (cursor, data) VALUES (?1, ?2)")
            .map_err(sql_error)?
            .execute(params![sql_index(cursor.0)?, data])
            .map_err(sql_error)?;
        if floor > previous_floor.0 {
            self.connection
                .prepare_cached("DELETE FROM changes WHERE cursor <= ?1")
                .map_err(sql_error)?
                .execute([sql_index(floor)?])
                .map_err(sql_error)?;
        }
        self.connection
            .prepare_cached("UPDATE change_bounds SET floor = ?1, latest = ?2 WHERE singleton = 1")
            .map_err(sql_error)?
            .execute(params![sql_index(floor)?, sql_index(cursor.0)?])
            .map_err(sql_error)?;
        Ok(())
    }
}

fn unsigned(value: i64) -> StorageResult<u64> {
    u64::try_from(value).map_err(|_| StoreError::Corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_cursor_reads_keys_without_decoding_a_failed_record() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute(
                "CREATE TABLE records (collection BLOB, object_id BLOB, data BLOB)",
                [],
            )
            .unwrap();
        let collection = Collection::PermanentReconcile;
        let id = Uuid::from_u128(1);
        connection
            .execute(
                "INSERT INTO records VALUES (?1, ?2, ?3)",
                params![
                    encode(&collection).unwrap(),
                    id.as_bytes(),
                    &b"invalid record"[..]
                ],
            )
            .unwrap();
        let rows = Rows::new(&connection, None);
        assert!(matches!(
            rows.objects(collection, None, 1),
            Err(StoreError::Corrupt)
        ));
        assert_eq!(rows.next_object_id(collection, None).unwrap(), Some(id));
        assert_eq!(rows.next_object_id(collection, Some(id)).unwrap(), None);
    }
}
