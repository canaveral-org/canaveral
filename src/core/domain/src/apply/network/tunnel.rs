use super::*;
use crate::tunnel::{
    MAX_PROVIDER_RETRY_SECONDS, MAX_TUNNEL_DELEGATIONS, MAX_TUNNEL_HOSTNAMES,
    TUNNEL_CLEANUP_RECHECK, TUNNEL_CONNECTOR_LEASE_SECONDS, TUNNEL_DISPATCH_SECONDS,
    TUNNEL_STOP_GRACE, TunnelConnector, TunnelDispatch, TunnelEffect, TunnelEffectResult,
    TunnelHandle, TunnelHostnameStatus, TunnelMutation, TunnelNodeGrant, TunnelOriginGrant,
    TunnelOriginReport, TunnelPublication, TunnelQuery, TunnelState, TunnelStatus, TunnelWait,
};

pub(super) fn state(reader: &impl Reader) -> StorageResult<TunnelState> {
    match reader.get(&RecordKey::TunnelState)? {
        None => Ok(TunnelState::default()),
        Some(Record::TunnelState(row)) => Ok(*row),
        _ => Err(StoreError::Corrupt),
    }
}

fn save(plan: &mut Plan, mut row: TunnelState) -> Decision<()> {
    row.revision = row.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    plan.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)));
    Ok(())
}

pub(super) fn access(step: &TunnelMutation) -> Decision<mutation::Access> {
    use TunnelMutation::*;
    let (operation, target) = match *step {
        Claim { route, .. } => {
            return ingress::route_access(
                route,
                operation::route(OperationId::PublishTunneledHostname),
            );
        }
        Withdraw { route } => {
            return ingress::route_access(
                route,
                operation::route(OperationId::WithdrawTunneledHostname),
            );
        }
        Begin { .. } | Resume { .. } | Complete { .. } | Assign { .. } => {
            return Ok(mutation::Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            });
        }
        Configure { .. } => (OperationId::ConfigureTunnel, Target::Installation),
        RemoveProvider | AbandonProvider => {
            (OperationId::RemoveTunnelProvider, Target::Installation)
        }
        Delegate { .. } => (OperationId::SetTunnelDelegation, Target::Installation),
    };
    let endpoint = operation::route(operation);
    Ok(mutation::Access {
        action: endpoint.action(),
        target,
        method: Some(endpoint.method),
        path: endpoint.path(&[]),
    })
}

pub(super) fn guard(reader: &impl Reader, identity: Identity, mutation: &Mutation) -> Decision<()> {
    match mutation {
        Mutation::Tunnel {
            command: TunnelMutation::Claim { route, .. },
        } => ingress::check_publish(reader, identity, *route, false),
        Mutation::Tunnel {
            command: TunnelMutation::Withdraw { route },
        } => ingress::check_publish(reader, identity, *route, true),
        _ => Ok(()),
    }
}

fn route_status(
    row: &TunnelState,
    publication: &TunnelPublication,
    now: Timestamp,
) -> TunnelHostnameStatus {
    let ready = row
        .connectors
        .iter()
        .filter(|node| {
            row.connector_serves(node, now) && row.origin_ready(node.node, publication.intent, now)
        })
        .count();
    let reason = if publication.withdrawing_since.is_some() {
        TunnelWait::Withdrawing
    } else if publication.dns_conflict {
        TunnelWait::DnsOccupied
    } else if let Some(reason) = publication.issue.or(row.issue) {
        reason
    } else if row.tunnel.as_ref().is_none_or(|tunnel| tunnel.id.is_none()) {
        TunnelWait::TunnelPending
    } else if row
        .tunnel
        .as_ref()
        .is_none_or(|tunnel| tunnel.token.is_none())
    {
        TunnelWait::TokenPending
    } else if ready == 0
        && row.connectors.iter().any(|node| {
            !node.stopping
                && now < node.until
                && !row.origin_ready(node.node, publication.intent, now)
        })
    {
        TunnelWait::OriginPending
    } else if ready == 0 {
        TunnelWait::ConnectorPending
    } else if !row
        .routes
        .iter()
        .any(|route| route.origin == publication.intent)
    {
        TunnelWait::RoutesPending
    } else if publication.dns_id.is_none() {
        TunnelWait::DnsPending
    } else if ready == 1 {
        TunnelWait::OnlyOneConnector
    } else {
        TunnelWait::Active
    };
    TunnelHostnameStatus {
        hostname: publication.hostname.clone(),
        route_id: publication.route.id,
        generation: publication.generation,
        reason,
    }
}

fn connector_hosts(
    reader: &impl Reader,
    row: &TunnelState,
    incoming: Option<ProjectScope>,
    now: Timestamp,
) -> Decision<Vec<NodeActor>> {
    let mut projects = row
        .publications
        .iter()
        .filter(|item| item.withdrawing_since.is_none())
        .map(|item| ingress::route_project(item.route))
        .collect::<Decision<Vec<_>>>()?;
    projects.extend(incoming);
    eligible_hosts(reader, &projects, now, incoming.is_none())
}

fn eligible_hosts(
    reader: &impl Reader,
    projects: &[ProjectScope],
    now: Timestamp,
    require_connector: bool,
) -> Decision<Vec<NodeActor>> {
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let mut nodes = Vec::new();
    for host in ports::tunnel_hosts(reader)? {
        if projects.iter().all(|project| host.eligible(*project))
            && reader.get(&RecordKey::IngressFence(host.actor))?.is_none()
            && !crate::protected_host_suspect(reader, host.actor)?
            && (!require_connector
                || matches!(reader.get(&RecordKey::TunnelPlatform(host.actor))?,
                Some(Record::ExecutionRevision(until)) if now < until))
        {
            nodes.push(host.actor);
        }
    }
    Ok(nodes)
}

fn admit_claim(
    reader: &impl Reader,
    row: &TunnelState,
    project: ProjectScope,
    now: Timestamp,
) -> Decision<()> {
    if !ports::organisation_active(reader, project.organisation_id)? {
        return Err(ErrorCode::TunnelOrganisationInactive.into());
    }
    let candidates = connector_hosts(reader, row, Some(project), now)?;
    if !candidates.is_empty()
        && row.connectors.iter().all(|connector| {
            connector.stopping || now >= connector.until || candidates.contains(&connector.node)
        })
    {
        return Ok(());
    }
    if eligible_hosts(reader, &[project], now, false)?.is_empty() {
        Err(ErrorCode::TunnelNoEligibleNode.into())
    } else {
        Err(ErrorCode::TunnelConnectorConflict.into())
    }
}

fn delegated(
    delegations: &[crate::tunnel::TunnelDelegation],
    project: ProjectScope,
    name: &str,
) -> bool {
    let mut exact = delegations
        .iter()
        .filter(|grant| !grant.suffix && grant.name == name);
    if let Some(grant) = exact.next() {
        return exact.next().is_none() && grant.project == project;
    }
    delegations.iter().any(|grant| grant.allows(project, name))
}

pub(super) fn read(reader: &impl Reader, identity: Identity, query: TunnelQuery) -> Decision<View> {
    let row = state(reader)?;
    let now = maintenance::clock(reader)?.at;
    match query {
        TunnelQuery::Work => {
            check(reader, identity, Action::Internal, Target::Public)?;
            Ok(View::TunnelState(Box::new(row)))
        }
        TunnelQuery::Candidates => {
            check(reader, identity, Action::Internal, Target::Public)?;
            Ok(View::TunnelCandidates(connector_hosts(
                reader, &row, None, now,
            )?))
        }
        TunnelQuery::Operator => {
            check(
                reader,
                identity,
                Action::ConfigureIngress,
                Target::Installation,
            )?;
            Ok(View::TunnelStatus(Box::new(TunnelStatus {
                account: row
                    .provider
                    .as_ref()
                    .map(|provider| provider.account.clone()),
                key_revision: row
                    .provider
                    .as_ref()
                    .map_or(0, |provider| provider.key_revision),
                https_ends_at_provider: true,
                security_notice: "Visitor HTTPS ends at the provider, which can read the traffic."
                    .into(),
                hostnames: row
                    .publications
                    .iter()
                    .map(|publication| route_status(&row, publication, now))
                    .collect(),
                connectors: row
                    .connectors
                    .iter()
                    .map(|node| TunnelConnector {
                        ready: row.connector_serves(node, now),
                        ..node.clone()
                    })
                    .collect(),
                delegations: row.delegations,
            })))
        }
        TunnelQuery::Publication(route) => {
            check(
                reader,
                identity,
                Action::ReadPermanent,
                Target::Object(route),
            )?;
            let publication = row.publication(route).ok_or(ErrorCode::NotFound)?;
            Ok(View::TunnelStatus(Box::new(TunnelStatus {
                account: None,
                key_revision: 0,
                https_ends_at_provider: true,
                security_notice: "Visitor HTTPS ends at the provider, which can read the traffic."
                    .into(),
                hostnames: vec![route_status(&row, publication, now)],
                connectors: Vec::new(),
                delegations: Vec::new(),
            })))
        }
    }
}

pub(super) fn exists_for_route(reader: &impl Reader, route: Object) -> StorageResult<bool> {
    Ok(state(reader)?.publication(route).is_some())
}

pub(super) fn public_address(
    reader: &impl Reader,
    route: Object,
) -> Decision<Option<PublicAddress>> {
    let row = state(reader)?;
    let Some(publication) = row
        .publication(route)
        .filter(|row| row.withdrawing_since.is_none())
    else {
        return Ok(None);
    };
    let status = route_status(&row, publication, maintenance::clock(reader)?.at);
    Ok(Some(PublicAddress {
        url: format!("https://{}", publication.hostname),
        serving: matches!(
            status.reason,
            TunnelWait::OnlyOneConnector | TunnelWait::Active
        ),
    }))
}

pub(super) fn prepare(
    reader: &impl Reader,
    command: &CommandV2,
    step: &TunnelMutation,
    grants: &impl EndpointGrants,
) -> Decision<Plan> {
    use TunnelMutation::*;
    let mut row = state(reader)?;
    let mut plan = Plan::new(Applied::Empty);
    let now = command.at;
    if matches!(step, RemoveProvider | AbandonProvider) {
        let provider = row
            .provider
            .as_ref()
            .ok_or(ErrorCode::TunnelProviderMissing)?;
        mutation::expect_version(provider.key_revision, command.if_match)?;
    }
    match step {
        Configure {
            provider,
            expected_revision,
        } => {
            mutation::expect_version(
                row.provider
                    .as_ref()
                    .map_or(0, |existing| existing.key_revision),
                Some(*expected_revision),
            )?;
            if expected_revision.checked_add(1) != Some(provider.key_revision)
                || !provider.account.is_valid()
                || provider.credential.is_nil()
                || !provider.key.is_valid()
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if row
                .provider
                .as_ref()
                .is_some_and(|existing| !existing.account.same_scope(&provider.account))
            {
                return Err(ErrorCode::TunnelScopeChanged.into());
            }
            row.provider = Some(provider.clone());
            for publication in &mut row.publications {
                if publication.issue == Some(TunnelWait::ProviderKeyDenied) {
                    publication.issue = None;
                    publication.retry_at = 0;
                }
            }
            if row.issue != Some(TunnelWait::ProviderRateLimited) {
                row.issue = None;
                row.retry_at = 0;
            }
        }
        Delegate {
            delegation,
            allowed,
        } => {
            let provider = row
                .provider
                .as_ref()
                .ok_or(ErrorCode::TunnelProviderMissing)?;
            ports::require_project(reader, delegation.project)?;
            if replay_canonical_hostname(&delegation.name).as_deref()
                != Ok(delegation.name.as_str())
                || !provider.account.contains(&delegation.name)
            {
                return Err(ErrorCode::HostnameInvalid.into());
            }
            if *allowed && !delegation.suffix {
                let granted_elsewhere = row.delegations.iter().any(|grant| {
                    !grant.suffix
                        && grant.name == delegation.name
                        && grant.project != delegation.project
                });
                let published_elsewhere = row.publications.iter().any(|publication| {
                    publication.hostname == delegation.name
                        && publication.route.collection.project() != Some(delegation.project)
                });
                if granted_elsewhere || published_elsewhere {
                    return Err(ErrorCode::TunnelDelegationConflict.into());
                }
            }
            match row.delegations.binary_search(delegation) {
                Ok(index) if !allowed => {
                    row.delegations.remove(index);
                }
                Err(index) if *allowed && row.delegations.len() < MAX_TUNNEL_DELEGATIONS => {
                    row.delegations.insert(index, delegation.clone());
                }
                Err(_) if *allowed => return Err(ErrorCode::HostnameLimit.into()),
                _ => return Ok(plan),
            }
            for publication in &mut row.publications {
                let project = ingress::route_project(publication.route)?;
                if !delegated(&row.delegations, project, &publication.hostname) {
                    publication.withdrawing_since.get_or_insert(now);
                    publication.retry_at = 0;
                }
            }
        }
        Claim {
            route,
            route_generation,
            intent,
        } => {
            let project = ingress::route_project(*route)?;
            row.provider
                .as_ref()
                .ok_or(ErrorCode::TunnelProviderMissing)?;
            let permanent = permanent::row(reader, *route)?;
            if permanent.generation != *route_generation {
                return Err(ErrorCode::IngressClaimStale.into());
            }
            let PermanentConfig::Route(spec) = permanent.spec.workload else {
                return Err(ErrorCode::HostnameInvalid.into());
            };
            let RouteListener::Https { hostname, .. } = spec.listener else {
                return Err(ErrorCode::HostnameInvalid.into());
            };
            let hostname = replay_canonical_hostname(&hostname)?;
            if intent.is_nil()
                || permanent.state != PermanentState::Desired
                || spec.audience != RouteAudience::Public
                || !ingress::backend_exists(grants, project, &spec.backend)?
            {
                return Err(ErrorCode::HostnameInvalid.into());
            }
            if !delegated(&row.delegations, project, &hostname) {
                return Err(ErrorCode::TunnelHostnameNotDelegated.into());
            }
            if hostname::holds_route(reader, *route)? || row.publication(*route).is_some() {
                return Err(ErrorCode::HostnameAlreadyClaimed.into());
            }
            let active = row
                .publications
                .iter()
                .filter(|item| item.withdrawing_since.is_none())
                .count();
            if row.publications.len() >= MAX_TUNNEL_HOSTNAMES
                || active >= usize::from(ingress::limits(reader)?.node_listeners)
            {
                return Err(ErrorCode::HostnameLimit.into());
            }
            if reader
                .get(&RecordKey::HostnameOwner(hostname.clone()))?
                .is_some()
                || row
                    .publications
                    .iter()
                    .any(|publication| publication.intent == *intent)
            {
                return Err(ErrorCode::HostnameUnavailable.into());
            }
            admit_claim(reader, &row, project, now)?;
            // Finish uncertain deletion before creating any replacement.
            if row
                .tunnel
                .as_ref()
                .is_some_and(|handle| handle.empty_since.is_some())
            {
                return Err(ErrorCode::TunnelProviderInUse.into());
            }
            let generation = ingress::sequence(reader)?
                .checked_add(1)
                .filter(|generation| *generation <= MAX_API_INTEGER)
                .ok_or(StoreError::Corrupt)?;
            plan.put(
                RecordKey::IngressSequence,
                Record::ExecutionRevision(generation),
            );
            plan.put(
                RecordKey::HostnameOwner(hostname.clone()),
                Record::PermanentObject(*route),
            );
            row.tunnel.get_or_insert(TunnelHandle {
                intent: *intent,
                id: None,
                token: None,
                token_revision: 0,
                empty_since: None,
                checked_absent: false,
            });
            hostname::create_tunnel(
                reader,
                &mut plan,
                *route,
                *route_generation,
                hostname.clone(),
                generation,
            )?;
            row.publications.push(TunnelPublication {
                route: *route,
                hostname,
                generation,
                intent: *intent,
                dns_id: None,
                dns_target: None,
                issue: None,
                retry_at: 0,
                withdrawing_since: None,
                checked_absent: false,
                dns_conflict: false,
            });
            row.publications.sort_by(|a, b| a.hostname.cmp(&b.hostname));
        }
        Withdraw { route } => {
            let publication = row
                .publications
                .iter_mut()
                .find(|row| row.route == *route)
                .ok_or(ErrorCode::NotFound)?;
            mutation::expect_version(publication.generation, command.if_match)?;
            publication.withdrawing_since.get_or_insert(now);
            publication.retry_at = 0;
        }
        RemoveProvider => {
            if row.tunnel.is_some() || !row.publications.is_empty() || row.effect.is_some() {
                return Err(ErrorCode::TunnelProviderInUse.into());
            }
            row.provider = None;
            row.delegations.clear();
            row.issue = None;
            row.retry_at = 0;
        }
        AbandonProvider => {
            let abandoned = crate::tunnel::AbandonedTunnel {
                tunnel_id: row.tunnel.as_ref().and_then(|handle| handle.id.clone()),
                records: row
                    .publications
                    .iter()
                    .map(|item| crate::tunnel::AbandonedTunnelRecord {
                        hostname: item.hostname.clone(),
                        id: item.dns_id.clone(),
                        intent: item.intent,
                    })
                    .collect(),
            };
            plan = Plan::new(Applied::AbandonedTunnel(Box::new(abandoned)));
            row.connectors.clear();
            for item in &mut row.publications {
                item.withdrawing_since = Some(now);
                plan.put(
                    RecordKey::HostnameOwner(item.hostname.clone()),
                    Record::Pruned,
                );
            }
            sync_claims(reader, &mut plan, &row, now)?;
            row = TunnelState {
                revision: row.revision,
                effect_number: row.effect_number,
                ..TunnelState::default()
            };
        }
        Begin {
            expected_revision,
            effect,
            worker,
        } => {
            mutation::expect_version(row.revision, Some(*expected_revision))?;
            if worker.is_nil()
                || row.effect.is_some()
                || row.next_effect(now).as_ref() != Some(effect)
            {
                return Err(ErrorCode::IngressClaimStale.into());
            }
            row.effect_number = row
                .effect_number
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?;
            if let TunnelEffect::EnsureDns { publication } = effect {
                let item = row
                    .publications
                    .iter_mut()
                    .find(|row| row.intent == *publication)
                    .ok_or(ErrorCode::IngressClaimStale)?;
                item.dns_target = row.tunnel.as_ref().and_then(|tunnel| tunnel.id.clone());
            }
            row.effect = Some(effect.clone());
            row.dispatch = Some(TunnelDispatch {
                worker: *worker,
                until: now.saturating_add(TUNNEL_DISPATCH_SECONDS),
            });
        }
        Resume {
            expected_revision,
            worker,
        } => {
            mutation::expect_version(row.effect_number, Some(*expected_revision))?;
            if worker.is_nil()
                || row.effect.is_none()
                || now < row.retry_at
                || row.dispatch.is_some_and(|dispatch| now < dispatch.until)
            {
                return Err(ErrorCode::IngressClaimStale.into());
            }
            row.dispatch = Some(TunnelDispatch {
                worker: *worker,
                until: now.saturating_add(TUNNEL_DISPATCH_SECONDS),
            });
        }
        Complete {
            expected_revision,
            worker,
            result,
        } => {
            mutation::expect_version(row.effect_number, Some(*expected_revision))?;
            if row
                .dispatch
                .is_none_or(|dispatch| dispatch.worker != *worker || now >= dispatch.until)
            {
                return Err(ErrorCode::IngressClaimStale.into());
            }
            let previous = row.dispatch.take();
            let dispatch_end = previous.map_or(now, |dispatch| dispatch.until);
            complete(reader, &mut row, &mut plan, now, dispatch_end, result)?;
            // A timeout can leave a provider write in flight. A later
            // worker waits for the dispatch window before replaying it.
            if row.effect.is_some()
                && matches!(
                    result,
                    TunnelEffectResult::Failed {
                        reason: TunnelWait::ProviderUnavailable,
                        ..
                    }
                )
            {
                if let Some(dispatch) = previous {
                    row.retry_at = row.retry_at.max(dispatch.until);
                    row.dispatch = Some(dispatch);
                }
            }
        }
        Assign {
            expected_revision,
            nodes,
        } => {
            mutation::expect_version(row.revision, Some(*expected_revision))?;
            assign(reader, &mut row, now, nodes)?;
        }
    }
    if matches!(
        step,
        Claim { .. } | Assign { .. } | Withdraw { .. } | Delegate { .. }
    ) {
        sync_claims(reader, &mut plan, &row, now)?;
    }
    retire_uncreated(&mut row, &mut plan, now);
    save(&mut plan, row)?;
    Ok(plan)
}

fn retire_uncreated(row: &mut TunnelState, plan: &mut Plan, now: Timestamp) {
    if row.effect.is_none()
        && row
            .tunnel
            .as_ref()
            .is_some_and(|tunnel| tunnel.id.is_none())
    {
        row.publications.retain(|publication| {
            if publication.withdrawing_since.is_some()
                && publication.dns_id.is_none()
                && publication.dns_target.is_none()
            {
                plan.put(
                    RecordKey::HostnameOwner(publication.hostname.clone()),
                    Record::Pruned,
                );
                false
            } else {
                true
            }
        });
    }
    if row.publications.is_empty() {
        if let Some(handle) = &mut row.tunnel {
            handle.empty_since.get_or_insert(now);
        }
        for node in &mut row.connectors {
            node.stopping = true;
        }
    }
}

fn provider_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn complete(
    reader: &impl Reader,
    row: &mut TunnelState,
    plan: &mut Plan,
    now: Timestamp,
    dispatch_end: Timestamp,
    result: &TunnelEffectResult,
) -> Decision<()> {
    use TunnelEffect as Effect;
    use TunnelEffectResult as Result;
    let effect = row.effect.clone().ok_or(ErrorCode::IngressClaimStale)?;
    let tunnel = row.tunnel.as_mut().ok_or(ErrorCode::IngressClaimStale)?;
    if matches!(result, Result::MissingTunnel) {
        if !matches!(
            effect,
            Effect::SetRoutes { .. }
                | Effect::FetchToken
                | Effect::RotateToken
                | Effect::EnsureDns { .. }
        ) {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let missing = tunnel.id.take().ok_or(ErrorCode::IngressClaimStale)?;
        tunnel.token = None;
        row.token_holders.clear();
        row.rotate_token = false;
        row.routes.clear();
        row.origin_reports.clear();
        for connector in &mut row.connectors {
            connector.ready = false;
            connector.stopping = true;
        }
        for item in &mut row.publications {
            if item.dns_id.is_some() && item.dns_target.is_none() {
                item.dns_target = Some(missing.clone());
            }
        }
        row.effect = None;
        row.issue = None;
        row.retry_at = 0;
        return Ok(());
    }
    if let Result::Failed { reason, retry_at } = result {
        let retry = (*retry_at).max(now.saturating_add(1));
        if *reason == TunnelWait::ProviderRateLimited {
            row.issue = Some(*reason);
            row.retry_at = retry.min(now.saturating_add(MAX_PROVIDER_RETRY_SECONDS));
            return Ok(());
        }
        match effect {
            Effect::EnsureDns { publication } | Effect::RemoveDns { publication } => {
                let item = row
                    .publications
                    .iter_mut()
                    .find(|row| row.intent == publication)
                    .ok_or(ErrorCode::IngressClaimStale)?;
                item.issue = Some(*reason);
                item.retry_at = match reason {
                    TunnelWait::DnsOccupied => {
                        item.dns_conflict = true;
                        retry.max(now.saturating_add(60))
                    }
                    TunnelWait::ProviderUnavailable => retry.max(dispatch_end),
                    _ => retry,
                };
                row.effect = None;
            }
            _ => {
                if *reason == TunnelWait::DnsOccupied {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                row.issue = Some(*reason);
                row.retry_at = retry;
            }
        }
        return Ok(());
    }
    match (effect, result) {
        (Effect::EnsureTunnel, Result::Tunnel { id }) if provider_id_valid(id) => {
            tunnel.id = Some(id.clone());
        }
        (Effect::FetchToken | Effect::RotateToken, Result::Token { token }) if token.is_valid() => {
            tunnel.token = Some(token.clone());
            tunnel.token_revision = row.effect_number;
            row.token_holders.clear();
            row.rotate_token = false;
            for connector in &mut row.connectors {
                connector.ready = false;
            }
        }
        (Effect::SetRoutes { routes }, Result::Done) => row.routes = routes,
        (Effect::EnsureDns { publication }, Result::Dns { id }) if provider_id_valid(id) => {
            let item = row
                .publications
                .iter_mut()
                .find(|row| row.intent == publication)
                .ok_or(ErrorCode::IngressClaimStale)?;
            item.dns_id = Some(id.clone());
            item.dns_conflict = false;
            item.issue = None;
            item.retry_at = 0;
        }
        (Effect::EnsureDns { publication }, Result::Done) => {
            let item = row
                .publications
                .iter_mut()
                .find(|row| row.intent == publication)
                .ok_or(ErrorCode::IngressClaimStale)?;
            if item.withdrawing_since.is_none() && item.dns_conflict {
                item.dns_conflict = false;
                item.issue = None;
                item.retry_at = 0;
            }
        }
        (Effect::RemoveDns { publication }, Result::Done) => {
            let index = row
                .publications
                .iter()
                .position(|row| row.intent == publication)
                .ok_or(ErrorCode::IngressClaimStale)?;
            let item = &mut row.publications[index];
            item.dns_id = None;
            item.issue = None;
            item.retry_at = 0;
            if let Some(since) = item.withdrawing_since {
                let checked_absent = item.checked_absent;
                if checked_absent
                    && now >= since.saturating_add(TUNNEL_CLEANUP_RECHECK)
                    && !hostname::holds_route(reader, item.route)?
                {
                    plan.put(
                        RecordKey::HostnameOwner(item.hostname.clone()),
                        Record::Pruned,
                    );
                    row.publications.remove(index);
                } else {
                    item.checked_absent = true;
                    if !checked_absent || now >= since.saturating_add(TUNNEL_CLEANUP_RECHECK) {
                        item.withdrawing_since = Some(now);
                    }
                }
            } else {
                item.dns_target = None;
            }
        }
        (Effect::RemoveTunnel, Result::Done) => {
            let since = tunnel.empty_since.ok_or(ErrorCode::IngressClaimStale)?;
            if tunnel.checked_absent && now >= since.saturating_add(TUNNEL_CLEANUP_RECHECK) {
                row.tunnel = None;
                row.connectors.clear();
                row.token_holders.clear();
                row.rotate_token = false;
            } else {
                tunnel.checked_absent = true;
                tunnel.empty_since = Some(now);
            }
        }
        _ => return Err(ErrorCode::InvalidRequest.into()),
    }
    row.issue = None;
    row.retry_at = 0;
    row.effect = None;
    Ok(())
}

fn assign(
    reader: &impl Reader,
    row: &mut TunnelState,
    now: Timestamp,
    nodes: &[NodeActor],
) -> Decision<()> {
    if nodes.len() > 2
        || nodes
            .windows(2)
            .any(|pair| pair[0].node_id >= pair[1].node_id)
        || (!nodes.is_empty()
            && (row
                .tunnel
                .as_ref()
                .is_none_or(|handle| handle.token.is_none())
                || row
                    .publications
                    .iter()
                    .all(|publication| publication.withdrawing_since.is_some())))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let candidates = connector_hosts(reader, row, None, now)?;
    if nodes.iter().any(|node| !candidates.contains(node)) {
        return Err(ErrorCode::IngressNodeUnavailable.into());
    }
    row.connectors.retain(|connector| {
        nodes.contains(&connector.node) || now < connector.until.saturating_add(TUNNEL_STOP_GRACE)
    });
    if row.connectors.len()
        + nodes
            .iter()
            .filter(|node| {
                !row.connectors
                    .iter()
                    .any(|connector| connector.node == **node)
            })
            .count()
        > 4
    {
        return Err(ErrorCode::IngressNodeUnavailable.into());
    }
    for connector in &mut row.connectors {
        if nodes.contains(&connector.node) {
            connector.stopping = false;
            connector.until = now.saturating_add(TUNNEL_CONNECTOR_LEASE_SECONDS);
        } else {
            connector.stopping = true;
        }
    }
    for &node in nodes {
        if !row
            .connectors
            .iter()
            .any(|connector| connector.node == node)
        {
            row.connectors.push(TunnelConnector {
                node,
                until: now.saturating_add(TUNNEL_CONNECTOR_LEASE_SECONDS),
                ready: false,
                stopping: false,
            });
        }
    }
    row.connectors
        .sort_by_key(|connector| (connector.node.node_id, connector.node.incarnation));
    Ok(())
}

fn sync_claims(
    reader: &impl Reader,
    plan: &mut Plan,
    row: &TunnelState,
    now: Timestamp,
) -> Decision<()> {
    let nodes = row
        .connectors
        .iter()
        .filter(|node| !node.stopping && now < node.until)
        .map(|node| node.node)
        .collect::<Vec<_>>();
    for publication in &row.publications {
        hostname::sync_tunnel(
            reader,
            plan,
            publication.route,
            publication.withdrawing_since.is_none(),
            &nodes,
        )?;
    }
    Ok(())
}

pub(super) fn serves(row: &TunnelState, route: Object, node: NodeActor, now: Timestamp) -> bool {
    row.tunnel
        .as_ref()
        .is_some_and(|handle| handle.token.is_some())
        && row.publication(route).is_some_and(|publication| {
            publication.withdrawing_since.is_none() && !publication.dns_conflict
        })
        && row
            .connectors
            .iter()
            .any(|connector| connector.node == node && !connector.stopping && now < connector.until)
}

pub(super) fn binding_ended(
    reader: &impl Reader,
    route: Object,
    node: NodeActor,
    now: Timestamp,
) -> Decision<bool> {
    let row = state(reader)?;
    Ok(row.publication(route).is_some() && !serves(&row, route, node, now))
}

pub(super) fn participants(
    reader: &impl Reader,
    project: ProjectScope,
    now: Timestamp,
) -> Decision<Vec<NodeActor>> {
    let row = state(reader)?;
    let mut nodes = Vec::new();
    for connector in &row.connectors {
        if row.publications.iter().any(|publication| {
            publication.route.collection.project() == Some(project)
                && serves(&row, publication.route, connector.node, now)
        }) {
            nodes.push(connector.node);
        }
    }
    Ok(nodes)
}

#[allow(
    clippy::too_many_arguments,
    reason = "The ingress refresh supplies all authority and observations"
)]
pub(super) fn project(
    reader: &impl Reader,
    plan: &mut Plan,
    host: &IngressHost,
    now: Timestamp,
    grant_deadline: Timestamp,
    connector_ready: Option<bool>,
    reported: &std::collections::BTreeMap<Version, IngressRuntimeState>,
    grants: &impl EndpointGrants,
) -> Decision<Option<TunnelNodeGrant>> {
    let Some(ready) = connector_ready.filter(|_| host.live) else {
        return Ok(None);
    };
    if reader.get(&RecordKey::IngressFence(host.actor))?.is_some()
        || crate::protected_host_suspect(reader, host.actor)?
    {
        return Ok(None);
    }
    plan.stage(records::stage_tunnel_platform(
        host.actor,
        Some(now.saturating_add(12)),
    ));
    let mut row = state(reader)?;
    let Some(index) = row
        .connectors
        .iter()
        .position(|node| node.node == host.actor && !node.stopping && now < node.until)
    else {
        return Ok(None);
    };
    let until = row.connectors[index].until.min(grant_deadline);
    let Some(handle) = row
        .tunnel
        .as_ref()
        .filter(|handle| handle.token.is_some() && now < until)
    else {
        return Ok(None);
    };
    let (intent, token_revision) = (handle.intent, handle.token_revision);
    let mut origins = Vec::new();
    let mut observed_origins = Vec::new();
    let mut listening = false;
    let hostname_connections = hostname::limits(reader)?.hostname_connections_per_node;
    for publication in &mut row.publications {
        let project = ingress::route_project(publication.route)?;
        if publication.withdrawing_since.is_some()
            || publication.dns_conflict
            || !host.eligible(project)
            || !ports::organisation_active(reader, project.organisation_id)?
        {
            continue;
        }
        let listener = IngressRetirement {
            route: publication.route,
            generation: publication.generation,
        };
        let Some(upstream) =
            hostname::upstream::publication_for(reader, grants, listener, 0, host.actor, now)?
        else {
            continue;
        };
        hostname::https::authorize(reader, plan, publication.route, host.actor, now, until)?;
        match reported.get(&publication.generation) {
            Some(IngressRuntimeState::Listening) => {
                listening = true;
                if !upstream.backends.is_empty() {
                    observed_origins.push(publication.intent);
                }
            }
            Some(IngressRuntimeState::NoReadyReplica) => listening = true,
            _ => {}
        }
        origins.push(TunnelOriginGrant {
            hostname: publication.hostname.clone(),
            origin: publication.intent,
            upstream,
            hostname_connections,
        });
    }
    let connect = listening && row.can_deliver_token(host.actor);
    let mut changed = row.connectors[index].ready != (ready && connect);
    if connect {
        if let Err(index) = row.token_holders.binary_search(&host.actor) {
            row.token_holders.insert(index, host.actor);
            changed = true;
        }
    }
    row.connectors[index].ready = ready && connect;
    let reports = row.origin_reports.len();
    row.origin_reports.retain(|report| now < report.until);
    changed |= reports != row.origin_reports.len();
    let report = TunnelOriginReport {
        node: host.actor,
        until: until.min(now.saturating_add(6)),
        origins: observed_origins,
    };
    match (
        row.origin_reports
            .binary_search_by_key(&host.actor, |report| report.node),
        listening,
    ) {
        (Ok(index), true) => {
            let previous = &mut row.origin_reports[index];
            // Renew while there is still time for another refresh. Repeated
            // observations inside that window need no new record revision.
            if previous.origins != report.origins
                || previous.until > report.until
                || (previous.until < report.until && previous.until <= now.saturating_add(3))
            {
                *previous = report;
                changed = true;
            }
        }
        (Ok(index), false) => {
            row.origin_reports.remove(index);
            changed = true;
        }
        (Err(index), true) => {
            row.origin_reports.insert(index, report);
            changed = true;
        }
        (Err(_), false) => {}
    }
    if changed {
        save(plan, row)?;
    }
    Ok(Some(TunnelNodeGrant {
        intent,
        token_revision,
        until,
        origins,
        connect,
    }))
}

fn reader_node_lost(reader: &impl Reader, node: NodeActor) -> StorageResult<bool> {
    Ok(ports::find_ingress_host(reader, node.node_id)?
        .is_none_or(|host| host.actor != node || !host.live)
        || reader.get(&RecordKey::IngressFence(node))?.is_some()
        || crate::protected_host_suspect(reader, node)?)
}

/// A node that cannot acknowledge withdrawal still loses its grant at the
/// agreed deadline. A returning node must catch up before getting a new one.
pub(super) fn maintain(tx: &mut impl Transaction, now: Timestamp) -> StorageResult<()> {
    let mut row = state(tx)?;
    let mut changed = false;
    for connector in &mut row.connectors {
        if !connector.stopping && reader_node_lost(tx, connector.node)? {
            connector.stopping = true;
            connector.ready = false;
            changed = true;
        }
    }
    for node in &row.token_holders {
        if reader_node_lost(tx, *node)? {
            changed |= !row.rotate_token;
            row.rotate_token = true;
            break;
        }
    }
    let mut delegation_error = None;
    row.delegations
        .retain(|grant| match ports::require_project(tx, grant.project) {
            Ok(()) => true,
            Err(Failure::Rejected(ErrorCode::NotFound)) => {
                changed = true;
                false
            }
            Err(Failure::Store(error)) => {
                delegation_error = Some(error);
                true
            }
            Err(Failure::Rejected(_)) => true,
        });
    if let Some(error) = delegation_error {
        return Err(error);
    }
    let mut withdrawn = false;
    for publication in &mut row.publications {
        let project = publication
            .route
            .collection
            .project()
            .ok_or(StoreError::Corrupt)?;
        if publication.withdrawing_since.is_none()
            && !ports::organisation_active(tx, project.organisation_id)?
        {
            publication.withdrawing_since = Some(now);
            publication.retry_at = 0;
            withdrawn = true;
        }
    }
    if withdrawn {
        let mut plan = Plan::new(Applied::Empty);
        sync_claims(tx, &mut plan, &row, now).map_err(|error| match error {
            Failure::Store(error) => error,
            Failure::Rejected(_) => StoreError::Corrupt,
        })?;
        for (key, value) in plan.writes {
            tx.put(key, value)?;
        }
    }
    if changed || withdrawn {
        row.revision = row.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
        tx.put(
            RecordKey::TunnelState,
            Record::TunnelState(Box::new(row.clone())),
        )?;
    }
    let mut remaining = maintenance::PRUNE_LIMIT;
    for publication in &row.publications {
        let Some(claim) = hostname::claim(tx, publication.route)? else {
            return Err(StoreError::Corrupt);
        };
        for binding in claim.nodes.iter().filter(|binding| !binding.withdrawn) {
            if remaining == 0 {
                return Ok(());
            }
            if serves(&row, publication.route, binding.node, now)
                || binding.grant_deadline.is_some_and(|until| now < until)
            {
                continue;
            }
            match hostname::confirm(
                tx,
                Identity::Internal,
                publication.route,
                binding.node,
                publication.generation,
                now,
                false,
            ) {
                Ok(plan) => {
                    for (key, value) in plan.writes {
                        tx.put(key, value)?;
                    }
                    remaining -= 1;
                }
                Err(Failure::Store(error)) => return Err(error),
                // The exact incarnation may have been fenced and queued for
                // the existing ingress retirement pass.
                Err(Failure::Rejected(_)) => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
