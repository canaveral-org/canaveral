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
    let source_allows = source_addresses.contains(&address);
    let target_allows = target_addresses.contains(&address);
    let target_listens = listens(&target_listener, target.actor);
    let target_has_address = target_listens && target_allows;

    let target_bound = claim
        .nodes
        .iter()
        .any(|binding| binding.node == target.actor && !binding.withdrawn);
    let Some(index) = claim
        .nodes
        .iter()
        .position(|binding| binding.node == source.actor)
    else {
        if target_bound && target_has_address && !source_allows {
            return Ok(Plan::new(Applied::Empty));
        }
        return Err(ErrorCode::HostnameAddressSourceMismatch.into());
    };
    if !(listens(&source_listener, source.actor) && (source_allows || target_has_address)) {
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
    let source_routes = http::routes(reader, &mut plan, source.actor)?;
    for candidate in &source_routes {
        let other = super::claim(reader, *candidate)?.ok_or(StoreError::Corrupt)?;
        if has_live_grant(&other, source.actor, clock) {
            return Err(ErrorCode::IngressWithdrawalPending.into());
        }
    }
    if old.grant_deadline.is_some_and(|deadline| clock < deadline)
        || ingress::tcp_uses_address(reader, source.actor, address, Some(clock))?
    {
        return Err(ErrorCode::IngressWithdrawalPending.into());
    }
    if ports::another_host_uses_address(reader, [source.actor, target.actor], address)? {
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
    order::move_address(reader, &mut plan, &claim, source.actor, target.actor, clock)?;

    // Also covers sources removed before ingress was fenced on removal.
    ingress::fence(&mut plan, reader, source.actor)?;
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
    if source_allows {
        source_addresses.retain(|allowed| *allowed != address);
        plan.put(
            RecordKey::IngressAddresses(source.actor),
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

fn has_live_grant(claim: &HostnameClaim, node: NodeActor, at: Timestamp) -> bool {
    claim.nodes.iter().any(|binding| {
        binding.node == node
            && !binding.withdrawn
            && binding.grant_deadline.is_some_and(|deadline| at < deadline)
    })
}
