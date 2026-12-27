//! What runs and what waits for room, across every owner. It reads each
//! owner's own rules and explains them. It changes nothing.

use super::*;
use crate::apply::container::placement::{self, HostVerdict};
use crate::apply::mutation::PlacementHolds;
use crate::apply::network::Gate;
use canaveral_domain_cluster::{
    allocation, make_room, missing_room, MissingRoom, PlacementNode, RunningWork, WaitReason,
    WaitingWork, WorkKind, WorkQueue, WorkRef,
};
use std::collections::BTreeMap;

/// The most waiting work one answer explains, for borrowed work and for apps
/// and virtual machines each. Every entry is judged against every machine.
const WAITING_LIMIT: usize = 200;
const RUNNING_LIMIT: usize = 1_000;

/// A machine, its reservations, and the request as this machine would
/// reserve it.
type Host<'a> = (&'a Node, &'a CapacityLedger, PlacementRequest);

struct Known {
    work: WorkRef,
    project: ProjectScope,
    until: Option<Timestamp>,
}

impl Known {
    fn borrowed(&self) -> bool {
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
    let mut sight = Sight {
        reader,
        identity,
        projects: BTreeMap::new(),
    };
    let (_, nodes) = cluster_nodes(reader)?;
    let mut hosts = Vec::new();
    for node in nodes {
        let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
        hosts.push((node, ledger));
    }
    let mut queue = WorkQueue::default();
    let mut known = BTreeMap::new();
    for (node, ledger) in &hosts {
        for (&workload, reservation) in &ledger.reservations {
            let Some(work) = running(reader, workload, reservation.resources)? else {
                continue;
            };
            if project.is_none_or(|project| project == work.project)
                && (project.is_none() || sight.sees(work.project, work.borrowed())?)
            {
                if queue.running.len() == RUNNING_LIMIT {
                    queue.truncated = true;
                } else {
                    queue.running.push(RunningWork {
                        work: sight.shown(&work)?,
                        node_id: (project.is_none() || !work.borrowed()).then_some(node.id),
                        until: work.until,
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
        observed_at,
        project,
    };
    permanent_waiting(&judge, &mut sight, &mut queue)?;
    let borrowed = match project {
        None => true,
        Some(project) => sight.sees(project, true)?,
    };
    if borrowed {
        borrowed_waiting(&judge, &mut sight, &mut queue)?;
    }
    Ok(queue)
}

/// The work behind a reservation, or nothing for one that no longer has any.
fn running(reader: &impl Reader, workload: Uuid, resources: Resources) -> Decision<Option<Known>> {
    if let Some(value) = environment::assigned(reader, workload)? {
        return Ok(Some(borrowed_work(&value)));
    }
    let Some(slot) = mutation::replacement_reservation(reader, workload)? else {
        return Ok(None);
    };
    let value = match permanent::row(reader, slot.object) {
        Ok(value) => value,
        Err(Failure::Rejected(ErrorCode::NotFound)) => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(permanent_work(&value, slot.replica, resources)))
}

fn borrowed_work(value: &EphemeralRequest) -> Known {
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
            resources: value.spec.resources,
        },
        project: value.project,
        until: Some(
            value
                .lease
                .map_or(value.spec.queue_deadline, |lease| lease.deadline),
        ),
    }
}

fn permanent_work(value: &PermanentResource, replica: u16, resources: Resources) -> Known {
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
            resources,
        },
        project: value.project,
        until: None,
    }
}

/// Which projects the reader may look into. An operator without a role in a
/// project learns that its work takes room, and nothing else about it.
struct Sight<'r, R> {
    reader: &'r R,
    identity: Identity,
    projects: BTreeMap<ProjectScope, (bool, bool)>,
}

impl<R: Reader> Sight<'_, R> {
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

    fn shown(&mut self, known: &Known) -> Decision<WorkRef> {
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
        queue.waiting.push(WaitingWork {
            work: sight.shown(&borrowed_work(&value))?,
            position: Some(index as u32 + 1),
            since: Some(value.created_at),
            reason,
            room,
        });
    }
    Ok(())
}

fn permanent_waiting<R: Reader>(
    judge: &Judge<'_, R>,
    sight: &mut Sight<'_, R>,
    queue: &mut WorkQueue,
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
                for replica in 0..value.spec.replica_count() {
                    let workload =
                        permanent_assignment(permanent::resource_object(&value), replica);
                    if mutation::assignment_reserved(judge.reader, workload)? {
                        continue;
                    }
                    let Some((reason, room)) = permanent_reason(judge, sight, &value, replica)?
                    else {
                        continue;
                    };
                    if queue.waiting.len() == WAITING_LIMIT {
                        queue.truncated = true;
                        return Ok(());
                    }
                    let resources = value.spec.replica_resources();
                    queue.waiting.push(WaitingWork {
                        work: sight.shown(&permanent_work(&value, replica, resources))?,
                        position: None,
                        since: None,
                        reason,
                        room,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Why one copy without a machine waits. `None` when it is not meant to run
/// now: it ended and its restart policy holds it back.
fn permanent_reason<R: Reader>(
    judge: &Judge<'_, R>,
    sight: &mut Sight<'_, R>,
    value: &PermanentResource,
    replica: u16,
) -> Decision<Option<(WaitReason, Option<MissingRoom>)>> {
    let reader = judge.reader;
    let object = permanent::resource_object(value);
    if permanent::restart_blocked(reader, object, replica, value.generation)? {
        return Ok(None);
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
        return Ok(Some((WaitReason::NotReady, None)));
    }
    let service = matches!(value.spec.workload, PermanentConfig::Service(_));
    if service && !placement::ready(reader, &environment::Quota, object, value)? {
        return Ok(Some((WaitReason::NotReady, None)));
    }
    let protected =
        permanent::protection(reader, object)? == PermanentProtection::FailoverProtected;
    let hosts = judge.hosts(|node| {
        let request = value.spec.placement_for(value.project, node);
        let suitable = if service {
            matches!(
                placement::host_verdict(
                    reader,
                    &environment::Holds,
                    node,
                    value,
                    permanent_assignment(object, replica),
                    volumes.node,
                    judge.clock,
                    Gate::Committed,
                )?,
                HostVerdict::Candidate(_)
            )
        } else if protected {
            permanent::cluster_vm_ready(reader, node, judge.observed_at)?
        } else {
            let assignment = permanent_assignment(object, replica);
            volumes.node.is_none_or(|actor| actor.node_id == node.id)
                && match &request {
                    Some(request) => environment::Holds.allows(
                        reader,
                        node.id,
                        judge.clock,
                        assignment,
                        request,
                    )?,
                    None => false,
                }
        };
        Ok(request.filter(|_| suitable))
    })?;
    judge.room(&hosts, false, sight).map(Some)
}
