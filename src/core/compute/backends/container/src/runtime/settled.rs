//! Forgetting finished executions, so a host never fills up with them.
//!
//! A record of a finished execution refuses a late or repeated command for
//! it. It can go only once control has settled the execution: from a
//! committed read, control never asks this host about it again. The host
//! keeps that word as a floor, in the same checkpoint that drops the
//! records, and the floor refuses the command from then on.

use super::*;

#[derive(Deserialize, Serialize)]
pub(super) struct Settled {
    /// Permits are numbered per installation, so the floor holds only for the
    /// identity it was read for.
    host: HostIdentity,
    /// Every permit up to this one is settled, except those in `open`.
    through: Id,
    open: BTreeSet<Id>,
}

impl Settled {
    fn covers(&self, permit: Id) -> bool {
        permit <= self.through && !self.open.contains(&permit)
    }
}

impl Runtime {
    /// Names the host this runtime answers for. A floor another identity left
    /// is dropped: its numbers say nothing about this one's permits.
    pub fn bind_host(&mut self, host: HostIdentity) -> Result<(), Error> {
        self.journal.healthy()?;
        self.host = Some(host);
        if self
            .state
            .settled
            .take_if(|settled| settled.host != host)
            .is_some()
        {
            self.journal.store(&self.state)?;
        }
        Ok(())
    }

    /// Whether control settled this execution and its records may be gone.
    pub(super) fn settled(&self, execution: Execution) -> bool {
        self.state
            .settled
            .as_ref()
            .is_some_and(|settled| settled.covers(execution.permit))
    }

    pub(super) fn recorded(&self) -> BTreeSet<Execution> {
        let entries = self.state.replicas.iter().map(|entry| entry.execution);
        let receipts = self.state.receipts.values();
        entries
            .chain(receipts.map(|receipt| receipt.execution))
            .collect()
    }

    /// The service executions with nothing left to do here. One of another
    /// kind, or of a kind this release does not know, is never among them.
    fn finished_services(&self) -> BTreeSet<Execution> {
        let mut finished = self.recorded();
        for entry in &self.state.replicas {
            if entry.phase != Phase::Destroyed || entry.pending.is_some() || entry.kind.is_some() {
                finished.remove(&entry.execution);
            }
        }
        for (operation, receipt) in &self.state.receipts {
            if receipt.kind.is_some() || self.state.cache_prunes.contains_key(operation) {
                finished.remove(&receipt.execution);
            }
        }
        finished
    }

    /// How many finished services this journal still holds records of.
    pub fn finished(&self) -> usize {
        self.finished_services().len()
    }

    /// Drops the records of finished services that control has settled, and
    /// returns how many finished ones remain. `through` and `open` come from
    /// one committed read of this host's permits: control never asks again
    /// about a service permit up to `through` that is not in `open`. An
    /// answer stays true, so a late one is only less complete. `busy` names
    /// the permits this host still works on.
    pub fn forget_settled(
        &mut self,
        through: Id,
        open: &BTreeSet<Execution>,
        busy: impl Fn(Id) -> bool,
    ) -> Result<usize, Error> {
        self.journal.healthy()?;
        let host = self.host.ok_or(Error::AuthorityFloor)?;
        let finished = self.finished_services();
        let listed: BTreeSet<_> = open.iter().map(|execution| execution.permit).collect();
        let forgotten: BTreeSet<_> = finished
            .iter()
            .copied()
            .filter(|done| {
                done.permit <= through
                    && !listed.contains(&done.permit)
                    && !busy(done.permit)
                    // Its tombstone refuses an older start of the same slot.
                    && !open
                        .iter()
                        .any(|other| other.same_slot(*done) && other.permit < done.permit)
            })
            .collect();
        let Some(last) = forgotten.iter().map(|done| done.permit).max() else {
            return Ok(finished.len());
        };
        // The floor claims no more than this removal needs, never falls, and
        // never opens what an earlier one settled.
        let through = self
            .state
            .settled
            .as_ref()
            .map_or(last, |settled| settled.through.max(last));
        let settled = self.state.settled.as_ref();
        let open = self
            .recorded()
            .difference(&forgotten)
            .map(|kept| kept.permit)
            .chain(listed)
            .filter(|kept| *kept <= through && !settled.is_some_and(|last| last.covers(*kept)))
            .collect();
        self.state.settled = Some(Settled {
            host,
            through,
            open,
        });
        self.state
            .receipts
            .retain(|_, receipt| !forgotten.contains(&receipt.execution));
        self.state
            .replicas
            .retain(|entry| !forgotten.contains(&entry.execution));
        self.journal.store(&self.state)?;
        Ok(finished.len() - forgotten.len())
    }
}
