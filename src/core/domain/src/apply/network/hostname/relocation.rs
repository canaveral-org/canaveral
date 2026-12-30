use super::*;

/// Transfer a dedicated address and its HTTPS claim in the same commit.
/// The operator owns the interface assignment and must keep the source off
/// that address even if the machine starts again.
pub(super) fn prepare(
    reader: &impl Reader,
    route: Object,
    expected: Option<Version>,
    source_id: Uuid,
    target_id: Uuid,
    address: IpAddr,
) -> Decision<Plan> {
    if source_id == target_id {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let project = ingress::route_project(route)?;
    let source = ports::ingress_host(reader, source_id)?;
    if !source.excluded {
        return Err(ErrorCode::HostnameAddressSourceUnconfirmed.into());
    }
    let mut claim = claim(reader, route)?.ok_or(ErrorCode::NotFound)?;
    mutation::expect_version(claim.generation, expected)?;
    if !matches!(claim.state, HostnameState::Verified | HostnameState::Active)
        || owner(reader, &claim.hostname)? != Some(route)
    {
        return Err(ErrorCode::HostnameProofStale.into());
    }

    let target = ports::find_ingress_host(reader, target_id)?
        .filter(|host| host.eligible(project))
        .ok_or(ErrorCode::HostnameAddressTargetUnavailable)?;
    let mut source_addresses = ingress::addresses(reader, source.actor)?;
    let mut target_addresses = ingress::addresses(reader, target.actor)?;
    let source_listener = reservation(reader, source_id)?;
    let target_listener = reservation(reader, target_id)?;
    let listens = |reservation: &Option<(NodeActor, SharedWebListeners)>, node| {
        reservation.as_ref().is_some_and(|(actor, listeners)| {
            *actor == node && listeners.addresses == [address] && listeners.ports == WEB_PORTS
        })
    };

    let target_bound = claim
        .nodes
        .iter()
        .any(|binding| binding.node == target.actor && !binding.withdrawn);
    let Some(index) = claim
        .nodes
        .iter()
        .position(|binding| binding.node == source.actor)
    else {
        if target_bound
            && listens(&target_listener, target.actor)
            && !source_addresses.contains(&address)
        {
            return Ok(Plan::new(Applied::Empty));
        }
        return Err(ErrorCode::HostnameAddressSourceMismatch.into());
    };
    if !listens(&source_listener, source.actor) || !source_addresses.contains(&address) {
        return Err(ErrorCode::HostnameAddressSourceMismatch.into());
    }
    let old = &claim.nodes[index];
    let clock = maintenance::clock(reader)?.at;
    if old.grant_deadline.is_some_and(|deadline| clock < deadline) {
        return Err(ErrorCode::IngressWithdrawalPending.into());
    }
    if claim.order_attempt.is_some() {
        return Err(ErrorCode::HostnameOrderPending.into());
    }
    if target_listener.is_some()
        || count(reader, &RecordKey::IngressFence(target.actor))? >= claim.generation
    {
        return Err(ErrorCode::HostnameAddressTargetUnavailable.into());
    }

    let mut plan = Plan::new(Applied::Empty);
    let source_routes = http::routes(reader, &mut plan, source.actor)?;
    let target_routes = http::routes(reader, &mut plan, target.actor)?;
    if source_routes
        .iter()
        .chain(&target_routes)
        .any(|candidate| *candidate != route)
        || ingress::tcp_uses_address(reader, source.actor, address)?
        || ports::another_host_allows_address(reader, source.actor, address)?
    {
        return Err(ErrorCode::HostnameAddressInUse.into());
    }
    if target_addresses.len() >= MAX_INGRESS_BINDS
        || ingress::tcp_listener_count(reader, target.actor)? + WEB_PORTS.len()
            > usize::from(ingress::limits(reader)?.node_listeners)
    {
        return Err(ErrorCode::IngressListenerLimit.into());
    }
    ingress::require_platform(reader, target.actor, clock)?;

    if let Some(attachment) = old.attachment {
        upstream::release(reader, &mut plan, route, source.actor, attachment, None)?;
    }
    retire_node(reader, &mut claim.nodes[index], &mut plan)?;
    if target_bound {
        claim.nodes.remove(index);
    } else {
        if claim
            .nodes
            .iter()
            .any(|binding| binding.node.node_id == target_id)
        {
            return Err(ErrorCode::HostnameAddressTargetUnavailable.into());
        }
        claim.nodes[index] = HostnameNode {
            node: target.actor,
            ready: false,
            withdrawn: false,
            grant_deadline: None,
            attachment: None,
            attachment_issue: None,
        };
        claim.nodes.sort_unstable_by_key(|binding| binding.node);
    }
    claim.state = HostnameState::Verified;
    http::index(reader, &mut plan, source.actor, route, false)?;
    http::index(reader, &mut plan, target.actor, route, true)?;
    source_addresses.retain(|allowed| *allowed != address);
    target_addresses.push(address);
    target_addresses.sort_unstable();
    plan.put(
        RecordKey::IngressAddresses(source.actor),
        Record::IngressAddresses(source_addresses),
    );
    plan.put(
        RecordKey::IngressAddresses(target.actor),
        Record::IngressAddresses(target_addresses),
    );
    plan.put(RecordKey::SharedWebListeners(source_id), Record::Pruned);
    plan.put(
        RecordKey::SharedWebListeners(target_id),
        Record::SharedWebListeners(
            target.actor,
            SharedWebListeners {
                addresses: vec![address],
                ports: WEB_PORTS.into(),
            },
        ),
    );
    // Both reservations use the same ports, so their installation counts
    // stay the same. The claim keeps its ownership epoch and certificate.
    save(&mut plan, claim);
    Ok(plan)
}
