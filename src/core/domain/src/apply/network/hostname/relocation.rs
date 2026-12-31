use super::*;

/// Transfer an address and one of its HTTPS claims in the same commit.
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
    if tunnel::exists_for_route(reader, route)? {
        return Err(ErrorCode::HostnameAddressTunnel.into());
    }
    let source_host = ports::ingress_host(reader, source_id)?;
    let current = claim(reader, route)?;
    let old = current.as_ref().and_then(|claim| {
        claim
            .nodes
            .iter()
            .find(|binding| binding.node.node_id == source_id)
    });
    let source = old.map_or(source_host.actor, |binding| binding.node);
    let completed = old.is_none()
        && match &current {
            Some(claim) => already_moved(reader, claim, target_id, address)?,
            None => false,
        };
    if !completed && !source_host.excludes(source) {
        return Err(ErrorCode::HostnameAddressSourceUnconfirmed.into());
    }
    let mut claim = current.ok_or(ErrorCode::NotFound)?;
    mutation::expect_version(claim.generation, expected)?;
    if !matches!(claim.state, HostnameState::Verified | HostnameState::Active)
        || owner(reader, &claim.hostname)? != Some(route)
    {
        return Err(ErrorCode::HostnameProofStale.into());
    }
    if completed {
        return Ok(Plan::new(Applied::Empty));
    }

    let target = ports::find_ingress_host(reader, target_id)?
        .ok_or(ErrorCode::HostnameAddressTargetUnavailable)?;
    let mut source_addresses = ingress::addresses(reader, source)?;
    let mut target_addresses = ingress::addresses(reader, target.actor)?;
    let source_listener = reservation(reader, source_id)?;
    let target_listener = reservation(reader, target_id)?;
    let source_allows = source_addresses.contains(&address);
    let target_allows = target_addresses.contains(&address);
    let target_listens = listens(target_listener.as_ref(), target.actor, address);
    let target_has_address = target_listens && target_allows;

    let target_bound = claim
        .nodes
        .iter()
        .any(|binding| binding.node == target.actor && !binding.withdrawn);
    let Some(index) = claim
        .nodes
        .iter()
        .position(|binding| binding.node == source)
    else {
        return Err(ErrorCode::HostnameAddressSourceMismatch.into());
    };
    if !(listens(source_listener.as_ref(), source, address)
        && (source_allows || target_has_address))
    {
        return Err(ErrorCode::HostnameAddressSourceMismatch.into());
    }
    let old = &claim.nodes[index];
    let clock = maintenance::clock(reader)?.at;
    if !target.eligible(project)
        || (target_listener.is_some() && !target_listens)
        || count(reader, &RecordKey::IngressFence(target.actor))? >= claim.generation
    {
        return Err(ErrorCode::HostnameAddressTargetUnavailable.into());
    }

    let mut plan = Plan::new(Applied::Empty);
    let source_routes = http::routes(reader, &mut plan, source)?;
    for candidate in &source_routes {
        let other = super::claim(reader, *candidate)?.ok_or(StoreError::Corrupt)?;
        if has_live_grant(&other, source, clock) {
            return Err(ErrorCode::IngressWithdrawalPending.into());
        }
    }
    if old.grant_deadline.is_some_and(|deadline| clock < deadline)
        || ingress::tcp_uses_address(reader, source, address, Some(clock))?
    {
        return Err(ErrorCode::IngressWithdrawalPending.into());
    }
    if ports::another_host_uses_address(reader, [source, target.actor], address, clock)? {
        return Err(ErrorCode::HostnameAddressInUse.into());
    }
    if (!target_allows && target_addresses.len() >= MAX_INGRESS_BINDS)
        || (!target_listens
            && ingress::tcp_listener_count(reader, target.actor)? + WEB_PORTS.len()
                > usize::from(ingress::limits(reader)?.node_listeners))
    {
        return Err(ErrorCode::IngressListenerLimit.into());
    }
    ingress::require_platform(reader, target.actor, clock)?;
    order::move_address(reader, &mut plan, &claim, source, target.actor, clock)?;

    // Also covers sources removed before ingress was fenced on removal.
    ingress::fence(&mut plan, reader, source, true)?;
    if let Some(attachment) = old.attachment {
        upstream::release(reader, &mut plan, route, source, attachment, None)?;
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
    http::index(reader, &mut plan, source, route, false)?;
    http::index(reader, &mut plan, target.actor, route, true)?;
    if source_allows {
        source_addresses.retain(|allowed| *allowed != address);
        plan.put(
            RecordKey::IngressAddresses(source),
            Record::IngressAddresses(source_addresses),
        );
    }
    if !target_allows {
        target_addresses.push(address);
        target_addresses.sort_unstable();
        plan.put(
            RecordKey::IngressAddresses(target.actor),
            Record::IngressAddresses(target_addresses),
        );
    }
    // Keep the source reservation as the address record for remaining
    // claims. Without the allowlist entry it cannot authorize a listener.
    let last_source = source_routes.iter().all(|candidate| *candidate == route);
    if last_source {
        plan.put(RecordKey::SharedWebListeners(source_id), Record::Pruned);
    }
    if !target_listens {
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
    }
    if last_source == target_listens {
        for port in WEB_PORTS {
            adjust_count(
                &mut plan,
                reader,
                RecordKey::SharedWebPort(port),
                !target_listens,
            )?;
        }
    }
    save(&mut plan, claim);
    Ok(plan)
}

fn already_moved(
    reader: &impl Reader,
    claim: &HostnameClaim,
    target_id: Uuid,
    address: IpAddr,
) -> StorageResult<bool> {
    let Some(target) = ports::find_ingress_host(reader, target_id)? else {
        return Ok(false);
    };
    Ok(claim
        .nodes
        .iter()
        .any(|binding| binding.node == target.actor && !binding.withdrawn)
        && listens(
            reservation(reader, target_id)?.as_ref(),
            target.actor,
            address,
        )
        && ingress::addresses(reader, target.actor)?.contains(&address))
}

fn listens(
    reservation: Option<&(NodeActor, SharedWebListeners)>,
    node: NodeActor,
    address: IpAddr,
) -> bool {
    reservation.as_ref().is_some_and(|(actor, listeners)| {
        *actor == node && listeners.addresses == [address] && listeners.ports == WEB_PORTS
    })
}
