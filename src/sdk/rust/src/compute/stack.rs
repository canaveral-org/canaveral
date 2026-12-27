//! Stack files against a project: read what runs, plan, and carry a plan out.
//!
//! Nothing about a run is stored. A run that stopped halfway is finished by
//! the next one, because every resource names its stack and every ID follows
//! from the stack and the name.

use crate::{
    collect_pages, ApiResponse, Body, Call, CanaveralClient, Error, ErrorCode,
    InvalidResponseError, ListOptions,
};
pub use canaveral_stack::*;
use serde_json::{json, Value};
use std::{fmt, time::Duration};
use tokio::time::{sleep, Instant};
use uuid::Uuid;

/// How long a change waits for hosts to let go of what it needs.
const PATIENCE: Duration = Duration::from_secs(120);
const PAUSE: Duration = Duration::from_secs(1);

/// A project as it was when it was read.
#[derive(Clone, Debug)]
pub struct StackProject {
    client: CanaveralClient,
    organisation: Uuid,
    project: Uuid,
    pub live: Live,
    pub support: Support,
}

/// One change that a run made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Done {
    pub action: Action,
    pub item: Item,
    pub id: Uuid,
    /// The resource as the API answered. Null after a removal.
    pub resource: Value,
}

/// Why a run stopped. Everything before `item` is done, and the next run
/// continues there.
#[derive(Clone, Debug)]
pub struct ApplyError {
    pub item: Item,
    pub cause: ApplyFailure,
}

#[derive(Clone, Debug)]
pub enum ApplyFailure {
    /// The plan has blockers, or was made for another file.
    Refused,
    /// Somebody changed the resource after the plan was made.
    Changed,
    /// It could not change for two minutes, because hosts still use it.
    StillInUse,
    Api(Error),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Item { kind, name } = &self.item;
        write!(out, "{kind} {name:?}: ")?;
        match &self.cause {
            ApplyFailure::Refused => out.write_str("the plan cannot be carried out"),
            ApplyFailure::Changed => out.write_str("it was changed after the plan was made"),
            ApplyFailure::StillInUse => out.write_str("a host still uses it"),
            ApplyFailure::Api(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for ApplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            ApplyFailure::Api(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Error> for ApplyFailure {
    fn from(error: Error) -> Self {
        Self::Api(error)
    }
}

impl CanaveralClient {
    /// Read a project to compare stack files with it.
    pub async fn stack_project(
        &self,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<StackProject, Error> {
        let contract = self.get_open_api().untyped().send().await?;
        Ok(StackProject {
            client: self.clone(),
            organisation,
            project,
            live: self.stack_live(organisation, project).await?,
            support: Support::of(contract.json()),
        })
    }

    async fn stack_live(&self, organisation: Uuid, project: Uuid) -> Result<Live, Error> {
        let page = |cursor| ListOptions {
            cursor,
            limit: None,
        };
        let client = self.clone();
        let volumes =
            collect_pages(move |cursor| client.list_volumes(organisation, project, page(cursor)));
        let client = self.clone();
        let services =
            collect_pages(move |cursor| client.list_services(organisation, project, page(cursor)));
        let client = self.clone();
        let routes =
            collect_pages(move |cursor| client.list_routes(organisation, project, page(cursor)));
        // The resources that others refer to come last, so that a reference
        // to something new is found.
        let (routes, services, volumes) = (routes.await?, services.await?, volumes.await?);
        Live::from_api(&volumes.items, &services.items, &routes.items).ok_or(
            Error::InvalidResponse(InvalidResponseError {
                status: 200,
                retry_after: None,
            }),
        )
    }
}

impl StackProject {
    /// What it takes to make the project match `file`.
    pub fn plan(&self, file: &File, choices: &Choices) -> Plan {
        canaveral_stack::plan(file, self.project, &self.live, self.support, choices)
    }

    /// Carry out a plan that [`StackProject::plan`] made for `file`. `done` is
    /// called after every change.
    pub async fn apply(
        &self,
        file: &File,
        plan: &Plan,
        mut done: impl FnMut(&Done),
    ) -> Result<(), ApplyError> {
        let mut run = Run {
            on: self,
            file,
            plan,
            ids: Ids::of(self.project, &file.stack, &self.live),
        };
        if !plan.ready() || plan.stack != file.stack.name {
            let blocker = plan.blockers.first();
            return Err(ApplyError {
                item: Item {
                    kind: blocker.map_or(Kind::Service, |blocker| blocker.kind),
                    name: blocker.map_or(plan.stack.clone(), |blocker| blocker.name.clone()),
                },
                cause: ApplyFailure::Refused,
            });
        }
        for step in &plan.steps {
            let result = match step.action {
                Action::Create => run.create(step).await,
                Action::Update => run.update(step).await,
                Action::Remove => run.remove(step).await,
            };
            let change = result.map_err(|cause| ApplyError {
                item: item(step),
                cause,
            })?;
            done(&change);
        }
        Ok(())
    }
}

fn item(step: &Step) -> Item {
    Item {
        kind: step.kind,
        name: step.name.clone(),
    }
}

struct Run<'a> {
    on: &'a StackProject,
    file: &'a File,
    plan: &'a Plan,
    ids: Ids,
}

/// Each kind of resource has operations of its own.
macro_rules! of_kind {
    ($run:expr, $kind:expr, $volume:ident, $service:ident, $route:ident,
     ($($argument:expr),* $(,)?)) => {{
        let StackProject { client, organisation, project, .. } = $run.on;
        let (organisation, project) = (*organisation, *project);
        match $kind {
            Kind::Volume => client.$volume(organisation, project, $($argument),*).untyped(),
            Kind::Service => client.$service(organisation, project, $($argument),*).untyped(),
            Kind::Route => client.$route(organisation, project, $($argument),*).untyped(),
        }
    }};
}

/// Whom a resource is managed by, as far as this run knows.
struct Held {
    id: Uuid,
    version: u64,
    manager: Manager,
    drift: Option<Manager>,
}

impl Run<'_> {
    async fn create(&mut self, step: &Step) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let body = create_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
            .ok_or(ApplyFailure::Refused)?;
        for attempt in 0..ATTEMPTS {
            let id = resource_id(self.plan.stack_id, item.kind, &item.name, attempt);
            let body = body.clone();
            let call = of_kind!(
                self,
                item.kind,
                create_volume,
                create_service,
                create_route,
                (id, Body::raw(body.clone()))
            );
            match call.send().await {
                Ok(response) => {
                    self.ids.add(&item, id);
                    return Ok(Done {
                        action: Action::Create,
                        item,
                        id,
                        resource: response.data,
                    });
                }
                Err(Error::Api(error)) if error.problem.code == ErrorCode::AlreadyExists => {
                    // The ID of something deleted is never free again. One
                    // that is in use belongs to another run at this moment.
                    if self.is_named(&item, id).await? {
                        return Err(ApplyFailure::Changed);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(ApplyFailure::Refused)
    }

    /// Whether `id` exists and still has the name that it was made for.
    async fn is_named(&self, item: &Item, id: Uuid) -> Result<bool, ApplyFailure> {
        let call = match item.kind {
            Kind::Service => self
                .on
                .client
                .get_service(
                    self.on.organisation,
                    self.on.project,
                    id,
                    Default::default(),
                )
                .untyped(),
            kind => of_kind!(self, kind, get_volume, get_route, get_route, (id)),
        };
        match call.send().await {
            Ok(response) => Ok(response.json()["spec"]["name"] == item.name.as_str()),
            Err(Error::Api(error)) if error.problem.code == ErrorCode::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn update(&mut self, step: &Step) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        let owner = Manager::Stack(self.plan.stack_id);
        let mut resource = Value::Null;
        if step.take_over {
            resource = self.hand_over(item.kind, &mut held, owner).await?;
        }
        if !step.changes.is_empty() || step.replaces.is_some() {
            let body = change_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                .ok_or(ApplyFailure::Refused)?;
            let response = self
                .write(item.kind, &mut held, |run, held| {
                    of_kind!(
                        run,
                        item.kind,
                        grow_volume,
                        edit_service,
                        edit_route,
                        (held.id, held.version, Body::raw(body.clone()))
                    )
                })
                .await?;
            resource = response.data;
        }
        Ok(Done {
            action: Action::Update,
            item,
            id: held.id,
            resource,
        })
    }

    /// The API deletes only what no stack manages, so a removal is two steps.
    /// When the second is refused, the first is undone: the next run then
    /// still knows the resource as one of this stack.
    async fn remove(&mut self, step: &Step) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        self.hand_over(item.kind, &mut held, Manager::Direct)
            .await?;
        let deleted = self
            .write(item.kind, &mut held, |run, held| {
                of_kind!(
                    run,
                    item.kind,
                    delete_volume,
                    delete_service,
                    delete_route,
                    (held.id, held.version)
                )
            })
            .await;
        if let Err(cause) = deleted {
            let refused = matches!(
                &cause,
                ApplyFailure::StillInUse | ApplyFailure::Api(Error::Api(_))
            );
            if refused {
                let owner = Manager::Stack(self.plan.stack_id);
                // The refusal is what the person has to know about.
                let _ = self.hand_over(item.kind, &mut held, owner).await;
            }
            return Err(cause);
        }
        Ok(Done {
            action: Action::Remove,
            item,
            id: held.id,
            resource: Value::Null,
        })
    }

    /// What the plan was made from.
    fn held(&self, step: &Step) -> Result<Held, ApplyFailure> {
        fn find<T>(rows: &[Resource<T>], id: Option<Uuid>) -> Option<Held> {
            let row = rows.iter().find(|row| Some(row.id) == id)?;
            Some(Held {
                id: row.id,
                version: row.version,
                manager: row.manager,
                drift: row.drift,
            })
        }
        let live = &self.on.live;
        match step.kind {
            Kind::Volume => find(&live.volumes, step.id),
            Kind::Service => find(&live.services, step.id),
            Kind::Route => find(&live.routes, step.id),
        }
        .ok_or(ApplyFailure::Refused)
    }

    async fn hand_over(
        &self,
        kind: Kind,
        held: &mut Held,
        manager: Manager,
    ) -> Result<Value, ApplyFailure> {
        let manager_body = match manager {
            Manager::Stack(id) => json!({"kind": "stack", "id": id}),
            _ => json!({"kind": "direct"}),
        };
        // The API has no manager for volumes yet. `Support::volumes` says so, and
        // a plan that needs one is blocked.
        if kind == Kind::Volume {
            return Err(ApplyFailure::Refused);
        }
        let response = self
            .write(kind, held, |run, held| {
                let StackProject {
                    client,
                    organisation,
                    project,
                    ..
                } = run.on;
                let (id, version) = (held.id, held.version);
                let body = Body::raw(json!({"manager": manager_body}));
                if kind == Kind::Service {
                    client
                        .manage_service(*organisation, *project, id, version, body)
                        .untyped()
                } else {
                    client
                        .manage_route(*organisation, *project, id, version, body)
                        .untyped()
                }
            })
            .await?;
        (held.manager, held.drift) = (manager, None);
        Ok(response.data)
    }

    /// Send a change of an existing resource. Its version also moves when a
    /// host reports on it, so after a conflict the resource is read again, and
    /// only a change by somebody stops the run.
    async fn write(
        &self,
        kind: Kind,
        held: &mut Held,
        call: impl Fn(&Self, &Held) -> Call,
    ) -> Result<ApiResponse, ApplyFailure> {
        let end = Instant::now() + PATIENCE;
        loop {
            let error = match call(self, held).send().await {
                Ok(response) => {
                    let body = response.json()["version"].as_u64();
                    held.version = response.version.or(body).unwrap_or(held.version);
                    return Ok(response);
                }
                Err(Error::Api(error)) => error,
                Err(error) => return Err(error.into()),
            };
            match error.problem.code {
                ErrorCode::VersionConflict => {
                    self.refresh(kind, held).await?;
                    if Instant::now() >= end {
                        return Err(ApplyFailure::StillInUse);
                    }
                }
                ErrorCode::PermanentBusy
                | ErrorCode::VolumeReferenced
                | ErrorCode::VolumeWriterBusy => {
                    if Instant::now() >= end {
                        return Err(ApplyFailure::StillInUse);
                    }
                    sleep(PAUSE).await;
                }
                _ => return Err(Error::Api(error).into()),
            }
        }
    }

    /// Take the current version, unless somebody changed the resource.
    async fn refresh(&self, kind: Kind, held: &mut Held) -> Result<(), ApplyFailure> {
        fn unchanged<T: PartialEq>(
            before: &[Resource<T>],
            now: &[Resource<T>],
            held: &Held,
        ) -> Option<u64> {
            let find = |rows: &'_ [Resource<T>]| rows.iter().position(|row| row.id == held.id);
            let (before, now) = (&before[find(before)?], &now[find(now)?]);
            (now.name == before.name
                && now.spec == before.spec
                && now.manager == held.manager
                && now.drift == held.drift
                && !now.deleting)
                .then_some(now.version)
        }
        let StackProject {
            client,
            organisation,
            project,
            live,
            ..
        } = self.on;
        let now = client.stack_live(*organisation, *project).await?;
        held.version = match kind {
            Kind::Volume => unchanged(&live.volumes, &now.volumes, held),
            Kind::Service => unchanged(&live.services, &now.services, held),
            Kind::Route => unchanged(&live.routes, &now.routes, held),
        }
        .ok_or(ApplyFailure::Changed)?;
        Ok(())
    }
}
