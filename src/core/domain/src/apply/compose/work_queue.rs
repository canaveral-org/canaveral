//! What runs and what waits for room, across every owner. It reads each
//! owner's own rules and explains them. It changes nothing.

use super::*;
use crate::apply::container::placement;
use crate::apply::environment::priority_preemption::{on_host, Room, Search, MAX_TRIALS};
use crate::apply::network::Gate;
use canaveral_domain_cluster::{
    allocation, make_room, missing_room, KeptWork, LevelKind, MissingRoom, PlacementNode,
    PriorityInterruption, PriorityLevels, RunningWork, WaitReason, WaitingWork, WorkKind,
    WorkPriority, WorkQueue, WorkRef, MAX_WAITING_SLOTS,
};
use mutation::{levels::ProjectLevels, PlacementHolds};
use std::collections::{BTreeMap, BTreeSet};

/// The most waiting work one answer explains, for borrowed work and for apps
/// and virtual machines each. Every entry is judged against every machine.
const WAITING_LIMIT: usize = 200;
const RUNNING_LIMIT: usize = 1_000;

/// A machine, its reservations, and the request as this machine would
/// reserve it.
type Host<'a> = (&'a Node, &'a CapacityLedger, PlacementRequest);

pub(super) struct Known {
    pub(super) work: WorkRef,
    project: ProjectScope,
    pub(super) until: Option<Timestamp>,
    interruption: Option<PriorityInterruption>,
    kept: Option<(KeptWork, u64, Timestamp)>,
}

/// The level of each piece of work, with one read for each project.
pub(in crate::apply) struct Ranks<'r, R> {
    reader: &'r R,
    levels: PriorityLevels,
    projects: BTreeMap<ProjectScope, ProjectLevels>,
}

impl<'r, R: Reader> Ranks<'r, R> {
    pub(in crate::apply) fn new(reader: &'r R) -> Decision<Self> {
        Ok(Self {
            reader,
            levels: mutation::levels::levels(reader)?,
            projects: BTreeMap::new(),
        })
    }

    fn project(&mut self, project: ProjectScope) -> StorageResult<&ProjectLevels> {
        use std::collections::btree_map::Entry;
        Ok(match self.projects.entry(project) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(ProjectLevels::read(self.reader, project)?),
        })
    }

    pub(in crate::apply) fn permanent(&mut self, value: &PermanentResource) -> Decision<usize> {
        let kind = match value.spec.workload {
            PermanentConfig::Vm(_) => LevelKind::Vm,
            _ => LevelKind::App,
        };
        self.project(value.project)?;
        Ok(self.projects[&value.project].rank(&self.levels, kind, value.id))
    }

    fn borrowed(&mut self, value: &EphemeralRequest) -> Decision<usize> {
        self.project(value.project)?;
        let maximum = self.projects[&value.project].maximum();
        Ok(environment::level_rank(&self.levels, &value.spec, maximum))
    }

    pub(super) fn shown(&self, rank: usize) -> WorkPriority {
        let level = &self.levels.levels[rank];
        WorkPriority {
            id: level.id,
            name: level.name.clone(),
        }
    }
}

impl Known {
    pub(super) fn borrowed(&self) -> bool {
        self.until.is_some()
    }
}

/// Reads the queue of the whole cluster for an operator, or of one project
/// for a reader of that project.
pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    project: Option<ProjectScope>,
    observed_at: Timestamp,
) -> Decision<WorkQueue> {
    let (operation, target) = match project {
        None => (OperationId::GetWorkQueue, Target::Installation),
        Some(project) => (OperationId::GetProjectWorkQueue, Target::Project(project)),
    };
    check(reader, identity, route(operation).action(), target)?;
    let mut sight = Sight::new(reader, identity);
    let mut ranks = Ranks::new(reader)?;
    let hosts = machines(reader)?;
    let mut queue = WorkQueue::default();
    let mut known = BTreeMap::new();
    let mut kept = Vec::new();
    for (node, ledger) in &hosts {
        for (&workload, reservation) in &ledger.reservations {
            let Some(work) = running(&mut ranks, workload, reservation.resources)? else {
                continue;
            };
            if project.is_none_or(|project| project == work.project)
                && (project.is_none() || sight.sees(work.project, work.borrowed())?)
            {
                let interruption = if sight.sees(work.project, work.borrowed())? {
                    work.interruption
                } else {
                    None
                };
                if let Some((state, sequence, since)) = work.kept {
                    kept.push((
                        sequence,
                        WaitingWork {
                            work: sight.shown(&work)?,
                            position: None,
                            since: Some(since),
                            reason: if state == KeptWork::Resuming {
                                WaitReason::Room
                            } else {
                                WaitReason::NotReady
                            },
                            kept_state: Some(state),
                            priority_interruption: interruption,
                            room: None,
                        },
                    ));
                } else if queue.running.len() == RUNNING_LIMIT {
                    queue.truncated = true;
                } else {
                    queue.running.push(RunningWork {
                        work: sight.shown(&work)?,
                        node_id: (project.is_none() || !work.borrowed()).then_some(node.id),
                        until: work.until,
                        priority_interruption: interruption,
                    });
                }
            }
            known.insert(workload, work);
        }
    }
    let judge = Judge {
        reader,
        hosts: &hosts,
        known: &known,
        clock: maintenance::clock(reader)?.at,
        gate: Gate::Committed,
        observed_at,
        project,
    };
    permanent_waiting(&judge, &mut ranks, &mut sight, &mut queue)?;
    let borrowed = match project {
        None => true,
        Some(project) => sight.sees(project, true)?,
    };
    if borrowed {
        kept.sort_by_key(|(sequence, row)| {
            (
                row.kept_state != Some(KeptWork::Resuming),
                ranks.levels.rank(row.work.level.id),
                *sequence,
            )
        });
        let borrowed_start = queue.waiting.len();
        let resuming = kept.partition_point(|(_, row)| row.kept_state == Some(KeptWork::Resuming));
        let parked = kept.split_off(resuming);
        queue.waiting.extend(kept.into_iter().map(|(_, row)| row));
        borrowed_waiting(&judge, &ranks, &mut sight, &mut queue)?;
        for (index, row) in queue.waiting[borrowed_start..].iter_mut().enumerate() {
            row.position = Some(index as u32 + 1);
        }
        queue.waiting.extend(parked.into_iter().map(|(_, row)| row));
        if queue.waiting.len() > borrowed_start + WAITING_LIMIT {
            queue.waiting.truncate(borrowed_start + WAITING_LIMIT);
            queue.truncated = true;
        }
    }
    Ok(queue)
}

fn machines(reader: &impl Reader) -> Decision<Vec<(Node, CapacityLedger)>> {
    let (_, nodes) = cluster_nodes(reader)?;
    nodes
        .into_iter()
        .map(|node| {
            let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
            Ok((node, ledger))
        })
        .collect()
}

/// The copies of apps and virtual machines that wait for room, when that is
/// not what was noted last. One that fits now keeps its place until it has a
/// machine, but does not enter the list for that alone: it starts at once.
pub(in crate::apply) fn unnoted(
    reader: &impl Reader,
    identity: Identity,
    observed_at: Timestamp,
) -> Decision<Option<Vec<(Object, u16)>>> {
    scheduler_control(reader, identity)?;
    let noted: BTreeSet<_> = mutation::levels::waiting(reader)?
        .into_iter()
        .map(|slot| (slot.object, slot.replica))
        .collect();
    let hosts = machines(reader)?;
    let judge = Judge {
        reader,
        hosts: &hosts,
        known: &BTreeMap::new(),
        clock: maintenance::clock(reader)?.at,
        gate: Gate::Committed,
        observed_at,
        project: None,
    };
    let mut sight = Sight {
        reader,
        identity,
        projects: BTreeMap::new(),
    };
    let mut slots = BTreeSet::new();
    permanent_slots(&judge, |_, value, replica| {
        let Some((reason, _)) = permanent_reason(&judge, &mut sight, value, replica)? else {
            return Ok(true);
        };
        let slot = (permanent::resource_object(value), replica);
        let waits = match reason {
            WaitReason::Room
            | WaitReason::InterruptionSearchLimit
            | WaitReason::TooLarge
            | WaitReason::Machine => true,
            WaitReason::Turn => noted.contains(&slot),
            WaitReason::NotReady | WaitReason::Limit => false,
        };
        if waits {
            slots.insert(slot);
        }
        Ok(slots.len() < MAX_WAITING_SLOTS)
    })?;
    Ok((slots != noted).then(|| slots.into_iter().collect()))
}

/// The work behind a reservation, or nothing for one that no longer has any.
pub(super) fn running<R: Reader>(
    ranks: &mut Ranks<'_, R>,
    workload: Uuid,
    resources: Resources,
) -> Decision<Option<Known>> {
    let reader = ranks.reader;
    if let Some(value) = environment::assigned(reader, workload)? {
        let rank = ranks.borrowed(&value)?;
        return Ok(Some(borrowed_work(&value, ranks.shown(rank))));
    }
    let Some(slot) = mutation::replacement_reservation(reader, workload)? else {
        return Ok(None);
    };
    let value = match permanent::row(reader, slot.object) {
        Ok(value) => value,
        Err(Failure::Rejected(ErrorCode::NotFound)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let rank = ranks.permanent(&value)?;
    let mut work = permanent_work(&value, slot.replica, resources, ranks.shown(rank));
    if environment::priority_preemption::stopped(reader, slot.object, slot.replica)?.is_some() {
        work.interruption = Some(PriorityInterruption::Stopping);
    }
    Ok(Some(work))
}

fn borrowed_work(value: &EphemeralRequest, level: WorkPriority) -> Known {
    let interruption =
        value
            .lease
            .filter(|lease| lease.priority_interrupted)
            .and(match value.state {
                EphemeralState::PreemptionNotice => Some(PriorityInterruption::Notice),
                EphemeralState::Pausing => Some(PriorityInterruption::Pausing),
                EphemeralState::Paused | EphemeralState::Resuming => {
                    Some(PriorityInterruption::Paused)
                }
                EphemeralState::Preempted | EphemeralState::Destroyed => {
                    Some(PriorityInterruption::Stopped)
                }
                _ => None,
            });
    let otherwise = match value.state {
        EphemeralState::Paused => Some(KeptWork::Paused),
        EphemeralState::Resuming => Some(KeptWork::Resuming),
        EphemeralState::Preempted => Some(KeptWork::Stopped),
        _ => None,
    };
    Known {
        work: WorkRef {
            kind: match value.spec.kind {
                EphemeralKind::LinuxSandbox => WorkKind::Sandbox,
                EphemeralKind::Desktop => WorkKind::Desktop,
                EphemeralKind::MobileDevice => WorkKind::Simulator,
                EphemeralKind::BrowserSession => WorkKind::Browser,
            },
            organisation_id: value.project.organisation_id,
            project_id: Some(value.project.project_id),
            id: Some(value.id),
            name: None,
            replica: 0,
            level,
            resources: value.spec.resources,
        },
        project: value.project,
        until: Some(value.lease.map_or(value.spec.queue_deadline, |lease| {
            lease
                .kept_until
                .or(lease.notice_deadline)
                .unwrap_or(lease.deadline)
        })),
        interruption,
        kept: otherwise.map(|reason| {
            (
                reason,
                value.sequence,
                value
                    .lease
                    .and_then(|lease| lease.paused_since)
                    .unwrap_or(value.created_at),
            )
        }),
    }
}

pub(super) fn permanent_work(
    value: &PermanentResource,
    replica: u16,
    resources: Resources,
    level: WorkPriority,
) -> Known {
    Known {
        work: WorkRef {
            kind: match value.spec.workload {
                PermanentConfig::Vm(_) => WorkKind::Vm,
                _ => WorkKind::App,
            },
            organisation_id: value.project.organisation_id,
            project_id: Some(value.project.project_id),
            id: Some(value.id),
            name: Some(value.spec.name.clone()),
            replica,
            level,
            resources,
        },
        project: value.project,
        until: None,
        interruption: None,
        kept: None,
    }
}

/// Which projects the reader may look into. An operator without a role in a
/// project learns that its work takes room, and nothing else about it.
pub(super) struct Sight<'r, R> {
    reader: &'r R,
    identity: Identity,
    projects: BTreeMap<ProjectScope, (bool, bool)>,
}

impl<'r, R: Reader> Sight<'r, R> {
    pub(super) fn new(reader: &'r R, identity: Identity) -> Self {
        Self {
            reader,
            identity,
            projects: BTreeMap::new(),
        }
    }

    fn sees(&mut self, project: ProjectScope, borrowed: bool) -> Decision<bool> {
        let (permanent, ephemeral) = match self.projects.get(&project) {
            Some(known) => *known,
            None => {
                let may = |action| match check(
                    self.reader,
                    self.identity,
                    action,
                    Target::Project(project),
                ) {
                    Ok(()) => Ok(true),
                    Err(Failure::Rejected(_)) => Ok(false),
                    Err(error) => Err(error),
                };
                let sight = (may(Action::ReadPermanent)?, may(Action::ReadEphemeral)?);
                self.projects.insert(project, sight);
                sight
            }
        };
        Ok(if borrowed { ephemeral } else { permanent })
    }

    pub(super) fn shown(&mut self, known: &Known) -> Decision<WorkRef> {
        let mut work = known.work.clone();
        if !self.sees(known.project, known.borrowed())? {
            work.project_id = None;
            work.id = None;
            work.name = None;
        }
        Ok(work)
    }
}

struct Judge<'r, R> {
    reader: &'r R,
    hosts: &'r [(Node, CapacityLedger)],
    known: &'r BTreeMap<Uuid, Known>,
    clock: Timestamp,
    gate: Gate,
    observed_at: Timestamp,
    /// The project that reads, or `None` for the operator's view of all.
    project: Option<ProjectScope>,
}

impl<R: Reader> Judge<'_, R> {
    /// The machines `request` may be placed on, whatever they hold now.
    fn hosts(
        &self,
        mut request: impl FnMut(&Node) -> Decision<Option<PlacementRequest>>,
    ) -> Decision<Vec<Host<'_>>> {
        let mut hosts = Vec::new();
        for (node, ledger) in self.hosts {
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            if crate::protected_host_suspect(self.reader, actor)? {
                continue;
            }
            if let Some(request) = request(node)? {
                hosts.push((node, ledger, request));
            }
        }
        Ok(hosts)
    }

    /// Why work that is ready to start does not run yet. With no room, also
    /// what the machine that comes closest would have to lose. A project
    /// learns only what its own work could free: neither how full a machine
    /// is nor that others fill it.
    fn room(
        &self,
        hosts: &[Host<'_>],
        borrowed: bool,
        sight: &mut Sight<'_, R>,
    ) -> Decision<(WaitReason, Option<MissingRoom>)> {
        let mut too_large = false;
        let mut full = Vec::new();
        for (node, ledger, request) in hosts {
            let candidate = PlacementNode { node, ledger };
            if allocation(request, candidate).is_ok() {
                return Ok((WaitReason::Turn, None));
            }
            let mut empty = CapacityLedger::clone(ledger);
            empty.reservations.clear();
            match allocation(
                request,
                PlacementNode {
                    node,
                    ledger: &empty,
                },
            ) {
                Ok(_) => {
                    let missing = missing_room(request, candidate);
                    full.push((
                        share(missing, request.resources),
                        missing,
                        candidate,
                        request,
                    ));
                }
                Err(refusal) => {
                    too_large |= matches!(
                        refusal.reason,
                        ErrorCode::InsufficientCpu
                            | ErrorCode::InsufficientMemory
                            | ErrorCode::InsufficientDisk
                            | ErrorCode::InsufficientGpuMemory
                            | ErrorCode::InsufficientFailoverReserve
                    );
                }
            }
        }
        if full.is_empty() {
            let reason = if too_large {
                WaitReason::TooLarge
            } else {
                WaitReason::Machine
            };
            return Ok((reason, None));
        }
        full.sort_by_key(|(share, _, candidate, _)| (*share, candidate.node.id));
        for (_, missing, candidate, request) in &full {
            let leaving = self.leaving(candidate.ledger, borrowed);
            if let Some(ids) = make_room(request, *candidate, &leaving) {
                let held_by = ids
                    .iter()
                    .map(|id| sight.shown(&self.known[id]))
                    .collect::<Decision<_>>()?;
                return Ok((
                    WaitReason::Room,
                    Some(MissingRoom {
                        missing: self.project.is_none().then_some(*missing),
                        held_by,
                    }),
                ));
            }
        }
        let room = self.project.is_none().then(|| MissingRoom {
            missing: Some(full[0].1),
            held_by: Vec::new(),
        });
        Ok((WaitReason::Room, room))
    }

    /// Known work that takes the same kind of room on a machine: borrowed
    /// work by the deadline it ends at, the rest from small to large.
    fn leaving(&self, ledger: &CapacityLedger, borrowed: bool) -> Vec<Uuid> {
        let mut ids: Vec<_> = ledger
            .reservations
            .keys()
            .filter_map(|id| Some((self.known.get(id)?, *id)))
            .filter(|(known, _)| {
                known.borrowed() == borrowed
                    && self.project.is_none_or(|project| project == known.project)
            })
            .map(|(known, id)| {
                let resources = known.work.resources;
                let size = (resources.memory_bytes, resources.cpu_millicores);
                (known.until, size, id)
            })
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|(.., id)| id).collect()
    }
}

/// The largest part of any one resource that is missing, in thousandths of
/// what is asked.
fn share(missing: Resources, asked: Resources) -> u64 {
    [
        (missing.cpu_millicores, asked.cpu_millicores),
        (missing.memory_bytes, asked.memory_bytes),
        (missing.disk_bytes, asked.disk_bytes),
        (missing.gpu_memory_bytes, asked.gpu_memory_bytes),
    ]
    .map(|(missing, asked)| missing.saturating_mul(1_000) / asked.max(1))
    .into_iter()
    .max()
    .unwrap_or_default()
}

fn borrowed_waiting<R: Reader>(
    judge: &Judge<'_, R>,
    ranks: &Ranks<'_, R>,
    sight: &mut Sight<'_, R>,
    queue: &mut WorkQueue,
) -> Decision<()> {
    let (line, more) = environment::line(judge.reader, judge.project, judge.clock, WAITING_LIMIT)?;
    queue.truncated |= more;
    for (index, entry) in line.into_iter().enumerate() {
        let value = entry.request;
        let (reason, room) = if entry.limited {
            (WaitReason::Limit, None)
        } else {
            let request = value.spec.placement(value.project);
            let hosts = judge.hosts(|node| {
                Ok(
                    environment::open_to(judge.reader, node.id, judge.clock, &value)?
                        .then(|| request.clone()),
                )
            })?;
            judge.room(&hosts, true, sight)?
        };
        let reason = if entry.rank + 1 < ranks.levels.levels.len()
            && matches!(reason, WaitReason::Room | WaitReason::Machine)
            && environment::priority_preemption::search_limited(
                judge.reader,
                obj(
                    Collection::Ephemeral {
                        project: value.project,
                    },
                    value.id,
                ),
            )? {
            WaitReason::InterruptionSearchLimit
        } else {
            reason
        };
        queue.waiting.push(WaitingWork {
            work: sight.shown(&borrowed_work(&value, ranks.shown(entry.rank)))?,
            position: Some(index as u32 + 1),
            since: Some(value.created_at),
            reason,
            kept_state: None,
            priority_interruption: None,
            room,
        });
    }
    Ok(())
}

/// One copy of an app or virtual machine without a machine.
struct Slot {
    rank: usize,
    since: Option<Timestamp>,
    object: Object,
    project: ProjectScope,
    replica: u16,
}

/// Every copy without a machine, the highest level first and on one level the
/// longest waiting first.
fn permanent_line<R: Reader>(
    judge: &Judge<'_, R>,
    ranks: &mut Ranks<'_, R>,
) -> Decision<Vec<Slot>> {
    let since: BTreeMap<_, _> = mutation::levels::waiting(judge.reader)?
        .into_iter()
        .map(|slot| ((slot.object, slot.replica), slot.since))
        .collect();
    let mut line = Vec::new();
    permanent_slots(judge, |_, value, replica| {
        let object = permanent::resource_object(value);
        let since = since.get(&(object, replica)).copied();
        line.push(Slot {
            rank: ranks.permanent(value)?,
            since,
            object,
            project: value.project,
            replica,
        });
        Ok(true)
    })?;
    line.sort_unstable_by_key(|slot| {
        let since = slot.since.unwrap_or(Timestamp::MAX);
        (slot.rank, since, slot.project, slot.object.id, slot.replica)
    });
    Ok(line)
}

/// The first copy in line before `own` that a machine has room for now. The
/// scheduler starts that one first, so room goes to the highest level and
/// there to what waited longest. A copy that does not fit anywhere keeps
/// nothing from the ones behind it: apps have no end, so a machine kept free
/// for one could stay empty for ever.
pub(in crate::apply) fn first(
    reader: &impl Reader,
    identity: Identity,
    own: (Object, u16),
    time: PlacementTime,
    observed_at: Timestamp,
    tried: &[(Object, u16)],
) -> Decision<Option<(Object, u16)>> {
    scheduler_control(reader, identity)?;
    let Identity::Node(controller) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let hosts = machines(reader)?;
    let judge = Judge {
        reader,
        hosts: &hosts,
        known: &BTreeMap::new(),
        clock: maintenance::clock(reader)?.at,
        gate: Gate::Controller { controller, time },
        observed_at,
        project: None,
    };
    let mut sight = Sight {
        reader,
        identity,
        projects: BTreeMap::new(),
    };
    let mut line = permanent_line(&judge, &mut Ranks::new(reader)?)?;
    // A copy outside the line has nothing to wait for.
    let end = line
        .iter()
        .position(|slot| (slot.object, slot.replica) == own);
    line.truncate(end.unwrap_or(0));
    for slot in line {
        let copy = (slot.object, slot.replica);
        if tried.contains(&copy) {
            continue;
        }
        let stored = permanent::row(reader, slot.object)?;
        let value = permanent::slot_resource(reader, slot.object, &stored, slot.replica)?;
        let reason = permanent_reason(&judge, &mut sight, &value, slot.replica)?;
        if matches!(reason, Some((WaitReason::Turn, _)))
            || matches!(reason, Some((WaitReason::Room, _)))
                && priority_preemption(
                    reader,
                    identity,
                    slot.object,
                    slot.replica,
                    value.generation,
                    time,
                    observed_at,
                )?
                .is_some()
        {
            return Ok(Some(copy));
        }
    }
    Ok(None)
}

/// Lists the waiting apps and virtual machines in the order they get room.
fn permanent_waiting<R: Reader>(
    judge: &Judge<'_, R>,
    ranks: &mut Ranks<'_, R>,
    sight: &mut Sight<'_, R>,
    queue: &mut WorkQueue,
) -> Decision<()> {
    // Only what is shown is explained, so the highest levels never fall off
    // the end of the list.
    let mut shown = 0;
    for slot in permanent_line(judge, ranks)? {
        let Slot {
            rank,
            since,
            object,
            replica,
            ..
        } = slot;
        let stored = permanent::row(judge.reader, object)?;
        let value = permanent::slot_resource(judge.reader, object, &stored, replica)?;
        let Some((reason, room)) = permanent_reason(judge, sight, &value, replica)? else {
            continue;
        };
        if shown == WAITING_LIMIT {
            queue.truncated = true;
            break;
        }
        shown += 1;
        let resources = value.spec.replica_resources();
        let known = permanent_work(&value, replica, resources, ranks.shown(rank));
        queue.waiting.push(WaitingWork {
            work: sight.shown(&known)?,
            position: None,
            since,
            reason,
            kept_state: None,
            priority_interruption: if sight.sees(value.project, false)?
                && environment::priority_preemption::stopped(judge.reader, object, replica)?
                    .is_some()
            {
                Some(PriorityInterruption::Stopped)
            } else {
                None
            },
            room,
        });
    }
    Ok(())
}

/// Visits each copy of an app or virtual machine that should run and has no
/// machine, until `visit` returns false.
fn permanent_slots<R: Reader>(
    judge: &Judge<'_, R>,
    mut visit: impl FnMut(&PermanentResource, &PermanentResource, u16) -> Decision<bool>,
) -> Decision<()> {
    let collections = match judge.project {
        None => vec![Collection::PermanentReconcile],
        Some(project) => [PermanentKind::Service, PermanentKind::Vm]
            .map(|resource_kind| Collection::PermanentLive {
                project,
                resource_kind,
            })
            .into(),
    };
    for collection in collections {
        let mut after = None;
        loop {
            let rows = judge.reader.objects(collection, after, 128)?;
            let Some((last, _)) = rows.last() else {
                break;
            };
            after = Some(last.id);
            for (_, record) in rows {
                let value = match record {
                    Record::Resource(Resource::Permanent(value)) => *value,
                    Record::PermanentObject(object) => permanent::row(judge.reader, object)?,
                    _ => return Err(StoreError::Corrupt.into()),
                };
                if value.state != PermanentState::Desired
                    || matches!(value.spec.workload, PermanentConfig::Route(_))
                {
                    continue;
                }
                let object = permanent::resource_object(&value);
                // Extra copies wait for room like the service's own copies.
                let moves = container::moves::moves(judge.reader, object)?;
                let rollout = container::rollout::rollout(judge.reader, object)?;
                let extra = moves
                    .standins
                    .iter()
                    .filter(|(_, copy)| !container::moves::over(&value, &rollout, copy))
                    .map(|(slot, _)| *slot);
                for replica in (0..value.spec.replica_count()).chain(extra) {
                    let workload = permanent_assignment(object, replica);
                    if mutation::assignment_reserved(judge.reader, workload)? {
                        continue;
                    }
                    let slot = permanent::slot_resource(judge.reader, object, &value, replica)?;
                    if !visit(&value, &slot, replica)? {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

/// One copy represents the placement demand for a desired slot. A pending
/// home has its own demand. Once it is assigned, a rollout extra takes
/// precedence over a drain extra that covers the same home.
pub(in crate::apply) fn priority_copy(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> Decision<bool> {
    let count = value.spec.replica_count();
    if replica < count {
        return Ok(true);
    }
    let moves = container::moves::moves(reader, object)?;
    let Some(copy) = moves.standins.get(&replica) else {
        return Ok(false);
    };
    if copy.home < count
        && !mutation::assignment_reserved(reader, permanent_assignment(object, copy.home))?
    {
        return Ok(false);
    }
    let rollout = container::rollout::rollout(reader, object)?;
    let first = moves
        .standins
        .iter()
        .filter(|(_, other)| other.home == copy.home)
        .filter(|(_, other)| !container::moves::over(value, &rollout, other))
        .min_by_key(|(slot, other)| {
            (
                other.reason != crate::MoveReason::Change,
                other.replaces.is_none(),
                **slot,
            )
        });
    Ok(first.is_some_and(|(slot, _)| *slot == replica))
}

/// Make room only for a wanted slot that passes the usual readiness and host checks.
pub(in crate::apply) fn priority_preemption(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    replica: u16,
    generation: Version,
    time: PlacementTime,
    observed_at: Timestamp,
) -> Decision<Option<environment::priority_preemption::Scheduled>> {
    scheduler_control(reader, identity)?;
    let Identity::Node(controller) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let value = permanent::row(reader, object)?;
    let slot = permanent::slot_resource(reader, object, &value, replica)?;
    let workload = permanent_assignment(object, replica);
    let at = maintenance::clock(reader)?.at;
    if slot.generation != generation
        || slot.state != PermanentState::Desired
        || slot.spec.stopped()
        || !priority_copy(reader, object, &value, replica)?
        || !container::moves::wanted(reader, object, &value, replica)?
        || mutation::assignment_reserved(reader, workload)?
        || environment::permanent_hold_node(reader, workload, at)?.is_some()
    {
        return Ok(None);
    }
    let hosts = machines(reader)?;
    let judge = Judge {
        reader,
        hosts: &hosts,
        known: &BTreeMap::new(),
        clock: at,
        gate: Gate::Controller { controller, time },
        observed_at,
        project: None,
    };
    let Ok(hosts) = eligible_permanent_hosts(&judge, &slot, replica)? else {
        return Ok(None);
    };
    for (node, ledger, request) in &hosts {
        if allocation(request, PlacementNode { node, ledger }).is_ok()
            && placement::has_executor_slot(reader, ledger, request, Some(object), workload)?
        {
            return Ok(None);
        }
    }
    let mut ranks = Ranks::new(reader)?;
    let rank = ranks.permanent(&slot)?;
    let mut best: Option<environment::priority_preemption::Scheduled> = None;
    let mut search = Search::new(MAX_TRIALS);
    for (node, ledger, request) in hosts {
        if search.exhausted {
            return Ok(None);
        }
        if environment::priority_preemption::node_held(reader, node.id)? {
            continue;
        }
        let Room::AfterInterruption(victims) = on_host(
            reader,
            at,
            &ranks.levels,
            rank,
            PlacementNode { node, ledger },
            &request,
            Some((object, workload)),
            &mut search,
        )?
        else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|best| (victims.len(), node.id) < (best.count(), best.node))
        {
            let trigger = EphemeralPreemption::PermanentPriority {
                object,
                replica,
                generation,
                request,
            };
            best = Some(environment::priority_preemption::Scheduled::new(
                trigger, node.id, victims,
            ));
        }
    }
    Ok(best.filter(|_| !search.exhausted))
}

pub(in crate::apply) fn permanent_before_resume(
    reader: &impl Reader,
    host: PlacementNode<'_>,
    at: Timestamp,
    rank: usize,
    search: &mut Search,
) -> Decision<bool> {
    let hosts = [(host.node.clone(), host.ledger.clone())];
    let judge = Judge {
        reader,
        hosts: &hosts,
        known: &BTreeMap::new(),
        clock: at,
        gate: Gate::Committed,
        observed_at: at,
        project: None,
    };
    let mut ranks = Ranks::new(reader)?;
    let mut ahead = false;
    permanent_slots(&judge, |desired, value, replica| {
        let slot_rank = ranks.permanent(value)?;
        if slot_rank >= rank || value.spec.stopped() {
            return Ok(true);
        }
        let object = permanent::resource_object(value);
        if !priority_copy(reader, object, desired, replica)?
            || !container::moves::wanted(reader, object, desired, replica)?
        {
            return Ok(true);
        }
        let Ok(hosts) = eligible_permanent_hosts(&judge, value, replica)? else {
            return Ok(true);
        };
        for (_, _, request) in hosts {
            if on_host(
                reader,
                at,
                &ranks.levels,
                slot_rank,
                host,
                &request,
                Some((object, permanent_assignment(object, replica))),
                search,
            )?
            .can_start()
            {
                ahead = true;
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    Ok(ahead)
}

pub(in crate::apply) fn permanent_fits_elsewhere(
    reader: &impl Reader,
    value: &PermanentResource,
    replica: u16,
    at: Timestamp,
    held: Uuid,
) -> Decision<bool> {
    let machines = machines(reader)?;
    let judge = Judge {
        reader,
        hosts: &machines,
        known: &BTreeMap::new(),
        clock: at,
        gate: Gate::Committed,
        observed_at: at,
        project: None,
    };
    let Ok(hosts) = permanent_hosts(&judge, value, replica)? else {
        return Ok(false);
    };
    Ok(hosts.iter().any(|(node, ledger, request)| {
        node.id != held && allocation(request, PlacementNode { node, ledger }).is_ok()
    }))
}

/// Why one copy without a machine waits. `None` when it is not meant to run
/// now: it ended and its restart policy holds it back.
fn permanent_reason<R: Reader>(
    judge: &Judge<'_, R>,
    sight: &mut Sight<'_, R>,
    value: &PermanentResource,
    replica: u16,
) -> Decision<Option<(WaitReason, Option<MissingRoom>)>> {
    match permanent_hosts(judge, value, replica)? {
        Ok(hosts) => judge.room(&hosts, false, sight).map(Some),
        Err(reason) => Ok(reason.map(|reason| (reason, None))),
    }
}

/// Eligible hosts before counting room, or why this slot has no such hosts.
fn eligible_permanent_hosts<'a, R: Reader>(
    judge: &'a Judge<'a, R>,
    value: &PermanentResource,
    replica: u16,
) -> Decision<Result<Vec<Host<'a>>, Option<WaitReason>>> {
    let reader = judge.reader;
    let object = permanent::resource_object(value);
    if permanent::restart_blocked(reader, object, replica, value.generation)? {
        return Ok(Err(None));
    }
    let executor = placement::for_executor(reader, object, value)?;
    // Nothing on the cluster starts a virtual machine without a Linux guest
    // that it cannot restart on another machine, however much room there is.
    if !executor && permanent::protection(reader, object)? != PermanentProtection::FailoverProtected
    {
        return Ok(Err(Some(WaitReason::Machine)));
    }
    let volumes = storage::requirements(
        reader,
        object,
        value.project,
        &value.spec.volume_ids(),
        replica,
        None,
    )?;
    if matches!(volumes.access, VolumeAccess::Blocked(_)) {
        return Ok(Err(Some(WaitReason::NotReady)));
    }
    if executor && !placement::ready(reader, &environment::Quota, object, value)? {
        return Ok(Err(Some(WaitReason::NotReady)));
    }
    let hosts = judge.hosts(|node| {
        if executor {
            // The room is judged with the ledgers that are loaded already.
            let request = placement::host_request(
                reader,
                &environment::Holds,
                node,
                value,
                permanent_assignment(object, replica),
                volumes.node,
                judge.clock,
                judge.gate,
                true,
            )?;
            return Ok(request.ok());
        }
        let ready = permanent::cluster_vm_ready(reader, node, judge.observed_at)?;
        let request = value.spec.placement_for(value.project, node);
        let allowed = match request.as_ref() {
            Some(request)
                if ready
                    && volumes.node.is_none_or(|required| {
                        required
                            == (NodeActor {
                                node_id: node.id,
                                incarnation: node.cluster.incarnation,
                            })
                    }) =>
            {
                environment::Holds.allows(
                    reader,
                    node.id,
                    judge.clock,
                    permanent_assignment(object, replica),
                    request,
                )?
            }
            _ => false,
        };
        Ok(request.filter(|_| allowed))
    })?;
    Ok(Ok(hosts))
}

fn permanent_hosts<'a, R: Reader>(
    judge: &'a Judge<'a, R>,
    value: &PermanentResource,
    replica: u16,
) -> Decision<Result<Vec<Host<'a>>, Option<WaitReason>>> {
    let hosts = match eligible_permanent_hosts(judge, value, replica)? {
        Ok(hosts) => hosts,
        Err(reason) => return Ok(Err(reason)),
    };
    let reader = judge.reader;
    let object = permanent::resource_object(value);
    let assignment = permanent_assignment(object, replica);
    let had_hosts = !hosts.is_empty();
    let mut available = Vec::new();
    for host in hosts {
        if placement::has_executor_slot(reader, host.1, &host.2, Some(object), assignment)? {
            available.push(host);
        }
    }
    if had_hosts && available.is_empty() {
        return Ok(Err(Some(WaitReason::Room)));
    }
    Ok(Ok(available))
}
