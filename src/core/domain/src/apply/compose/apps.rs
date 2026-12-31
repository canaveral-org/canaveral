//! Composition for the apps a project shows: Access keeps the tiles,
//! Container knows whether a service works, Network its public address and
//! Identity the people.

use crate::RouteBackend;
use crate::apply::container::ServiceView;
use crate::apply::endpoint_projection::{ComposedEndpoints, client_port};
use crate::apply::*;
use crate::apps::{AppHealth, AppTurn};
use network::EndpointGrants as _;

/// How often the current version of a service may exit before it counts as
/// broken. One exit is often a service that came up before what it needs.
const FAILED_STARTS: u32 = 3;

fn service_object(project: ProjectScope, id: Uuid) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id,
    )
}

/// The service, unless it is missing or being deleted.
fn service(
    reader: &impl Reader,
    project: ProjectScope,
    id: Uuid,
) -> Decision<Option<PermanentResource>> {
    match object_resource(reader, service_object(project, id))? {
        Some(Resource::Permanent(value)) => {
            Ok((value.state == PermanentState::Desired).then_some(*value))
        }
        None => Ok(None),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn health(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    now: Timestamp,
) -> Decision<AppHealth> {
    let working = container::readiness::ready_set(reader, object, value, now)?
        .iter()
        .any(|replica| replica.host_eligible);
    let view = OwnerView::reader(reader);
    let state = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut failing = false;
    for replica in 0..value.spec.replica_count() {
        let generation = permanent::slot_resource(reader, object, value, replica)?.generation;
        let restart = state
            .restart(&view, replica)?
            .filter(|restart| restart.generation == generation);
        let streak = state
            .restart_streak(&view, replica)?
            .filter(|streak| streak.generation == generation);
        failing |= restart
            .is_some_and(|restart| restart.retry_at.is_none() || restart.attempts >= FAILED_STARTS)
            || streak.is_some_and(|streak| streak.count >= FAILED_STARTS);
    }
    Ok(AppHealth {
        generation: value.generation,
        working,
        failing,
        stopped: value.spec.stopped(),
        heard_at: heard_at(reader, object, value)?,
    })
}

/// When a host last vouched for one of the service's replicas.
fn heard_at(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<Option<Timestamp>> {
    let view = OwnerView::reader(reader);
    let mut latest = None;
    for replica in 0..value.spec.replica_count() {
        if let Some(permit) = permanent::report_permit(reader, object, replica)? {
            latest = latest
                .max(container::health(&view, permit.id)?.and_then(|health| health.observed_at()));
        }
    }
    Ok(latest)
}

/// Whether the tile opens something its service really has.
fn opens(
    reader: &impl Reader,
    project: ProjectScope,
    service_id: Uuid,
    target: &AppTarget,
) -> Decision<bool> {
    Ok(match target {
        AppTarget::Port { port } => ComposedEndpoints { reader }
            .declared_port(project, service_id, port)?
            .is_some(),
        AppTarget::Address { route_id } => {
            public_route(reader, project, service_id, *route_id)?.is_some()
        }
    })
}

/// The route, while it is a public one of the project to the service.
fn public_route(
    reader: &impl Reader,
    project: ProjectScope,
    service_id: Uuid,
    route_id: Uuid,
) -> Decision<Option<(Object, PermanentResource)>> {
    let object = obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Route,
        },
        route_id,
    );
    let Some(Resource::Permanent(value)) = object_resource(reader, object)? else {
        return Ok(None);
    };
    let PermanentConfig::Route(spec) = &value.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    let to_service = matches!(
        &spec.backend,
        RouteBackend::Service { service_id: backend, .. } if *backend == service_id
    );
    Ok((value.state == PermanentState::Desired
        && spec.audience == RouteAudience::Public
        && to_service)
        .then_some((object, *value)))
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let Mutation::ShowApp {
        project,
        service_id,
        tile,
    } = &command.mutation
    else {
        return apps::change(reader, identity, command);
    };
    if !tile.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let value = service(reader, *project, *service_id)?.ok_or(ErrorCode::NotFound)?;
    let offer = apps::Offer {
        health: health(
            reader,
            service_object(*project, *service_id),
            &value,
            command.at,
        )?,
        opens: opens(reader, *project, *service_id, &tile.opens)?,
    };
    apps::show(reader, *project, *service_id, tile, offer, command.at)
}

/// Keeps the tiles in step with the services a command changed: notes when
/// one got a new version, first worked and stopped, and drops the tile of a
/// service that goes away.
pub(in crate::apply) fn follow(
    plan: &mut Plan,
    reader: &impl Reader,
    now: Timestamp,
) -> StorageResult<()> {
    let mut changed = std::collections::BTreeMap::new();
    for (key, row) in &plan.writes {
        let RecordKey::Subject(Subject::Object(object)) = key else {
            continue;
        };
        let Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        } = object.collection
        else {
            continue;
        };
        let after = match row {
            Record::Resource(Resource::Permanent(value))
                if value.state == PermanentState::Desired =>
            {
                let view = plan.view(reader);
                let state = ServiceView::of(*object).ok_or(StoreError::Corrupt)?;
                let rollout = state.rollout(&view)?;
                let images = storage::current_images(&view, *object, value.generation)?;
                let ready = value.observed.iter().any(|report| {
                    if report.state != ReplicaState::Ready {
                        return false;
                    }
                    report.generation == value.generation
                        || (rollout.kept.get(&report.replica) == Some(&report.generation)
                            && rollout
                                .settings
                                .get(&report.generation)
                                .is_some_and(|earlier| {
                                    permanent::same_copies(&earlier.spec, &value.spec)
                                        && images.is_some()
                                        && images == earlier.images
                                }))
                });
                Some((value.generation, value.spec.stopped(), ready))
            }
            _ => None,
        };
        changed.insert((project, object.id), after);
    }
    for ((project, id), after) in changed {
        let Some(mut app) = apps::get(&plan.view(reader), project, id)? else {
            continue;
        };
        let Some((generation, stopped, ready)) = after else {
            plan.stage(apps::stage(project, id, None));
            continue;
        };
        let object = service_object(project, id);
        let Some(Resource::Permanent(before)) = object_resource(reader, object)? else {
            return Err(StoreError::Corrupt);
        };
        let history = app.history;
        let turn = AppTurn {
            generation,
            changed: generation != before.generation,
            started: before.spec.stopped() && !stopped,
            stopped,
            ready,
            heard_at: heard_at(reader, object, &before)?,
        };
        app.history.follow(turn, now);
        if app.history != history {
            plan.stage(apps::stage(project, id, Some(app)));
        }
    }
    Ok(())
}

/// What the caller may see of the project's apps. A member gets exactly the
/// tiles, their plain state and whom to ask.
pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    now: Timestamp,
) -> Decision<View> {
    let target = Target::Project(project);
    check(
        reader,
        identity,
        route(OperationId::ListShownApps).action(),
        target,
    )?;
    let admin = match check(reader, identity, Action::ManageApps, target) {
        Ok(()) => true,
        Err(Failure::Rejected(_)) => false,
        Err(error) => return Err(error),
    };
    let account = identity.account();
    let mut items = Vec::new();
    for (id, app) in apps::list(reader, project)? {
        let Some(value) = service(reader, project, id)? else {
            continue;
        };
        let (mut state, since) = app.history.state(
            &health(reader, service_object(project, id), &value, now)?,
            now,
        );
        let PermanentConfig::Service(spec) = &value.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        let mut url = None;
        let port = match &app.tile.opens {
            AppTarget::Port { port } if client_port(spec, port).is_some() => Some(port.clone()),
            _ => None,
        };
        if let AppTarget::Address { route_id } = &app.tile.opens {
            let address = match public_route(reader, project, id, *route_id)? {
                Some((route, value)) => {
                    network::public_address(reader, route, &value, &ComposedEndpoints { reader })?
                }
                None => None,
            };
            let serving = address.as_ref().is_some_and(|address| address.serving);
            if state == AppState::Works && !serving {
                state = app.history.unreachable(now);
            }
            url = address.map(|address| address.url);
        }
        items.push(AppView {
            id,
            name: app.tile.name,
            icon: app.tile.icon,
            description: app.tile.description,
            state,
            since,
            url,
            port,
            favourite: account.is_some_and(|account| app.favourites.contains(&account)),
            reported_at: app.report.map(|report| report.at),
            opens: admin.then_some(app.tile.opens),
            reported_by: match app.report.filter(|_| admin) {
                Some(report) => Some(identity::account_name(reader, report.account_id)?),
                None => None,
            },
        });
    }
    items.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    Ok(View::ShownApps(ShownApps {
        items,
        manages: admin,
        admins: identity::project_admin_names(reader, project)?,
        clock: now,
    }))
}
