use super::*;
use container::placement::{has_executor_slot, host_request};
use mutation::cluster_view;
use network::Gate;
use std::collections::VecDeque;

/// Workloads linked through shared volumes need one host. Committed
/// copies, explicit pins and snapshot sources narrow the choice.
#[derive(Default)]
struct Bundle {
    host: Option<Uuid>,
    incarnation: Option<u64>,
    pending: Vec<(u64, bool)>,
    first_scheduled: Option<Uuid>,
    consumers: Vec<PermanentResource>,
}

impl Bundle {
    fn require(&mut self, host: Uuid, incarnation: Option<u64>) -> Decision<()> {
        if self.host.is_some_and(|known| known != host)
            || self
                .incarnation
                .zip(incarnation)
                .is_some_and(|(known, wanted)| known != wanted)
        {
            return Err(ErrorCode::VolumeNotReady.into());
        }
        self.host = Some(host);
        self.incarnation = self.incarnation.or(incarnation);
        Ok(())
    }

    fn accepts(&self, node: &Node) -> bool {
        self.incarnation
            .is_none_or(|incarnation| incarnation == node.cluster.incarnation)
            && self.pending.iter().all(|(_, restore)| {
                !restore || node.inventory.features.contains(VOLUME_SNAPSHOT_FEATURE)
            })
    }

    fn add(&mut self, reader: &impl Reader, object: Object, volume: &Volume) -> Decision<bool> {
        if volume.state != VolumeState::Desired {
            return Ok(false);
        }
        if let Some(copy) = copy(reader, object)? {
            if copy.stale || copy.ownership_uncertain {
                return Ok(false);
            }
            self.require(copy.node.node_id, Some(copy.node.incarnation))?;
            return Ok(true);
        }
        match volume.spec.placement {
            VolumePlacement::Scheduled => {
                let before = self.first_scheduled.unwrap_or(volume.id);
                self.first_scheduled = Some(before.min(volume.id));
            }
            VolumePlacement::Local { node_id } => self.require(node_id, None)?,
            VolumePlacement::Replicated { .. } => return Ok(false),
        }
        if let Some(snapshot) = volume.restored_from {
            let Some(source) =
                snapshots::data(reader, volume_snapshot_object(volume.project, snapshot))?
            else {
                return Ok(false);
            };
            self.require(source.node.node_id, Some(source.node.incarnation))?;
        }
        self.pending
            .push((volume.spec.size_bytes, volume.restored_from.is_some()));
        Ok(true)
    }

    fn fits(&self, ledger: &mut CapacityLedger, node: &Node) -> Decision<bool> {
        let mut next = 0;
        for &(bytes, _) in &self.pending {
            while ledger.volume_copies.contains_key(&Uuid::from_u128(next)) {
                next += 1;
            }
            match cluster_view::charge_volume(ledger, node, Uuid::from_u128(next), bytes) {
                Ok(()) => next += 1,
                Err(Failure::Rejected(_)) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

/// Follow both sides of the project-local reference index. Read each
/// connected volume and desired workload once even when they form cycles.
fn bundle(reader: &impl Reader, root: &Volume) -> Decision<Option<Bundle>> {
    let mut bundle = Bundle::default();
    let mut pending = VecDeque::from([root.id]);
    let mut seen_volumes = BTreeSet::from([root.id]);
    let mut seen_consumers = BTreeSet::new();
    while let Some(id) = pending.pop_front() {
        let object = volume_object(root.project, id);
        let loaded;
        let volume = if id == root.id {
            root
        } else {
            loaded = match row(reader, object) {
                Ok(volume) => volume,
                Err(Failure::Rejected(ErrorCode::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            &loaded
        };
        if !bundle.add(reader, object, volume)? {
            return Ok(None);
        }

        let mut after = None;
        loop {
            let page = reader.objects(references(root.project, id), after, 128)?;
            if page.is_empty() {
                break;
            }
            for (index, record) in page {
                after = Some(index.id);
                let Record::Grant(object) = record else {
                    return Err(StoreError::Corrupt.into());
                };
                if !seen_consumers.insert(object) {
                    continue;
                }
                let consumer = permanent::row(reader, object)?;
                if consumer.state != PermanentState::Desired {
                    continue;
                }
                for id in consumer.spec.volume_ids() {
                    if seen_volumes.insert(id) {
                        pending.push_back(id);
                    }
                }
                bundle.consumers.push(consumer);
            }
        }
    }
    Ok(Some(bundle))
}

fn node(reader: &impl Reader, id: Uuid) -> StorageResult<Option<Node>> {
    match reader.get(&RecordKey::Subject(Subject::Object(obj(
        Collection::Nodes,
        id,
    ))))? {
        Some(Record::Resource(Resource::Node(node))) => Ok(Some(node)),
        None | Some(Record::Tombstone) => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

fn live_volume_host(
    reader: &impl Reader,
    volume: &Volume,
    node: &Node,
    clock: u64,
    bundle: &Bundle,
) -> Decision<bool> {
    Ok(bundle.accepts(node)
        && candidate(&ClusterReservations::reading(reader), node, volume).is_ok()
        && network::mesh_admitted(reader, node, clock, Gate::Committed)?)
}

pub(super) fn plan(reader: &impl Reader, volume: &Volume) -> Decision<Option<VolumeAllocation>> {
    let Some(bundle) = bundle(reader, volume)? else {
        return Ok(None);
    };
    if bundle.first_scheduled != Some(volume.id) {
        return Ok(None);
    }
    let clock = maintenance::clock(reader)?.at;
    if bundle.consumers.is_empty() {
        return standalone_restore(reader, volume, clock, &bundle);
    }

    let best = if let Some(host) = bundle.host {
        if let Some(node) = node(reader, host)? {
            placement(reader, volume, &bundle, clock, &node)?
        } else {
            None
        }
    } else {
        let mut best = None;
        let mut after = None;
        'nodes: loop {
            let page = reader.objects(Collection::Nodes, after, 128)?;
            if page.is_empty() {
                break;
            }
            for (index, record) in page {
                after = Some(index.id);
                let Record::Resource(Resource::Node(node)) = record else {
                    continue;
                };
                let Some(candidate) = placement(reader, volume, &bundle, clock, &node)? else {
                    continue;
                };
                if best.is_none_or(|current| better(candidate, current)) {
                    best = Some(candidate);
                }
                // Hosts are scanned in ID order, so no later empty host
                // can outrank this one when it borrows no reserve.
                if candidate.2 == bundle.consumers.len()
                    && candidate.1 == 0
                    && matches!(candidate.0.decision,
                        PlacementDecision::Place { borrowed, .. } if borrowed == Resources::default())
                {
                    break 'nodes;
                }
            }
        }
        best
    };
    let Some((
        NodePlacementExplanation {
            decision:
                PlacementDecision::Place {
                    node,
                    expected_revision,
                    ..
                },
            ..
        },
        _,
        _,
    )) = best
    else {
        return Ok(None);
    };
    Ok(Some(VolumeAllocation {
        node,
        ledger_revision: expected_revision,
        volume_version: volume.version,
    }))
}

fn standalone_restore(
    reader: &impl Reader,
    volume: &Volume,
    clock: u64,
    bundle: &Bundle,
) -> Decision<Option<VolumeAllocation>> {
    let Some(node) = bundle
        .host
        .map(|id| node(reader, id))
        .transpose()?
        .flatten()
    else {
        // A scheduled volume with no consumer has no host requirements yet.
        return Ok(None);
    };
    if !live_volume_host(reader, volume, &node, clock, bundle)? {
        return Ok(None);
    }
    let cluster = ClusterReservations::reading(reader);
    Ok(cluster
        .probe_volume(&node, volume.spec.size_bytes)?
        .map(|ledger_revision| VolumeAllocation {
            node: NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            },
            ledger_revision,
            volume_version: volume.version,
        }))
}

fn better(
    candidate: (NodePlacementExplanation, u16, usize),
    current: (NodePlacementExplanation, u16, usize),
) -> bool {
    candidate.2 > current.2
        || (candidate.2 == current.2
            && crate::cluster::summarize_spread(
                [(current.0, current.1), (candidate.0, candidate.1)].into_iter(),
            ) == candidate.0.decision)
}

fn placement(
    reader: &impl Reader,
    volume: &Volume,
    bundle: &Bundle,
    clock: u64,
    node: &Node,
) -> Decision<Option<(NodePlacementExplanation, u16, usize)>> {
    if !bundle.accepts(node)
        || candidate(&ClusterReservations::reading(reader), node, volume).is_err()
    {
        return Ok(None);
    }
    let mut ledger = cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    let revision = ledger.revision;
    let copies = ledger.volume_copies.len().try_into().unwrap_or(u16::MAX);
    if !bundle.fits(&mut ledger, node)? {
        return Ok(None);
    }
    ledger.revision = revision;

    let mut best = None;
    let mut eligible = 0;
    for consumer in &bundle.consumers {
        // A writable copy belongs to replica zero. A workload that cannot
        // run here must not prevent another consumer from using the group.
        let object = permanent::resource_object(consumer);
        let assignment = permanent_assignment(object, 0);
        let Ok(request) = host_request(
            reader,
            &environment::Holds,
            node,
            consumer,
            assignment,
            None,
            clock,
            Gate::Committed,
            true,
        )?
        else {
            continue;
        };
        if !has_executor_slot(reader, &ledger, &request, Some(object), assignment)? {
            continue;
        }
        let explanation = crate::cluster::explain_node(
            &request,
            PlacementNode {
                node,
                ledger: &ledger,
            },
        );
        if !matches!(explanation.decision, PlacementDecision::Place { .. }) {
            continue;
        }
        eligible += 1;
        if best.is_none_or(|current| better((explanation, copies, 0), (current, copies, 0))) {
            best = Some(explanation);
        }
    }
    Ok(best.map(|explanation| (explanation, copies, eligible)))
}
