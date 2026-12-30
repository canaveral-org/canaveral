//! Stack files against a project: read what runs, plan, and carry a plan out.
//!
//! Nothing about a run is stored. A run that stopped halfway is finished by
//! the next one, because every resource names its stack and every ID follows
//! from the stack and the name.

use crate::{
    collect_pages, ApiResponse, Body, Call, CanaveralClient, Error, ErrorCode,
    InvalidResponseError, ListOptions, UncertainReason,
};
pub use canaveral_stack::*;
use serde_json::{json, Value};
use std::{fmt, time::Duration};
use tokio::time::{sleep, timeout_at, Instant};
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
    /// The stack may have let go of the resource without deleting it.
    pub released: Option<Finish>,
    /// The service may be stopped now, by this run or by one before it. The
    /// next run that gets through starts it.
    pub stopped: bool,
}

/// How to finish a removal after the stack let go of the resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Finish {
    /// The next run does it when the name is in [`Choices::remove`] or
    /// [`Choices::delete_volumes`].
    ByName,
    /// The stack had adopted it, so the next run does not know it. Delete it
    /// by this ID.
    ById(Uuid),
}

/// What a step that failed can leave behind.
#[derive(Default)]
struct Left {
    released: bool,
    stopped: bool,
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
        let support = Support::of(contract.json());
        let mut live = self.stack_live(organisation, project, support).await?;
        for route in &mut live.routes {
            route.published = self
                .is_published(organisation, project, route.id, &route.spec)
                .await?;
        }
        Ok(StackProject {
            client: self.clone(),
            organisation,
            project,
            live,
            support,
        })
    }

    /// Whether a route holds a port or a hostname of a node. The lists of the
    /// API leave this out, and such a route refuses changes.
    async fn is_published(
        &self,
        organisation: Uuid,
        project: Uuid,
        id: Uuid,
        spec: &Result<Route, String>,
    ) -> Result<bool, Error> {
        let listener = spec.as_ref().map(|route| &route.listener);
        let port = self.get_ingress_publication(organisation, project, id);
        let hostname = self.get_hostname(organisation, project, id);
        let mut calls = Vec::new();
        if !matches!(listener, Ok(Listener::Https(_))) {
            calls.push((port.untyped(), "inert"));
        }
        if !matches!(listener, Ok(Listener::Tcp(_))) {
            calls.push((hostname.untyped(), "released"));
        }
        for (call, free) in calls {
            match call.send().await {
                Ok(response) if response.json()["state"] == free => {}
                Ok(_) => return Ok(true),
                // It has none, or the route is gone since it was listed.
                Err(Error::Api(error)) if error.problem.code == ErrorCode::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    async fn stack_live(
        &self,
        organisation: Uuid,
        project: Uuid,
        support: Support,
    ) -> Result<Live, Error> {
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
        let secrets = match support.secrets {
            true => self.secret_names(organisation, project).await?,
            false => None,
        };
        Live::from_api(
            &volumes.items,
            &services.items,
            &routes.items,
            secrets.as_deref(),
        )
        .ok_or(Error::InvalidResponse(InvalidResponseError {
            status: 200,
            retry_after: None,
        }))
    }

    /// `None` when the API says that the caller may not see them. Somebody
    /// who may read the rest can still plan a stack without secrets.
    async fn secret_names(
        &self,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<Option<Vec<Value>>, Error> {
        let client = self.clone();
        let secrets = collect_pages(move |cursor| {
            let page = ListOptions {
                cursor,
                limit: None,
            };
            client.list_secrets(organisation, project, page)
        });
        match secrets.await {
            Ok(secrets) => Ok(Some(secrets.items)),
            Err(Error::Api(error))
                if matches!(
                    error.problem.code,
                    ErrorCode::Forbidden | ErrorCode::NotFound
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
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
                released: None,
                stopped: false,
            });
        }
        for step in &plan.steps {
            let mut left = Left::default();
            let result = match step.action {
                Action::Create => run.create(step).await,
                Action::Update => run.update(step, &mut left).await,
                Action::Remove => run.remove(step, &mut left.released).await,
            };
            let finish = || {
                let id = step.id?;
                let known = made_as(plan.stack_id, step.kind, &step.name, id);
                Some(if known {
                    Finish::ByName
                } else {
                    Finish::ById(id)
                })
            };
            let change = result.map_err(|cause| ApplyError {
                item: item(step),
                cause,
                released: left.released.then(finish).flatten(),
                stopped: left.stopped,
            })?;
            done(&change);
        }
        Ok(())
    }
}

/// Whether a change is known not to have been made.
fn refused(cause: &ApplyFailure) -> bool {
    !matches!(cause, ApplyFailure::Api(error) if !matches!(error, Error::Api(_)))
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
    /// This run stopped it, to change it.
    stopped: bool,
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

    async fn update(&mut self, step: &Step, left: &mut Left) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        let services = &self.on.live.services;
        left.stopped = services.iter().any(|row| row.id == held.id && row.stopped);
        let owner = Manager::Stack(self.plan.stack_id);
        let mut resource = Value::Null;
        if step.take_over {
            resource = self.hand_over(item.kind, &mut held, owner).await?;
        }
        if !step.changes.is_empty() || step.replaces.is_some() {
            let body = change_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                .ok_or(ApplyFailure::Refused)?;
            if step.stops {
                let stop = self.edit(item.kind, &mut held, &self.stopped(true)).await;
                left.stopped = !matches!(&stop, Err(cause) if refused(cause));
                stop?;
                held.stopped = true;
            }
            // While the replicas stop, the API says that the service is busy.
            let edited = self.edit(item.kind, &mut held, &body).await;
            if step.stops && matches!(&edited, Err(cause) if refused(cause)) {
                // It runs as before again. The refusal is what the person has
                // to know about.
                let start = self.edit(item.kind, &mut held, &self.stopped(false)).await;
                left.stopped = start.is_err();
            }
            resource = edited?.data;
        }
        Ok(Done {
            action: Action::Update,
            item,
            id: held.id,
            resource,
        })
    }

    async fn edit(
        &self,
        kind: Kind,
        held: &mut Held,
        body: &Value,
    ) -> Result<ApiResponse, ApplyFailure> {
        self.write(kind, held, |run, held| {
            of_kind!(
                run,
                kind,
                edit_volume,
                edit_service,
                edit_route,
                (held.id, held.version, Body::raw(body.clone()))
            )
        })
        .await
    }

    /// The body that stops a service, or starts it as it was.
    fn stopped(&self, stop: bool) -> Value {
        let stopped = if stop { json!(true) } else { Value::Null };
        json!({
            "spec": {"workload": {"config": {"stopped": stopped}}},
            "manager": {"kind": "stack", "id": self.plan.stack_id},
        })
    }

    /// The API deletes only what no stack manages, so a removal is two steps.
    /// When the second is refused, the first is undone: the next run then
    /// still knows the resource as one of this stack. `released` says whether
    /// it can be left without a manager.
    async fn remove(&mut self, step: &Step, released: &mut bool) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        let ours = held.manager != Manager::Direct || held.drift.is_some();
        *released = true;
        if ours {
            let handed = self.hand_over(item.kind, &mut held, Manager::Direct).await;
            if let Err(cause) = handed {
                *released = !refused(&cause);
                return Err(cause);
            }
        }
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
            if ours && refused(&cause) {
                let owner = Manager::Stack(self.plan.stack_id);
                // The refusal is what the person has to know about.
                let back = self.hand_over(item.kind, &mut held, owner).await;
                *released = back.is_err();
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
                stopped: false,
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
        let body = json!({"manager": manager_body});
        let response = self
            .write(kind, held, |run, held| {
                of_kind!(
                    run,
                    kind,
                    manage_volume,
                    manage_service,
                    manage_route,
                    (held.id, held.version, Body::raw(body.clone()))
                )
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
        let busy = |code: &ErrorCode| {
            matches!(
                code,
                ErrorCode::PermanentBusy
                    | ErrorCode::VolumeReferenced
                    | ErrorCode::VolumeWriterBusy
            )
        };
        loop {
            let result = call(self, held).send().await;
            let result = match &result {
                Err(Error::UncertainMutation(unknown))
                    if unknown.reason == UncertainReason::Refused
                        && unknown.operation_id.is_some()
                        && unknown.can_retry()
                        && unknown.cause.code().is_some_and(busy)
                        && Instant::now() + PAUSE < end =>
                {
                    // Replay the original call to recover its receipt. If
                    // the busy response is itself receipted, each replay
                    // will return it. Keep the outcome unknown in that case.
                    timeout_at(end, async {
                        sleep(PAUSE).await;
                        unknown.retry().await
                    })
                    .await
                    .unwrap_or(result)
                }
                _ => result,
            };
            let error = match result {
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
                ref code if busy(code) => {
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
            support,
        } = self.on;
        let mut now = client.stack_live(*organisation, *project, *support).await?;
        if held.stopped {
            // That it is stopped is this run's own change.
            let services = now.services.iter_mut().filter(|row| row.id == held.id);
            for spec in services.filter_map(|row| row.spec.as_mut().ok()) {
                if !spec.stopped {
                    return Err(ApplyFailure::Changed);
                }
                spec.stopped = false;
            }
        }
        held.version = match kind {
            Kind::Volume => unchanged(&live.volumes, &now.volumes, held),
            Kind::Service => unchanged(&live.services, &now.services, held),
            Kind::Route => unchanged(&live.routes, &now.routes, held),
        }
        .ok_or(ApplyFailure::Changed)?;
        Ok(())
    }
}
