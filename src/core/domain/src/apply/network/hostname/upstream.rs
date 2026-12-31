//! A hostname's path to its service. Each chosen node holds one source
//! address in the project network per claim, as a TCP publication does. Only
//! a refresh from a node that serves HTTPS reserves one, so every rule here
//! starts from a log entry that says so.

use super::*;

/// The claims on `node` that hold a source address there.
pub(in crate::apply::network) fn attached(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<Vec<(HostnameClaim, HostnameAttachment)>> {
    let routes = match reader.get(&RecordKey::NodeHostnameRoutes(node))? {
        None => return Ok(Vec::new()),
        Some(Record::IngressRoutes(routes)) => routes,
        _ => return Err(StoreError::Corrupt),
    };
    let mut claims = Vec::new();
    for route in routes {
        let claim = claim(reader, route)?.ok_or(StoreError::Corrupt)?;
        if let Some(attachment) = binding(&claim, node).and_then(|binding| binding.attachment) {
            claims.push((claim, attachment));
        }
    }
    Ok(claims)
}

pub(in crate::apply::network) fn binding(
    claim: &HostnameClaim,
    node: NodeActor,
) -> Option<&HostnameNode> {
    claim
        .nodes
        .iter()
        .find(|binding| binding.node == node && !binding.withdrawn)
}

/// The node and assignment of every source address the project's hostnames
/// hold.
pub(in crate::apply::network) fn project_sources(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<Vec<(NodeActor, Uuid)>> {
    let mut sources = Vec::new();
    for route in project_routes(reader, project)? {
        let claim = claim(reader, route)?.ok_or(StoreError::Corrupt)?;
        sources.extend(claim.nodes.iter().filter_map(|binding| {
            let attachment = binding.attachment.filter(|_| !binding.withdrawn)?;
            Some((binding.node, attachment.assignment_id))
        }));
    }
    Ok(sources)
}

/// Whether a hostname on `host` still needs the slice `generation` routed.
pub(in crate::apply::network) fn needs_slice(
    reader: &impl Reader,
    host: &IngressHost,
    project: ProjectScope,
    generation: Version,
    clock: Timestamp,
) -> Decision<bool> {
    for (claim, attachment) in attached(reader, host.actor)? {
        if claim.route.collection.project() == Some(project)
            && attachment.slice_generation == generation
            && binding(&claim, host.actor)
                .and_then(|binding| binding.grant_deadline)
                .is_some_and(|deadline| clock < deadline)
            && can_serve(reader, &claim, host, clock)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn can_serve(
    reader: &impl Reader,
    claim: &HostnameClaim,
    host: &IngressHost,
    clock: Timestamp,
) -> Decision<bool> {
    let tunnel = super::super::tunnel::state(reader)?;
    if tunnel.publication(claim.route).is_some() {
        let project = ingress::route_project(claim.route)?;
        return Ok(
            matches!(claim.state, HostnameState::Verified | HostnameState::Active)
                && host.eligible(project)
                && binding(claim, host.actor).is_some()
                && count(reader, &RecordKey::IngressFence(host.actor))? < claim.generation
                && ports::organisation_active(reader, project.organisation_id)?
                && super::super::tunnel::serves(&tunnel, claim.route, host.actor, clock),
        );
    }
    Ok(challenge::addresses_for(reader, claim, host, &[443])?.is_some())
}

/// Give this node's servable hostnames a source address. One project per
/// refresh: a second new slice would not see the first one's reservation.
pub(in crate::apply::network) fn reserve(
    reader: &impl Reader,
    plan: &mut Plan,
    host: &IngressHost,
    clock: Timestamp,
    grant_deadline: Timestamp,
    mut attachments: usize,
) -> Decision<()> {
    let node = host.actor;
    attachments += attached(reader, node)?.len();
    let mut reserved = None;
    for route in http::routes(reader, plan, node)? {
        let Some(Record::HostnameClaim(mut claim)) =
            plan.get(reader, &RecordKey::HostnameClaim(route))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        if !can_serve(reader, &claim, host, clock)?
            || binding(&claim, node).is_none_or(|binding| binding.attachment.is_some())
        {
            continue;
        }
        let project = ingress::route_project(route)?;
        let result = if attachments >= usize::from(MAX_INGRESS_LISTENERS_PER_NODE) {
            Err(ErrorCode::IngressListenerLimit)
        } else if reserved.is_some_and(|reserved| reserved != project) {
            Err(ErrorCode::IngressAttachmentUnavailable)
        } else {
            let assignment_id = ingress::attachment_id(route, claim.generation, node);
            match project_network::attach(
                plan,
                reader,
                project_network::AttachmentIntent {
                    project,
                    node,
                    assignment: assignment_id,
                },
                ingress::attachment_error,
            ) {
                Ok(attachment) => Ok(HostnameAttachment {
                    assignment_id,
                    address: attachment.address,
                    slice_generation: attachment.slice_generation,
                }),
                Err(Failure::Rejected(code)) => Err(code),
                Err(error) => return Err(error),
            }
        };
        if result.is_ok() {
            reserved = Some(project);
            attachments += 1;
            // The address must outlive this node's authority to use it.
            extend_serving(reader, &mut claim, node, clock, grant_deadline, plan)?;
        }
        let binding = claim
            .nodes
            .iter_mut()
            .find(|binding| binding.node == node)
            .ok_or(StoreError::Corrupt)?;
        if result.is_err() && binding.attachment_issue == result.err() {
            continue;
        }
        binding.attachment = result.ok();
        binding.attachment_issue = result.err();
        save(plan, *claim);
    }
    Ok(())
}

/// Return a source address: at once for a fenced node, and after the network
/// worker's cleanup for a node that acknowledged.
pub(super) fn release(
    reader: &impl Reader,
    plan: &mut Plan,
    route: Object,
    node: NodeActor,
    attachment: HostnameAttachment,
    retirement: Option<Version>,
) -> Decision<()> {
    let project = ingress::route_project(route)?;
    let attachment = project_network::AttachmentRef {
        node,
        assignment: attachment.assignment_id,
        slice_generation: attachment.slice_generation,
    };
    match retirement {
        Some(revision) => {
            project_network::retire_attachment(plan, reader, project, attachment, revision)?;
        }
        None => project_network::release_fenced_attachment(plan, reader, project, attachment)?,
    }
    plan.put(RecordKey::IngressObservation(route, node), Record::Pruned);
    Ok(())
}

/// The source slices of `host`'s hostnames that are not routed yet.
pub(in crate::apply::network) fn preparations(
    reader: &impl Reader,
    plan: &mut Plan,
    host: &IngressHost,
    clock: Timestamp,
    grant_deadline: Timestamp,
) -> Decision<Vec<IngressPreparation>> {
    let node = host.actor;
    let mut preparations = Vec::new();
    for (claim, attachment) in attached(reader, node)? {
        if !can_serve(reader, &claim, host, clock)? {
            continue;
        }
        let project = ingress::route_project(claim.route)?;
        let Some(network) = committed_project_network(reader, project)? else {
            continue;
        };
        let waits = network.slices().any(|slice| {
            slice.node == node && slice.generation == attachment.slice_generation && !slice.routed
        });
        if !waits || network.address(node, attachment.assignment_id) != Some(attachment.address) {
            continue;
        }
        preparations.push(IngressPreparation {
            listener: IngressRetirement {
                route: claim.route,
                generation: claim.generation,
            },
            assignment_id: attachment.assignment_id,
            source: attachment.address,
            source_slice_generation: attachment.slice_generation,
        });
        https::authorize(reader, plan, claim.route, node, clock, grant_deadline)?;
    }
    Ok(preparations)
}

/// Backend access for a hostname that this node may serve, or `None` while
/// its source address or slice is not ready.
pub(in crate::apply::network) fn publication(
    reader: &impl Reader,
    grants: &impl EndpointGrants,
    grant: &HostnameHttpsGrant,
    node: NodeActor,
    clock: Timestamp,
) -> Decision<Option<IngressPublication>> {
    publication_for(
        reader,
        grants,
        grant.listener,
        grant.project_connections,
        node,
        clock,
    )
}

pub(in crate::apply::network) fn publication_for(
    reader: &impl Reader,
    grants: &impl EndpointGrants,
    IngressRetirement { route, generation }: IngressRetirement,
    project_connections: u16,
    node: NodeActor,
    clock: Timestamp,
) -> Decision<Option<IngressPublication>> {
    let project = ingress::route_project(route)?;
    let claim = claim(reader, route)?.ok_or(StoreError::Corrupt)?;
    let Some(attachment) = binding(&claim, node).and_then(|binding| binding.attachment) else {
        return Ok(None);
    };
    let Some(network) = committed_project_network(reader, project)? else {
        return Ok(None);
    };
    if network.address(node, attachment.assignment_id) != Some(attachment.address)
        || !network.slices().any(|slice| {
            slice.node == node && slice.generation == attachment.slice_generation && slice.routed
        })
    {
        return Ok(None);
    }
    let row = permanent::row(reader, route)?;
    let PermanentConfig::Route(spec) = row.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    let backends =
        if row.generation == claim.route_generation && row.state == PermanentState::Desired {
            ingress::backends(grants, project, &spec.backend, &network, clock)?
        } else {
            Vec::new()
        };
    Ok(Some(IngressPublication {
        route,
        generation,
        port: 443,
        addresses: Vec::new(),
        assignment_id: attachment.assignment_id,
        source: attachment.address,
        source_slice_generation: attachment.slice_generation,
        project_connections,
        backends,
    }))
}

/// Take a node's own report of one hostname. A report that says nothing
/// about it changes nothing; the grant deadline still bounds readiness.
pub(in crate::apply::network) fn report(
    reader: &impl Reader,
    plan: &mut Plan,
    route: Object,
    node: NodeActor,
    clock: Timestamp,
    ready: bool,
) -> Decision<()> {
    let Some(Record::HostnameClaim(mut claim)) =
        plan.get(reader, &RecordKey::HostnameClaim(route))?
    else {
        return Err(StoreError::Corrupt.into());
    };
    if !matches!(claim.state, HostnameState::Verified | HostnameState::Active) {
        return Ok(());
    }
    let Some(binding) = claim
        .nodes
        .iter_mut()
        .find(|binding| binding.node == node && !binding.withdrawn)
    else {
        return Ok(());
    };
    let before = (binding.ready, claim.state);
    binding.ready = ready;
    claim.state = if all_ready(&claim, clock) {
        HostnameState::Active
    } else {
        HostnameState::Verified
    };
    let after = (ready, claim.state);
    if before != after {
        save(plan, *claim);
    }
    Ok(())
}

/// Explain what each chosen node waits for. Only for reads: a committed
/// outcome keeps the shape it had when it was committed.
pub(super) fn explain(
    reader: &impl Reader,
    claim: &HostnameClaim,
    clock: Timestamp,
) -> Decision<Vec<HostnameNodeStatus>> {
    claim
        .nodes
        .iter()
        .map(|binding| {
            Ok(HostnameNodeStatus {
                node_id: binding.node.node_id,
                reason: node_reason(reader, claim, binding, clock)?,
            })
        })
        .collect()
}

fn node_reason(
    reader: &impl Reader,
    claim: &HostnameClaim,
    binding: &HostnameNode,
    clock: Timestamp,
) -> Decision<HostnameNodeReason> {
    use HostnameNodeReason::*;
    let node = binding.node;
    match claim.state {
        HostnameState::Pending => return Ok(VerificationRequired),
        HostnameState::Withdrawing | HostnameState::Released => return Ok(WithdrawalPending),
        HostnameState::Verified | HostnameState::Active => {}
    }
    let project = ingress::route_project(claim.route)?;
    let Some(host) = ports::find_ingress_host(reader, node.node_id)?
        .filter(|host| host.actor == node && host.eligible(project))
    else {
        return Ok(NodeUnavailable);
    };
    if count(reader, &RecordKey::IngressFence(node))? >= claim.generation {
        return Ok(NodeUnavailable);
    }
    if challenge::addresses(reader, claim, &host)?.is_none() {
        return Ok(ListenerRequired);
    }
    let refreshed = binding
        .grant_deadline
        .is_some_and(|deadline| clock < deadline);
    let Some(attachment) = binding.attachment else {
        return Ok(match binding.attachment_issue {
            Some(
                ErrorCode::ProjectNetworkCleanupPending | ErrorCode::IngressAttachmentUnavailable,
            ) => NetworkPending,
            Some(_) => NetworkAddressUnavailable,
            None if refreshed => NodeUpgradeRequired,
            None => NetworkPending,
        });
    };
    if !refreshed {
        return Ok(NodeUnavailable);
    }
    if !committed_project_network(reader, project)?.is_some_and(|network| {
        network.slices().any(|slice| {
            slice.node == node && slice.generation == attachment.slice_generation && slice.routed
        })
    }) {
        return Ok(NetworkPending);
    }
    if https::current_certificate(reader, claim, clock)?.is_none() {
        return Ok(CertificateRequired);
    }
    Ok(
        match ingress::reported_state(reader, claim.route, claim.generation, node, clock)? {
            None | Some(IngressRuntimeState::CertificatePending) => CertificatePending,
            Some(IngressRuntimeState::ListenerPending) => ListenerPending,
            Some(IngressRuntimeState::ListenerAddressInUse) => ListenerAddressInUse,
            Some(IngressRuntimeState::DescriptorLimitInsufficient) => DescriptorLimitInsufficient,
            Some(IngressRuntimeState::NoReadyReplica) => NoReadyReplica,
            Some(
                IngressRuntimeState::Listening
                | IngressRuntimeState::ProjectConnectionShareExhausted
                | IngressRuntimeState::NodeConnectionLimitExhausted,
            ) => Serving,
        },
    )
}
