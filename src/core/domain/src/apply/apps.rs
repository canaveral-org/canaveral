//! Access's records of the apps a project shows to its members, and the
//! commands on them.
//!
//! A tile lives under the ID of its service, so a service has at most one.
//! What other owners know about the service comes in as [`Offer`] and
//! [`AppHealth`]; `compose::apps` gathers it.

use crate::apply::scope::{OwnedKey, Owner, OwnerView, Staged};
use crate::apply::*;
use crate::apps::AppHealth;
use mutation::Access;
use std::collections::BTreeSet;

fn shown(project: ProjectScope, service_id: Uuid) -> Object {
    obj(Collection::ShownApps { project }, service_id)
}

/// The record of one shown app. `None` prunes it: nothing of a hidden app
/// is kept.
struct AppKey(Object);

impl OwnedKey for AppKey {
    const OWNER: Owner = Owner::Access;
    type Value = Option<ShownApp>;

    fn record_key(&self) -> RecordKey {
        RecordKey::Subject(Subject::Object(self.0))
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        match record {
            Record::ShownApp(app) => Ok(Some(*app)),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: Self::Value) -> Record {
        value.map_or(Record::Pruned, |app| Record::ShownApp(Box::new(app)))
    }
}

pub(in crate::apply) fn get(
    view: &OwnerView<'_>,
    project: ProjectScope,
    service_id: Uuid,
) -> StorageResult<Option<ShownApp>> {
    Ok(view.get(&AppKey(shown(project, service_id)))?.flatten())
}

pub(in crate::apply) fn stage(
    project: ProjectScope,
    service_id: Uuid,
    app: Option<ShownApp>,
) -> Staged {
    Staged::new(AppKey(shown(project, service_id)), app)
}

/// Every app the project shows, by service ID.
pub(in crate::apply) fn list(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<Vec<(Uuid, ShownApp)>> {
    let rows = reader.objects(Collection::ShownApps { project }, None, MAX_SHOWN_APPS + 1)?;
    if rows.len() > MAX_SHOWN_APPS {
        return Err(StoreError::Corrupt);
    }
    rows.into_iter()
        .map(|(object, row)| {
            let app = AppKey::decode(row)?.ok_or(StoreError::Corrupt)?;
            Ok((object.id, app))
        })
        .collect()
}

/// Every command names the project and never the app: whether an app is
/// shown is told only to those who may see the list.
pub(in crate::apply) fn access(mutation: &Mutation) -> Decision<Access> {
    let (operation, project, service_id) = match *mutation {
        Mutation::ShowApp {
            project,
            service_id,
            ..
        } => (OperationId::ShowApp, project, service_id),
        Mutation::HideApp {
            project,
            service_id,
        } => (OperationId::HideApp, project, service_id),
        Mutation::SetAppFavourite {
            project,
            service_id,
            ..
        } => (OperationId::SetAppFavourite, project, service_id),
        Mutation::ReportApp {
            project,
            service_id,
        } => (OperationId::ReportApp, project, service_id),
        Mutation::ClearAppReport {
            project,
            service_id,
        } => (OperationId::ClearAppReport, project, service_id),
        _ => return Err(StoreError::Corrupt.into()),
    };
    let route = route(operation);
    Ok(Access {
        action: route.action(),
        target: Target::Project(project),
        method: Some(route.method),
        path: route.path(&[project.organisation_id, project.project_id, service_id]),
    })
}

/// What the other owners say about a tile an admin wants to show.
pub(in crate::apply) struct Offer {
    pub health: AppHealth,
    /// The service has the port, or the project the public route to it, that
    /// the tile opens.
    pub opens: bool,
}

pub(in crate::apply) fn show(
    reader: &impl Reader,
    project: ProjectScope,
    service_id: Uuid,
    tile: &AppTile,
    offer: Offer,
    now: Timestamp,
) -> Decision<Plan> {
    if !offer.opens {
        return Err(ErrorCode::AppTargetInvalid.into());
    }
    let app = match get(&OwnerView::reader(reader), project, service_id)? {
        Some(app) => ShownApp {
            tile: tile.clone(),
            ..app
        },
        None => {
            if list(reader, project)?.len() >= MAX_SHOWN_APPS {
                return Err(ErrorCode::AppLimit.into());
            }
            ShownApp {
                tile: tile.clone(),
                favourites: BTreeSet::new(),
                report: None,
                history: AppHistory::begin(&offer.health, now),
            }
        }
    };
    Ok(written(project, service_id, Some(app)))
}

/// The commands on an app that is already shown.
pub(in crate::apply) fn change(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let existing = |project, service_id| -> Decision<ShownApp> {
        Ok(get(&OwnerView::reader(reader), project, service_id)?.ok_or(ErrorCode::NotFound)?)
    };
    match command.mutation {
        Mutation::HideApp {
            project,
            service_id,
        } => {
            existing(project, service_id)?;
            Ok(written(project, service_id, None))
        }
        Mutation::SetAppFavourite {
            project,
            service_id,
            favourite,
        } => {
            let mut app = existing(project, service_id)?;
            let account = identity.account().ok_or(ErrorCode::Forbidden)?;
            // The choices of people who left go with the next one, so the
            // record never outgrows the project.
            let mut favourites = BTreeSet::new();
            for other in app.favourites {
                if other != account && identity::in_project(reader, other, project)? {
                    favourites.insert(other);
                }
            }
            if favourite {
                favourites.insert(account);
            }
            app.favourites = favourites;
            Ok(written(project, service_id, Some(app)))
        }
        Mutation::ReportApp {
            project,
            service_id,
        } => {
            let mut app = existing(project, service_id)?;
            let account_id = identity.account().ok_or(ErrorCode::Forbidden)?;
            if app.report.is_some_and(|report| report.stands(command.at)) {
                return Ok(Plan::new(Applied::Empty));
            }
            app.report = Some(AppReport {
                account_id,
                at: command.at,
            });
            Ok(written(project, service_id, Some(app)))
        }
        Mutation::ClearAppReport {
            project,
            service_id,
        } => {
            let mut app = existing(project, service_id)?;
            if app.report.take().is_none() {
                return Ok(Plan::new(Applied::Empty));
            }
            Ok(written(project, service_id, Some(app)))
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn written(project: ProjectScope, service_id: Uuid, app: Option<ShownApp>) -> Plan {
    let mut plan = Plan::new(Applied::Empty);
    plan.stage(stage(project, service_id, app));
    plan
}
