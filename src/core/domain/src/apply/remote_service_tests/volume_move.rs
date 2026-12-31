//! A volume that moves while its service writes. The model below plays both
//! nodes, their disks and the controller, one committed command at a time,
//! so a test can cut a move at any point and see where it ends.

use super::*;
use crate::apply::scope::OwnerView;
use crate::container::{VisitAction, VisitPlacement, plan_visit};
use std::{cell::Cell, collections::BTreeSet};

const MOVE: Uuid = Uuid::from_u128(7_001);
const NEW_COPY: Uuid = Uuid::from_u128(7_002);
const KEEP: u64 = 60;
/// More steps than any of these scenarios needs.
const LIMIT: usize = 200;

struct Model {
    f: ServiceWithVolume,
    move_id: Uuid,
    seq: u64,
    /// What each engine volume holds: the number of the last write.
    disks: BTreeMap<(Uuid, Uuid), u64>,
    written: u64,
    /// Nodes that do not answer.
    away: BTreeSet<Uuid>,
    /// Every command that a node or the controller sends arrives twice.
    repeat: bool,
    /// No node has room for a new copy.
    full: bool,
}

impl Model {
    fn new() -> Self {
        let mut f = service_with_volume();
        let mut node = fixture_node(&f.tx, HOST);
        node.cluster.roles.host.insert(HostRole::Volume);
        node.cluster.budgets.volume_bytes = 4096;
        node.inventory.disk = Some(DiskInventory {
            total_bytes: 8192,
            available_bytes: 8192,
        });
        put_node(&mut f.tx, node);
        for host in [HOST, SECOND] {
            report_features(&mut f.tx, host, &[crate::VOLUME_MOVE_FEATURE]);
        }
        resource_reply(remote(
            &mut f.tx,
            CONTROL,
            RemotePlacement::ResolveImages {
                object: f.service,
                generation: 1,
                images: Some(images()),
                failure: None,
            },
        ));
        let mut model = Self {
            disks: [((SECOND.node_id, crate::volume_engine_id(f.volume)), 0)].into(),
            f,
            move_id: MOVE,
            seq: 100,
            written: 0,
            away: BTreeSet::new(),
            repeat: false,
            full: false,
        };
        model.settle();
        assert_eq!(model.writer(), Some(SECOND));
        model
    }

    fn send(&mut self, actor: Actor, version: Option<u64>, mutation: Mutation) -> Applied {
        self.seq += 1;
        let command = command(actor, self.seq, version, mutation);
        let applied = run(&mut self.f.tx, command.clone());
        if self.repeat {
            run(&mut self.f.tx, command);
        }
        self.check();
        applied
    }

    fn control(&mut self, action: RemotePlacement) -> Applied {
        let applied = remote(&mut self.f.tx, CONTROL, action.clone());
        if self.repeat {
            remote(&mut self.f.tx, CONTROL, action);
        }
        self.check();
        applied
    }

    fn read(&self, node: NodeActor, query: QueryKind) -> View {
        read_as(&self.f.tx, Actor::Node(node), query).unwrap()
    }

    fn volume(&self) -> Volume {
        let query = QueryKind::Get(Subject::Object(self.f.volume));
        let View::Resource(Resource::Volume(volume)) =
            read_as(&self.f.tx, self.f.owner, query).unwrap()
        else {
            panic!("missing volume")
        };
        *volume
    }

    fn status(&self) -> VolumeMoveStatus {
        self.volume().relocation.unwrap()
    }

    fn record(&self) -> Option<VolumeMove> {
        storage::moving::of(&self.f.tx, self.f.volume).unwrap()
    }

    fn current(&self) -> VolumeCopy {
        let object = self.f.volume;
        let View::VolumeCopy {
            copy: Some(copy), ..
        } = self.read(CONTROL, QueryKind::VolumeCopy { object })
        else {
            panic!("missing copy")
        };
        *copy
    }

    fn other(&self) -> Option<VolumeCopy> {
        self.record().and_then(|record| record.other)
    }

    /// The node whose copy the service holds.
    fn writer(&self) -> Option<NodeActor> {
        let copy = self.current();
        copy.attachment
            .filter(|attachment| attachment.attached && !copy.stale)
            .map(|_| copy.node)
    }

    fn key(&self, copy: VolumeCopy) -> (Uuid, Uuid) {
        (copy.node.node_id, copy.engine_volume(self.f.volume))
    }

    fn disk(&mut self, copy: VolumeCopy) -> &mut u64 {
        let key = self.key(copy);
        self.disks.get_mut(&key).expect("the engine has the copy")
    }

    /// Whether the node of the second copy still has it.
    fn keeps_other(&self) -> bool {
        self.other()
            .is_some_and(|copy| self.disks.contains_key(&self.key(copy)))
    }

    /// The node stops answering, and everyone has noticed.
    fn lose_sight(&mut self, node: NodeActor) {
        self.away.insert(node.node_id);
        self.pass(6);
    }

    /// One writer, never two, whatever the last command was.
    fn check(&self) {
        if let Some(other) = self.other() {
            assert!(other.attachment.is_none(), "{other:?}");
            assert_ne!(other.id, self.current().id);
            let floor = self.floor(other);
            assert!(!floor.attach_authorized && !floor.deleted, "{floor:?}");
        }
        assert!(!self.floor(self.current()).deleted);
        if self.status_phase() == Some(VolumeMovePhase::Finishing) {
            let grants = |step: &VolumeRequirements| step.access == VolumeAccess::Ready;
            let View::PermanentExecution(view) = self.read(
                CONTROL,
                QueryKind::PermanentExecution {
                    object: self.f.service,
                    replica: 0,
                },
            ) else {
                panic!("missing execution")
            };
            assert!(!grants(&view.volumes), "a writer may start: {view:?}");
        }
    }

    fn status_phase(&self) -> Option<VolumeMovePhase> {
        self.volume().relocation.map(|status| status.phase)
    }

    fn floor(&self, copy: VolumeCopy) -> VolumeEngineFloor {
        let floors = Collection::VolumeEngineFloors {
            node_id: copy.node.node_id,
        };
        let key = obj(floors, copy.engine_volume(self.f.volume));
        let Some(Record::VolumeEngineFloor(floor)) = self
            .f
            .tx
            .get(&RecordKey::Subject(Subject::Object(key)))
            .unwrap()
        else {
            panic!("missing floor for {copy:?}")
        };
        floor
    }

    fn start(&mut self, target: NodeActor) -> Applied {
        let version = self.volume().version;
        self.send(
            self.f.owner,
            Some(version),
            Mutation::StartVolumeMove {
                object: self.f.volume,
                id: self.move_id,
                copy_id: NEW_COPY,
                node_id: target.node_id,
                keep_seconds: KEEP,
            },
        )
    }

    fn stop_service(&mut self, stopped: bool) {
        let object = self.f.service;
        let version = permanent::row(&self.f.tx, object).ok().unwrap().version;
        let patch = serde_json::json!({"workload":{"config":{"stopped":stopped}}});
        let applied = self.send(self.f.owner, Some(version), patch_spec(object, patch));
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }

    fn cancel(&mut self) -> Applied {
        let object = self.f.volume;
        self.send(
            self.f.owner,
            None,
            Mutation::CancelVolumeMove {
                object,
                id: self.move_id,
            },
        )
    }

    fn give_up(&mut self) -> Applied {
        let object = self.f.volume;
        self.send(
            Actor::Node(CONTROL),
            None,
            Mutation::AdvanceVolumeMove {
                object,
                id: self.move_id,
                give_up: true,
            },
        )
    }

    fn remove_copy(&mut self, even_if_last: bool) -> Applied {
        let object = self.f.volume;
        self.send(
            self.f.owner,
            None,
            Mutation::RemoveVolumeMoveCopy {
                object,
                id: self.move_id,
                even_if_last,
            },
        )
    }

    fn move_report(&mut self, node: NodeActor, report: VolumeMoveReport) -> Applied {
        let object = self.f.volume;
        self.send(
            Actor::Node(node),
            None,
            Mutation::ReportVolumeMove {
                object,
                id: self.move_id,
                report,
            },
        )
    }

    /// The node comes back as another one, without what it had. While the
    /// service still holds room on it, it can only be removed.
    fn replace(&mut self, node: NodeActor) {
        let copies: Vec<_> = [Some(self.current()), self.other()]
            .into_iter()
            .flatten()
            .filter(|copy| copy.node == node)
            .map(|copy| copy.id)
            .collect();
        let mut plan = Plan::new(Applied::Empty);
        let live = storage::live_node_copies(&self.f.tx, node, &copies)
            .ok()
            .unwrap();
        storage::mark_node_copies_stale(&mut plan, &self.f.tx, node, &live)
            .ok()
            .unwrap();
        for (key, record) in plan.writes {
            self.f.tx.put(key, record).unwrap();
        }
        let mut next = fixture_node(&self.f.tx, node);
        let ledger =
            mutation::cluster_view::ledger(&OwnerView::reader(&self.f.tx), node.node_id).unwrap();
        if ledger.reservations.is_empty() {
            next.cluster.incarnation += 1;
        } else {
            next.cluster.state = NodeState::Removed;
        }
        put_node(&mut self.f.tx, next);
        self.away.insert(node.node_id);
        self.check();
    }

    /// Let the first part that can act do one thing.
    fn step(&mut self) -> bool {
        let away = |node: NodeActor| self.away.contains(&node.node_id);
        // The running service writes all the time.
        if self.writer().is_some_and(|node| !away(node)) {
            self.written += 1;
            let (current, written) = (self.current(), self.written);
            *self.disk(current) = written;
        }
        let there = [HOST, SECOND].map(|node| (!self.away.contains(&node.node_id)).then_some(node));
        for node in there.into_iter().flatten() {
            attest(&mut self.f.tx, node);
        }
        for node in there.into_iter().flatten() {
            if self.engine_step(node) || self.copy_step(node) || self.service_step(node) {
                return true;
            }
        }
        self.move_step() || self.placement_step()
    }

    fn settle(&mut self) {
        for _ in 0..LIMIT {
            if !self.step() {
                return;
            }
        }
        panic!("still busy: {:?} {:?}", self.volume(), self.record());
    }

    fn engine_step(&mut self, node: NodeActor) -> bool {
        let object = self.f.volume;
        let View::VolumeScan {
            object: Some(_), ..
        } = self.live_scan(node)
        else {
            return false;
        };
        let View::VolumeCopy {
            volume,
            copy: Some(copy),
        } = self.read(node, QueryKind::VolumeCopy { object })
        else {
            return false;
        };
        let key = (node.node_id, copy.engine_volume(object));
        let waits = copy.no_room && volume.state == VolumeState::Deleting;
        if let Some(dispatch) = copy.dispatch.filter(|_| !waits) {
            let event = match dispatch.operation {
                // The node says so once and then only tries again.
                VolumeOperation::Provision if self.full && copy.no_room => return false,
                VolumeOperation::Provision if self.full => VolumeEvent::NoRoom,
                VolumeOperation::Provision => {
                    self.disks.entry(key).or_insert(0);
                    VolumeEvent::Provisioned {
                        size_bytes: dispatch.size_bytes.unwrap(),
                    }
                }
                VolumeOperation::Attach { .. } => {
                    // Nothing that was written may be missing here.
                    assert_eq!(self.disks[&key], self.written, "a write was lost");
                    VolumeEvent::Attached
                }
                VolumeOperation::Detach => VolumeEvent::Detached {
                    proof_id: dispatch.proof_id,
                },
                VolumeOperation::Delete => {
                    self.disks.remove(&key);
                    VolumeEvent::Deleted
                }
                other => panic!("unexpected {other:?}"),
            };
            let report = VolumeReport {
                operation_id: dispatch.operation_id,
                copy_id: copy.id,
                generation: dispatch.generation,
                epoch: dispatch.epoch,
                sequence: copy.observed_sequence + 1,
                consumer: dispatch.consumer,
                event,
            };
            let applied = self.send(
                Actor::Node(node),
                None,
                Mutation::ReportVolume { object, report },
            );
            assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
            return true;
        }
        let operation = if volume.state == VolumeState::Deleting {
            VolumeOperation::Delete
        } else if !copy.provisioned {
            VolumeOperation::Provision
        } else {
            return false;
        };
        self.begin(node, &volume, &copy, operation);
        true
    }

    fn live_scan(&self, node: NodeActor) -> View {
        let mut after = None;
        loop {
            match self.read(node, QueryKind::VolumeScan { after }) {
                View::VolumeScan {
                    object: None,
                    next_after: Some(next),
                } => after = Some(next),
                view => return view,
            }
        }
    }

    fn begin(
        &mut self,
        node: NodeActor,
        volume: &Volume,
        copy: &VolumeCopy,
        operation: VolumeOperation,
    ) {
        let applied = self.send(
            Actor::Node(node),
            None,
            Mutation::BeginVolumeOperation {
                object: self.f.volume,
                copy_id: copy.id,
                generation: volume.generation,
                epoch: copy.epoch,
                operation,
            },
        );
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }

    fn copy_step(&mut self, node: NodeActor) -> bool {
        let View::VolumeMoveWork {
            work: Some(work), ..
        } = self.read(node, QueryKind::VolumeMoveWork { after: None })
        else {
            return false;
        };
        let (object, job) = *work;
        assert_eq!(object, self.f.volume);
        let record = self.record().unwrap();
        let access = Fingerprint::of(b"secret");
        let report = match (job.side, job.pass) {
            (VolumeMoveSide::Target, _) if job.access != Some(access) => {
                VolumeMoveReport::Access { digest: access }
            }
            (VolumeMoveSide::Target, pass) => {
                if self.away.contains(&job.peer.node_id) {
                    return false;
                }
                let content = *self.disk(self.current());
                *self.disk(record.other.unwrap()) = content;
                match pass {
                    VolumeMovePass::First => VolumeMoveReport::FirstCopied {
                        sent_bytes: 4096,
                        seconds: 5,
                    },
                    VolumeMovePass::Final if record.received.is_none() => {
                        VolumeMoveReport::Received {
                            digest: Fingerprint::of(&content.to_be_bytes()),
                        }
                    }
                    VolumeMovePass::Final => return false,
                }
            }
            (VolumeMoveSide::Source, VolumeMovePass::Final) if record.sent.is_none() => {
                let content = *self.disk(self.current());
                VolumeMoveReport::Sent {
                    proof: VolumeMoveProof {
                        epoch: job.floor.epoch,
                        digest: Fingerprint::of(&content.to_be_bytes()),
                    },
                }
            }
            (VolumeMoveSide::Source, _) => return false,
        };
        let applied = self.move_report(node, report);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        true
    }

    fn service_step(&mut self, node: NodeActor) -> bool {
        let View::RemoteVolumeWork { step, .. } = self.read(
            node,
            QueryKind::RemoteVolumeWork {
                after: None,
                enrolment_key: HOST_KEY.into(),
                controller: CONTROL,
                time: SAMPLE,
            },
        ) else {
            panic!("missing volume work")
        };
        match step.map(|step| *step) {
            Some(RemoteVolumeWork::Grant { work }) => {
                let applied = self.send(
                    Actor::Node(node),
                    None,
                    Mutation::GrantVolumeAttachments { work },
                );
                assert_eq!(applied, Applied::Empty);
                return true;
            }
            Some(RemoteVolumeWork::Prepare { .. }) => {
                let (volume, copy) = (self.volume(), self.current());
                let exposure = VolumeExposure::Path;
                self.begin(node, &volume, &copy, VolumeOperation::Attach { exposure });
                return true;
            }
            Some(RemoteVolumeWork::Release { .. }) => {
                let (volume, copy) = (self.volume(), self.current());
                self.begin(node, &volume, &copy, VolumeOperation::Detach);
                return true;
            }
            Some(RemoteVolumeWork::Grow { .. }) => panic!("nothing grows here"),
            None => {}
        }
        let Some(dispatch) = dispatch(&self.f.tx, node, None).0 else {
            return self.network_step(node);
        };
        let result = match dispatch.progress.map(|progress| progress.result) {
            // No images: the service must stop here.
            _ if dispatch.images.is_empty() => RemoteResult::Absent,
            None => RemoteResult::Accepted,
            Some(RemoteResult::Accepted) => RemoteResult::Started,
            Some(_) => return self.network_step(node),
        };
        let applied = self.control(RemotePlacement::Report {
            progress: RemoteProgress {
                work: dispatch.work,
                sequence: dispatch
                    .progress
                    .map_or(1, |progress| progress.sequence + 1),
                result,
            },
            enrolment_key: HOST_KEY.into(),
        });
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        true
    }

    /// The node confirms that nothing of the project's network is left. The
    /// service cannot come back to it before that.
    fn network_step(&mut self, node: NodeActor) -> bool {
        let project = self.f.service.collection.project().unwrap();
        let empty = committed_project_network(&self.f.tx, project)
            .unwrap()
            .is_some_and(|network| {
                let mut slices = network.slices();
                slices.any(|slice| slice.node == node && slice.empty)
            });
        if empty {
            confirm_network_cleanup(&mut self.f.tx, self.f.service, node);
            self.check();
        }
        empty
    }

    fn move_step(&mut self) -> bool {
        let View::VolumeMoves { items, .. } =
            self.read(CONTROL, QueryKind::VolumeMoves { after: None })
        else {
            panic!("missing moves")
        };
        let Some(step) = items.iter().find(|step| step.due) else {
            return false;
        };
        let applied = self.send(
            Actor::Node(CONTROL),
            None,
            Mutation::AdvanceVolumeMove {
                object: step.object,
                id: step.id,
                give_up: false,
            },
        );
        applied == Applied::Empty
    }

    fn placement_step(&mut self) -> bool {
        let object = self.f.service;
        let View::PermanentExecution(view) = self.read(
            CONTROL,
            QueryKind::PermanentExecution { object, replica: 0 },
        ) else {
            panic!("missing execution")
        };
        let mut action = plan_visit(&view, None, 0);
        if action == VisitAction::ReadPlacement {
            let View::ServicePlacement {
                images_pinned,
                registry_allowed,
                decision,
            } = placement(&self.f.tx, object, 0)
            else {
                panic!("missing placement")
            };
            let facts = VisitPlacement {
                images_pinned,
                registry_allowed,
                decision,
            };
            action = plan_visit(&view, Some(&facts), 0);
        }
        let generation = view.resource.generation;
        let action = match action {
            VisitAction::CleanupOffer { permit, .. } => RemotePlacement::Offer {
                object,
                replica: 0,
                generation: permit.generation,
                node: permit.node,
            },
            VisitAction::Release { .. } => RemotePlacement::Release { object, replica: 0 },
            VisitAction::Replace => RemotePlacement::Replace { object, replica: 0 },
            VisitAction::Reserve {
                node,
                ledger_revision,
            } => RemotePlacement::Reserve {
                object,
                replica: 0,
                generation,
                node,
                ledger_revision,
            },
            VisitAction::StartOffer { node } => RemotePlacement::Offer {
                object,
                replica: 0,
                generation,
                node,
            },
            VisitAction::ResolveImages { .. } => panic!("the move lost the images"),
            VisitAction::AwaitReport => {
                let before = self.f.tx.clone();
                lost_node::settle(&mut self.f.tx, object, 0);
                return self.f.tx.rows() != before.rows();
            }
            VisitAction::ReadPlacement | VisitAction::Done => return false,
        };
        let before = self.f.tx.clone();
        let applied = self.control(action);
        !matches!(applied, Applied::Rejected(_)) && self.f.tx.rows() != before.rows()
    }

    /// Let the time for which the previous copy is kept pass.
    fn wait_out(&mut self) {
        self.pass(KEEP);
    }

    fn pass(&mut self, seconds: u64) {
        let later = maintenance::clock(&self.f.tx).unwrap().at + seconds;
        maintenance::advance(&mut self.f.tx, later).unwrap();
    }

    /// The end of every story: one copy, with every write, and the service
    /// writing to it on `node`.
    fn assert_at(&self, node: NodeActor) {
        assert_eq!(self.writer(), Some(node), "{:?}", self.volume());
        assert_eq!(
            self.volume().spec.placement,
            VolumePlacement::Local {
                node_id: node.node_id
            }
        );
        assert!(self.record().is_none(), "{:?}", self.record());
        assert_eq!(self.disks.len(), 1, "{:?}", self.disks);
        for actor in [HOST, SECOND] {
            let ledger =
                mutation::cluster_view::ledger(&OwnerView::reader(&self.f.tx), actor.node_id)
                    .unwrap();
            let expected = if actor == node { 4096 } else { 0 };
            assert_eq!(ledger.volume_bytes(), expected);
        }
    }
}

fn moved() -> Model {
    let mut model = Model::new();
    let applied = model.start(HOST);
    assert!(
        matches!(applied, Applied::Resource(Resource::Volume(_))),
        "{applied:?}"
    );
    model
}

#[test]
fn a_volume_moves_with_every_write_and_its_old_copy_is_kept_for_a_while() {
    let mut model = moved();
    assert_eq!(model.status().phase, VolumeMovePhase::Copying);
    assert_eq!(
        model.writer(),
        Some(SECOND),
        "the service runs while it is copied"
    );
    model.settle();
    let status = model.status();
    assert_eq!(
        (status.phase, status.moved, status.failure),
        (VolumeMovePhase::Keeping, true, None)
    );
    assert_eq!(status.downtime_seconds, 35);
    assert_eq!(model.writer(), Some(HOST));
    assert_eq!(model.disks.len(), 2, "the previous copy is still there");
    model.wait_out();
    model.settle();
    assert_eq!(model.status().phase, VolumeMovePhase::Ended);
    model.assert_at(HOST);
}

/// While it changes nodes the service is not ready. That it was stays known,
/// so an edit in between does not make its settings look broken.
#[test]
fn a_move_remembers_that_the_service_was_ready() {
    let mut model = moved();
    let was_ready = |model: &Model| {
        let query = QueryKind::ServiceVersions(model.f.service);
        let View::ServiceVersions(versions) = read_as(&model.f.tx, model.f.owner, query).unwrap()
        else {
            panic!("missing versions")
        };
        versions.change.was_ready
    };
    assert!(was_ready(&model));
    while model.status().phase != VolumeMovePhase::Finishing {
        assert!(model.step(), "the move never restarts the service");
    }
    assert!(was_ready(&model));
}

#[test]
fn a_volume_can_return_to_the_node_it_left() {
    let mut model = moved();
    model.settle();
    model.wait_out();
    model.settle();
    let version = model.volume().version;
    let back = Mutation::StartVolumeMove {
        object: model.f.volume,
        id: id(7_003),
        copy_id: id(7_004),
        node_id: SECOND.node_id,
        keep_seconds: 0,
    };
    let applied = model.send(model.f.owner, Some(version), back);
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    model.move_id = id(7_003);
    model.settle();
    model.assert_at(SECOND);
}

/// Stop a move at every point it passes, and once more with every message
/// delivered twice.
fn at_every_step(interrupt: impl Fn(&mut Model) -> bool, end: impl Fn(&mut Model)) {
    at_every_step_from(moved, 15, interrupt, end);
}

fn at_every_step_from(
    begin: impl Fn() -> Model,
    least: usize,
    interrupt: impl Fn(&mut Model) -> bool,
    end: impl Fn(&mut Model),
) {
    for repeat in [false, true] {
        let mut cut = 0;
        loop {
            let mut model = begin();
            model.repeat = repeat;
            let mut done = false;
            for _ in 0..cut {
                if !model.step() {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
            if interrupt(&mut model) {
                model.settle();
                model.wait_out();
                model.settle();
                end(&mut model);
            }
            cut += 1;
        }
        assert!(cut > least, "a move has more steps than {cut}");
    }
}

fn assert_somewhere(model: &mut Model) {
    let node = if model.status().moved { HOST } else { SECOND };
    assert_eq!(model.status().phase, VolumeMovePhase::Ended);
    model.assert_at(node);
}

#[test]
fn a_move_that_is_cancelled_anywhere_ends_with_one_whole_volume() {
    at_every_step(
        |model| match model.cancel() {
            Applied::Rejected(ErrorCode::VolumeMoveFinished) => model.status().moved,
            Applied::Resource(Resource::Volume(_)) => !model.status().moved,
            other => panic!("unexpected {other:?}"),
        },
        assert_somewhere,
    );
}

#[test]
fn a_move_that_takes_too_long_anywhere_ends_with_one_whole_volume() {
    at_every_step(
        |model| {
            assert_eq!(model.give_up(), Applied::Empty);
            true
        },
        assert_somewhere,
    );
}

/// The move restarts what it stopped itself, and nothing else.
#[test]
fn a_service_that_is_stopped_anywhere_stays_stopped_until_a_person_starts_it() {
    at_every_step(
        |model| {
            model.stop_service(true);
            true
        },
        |model| {
            assert!(model.status().moved, "{:?}", model.status());
            assert_eq!(model.writer(), None);
            assert!(model.current().attachment.is_none());
            model.stop_service(false);
            model.settle();
            assert_somewhere(model);
        },
    );
}

#[test]
fn a_service_that_is_started_anywhere_runs_where_the_volume_ends() {
    let stopped = || {
        let mut model = Model::new();
        model.stop_service(true);
        model.settle();
        assert_eq!(model.writer(), None);
        let applied = model.start(HOST);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        model
    };
    at_every_step_from(
        stopped,
        5,
        |model| {
            assert_eq!(model.writer(), None);
            model.stop_service(false);
            true
        },
        |model| {
            assert!(model.status().moved, "{:?}", model.status());
            assert_somewhere(model);
        },
    );
}

#[test]
fn a_node_that_goes_away_anywhere_and_returns_does_not_lose_the_move() {
    for node in [HOST, SECOND] {
        at_every_step(
            |model| {
                model.away.insert(node.node_id);
                model.settle();
                model.away.clear();
                true
            },
            assert_somewhere,
        );
    }
}

#[test]
fn a_target_that_is_replaced_anywhere_never_takes_the_volume_with_it() {
    at_every_step(
        |model| {
            if model.status().moved {
                return false;
            }
            model.replace(HOST);
            model.settle();
            assert_eq!(model.writer(), Some(SECOND));
            // Nobody but an operator says that the lost copy is gone.
            let Some(lost) = model.other() else {
                return false;
            };
            assert!(lost.stale);
            assert_eq!(
                model.volume().relocation.unwrap().failure,
                Some(VolumeMoveFailure::TargetFailed)
            );
            true
        },
        |model| {
            assert_eq!(model.writer(), Some(SECOND));
            let lost = model.other().unwrap();
            let discard = Mutation::DiscardVolumeCopy {
                object: model.f.volume,
                copy_id: lost.id,
                epoch: lost.epoch,
            };
            let (operator, _) = put_person(&mut model.f.tx, 21, true);
            assert_eq!(model.send(operator, None, discard), Applied::Empty);
            model.disks.retain(|(node, _), _| *node == SECOND.node_id);
            model.assert_at(SECOND);
        },
    );
}

#[test]
fn a_source_that_is_replaced_keeps_both_copies_for_a_person() {
    at_every_step(
        |model| {
            if model.status().moved {
                return false;
            }
            model.replace(SECOND);
            true
        },
        |model| {
            assert!(model.current().stale);
            assert!(model.writer().is_none());
            // Neither time nor a failure is a reason to drop what may be the
            // last copy.
            let before = model.other();
            model.give_up();
            for failure in [VolumeMoveFailure::TargetFailed; 4]
                .into_iter()
                .chain([VolumeMoveFailure::TargetFull])
            {
                model.move_report(HOST, VolumeMoveReport::Failed { failure });
            }
            model.settle();
            assert_eq!(model.other(), before);
            assert!(model.status().phase.is_open());
            assert!(!model.status().moved, "stale data never becomes the volume");
        },
    );
}

/// The volume's own node is lost or goes away, and then everything that ends a
/// move happens. What the other node has stays until a person gives it up.
#[test]
fn losing_the_volume_anywhere_never_removes_the_other_copy() {
    for replaced in [true, false] {
        let had = Cell::new(false);
        at_every_step(
            |model| {
                let lost = model.current().node;
                had.set(model.keeps_other());
                if replaced {
                    model.replace(lost);
                } else {
                    model.lose_sight(lost);
                }
                model.settle();
                model.give_up();
                let failure = VolumeMoveFailure::TargetFull;
                model.move_report(HOST, VolumeMoveReport::Failed { failure });
                model.cancel();
                true
            },
            |model| {
                assert!(!had.get() || model.keeps_other(), "{:?}", model.record());
                if model.other().is_none() {
                    return;
                }
                assert_eq!(
                    model.remove_copy(false),
                    Applied::Rejected(ErrorCode::VolumeNotReady)
                );
                let applied = model.remove_copy(true);
                assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
                model.settle();
                assert_eq!(model.other(), None);
                assert_eq!(model.status().phase, VolumeMovePhase::Ended);
            },
        );
    }
}

/// The old node is away when the time is over, and the new one is lost before
/// it returns.
#[test]
fn a_removal_that_was_already_ordered_is_withheld_once_the_volume_is_lost() {
    for dispatched in [false, true] {
        let mut model = moved();
        model.settle();
        model.away.insert(SECOND.node_id);
        model.wait_out();
        model.settle();
        assert_eq!(model.status().phase, VolumeMovePhase::Removing);
        let begin = |model: &Model| {
            let copy = model.other().unwrap();
            Mutation::BeginVolumeOperation {
                object: model.f.volume,
                copy_id: copy.id,
                generation: copy
                    .dispatch
                    .map_or(model.volume().generation, |dispatch| dispatch.generation),
                epoch: copy.epoch,
                operation: VolumeOperation::Delete,
            }
        };
        if dispatched {
            let applied = model.send(Actor::Node(SECOND), None, begin(&model));
            assert!(matches!(applied, Applied::VolumeDispatch(_)), "{applied:?}");
        }
        model.replace(HOST);
        let object = model.f.volume;
        let View::VolumeCopy {
            volume,
            copy: Some(copy),
        } = model.read(SECOND, QueryKind::VolumeCopy { object })
        else {
            panic!("missing copy")
        };
        assert_eq!((volume.state, copy.dispatch), (VolumeState::Desired, None));
        assert_eq!(
            model.send(Actor::Node(SECOND), None, begin(&model)),
            Applied::Rejected(ErrorCode::VolumeNotReady)
        );
        model.away.remove(&SECOND.node_id);
        model.settle();
        let written = model.written;
        let other = model.other().unwrap();
        assert!(*model.disk(other) <= written);
        assert!(model.keeps_other());
    }
}

#[test]
fn the_old_copy_stays_while_the_new_node_is_away() {
    let mut model = moved();
    model.settle();
    model.lose_sight(HOST);
    model.wait_out();
    model.settle();
    assert!(!model.current().stale, "nobody has removed the node");
    assert_eq!(model.status().phase, VolumeMovePhase::Keeping);
    assert!(model.keeps_other());
    assert_eq!(
        model.remove_copy(false),
        Applied::Rejected(ErrorCode::VolumeNotReady)
    );
    model.away.clear();
    model.settle();
    model.assert_at(HOST);
}

#[test]
fn an_operator_can_write_off_both_copies_when_both_nodes_are_lost() {
    let mut model = moved();
    model.settle();
    model.replace(SECOND);
    model.replace(HOST);
    let (operator, _) = put_person(&mut model.f.tx, 21, true);
    let object = model.f.volume;
    for lost in [model.other().unwrap(), model.current()] {
        let View::VolumeRecovery(recovery) =
            read_as(&model.f.tx, operator, QueryKind::VolumeRecovery { object }).unwrap()
        else {
            panic!("missing recovery")
        };
        assert_eq!((recovery.copy_id, recovery.stale), (lost.id, true));
        let discard = Mutation::DiscardVolumeCopy {
            object,
            copy_id: recovery.copy_id,
            epoch: recovery.epoch,
        };
        model.seq += 1;
        let command = command(operator, model.seq, None, discard);
        assert_eq!(run(&mut model.f.tx, command), Applied::Empty);
    }
}

#[test]
fn a_copy_that_does_not_match_is_never_used() {
    let mut model = moved();
    while model.status().phase != VolumeMovePhase::Finishing || model.current().attachment.is_some()
    {
        assert!(model.step());
    }
    let epoch = model.current().epoch;
    for attempt in 0..crate::MAX_VOLUME_MOVE_FAILURES {
        assert_eq!(model.status().failure, None, "attempt {attempt}");
        let proof = VolumeMoveProof {
            epoch,
            digest: Fingerprint::of(b"sent"),
        };
        model.move_report(SECOND, VolumeMoveReport::Sent { proof });
        model.move_report(
            HOST,
            VolumeMoveReport::Received {
                digest: Fingerprint::of(b"stored"),
            },
        );
        assert!(!model.status().moved);
    }
    assert_eq!(
        model.status().failure,
        Some(VolumeMoveFailure::ChecksumMismatch)
    );
    model.settle();
    model.assert_at(SECOND);
}

#[test]
fn a_full_target_ends_the_move_at_once() {
    let mut model = moved();
    while model.status().first_copy.is_none() && model.record().unwrap().access.is_none() {
        assert!(model.step());
    }
    let failure = VolumeMoveFailure::TargetFull;
    // The other node cannot say so.
    assert_eq!(
        model.move_report(SECOND, VolumeMoveReport::Failed { failure }),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    model.move_report(HOST, VolumeMoveReport::Failed { failure });
    assert_eq!(model.status().failure, Some(failure));
    assert_eq!(model.writer(), Some(SECOND), "the service never stopped");
    model.settle();
    model.assert_at(SECOND);
}

/// The engine of the target finds its disk full when it makes the copy.
#[test]
fn a_target_without_room_for_the_copy_ends_the_move() {
    let mut model = moved();
    model.full = true;
    while model.status().phase == VolumeMovePhase::Copying {
        assert!(model.step(), "the move waits for room");
    }
    let failure = Some(VolumeMoveFailure::TargetFull);
    assert_eq!(model.status().failure, failure);
    // The node may say it again, and that is no news.
    let (copy, version) = (model.other().unwrap(), model.volume().version);
    let dispatch = copy.dispatch.unwrap();
    let report = VolumeReport {
        operation_id: dispatch.operation_id,
        copy_id: copy.id,
        generation: dispatch.generation,
        epoch: dispatch.epoch,
        sequence: copy.observed_sequence + 1,
        consumer: dispatch.consumer,
        event: VolumeEvent::NoRoom,
    };
    let object = model.f.volume;
    let again = Mutation::ReportVolume { object, report };
    assert_eq!(model.send(Actor::Node(HOST), None, again), Applied::Empty);
    assert_eq!(model.volume().version, version);
    model.settle();
    assert!(model.record().is_none(), "the second copy holds the volume");
    assert_eq!(model.status().phase, VolumeMovePhase::Ended);
    model.assert_at(SECOND);
}

#[test]
fn a_move_that_is_cancelled_while_its_copy_waits_for_room_ends() {
    let mut model = moved();
    model.full = true;
    while model.other().unwrap().dispatch.is_none() {
        assert!(model.step());
    }
    model.cancel();
    assert_eq!(model.status().phase, VolumeMovePhase::Removing);
    model.settle();
    assert!(model.record().is_none(), "the second copy holds the volume");
    let failure = Some(VolumeMoveFailure::Cancelled);
    assert_eq!(model.status().failure, failure);
    model.assert_at(SECOND);
}

#[test]
fn the_service_is_not_stopped_while_the_target_cannot_take_it() {
    let mut model = moved();
    while model.status().first_copy.is_none() {
        assert!(model.step());
    }
    let node = fixture_node(&model.f.tx, HOST);
    let mut busy = node.clone();
    busy.cluster.placement.draining = true;
    put_node(&mut model.f.tx, busy);
    model.settle();
    let status = model.status();
    assert_eq!(status.phase, VolumeMovePhase::Copying);
    assert_eq!(status.waiting, Some(VolumeMoveBlock::NodeUnavailable));
    assert_eq!(model.writer(), Some(SECOND));
    put_node(&mut model.f.tx, node);
    model.settle();
    assert_eq!(model.status().waiting, None);
    assert_eq!(model.writer(), Some(HOST));
}

#[test]
fn a_moving_volume_neither_grows_nor_moves_again() {
    let mut model = moved();
    let object = model.f.volume;
    let version = |model: &Model| Some(model.volume().version);
    let grow = Mutation::GrowVolume {
        object,
        size_bytes: 8192,
    };
    let at = version(&model);
    assert_eq!(
        model.send(model.f.owner, at, grow),
        Applied::Rejected(ErrorCode::VolumeMoving)
    );
    // A volume in use can grow in place, but not behind the copy.
    let edit = Mutation::EditVolume {
        object,
        name: None,
        size_bytes: Some(8192),
        manager: PermanentManager::Direct,
    };
    let at = version(&model);
    assert_eq!(
        model.send(model.f.owner, at, edit),
        Applied::Rejected(ErrorCode::VolumeMoving)
    );
    let at = version(&model);
    let again = Mutation::StartVolumeMove {
        object,
        id: id(7_010),
        copy_id: id(7_011),
        node_id: HOST.node_id,
        keep_seconds: KEEP,
    };
    assert_eq!(
        model.send(model.f.owner, at, again),
        Applied::Rejected(ErrorCode::VolumeMoving)
    );
}

#[test]
fn a_person_can_remove_the_old_copy_early_but_not_while_it_may_be_the_last() {
    let mut model = moved();
    let remove = Mutation::RemoveVolumeMoveCopy {
        object: model.f.volume,
        id: MOVE,
        even_if_last: false,
    };
    assert_eq!(
        model.send(model.f.owner, None, remove.clone()),
        Applied::Rejected(ErrorCode::VolumeMoving)
    );
    model.settle();
    assert_eq!(
        model.cancel(),
        Applied::Rejected(ErrorCode::VolumeMoveFinished)
    );

    let before = model.f.tx.clone();
    model.replace(HOST);
    model.wait_out();
    model.settle();
    assert!(model.other().is_some(), "the last good copy is not removed");
    assert_eq!(
        model.send(model.f.owner, None, remove.clone()),
        Applied::Rejected(ErrorCode::VolumeNotReady)
    );
    model.f.tx = before;
    model.away.clear();
    model.send(model.f.owner, None, remove);
    model.settle();
    model.assert_at(HOST);
}

#[test]
fn a_preview_says_what_stops_and_what_is_in_the_way() {
    let mut model = Model::new();
    let preview = |model: &Model, node_id| {
        let query = QueryKind::VolumeMovePreview {
            object: model.f.volume,
            node_id,
        };
        let View::VolumeMovePreview(preview) = read_as(&model.f.tx, model.f.owner, query).unwrap()
        else {
            panic!("missing preview")
        };
        preview
    };
    let there = preview(&model, HOST.node_id);
    assert_eq!(there.block, None);
    assert_eq!(there.services, Some(vec![model.f.service.id]));
    assert_eq!((there.copy_seconds, there.downtime_seconds), (1, 31));
    for (node_id, block) in [
        (SECOND.node_id, VolumeMoveBlock::SameNode),
        (CONTROL.node_id, VolumeMoveBlock::NodeUnsuitable),
        (id(9_999), VolumeMoveBlock::NodeNotFound),
    ] {
        assert_eq!(preview(&model, node_id).block, Some(block));
        let start = Mutation::StartVolumeMove {
            object: model.f.volume,
            id: MOVE,
            copy_id: NEW_COPY,
            node_id,
            keep_seconds: KEEP,
        };
        let version = model.volume().version;
        assert_eq!(
            model.send(model.f.owner, Some(version), start),
            Applied::Rejected(ErrorCode::VolumeMoveRefused)
        );
    }
    for node in [HOST, SECOND] {
        report_features(&mut model.f.tx, node, &["later"]);
        assert_eq!(
            preview(&model, HOST.node_id).block,
            Some(VolumeMoveBlock::NodeOutdated)
        );
        report_features(&mut model.f.tx, node, &[crate::VOLUME_MOVE_FEATURE]);
    }
    model.stop_service(true);
    model.settle();
    let there = preview(&model, HOST.node_id);
    assert_eq!((there.block, there.services), (None, Some(vec![])));
    model.stop_service(false);
    model.settle();
    // The new node must also be able to run the service as it is written.
    use_new_inputs(&mut model.f.tx, model.f.service, model.f.owner);
    assert_eq!(
        preview(&model, HOST.node_id).block,
        Some(VolumeMoveBlock::ServiceDoesNotFit)
    );
    let all = [&SERVICE_FEATURES[..], &[crate::VOLUME_MOVE_FEATURE]].concat();
    report_features(&mut model.f.tx, HOST, &all);
    assert_eq!(preview(&model, HOST.node_id).block, None);
    let mut full = fixture_node(&model.f.tx, HOST);
    full.cluster.budgets.volume_bytes = 0;
    put_node(&mut model.f.tx, full);
    assert_eq!(
        preview(&model, HOST.node_id).block,
        Some(VolumeMoveBlock::NodeFull)
    );
}

impl Model {
    /// Both nodes move volumes and make snapshots, and have room for them.
    fn with_snapshots() -> Self {
        let mut model = Self::new();
        for host in [HOST, SECOND] {
            let features = [crate::VOLUME_MOVE_FEATURE, crate::VOLUME_SNAPSHOT_FEATURE];
            report_features(&mut model.f.tx, host, &features);
            let mut node = fixture_node(&model.f.tx, host);
            node.cluster.budgets.volume_bytes = 16_384;
            node.inventory.disk = Some(DiskInventory {
                total_bytes: 32_768,
                available_bytes: 32_768,
            });
            put_node(&mut model.f.tx, node);
        }
        model
    }

    fn snapshot_block(&self) -> Option<VolumeSnapshotBlock> {
        let object = self.f.volume;
        let query = QueryKind::VolumeSnapshotPreview { object };
        match read_as(&self.f.tx, self.f.owner, query).unwrap() {
            View::VolumeSnapshotPreview(preview) => preview.block,
            other => panic!("no preview: {other:?}"),
        }
    }

    fn move_block(&self, node: NodeActor) -> Option<VolumeMoveBlock> {
        let query = QueryKind::VolumeMovePreview {
            object: self.f.volume,
            node_id: node.node_id,
        };
        match read_as(&self.f.tx, self.f.owner, query).unwrap() {
            View::VolumeMovePreview(preview) => preview.block,
            other => panic!("no preview: {other:?}"),
        }
    }

    fn snapshot(&mut self, number: u128) -> (Object, Applied) {
        let project = self.f.volume.collection.project().unwrap();
        let object = crate::volume_snapshot_object(project, id(number));
        let volume_id = self.f.volume.id;
        let create = Mutation::CreateVolumeSnapshot { object, volume_id };
        let applied = self.send(self.f.owner, None, create);
        (object, applied)
    }

    fn snapshot_made(&mut self, object: Object, node: NodeActor) {
        let result = VolumeSnapshotResult {
            taken_at: 1_000,
            stored_bytes: 4096,
            shares_data: false,
            paused_milliseconds: Some(40),
            took_seconds: 2,
        };
        let report = VolumeSnapshotReport::Created { result };
        let report = Mutation::ReportVolumeSnapshot { object, report };
        assert_eq!(self.send(Actor::Node(node), None, report), Applied::Empty);
    }
}

#[test]
fn a_volume_does_not_move_while_a_snapshot_of_it_is_made_nor_the_other_way_round() {
    let mut model = Model::with_snapshots();
    let (snapshot, taken) = model.snapshot(7_100);
    assert!(matches!(taken, Applied::Resource(_)), "{taken:?}");
    assert_eq!(
        model.move_block(HOST),
        Some(VolumeMoveBlock::SnapshotInProgress)
    );
    let busy = Applied::Rejected(ErrorCode::VolumeSnapshotInProgress);
    assert_eq!(model.start(HOST), busy);
    model.snapshot_made(snapshot, SECOND);
    assert_eq!(model.move_block(HOST), None);

    let started = model.start(HOST);
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    while model.status().phase.is_open() {
        let blocked = [
            Some(VolumeSnapshotBlock::MoveInProgress),
            // Between two passes the volume can be away from its service.
            Some(VolumeSnapshotBlock::VolumeNotReady),
        ];
        assert!(blocked.contains(&model.snapshot_block()));
        let (_, refused) = model.snapshot(7_101);
        let moving = Applied::Rejected(ErrorCode::VolumeMoving);
        let not_ready = Applied::Rejected(ErrorCode::VolumeNotReady);
        assert!([moving, not_ready].contains(&refused), "{refused:?}");
        assert!(model.step(), "the move stands still");
    }

    // It is on its new node with its data, before anything used it there.
    assert_eq!(model.current().epoch, 1);
    let (second, taken) = model.snapshot(7_102);
    assert!(matches!(taken, Applied::Resource(_)), "{taken:?}");
    model.snapshot_made(second, HOST);
    model.settle();
    model.wait_out();
    model.settle();
    assert_eq!(model.writer(), Some(HOST));
    assert!(model.record().is_none());
    // The first snapshot stays where it was made, also without the volume.
    for (object, node) in [(snapshot, SECOND), (second, HOST)] {
        let query = QueryKind::Get(Subject::Object(object));
        let View::Resource(Resource::VolumeSnapshot(value)) =
            read_as(&model.f.tx, model.f.owner, query).unwrap()
        else {
            panic!("no snapshot")
        };
        assert_eq!(value.state, VolumeSnapshotState::Ready);
        assert_eq!(value.node_id, node.node_id);
    }
}

#[test]
fn a_moved_volume_can_have_a_snapshot_after_another_move_was_cancelled() {
    let mut model = Model::with_snapshots();
    model.stop_service(true);
    model.settle();
    let started = model.start(HOST);
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    model.settle();
    model.wait_out();
    model.settle();
    assert_eq!((model.current().node, model.current().epoch), (HOST, 1));
    model.move_id = id(7_300);
    let version = model.volume().version;
    let back = Mutation::StartVolumeMove {
        object: model.f.volume,
        id: model.move_id,
        copy_id: id(7_301),
        node_id: SECOND.node_id,
        keep_seconds: KEEP,
    };
    let started = model.send(model.f.owner, Some(version), back);
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    model.cancel();
    model.settle();
    assert!(!model.status().moved);
    assert_eq!(model.snapshot_block(), None);
}

/// The snapshots of before the move stay on the node that made them. Removing
/// one there gives the new node no room.
#[test]
fn a_full_node_costs_a_moved_volume_no_snapshot_of_the_node_it_left() {
    const HOUR: u64 = 60 * 60;
    let mut model = Model::with_snapshots();
    let object = model.f.volume;
    // The owner stays signed in for all of it.
    let Actor::Session(verifier) = model.f.owner else {
        unreachable!()
    };
    let key = RecordKey::Session(verifier);
    let mut signed_in = model.f.tx.get(&key).unwrap().unwrap();
    let Record::Session { session, .. } = &mut signed_in else {
        panic!("no session")
    };
    session.expires_at += 24 * HOUR;
    model.f.tx.put(key, signed_in).unwrap();
    let times = VolumeSnapshotTimes {
        every_hours: 1,
        keep: 7,
    };
    let schedule = Mutation::SetVolumeSnapshotSchedule {
        object,
        times: Some(times),
    };
    let version = model.volume().version;
    let set = model.send(model.f.owner, Some(version), schedule);
    assert!(matches!(set, Applied::Resource(_)), "{set:?}");
    let ask = |model: &mut Model, number, node| {
        let snapshot_id = id(number);
        let run = Mutation::RunVolumeSnapshotSchedule {
            object,
            snapshot_id,
        };
        assert_eq!(model.send(Actor::Node(node), None, run), Applied::Empty);
        crate::volume_snapshot_object(object.collection.project().unwrap(), snapshot_id)
    };
    let made = |model: &mut Model, number, node| {
        let snapshot = ask(model, number, node);
        model.snapshot_made(snapshot, node);
        model.pass(HOUR);
        snapshot
    };
    let fails = |model: &mut Model, number| {
        let object = ask(model, number, HOST);
        let failure = VolumeSnapshotFailure::NoRoom;
        let report = VolumeSnapshotReport::Failed { failure };
        let report = Mutation::ReportVolumeSnapshot { object, report };
        assert_eq!(model.send(Actor::Node(HOST), None, report), Applied::Empty);
        model.pass(HOUR);
        let schedule = model.volume().snapshot_schedule.unwrap();
        schedule.problem.unwrap().made_room
    };
    let leaving = |model: &Model, object| {
        let query = QueryKind::Get(Subject::Object(object));
        match read_as(&model.f.tx, model.f.owner, query).unwrap() {
            View::Resource(Resource::VolumeSnapshot(value)) => {
                value.state == VolumeSnapshotState::Deleting
            }
            other => panic!("no snapshot: {other:?}"),
        }
    };
    let before = [7_400, 7_401].map(|number| made(&mut model, number, SECOND));
    for node in [HOST, SECOND] {
        attest(&mut model.f.tx, node);
    }
    let started = model.start(HOST);
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    model.settle();
    model.wait_out();
    model.settle();
    assert_eq!(model.writer(), Some(HOST));

    assert!(!fails(&mut model, 7_402));
    let after = [7_403, 7_404].map(|number| made(&mut model, number, HOST));
    assert!(fails(&mut model, 7_405));
    let gone = [before[0], before[1], after[0], after[1]].map(|one| leaving(&model, one));
    assert_eq!(gone, [false, false, true, false]);
}

/// Its new node does not have the snapshot, and gets the data from the copy.
#[test]
fn a_restored_volume_moves_without_its_snapshot() {
    let mut model = Model::with_snapshots();
    let (snapshot, _) = model.snapshot(7_100);
    model.snapshot_made(snapshot, SECOND);
    let project = model.f.volume.collection.project().unwrap();
    let restored = volume_object(project, id(7_200));
    let create = Mutation::CreateVolume {
        object: restored,
        spec: VolumeSpec {
            name: "restored".into(),
            size_bytes: 4096,
            placement: VolumePlacement::Scheduled,
        },
        manager: PermanentManager::Direct,
        snapshot_id: Some(snapshot.id),
    };
    let created = model.send(model.f.owner, None, create);
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    let plan = QueryKind::PlanVolume { object: restored };
    let View::VolumeAllocation(Some(plan)) = model.read(CONTROL, plan) else {
        panic!("no place")
    };
    let allocate = Mutation::AllocateVolume {
        object: restored,
        copy_id: id(7_201),
        node: SECOND,
        expected_ledger: plan.ledger_revision,
    };
    let version = Some(plan.volume_version);
    let allocated = model.send(Actor::Node(CONTROL), version, allocate);
    assert!(matches!(allocated, Applied::Resource(_)), "{allocated:?}");

    model.f.volume = restored;
    assert_eq!(
        model.move_block(HOST),
        Some(VolumeMoveBlock::VolumeNotReady),
        "it is not filled yet"
    );
    let provision = |model: &mut Model, node| {
        let copy = |model: &Model| match node {
            SECOND => model.current(),
            _ => model.other().unwrap(),
        };
        let volume = model.volume();
        let before = copy(model);
        model.begin(node, &volume, &before, VolumeOperation::Provision);
        let dispatch = copy(model).dispatch.unwrap();
        let report = VolumeReport {
            operation_id: dispatch.operation_id,
            copy_id: before.id,
            generation: dispatch.generation,
            epoch: dispatch.epoch,
            sequence: before.observed_sequence + 1,
            consumer: None,
            event: VolumeEvent::Provisioned { size_bytes: 4096 },
        };
        let report = Mutation::ReportVolume {
            object: restored,
            report,
        };
        let applied = model.send(Actor::Node(node), None, report);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        dispatch.restore
    };
    let source = crate::volume_snapshot_engine_id(snapshot);
    assert_eq!(provision(&mut model, SECOND), Some(source));
    // Every command above took a second of the nodes' place in the mesh.
    for node in [HOST, SECOND] {
        attest(&mut model.f.tx, node);
    }
    assert_eq!(model.move_block(HOST), None);
    let started = model.start(HOST);
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    let found = model.live_scan(HOST);
    assert!(
        matches!(found, View::VolumeScan { object: Some(object), .. } if object == restored),
        "the snapshot is not on the target, which still has work: {found:?}"
    );
    assert_eq!(provision(&mut model, HOST), None);
    assert!(model.other().unwrap().provisioned);
    assert_eq!(model.volume().restored_from, Some(snapshot.id));
}
