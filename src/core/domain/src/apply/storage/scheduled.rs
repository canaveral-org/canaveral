use super::*;
use container::placement::host_request;
use mutation::cluster_view;
use network::Gate;

/// All copies a workload needs on one host. A committed copy, explicit pin,
/// or snapshot source can narrow that choice before we look at host capacity.
#[derive(Default)]
struct Bundle {
    host: Option<Uuid>,
    incarnation: Option<u64>,
    pending: Vec<(u64, bool)>,
}

impl Bundle {
    fn require(&mut self, host: Uuid, incarnation: Option<u64>) -> bool {
        if self.host.is_some_and(|known| known != host)
            || self
                .incarnation
                .zip(incarnation)
                .is_some_and(|(known, wanted)| known != wanted)
        {
            return false;
        }
        self.host = Some(host);
        self.incarnation = self.incarnation.or(incarnation);
        true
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
            return Ok(!copy.stale
                && !copy.ownership_uncertain
                && self.require(copy.node.node_id, Some(copy.node.incarnation)));
        }
        match volume.spec.placement {
            VolumePlacement::Scheduled => {}
            VolumePlacement::Local { node_id } if self.require(node_id, None) => {}
            _ => return Ok(false),
        }
        if let Some(snapshot) = volume.restored_from {
            let Some(source) =
                snapshots::data(reader, volume_snapshot_object(volume.project, snapshot))?
            else {
                return Ok(false);
            };
            if !self.require(source.node.node_id, Some(source.node.incarnation)) {
                return Ok(false);
            }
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

/// A writable volume has one holder at a time. If several workloads refer
/// to an unused copy, use the first indexed consumer consistently.
fn consumer(reader: &impl Reader, value: &Volume) -> Decision<Option<PermanentResource>> {
    let Some((_, record)) = reader
        .objects(references(value.project, value.id), None, 1)?
        .pop()
    else {
        return Ok(None);
    };
    let Record::Grant(object) = record else {
        return Err(StoreError::Corrupt.into());
    };
    let value = permanent::row(reader, object)?;
    Ok(Some(value))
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
    let mut bundle = Bundle::default();
    let object = volume_object(volume.project, volume.id);
    if !bundle.add(reader, object, volume)? {
        return Ok(None);
    }
    let clock = maintenance::clock(reader)?.at;
    let Some(consumer) = consumer(reader, volume)? else {
        return standalone_restore(reader, volume, clock, &bundle);
    };
    if consumer.state != PermanentState::Desired {
        return Ok(None);
    }
    for id in consumer.spec.volume_ids() {
        if id != volume.id {
            let object = volume_object(volume.project, id);
            let other = match row(reader, object) {
                Ok(other) => other,
                Err(Failure::Rejected(ErrorCode::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            if !bundle.add(reader, object, &other)? {
                return Ok(None);
            }
        }
    }

    let best = if let Some(host) = bundle.host {
        if let Some(node) = node(reader, host)? {
            placement(reader, volume, &consumer, &bundle, clock, &node)?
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
                let Some(candidate) = placement(reader, volume, &consumer, &bundle, clock, &node)?
                else {
                    continue;
                };
                if crate::cluster::summarize_spread(best.into_iter().chain([candidate]))
                    == candidate.0.decision
                {
                    best = Some(candidate);
                }
                // Hosts are scanned in ID order, so no later empty host
                // can outrank this one when it borrows no reserve.
                if candidate.1 == 0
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

fn placement(
    reader: &impl Reader,
    volume: &Volume,
    consumer: &PermanentResource,
    bundle: &Bundle,
    clock: u64,
    node: &Node,
) -> Decision<Option<(NodePlacementExplanation, u16)>> {
    if !bundle.accepts(node)
        || candidate(&ClusterReservations::reading(reader), node, volume).is_err()
    {
        return Ok(None);
    }
    // A writable volume belongs to replica zero. Judge the workload using
    // normal placement rules, then check its room with all pending copies.
    let assignment = permanent_assignment(permanent::resource_object(consumer), 0);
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
        return Ok(None);
    };
    let mut ledger = cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    let revision = ledger.revision;
    let copies = ledger.volume_copies.len().try_into().unwrap_or(u16::MAX);
    if !bundle.fits(&mut ledger, node)? {
        return Ok(None);
    }
    ledger.revision = revision;
    let explanation = crate::cluster::explain_node(
        &request,
        PlacementNode {
            node,
            ledger: &ledger,
        },
    );
    Ok(Some((explanation, copies)))
}
